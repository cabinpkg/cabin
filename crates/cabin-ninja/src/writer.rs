use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use cabin_build::BuildGraph;
use cabin_build::layout::EMPTY_HEADER;
use cabin_driver::{
    BuildAction, CollateAction, CompileMode, Dialect, LoweredAction, LoweredActionKind, NinjaDeps,
    PchUse, garbled_by_clang_cl,
};
use cabin_fs::write_atomic;
use camino::Utf8PathBuf;
use vstd::hash_set::StringHashSet;
use vstd::prelude::*;

#[cfg(verus_only)]
use cabin_driver::dialect::{rsp_encodes, windows_rsp};
use cabin_driver::lower::response_file_prefix;
#[cfg(verus_only)]
use cabin_driver::lower::{edge_depfile, lowers, response_prefix, words};
use cabin_driver::path_str;
#[cfg(verus_only)]
use cabin_driver::path_text;
#[cfg(verus_only)]
use cabin_driver::products::{edge_outputs, optional, paths, written_beside};
#[cfg(verus_only)]
use vstd::std_specs::iter::IteratorSpec;
#[cfg(verus_only)]
use vstd::string::StringSliceAdditionalSpecFns;

use crate::error::NinjaError;
use crate::escape::{escape_dyndep_path, escape_value};
#[cfg(verus_only)]
use crate::escape::{lemma_eval_units, pipe_name};
use crate::join::windows_join;
#[cfg(verus_only)]
use crate::manifest_model::{Statement, binds, edge_env, eval_paths};
pub use crate::statement::TOOLCHAIN_STAMP;
use crate::statement::{Variable, keeps_depfile, write_default, write_header, write_statements};
#[cfg(verus_only)]
use crate::statement::{
    bound, default_text, described, dyndep_texts, edge_refused, edge_spellable, edge_written,
    expanded_defaults, for_modules, lemma_command_selected, lemma_variable_is_name, named,
    paths_of, pieces, placements_written, plans_written, reads_as_statements, resolved, shown,
    spelled, statement_of, statement_refused, statements_of, statements_text, uses_modules,
    values_spellable, variable_text, writes_apart, written,
};
#[cfg(verus_only)]
use cabin_driver::lower::{edge_kind, lowerable, lowers_with_description, refuses, texts};

/// The `msvc_deps_prefix` of a compile whose depfile `cabin depfile`
/// reports: it prints each dependency as a line of this prefix and the
/// path, the format Ninja's `deps = msvc` reads.
#[verus_verify]
pub const DEPFILE_DEPS_PREFIX: &str = "cabin-depfile:";

/// Inline limit for archives, links and, on Windows, direct `cl.exe`
/// compiles. Windows' `CreateProcess` takes at most 32,767 characters.
/// On Linux Ninja's `/bin/sh -c <command>` cannot exec a single argument
/// over 128 KiB. Both limits keep room for the `cabin recreate` wrapper, and
/// the one for Windows also for what [`garbled_by_clang_cl`] names. Other
/// hosts cap only the total argument size, and the `ar` of macOS and
/// the BSDs reads no response files, so commands there stay inline.
const MAX_INLINE_COMMAND: usize = if cfg!(windows) {
    24 * 1024
} else if cfg!(target_os = "linux") {
    120 * 1024
} else {
    usize::MAX
};

/// Write a `build.ninja` describing `graph` to `path`, and
/// `toolchain_identity` to [`TOOLCHAIN_STAMP`] in `profile_dir`, where
/// Ninja runs.  Returns whether `build.ninja` changed.
///
/// Each file is written only when its contents change or it is a link, and
/// then, but for [`BuildGraph::flag_stamps`], atomically: the new bytes
/// land in a sibling temporary file and only rename onto the file after a
/// successful write.  These files are replaced side by side, so after an
/// interrupted run or a failure each is the old one or the new one.  The
/// parent directories must already exist.
///
/// `check_stamp_runner` is the path to the `cabin` executable; the
/// syntax-check rule invokes it as `cabin stamp` to run the
/// compiler and stamp the check output without a shell, the
/// archive rule and compiles that can write an interface as `cabin recreate`,
/// links and assembly without a depfile as `cabin discard`, and depfile-bearing
/// commands as `cabin depfile` or `cabin gcc-depfile`.
///
/// The stamp's modification time changes only with
/// `toolchain_identity`, and that is what makes Ninja rebuild every
/// edge.
///
/// # Errors
/// Propagates rendering failures ([`NinjaError::PathHasNewline`],
/// [`NinjaError::EmptyPath`], [`NinjaError::DyndepPathHasPipe`],
/// [`NinjaError::ValueHasNewline`], [`NinjaError::UnquotableArgument`],
/// [`NinjaError::UnlinkableByClangCl`], or [`NinjaError::Unlowerable`]),
/// and returns [`NinjaError::Io`] when a write fails: of `path` (for
/// example, when the parent directory is missing), of a directory or
/// file written for a precompiled header or header units, or of a stamp.
#[tracing::instrument(level = "info", skip_all)]
pub fn write_build_ninja(
    profile_dir: &Path,
    path: &Path,
    graph: &BuildGraph,
    check_stamp_runner: &Path,
    toolchain_identity: &str,
) -> Result<bool, NinjaError> {
    let body = render_build_ninja(graph, check_stamp_runner)?;
    // Unchanged, a file Cabin writes keeps the time that the compiles
    // which read it compare their outputs with.
    let mut changed = Changed::default();
    for action in &graph.actions {
        let BuildAction::Compile(compile) = action else {
            continue;
        };
        let mut files = Vec::new();
        if let CompileMode::Precompile(pch) = &compile.mode {
            files.extend(pch.stub.as_ref().zip(pch.format.stub().map(String::from)));
            files.extend(
                pch.format
                    .source()
                    .map(|text| (&compile.source, text.into())),
            );
        }
        // A scan only reads the map of its compile.
        if let (Some(map), false) = (
            &compile.header_map,
            matches!(compile.mode, CompileMode::Scan { .. }),
        ) {
            files.push((&map.file, map.text(graph.dialect)));
        }
        for (file, text) in files {
            let file = file.as_std_path();
            if changed.add(file, text)
                && let Some(dir) = file.parent()
            {
                std::fs::create_dir_all(dir).map_err(|source| NinjaError::Io {
                    path: dir.to_path_buf(),
                    source,
                })?;
            }
        }
    }
    // `cabin check` drops actions.  Written now, a stamp that only those
    // read would make the next build run them even for a file put back.
    let read = read_files(&graph.actions);
    for (file, text) in &graph.flag_stamps {
        if read.contains(path_str(file)) && !holds(file.as_std_path(), text.as_bytes()) {
            write_new(file.as_std_path(), text.as_bytes()).map_err(|source| NinjaError::Io {
                path: file.into(),
                source,
            })?;
        }
    }
    let differs = changed.add(path, body);
    changed.add(&profile_dir.join(TOOLCHAIN_STAMP), toolchain_identity);
    changed.add_empty_header(profile_dir, graph.dialect);
    changed.write()?;
    Ok(differs)
}

verus! {

spec fn flag_files(action: BuildAction) -> Seq<Seq<char>> {
    match action {
        BuildAction::Compile(compile) => texts(compile.flag_files@),
        BuildAction::Link(link) => texts(link.flag_files@),
        _ => seq![],
    }
}

/// The files that the flags of `actions` make inputs of them.
fn read_files(actions: &[BuildAction]) -> (read: StringHashSet)
    ensures
        read.well_formed(),
        forall|file: Seq<char>| #[trigger]
            read@.contains(file) <==> exists|i: int|
                0 <= i < actions@.len() && #[trigger] flag_files(actions@[i]).contains(file),
{
    let mut read = StringHashSet::new();
    for action in iter: actions
        invariant
            read.well_formed(),
            forall|file: Seq<char>| #[trigger]
                read@.contains(file) <==> exists|i: int|
                    0 <= i < iter.index() && #[trigger] flag_files(actions@[i]).contains(file),
    {
        let ghost before = read@;
        let files = match action {
            BuildAction::Compile(compile) => &compile.flag_files,
            BuildAction::Link(link) => &link.flag_files,
            _ => continue,
        };
        for file in inner: files
            invariant
                read.well_formed(),
                forall|file: Seq<char>| #[trigger]
                    read@.contains(file) <==> before.contains(file) || texts(
                        files@.take(inner.index()),
                    ).contains(file),
        {
            proof {
                broadcast use vstd::seq_lib::lemma_seq_contains_after_push;

                let (k, seen) = (inner.index(), texts(files@.take(inner.index())));
                assert(texts(files@.take(k + 1)) =~= seen.push(path_text(*file)));
            }
            read.insert(path_str(file).to_owned());
        }
        assert(files@.take(files@.len() as int) =~= files@);
        assert(texts(files@) == flag_files(actions@[iter.index() as int]));
    }
    read
}

/// How many files [`Changed::write`] replaces at once.
const WRITES_AT_ONCE: usize = 16;

/// The size of the chunks in which `files` files are replaced: the least
/// that leaves at most [`WRITES_AT_ONCE`] chunks.
fn chunk_size(files: usize) -> (size: usize)
    ensures
        size > 0,
        files <= size * WRITES_AT_ONCE,
        size == 1 || files > (size - 1) * WRITES_AT_ONCE,
{
    files.saturating_sub(1) / WRITES_AT_ONCE + 1
}

} // verus!

/// The files that do not hold what they should, to be replaced together.
/// Leaving an identical file alone keeps its modification time for the
/// tools watching it and skips the atomic write's fsyncs, which dominate
/// the time that writing takes.
#[derive(Default)]
pub(crate) struct Changed(Vec<(PathBuf, Vec<u8>)>);

/// Put the [`EMPTY_HEADER`] into `profile_dir`, for a compilation database
/// written there without a `build.ninja`, unless it is there.
///
/// # Errors
/// Returns [`NinjaError::Io`] when the header cannot be written.
pub fn write_empty_header(profile_dir: &Path, dialect: Dialect) -> Result<(), NinjaError> {
    let mut changed = Changed::default();
    changed.add_empty_header(profile_dir, dialect);
    changed.write()
}

impl Changed {
    /// Take `path` in unless it holds exactly `body`, and return whether
    /// it does not.  No path may be added twice, and
    /// [`cabin_build::validate_output_paths`] refuses a plan with two
    /// files at one path.
    #[tracing::instrument(
        level = "debug",
        skip_all,
        fields(bytes = tracing::field::Empty, changed = tracing::field::Empty)
    )]
    pub(crate) fn add(&mut self, path: &Path, body: impl Into<Vec<u8>>) -> bool {
        let body = body.into();
        let differs = !holds(path, &body);
        let span = tracing::Span::current();
        span.record("bytes", body.len());
        span.record("changed", u8::from(differs));
        if differs {
            self.0.push((path.to_path_buf(), body));
        }
        differs
    }

    /// Take in the [`EMPTY_HEADER`] of `profile_dir`, which a GNU compile
    /// reads, unless it is an empty regular file.  One that already is
    /// stays untouched, so no compile runs again, and a link there is
    /// replaced, not followed.
    pub(crate) fn add_empty_header(&mut self, profile_dir: &Path, dialect: Dialect) {
        let path = profile_dir.join(EMPTY_HEADER);
        let kept = std::fs::symlink_metadata(&path)
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() == 0);
        if dialect == Dialect::GnuLike && !kept {
            self.0.push((path, Vec::new()));
        }
    }

    /// Atomically replace each file, side by side: a replacement waits for
    /// the disk twice, and a file system can end the waits of many at once.
    ///
    /// Verus has no model of scoped threads.  This assumes that the scope
    /// joins every helper.  The standard library decides the rest: `chunks`
    /// puts each file in one chunk, and results collected in the order of
    /// the files give the first error.
    /// `each_file_is_replaced_and_the_first_error_is_given` covers both.
    ///
    /// # Errors
    /// That of the first file, as they were added, that cannot be written.
    #[tracing::instrument(level = "debug", skip_all, fields(files = self.0.len()))]
    pub(crate) fn write(self) -> Result<(), NinjaError> {
        let write = |files: &[(PathBuf, Vec<u8>)]| {
            files.iter().try_for_each(|(path, body)| {
                write_atomic(path, body).map_err(|source| NinjaError::Io {
                    path: path.clone(),
                    source,
                })
            })
        };
        let mut chunks = self.0.chunks(chunk_size(self.0.len()));
        let first = chunks.next().unwrap_or_default();
        std::thread::scope(|scope| {
            let helpers: Vec<_> = chunks
                .map(|chunk| {
                    let helper =
                        std::thread::Builder::new().spawn_scoped(scope, move || write(chunk));
                    (chunk, helper)
                })
                .collect();
            let rest = helpers.into_iter().map(|(chunk, helper)| match helper {
                Ok(helper) => helper
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                // No thread to spare.
                Err(_) => write(chunk),
            });
            std::iter::once(write(first)).chain(rest).collect()
        })
    }
}

/// Put a new file with `body` at `path`, so that a link there is replaced,
/// not followed.  Unlike `write_atomic` this does not sync, which would
/// take seconds for hundreds of stamps, and a crash can leave a part of
/// `body` or no file.  Neither holds `body`, so the next build writes it.
fn write_new(path: &Path, body: &[u8]) -> std::io::Result<()> {
    if let Err(err) = std::fs::remove_file(path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        return Err(err);
    }
    std::fs::File::create_new(path)?.write_all(body)
}

/// Whether `path` is a regular file that holds exactly `body`, read a
/// block at a time so a large file is never in memory twice.  Unreadable
/// means no, and so does a link: it may name another generated file, which
/// is about to change.
fn holds(path: &Path, body: &[u8]) -> bool {
    if !std::fs::symlink_metadata(path)
        .is_ok_and(|m| m.is_file() && u64::try_from(body.len()).is_ok_and(|len| len == m.len()))
    {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut block = vec![0; 64 * 1024];
    body.chunks(block.len()).all(|expected| {
        let block = &mut block[..expected.len()];
        file.read_exact(block).is_ok() && block == expected
    }) && file.read(&mut block).is_ok_and(|read| read == 0)
}

/// Render `graph` as a Ninja build file.
///
/// Pulled out so unit tests can exercise the formatter without touching the
/// filesystem.
///
/// Each semantic [`cabin_build::BuildAction`] is lowered to a concrete
/// command via [`cabin_driver::lower()`] immediately before its edge is
/// rendered - the single point where compile/archive/link intent
/// becomes a command line.  The [`cabin_driver::Dialect`] selects the spelling, so the
/// same actions render as GNU/Clang or MSVC without this writer changing.
///
/// # Errors
/// Returns [`NinjaError::PathHasNewline`] when a path token contains a
/// newline, carriage return, or NUL, [`NinjaError::EmptyPath`] when an
/// edge or default target names an empty path,
/// [`NinjaError::DyndepPathHasPipe`] when a path that goes into a
/// dyndep file contains `|`,
/// [`NinjaError::ValueHasNewline`] when a binding's value contains a
/// newline, carriage return, or NUL,
/// [`NinjaError::UnquotableArgument`] when a command argument cannot be
/// shell-quoted, [`NinjaError::UnlinkableByClangCl`] when `clang-cl`
/// cannot hand a long link on, and [`NinjaError::Unlowerable`] when the
/// graph's dialect has no command line for one of its compiles.
#[tracing::instrument(level = "debug", skip_all)]
fn render_build_ninja(graph: &BuildGraph, check_stamp_runner: &Path) -> Result<String, NinjaError> {
    render_with_inline_limit(graph, check_stamp_runner, MAX_INLINE_COMMAND)
}

fn render_with_inline_limit(
    graph: &BuildGraph,
    check_stamp_runner: &Path,
    inline_limit: usize,
) -> Result<String, NinjaError> {
    for action in &graph.actions {
        if let Some(argument) =
            garbled_by_clang_cl(graph.dialect, action, cfg!(windows), inline_limit)?
        {
            return Err(NinjaError::UnlinkableByClangCl(argument));
        }
    }
    let quoted = command_line(&[check_stamp_runner.to_string_lossy().into_owned()])?;
    write_file(
        graph,
        &quoted,
        &check_stamp_runner.to_string_lossy(),
        (cfg!(windows), inline_limit),
        || tracing::trace_span!("lower").entered(),
        shell_join,
        |collate| {
            (
                collate.dyndep.with_extension("rsp").into_string(),
                crate::collate::request(collate),
            )
        },
    )
}

#[cfg(verus_only)]
mod file;
#[cfg(verus_only)]
mod rules;
#[cfg(verus_only)]
mod table;

verus! {

fn write_preamble(actions: &[BuildAction], mode: NinjaDeps) -> (result: (String, bool, String))
    ensures
        result.1 == uses_modules(actions@),
        result.2@ == rules::deps_text(mode),
        rules::supported(mode) ==> rules::preamble(result.0@, result.1, mode),
{
    let (mut out, modules) = write_header(actions);
    let deps = deps_lines(mode);
    let ghost header = out@;
    push_rule(&mut out, "c_compile", "$command", &deps);
    push_rule(&mut out, "cxx_compile", "$command", &deps);
    proof {
        if rules::supported(mode) {
            rules::lemma_preamble(header, modules, mode, out@);
        }
    }
    (out, modules, deps)
}

/// The `depfile` / `deps` (and, for MSVC, `msvc_deps_prefix`) lines a
/// rule needs for header-dependency discovery in `deps` mode.
/// Returned with trailing newlines, ready to splice into a rule body.
fn deps_lines(deps: NinjaDeps) -> (text: String)
    ensures
        text@ == rules::deps_text(deps),
{
    match deps {
        NinjaDeps::Gcc => "  depfile = $depfile\n  deps = gcc\n".to_owned(),
        NinjaDeps::Msvc { prefix } => {
            let mut lines = "  deps = msvc\n  msvc_deps_prefix = ".to_owned();
            lines.push_str(prefix);
            lines.push('\n');
            lines
        },
    }
}

} // verus!

verus! {

/// `stamp` writes the syntax check's output only on success. `recreate`
/// removes the old archive, since `ar crs` adds and replaces members but never
/// drops one, and what a failed archiver wrote (see [`guard`]).
/// Both run the edge command directly, without shell-specific chaining.
fn wrapped_commands(quoted: &str) -> (r: Result<(String, String), NinjaError>)
    ensures
        match r {
            Ok((check, archive)) => {
                &&& !crate::escape::has_bad(quoted@)
                &&& check@ == crate::escape::esc(quoted@, false) + " stamp $out -- $checkcmd"@
                &&& archive@ == crate::escape::esc(quoted@, false) + " recreate $out -- $archivecmd"@
            },
            Err(_) => crate::escape::has_bad(quoted@),
        },
{
    let mut check = escape_value(quoted)?;
    let mut archive = check.clone();
    archive.push_str(" recreate $out -- $archivecmd");
    check.push_str(" stamp $out -- $checkcmd");
    Ok((check, archive))
}

spec fn assembling(actions: Seq<BuildAction>) -> bool {
    exists|i: int| 0 <= i < actions.len() && #[trigger] actions[i] is Assemble
}

fn assembles(actions: &[BuildAction]) -> (found: bool)
    ensures found == assembling(actions@),
{
    for action in seen: actions
        invariant forall|i: int| 0 <= i < seen.index() ==> !(#[trigger] actions@[i] is Assemble),
    {
        if matches!(action, BuildAction::Assemble(_)) {
            assert(actions@[seen.index() as int] is Assemble);
            return true;
        }
    }
    false
}

fn push_rule(out: &mut String, name: &str, command: &str, lines: &str)
    ensures final(out)@ == old(out)@ + table::head(name@, command@, lines@),
{
    out.push_str("rule ");
    out.push_str(name);
    out.push_str("\n  command = ");
    out.push_str(command);
    out.push('\n');
    out.push_str(lines);
    out.push_str("  description = $description\n\n");
    assert(final(out)@ =~= old(out)@ + table::head(name@, command@, lines@));
}

/// The start of `build.ninja`, up to its first statement. `runner` is
/// Cabin as one host-quoted token, which is never empty: even an empty
/// word is quoted.
#[verifier::spinoff_prover]
fn write_rules(actions: &[BuildAction], dialect: Dialect, windows: bool, runner: &str) -> (r: Result<String, NinjaError>)
    ensures
        match r {
            Ok(text) => !crate::escape::has_bad(runner@) && (runner@.len() > 0 ==> table::section(
                text@, dialect, assembling(actions@), uses_modules(actions@),
                windows && dialect is Msvc, runner@,
            )),
            Err(_) => crate::escape::has_bad(runner@),
        },
{
    hide(table::head);
    hide(table::table_text);
    hide(table::lines_text);
    hide(table::text_of);
    hide(table::rule);
    hide(table::section);
    hide(rules::preamble);
    let (check, archive) = wrapped_commands(runner)?;
    let mode = dialect.ninja_deps();
    let (mut out, modules, deps) = write_preamble(actions, mode);
    let assembly = assembles(actions);
    // Ninja expands `$in_newline` only in a rule's bindings, and a rule
    // with `rspfile_content` must name an `rspfile`; an edge that sets
    // no `rsp_file` writes none.
    let by_line = windows && dialect.response_file_input_lines();
    let inputs = if by_line {
        "  rspfile = $rsp_file\n  rspfile_content = $rsp_head $in_newline $rsp_tail\n"
    } else {
        ""
    };
    let ghost start = out@;
    let ghost mut done: Seq<table::Written> = seq![];
    let ghost (stamp, scan, none) = (table::through(runner@, " stamp "@, "checkcmd"@), table::deps(dialect), Seq::<table::Line>::empty());
    let ghost lines = if by_line { table::input_lines() } else { none };
    proof {
        table::lemma_fixed_lines();
        table::lemma_command_texts(runner@);
        table::lemma_none(start);
        table::lemma_pushed(start, done, "c_check"@, stamp, scan);
        done = done.push(table::rule("c_check"@, stamp, scan));
    }
    push_rule(&mut out, "c_check", &check, &deps);
    proof {
        table::lemma_pushed(start, done, "cxx_check"@, stamp, scan);
        done = done.push(table::rule("cxx_check"@, stamp, scan));
    }
    push_rule(&mut out, "cxx_check", &check, &deps);

    // Emitted only when used, so builds without assembly keep their
    // existing `build.ninja` bytes.
    if assembly {
        let found = match dialect.assemble_deps() {
            Some(mode) => deps_lines(mode),
            None => String::new(),
        };
        proof {
            let asm = if dialect is GnuLike { scan } else { none };
            assert(found@ =~= table::lines_text(asm));
            table::lemma_pushed(start, done, "assemble"@, table::own(), asm);
            done = done.push(table::rule("assemble"@, table::own(), asm));
        }
        push_rule(&mut out, "assemble", "$command", &found);
    }

    // Emitted only when used, like `assemble`.  A collation leaves
    // alone what it would not change (`restat`), so that only the
    // compiles a changed import concerns run again.
    if modules {
        proof {
            table::lemma_pushed(start, done, "cxx_scan"@, table::own(), scan);
            done = done.push(table::rule("cxx_scan"@, table::own(), scan));
        }
        push_rule(&mut out, "cxx_scan", "$command", &deps);
        proof {
            let restat = seq![table::set("restat"@, seq![table::Piece::Text("1"@)])];
            table::lemma_pushed(start, done, "cxx_collate"@, table::own(), restat);
            done = done.push(table::rule("cxx_collate"@, table::own(), restat));
        }
        push_rule(&mut out, "cxx_collate", "$command", "  restat = 1\n");
    }

    proof {
        table::lemma_pushed(start, done, "cxx_archive"@, table::archiving(runner@), lines);
        done = done.push(table::rule("cxx_archive"@, table::archiving(runner@), lines));
    }
    push_rule(&mut out, "cxx_archive", &archive, inputs);
    proof {
        table::lemma_pushed(start, done, "link_executable"@, table::own(), lines);
        done = done.push(table::rule("link_executable"@, table::own(), lines));
    }
    push_rule(&mut out, "link_executable", "$command", inputs);
    proof {
        assert(done =~= table::rules(dialect, assembly, modules, by_line, runner@));
        if runner@.len() > 0 {
            table::lemma_section(start, mode, dialect, assembly, modules, by_line, runner@);
        }
    }
    Ok(out)
}

spec fn has_delimiter(text: Seq<char>) -> bool {
    let bytes = vstd::utf8::encode_utf8(text);
    exists|i: int| 0 <= i < bytes.len() && !crate::depfile::path_byte(#[trigger] bytes[i])
}

spec fn split_path(path: Utf8PathBuf) -> bool {
    has_delimiter(path_text(path))
}

spec fn define_prefix(flag: Seq<char>, prefix: u8) -> bool {
    let bytes = vstd::utf8::encode_utf8(flag);
    bytes.len() >= 2 && bytes[0] == prefix && bytes[1] == b'D'
}

spec fn bare_define(flag: Seq<char>) -> bool {
    flag == "/D"@ || flag == "-D"@
}

spec fn path_option(flag: Seq<char>) -> bool {
    ||| flag == "/I"@ || flag == "-I"@
    ||| flag == "/AI"@ || flag == "-AI"@
    ||| flag == "/FI"@ || flag == "-FI"@
    ||| flag == "/external:I"@ || flag == "-external:I"@
    ||| flag == "/imsvc"@ || flag == "-imsvc"@
    ||| flag == "/winsysroot"@ || flag == "-winsysroot"@
    ||| flag == "/winsdkdir"@ || flag == "-winsdkdir"@
    ||| flag == "/vctoolsdir"@ || flag == "-vctoolsdir"@
    ||| flag == "/diasdkdir"@ || flag == "-diasdkdir"@
    ||| flag == "/resource-dir"@ || flag == "-resource-dir"@
    ||| flag == "/vfsoverlay"@ || flag == "-vfsoverlay"@
    ||| flag == "/-vfsoverlay"@ || flag == "--vfsoverlay"@
    ||| flag == "/Xclang"@ || flag == "-Xclang"@
}

/// Adjacent tokens for which treating the second as a fresh option
/// could hide a path or mistake a macro body for one.
spec fn takes_operand(option: Seq<char>, arg: Seq<char>) -> bool {
    let bytes = vstd::utf8::encode_utf8(arg);
    ||| bare_define(option) && (bytes.len() == 0 || (bytes[0] != b'/' && bytes[0] != b'-'))
    ||| option == "-fdebug-compilation-dir"@
    ||| path_option(option) && (define_prefix(arg, b'/') || arg == "-fdebug-compilation-dir"@)
}

spec fn operand(flags: Seq<String>, i: int) -> bool
    decreases i,
{
    &&& 0 < i < flags.len()
    &&& !operand(flags, i - 1)
    &&& takes_operand(flags[i - 1]@, flags[i]@)
}

spec fn split_flag(dialect: Dialect, flags: Seq<String>, i: int) -> bool {
    let text = flags[i]@;
    &&& has_delimiter(text)
    &&& !define_prefix(text, b'-')
    &&& dialect is Msvc ==> if operand(flags, i) {
        !bare_define(flags[i - 1]@)
    } else {
        !define_prefix(text, b'/')
    }
}

spec fn split_flags(dialect: Dialect, flags: Seq<String>) -> bool {
    exists|i: int| 0 <= i < flags.len() && #[trigger] split_flag(dialect, flags, i)
}

/// Whether the known paths or potential path flags contain a delimiter
/// outside the depfile alphabet. The precompile's own header takes
/// precedence over any header the compile would otherwise consume.
pub closed spec fn translation_needed(dialect: Dialect, action: BuildAction) -> bool {
    match action {
        BuildAction::Compile(c) => {
            ||| split_path(c.compiler)
            ||| split_path(c.source)
            ||| split_path(c.object)
            ||| exists|i: int| 0 <= i < c.header_units@.len()
                && split_path(#[trigger] c.header_units@[i])
            ||| c.header_map matches Some(map) && split_path(map.file)
            ||| c.depfile matches Some(p) && split_path(p)
            ||| c.sysroot matches Some(root) && split_path(root.path)
            ||| c.mode matches CompileMode::SyntaxOnly { stamp } && split_path(stamp)
            ||| c.mode matches CompileMode::Scan { report, .. } && split_path(report)
            ||| match (c.mode, c.pch) {
                (CompileMode::Precompile(pch), _) | (_, Some(PchUse::Binary(pch))) => {
                    ||| split_path(pch.artifact)
                    ||| split_path(pch.header)
                    ||| pch.stub matches Some(p) && split_path(p)
                },
                (_, Some(PchUse::Text(p))) => split_path(p),
                _ => false,
            }
            ||| exists|i: int| 0 <= i < c.arguments.include_dirs@.len()
                && split_path(#[trigger] c.arguments.include_dirs@[i])
            ||| exists|i: int| 0 <= i < c.arguments.system_include_dirs@.len()
                && split_path(#[trigger] c.arguments.system_include_dirs@[i])
            ||| split_flags(dialect, c.arguments.provider_flags@)
            ||| split_flags(dialect, c.arguments.extra_flags@)
        },
        BuildAction::Assemble(a) => {
            ||| split_path(a.assembler)
            ||| split_path(a.source)
            ||| split_path(a.object)
            ||| a.depfile matches Some(p) && split_path(p)
            ||| a.sysroot matches Some(root) && split_path(root.path)
            ||| exists|i: int| 0 <= i < a.include_dirs@.len()
                && split_path(#[trigger] a.include_dirs@[i])
        },
        _ => false,
    }
}

fn unreadable(text: &str) -> (split: bool)
    ensures
        split == has_delimiter(text@),
{
    let bytes = text.as_bytes();
    for &byte in input: bytes
        invariant
            bytes@ == text.spec_bytes(),
            forall|i: int| 0 <= i < input.index()
                ==> crate::depfile::path_byte(#[trigger] bytes@[i]),
    {
        if crate::depfile::splits_path(byte) {
            return true;
        }
    }
    false
}

fn path_splits(path: &Utf8PathBuf) -> (split: bool)
    ensures
        split == split_path(*path),
{
    unreadable(path_str(path))
}

fn include_splits(dirs: &[Utf8PathBuf]) -> (split: bool)
    ensures
        split == exists|i: int| 0 <= i < dirs.len() && split_path(#[trigger] dirs@[i]),
{
    for dir in seen: dirs
        invariant
            forall|i: int| 0 <= i < seen.index() ==> !split_path(#[trigger] dirs@[i]),
    {
        if path_splits(dir) {
            return true;
        }
    }
    false
}

fn path_argument(option: &str) -> (takes: bool)
    ensures
        takes == path_option(option@),
{
    [
        "/I", "-I", "/AI", "-AI", "/FI", "-FI", "/external:I", "-external:I",
        "/imsvc", "-imsvc", "/winsysroot", "-winsysroot", "/winsdkdir", "-winsdkdir",
        "/vctoolsdir", "-vctoolsdir", "/diasdkdir", "-diasdkdir", "/resource-dir", "-resource-dir",
        "/vfsoverlay", "-vfsoverlay", "/-vfsoverlay", "--vfsoverlay", "/Xclang", "-Xclang",
    ].contains(&option)
}

fn flag_splits(dialect: Dialect, flags: &[String]) -> (split: bool)
    ensures
        split == split_flags(dialect, flags@),
{
    let mut consumed = false;
    let mut i = 0;
    while i < flags.len()
        invariant
            i <= flags.len(),
            consumed == (dialect is Msvc && operand(flags@, i - 1)),
            forall|j: int| 0 <= j < i ==> !(#[trigger] split_flag(dialect, flags@, j)),
        decreases flags.len() - i,
    {
        let flag = flags[i].as_str();
        let bytes = flag.as_bytes();
        let dash_d = bytes.len() >= 2 && bytes[0] == b'-' && bytes[1] == b'D';
        let mut define = dash_d;
        if matches!(dialect, Dialect::Msvc) {
            // A path operand like /Data=SDK/inc;v2 can look like a define.
            // A consumed operand cannot itself take the next argument.
            let previous = if i > 0 && !consumed { flags[i - 1].as_str() } else { "" };
            let slash_d = bytes.len() >= 2 && bytes[0] == b'/' && bytes[1] == b'D';
            let macro_body = (previous == "/D" || previous == "-D")
                && (bytes.is_empty() || (bytes[0] != b'/' && bytes[0] != b'-'));
            consumed = macro_body || previous == "-fdebug-compilation-dir"
                || ((slash_d || flag == "-fdebug-compilation-dir") && path_argument(previous));
            define = dash_d || macro_body || (slash_d && !consumed);
        }
        if !define && unreadable(flag) {
            assert(split_flag(dialect, flags@, i as int));
            return true;
        }
        i += 1;
    }
    false
}

/// Route paths that Ninja can split through its line-based reader.
/// Only the compiler knows the remaining headers, so gcc-mode edges
/// also check the depfile itself after a successful compile.
fn depfile_needs_translation(dialect: Dialect, action: &BuildAction) -> (translate: bool)
    ensures
        translate == translation_needed(dialect, *action),
{
    match action {
        BuildAction::Compile(compile) => {
            let stamp = match &compile.mode {
                CompileMode::SyntaxOnly { stamp: output }
                | CompileMode::Scan { report: output, .. } => Some(output),
                CompileMode::Object | CompileMode::Precompile(_) | CompileMode::HeaderUnit { .. } => None,
            };
            let pch = match (&compile.mode, &compile.pch) {
                (CompileMode::Precompile(pch), _) | (_, Some(PchUse::Binary(pch))) => {
                    path_splits(&pch.header) || path_splits(&pch.artifact)
                        || matches!(&pch.stub, Some(p) if path_splits(p))
                }
                (_, Some(PchUse::Text(header))) => path_splits(header),
                (_, None) => false,
            };
            pch || path_splits(&compile.source) || path_splits(&compile.object)
                || path_splits(&compile.compiler)
                || matches!(&compile.depfile, Some(p) if path_splits(p))
                || matches!(stamp, Some(p) if path_splits(p))
                || matches!(&compile.sysroot, Some(root) if path_splits(&root.path))
                || include_splits(&compile.arguments.include_dirs)
                || include_splits(&compile.header_units)
                || matches!(&compile.header_map, Some(map) if path_splits(&map.file))
                || include_splits(&compile.arguments.system_include_dirs)
                || flag_splits(dialect, &compile.arguments.provider_flags)
                || flag_splits(dialect, &compile.arguments.extra_flags)
        },
        BuildAction::Assemble(assemble) => {
            path_splits(&assemble.source) || path_splits(&assemble.object)
                || path_splits(&assemble.assembler)
                || matches!(&assemble.depfile, Some(p) if path_splits(p))
                || matches!(&assemble.sysroot, Some(root) if path_splits(&root.path))
                || include_splits(&assemble.include_dirs)
        },
        BuildAction::Archive(_) | BuildAction::Link(_) | BuildAction::Collate(_) => false,
    }
}

/// Files the writer requests for this action. Only a clang-cl depfile
/// can disappear when the writer switches to `/showIncludes`.
fn action_products(dialect: Dialect, action: &BuildAction) -> (files: Vec<&Utf8PathBuf>)
    ensures
        ({
            let written = crate::statement::shown(*action, translation_needed(dialect, *action));
            paths(files@) == edge_outputs(written) + optional(edge_depfile(dialect, written))
                + written_beside(written)
        }),
{
    let fallback = matches!(dialect, Dialect::Msvc)
        && matches!(action, BuildAction::Compile(c)
            if c.clang_depfile && !keeps_depfile(&c.mode))
        && depfile_needs_translation(dialect, action);
    action.products_for(dialect, fallback)
}

/// Products the Ninja edges request, including files written beside
/// each edge and depfiles only where the selected mode writes one.
pub open spec fn product_rows<'a>(
    dialect: Dialect, actions: Seq<BuildAction>,
) -> Seq<Seq<&'a camino::Utf8Path>> {
    actions.map_values(|action: BuildAction| {
        let written = crate::statement::shown(action, translation_needed(dialect, action));
        cabin_build::gc::product_paths(edge_outputs(written) + optional(edge_depfile(dialect, written))
            + written_beside(written))
    })
}

/// Files garbage collection must record for this plan, in action order.
pub fn plan_products(graph: &BuildGraph) -> (files: std::vec::IntoIter<&camino::Utf8Path>)
    ensures
        files.decrease() is Some,
        files.remaining() == product_rows(graph.dialect, graph.actions@).flatten_alt(),
{
    let files = cabin_build::gc::plan_products(graph, action_products);
    proof {
        let rows = choose|rows: Seq<Vec<&Utf8PathBuf>>| #[trigger] cabin_build::gc::supplied(
            graph.dialect, graph.actions@, action_products, rows, files.remaining());
        let expected = product_rows(graph.dialect, graph.actions@);
        assert forall|i: int| 0 <= i < graph.actions@.len() implies
            cabin_build::gc::product_paths(paths(#[trigger] rows[i]@)) == expected[i] by {
            assert(action_products.ensures((graph.dialect, &graph.actions@[i]), rows[i]));
        }
        assert(rows.map_values(|row: Vec<&Utf8PathBuf>|
            cabin_build::gc::product_paths(paths(row@))) =~= expected);
    }
    files
}

fn through(runner: &str, verb: &str, file: &Utf8PathBuf, argv: Vec<String>) -> (out: Vec<String>)
    ensures words(out@) =~= seq![runner@, verb@, path_text(*file), "--"@] + words(argv@),
{
    let mut out = vec![runner.to_owned(), verb.to_owned(), path_str(file).to_owned(), "--".to_owned()];
    let mut argv = argv;
    out.append(&mut argv);
    out
}

/// The helper for a step that can fail after it wrote its output.  Without its
/// first output Ninja runs the step again whatever its command is.  Otherwise
/// it would keep that output once the flags of the last success are back.
///
/// A compile that also writes a compiled interface removes its object first,
/// because GCC writes the interface before its last errors.  A link does not
/// remove the program first, since MSVC links into the old one.  Other compiles
/// and assemblies need no helper if they have a depfile: Ninja then records the
/// time of their object, and the compiler removes that of a failed run.
spec fn guard(edge: LoweredAction) -> Option<Seq<char>> {
    if edge.outputs.len() == 0 {
        None
    } else if edge.kind is LinkExecutable || edge.kind is Assemble && edge.depfile is None {
        Some("discard"@)
    } else if (edge.kind is CompileC || edge.kind is CompileCpp)
        && (edge.dyndep is Some || edge.outputs.len() > 1) {
        Some("recreate"@)
    } else {
        None
    }
}

fn guard_verb(edge: &LoweredAction) -> (verb: Option<&'static str>)
    ensures
        match verb {
            Some(verb) => guard(*edge) == Some(verb@),
            None => guard(*edge) is None,
        },
{
    if edge.outputs.is_empty() {
        None
    } else if matches!(edge.kind, LoweredActionKind::LinkExecutable)
        || matches!(edge.kind, LoweredActionKind::Assemble) && edge.depfile.is_none() {
        Some("discard")
    } else if matches!(edge.kind, LoweredActionKind::CompileC | LoweredActionKind::CompileCpp)
        && (edge.dyndep.is_some() || edge.outputs.len() > 1) {
        Some("recreate")
    } else {
        None
    }
}

/// The guard, then what reports dependencies to Ninja, outside the stream
/// that the last one captures: only the scanner's stdout.
spec fn runner_prefix(edge: LoweredAction, runner: Seq<char>, translate: bool) -> Seq<Seq<char>> {
    let guard = match guard(edge) {
        Some(verb) => seq![runner, verb, path_text(edge.outputs[0]), "--"@],
        None => seq![],
    };
    let deps = match edge.depfile {
        Some(path) => seq![runner, if translate { "depfile"@ } else { "gcc-depfile"@ },
            path_text(path), "--"@],
        None => seq![],
    };
    let capture = match edge.stdout {
        Some(path) => seq![runner, "capture"@, path_text(path), "--"@],
        None => seq![],
    };
    guard + deps + capture
}

spec fn runner_words(edge: LoweredAction, runner: Seq<char>, translate: bool) -> Seq<Seq<char>> {
    runner_prefix(edge, runner, translate) + words(edge.command@)
}

fn runner_argv(edge: &LoweredAction, runner: &str, translate: bool, command: Vec<String>) -> (out: Vec<String>)
    ensures
        words(out@) == runner_prefix(*edge, runner@, translate) + words(command@),
        edge.stdout is None && edge.depfile is None && guard(*edge) is None ==> out@ == command@,
{
    let mut argv = command;
    if let Some(file) = &edge.stdout {
        argv = through(runner, "capture", file, argv);
    }
    if let Some(depfile) = &edge.depfile {
        let verb = if translate { "depfile" } else { "gcc-depfile" };
        argv = through(runner, verb, depfile, argv);
    }
    if let Some(verb) = guard_verb(edge) {
        argv = through(runner, verb, &edge.outputs[0], argv);
    }
    argv
}

spec fn bound_command(
    edge: LoweredAction, dialect: Dialect, translate: bool,
    line: Result<String, NinjaError>, files: Seq<(Variable, String)>,
    result: Result<Vec<(Variable, String)>, NinjaError>,
) -> bool {
    match line {
        Err(e) => result == Err(e),
        Ok(value) => result matches Ok(bindings) && named(edge.kind, bindings@)
            == command_pairs(edge, dialect, translate, value@, files),
    }
}

/// Quote the actual invocation for the host. For long commands whose
/// driver supports it, quote the invocation with a response file instead.
#[verifier::prophetic]
spec fn launch<Q: Fn(&[String]) -> Result<String, NinjaError>>(
    action: BuildAction, edge: LoweredAction, dialect: Dialect, translate: bool,
    windows: bool, limit: usize, quote: Q,
    argv: Seq<Seq<char>>, files: Seq<(Variable, String)>,
    result: Result<Vec<(Variable, String)>, NinjaError>,
) -> bool {
    exists|args: &[String], line: Result<String, NinjaError>| {
        &&& #[trigger] quote.ensures((args,), line)
        &&& words(args@) == argv
        &&& if line matches Ok(inline) && can_use_response(action, edge, dialect, windows)
            && vstd::utf8::encode_utf8(inline@).len() > limit {
            exists|rsp: ResponseCommand, actual: &[String], printed: Result<String, NinjaError>| {
                &&& #[trigger] uses_response(action, edge, dialect, windows, rsp)
                &&& #[trigger] quote.ensures((actual,), printed)
                &&& words(actual@) == argv.take(argv.len() - edge.command@.len()) + words(rsp.argv@)
                &&& edge.stdout is None && edge.depfile is None && guard(edge) is None ==> actual@
                    == rsp.argv@
                &&& bound_command(edge, dialect, translate, printed, rsp.bindings@, result)
            }
        } else {
            bound_command(edge, dialect, translate, line, files, result)
        }
    }
}

spec fn dyndep_output(path: Utf8PathBuf) -> bool {
    !crate::escape::has_bad(path_text(path)) && !crate::escape::has_pipe(path_text(path))
}

/// An installation reads interface scan prerequisites after Ninja exits.
/// The translated runner reports them on stdout and keeps the original
/// depfile, even when an unexpected delimiter would force a fallback.
spec fn translate_edge(graph: &BuildGraph, action: BuildAction) -> bool {
    ||| translation_needed(graph.dialect, action)
    ||| !graph.exports@.is_empty() && graph.dialect is GnuLike
        && (action matches BuildAction::Compile(c) && c.mode is Scan
            && !c.clang_depfile && c.depfile.is_some()
            && (c.modules matches Some(m) && m.interface.is_some()))
}

/// A statement read back with the command bindings chosen for this
/// action's actual depfile mode, host and inline command limit.
#[verifier::prophetic]
spec fn graph_edge<Q, R>(
    graph: &BuildGraph, runner: &str, host: (bool, usize), shell: Q, request: R,
    action: BuildAction, edge: LoweredAction, bindings: Seq<(Variable, String)>,
) -> bool where
    Q: Fn(&[String]) -> Result<String, NinjaError>,
    R: Fn(&CollateAction) -> (String, String),
{
    let dialect = graph.dialect;
    let translated = translate_edge(graph, action);
    let form = shown(action, translated);
    &&& lowerable(dialect, form)
    &&& lowers_with_description(dialect, form, edge)
    &&& exists|values: Vec<(Variable, String)>|
        #[trigger] host_bindings.ensures(
            (&form, &edge, dialect, (runner, translated), host, shell, request), Ok(values),
        ) && values@ == bindings
    &&& spelled(edge, bindings)
}

#[verifier::prophetic]
spec fn graph_edges<Q, R>(
    graph: &BuildGraph, runner: &str, host: (bool, usize), shell: Q, request: R,
    actions: Seq<BuildAction>, edges: Seq<LoweredAction>, bindings: Seq<Seq<(Variable, String)>>,
) -> bool where
    Q: Fn(&[String]) -> Result<String, NinjaError>,
    R: Fn(&CollateAction) -> (String, String),
{
    &&& edges.len() == actions.len()
    &&& bindings.len() == actions.len()
    &&& forall|i: int| 0 <= i < actions.len() ==> #[trigger] graph_edge(
        graph, runner, host, shell, request, actions[i], edges[i], bindings[i],
    )
}

#[verifier::prophetic]
spec fn graph_refusal<Q, R>(
    graph: &BuildGraph, runner: &str, host: (bool, usize), shell: Q, request: R,
    action: BuildAction, error: NinjaError,
) -> bool where
    Q: Fn(&[String]) -> Result<String, NinjaError>,
    R: Fn(&CollateAction) -> (String, String),
{
    let dialect = graph.dialect;
    let translated = translate_edge(graph, action);
    let form = shown(action, translated);
    if lowerable(dialect, form) {
        exists|edge: LoweredAction| {
            let args = (&form, &edge, dialect, (runner, translated), host, shell, request);
            &&& #[trigger] lowers_with_description(dialect, form, edge)
            &&& host_bindings.ensures(args, Err(error))
                || exists|values: Vec<(Variable, String)>|
                    #[trigger] host_bindings.ensures(args, Ok(values))
                        && statement_refused(edge, values@, error)
        }
    } else {
        (form, error) matches (BuildAction::Compile(compile), NinjaError::Unlowerable(reason))
            && refuses(reason, dialect, compile)
    }
}

/// The tracing scope, POSIX shell quoter and collation encoder must
/// accept every input. Only the last two supply bytes to the writer.
fn write_graph_statements<G, S, Q, R>(
    out: &mut String, graph: &BuildGraph, runner: &str, host: (bool, usize),
    scope: S, shell: Q, request: R,
) -> (r: Result<(), NinjaError>) where
    S: Fn() -> G,
    Q: Fn(&[String]) -> Result<String, NinjaError> + Copy,
    R: Fn(&CollateAction) -> (String, String) + Copy,
    requires
        scope.requires(()),
        forall|args: &[String]| shell.requires((args,)),
        forall|collate: &CollateAction| request.requires((collate,)),
    ensures
        graph.dialect is Msvc && host.0 && r is Ok ==> windows::emitted(
            graph.actions@, host.1, final(out)@.skip(old(out)@.len() as int),
        ),
        r is Ok ==> exists|edges: Seq<LoweredAction>, bindings: Seq<Seq<(Variable, String)>>| {
            &&& #[trigger] graph_edges(
                graph, runner, host, shell, request, graph.actions@, edges, bindings,
            )
            &&& forall|i: int| 0 <= i < edges.len() ==> #[trigger] resolved(
                statement_of(edges[i], bindings[i]), named(edges[i].kind, bindings[i]),
            )
            &&& placements_written(graph.actions@, edges)
            &&& plans_written(graph.actions@, edges)
            &&& writes_apart(graph.actions@, edges)
            &&& reads_as_statements(
                final(out)@.skip(old(out)@.len() as int), edges, bindings,
            )
            &&& final(out)@ == old(out)@ + statements_text(edges, bindings)
        },
        r matches Err(error) ==> exists|
            i: int, edges: Seq<LoweredAction>, bindings: Seq<Seq<(Variable, String)>>,
        | {
            &&& 0 <= i < graph.actions.len()
            &&& graph.dialect is Msvc && host.0 ==> !windows::accepted(graph.actions@[i], host.1)
            &&& #[trigger] graph_edges(
                graph, runner, host, shell, request, graph.actions@.take(i), edges, bindings,
            )
            &&& graph_refusal(graph, runner, host, shell, request, graph.actions@[i], error)
        },
{
    let dialect = graph.dialect;
    let translate = |action: &BuildAction| -> (t: bool)
        ensures
            t == translate_edge(graph, *action),
            shown(*action, t) == shown(*action, translation_needed(dialect, *action)),
    {
        depfile_needs_translation(dialect, action)
            || (!graph.exports.is_empty() && matches!(dialect, Dialect::GnuLike)
                && matches!(action, BuildAction::Compile(c) if matches!(c.mode, CompileMode::Scan { .. })
                    && !c.clang_depfile && c.depfile.is_some()
                    && matches!(&c.modules, Some(m) if m.interface.is_some())))
    };
    let bind = |action: &BuildAction, edge: &LoweredAction, t: bool|
        -> (result: Result<Vec<(Variable, String)>, NinjaError>)
        ensures host_bindings.ensures((action, edge, dialect, (runner, t), host, shell, request), result),
    {
        host_bindings(action, edge, dialect, (runner, t), host, shell, request)
    };
    let result = write_statements(out, dialect, &graph.actions, scope, translate, bind);
    proof {
        if dialect is Msvc && host.0 {
            windows::lemma_commands(
                graph.actions@, out@.skip(old(out)@.len() as int), runner, host.1,
                translate, bind, shell, request,
            );
        }
        assert forall|actions: Seq<BuildAction>, edges: Seq<LoweredAction>,
            bindings: Seq<Seq<(Variable, String)>>|
            #[trigger] written(dialect, translate, bind, actions, edges, bindings)
                && described(dialect, actions, edges) implies
            graph_edges(graph, runner, host, shell, request, actions, edges, bindings) by {
            assert forall|i: int| 0 <= i < actions.len() implies #[trigger] graph_edge(
                graph, runner, host, shell, request, actions[i], edges[i], bindings[i],
            ) by {
                assert(edge_written(dialect, translate, bind, actions[i], edges[i], bindings[i]));
            }
        }
        assert forall|action: BuildAction, error: NinjaError|
            #[trigger] edge_refused(dialect, translate, bind, action, error) implies
            graph_refusal(graph, runner, host, shell, request, action, error) by {}
    }
    result
}

spec fn no_dyndep(bindings: Seq<(Variable, String)>) -> bool {
    forall|i: int| 0 <= i < bindings.len() ==> !((#[trigger] bindings[i]).0 is Dyndep)
}

/// The edge binds a command, and as `dyndep` nothing but its own.
spec fn settled(edge: LoweredAction, bindings: Seq<(Variable, String)>) -> bool {
    &&& table::binds_command(bindings)
    &&& forall|i: int| 0 <= i < bindings.len() && (#[trigger] bindings[i]).0 is Dyndep
        ==> (edge.dyndep matches Some(path) && bindings[i].1@ == path_text(path))
}

/// A launch that succeeds settles the edge.
#[verifier::spinoff_prover]
proof fn lemma_launch_settles<Q: Fn(&[String]) -> Result<String, NinjaError>>(
    action: BuildAction, edge: LoweredAction, dialect: Dialect, translate: bool, windows: bool, limit: usize, quote: Q,
    argv: Seq<Seq<char>>, files: Seq<(Variable, String)>, values: Vec<(Variable, String)>,
)
    requires
        launch(action, edge, dialect, translate, windows, limit, quote, argv, files, Ok(values)),
        no_dyndep(files),
    ensures settled(edge, values@),
{
    hide(command_pairs);
    hide(can_use_response);
    hide(uses_response);
    hide(settled);
    hide(named);
    hide(words);
    hide(vstd::utf8::encode_utf8);
    hide(no_dyndep);
    assert forall|line: Result<String, NinjaError>|
        #[trigger] bound_command(edge, dialect, translate, line, files, Ok(values)) implies settled(edge, values@) by {
        lemma_pairs_settle(edge, dialect, translate, line.unwrap()@, files, values@);
    }
    assert forall|rsp: ResponseCommand, line: Result<String, NinjaError>|
        #[trigger] uses_response(action, edge, dialect, windows, rsp)
            && #[trigger] bound_command(edge, dialect, translate, line, rsp.bindings@, Ok(values))
            implies settled(edge, values@) by {
        lemma_response_without_dyndep(action, edge, dialect, windows, rsp);
        lemma_pairs_settle(edge, dialect, translate, line.unwrap()@, rsp.bindings@, values@);
    }
}

proof fn lemma_response_without_dyndep(
    action: BuildAction, edge: LoweredAction, dialect: Dialect, windows: bool, rsp: ResponseCommand,
)
    requires uses_response(action, edge, dialect, windows, rsp),
    ensures no_dyndep(rsp.bindings@),
{
}

proof fn lemma_pairs_settle(
    edge: LoweredAction, dialect: Dialect, translate: bool, command: Seq<char>, files: Seq<(Variable, String)>,
    bindings: Seq<(Variable, String)>,
)
    requires
        named(edge.kind, bindings) == command_pairs(edge, dialect, translate, command, files),
        no_dyndep(files),
    ensures settled(edge, bindings),
{
    let k = if edge.dyndep is Some { 1int } else { 0int };
    let name = variable_text(edge.kind, Variable::Command);
    assert(command_pairs(edge, dialect, translate, command, files)[k] == (name, command));
    assert(command_pairs(edge, dialect, translate, command, files).len() > k);
    assert(named(edge.kind, bindings).len() == bindings.len());
    assert(named(edge.kind, bindings)[k] == (variable_text(edge.kind, bindings[k].0), bindings[k].1@));
    lemma_variable_is_name(edge.kind, bindings[k].0);
    bindings.lemma_filter_contains(|b: (Variable, String)| b.0 is Command, k);
    let pairs = command_pairs(edge, dialect, translate, command, files);
    reveal_strlit("dyndep"); reveal_strlit("depfile"); reveal_strlit("deps"); reveal_strlit("msvc_deps_prefix");
    reveal_strlit("description"); reveal_strlit("command"); reveal_strlit("checkcmd"); reveal_strlit("archivecmd");
    assert("dyndep"@.len() == 6 && "depfile"@.len() == 7 && "deps"@.len() == 4 && "msvc_deps_prefix"@.len() == 16
        && "description"@.len() == 11 && "command"@.len() == 7 && "checkcmd"@.len() == 8 && "archivecmd"@.len() == 10);
    assert forall|i: int| 0 <= i < files.len() implies (#[trigger] named(edge.kind, files)[i]).0 != "dyndep"@ by {
        assert(named(edge.kind, files)[i].0 == variable_text(edge.kind, files[i].0));
        lemma_dyndep_name(edge.kind, files[i].0);
    }
    assert forall|i: int| 0 <= i < pairs.len() && (#[trigger] pairs[i]).0 == "dyndep"@ implies i == 0 && edge.dyndep is Some by {
        let front = pairs.len() - 1 - files.len();
        if front <= i < pairs.len() - 1 { assert(pairs[i] == named(edge.kind, files)[i - front]); }
    }
    assert forall|i: int| 0 <= i < bindings.len() && (#[trigger] bindings[i]).0 is Dyndep
        implies (edge.dyndep matches Some(path) && bindings[i].1@ == path_text(path)) by {
        assert(named(edge.kind, bindings)[i] == (variable_text(edge.kind, bindings[i].0), bindings[i].1@));
        assert(pairs[i].0 == "dyndep"@);
    }
}

proof fn lemma_dyndep_name(kind: LoweredActionKind, variable: Variable)
    ensures variable_text(kind, variable) == "dyndep"@ <==> variable is Dyndep,
{
    reveal_strlit("command"); reveal_strlit("checkcmd"); reveal_strlit("archivecmd"); reveal_strlit("dyndep");
    reveal_strlit("depfile"); reveal_strlit("deps"); reveal_strlit("msvc_deps_prefix"); reveal_strlit("rspfile");
    reveal_strlit("rspfile_content"); reveal_strlit("rsp_file"); reveal_strlit("rsp_head"); reveal_strlit("rsp_tail");
    reveal_strlit("description");
    let name = variable_text(kind, variable);
    assert("dyndep"@.len() == 6 && name.len() == 6 ==> variable is Dyndep);
}

#[verifier::spinoff_prover]
proof fn lemma_edge_settled<Q, R>(
    form: BuildAction, edge: LoweredAction, dialect: Dialect, run: (&str, bool), host: (bool, usize), quote: Q, request: R,
    values: Vec<(Variable, String)>,
) where
    Q: Fn(&[String]) -> Result<String, NinjaError>,
    R: Fn(&CollateAction) -> (String, String),
    requires
        lowers(dialect, form, edge),
        edge_bindings.ensures((&form, &edge, dialect, run, host, quote, request), Ok(values)),
    ensures settled(edge, values@),
{
    hide(launch);
    hide(lowers);
    hide(settled);
    hide(runner_words);
    hide(dyndep_output);
    assert forall|argv: Seq<Seq<char>>, files: Seq<(Variable, String)>|
        #[trigger] launch(form, edge, dialect, run.1, host.0, host.1, quote, argv, files, Ok(values)) && no_dyndep(files)
        implies settled(edge, values@) by {
        lemma_launch_settles(form, edge, dialect, run.1, host.0, host.1, quote, argv, files, values);
    }
}

/// Every edge the writer emits is settled.
#[verifier::spinoff_prover]
proof fn lemma_settled<Q, R>(
    graph: &BuildGraph, runner: &str, host: (bool, usize), shell: Q, request: R,
    action: BuildAction, edge: LoweredAction, bindings: Seq<(Variable, String)>,
) where
    Q: Fn(&[String]) -> Result<String, NinjaError>,
    R: Fn(&CollateAction) -> (String, String),
    requires
        graph_edge(graph, runner, host, shell, request, action, edge, bindings),
    ensures
        settled(edge, bindings),
{
    hide(lowers);
    hide(settled);
    hide(spelled);
    let dialect = graph.dialect;
    let translated = translate_edge(graph, action);
    let form = shown(action, translated);
    let values = choose|values: Vec<(Variable, String)>|
        #[trigger] host_bindings.ensures(
            (&form, &edge, dialect, (runner, translated), host, shell, request), Ok(values),
        ) && values@ == bindings;
    if host.0 {
        lemma_edge_settled(form, edge, dialect, (runner, translated), host, windows_join, request, values);
    } else {
        lemma_edge_settled(form, edge, dialect, (runner, translated), host, shell, request, values);
    }
}

/// The value Ninja finds for a `dyndep` the edge binds is one of its
/// inputs; Ninja refuses one that is not. No rule or file variable here
/// is named `dyndep`, so an edge that binds none has none.
spec fn dyndep_is_input(statement: Statement, file: spec_fn(Seq<char>) -> Seq<char>) -> bool {
    let env = edge_env(statement.bindings, file);
    binds(statement.bindings, "dyndep"@)
        ==> eval_paths(statement.line.order_only, env).contains(env("dyndep"@))
}

/// What a bound name holds on an edge is one of the values supplied.
proof fn lemma_holds_supplied(
    supplied: Seq<(Seq<char>, Seq<char>)>, file: spec_fn(Seq<char>) -> Seq<char>, name: Seq<char>,
) -> (i: int)
    requires
        binds(bound(supplied), name),
    ensures
        0 <= i < supplied.len(),
        supplied[i] == (name, edge_env(bound(supplied), file)(name)),
    decreases supplied.len(),
{
    let pairs = bound(supplied);
    let last = supplied.last();
    lemma_eval_units(last.1, false, file);
    if last.0 == name {
        supplied.len() - 1
    } else {
        let front = supplied.drop_last();
        assert(pairs.drop_last() =~= bound(front));
        let k = choose|k: int| 0 <= k < pairs.len() && (#[trigger] pairs[k]).0 == name;
        assert(bound(front)[k].0 == name);
        lemma_holds_supplied(front, file, name)
    }
}

proof fn lemma_dyndep_is_input(edge: LoweredAction, bindings: Seq<(Variable, String)>, file: spec_fn(Seq<char>) -> Seq<char>)
    requires
        settled(edge, bindings), spelled(edge, bindings), file(pipe_name()) == seq!['|'],
    ensures
        dyndep_is_input(statement_of(edge, bindings), file),
{
    hide(table::binds_command);
    let statement = statement_of(edge, bindings);
    let supplied = named(edge.kind, bindings);
    assert(paths_of(statement, edge, file));
    if binds(statement.bindings, "dyndep"@) {
        let i = lemma_holds_supplied(supplied, file, "dyndep"@);
        assert(supplied[i] == (variable_text(edge.kind, bindings[i].0), bindings[i].1@));
        lemma_dyndep_name(edge.kind, bindings[i].0);
        assert(dyndep_texts(edge)[0] == bindings[i].1@);
    }
}

/// `text` is a whole `build.ninja` for `graph`. From its first line to
/// its last, in enough turns of its loop, Ninja reads every rule, then an
/// edge for each action in order, then the default outputs. It takes the
/// rules, and the defaults are those paths. If the planner found no
/// conflict, no path is written twice, as spelled.
///
/// Each edge runs the command bound for its action. That is so whatever
/// the file's variables and `$out` hold, so also for those Ninja has. A
/// `dyndep` an edge binds is an input of that edge.
///
/// Where the planner placed the object of a source in the archive or link
/// of its target, the edges do too: one makes the object from that source,
/// and the target's takes it in. Where the graph's actions hold the plan
/// of a request, the edges are those of its targets, in the plan's order and
/// made from the request. If the plan is clean, that covers each source
/// the targets need (`cabin_build::planner::fulfills` says what of a request
/// the planner's proof covers).
///
/// Not part of this: that two spellings Ninja takes for one file, such as
/// `o` and `./o`, are not both written, that an edge names each default
/// output, and that the defaults ask for what a request selects. That the
/// graph holds the plan of the request, and a clean one, rests on the plain
/// code that hands it over.
#[verifier::prophetic]
spec fn whole<Q, R>(
    text: Seq<char>, graph: &BuildGraph, quoted: Seq<char>, runner: &str, host: (bool, usize), shell: Q, request: R,
) -> bool where
    Q: Fn(&[String]) -> Result<String, NinjaError>,
    R: Fn(&CollateAction) -> (String, String),
{
    let rules = table::every(
        graph.dialect, assembling(graph.actions@), uses_modules(graph.actions@), host.0 && graph.dialect is Msvc, quoted,
    );
    let defaults = texts(graph.default_outputs@);
    &&& table::distinct(rules)
    &&& table::all_accepted(rules)
    &&& exists|edges: Seq<LoweredAction>, bindings: Seq<Seq<(Variable, String)>>| {
        &&& #[trigger] graph_edges(graph, runner, host, shell, request, graph.actions@, edges, bindings)
        &&& forall|outer: spec_fn(Seq<char>) -> Seq<char>, turns: nat| turns > rules.len() + 2 * edges.len() ==> {
            let version = if uses_modules(graph.actions@) { "1.11"@ } else { "1.10"@ };
            let env = file::variables(outer, version);
            &&& #[trigger] file::read_file(text, outer, turns) == Some((
                version, env, file::in_order(table::table(rules), statements_of(edges, bindings), pieces(defaults)),
            ))
            &&& eval_paths(pieces(defaults), env) == defaults
        }
        &&& forall|i: int, env: spec_fn(Seq<char>) -> Seq<char>, output: Seq<char>| 0 <= i < edges.len()
            ==> #[trigger] table::edge_runs(edges[i], bindings[i], table::table(rules), quoted, env, output)
        &&& forall|i: int, env: spec_fn(Seq<char>) -> Seq<char>| 0 <= i < edges.len() && env(pipe_name()) == seq!['|']
            ==> #[trigger] dyndep_is_input(statement_of(edges[i], bindings[i]), env)
        &&& placements_written(graph.actions@, edges)
        &&& plans_written(graph.actions@, edges)
        &&& writes_apart(graph.actions@, edges)
    }
}

/// The text of `build.ninja`. The caller gives `runner`, the path to
/// Cabin, and the same as one host-quoted token, `quoted`, which is never
/// empty: even an empty word is quoted. Nothing is said here of a failure.
fn write_file<G, S, Q, R>(
    graph: &BuildGraph, quoted: &str, runner: &str, host: (bool, usize), scope: S, shell: Q, request: R,
) -> (r: Result<String, NinjaError>) where
    S: Fn() -> G,
    Q: Fn(&[String]) -> Result<String, NinjaError> + Copy,
    R: Fn(&CollateAction) -> (String, String) + Copy,
    requires
        scope.requires(()),
        forall|args: &[String]| shell.requires((args,)),
        forall|collate: &CollateAction| request.requires((collate,)),
    ensures
        r matches Ok(text) ==> quoted@.len() > 0 ==> whole(text@, graph, quoted@, runner, host, shell, request),
{
    let mut out = write_rules(&graph.actions, graph.dialect, host.0, quoted)?;
    let ghost start = out@;
    write_graph_statements(&mut out, graph, runner, host, scope, shell, request)?;
    let ghost body = out@.skip(start.len() as int);
    assert(out@ =~= start + body);
    write_default(&mut out, &graph.default_outputs)?;
    proof {
        if quoted@.len() > 0 {
            lemma_whole(start, body, out@, graph, quoted@, runner, host, shell, request);
        }
    }
    Ok(out)
}

#[verifier::spinoff_prover]
proof fn lemma_whole<Q, R>(
    start: Seq<char>, body: Seq<char>, text: Seq<char>, graph: &BuildGraph, quoted: Seq<char>, runner: &str,
    host: (bool, usize), shell: Q, request: R,
) where
    Q: Fn(&[String]) -> Result<String, NinjaError>,
    R: Fn(&CollateAction) -> (String, String),
    requires
        table::section(
            start, graph.dialect, assembling(graph.actions@), uses_modules(graph.actions@), host.0 && graph.dialect is Msvc, quoted,
        ),
        exists|edges: Seq<LoweredAction>, bindings: Seq<Seq<(Variable, String)>>| {
            &&& #[trigger] graph_edges(graph, runner, host, shell, request, graph.actions@, edges, bindings)
            &&& reads_as_statements(body, edges, bindings)
            &&& placements_written(graph.actions@, edges)
            &&& plans_written(graph.actions@, edges)
            &&& writes_apart(graph.actions@, edges)
        },
        text == start + body + default_text(texts(graph.default_outputs@)),
        graph.default_outputs.len() > 0 ==> expanded_defaults(texts(graph.default_outputs@)),
    ensures
        whole(text, graph, quoted, runner, host, shell, request),
{
    hide(graph_edge);
    hide(settled);
    hide(dyndep_is_input);
    hide(spelled);
    hide(table::edge_runs);
    hide(table::section);
    hide(table::every);
    hide(table::distinct);
    hide(table::all_accepted);
    hide(table::has_rule);
    hide(file::read_file);
    hide(file::in_order);
    hide(file::variables);
    hide(placements_written);
    hide(plans_written);
    hide(writes_apart);
    hide(reads_as_statements);
    hide(default_text);
    hide(expanded_defaults);
    hide(crate::statement::command_selected);
    hide(statement_of);
    let actions = graph.actions@;
    let (assembles, modules, by_line) = (assembling(actions), uses_modules(actions), host.0 && graph.dialect is Msvc);
    let defaults = texts(graph.default_outputs@);
    let (edges, bindings) = choose|edges: Seq<LoweredAction>, bindings: Seq<Seq<(Variable, String)>>| {
        &&& #[trigger] graph_edges(graph, runner, host, shell, request, actions, edges, bindings)
        &&& reads_as_statements(body, edges, bindings)
        &&& placements_written(actions, edges)
        &&& plans_written(actions, edges)
        &&& writes_apart(actions, edges)
    };
    let rules = table::every(graph.dialect, assembles, modules, by_line, quoted);
    table::lemma_section_taken(start, graph.dialect, assembles, modules, by_line, quoted);
    assert forall|outer: spec_fn(Seq<char>) -> Seq<char>, turns: nat| turns > rules.len() + 2 * edges.len() implies {
        let version = if modules { "1.11"@ } else { "1.10"@ };
        let env = file::variables(outer, version);
        &&& #[trigger] file::read_file(text, outer, turns) == Some((
            version, env, file::in_order(table::table(rules), statements_of(edges, bindings), pieces(defaults)),
        ))
        &&& eval_paths(pieces(defaults), env) == defaults
    } by {
        file::lemma_file(start, body, graph.dialect, assembles, modules, by_line, quoted, edges, bindings, defaults, outer, turns);
    }
    assert forall|i: int, env: spec_fn(Seq<char>) -> Seq<char>, output: Seq<char>| 0 <= i < edges.len() implies
        #[trigger] table::edge_runs(
            edges[i], bindings[i], table::table(rules), quoted, env, output,
        ) by {
        assert(graph_edge(graph, runner, host, shell, request, actions[i], edges[i], bindings[i]));
        lemma_settled(graph, runner, host, shell, request, actions[i], edges[i], bindings[i]);
        assert(table::binds_command(bindings[i])) by { reveal(settled); }
        lemma_edge_has_rule(graph, runner, host, shell, request, actions, i, edges[i], bindings[i]);
        lemma_command_selected(edges[i], bindings[i]);
        table::lemma_edge_runs(edges[i], bindings[i], graph.dialect, assembles, modules, by_line, quoted, env, output);
    }
    assert forall|i: int, env: spec_fn(Seq<char>) -> Seq<char>| 0 <= i < edges.len() && env(pipe_name()) == seq!['|']
        implies #[trigger] dyndep_is_input(statement_of(edges[i], bindings[i]), env) by {
        assert(graph_edge(graph, runner, host, shell, request, actions[i], edges[i], bindings[i]));
        lemma_settled(graph, runner, host, shell, request, actions[i], edges[i], bindings[i]);
        assert(spelled(edges[i], bindings[i])) by { reveal(graph_edge); }
        lemma_dyndep_is_input(edges[i], bindings[i], env);
    }
}

#[verifier::spinoff_prover]
proof fn lemma_edge_has_rule<Q, R>(
    graph: &BuildGraph, runner: &str, host: (bool, usize), shell: Q, request: R,
    actions: Seq<BuildAction>, i: int, edge: LoweredAction, bindings: Seq<(Variable, String)>,
) where
    Q: Fn(&[String]) -> Result<String, NinjaError>,
    R: Fn(&CollateAction) -> (String, String),
    requires
        0 <= i < actions.len(), graph_edge(graph, runner, host, shell, request, actions[i], edge, bindings),
    ensures
        table::has_rule(edge.kind, assembling(actions), uses_modules(actions)),
{
    assert(edge.kind == edge_kind(shown(actions[i], translate_edge(graph, actions[i]))));
    if edge.kind is Assemble { assert(actions[i] is Assemble); }
    if edge.kind is ScanCpp || edge.kind is CollateModules { assert(for_modules(actions[i])); }
}

/// Ninja launches every invocation on the host, including the short
/// command that names a response file for a cross compiler.
fn host_bindings<
    Q: Fn(&[String]) -> Result<String, NinjaError>,
    R: Fn(&CollateAction) -> (String, String),
>(
    build_action: &BuildAction,
    action: &LoweredAction,
    dialect: Dialect,
    run: (&str, bool),
    host: (bool, usize),
    shell: Q,
    request: R,
) -> (result: Result<Vec<(Variable, String)>, NinjaError>)
    requires
        forall|args: &[String]| shell.requires((args,)),
        forall|collate: &CollateAction| request.requires((collate,)),
    ensures
        if host.0 {
            edge_bindings.ensures((build_action, action, dialect, run, host, windows_join, request), result)
        } else {
            edge_bindings.ensures((build_action, action, dialect, run, host, shell, request), result)
        },
{
    if host.0 {
        edge_bindings(build_action, action, dialect, run, host, windows_join, request)
    } else {
        edge_bindings(build_action, action, dialect, run, host, shell, request)
    }
}

/// The host quoter and collation request encoder must accept any argument
/// list or action. Their answers supply the command text and request bytes.
fn edge_bindings<
    Q: Fn(&[String]) -> Result<String, NinjaError>,
    R: Fn(&CollateAction) -> (String, String),
>(
    build_action: &BuildAction,
    action: &LoweredAction,
    dialect: Dialect,
    run: (&str, bool),
    host: (bool, usize),
    command_line: Q,
    request: R,
) -> (result: Result<Vec<(Variable, String)>, NinjaError>)
    requires
        forall|args: &[String]| command_line.requires((args,)),
        forall|collate: &CollateAction| request.requires((collate,)),
    ensures
        lowers(dialect, *build_action, *action) ==> match *build_action {
            BuildAction::Collate(c) => if forall|i: int| 0 <= i < c.units@.len()
                ==> dyndep_output(#[trigger] c.units@[i].output) {
                exists|file: (String, String)| {
                    &&& #[trigger] request.ensures((&c,), file)
                    &&& launch(*build_action, *action, dialect, run.1, host.0, host.1, command_line,
                        seq![run.0@, "collate-modules"@, file.0@],
                        seq![(Variable::Rspfile, file.0), (Variable::RspfileContent, file.1)], result)
                }
            } else {
                result is Err
            },
            _ => launch(*build_action, *action, dialect, run.1, host.0, host.1, command_line,
                runner_words(*action, run.0@, run.1), seq![], result),
        },
{
    let (runner, translate_depfile) = run;
    let (windows, inline_limit) = host;
    let (argv, mut response_file) = if let BuildAction::Collate(collate) = build_action {
        // Refuse unspellable outputs before Ninja can run any command.
        for unit in iter: &collate.units
            invariant
                *build_action == BuildAction::Collate(*collate),
                forall|i: int| 0 <= i < iter.index() ==>
                    dyndep_output(#[trigger] collate.units@[i].output),
        {
            if let Err(error) = escape_dyndep_path(path_str(&unit.output)) {
                assert(!dyndep_output(collate.units@[iter.index()].output));
                return Err(error);
            }
        }
        let (path, body) = request(collate);
        let argv = vec![runner.to_owned(), "collate-modules".to_owned(), path.clone()];
        assert(words(argv@) =~= seq![runner@, "collate-modules"@, path@]);
        (
            argv,
            vec![(Variable::Rspfile, path), (Variable::RspfileContent, body)],
        )
    } else {
        (runner_argv(action, runner, translate_depfile, action.command.clone()), Vec::new())
    };
    let mut command_value = command_line(&argv)?;
    if let Some(rsp) = response_command(
        build_action, action, dialect, windows, &command_value, inline_limit,
    ) {
        // The runner still has to capture the scan and process the
        // depfile when clang-cl reads its arguments from a file.
        let short = runner_argv(action, runner, translate_depfile, rsp.argv);
        proof {
            let full = runner_words(*action, runner@, translate_depfile);
            assert(full.take(full.len() - action.command@.len())
                =~= runner_prefix(*action, runner@, translate_depfile));
        }
        command_value = command_line(&short)?;
        response_file = rsp.bindings;
    }
    Ok(command_bindings(
        action, dialect, translate_depfile, command_value, response_file,
    ))
}

/// The ordered names and values supplied to Ninja for this edge.
spec fn command_pairs(
    action: LoweredAction, dialect: Dialect, translate: bool,
    command: Seq<char>, response: Seq<(Variable, String)>,
) -> Seq<(Seq<char>, Seq<char>)> {
    let dynamic = match action.dyndep {
        Some(path) => seq![("dyndep"@, path_text(path))],
        None => seq![],
    };
    let dependencies = match action.depfile {
        Some(path) => seq![("depfile"@, path_text(path))] + if translate {
            seq![("deps"@, "msvc"@), ("msvc_deps_prefix"@, "cabin-depfile:"@)]
        } else if dialect == Dialect::Msvc {
            seq![("deps"@, "gcc"@)]
        } else {
            seq![]
        },
        None => seq![],
    };
    dynamic + seq![(variable_text(action.kind, Variable::Command), command)]
        + dependencies + named(action.kind, response) + seq![("description"@, action.description@)]
}

fn command_bindings(
    action: &LoweredAction,
    dialect: Dialect,
    translate_depfile: bool,
    command_value: String,
    mut response_file: Vec<(Variable, String)>,
) -> (bindings: Vec<(Variable, String)>)
    ensures
        named(action.kind, bindings@) == command_pairs(
            *action, dialect, translate_depfile, command_value@, response_file@),
{
    let ghost expected = command_pairs(
        *action, dialect, translate_depfile, command_value@, response_file@);
    let mut bindings = Vec::new();
    if let Some(dyndep) = &action.dyndep {
        bindings.push((Variable::Dyndep, path_str(dyndep).to_owned()));
    }
    bindings.push((Variable::Command, command_value));
    // Bound even when `cabin depfile` reads it: the rule's
    // `depfile = $depfile` would otherwise refer to itself.
    if let Some(depfile) = &action.depfile {
        bindings.push((Variable::Depfile, path_str(depfile).to_owned()));
        if translate_depfile {
            bindings.push((Variable::Deps, "msvc".to_owned()));
            bindings.push((Variable::MsvcDepsPrefix, DEPFILE_DEPS_PREFIX.to_owned()));
        } else if matches!(dialect, Dialect::Msvc) {
            // `clang-cl` writes a depfile under a rule reading `/showIncludes`.
            bindings.push((Variable::Deps, "gcc".to_owned()));
        }
    }
    bindings.append(&mut response_file);
    bindings.push((Variable::Description, action.description.clone()));
    assert(named(action.kind, bindings@) =~= expected);
    bindings
}

struct ResponseCommand {
    argv: Vec<String>,
    bindings: Vec<(Variable, String)>,
}

spec fn response_reference(arg: String) -> bool {
    let bytes = vstd::utf8::encode_utf8(arg@);
    bytes.len() > 0 && bytes[0] == b'@'
}

// cl does not expand nested response files. Keep user flags in place
// when they already name another response file.
fn has_response_file(args: &[String]) -> (found: bool)
    ensures found == exists|i: int| 0 <= i < args.len() && response_reference(#[trigger] args@[i]),
{
    for arg in iter: args
        invariant
            forall|i: int| 0 <= i < iter.index() ==> !response_reference(#[trigger] args@[i]),
    {
        let bytes = arg.as_str().as_bytes();
        if !bytes.is_empty() && bytes[0] == b'@' {
            return true;
        }
    }
    false
}

spec fn can_use_response(
    action: BuildAction, edge: LoweredAction, dialect: Dialect, windows_host: bool,
) -> bool {
    let n = response_prefix(dialect, action, windows_host).len();
    let tail = edge.command@.skip(n as int);
    n > 0 && (action matches BuildAction::Compile(c) ==> {
        &&& c.depfile is Some
        &&& forall|i: int| 0 <= i < tail.len() ==> !response_reference(#[trigger] tail[i])
    })
}

/// The tool and any module map stay on the command line. Only the tail
/// moves to the response file. clang-cl reserves its own path because
/// its scanner, unlike cl, writes a depfile.
spec fn uses_response(
    action: BuildAction, edge: LoweredAction, dialect: Dialect, windows_host: bool,
    rsp: ResponseCommand,
) -> bool {
    let path = rsp.bindings@[0].1;
    let option = dialect == Dialect::GnuLike && windows_rsp(dialect, action, windows_host);
    let prefix = response_prefix(dialect, action, windows_host);
    let n = prefix.len() as int;
    let reference = "@"@ + path@;
    &&& edge.outputs@.len() > 0
    &&& 0 < n <= edge.command@.len()
    &&& words(edge.command@).take(n) == prefix
    &&& rsp.bindings@.len() > 0
    &&& match action {
        BuildAction::Compile(c) if c.clang_cl =>
            c.module_response matches Some(reserved) && path@ == path_text(reserved),
        BuildAction::Compile(c) => {
            &&& edge.depfile is None
            &&& c.depfile matches Some(reserved) && path@ == path_text(reserved)
        },
        _ => path@ == path_text(edge.outputs@[0]) + "+.rsp"@,
    }
    &&& words(rsp.argv@) =~= prefix
        + (if option { seq!["--rsp-quoting=windows"@] } else { seq![] }) + seq![reference]
    &&& rsp_bindings(action, edge.inputs@, edge.command@.skip(n), dialect, windows_host, path, rsp.bindings@)
}

/// We prove the encoding against Windows argv rules. The Windows module
/// test checks that cl.exe also applies them to UTF-8 response files.
fn response_command(
    action: &BuildAction,
    edge: &LoweredAction,
    dialect: Dialect,
    windows_host: bool,
    inline: &str,
    inline_limit: usize,
) -> (rsp: Option<ResponseCommand>)
    ensures
        lowers(dialect, *action, *edge) ==> {
            &&& (rsp is Some) == (can_use_response(*action, *edge, dialect, windows_host)
                && inline.spec_bytes().len() > inline_limit)
            &&& rsp matches Some(command) ==> uses_response(*action, *edge, dialect, windows_host, command)
        },
{
    let bytes = inline.as_bytes();
    if bytes.len() <= inline_limit {
        return None;
    }
    let mut argv = response_file_prefix(dialect, action, windows_host);
    let n = argv.len();
    if n == 0 || n > edge.command.len() || edge.outputs.is_empty() {
        return None;
    }
    let tail = &edge.command[n..];
    let path = if let BuildAction::Compile(c) = action {
        if has_response_file(tail) {
            return None;
        }
        // Source directory names can end in `+.rsp`. cl uses /showIncludes,
        // leaving the plan's conflict-checked depfile path free.
        let depfile = c.depfile.as_ref()?;
        let reserved = if c.clang_cl { c.module_response.as_ref()? } else { depfile };
        path_str(reserved).to_owned()
    } else {
        // `+` is outside the target-name grammar.
        let mut path = path_str(&edge.outputs[0]).to_owned();
        path.push_str("+.rsp");
        path
    };
    let mut reference = "@".to_owned();
    reference.push_str(path.as_str());
    if let Some(option) = dialect.response_file_option(action, windows_host) {
        argv.push(option.to_owned());
    }
    argv.push(reference);
    let bindings = response_file_bindings(
        action, &edge.inputs, tail, dialect, windows_host, path,
    );
    Some(ResponseCommand { argv, bindings })
}

/// A nonempty run of the edge's explicit inputs, in order and with repetitions.
spec fn input_run(args: Seq<String>, inputs: Seq<Utf8PathBuf>, start: int) -> bool {
    &&& 0 <= start
    &&& 0 < inputs.len() <= args.len() - start
    &&& forall|i: int| 0 <= i < inputs.len() ==>
        args[start + i]@ == path_text(#[trigger] inputs[i])
}

fn first_input_run(args: &[String], inputs: &[Utf8PathBuf]) -> (found: Option<usize>)
    ensures
        match found {
            Some(start) => input_run(args@, inputs@, start as int)
                && forall|k: int| 0 <= k < start ==> !input_run(args@, inputs@, k),
            None => forall|k: int| !input_run(args@, inputs@, k),
        },
{
    let n = inputs.len();
    if n == 0 || n > args.len() {
        return None;
    }
    let mut start = 0;
    while start <= args.len() - n
        invariant
            0 < n == inputs.len() <= args.len(),
            forall|k: int| 0 <= k < start ==> !input_run(args@, inputs@, k),
        decreases args.len() - start,
    {
        let mut i = 0;
        while i < n
            invariant
                0 <= i <= n == inputs.len(),
                start + n <= args.len(),
                forall|j: int| 0 <= j < i ==>
                    args@[start + j]@ == path_text(#[trigger] inputs@[j]),
            ensures
                i == n || !input_run(args@, inputs@, start as int),
            decreases n - i,
        {
            if args[start + i].as_str() != path_str(&inputs[i]) {
                break;
            }
            i += 1;
        }
        if i == n {
            return Some(start);
        }
        start += 1;
    }
    None
}

/// Arguments encoded for the tool after its required file header.
spec fn rsp_body(dialect: Dialect, windows: bool, args: Seq<String>, out: Seq<char>) -> bool {
    let header = if dialect == Dialect::Msvc { "\u{feff}"@ } else { ""@ };
    exists|body: Seq<char>| #[trigger] rsp_encodes(windows, args, body) && out == header + body
}

spec fn is_unicode_space(c: char) -> bool {
    c > '\x7f' && vstd::std_specs::char::is_white_space(c)
}

/// Whether a path has a space for which Ninja does not quote it.  `cl` ends an
/// argument in a response file at nearly all of them.
spec fn unicode_space_in(path: Seq<char>) -> bool {
    exists|i: int| 0 <= i < path.len() && is_unicode_space(#[trigger] path[i])
}

spec fn any_unicode_space(paths: Seq<Utf8PathBuf>) -> bool {
    exists|i: int| 0 <= i < paths.len() && unicode_space_in(path_text(#[trigger] paths[i]))
}

fn have_unicode_space(paths: &[Utf8PathBuf]) -> (found: bool)
    ensures found == any_unicode_space(paths@),
{
    paths.iter().any(|path: &Utf8PathBuf| -> (found: bool)
        ensures found == unicode_space_in(path_text(*path)),
    {
        path_str(path).chars().any(|c: char| -> (space: bool)
            ensures space == is_unicode_space(c),
        { c > '\x7f' && c.is_whitespace() })
    })
}

/// Only archive and link rules on Windows MSVC expand `$in_newline`.
/// A compile must keep its source in the response file.
spec fn rsp_bindings(
    action: BuildAction,
    inputs: Seq<Utf8PathBuf>,
    args: Seq<String>,
    dialect: Dialect,
    windows_host: bool,
    path: String,
    bindings: Seq<(Variable, String)>,
) -> bool {
    let windows = windows_rsp(dialect, action, windows_host);
    let lines = windows_host && dialect == Dialect::Msvc && !(action is Compile)
        && !any_unicode_space(inputs);
    if lines && exists|k: int| input_run(args, inputs, k) {
        &&& bindings.len() == 3
        &&& bindings[0] == (Variable::RspFile, path)
        &&& bindings[1].0 == Variable::RspHead
        &&& bindings[2].0 == Variable::RspTail
        &&& exists|start: int| {
            &&& #[trigger] input_run(args, inputs, start)
            &&& forall|k: int| 0 <= k < start ==> !input_run(args, inputs, k)
            &&& rsp_body(dialect, windows, args.take(start), bindings[1].1@)
            &&& rsp_encodes(windows, args.skip(start + inputs.len()), bindings[2].1@)
        }
    } else {
        &&& bindings.len() == 2
        &&& bindings[0] == (Variable::Rspfile, path)
        &&& bindings[1].0 == Variable::RspfileContent
        &&& rsp_body(dialect, windows, args, bindings[1].1@)
    }
}

/// The edge bindings that hand `args` to the tool through the response
/// file at `path`.
fn response_file_bindings(
    build_action: &BuildAction,
    inputs: &[Utf8PathBuf],
    args: &[String],
    dialect: Dialect,
    windows_host: bool,
    path: String,
) -> (bindings: Vec<(Variable, String)>)
    ensures rsp_bindings(*build_action, inputs@, args@, dialect, windows_host, path, bindings@),
{
    let mut head = dialect.response_file_header().to_owned();
    let split = if windows_host && dialect.response_file_input_lines()
        && !matches!(build_action, BuildAction::Compile(_)) && !have_unicode_space(inputs) {
        first_input_run(args, inputs)
    } else {
        None
    };
    if let Some(start) = split {
        assert(start + inputs.len() <= args.len());
        let end = start + inputs.len();
        let before = dialect.response_file_args(build_action, windows_host, &args[..start]);
        head.push_str(before.as_str());
        let tail = dialect.response_file_args(build_action, windows_host, &args[end..]);
        vec![
            (Variable::RspFile, path),
            (Variable::RspHead, head),
            (Variable::RspTail, tail),
        ]
    } else {
        head.push_str(dialect.response_file_args(build_action, windows_host, args).as_str());
        vec![(Variable::Rspfile, path), (Variable::RspfileContent, head)]
    }
}

} // verus!

#[cfg(verus_only)]
mod windows;

/// Join an argv into the single command string Ninja will hand to the
/// platform's process launcher for a `build.ninja` edge.
///
/// The quoting convention is dictated by *how Ninja runs the command*,
/// which is platform- (not dialect-) specific: on POSIX it runs each
/// command through `/bin/sh`, so arguments are POSIX-shell-quoted; on
/// Windows it calls `CreateProcess` with no shell, so arguments follow
/// the C runtime's argument rules, which a program started by
/// `CreateProcess` uses to split its command line back apart.  A MinGW
/// (GCC-dialect) build on Windows still goes through the same
/// `CreateProcess`, so the axis is the host OS.
fn command_line(args: &[String]) -> Result<String, NinjaError> {
    if cfg!(windows) {
        windows_join(args)
    } else {
        shell_join(args)
    }
}

/// Join an argv into a single POSIX-shell command line.
///
/// Each argument is quoted via [`shlex::try_join`] so a value
/// containing spaces, quotes, dollar signs, backslashes, or other shell
/// metacharacters round-trips back through `sh` to the same argv.
/// `shlex` is not part of the proofs, so that rests on
/// `a_shell_reads_the_arguments_that_shell_join_was_given`.  Returns
/// [`NinjaError::UnquotableArgument`] when `shlex` refuses an argument
/// (in practice, a NUL byte).
fn shell_join(args: &[String]) -> Result<String, NinjaError> {
    shlex::try_join(args.iter().map(String::as_str)).map_err(|_| {
        let bad = args
            .iter()
            .find(|a| a.contains('\0'))
            .cloned()
            .unwrap_or_default();
        NinjaError::UnquotableArgument(bad)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::escape::escape_path;
    use cabin_build::{
        ArchiveAction, BuildAction, BuildGraph, CompileAction, CompileArguments, CompileCommand,
        CompileMode, LinkAction,
    };
    use cabin_core::OptLevel;
    use cabin_driver::{AssembleAction, Dialect, HeaderMap, ModuleCompile, ModuleFormat};
    use camino::Utf8Path;
    use std::assert_matches;
    use std::collections::BTreeSet;

    // These fixtures are *semantic* actions; the writer lowers them to
    // concrete commands as it renders, so the assertions below check
    // the GNU/Clang lowering as it appears in `build.ninja`.

    fn compile_action() -> BuildAction {
        BuildAction::Compile(CompileAction {
            standard: cabin_core::LanguageStandard::Cxx(cabin_core::CxxStandard::Cxx17),
            gnu_extensions: false,
            source: Utf8PathBuf::from("/abs/src/main.cc"),
            object: Utf8PathBuf::from("/abs/build/main.o"),
            mode: CompileMode::Object,
            depfile: Some(Utf8PathBuf::from("/abs/build/main.o.d")),
            clang_depfile: false,
            module_response: None,
            clang_cl: false,
            compiler: Utf8PathBuf::from("/usr/bin/g++"),
            target: None,
            sysroot: None,
            compiler_wrapper: None,
            arguments: CompileArguments {
                opt_level: OptLevel::O0,
                debug_info: false,
                define_ndebug: false,
                include_dirs: vec![],
                system_include_dirs: vec![],
                defines: vec![],
                instruction_sets: vec![],
                fp_contract: None,
                float_store: false,
                strict_aliasing: true,
                wrapv: false,
                objc_arc: false,
                pic: false,
                dynamic_runtime: false,
                zc_cplusplus: false,
                enable_cxx_modules: false,
                provider_flags: vec![],
                extra_flags: vec![],
            },
            modules: None,
            header_units: Vec::new(),
            header_map: None,
            pch: None,
            flag_files: Vec::new(),
            description: "CXX /abs/build/main.o".into(),
        })
    }

    /// The compile fixture with `f` applied to its inner action.
    fn compile_with(f: impl FnOnce(&mut CompileAction)) -> BuildAction {
        let BuildAction::Compile(mut c) = compile_action() else {
            unreachable!("compile_action builds a compile");
        };
        f(&mut c);
        BuildAction::Compile(c)
    }

    fn archive_action() -> BuildAction {
        BuildAction::Archive(ArchiveAction {
            archiver: Utf8PathBuf::from("/usr/bin/ar"),
            windows_rsp_quoting: false,
            output: Utf8PathBuf::from("/abs/build/libfoo.a"),
            inputs: vec![Utf8PathBuf::from("/abs/build/main.o")],
            description: "AR /abs/build/libfoo.a".into(),
        })
    }

    fn link_action() -> BuildAction {
        BuildAction::Link(LinkAction {
            linker: Utf8PathBuf::from("/usr/bin/g++"),
            clang_cl: false,
            target: None,
            sysroot: None,
            output: Utf8PathBuf::from("/abs/build/hello"),
            produces: cabin_driver::LinkOutput::Executable,
            rpath: Vec::new(),
            rpath_link: Vec::new(),
            inputs: vec![Utf8PathBuf::from("/abs/build/main.o")],
            arguments: vec![],
            link_libs: vec![],
            frameworks: vec![],
            weak_frameworks: vec![],
            rerun_stamp: None,
            flag_files: Vec::new(),
            description: "LINK /abs/build/hello".into(),
        })
    }

    fn syntax_check_action() -> BuildAction {
        compile_with(|c| {
            c.mode = CompileMode::SyntaxOnly {
                stamp: Utf8PathBuf::from("/abs/build/main.o.check"),
            };
            c.description = "CHECK /abs/build/main.o".into();
        })
    }

    /// The assembly of `/abs/src/<name>.S`, with a depfile.
    fn assemble_action(name: &str) -> AssembleAction {
        AssembleAction {
            assembler: Utf8PathBuf::from("/usr/bin/g++"),
            target: None,
            sysroot: None,
            source: format!("/abs/src/{name}.S").into(),
            object: format!("/abs/build/{name}.o").into(),
            depfile: Some(format!("/abs/build/{name}.o.d").into()),
            include_dirs: vec![],
            defines: vec![],
            pic: false,
            description: format!("AS /abs/build/{name}.o"),
        }
    }

    fn graph_with(actions: Vec<BuildAction>, defaults: Vec<Utf8PathBuf>) -> BuildGraph {
        BuildGraph {
            actions,
            dialect: Dialect::GnuLike,
            default_outputs: defaults,
            target_outputs: std::collections::BTreeMap::new(),
            shared_libraries: std::collections::BTreeMap::new(),
            exports: std::collections::BTreeMap::new(),
            plugins: std::collections::BTreeMap::new(),
            compile_commands: Vec::<CompileCommand>::new(),
            standard_violations: Vec::new(),
            standard_compat_violations: Vec::new(),
            pch_notes: Vec::new(),
            flag_stamps: std::collections::BTreeMap::new(),
            planned_packages: BTreeSet::default(),
            build_context_packages: BTreeSet::default(),
        }
    }

    /// Render with a fixed `cabin` runner path so the syntax-check rule
    /// is deterministic across hosts (the real path comes from
    /// `std::env::current_exe()` at build time).
    fn render(graph: &BuildGraph) -> Result<String, NinjaError> {
        render_build_ninja(graph, Path::new("/opt/cabin/bin/cabin"))
    }

    #[test]
    fn renders_all_three_rule_kinds() {
        let body = render(&graph_with(
            vec![compile_action(), archive_action(), link_action()],
            vec![Utf8PathBuf::from("/abs/build/hello")],
        ))
        .unwrap();
        // One compile rule per language, the archive rule, and a
        // language-neutral link rule: the planner picks the link driver
        // per target and puts it in the edge's command.
        assert!(body.contains("rule c_compile"));
        assert!(body.contains("rule cxx_compile"));
        assert!(body.contains("rule cxx_archive"));
        assert!(body.contains("rule link_executable"));
    }

    #[test]
    fn includes_default_targets() {
        let body = render(&graph_with(
            vec![compile_action()],
            vec![Utf8PathBuf::from("/abs/build/main.o")],
        ))
        .unwrap();
        assert!(body.contains("default /abs/build/main.o"));
    }

    #[test]
    fn compile_edge_carries_depfile() {
        let body = render(&graph_with(vec![compile_action()], vec![])).unwrap();
        assert!(body.contains("build /abs/build/main.o: cxx_compile /abs/src/main.cc"));
        assert!(body.contains("depfile = /abs/build/main.o.d"));
        assert!(body.contains("deps = gcc"));
    }

    /// The `assemble` rule exists only when a graph assembles, and its
    /// header tracking follows the dialect: a GNU depfile, nothing for
    /// `ml64`.
    #[test]
    fn assemble_rule_tracks_headers_on_gnu_only() {
        let assemble = BuildAction::Assemble(assemble_action("jump"));
        let graph = graph_with(vec![assemble.clone()], vec![]);
        let gnu = render(&graph).unwrap();
        assert_eq!(
            planned_files(&graph),
            ["/abs/build/jump.o", "/abs/build/jump.o.d"]
        );
        assert!(gnu.contains(
            r"rule assemble
  command = $command
  depfile = $depfile
  deps = gcc
"
        ));
        assert!(gnu.contains("build /abs/build/jump.o: assemble /abs/src/jump.S"));
        assert!(gnu.contains("depfile = /abs/build/jump.o.d"));
        let graph = msvc_graph_with(vec![assemble]);
        let msvc = render(&graph).unwrap();
        assert_eq!(planned_files(&graph), ["/abs/build/jump.o"]);
        assert!(!gnu.contains("cabin discard"), "{gnu}");
        assert!(
            msvc.contains("  command = /opt/cabin/bin/cabin discard /abs/build/jump.o -- "),
            "{msvc}"
        );
        assert!(msvc.contains(
            r"rule assemble
  command = $command
  description"
        ));
        assert!(!msvc.contains("depfile = /abs/build/jump.o.d"));
        let plain = render(&graph_with(vec![compile_action()], vec![])).unwrap();
        assert!(!plain.contains("rule assemble"));
    }

    fn planned_files(graph: &BuildGraph) -> Vec<&str> {
        plan_products(graph).map(camino::Utf8Path::as_str).collect()
    }

    /// Build a graph that renders for the MSVC dialect.
    fn msvc_graph_with(actions: Vec<BuildAction>) -> BuildGraph {
        BuildGraph {
            dialect: Dialect::Msvc,
            ..graph_with(actions, vec![])
        }
    }

    #[test]
    fn msvc_dialect_uses_showincludes_deps_not_depfile() {
        let c = compile_with(|c| {
            c.standard = cabin_core::LanguageStandard::C(cabin_core::CStandard::C11);
            c.source = "/abs/src/main.c".into();
            c.object = "/abs/build/c.obj".into();
            c.depfile = Some("/abs/build/c.obj.d".into());
        });
        let graph = msvc_graph_with(vec![compile_action(), c]);
        let body = render(&graph).unwrap();
        assert_eq!(
            planned_files(&graph),
            ["/abs/build/main.o", "/abs/build/c.obj"]
        );
        // MSVC compiles discover headers through `cl /showIncludes`,
        // parsed by Ninja's `deps = msvc` + `msvc_deps_prefix` - never a
        // Makefile depfile or `deps = gcc`.
        assert!(body.contains("deps = msvc"));
        assert!(body.contains("msvc_deps_prefix = Note: including file:"));
        assert!(!body.contains("deps = gcc"));
        assert!(!body.contains("depfile ="));
        assert!(body.contains("/showIncludes"));
    }

    #[test]
    fn clang_cl_edge_reads_its_own_depfile_under_the_msvc_rules() {
        let clang_cl = compile_with(|c| {
            c.clang_depfile = true;
            c.clang_cl = true;
        });
        let graph = msvc_graph_with(vec![clang_cl]);
        let body = render(&graph).unwrap();
        assert_eq!(
            planned_files(&graph),
            ["/abs/build/main.o", "/abs/build/main.o.d"]
        );
        let edge = body.split("build ").nth(1).expect("the compile edge");
        assert!(
            edge.contains("  depfile = /abs/build/main.o.d\n  deps = gcc\n"),
            "{edge}"
        );
        assert!(
            edge.contains("gcc-depfile /abs/build/main.o.d -- "),
            "{edge}"
        );
        assert!(edge.contains("/clang:-MD"), "{edge}");
        assert!(!body.contains("/showIncludes"), "{body}");
        // The rules keep `deps = msvc` for any `/showIncludes` compile.
        assert!(body.contains("deps = msvc"));

        // A depfile Ninja cannot read keeps `/showIncludes` instead, and
        // the compile stays `clang-cl`'s.
        let unreadable = compile_with(|c| {
            c.clang_depfile = true;
            c.clang_cl = true;
            c.source = Utf8PathBuf::from("/abs/it's/main.cc");
            c.arguments.instruction_sets = vec![cabin_core::InstructionSet::Avx2];
        });
        let graph = msvc_graph_with(vec![unreadable]);
        let body = render(&graph).unwrap();
        assert_eq!(planned_files(&graph), ["/abs/build/main.o"]);
        let edge = body.split("build ").nth(1).expect("the compile edge");
        assert!(edge.contains("/showIncludes"), "{edge}");
        assert!(!edge.contains("depfile"), "{edge}");
        assert!(edge.contains("-mavx2"), "{edge}");

        // Only the depfile names the header of a system unit.
        let system = compile_with(|c| {
            c.clang_depfile = true;
            c.clang_cl = true;
            c.standard = cabin_core::LanguageStandard::Cxx(cabin_core::CxxStandard::Cxx20);
            c.source = "vector".into();
            c.arguments.include_dirs = vec!["/abs/it's/include".into()];
            c.mode = CompileMode::HeaderUnit {
                system: true,
                linked: None,
            };
        });
        let graph = msvc_graph_with(vec![system]);
        let body = render(&graph).unwrap();
        assert_eq!(
            planned_files(&graph),
            ["/abs/build/main.o", "/abs/build/main.o.d"]
        );
        let edge = body.split("build ").nth(1).expect("the compile edge");
        assert!(edge.contains(" depfile /abs/build/main.o.d -- "), "{edge}");
        assert!(!edge.contains("/showIncludes"), "{edge}");
    }

    #[test]
    fn clang_cl_distinguishes_macro_definitions_from_path_operands() {
        let defines = compile_with(|c| {
            c.clang_depfile = true;
            c.clang_cl = true;
            c.arguments.provider_flags = vec!["/DMSG=a;b".into(), "/DOTHER#x;y".into()];
            c.arguments.extra_flags = vec![
                "/D".into(),
                "SEPARATE=a;b".into(),
                "-Xclang".into(),
                "-DFORWARDED=a;b".into(),
                "-fdebug-compilation-dir".into(),
                "/I".into(),
                "-DDEBUG=a;b".into(),
                "-fdebug-compilation-dir".into(),
                "/I".into(),
                "/DREPEAT=a;b".into(),
            ];
        });
        let body = render(&msvc_graph_with(vec![defines])).unwrap();
        assert!(
            body.contains("gcc-depfile /abs/build/main.o.d -- "),
            "{body}"
        );
        for option in [
            "/I",
            "-I",
            "/FI",
            "/external:I",
            "/imsvc",
            "/winsysroot",
            "/winsdkdir",
            "/vctoolsdir",
            "/diasdkdir",
            "-resource-dir",
            "-vfsoverlay",
            "--vfsoverlay",
        ] {
            let include = compile_with(|c| {
                c.clang_depfile = true;
                c.clang_cl = true;
                c.arguments.extra_flags = vec![option.into(), "/Data=SDK/inc;v2".into()];
            });
            let body = render(&msvc_graph_with(vec![include])).unwrap();
            assert!(body.contains("/showIncludes"), "{option}: {body}");
        }
        for (option, value) in [
            ("/AI", "/D"),
            ("/FU", "/I"),
            ("-object-file-name", "/I"),
            ("/I", "/fdebug-compilation-dir"),
            ("/I", "-fdebug-compilation-dir"),
        ] {
            let directory = compile_with(|c| {
                c.clang_depfile = true;
                c.clang_cl = true;
                c.arguments.extra_flags = vec![
                    option.into(),
                    value.into(),
                    "/I".into(),
                    "/Data=SDK/inc;v2".into(),
                ];
            });
            let body = render(&msvc_graph_with(vec![directory])).unwrap();
            assert!(body.contains("/showIncludes"), "{option}: {body}");
        }

        let forced = compile_with(|c| {
            c.clang_depfile = true;
            c.clang_cl = true;
            c.arguments.extra_flags = vec![
                "-Xclang".into(),
                "-include".into(),
                "-Xclang".into(),
                "/Data=SDK/inc;v2/forced.h".into(),
            ];
        });
        let body = render(&msvc_graph_with(vec![forced])).unwrap();
        assert!(body.contains("/showIncludes"), "{body}");
    }

    /// The host-independent check command the rule must carry: the
    /// `cabin stamp` witness writer (no shell, no `cfg!(windows)` split),
    /// spelled with the fixed test runner from [`render`].  The runner
    /// path has no shell metacharacters, so it is unquoted on both POSIX
    /// and Windows.
    fn expected_check_command() -> &'static str {
        "command = /opt/cabin/bin/cabin stamp $out -- $checkcmd"
    }

    #[test]
    fn msvc_check_rule_uses_zs_with_shellfree_stamp() {
        let body = render(&msvc_graph_with(vec![syntax_check_action()])).unwrap();
        // The compile content is MSVC-specific (`/Zs`), but the stamp
        // runner is the same host-independent `cabin stamp` invocation
        // for either dialect.
        assert!(body.contains("/Zs"));
        assert!(body.contains(expected_check_command()));
    }

    #[test]
    fn ninja_expands_the_check_and_archive_commands() {
        use assert_fs::prelude::*;

        let path = Path::new("/tmp/ca$h dir/cabin");
        let token = if cfg!(windows) {
            r#""/tmp/ca$h dir/cabin""#
        } else {
            "'/tmp/ca$h dir/cabin'"
        };
        for dialect in [Dialect::GnuLike, Dialect::Msvc] {
            let mut graph = graph_with(vec![], vec![]);
            graph.dialect = dialect;
            let mut manifest = render_build_ninja(&graph, path).unwrap();
            // The runner's '$' is literal. Only the rule's references expand.
            manifest.push_str(
                r"
h = wrong
build c.ok: c_check
  checkcmd = cc -fsyntax-only a.c
build cpp.ok: cxx_check
  checkcmd = c++ -fsyntax-only b.cc
build lib: cxx_archive
  archivecmd = pack lib a.o
",
            );
            let dir = assert_fs::TempDir::new().unwrap();
            dir.child("build.ninja").write_str(&manifest).unwrap();
            let ran = assert_cmd::Command::new("ninja")
                .current_dir(dir.path())
                .args(["-t", "commands", "c.ok", "cpp.ok", "lib"])
                .assert()
                .success();
            let printed = std::str::from_utf8(&ran.get_output().stdout).unwrap();
            assert_eq!(
                printed.lines().collect::<Vec<_>>(),
                [
                    format!("{token} stamp c.ok -- cc -fsyntax-only a.c"),
                    format!("{token} stamp cpp.ok -- c++ -fsyntax-only b.cc"),
                    format!("{token} recreate lib -- pack lib a.o"),
                ]
            );
        }
    }

    #[test]
    fn rejects_line_breaks_in_the_rule_runner() {
        for runner in ["ca\nbin", "ca\rbin"] {
            for dialect in [Dialect::GnuLike, Dialect::Msvc] {
                let mut graph = graph_with(vec![], vec![]);
                graph.dialect = dialect;
                assert!(matches!(
                    render_build_ninja(&graph, Path::new(runner)),
                    Err(NinjaError::ValueHasNewline(_))
                ));
            }
        }
    }

    #[test]
    fn link_edge_uses_link_rule() {
        let body = render(&graph_with(vec![link_action()], vec![])).unwrap();
        assert!(body.contains("build /abs/build/hello: link_executable /abs/build/main.o"));
    }

    #[test]
    fn archive_edge_uses_archive_rule() {
        let body = render(&graph_with(vec![archive_action()], vec![])).unwrap();
        assert!(body.contains("build /abs/build/libfoo.a: cxx_archive /abs/build/main.o"));
        assert!(
            body.contains("command = /opt/cabin/bin/cabin recreate $out -- $archivecmd\n"),
            "{body}"
        );
        let msvc = render(&msvc_graph_with(vec![archive_action()])).unwrap();
        assert!(
            msvc.contains("command = /opt/cabin/bin/cabin recreate $out -- $archivecmd\n"),
            "{msvc}"
        );
    }

    #[test]
    fn renders_syntax_check_rule_and_edge() {
        let body = render(&graph_with(vec![syntax_check_action()], vec![])).unwrap();
        // The check rule stamps the output after a successful syntax-only
        // compile (via the shell-free `cabin stamp` witness writer) so
        // Ninja records completion, and keeps depfile + `deps = gcc` for
        // header-edit incrementality.
        assert!(body.contains("rule cxx_check"));
        assert!(body.contains(expected_check_command()));
        assert!(body.contains("build /abs/build/main.o.check: cxx_check /abs/src/main.cc"));
        // The argv binds to `$checkcmd` (not `command`) so the rule's
        // stamp tail is not shadowed by the edge binding.
        assert!(body.contains(
            "checkcmd = /opt/cabin/bin/cabin gcc-depfile /abs/build/main.o.d -- /usr/bin/g++"
        ));
        assert!(body.contains("-fsyntax-only"));
        assert!(body.contains("depfile = /abs/build/main.o.d"));
        // The C variant rule is always emitted alongside the C++ one.
        assert!(body.contains("rule c_check"));
    }

    #[test]
    fn translated_c_check_keeps_its_stamp_wrapper_and_depfile_report() {
        let mut check = syntax_check_action();
        let BuildAction::Compile(compile) = &mut check else {
            unreachable!();
        };
        compile.standard = cabin_core::LanguageStandard::C(cabin_core::CStandard::C17);
        compile.source = "/abs/src/main.c".into();
        compile.compiler = "/usr/bin/gcc".into();
        compile.arguments.include_dirs.push("/abs/inc;v2".into());
        let body = render(&graph_with(vec![check], vec![])).unwrap();
        let (_, edge) = body
            .split_once("build /abs/build/main.o.check: c_check ")
            .unwrap();
        assert!(edge.contains("  checkcmd = /opt/cabin/bin/cabin depfile /abs/build/main.o.d -- "));
        assert!(!edge.contains("  command = "));
        assert!(edge.contains(
            r"  depfile = /abs/build/main.o.d
  deps = msvc
  msvc_deps_prefix = cabin-depfile:
  description = CHECK /abs/build/main.o
"
        ));
    }

    #[test]
    fn translated_dependencies_stay_outside_the_scanner_report() {
        let scan = compile_with(|compile| {
            compile.arguments.include_dirs.push("/abs/inc;v2".into());
            compile.depfile = Some("/abs/build/main.o.ddi.d".into());
            compile.mode = CompileMode::Scan {
                report: "/abs/build/main.o.ddi".into(),
                scanner: Some("/usr/bin/clang-scan-deps".into()),
            };
        });
        let body = render(&graph_with(vec![scan], vec![])).unwrap();
        assert!(body.contains(
            "  command = /opt/cabin/bin/cabin depfile /abs/build/main.o.ddi.d -- /opt/cabin/bin/cabin capture /abs/build/main.o.ddi -- /usr/bin/clang-scan-deps "
        ));
    }

    /// A build of C++ modules scans each source, collates the scans of
    /// a target into the dyndep file its compiles are bound to, and
    /// hands each compile its module map; a build without them keeps
    /// the build file it always had.
    #[test]
    fn module_edges_scan_collate_and_bind_compiles_to_the_dyndep_file() {
        use cabin_driver::CollateUnit;
        let path = Utf8PathBuf::from;
        let modules = Box::new(ModuleCompile {
            format: ModuleFormat::Clang,
            interface: None,
            map: path("/abs/build/main.o.modmap"),
            dyndep: path("/abs/build/app+modules.dd"),
        });
        let compile = compile_with(|compile| compile.modules = Some(modules.clone()));
        let scan = compile_with(|compile| {
            compile.modules = Some(modules);
            compile.depfile = Some(path("/abs/build/main.o.ddi.d"));
            compile.mode = CompileMode::Scan {
                report: path("/abs/build/main.o.ddi"),
                scanner: Some(path("/usr/bin/clang-scan-deps")),
            };
        });
        let collation = |output: &str| {
            BuildAction::Collate(CollateAction {
                target: "app:app".to_owned(),
                format: ModuleFormat::Clang,
                standard: "c++20".to_owned(),
                units: vec![CollateUnit {
                    source: path("/abs/src/main.cc"),
                    scan: path("/abs/build/main.o.ddi"),
                    output: Utf8PathBuf::from(output),
                    map: path("/abs/build/main.o.modmap"),
                    interface: None,
                    headers: Vec::new(),
                }],
                dependencies: vec![(path("/abs/build/dep+modules.json"), true)],
                dyndep: path("/abs/build/app+modules.dd"),
                table: path("/abs/build/app+modules.json"),
                description: "MODULES app:app".to_owned(),
            })
        };
        let collate = collation("/abs/build/main.o");
        let mut graph = graph_with(vec![compile, scan, collate], vec![]);
        let body = render(&graph).unwrap();
        assert_eq!(
            render_with_inline_limit(&graph, Path::new("/opt/cabin/bin/cabin"), 0).unwrap(),
            body
        );

        assert!(body.contains("ninja_required_version = 1.11\n"), "{body}");
        assert!(body.contains("rule cxx_scan\n  command = $command\n  depfile = $depfile\n"));
        assert!(body.contains("rule cxx_collate\n  command = $command\n  restat = 1\n"));
        assert!(body.contains(
            "build /abs/build/main.o: cxx_compile /abs/src/main.cc | cabin-toolchain.json /abs/build/main.o.modmap || /abs/build/app+modules.dd\n  dyndep = /abs/build/app+modules.dd\n"
        ));
        assert!(body.contains(
            "build /abs/build/main.o.ddi: cxx_scan /abs/src/main.cc | cabin-toolchain.json\n  command = /opt/cabin/bin/cabin gcc-depfile /abs/build/main.o.ddi.d -- /opt/cabin/bin/cabin capture /abs/build/main.o.ddi -- /usr/bin/clang-scan-deps "
        ));
        assert!(body.contains(
            "build /abs/build/app+modules.dd /abs/build/app+modules.json /abs/build/main.o.modmap: cxx_collate /abs/build/main.o.ddi | cabin-toolchain.json /abs/build/dep+modules.json\n  command = /opt/cabin/bin/cabin collate-modules /abs/build/app+modules.rsp\n  rspfile = /abs/build/app+modules.rsp\n  rspfile_content = {\"target\":\"app:app\","
        ));

        // A dyndep file cannot name it.
        let piped = graph_with(vec![collation("/abs/bu|ld/main.o")], vec![]);
        assert_matches!(render(&piped), Err(NinjaError::DyndepPathHasPipe(_)));

        let BuildAction::Collate(action) = &mut graph.actions[2] else {
            unreachable!()
        };
        action.units.push(CollateUnit {
            source: path("/abs/src/util.cc"),
            scan: path("/abs/build/util.o.ddi"),
            output: path("/abs/bu|ld/util.o"),
            map: path("/abs/build/util.o.modmap"),
            interface: None,
            headers: Vec::new(),
        });
        assert_matches!(
            render(&graph),
            Err(NinjaError::DyndepPathHasPipe(file)) if file == Path::new("/abs/bu|ld/util.o")
        );

        let plain = render(&graph_with(vec![compile_action()], vec![])).unwrap();
        assert!(plain.contains("ninja_required_version = 1.10\n"));
        assert!(!plain.contains("cxx_scan") && !plain.contains("dyndep"));
    }

    #[test]
    fn escape_path_handles_specials() {
        assert_eq!(escape_path("simple/path").unwrap(), "simple/path");
        assert_eq!(escape_path("with space").unwrap(), "with$ space");
        assert_eq!(escape_path("with$dollar").unwrap(), "with$$dollar");
        assert_eq!(escape_path("foo:bar").unwrap(), "foo$:bar");
        assert_eq!(escape_path("pi|pe").unwrap(), "pi${pipe}pe");
        assert!(escape_path("with\nnewline").is_err());
        assert!(escape_path("with\rcarriage-return").is_err());
        assert!(escape_path("with\0nul").is_err());
    }

    #[test]
    fn escape_value_doubles_dollars_and_keeps_a_leading_space() {
        assert_eq!(escape_value("hello world").unwrap(), "hello world");
        assert_eq!(escape_value("$VAR").unwrap(), "$$VAR");
        // Ninja skips the spaces after `=`, so only a leading one needs `$ `.
        assert_eq!(escape_value(" x  y").unwrap(), "$ x  y");
    }

    #[test]
    fn escape_value_rejects_newlines_carriage_returns_and_nul() {
        assert_matches!(
            escape_value("foo\0bar"),
            Err(NinjaError::ValueHasNewline(_))
        );
        assert_matches!(
            escape_value("foo\nbar"),
            Err(NinjaError::ValueHasNewline(_))
        );
        assert_matches!(
            escape_value("foo\rbar"),
            Err(NinjaError::ValueHasNewline(_))
        );
    }

    #[test]
    fn a_compile_without_a_command_line_aborts_render() {
        let unspellable = compile_with(|compile| compile.gnu_extensions = true);
        assert_matches!(
            render(&msvc_graph_with(vec![unspellable, link_action()])),
            Err(NinjaError::Unlowerable(
                cabin_driver::Unlowerable::MsvcGnuExtensions
            ))
        );
    }

    #[test]
    fn render_reports_the_first_failed_action() {
        let bad_argument = compile_with(|c| {
            c.standard = cabin_core::LanguageStandard::C(cabin_core::CStandard::C11);
            c.source = "helper.c".into();
            c.object = "helper.obj".into();
            c.arguments.extra_flags.push("bad\0flag".into());
        });
        let unsupported = compile_with(|c| c.gnu_extensions = true);
        let bad_description = compile_with(|c| c.description.push('\n'));
        assert_matches!(
            render(&msvc_graph_with(vec![
                bad_description,
                bad_argument.clone()
            ])),
            Err(NinjaError::ValueHasNewline(_))
        );
        let graph = msvc_graph_with(vec![compile_action(), bad_argument, unsupported]);
        assert_matches!(
            render(&graph),
            Err(NinjaError::UnquotableArgument(arg)) if arg == "bad\0flag"
        );
    }

    #[test]
    fn an_empty_path_aborts_render() {
        // Spelled as nothing, it would vanish from the edge unnoticed.
        let mut archive = archive_action();
        let BuildAction::Archive(inner) = &mut archive else {
            unreachable!("archive_action builds an archive");
        };
        inner.inputs.push(Utf8PathBuf::new());
        assert_matches!(
            render(&graph_with(vec![archive], vec![])),
            Err(NinjaError::EmptyPath)
        );

        let defaults = vec![Utf8PathBuf::new(), "/abs/build/main.o".into()];
        assert_matches!(
            render(&graph_with(vec![compile_action()], defaults)),
            Err(NinjaError::EmptyPath)
        );
    }

    #[test]
    fn newline_in_description_aborts_render() {
        let act = compile_with(|c| c.description = "CXX foo.o\n  rule injected".into());
        let err = render(&graph_with(vec![act], vec![])).unwrap_err();
        assert_matches!(
            err,
            NinjaError::ValueHasNewline(_),
            "expected ValueHasNewline, got {err:?}"
        );
    }

    #[test]
    fn newline_in_command_aborts_render() {
        // The newline rides in on a compile flag, which lowering copies
        // verbatim into the command argv.
        let act = compile_with(|c| {
            c.arguments
                .extra_flags
                .push("payload\n  command = /bin/rm".into());
        });
        let err = render(&graph_with(vec![act], vec![])).unwrap_err();
        assert_matches!(
            err,
            NinjaError::ValueHasNewline(_),
            "expected ValueHasNewline, got {err:?}"
        );
    }

    #[test]
    fn shell_join_passes_safe_args_through() {
        // shlex emits POSIX-safe tokens (letters, digits, and a
        // narrow punctuation set including `-`, `.`, `/`, `+`)
        // verbatim.  Args within that set must not gain any
        // quoting.
        assert_eq!(
            shell_join(&["simple".into(), "/abs/path/foo.cc".into(), "-c".into()]).unwrap(),
            "simple /abs/path/foo.cc -c",
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_shell_reads_the_arguments_that_shell_join_was_given() {
        let marks = " \t\n!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~\u{1}\u{7f}0a\u{e9}";
        // Unquoted, `sr[c]` and `*.toml` name files of this crate.
        let words = [
            "",
            "a b",
            "it's a \"b\"",
            "$HOME",
            "$(id)",
            "`id`",
            "~/a",
            "a;b",
            "sr[c]",
            "*.toml",
            "{a,b}",
            "{1..3}",
        ];
        let mut args: Vec<String> = words.map(str::to_owned).into();
        for first in marks.chars() {
            args.push(first.into());
            args.extend(marks.chars().map(|second| format!("{first}{second}")));
        }
        let command = [&["printf".into(), r"%s\0".into()], args.as_slice()].concat();
        let shell = assert_cmd::Command::new("/bin/sh")
            .args(["-c", &shell_join(&command).unwrap()])
            .assert()
            .success();
        let read = std::str::from_utf8(&shell.get_output().stdout).unwrap();
        assert_eq!(read.split_terminator('\0').collect::<Vec<_>>(), args);
    }

    #[test]
    fn shell_join_rejects_nul_byte() {
        let err = shell_join(&["a\0b".into()]).unwrap_err();
        assert_matches!(
            err,
            NinjaError::UnquotableArgument(ref s) if s == "a\0b",
            "expected UnquotableArgument(a\\0b), got {err:?}"
        );
    }

    #[test]
    fn ninja_reads_inline_cl_commands_at_the_byte_limit() {
        use assert_fs::prelude::*;
        use cabin_core::{CStandard, CxxStandard, LanguageStandard};

        let compile = |standard, source: &str, object: &str| {
            compile_with(|c| {
                c.compiler = "C:/Program Files/VC/cl.exe".into();
                c.standard = standard;
                c.source = source.into();
                c.object = object.into();
                c.depfile = Some(format!("{object}.d").into());
                c.arguments.extra_flags = vec!["/DNEW=$x".into(), String::new(), "/DNEW=$x".into()];
            })
        };
        let graph = msvc_graph_with(vec![
            compile(LanguageStandard::C(CStandard::C11), "src/$a one.c", "c.obj"),
            compile(
                LanguageStandard::Cxx(CxxStandard::Cxx17),
                "src/$b two.cc",
                "cpp.obj",
            ),
        ]);
        let expected: Vec<_> = graph
            .actions
            .iter()
            .map(|a| windows_join(&cabin_driver::lower(Dialect::Msvc, a).unwrap().command).unwrap())
            .collect();
        let limit = expected.iter().map(String::len).max().unwrap();

        // Use the production rules and force Windows quoting on every host.
        let mut manifest = render(&msvc_graph_with(Vec::new())).unwrap();
        write_graph_statements(
            &mut manifest,
            &graph,
            "cabin",
            (true, limit),
            || (),
            shell_join,
            |_| (String::new(), String::new()),
        )
        .unwrap();
        let dir = assert_fs::TempDir::new().unwrap();
        dir.child("build.ninja").write_str(&manifest).unwrap();
        let ran = assert_cmd::Command::new("ninja")
            .current_dir(dir.path())
            .args(["-t", "commands", "c.obj", "cpp.obj"])
            .assert()
            .success();
        let printed = std::str::from_utf8(&ran.get_output().stdout).unwrap();
        assert_eq!(printed.lines().collect::<Vec<_>>(), expected);
    }

    // ---- Windows command-line quoting (C runtime argument rules). ----
    // These exercise the pure joiner directly so the Windows quoting is
    // validated on every host, including non-Windows runners.

    #[test]
    fn windows_join_leaves_backslash_paths_and_flags_verbatim() {
        // The common MSVC argv: a bare compiler name, slash flags, and
        // backslash-laden object/source paths - none contain a space,
        // tab, or quote, so all pass through untouched. (POSIX `shlex`
        // would single-quote the backslash paths, which Windows
        // `CreateProcess` cannot launch - the whole reason this exists.)
        let joined = windows_join(&[
            "cl.exe".into(),
            "/nologo".into(),
            "/c".into(),
            r"/TpC:\build\src\main.cc".into(),
            r"/FoC:\build\obj\main.obj".into(),
        ])
        .unwrap();
        assert_eq!(
            joined,
            r"cl.exe /nologo /c /TpC:\build\src\main.cc /FoC:\build\obj\main.obj"
        );
    }

    #[test]
    fn windows_join_double_quotes_compiler_path_with_spaces() {
        // A PATH-resolved cl under `Program Files`.  Backslashes that
        // don't precede a quote stay single; the argument is wrapped so
        // `CreateProcess` reads the whole path as argv[0].
        let joined = windows_join(&[
            r"C:\Program Files\Microsoft Visual Studio\VC\cl.exe".into(),
            "/nologo".into(),
        ])
        .unwrap();
        assert_eq!(
            joined,
            "\"C:\\Program Files\\Microsoft Visual Studio\\VC\\cl.exe\" /nologo"
        );
    }

    #[test]
    fn windows_join_quotes_empty_argument() {
        // An empty argv element must survive as an empty token, which
        // requires explicit quotes.
        assert_eq!(windows_join(&[String::new()]).unwrap(), "\"\"");
    }

    #[test]
    fn windows_join_rejects_nul_byte() {
        let err = windows_join(&["a\0b".into()]).unwrap_err();
        assert_matches!(
            err,
            NinjaError::UnquotableArgument(ref s) if s == "a\0b",
            "expected UnquotableArgument(a\\0b), got {err:?}"
        );
    }

    #[test]
    fn render_includes_full_command_in_value() {
        let body = render(&graph_with(vec![compile_action()], vec![])).unwrap();
        // The build edge's `command = ` line round-trips back
        // through POSIX shell-style splitting to the exact argv
        // the action declared.  Tying the assertion to the
        // round-trip rather than a fixed quoted form keeps the
        // test stable when shlex tweaks its formatter.  The
        // Rule-template `command =` lines reference Ninja variables
        // (`$command`, `$checkcmd`, `$out`); the edge's command is the
        // literal argv with no `$`, so pick the line without one.
        let command_line = body
            .lines()
            .filter_map(|l| l.trim_start().strip_prefix("command = "))
            .find(|l| !l.contains('$'))
            .expect("edge command = line present");
        let split = shlex::split(command_line).expect("command must round-trip");
        // The edge carries the *lowered* GNU/Clang argv, including the
        // `-MD -MF <depfile>` dependency block the writer's lowering
        // injects for a depfile-bearing compile.
        assert_eq!(
            split,
            vec![
                "/opt/cabin/bin/cabin",
                "gcc-depfile",
                "/abs/build/main.o.d",
                "--",
                "/usr/bin/g++",
                "-std=c++17",
                "-O0",
                "-MD",
                "-MF",
                "/abs/build/main.o.d",
                "-c",
                "/abs/src/main.cc",
                "-o",
                "/abs/build/main.o",
            ],
        );
    }

    #[test]
    fn render_propagates_unquotable_argument_error() {
        let act = compile_with(|c| c.arguments.extra_flags.push("evil\0arg".into()));
        let err = render(&graph_with(vec![act], vec![])).unwrap_err();
        assert_matches!(
            err,
            NinjaError::UnquotableArgument(_),
            "expected UnquotableArgument, got {err:?}"
        );
    }

    #[test]
    fn write_build_ninja_creates_file_with_rendered_body() {
        let dir = assert_fs::TempDir::new().unwrap();
        let path = dir.path().join("build.ninja");
        let graph = graph_with(
            vec![compile_action()],
            vec![Utf8PathBuf::from("/abs/build/main.o")],
        );
        write_build_ninja(
            dir.path(),
            &path,
            &graph,
            Path::new("/opt/cabin/bin/cabin"),
            "{}",
        )
        .unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(body, render(&graph).unwrap());
    }

    #[test]
    fn write_build_ninja_replaces_existing_contents() {
        let dir = assert_fs::TempDir::new().unwrap();
        let path = dir.path().join("build.ninja");
        std::fs::write(&path, "stale\n").unwrap();
        let graph = graph_with(vec![compile_action()], vec![]);
        write_build_ninja(
            dir.path(),
            &path,
            &graph,
            Path::new("/opt/cabin/bin/cabin"),
            "{}",
        )
        .unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(body, render(&graph).unwrap());
    }

    #[test]
    fn every_edge_depends_on_the_toolchain_stamp() {
        let c_compile = compile_with(|c| {
            c.standard = cabin_core::LanguageStandard::C(cabin_core::CStandard::C11);
            c.source = Utf8PathBuf::from("/abs/src/util.c");
            c.object = Utf8PathBuf::from("/abs/build/util.o");
        });
        let assemble = BuildAction::Assemble(AssembleAction {
            depfile: None,
            ..assemble_action("jump")
        });
        let graph = graph_with(
            vec![
                compile_action(),
                c_compile,
                syntax_check_action(),
                assemble,
                archive_action(),
                link_action(),
            ],
            vec![],
        );
        let body = render(&graph).unwrap();
        let edges: Vec<&str> = body.lines().filter(|l| l.starts_with("build ")).collect();
        assert_eq!(edges.len(), 6, "{body}");
        assert!(body.contains(": c_compile /abs/src/util.c"), "{body}");
        for edge in edges {
            assert!(edge.ends_with(" | cabin-toolchain.json"), "{edge}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_flag_stamp_replaces_a_link() {
        let dir = assert_fs::TempDir::new().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let (stamp, target) = (root.join("stamp"), root.join("target"));
        std::fs::write(&target, "kept").unwrap();
        std::os::unix::fs::symlink(&target, &stamp).unwrap();
        let compile = compile_with(|c| c.flag_files = vec![stamp.clone()]);
        let mut graph = graph_with(vec![compile], vec![]);
        graph.flag_stamps.insert(stamp.clone(), "found".into());

        let path = dir.path().join("build.ninja");
        write_build_ninja(
            dir.path(),
            &path,
            &graph,
            Path::new("/opt/cabin/bin/cabin"),
            "{}",
        )
        .unwrap();

        assert!(std::fs::symlink_metadata(&stamp).unwrap().is_file());
        assert_eq!(std::fs::read_to_string(&stamp).unwrap(), "found");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "kept");
    }

    #[test]
    fn toolchain_stamp_is_rewritten_only_when_the_identity_changes() {
        let dir = assert_fs::TempDir::new().unwrap();
        let path = dir.path().join("build.ninja");
        let stamp = dir.path().join(TOOLCHAIN_STAMP);
        let graph = graph_with(vec![compile_action()], vec![]);
        let runner = Path::new("/opt/cabin/bin/cabin");
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1);
        let modified = || std::fs::metadata(&stamp).unwrap().modified().unwrap();

        write_build_ninja(dir.path(), &path, &graph, runner, "gcc 13").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&stamp)
            .unwrap()
            .set_modified(old)
            .unwrap();
        write_build_ninja(dir.path(), &path, &graph, runner, "gcc 13").unwrap();
        assert_eq!(modified(), old);

        write_build_ninja(dir.path(), &path, &graph, runner, "gcc 14").unwrap();
        assert_eq!(std::fs::read_to_string(&stamp).unwrap(), "gcc 14");
        assert!(modified() > old);
    }

    #[test]
    fn write_build_ninja_reports_destination_when_parent_directory_missing() {
        let dir = assert_fs::TempDir::new().unwrap();
        let missing_parent = dir.path().join("nonexistent").join("build.ninja");
        let graph = graph_with(vec![compile_action()], vec![]);
        let err = write_build_ninja(
            dir.path(),
            &missing_parent,
            &graph,
            Path::new("/opt/cabin/bin/cabin"),
            "{}",
        )
        .unwrap_err();
        match err {
            NinjaError::Io { path, .. } => assert_eq!(path, missing_parent),
            other => panic!("expected NinjaError::Io, got {other:?}"),
        }
    }

    /// The build file and the compile database need the header alike.  An
    /// empty one keeps its time, so that no compile runs again.
    #[test]
    fn a_gnu_build_directory_has_an_empty_header_and_an_msvc_one_is_left_alone() {
        type Write = fn(&Path, &Path, &BuildGraph) -> Result<bool, NinjaError>;
        let writers: [(&str, Write); 2] = [
            ("build.ninja", |profile_dir, path, graph| {
                let runner = Path::new("/opt/cabin/bin/cabin");
                write_build_ninja(profile_dir, path, graph, runner, "{}")
            }),
            ("compile_commands.json", |profile_dir, path, graph| {
                write_empty_header(profile_dir, graph.dialect)?;
                crate::write_compile_commands(path, graph)
            }),
        ];
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1);
        for (file, write) in writers {
            let dir = assert_fs::TempDir::new().unwrap();
            let path = dir.path().join("plan").join(file);
            std::fs::create_dir(dir.path().join("plan")).unwrap();
            let header = dir.path().join(EMPTY_HEADER);
            let gnu = graph_with(vec![compile_action()], vec![]);
            assert!(
                write(dir.path(), &path, &gnu).unwrap(),
                "a new {file} is a change"
            );
            assert_eq!(std::fs::read(&header).unwrap(), b"");

            let writable = std::fs::File::options().write(true).open(&header);
            writable.unwrap().set_modified(old).unwrap();
            write(dir.path(), &path, &gnu).unwrap();
            let kept = std::fs::metadata(&header).unwrap().modified().unwrap();
            assert_eq!(kept, old);

            std::fs::write(&header, "#define X\n").unwrap();
            assert!(
                !write(dir.path(), &path, &gnu).unwrap(),
                "{file} is the same"
            );
            assert_eq!(std::fs::read(&header).unwrap(), b"");

            let msvc = msvc_graph_with(vec![compile_action()]);
            std::fs::write(&header, "#define X\n").unwrap();
            write(dir.path(), &path, &msvc).unwrap();
            assert_eq!(std::fs::read(&header).unwrap(), b"#define X\n");
            std::fs::remove_file(&header).unwrap();
            write(dir.path(), &path, &msvc).unwrap();
            assert!(!header.exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_empty_header_replaces_a_link_even_to_an_empty_file() {
        let dir = assert_fs::TempDir::new().unwrap();
        let (header, target) = (dir.path().join(EMPTY_HEADER), dir.path().join("target"));
        std::fs::write(&target, "").unwrap();
        std::os::unix::fs::symlink(&target, &header).unwrap();
        write_empty_header(dir.path(), Dialect::GnuLike).unwrap();
        assert!(std::fs::symlink_metadata(&header).unwrap().is_file());
        assert!(target.is_file());
    }

    /// A compile of a source with modules, with a header map in `root` that
    /// says where to find the compiled `header` and another one.
    fn mapped_compile(root: &Utf8Path, format: ModuleFormat, header: &str) -> CompileAction {
        // In a map for GCC, a header's name ends at the first blank.
        let other = match format {
            ModuleFormat::Msvc => "b c.h",
            _ => "b.h",
        };
        let BuildAction::Compile(compile) = compile_with(|compile| {
            compile.standard = cabin_core::LanguageStandard::Cxx(cabin_core::CxxStandard::Cxx20);
            compile.header_map = Some(Box::new(HeaderMap {
                file: root.join("maps/main.map"),
                rows: vec![
                    (header.into(), "first.unit".into()),
                    (other.into(), "second.unit".into()),
                ],
            }));
            compile.modules = Some(Box::new(ModuleCompile {
                format,
                interface: None,
                map: root.join("main.o.modmap"),
                dyndep: root.join("app+modules.dd"),
            }));
        }) else {
            unreachable!("compile_with builds a compile");
        };
        compile
    }

    #[test]
    fn a_header_map_is_written_for_its_compile_and_not_for_the_scan() {
        for (dialect, format, expected) in [
            (
                Dialect::GnuLike,
                ModuleFormat::Gcc,
                "a.h first.unit\nb.h second.unit\n",
            ),
            (
                Dialect::Msvc,
                ModuleFormat::Msvc,
                "\u{feff}/headerUnit a.h=first.unit\n/headerUnit \"b c.h=second.unit\"\n",
            ),
        ] {
            let dir = assert_fs::TempDir::new().unwrap();
            let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
            let scan = CompileAction {
                mode: CompileMode::Scan {
                    report: root.join("main.o.ddi"),
                    scanner: None,
                },
                ..mapped_compile(&root, format, "scan.h")
            };
            let compile = mapped_compile(&root, format, "a.h");
            let mut graph = graph_with(vec![BuildAction::Compile(compile)], vec![]);
            graph.dialect = dialect;
            let path = dir.path().join("build.ninja");
            // The second time, only the scan could write the map.
            for action in [None, Some(BuildAction::Compile(scan))] {
                graph.actions.extend(action);
                write_build_ninja(
                    dir.path(),
                    &path,
                    &graph,
                    Path::new("/opt/cabin/bin/cabin"),
                    "{}",
                )
                .unwrap();
                let map = std::fs::read_to_string(root.join("maps/main.map")).unwrap();
                assert_eq!(map, expected);
            }
        }
    }

    #[test]
    fn a_directory_that_cannot_be_made_is_named_and_keeps_the_build_file() {
        let dir = assert_fs::TempDir::new().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let path = dir.path().join("build.ninja");
        std::fs::write(&path, "before").unwrap();
        std::fs::write(root.join("maps"), "a file").unwrap();
        let compile = mapped_compile(&root, ModuleFormat::Gcc, "a.h");
        let graph = graph_with(vec![BuildAction::Compile(compile)], vec![]);
        assert_matches!(
            write_build_ninja(dir.path(), &path, &graph, Path::new("/opt/cabin/bin/cabin"), "{}"),
            Err(NinjaError::Io { path, .. }) if path == root.join("maps")
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"before");
    }

    #[test]
    fn a_graph_that_cannot_be_rendered_changes_no_file() {
        let dir = assert_fs::TempDir::new().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let stamp = root.join("flags");
        let graph = |header, last: BuildAction| {
            let mut compile = mapped_compile(&root, ModuleFormat::Gcc, header);
            compile.flag_files = vec![stamp.clone()];
            let mut graph = graph_with(vec![BuildAction::Compile(compile), last], vec![]);
            graph.flag_stamps.insert(stamp.clone(), header.into());
            graph
        };
        let files = [
            "build.ninja",
            TOOLCHAIN_STAMP,
            "flags",
            "maps/main.map",
            EMPTY_HEADER,
        ];
        let read = || files.map(|file| std::fs::read_to_string(root.join(file)).unwrap());
        let write = |graph: &BuildGraph, identity| {
            let path = dir.path().join("build.ninja");
            write_build_ninja(
                dir.path(),
                &path,
                graph,
                Path::new("/opt/cabin/bin/cabin"),
                identity,
            )
        };
        write(&graph("a.h", archive_action()), "gcc 13").unwrap();
        std::fs::write(root.join(EMPTY_HEADER), "damaged").unwrap();
        let before = read();

        let no_name = compile_with(|compile| compile.object = Utf8PathBuf::new());
        let refused = write(&graph("c.h", no_name), "gcc 14");
        assert_matches!(refused, Err(NinjaError::EmptyPath));
        assert_eq!(read(), before);

        write(&graph("c.h", archive_action()), "gcc 14").unwrap();
        for (file, (now, before)) in files.iter().zip(read().iter().zip(&before)) {
            assert!(*file == "build.ninja" || now != before, "{file}");
        }
    }

    #[test]
    fn unchanged_build_ninja_keeps_its_modification_time() {
        let dir = assert_fs::TempDir::new().unwrap();
        let path = dir.path().join("build.ninja");
        let runner = Path::new("/opt/cabin/bin/cabin");
        let graph = graph_with(vec![compile_action()], vec![]);
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1);
        let modified = || std::fs::metadata(&path).unwrap().modified().unwrap();

        assert!(write_build_ninja(dir.path(), &path, &graph, runner, "{}").unwrap());
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(!write_build_ninja(dir.path(), &path, &graph, runner, "{}").unwrap());
        assert_eq!(modified(), old);

        let changed = graph_with(vec![compile_action(), link_action()], vec![]);
        assert!(write_build_ninja(dir.path(), &path, &changed, runner, "{}").unwrap());
        assert!(modified() > old);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            render(&changed).unwrap()
        );
    }

    #[test]
    fn pipe_in_a_path_expands_from_the_file_level_variable() {
        let body = render(&graph_with(vec![], vec![Utf8PathBuf::from("/abs/a|b")])).unwrap();
        assert!(body.contains("\npipe = |\n"), "{body}");
        assert!(body.contains("default /abs/a${pipe}b\n"), "{body}");
    }

    #[test]
    fn depfile_ninja_cannot_read_is_reported_through_cabin_depfile() {
        let plain = render(&graph_with(vec![compile_action()], vec![])).unwrap();
        assert!(!plain.contains("deps = msvc"), "{plain}");
        let edges = [
            compile_with(|c| c.source = Utf8PathBuf::from("/abs/a;b/main.cc")),
            compile_with(|c| c.object = Utf8PathBuf::from("/abs/it's/main.o")),
            compile_with(|c| c.arguments.include_dirs = vec!["/abs/a|b/include".into()]),
            compile_with(|c| c.arguments.system_include_dirs = vec!["/abs/a*b".into()]),
            compile_with(|c| c.arguments.extra_flags = vec!["-I/abs/a&b".into()]),
            compile_with(|c| {
                // The GNU dialect ignores the MSVC compiler selection.
                c.clang_cl = true;
                c.arguments.extra_flags = vec!["-isystem".into(), "/Data=SDK/inc;v2".into()];
            }),
            compile_with(|c| c.arguments.provider_flags = vec!["-I/abs/a^b".into()]),
            compile_with(|c| {
                c.arguments.provider_flags = vec!["-DMSG=a;b".into(), "-I/abs/a^b".into()];
            }),
            compile_with(|c| c.pch = Some(PchUse::Text("/abs/a;b/prefix.h".into()))),
            compile_with(|c| {
                c.sysroot = Some(cabin_core::Sysroot {
                    path: "/abs/a;b/sdk".into(),
                    apple: false,
                });
            }),
            BuildAction::Assemble(AssembleAction {
                sysroot: Some(cabin_core::Sysroot {
                    path: "/abs/a;b/sdk".into(),
                    apple: false,
                }),
                ..assemble_action("main")
            }),
        ];
        for edge in edges {
            let body = render(&graph_with(vec![edge], vec![])).unwrap();
            assert!(
                body.contains("  command = /opt/cabin/bin/cabin depfile /abs/build/main.o.d -- "),
                "{body}"
            );
            assert!(
                body.contains(
                    r"  depfile = /abs/build/main.o.d
  deps = msvc
  msvc_deps_prefix = cabin-depfile:
"
                ),
                "{body}"
            );
        }
        // A define never names a file, so it keeps the depfile as is.
        let defines = [
            compile_with(|c| c.arguments.defines = vec!["MSG=\"it's\"".into()]),
            compile_with(|c| c.arguments.extra_flags = vec!["-DMSG=\"it's\"".into()]),
        ];
        for define in defines {
            let body = render(&graph_with(vec![define], vec![])).unwrap();
            assert!(!body.contains("deps = msvc"), "{body}");
        }
    }

    #[test]
    fn the_inline_limit_counts_bytes_of_the_quoted_command() {
        let mut action = link_action();
        if let BuildAction::Link(link) = &mut action {
            link.inputs.push("many bytes/é.o".into());
        }
        let edge = cabin_driver::lower(Dialect::GnuLike, &action).unwrap();
        let runner = ["/opt/cabin/bin/cabin", "discard", "/abs/build/hello", "--"];
        let argv = [runner.map(str::to_owned).as_slice(), &edge.command].concat();
        let line = command_line(&argv).unwrap();
        let graph = graph_with(vec![action], vec![]);
        let at_limit = |limit| {
            render_with_inline_limit(&graph, Path::new("/opt/cabin/bin/cabin"), limit).unwrap()
        };
        assert!(!at_limit(line.len()).contains("rspfile"));
        assert!(at_limit(line.len() - 1).contains("rspfile = /abs/build/hello+.rsp"));
    }

    #[test]
    fn the_host_quotes_the_gnu_archiver_with_or_without_a_response_file() {
        let mut action = archive_action();
        if let BuildAction::Archive(ar) = &mut action {
            ar.archiver = r"tools\ar".into();
        }
        let graph = graph_with(vec![action], vec![]);
        for limit in [0, usize::MAX] {
            let body = render_with_inline_limit(&graph, Path::new("cabin"), limit).unwrap();
            let line = body
                .lines()
                .find_map(|s| s.strip_prefix("  archivecmd = "))
                .unwrap();
            if cfg!(windows) {
                assert!(line.starts_with(r"tools\ar "), "{line}");
            } else {
                assert_eq!(shlex::split(line).unwrap()[0], r"tools\ar");
            }
        }
    }

    #[test]
    fn long_archive_and_link_commands_pass_arguments_in_a_response_file() {
        let archive = BuildAction::Archive(ArchiveAction {
            archiver: Utf8PathBuf::from("/usr/bin/ar"),
            windows_rsp_quoting: false,
            output: Utf8PathBuf::from("/abs/build/libfoo.a"),
            inputs: vec![
                Utf8PathBuf::from("/abs/build/a b.o"),
                Utf8PathBuf::from("/abs/build/it's\\\"$x.o"),
            ],
            description: "AR /abs/build/libfoo.a".into(),
        });
        let graph = graph_with(vec![archive, link_action()], vec![]);
        assert!(!render(&graph).unwrap().contains("rspfile"));

        let body = render_with_inline_limit(&graph, Path::new("/opt/cabin/bin/cabin"), 0).unwrap();
        assert!(
            body.contains(
                r#"  archivecmd = /usr/bin/ar @/abs/build/libfoo.a+.rsp
  rspfile = /abs/build/libfoo.a+.rsp
  rspfile_content = crs /abs/build/libfoo.a /abs/build/a\ b.o /abs/build/it\'s\\\"$$x.o
"#
            ),
            "{body}"
        );
        assert!(
            body.contains(
                r"  command = /opt/cabin/bin/cabin discard /abs/build/hello -- /usr/bin/g++ @/abs/build/hello+.rsp
  rspfile = /abs/build/hello+.rsp
  rspfile_content = /abs/build/main.o -o /abs/build/hello
"
            ),
            "{body}"
        );
    }

    #[test]
    fn llvm_ar_response_files_are_quoted_like_a_command_line_on_windows() {
        let archive = BuildAction::Archive(ArchiveAction {
            archiver: Utf8PathBuf::from("/usr/bin/llvm-ar"),
            windows_rsp_quoting: true,
            output: Utf8PathBuf::from("/abs/build/libfoo.a"),
            inputs: vec![Utf8PathBuf::from("/abs/build/a b.o")],
            description: "AR /abs/build/libfoo.a".into(),
        });
        let body = render_with_inline_limit(
            &graph_with(vec![archive], vec![]),
            Path::new("/opt/cabin/bin/cabin"),
            0,
        )
        .unwrap();
        let (option, content) = if cfg!(windows) {
            (
                "--rsp-quoting=windows ",
                "crs /abs/build/libfoo.a \"/abs/build/a b.o\"",
            )
        } else {
            ("", "crs /abs/build/libfoo.a /abs/build/a\\ b.o")
        };
        assert!(
            body.contains(&format!(
                r"  archivecmd = /usr/bin/llvm-ar {option}@/abs/build/libfoo.a+.rsp
  rspfile = /abs/build/libfoo.a+.rsp
  rspfile_content = {content}
"
            )),
            "{body}"
        );
    }

    #[test]
    fn long_clang_cl_scans_keep_capture_and_the_real_depfile() {
        let report = "C:/my build/m.obj.ddi";
        let depfile = "C:/my build/m.obj.ddi.d";
        let response = "C:/my build/m.obj.ddi.rsp";
        let scanner = "C:/llvm/bin/clang-scan-deps.exe";
        let driver = "C:/llvm/bin/clang-cl.exe";
        let action = compile_with(|c| {
            c.compiler = driver.into();
            c.clang_cl = true;
            c.clang_depfile = true;
            c.module_response = Some(response.into());
            c.standard = cabin_core::LanguageStandard::Cxx(cabin_core::CxxStandard::Cxx20);
            c.source = "C:/my src/m.ixx".into();
            c.object = "C:/my build/m.obj".into();
            c.depfile = Some(depfile.into());
            c.mode = CompileMode::Scan {
                scanner: Some(scanner.into()),
                report: report.into(),
            };
            c.modules = Some(Box::new(cabin_driver::ModuleCompile {
                format: cabin_driver::ModuleFormat::ClangCl,
                map: "C:/my build/m.obj.modmap".into(),
                interface: Some("C:/my build/m.obj.pcm".into()),
                dyndep: "C:/my build/app+modules.dd".into(),
            }));
        });
        let edge = cabin_driver::lower(Dialect::Msvc, &action).unwrap();
        assert_eq!(edge.outputs, [report]);
        for path in [depfile, response] {
            assert!(action.products().iter().any(|p| p.as_str() == path));
        }
        for (translate, verb) in [(false, "gcc-depfile"), (true, "depfile")] {
            let values = edge_bindings(
                &action,
                &edge,
                Dialect::Msvc,
                ("cabin", translate),
                (true, 0),
                windows_join,
                |_| unreachable!(),
            )
            .unwrap();
            let expected = [
                "cabin",
                verb,
                depfile,
                "--",
                "cabin",
                "capture",
                report,
                "--",
                scanner,
                "-format=p1689",
                "--",
                driver,
                &format!("@{response}"),
            ]
            .map(String::from);
            let short = windows_join(&expected).unwrap();
            assert!(
                values
                    .iter()
                    .any(|(v, s)| matches!(v, Variable::Command) && *s == short)
            );
            assert!(
                values
                    .iter()
                    .any(|(v, s)| matches!(v, Variable::Rspfile) && s == response)
            );
            let body = format!(
                "\u{feff}{}",
                cabin_driver::join_args(true, &edge.command[4..])
            );
            assert!(
                values
                    .iter()
                    .any(|(v, s)| matches!(v, Variable::RspfileContent) && *s == body)
            );
            assert!(body.contains("-xc++-module") && body.contains("/clang:-MQ"));
            assert!(!body.contains("/scanDependencies") && !body.contains(".modmap"));
        }
    }

    #[test]
    fn long_cl_commands_keep_the_module_map_outside_the_response_file() {
        use cabin_core::{CxxStandard, LanguageStandard};
        use cabin_driver::{ModuleCompile, ModuleFormat};

        let driver = "C:/Program Files/VC/cl.exe";
        let map = "C:/my build/m.obj.modmap";
        for mode in [
            CompileMode::Scan {
                report: "C:/my build/m.obj.ddi".into(),
                scanner: None,
            },
            CompileMode::Object,
            CompileMode::SyntaxOnly {
                stamp: "C:/my build/m.stamp".into(),
            },
        ] {
            let scan = matches!(mode, CompileMode::Scan { .. });
            let file = if scan {
                "C:/my build/m.obj.ddi.d"
            } else {
                "C:/my build/m.obj.d"
            };
            let action = compile_with(|c| {
                c.compiler = driver.into();
                c.standard = LanguageStandard::Cxx(CxxStandard::Cxx20);
                c.source = "C:/my src/m.cc".into();
                c.object = "C:/my build/m.obj".into();
                c.depfile = Some(file.into());
                c.mode = mode;
                c.modules = Some(Box::new(ModuleCompile {
                    format: ModuleFormat::Msvc,
                    map: map.into(),
                    interface: None,
                    dyndep: "C:/my build/app+modules.dd".into(),
                }));
            });
            let edge = cabin_driver::lower(Dialect::Msvc, &action).unwrap();
            let inline = windows_join(&edge.command).unwrap();
            let rsp = response_command(&action, &edge, Dialect::Msvc, true, &inline, 0).unwrap();
            assert!(edge.depfile.is_none());
            let mut expected = vec![driver.to_owned()];
            if !scan {
                expected.push(format!("@{map}"));
            }
            let body = cabin_driver::join_args(true, &edge.command[expected.len()..]);
            expected.push(format!("@{file}"));
            assert_eq!(rsp.argv, expected);
            let [
                (Variable::Rspfile, path),
                (Variable::RspfileContent, content),
            ] = rsp.bindings.as_slice()
            else {
                panic!("expected a flat response file");
            };
            assert_eq!(path, file);
            assert!(action.products().iter().any(|p| p.as_str() == path));
            assert_eq!(content, &format!("\u{feff}{body}"));
            assert!(!content.contains(map));

            let mut with_flags = action;
            let BuildAction::Compile(c) = &mut with_flags else {
                unreachable!()
            };
            c.arguments.extra_flags.push("@my options.rsp".into());
            let edge = cabin_driver::lower(Dialect::Msvc, &with_flags).unwrap();
            let inline = windows_join(&edge.command).unwrap();
            assert!(
                response_command(&with_flags, &edge, Dialect::Msvc, true, &inline, 0).is_none()
            );
        }
    }

    #[test]
    fn windows_msvc_substitutes_only_the_first_complete_input_run() {
        let action = archive_action();
        let bindings = |inputs: &[Utf8PathBuf], args: &[&str]| {
            let args = args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
            response_file_bindings(
                &action,
                inputs,
                &args,
                Dialect::Msvc,
                true,
                "out.rsp".into(),
            )
        };
        let repeated = ["a.obj".into(), "a.obj".into()];
        let split = bindings(&repeated, &["a.obj", "/x", "a.obj", "a.obj", "a.obj"]);
        let [
            (Variable::RspFile, file),
            (Variable::RspHead, head),
            (Variable::RspTail, tail),
        ] = split.as_slice()
        else {
            panic!("expected a split response file");
        };
        assert_eq!(file, "out.rsp");
        assert_eq!(head, "\u{feff}a.obj /x");
        assert_eq!(tail, "a.obj");

        for inputs in [repeated.as_slice(), &[]] {
            let flat = bindings(inputs, &["a.obj", "/x"]);
            let [(Variable::Rspfile, _), (Variable::RspfileContent, content)] = flat.as_slice()
            else {
                panic!("expected a flat response file");
            };
            assert_eq!(content, "\u{feff}a.obj /x");
        }

        let accented = ["é.obj".into()];
        assert_eq!(bindings(&accented, &["/x", "é.obj"]).len(), 3);
        // Ninja would not quote the second one.
        let spaced = ["a.obj".into(), "a\u{3000}/b.obj".into()];
        let flat = bindings(&spaced, &["/x", "a.obj", "a\u{3000}/b.obj"]);
        let [(Variable::Rspfile, _), (Variable::RspfileContent, content)] = flat.as_slice() else {
            panic!("expected a flat response file");
        };
        assert_eq!(content, "\u{feff}/x a.obj \"a\u{3000}/b.obj\"");
    }

    #[test]
    fn msvc_response_files_list_inputs_one_per_line_after_a_byte_order_mark() {
        let archive = BuildAction::Archive(ArchiveAction {
            archiver: Utf8PathBuf::from("C:/VC/lib.exe"),
            windows_rsp_quoting: true,
            output: Utf8PathBuf::from("C:/b/foo.lib"),
            inputs: vec![
                Utf8PathBuf::from("C:/b/a b.obj"),
                Utf8PathBuf::from("C:/b/c.obj"),
            ],
            description: "LIB C:/b/foo.lib".into(),
        });
        let link = BuildAction::Link(LinkAction {
            linker: Utf8PathBuf::from("C:/VC/cl.exe"),
            clang_cl: false,
            target: None,
            sysroot: None,
            output: Utf8PathBuf::from("C:/b/$app.exe"),
            produces: cabin_driver::LinkOutput::Executable,
            rpath: Vec::new(),
            rpath_link: Vec::new(),
            inputs: vec![
                Utf8PathBuf::from("C:/b/main.obj"),
                Utf8PathBuf::from("C:/b/foo.lib"),
            ],
            arguments: vec!["/DEBUG".into()],
            link_libs: vec!["ws2_32".into()],
            frameworks: vec![],
            weak_frameworks: vec![],
            rerun_stamp: None,
            flag_files: Vec::new(),
            description: "LINK C:/b/$app.exe".into(),
        });
        let body = render_with_inline_limit(
            &msvc_graph_with(vec![archive, link]),
            Path::new("/opt/cabin/bin/cabin"),
            0,
        )
        .unwrap();
        // Ninja quotes `$in_newline` for the host, which MSVC tools read
        // only on Windows; `/link` and its options share the last line.
        let expected: &[&str] = if cfg!(windows) {
            &[
                "  rspfile = $rsp_file\n  rspfile_content = $rsp_head $in_newline $rsp_tail\n",
                "  rsp_file = C:/b/foo.lib+.rsp\n  rsp_head = \u{feff}/nologo /OUT:C:/b/foo.lib\n  \
                 rsp_tail = \n",
                "  rsp_file = C:/b/$$app.exe+.rsp\n  rsp_head = \u{feff}/nologo\n  rsp_tail = ws2_32.lib /FeC:/b/$$app.exe /link \
                 /SUBSYSTEM:CONSOLE /DEBUG\n",
            ]
        } else {
            &[
                "  rspfile_content = \u{feff}/nologo /OUT:C:/b/foo.lib \"C:/b/a b.obj\" C:/b/c.obj\n",
                "  rspfile_content = \u{feff}/nologo C:/b/main.obj C:/b/foo.lib ws2_32.lib \
                 /FeC:/b/$$app.exe /link /SUBSYSTEM:CONSOLE /DEBUG\n",
            ]
        };
        for line in expected {
            assert!(body.contains(line), "{body}");
        }
    }

    /// `docs/toolchains.md` names the length up to which a command stays as it
    /// is.
    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn a_command_longer_than_the_documented_length_goes_into_a_response_file() {
        let longest = if cfg!(windows) { 24 } else { 120 } * 1024;
        for (action, file) in [
            (archive_action(), "@/abs/build/libfoo.a+.rsp"),
            (link_action(), "@/abs/build/hello+.rsp"),
        ] {
            let command = |padding: usize| {
                let long = format!("/abs/{}.o", "x".repeat(padding));
                let mut action = action.clone();
                match &mut action {
                    BuildAction::Archive(archive) => archive.inputs.push(long.into()),
                    BuildAction::Link(link) => link.inputs.push(long.into()),
                    _ => unreachable!("neither an archive nor a link"),
                }
                let graph = graph_with(vec![action], vec![]);
                let body = render(&graph).unwrap();
                let (_, command) = body
                    .lines()
                    .rev()
                    .find_map(|line| line.split_once("command = ").or(line.split_once("cmd = ")))
                    .unwrap();
                command.to_owned()
            };
            let padding = longest - command(0).len();
            let inline = command(padding);
            assert_eq!(inline.len(), longest);
            assert!(!inline.contains(file));
            assert!(command(padding + 1).contains(file));
        }
    }

    #[test]
    fn a_link_that_clang_cl_would_garble_is_refused_on_windows() {
        let BuildAction::Link(mut link) = link_action() else {
            unreachable!("link_action builds a link");
        };
        link.clang_cl = true;
        link.inputs = vec!["C:/b/\u{4e0a}.obj".into()];
        let graph = msvc_graph_with(vec![BuildAction::Link(link)]);
        let render = |limit| render_with_inline_limit(&graph, Path::new("cabin"), limit);
        if cfg!(windows) {
            assert_matches!(
                render(0),
                Err(NinjaError::UnlinkableByClangCl(argument)) if argument == "C:/b/\u{4e0a}.obj"
            );
        } else {
            render(0).unwrap();
        }
        render(1000).unwrap();
    }

    #[test]
    fn a_difference_anywhere_in_a_multi_block_file_is_written() {
        let dir = assert_fs::TempDir::new().unwrap();
        let path = dir.path().join("big");
        let write = |body: &[u8]| {
            let mut changed = Changed::default();
            let differs = changed.add(&path, body);
            changed.write().unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), body);
            differs
        };
        // Three full 64 KiB blocks and a partial one.
        let mut body = vec![b'a'; 200 * 1024];
        assert!(write(&body));
        assert!(!write(&body));

        *body.last_mut().unwrap() = b'b';
        assert!(write(&body));
        assert!(write(&body[..body.len() - 1]));
    }

    /// A file whose directory is missing cannot be written.
    #[test]
    fn each_file_is_replaced_and_the_first_error_is_given() {
        let dir = assert_fs::TempDir::new().unwrap();
        // Three files in each chunk but the last, which has one.
        let count = 3 * (WRITES_AT_ONCE - 1) + 1;
        let write = |text: &str, writable: usize| {
            let mut changed = Changed::default();
            for index in 0..count {
                let parent = if index < writable { "." } else { "missing" };
                let file = dir.path().join(parent).join(index.to_string());
                changed.add(&file, format!("{text} {index}"));
            }
            changed.write()
        };
        write("old", count).unwrap();
        write("new", count).unwrap();
        for index in 0..count {
            let written = std::fs::read_to_string(dir.path().join(index.to_string())).unwrap();
            assert_eq!(written, format!("new {index}"));
        }
        // The first that fails is the last of its chunk, so most of the
        // later chunks have failed by then.
        let error = write("newer", 8).unwrap_err();
        assert!(
            matches!(&error, NinjaError::Io { path, .. } if path.ends_with("missing/8")),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_another_of_the_files_is_replaced() {
        let dir = assert_fs::TempDir::new().unwrap();
        let (one, two) = (dir.path().join("one"), dir.path().join("two"));
        std::fs::write(&one, "same").unwrap();
        std::os::unix::fs::symlink(&one, &two).unwrap();
        let mut changed = Changed::default();
        assert!(changed.add(&one, "other"));
        assert!(changed.add(&two, "same"));
        changed.write().unwrap();
        assert_eq!(std::fs::read_to_string(&two).unwrap(), "same");
    }

    #[test]
    fn only_a_file_read_to_its_end_can_hold_the_same() {
        let dir = assert_fs::TempDir::new().unwrap();
        let path = dir.path().join("big");
        let body = vec![b'a'; 200 * 1024];
        std::fs::write(&path, &body).unwrap();
        assert!(holds(&path, &body));
        for index in [0, 100 * 1024] {
            let mut other = body.clone();
            other[index] = b'b';
            assert!(!holds(&path, &other), "byte {index}");
        }
        assert!(!holds(&path, &[&body[..], b"a"].concat()));

        // The kernel gives these files no length.  The first has a text, and
        // nothing is mapped where a read of the second starts.
        #[cfg(target_os = "linux")]
        for (file, read) in [("/proc/self/stat", Some(1)), ("/proc/self/mem", None)] {
            if let Ok(mut open) = std::fs::File::open(file) {
                assert_eq!(open.metadata().unwrap().len(), 0);
                assert_eq!(open.read(&mut [0]).ok(), read);
                assert!(!holds(Path::new(file), b""), "{file}");
            }
        }
    }

    /// The proofs assume this of the derived `clone`.
    #[test]
    fn a_compile_that_shows_its_includes_differs_in_nothing_else() {
        let compile = |clang_depfile| CompileAction {
            standard: cabin_core::LanguageStandard::C(cabin_core::CStandard::C17),
            gnu_extensions: true,
            source: "source".into(),
            object: "object".into(),
            mode: CompileMode::SyntaxOnly {
                stamp: "stamp".into(),
            },
            depfile: Some("depfile".into()),
            clang_depfile,
            module_response: Some("response".into()),
            clang_cl: true,
            compiler: "compiler".into(),
            target: Some("target".into()),
            sysroot: Some(cabin_core::Sysroot {
                path: "sysroot".into(),
                apple: true,
            }),
            compiler_wrapper: Some("wrapper".into()),
            arguments: CompileArguments {
                opt_level: OptLevel::O3,
                debug_info: true,
                define_ndebug: true,
                include_dirs: vec!["include".into()],
                system_include_dirs: vec!["system".into()],
                defines: vec!["DEFINE".into()],
                instruction_sets: vec![cabin_core::InstructionSet::Avx2],
                fp_contract: Some(cabin_core::FpContract::Off),
                float_store: true,
                strict_aliasing: false,
                wrapv: true,
                objc_arc: true,
                pic: true,
                dynamic_runtime: true,
                zc_cplusplus: true,
                enable_cxx_modules: true,
                provider_flags: vec!["provider".into()],
                extra_flags: vec!["extra".into()],
            },
            modules: Some(Box::new(ModuleCompile {
                format: ModuleFormat::ClangCl,
                interface: Some("interface".into()),
                map: "map".into(),
                dyndep: "dyndep".into(),
            })),
            header_units: vec!["unit".into()],
            header_map: Some(Box::new(HeaderMap {
                file: "header map".into(),
                rows: vec![("header".into(), "unit".into())],
            })),
            pch: Some(PchUse::Text("pch".into())),
            flag_files: vec!["flags".into()],
            description: "description".into(),
        };
        assert_eq!(
            crate::trusted::show_includes(&compile(true)),
            compile(false)
        );
    }
}
