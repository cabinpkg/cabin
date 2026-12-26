//! The result file: what a build script reports, one directive a line.
//!
//! The file is UTF-8.  A line ends with `\n` or `\r\n`; an empty one, one
//! starting with `#`, and one repeating an earlier line exactly are
//! skipped.  A directive's fields are separated by one space, and its
//! last field is the rest of the line:
//!
//! - `include-dir <target> <directory>`: a further include directory of
//!   the target, as its manifest's `include-dirs` are.  It is under
//!   `CABIN_OUT_DIR`, or under the directory a `CABIN_SDK_*` variable
//!   names;
//! - `define <target> <NAME[=value]>`: a further entry of the target's
//!   `defines`;
//! - `interface-define <target> <NAME[=value]>`: a further entry of a
//!   library's `interface-defines`, of a macro it does not define yet;
//! - `source <target> <file>`: a source under `CABIN_OUT_DIR` the target
//!   compiles after its own;
//! - `external <target>`: the script supplies this library.  Cabin
//!   builds nothing of the target, and what depends on it gets what the
//!   script's lines say and none of what the manifest declares.  It
//!   comes before every other line naming the target, which takes no
//!   `define` or `source` and at least one `link-file` or `pkg-config`;
//! - `link-file <target> <file>`: a library file an `external` target is
//!   linked from, under `CABIN_OUT_DIR` or under the directory a
//!   `CABIN_SDK_*` variable names, in the order of the lines.  It is a
//!   `.lib` for an MSVC-style link, and is not built for another
//!   machine;
//! - `pkg-config <target> <module> [<requirement>]`: a pkg-config module
//!   an `external` target's include directories, compile flags, and link
//!   flags come from, at a version the requirement accepts.  Cabin asks
//!   pkg-config itself, outside the script's confinement.  Not for an
//!   MSVC-style link, whose tools take none of those flags;
//! - `rerun-if-changed <path>`: a file or directory the script's
//!   result depends on.  Once a script names one, it runs again only
//!   when one it named changes, not whenever a file of the package
//!   does.  It is one the script may read in the package, or under the
//!   directory a `CABIN_SDK_*` variable names.  A directory stands for
//!   every file and symlink beneath it, not for what a symlink leads to.
//!
//! Every path is absolute, is spelled with no `..` beneath a directory
//! the script was given (`CABIN_OUT_DIR`, `CABIN_MANIFEST_DIR`, a
//! `CABIN_SDK_*` value), and leads to something that exists.  A target
//! is one the package declares and this build enables.

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use cabin_build::BuildScriptOutput;
use cabin_core::{escape_control_chars, is_valid_interface_define, macro_name};
use cabin_package::archive::EXCLUDED_DIR_NAMES;
use camino::{Utf8Path, Utf8PathBuf};
use thiserror::Error;
use vstd::prelude::*;

use crate::Script;

/// Why a line of the result file is refused.  The text a script wrote
/// is escaped for the terminal.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum Invalid {
    #[error("the file is not UTF-8")]
    NotUtf8,
    #[error("`{}` is not a directive", escape_control_chars(.0))]
    UnknownDirective(String),
    #[error("`{0}` takes a target and a value")]
    MissingValue(&'static str),
    #[error("the package has no target `{}`", escape_control_chars(.0))]
    UnknownTarget(String),
    #[error("target `{target}` is not built: it requires the feature `{}`", missing.join("`, `"))]
    DisabledTarget {
        target: String,
        missing: Vec<String>,
    },
    #[error("`{directive}` does not apply to `{target}`, a {kind} target")]
    Kind {
        directive: &'static str,
        target: String,
        kind: &'static str,
    },
    #[error(
        "`{}` is not `NAME` or `NAME=value` with a C identifier for `NAME`",
        escape_control_chars(.0)
    )]
    Define(String),
    #[error("target `{target}` already defines `{name}` for what depends on it")]
    Redefined { target: String, name: String },
    #[error("`external {0}` comes before every other line that names `{0}`")]
    ExternalLate(String),
    #[error(
        "`{directive}` does not apply to `{target}`, which `external` says Cabin does not build"
    )]
    External {
        directive: &'static str,
        target: String,
    },
    #[error("`{directive}` applies to a library an `external {target}` line names first")]
    NotExternal {
        directive: &'static str,
        target: String,
    },
    #[error("`external {0}` needs a `link-file` or a `pkg-config` line for `{0}`")]
    NothingToLink(String),
    #[error("`{}` is not a pkg-config module's name", escape_control_chars(.0))]
    Module(String),
    #[error(
        "`pkg-config` does not apply to an MSVC-style build, whose tools take none of the flags it reports"
    )]
    PkgConfigMsvc,
    #[error("`{}` is built for {built}, and this build is for {machine}", escape_control_chars(.path))]
    Machine {
        path: String,
        built: &'static str,
        machine: String,
    },
    #[error("`{}` {problem}", escape_control_chars(.path))]
    Path { path: String, problem: &'static str },
}

/// What a result file says.
#[derive(Debug, Default)]
pub(crate) struct Report {
    pub(crate) targets: BTreeMap<String, BuildScriptOutput>,
    /// The `rerun-if-changed` paths, resolved.
    pub(crate) inputs: Vec<PathBuf>,
}

/// A script's paths, each resolved.  The confinement grants where a
/// path leads, and a script reaches one spelled through a symlink only
/// if it may read the symlink, so it is given these.
#[derive(Debug)]
pub(crate) struct Regions {
    pub(crate) root: PathBuf,
    pub(crate) build_dir: PathBuf,
    /// [`Script::dir`].
    pub(crate) dir: PathBuf,
    /// `CABIN_OUT_DIR`, in [`Self::dir`].
    pub(crate) out: PathBuf,
    pub(crate) executable: PathBuf,
    /// [`Script::tools`], in their order.
    pub(crate) tools: Vec<PathBuf>,
    /// The directories `CABIN_SDK_*` variables name, each as spelled,
    /// where a script's paths start, and as resolved, where they lead.
    pub(crate) sdks: Vec<PathBuf>,
    /// The same directories, as spelled only.
    pub(crate) offered: Vec<PathBuf>,
}

impl Regions {
    /// Whether the script reads the entry `name` of the package's root:
    /// not one a package archive leaves out by name, nor what holds the
    /// build directory.
    pub(crate) fn reads(&self, name: &OsStr) -> bool {
        !left_out(name) && !self.build_dir.starts_with(self.root.join(name))
    }
}

/// Whether a package archive leaves out a directory named `name`.  The
/// names are compared as the archive compares them, exactly: a
/// version-control system writes its directory under one spelling.
pub(crate) fn left_out(name: &OsStr) -> bool {
    EXCLUDED_DIR_NAMES
        .iter()
        .any(|excluded| name == OsStr::new(excluded))
}

pub(crate) const NOT_OUTPUT: &str = "is not under `CABIN_OUT_DIR`";
pub(crate) const NOT_OFFERED: &str = "is neither under `CABIN_OUT_DIR` nor under a directory a `CABIN_SDK_*` variable names; the manifest's `include-dirs` list the package's own";
pub(crate) const NOT_LINKABLE: &str =
    "is neither under `CABIN_OUT_DIR` nor under a directory a `CABIN_SDK_*` variable names";
pub(crate) const NOT_LIB: &str = "is not a `.lib` file, which is what an MSVC-style link takes";
pub(crate) const UNWATCHED: &str = "is neither a file of the package the script may read nor under a directory a `CABIN_SDK_*` variable names";

verus! {

/// Isolate the first line before decoding it. A later line's invalid
/// UTF-8 must not mask an earlier directive error. The caller decodes
/// only this prefix and advances to the suffix only on success.
fn first_line(bytes: &[u8]) -> (parts: (&[u8], &[u8]))
    ensures
        !parts.0@.contains(b'\n'),
        bytes.len() > 0 ==> parts.1.len() < bytes.len(),
        parts.0@ == bytes@ && parts.1.len() == 0
            || bytes@ == parts.0@ + seq![b'\n'] + parts.1@,
{
    for (i, byte) in seen: bytes.iter().enumerate()
        invariant
            forall|j: int| 0 <= j < seen.index() ==> bytes@[j] != b'\n',
    {
        if *byte == b'\n' {
            let line = &bytes[..i];
            let rest = &bytes[i + 1..];
            assert(bytes@ =~= line@ + seq![b'\n'] + rest@);
            return (line, rest);
        }
    }
    (bytes, &[])
}

// The log is erased by Verus. It records the actual answers of the
// stateful parser: retrying a refused directive could accept it as a
// duplicate, even though the first call changed the parser's state.
type Visits<'a, E> = Seq<(usize, &'a [u8], Result<(), E>)>;

struct Visitor<'a, E, F> {
    handler: F,
    calls: Ghost<Visits<'a, E>>,
}

impl<'a, E, F: FnMut(usize, &'a [u8]) -> Result<(), E>> Visitor<'a, E, F> {
    fn new(handler: F) -> (v: Self)
        ensures v.handler == handler, v.calls@.len() == 0,
    {
        Self { handler, calls: Ghost(Seq::empty()) }
    }

    // Verus gives a FnMut call's result but no count of its side
    // effects. Invoke the parser once per recorded visit. A retry
    // could change the duplicate check even if its answer were ignored.
    fn call(&mut self, n: usize, raw: &'a [u8]) -> (answer: Result<(), E>)
        requires old(self).handler.requires((n, raw)),
        ensures
            final(self).handler == old(self).handler,
            old(self).handler.ensures((n, raw), answer),
            final(self).calls@ == old(self).calls@.push((n, raw, answer)),
    {
        let answer = (self.handler)(n, raw);
        self.calls = Ghost(self.calls@.push((n, raw, answer)));
        answer
    }
}

#[verifier::prophetic]
spec fn accepted<'a, E, F: FnMut(usize, &'a [u8]) -> Result<(), E>>(
    bytes: Seq<u8>, calls: Visits<'a, E>, handler: F,
) -> bool
    decreases calls.len(),
{
    if calls.len() == 0 {
        bytes.len() == 0
    } else {
        let (n, raw, answer) = calls.last();
        let prefix = bytes.take(bytes.len() - raw.len() - 1);
        &&& n == calls.len()
        &&& answer is Ok
        &&& handler.ensures((n, raw), answer)
        &&& !raw@.contains(b'\n')
        &&& bytes == prefix + raw@ + seq![b'\n']
        &&& accepted(prefix, calls.drop_last(), handler)
    }
}

#[verifier::prophetic]
spec fn rejected<'a, E, F: FnMut(usize, &'a [u8]) -> Result<(), E>>(
    bytes: Seq<u8>, calls: Visits<'a, E>, handler: F, n: usize, error: E,
) -> bool {
    let (number, raw, answer) = calls.last();
    &&& n > 0
    &&& n == calls.len()
    &&& number == n
    &&& !raw@.contains(b'\n')
    &&& answer == Err(error)
    &&& handler.ensures((n, raw), answer)
    &&& exists|prefix: Seq<u8>|
        #[trigger] accepted(prefix, calls.drop_last(), handler)
        && prefix.len() < bytes.len()
        && (bytes == prefix + raw@ || (prefix + raw@ + seq![b'\n']).is_prefix_of(bytes))
}

/// The caller supplies a fresh visitor with no input restrictions.
/// UTF-8 decoding lacks a vstd contract and directive validation can
/// consult the filesystem. The parser tests cover those outcomes.
fn visit_lines<'a, E, F: FnMut(usize, &'a [u8]) -> Result<(), E>>(
    bytes: &'a [u8], visitor: &mut Visitor<'a, E, F>,
) -> (result: Result<(), (usize, E)>)
    requires
        old(visitor).calls@.len() == 0,
        forall|n: usize, raw: &'a [u8]| #[trigger] old(visitor).handler.requires((n, raw)),
    ensures
        final(visitor).calls@.len() <= bytes.len(),
        match result {
            Ok(_) => {
                let calls = final(visitor).calls@;
                ||| accepted(bytes@, calls, old(visitor).handler)
                ||| bytes.len() > 0 && bytes@.last() != b'\n'
                    && accepted(bytes@ + seq![b'\n'], calls, old(visitor).handler)
            },
            Err((n, error)) => rejected(bytes@, final(visitor).calls@, old(visitor).handler, n, error),
        },
{
    let mut remaining = bytes;
    let mut number = 0usize;
    let ghost mut prefix = Seq::<u8>::empty();
    while !remaining.is_empty()
        invariant
            visitor.handler == old(visitor).handler,
            bytes@ == prefix + remaining@,
            bytes.len() == prefix.len() + remaining.len(),
            number <= prefix.len(),
            visitor.calls@.len() == number,
            accepted(prefix, visitor.calls@, visitor.handler),
            forall|n: usize, raw: &'a [u8]| #[trigger] visitor.handler.requires((n, raw)),
        decreases remaining.len(),
    {
        let (raw, rest) = first_line(remaining);
        number += 1;
        let ghost next = prefix + raw@ + seq![b'\n'];
        if raw.len() != remaining.len() {
            assert(bytes@ =~= next + rest@);
            assert(next.is_prefix_of(bytes@));
        }
        let ghost prior = visitor.calls@;
        let outcome = visitor.call(number, raw);
        assert(visitor.calls@.drop_last() =~= prior);
        assert(visitor.calls@.last() == (number, raw, outcome));
        if let Err(error) = outcome {
            assert(prefix.len() < bytes.len());
            assert(raw.len() == remaining.len() ==> bytes@ == prefix + raw@);
            assert(accepted(prefix, visitor.calls@.drop_last(), visitor.handler));
            assert(rejected(bytes@, visitor.calls@, visitor.handler, number, error));
            return Err((number, error));
        }
        assert(next.take(next.len() - raw.len() - 1) =~= prefix);
        assert(accepted(next, visitor.calls@, visitor.handler));
        if raw.len() == remaining.len() {
            assert(bytes@.last() == raw@.last());
            assert(raw@.contains(raw@.last()));
            assert(bytes@.last() != b'\n');
            return Ok(());
        }
        proof { prefix = next; }
        remaining = rest;
    }
    assert(bytes@ =~= prefix);
    Ok(())
}

} // verus!

/// Read a result file, refusing it whole at the first line that breaks
/// a rule: nothing of a refused file is applied.
pub(crate) fn parse(
    bytes: &[u8],
    script: &Script<'_>,
    regions: &Regions,
) -> Result<Report, (usize, Invalid)> {
    let mut report = Report::default();
    let mut seen = HashSet::new();
    // Each `external` line's target and number, in the lines' order.
    let mut external = Vec::new();
    let mut visitor = Visitor::new(|number, raw| {
        let line = std::str::from_utf8(raw).map_err(|_| Invalid::NotUtf8)?;
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() || line.starts_with('#') || !seen.insert(line) {
            return Ok(());
        }
        directive(line, script, regions, &mut report)?;
        if let Some(target) = line.strip_prefix("external ") {
            external.push((target, number));
        }
        Ok(())
    });
    visit_lines(bytes, &mut visitor)?;
    for (target, line) in external {
        let output = &report.targets[target];
        if output.link_files.is_empty() && output.pkg_config.is_empty() {
            return Err((line, Invalid::NothingToLink(target.to_owned())));
        }
    }
    Ok(report)
}

/// The target of the package that `directive` names as `name`: one the
/// build enables, of a kind the directive applies to.
fn target<'a>(
    directive: &'static str,
    name: &str,
    script: &Script<'a>,
) -> Result<&'a cabin_core::Target, Invalid> {
    let target = script
        .package
        .targets
        .iter()
        .find(|target| target.name.as_str() == name)
        .ok_or_else(|| Invalid::UnknownTarget(name.to_owned()))?;
    let missing = target.missing_required_features(script.features);
    if !missing.is_empty() {
        return Err(Invalid::DisabledTarget {
            target: name.to_owned(),
            missing,
        });
    }
    // As the manifest allows the fields they add to.
    let applies = match directive {
        "interface-define" => target.kind.is_library_like(),
        "define" | "source" => !target.kind.is_header_only(),
        "external" | "link-file" | "pkg-config" => target.kind.produces_archive(),
        _ => true,
    };
    if !applies {
        return Err(Invalid::Kind {
            directive,
            target: name.to_owned(),
            kind: target.kind.as_str(),
        });
    }
    Ok(target)
}

fn directive(
    line: &str,
    script: &Script<'_>,
    regions: &Regions,
    report: &mut Report,
) -> Result<(), Invalid> {
    let (name, rest) = line.split_once(' ').unwrap_or((line, ""));
    if name == "rerun-if-changed" {
        report.inputs.push(input(rest, regions)?);
        return Ok(());
    }
    let Some(directive) = [
        "include-dir",
        "define",
        "interface-define",
        "source",
        "external",
        "link-file",
        "pkg-config",
    ]
    .into_iter()
    .find(|directive| *directive == name) else {
        return Err(Invalid::UnknownDirective(name.to_owned()));
    };
    let (target_name, value) = if directive == "external" {
        (rest, "")
    } else {
        rest.split_once(' ')
            .ok_or(Invalid::MissingValue(directive))?
    };
    let target = target(directive, target_name, script)?;
    if directive == "external" && report.targets.contains_key(target_name) {
        return Err(Invalid::ExternalLate(target_name.to_owned()));
    }
    let output = report.targets.entry(target_name.to_owned()).or_default();
    match directive {
        "external" => output.external = true,
        "define" | "source" if output.external => {
            return Err(Invalid::External {
                directive,
                target: target_name.to_owned(),
            });
        }
        "link-file" | "pkg-config" if !output.external => {
            return Err(Invalid::NotExternal {
                directive,
                target: target_name.to_owned(),
            });
        }
        "pkg-config" if script.msvc => return Err(Invalid::PkgConfigMsvc),
        "pkg-config" => {
            let (module, requirement) = value.split_once(' ').unwrap_or((value, ""));
            // A module's name is its upstream's (`glib-2.0`, `SDL2`),
            // which pkg-config looks up as written, so it takes the
            // path-safe grammar and not a package name's; that also
            // keeps a leading `-` out of pkg-config's arguments.
            // pkg-config reads a name ending in `.pc` as a file's path,
            // and the script does not choose the file its flags come from.
            if !cabin_core::is_path_safe_name(module)
                || module.to_ascii_lowercase().ends_with(".pc")
            {
                return Err(Invalid::Module(module.to_owned()));
            }
            output
                .pkg_config
                .push((module.to_owned(), requirement.to_owned()));
        }
        "link-file" => {
            let file = link_file(value, script, regions)?;
            if !output.link_files.contains(&file) {
                output.link_files.push(file);
            }
        }
        "include-dir" => output
            .include_dirs
            .push(include_dir(value, script, regions)?),
        "source" => {
            // One file under two spellings is still one source.
            let source = source(value, regions)?;
            if !output.sources.contains(&source) {
                output.sources.push(source);
            }
        }
        _ if !is_valid_interface_define(value) => return Err(Invalid::Define(value.to_owned())),
        "define" => output.defines.push(value.to_owned()),
        _ => {
            let name = macro_name(value);
            // An external target's manifest defines nothing for what
            // depends on it.
            let declared = target.interface_defines_for(script.platform);
            if declared
                .into_iter()
                .filter(|_| !output.external)
                .chain(&output.interface_defines)
                .any(|define| macro_name(define) == name)
            {
                return Err(Invalid::Redefined {
                    target: target_name.to_owned(),
                    name: name.to_owned(),
                });
            }
            output.interface_defines.push(value.to_owned());
        }
    }
    Ok(())
}

/// Where the path a directive names leads, when it is absolute and
/// spelled, with no `..`, beneath `place` or one of `sdks`; `elsewhere`
/// is the problem of one that is not.  The file system is asked nothing
/// about such a path: it may answer by reaching for another machine,
/// and on Windows `\\host\share` signs in to `host` as the user.
fn real(
    path: &str,
    place: &Path,
    sdks: &[PathBuf],
    elsewhere: &'static str,
) -> Result<PathBuf, Invalid> {
    let problem = |problem| Invalid::Path {
        path: path.to_owned(),
        problem,
    };
    let spelled = Path::new(path);
    if !spelled.is_absolute() {
        return Err(problem("is not an absolute path"));
    }
    if spelled
        .components()
        .any(|part| part == Component::ParentDir)
    {
        return Err(problem("has a `..` in it"));
    }
    let placed = spelled.starts_with(place) || sdks.iter().any(|sdk| spelled.starts_with(sdk));
    if !placed {
        return Err(problem(elsewhere));
    }
    cabin_fs::canonicalize(spelled).map_err(|_| problem("does not lead to anything that exists"))
}

/// `below`, a path found under a resolved directory, under `base`, the
/// same directory as the rest of the build spells it.
fn rebase(base: &Utf8Path, below: &Path, path: &str) -> Result<Utf8PathBuf, Invalid> {
    below.iter().try_fold(base.to_owned(), |rebased, name| {
        let name = name.to_str().ok_or(Invalid::Path {
            path: path.to_owned(),
            problem: "is not UTF-8 once resolved",
        })?;
        Ok(rebased.join(name))
    })
}

/// `real`, where the path a directive names leads, as the build spells
/// it: under `CABIN_OUT_DIR` as the build spells that directory, and
/// under an SDK directory as written.
fn placed(
    path: &str,
    real: &Path,
    elsewhere: &'static str,
    script: &Script<'_>,
    regions: &Regions,
) -> Result<Utf8PathBuf, Invalid> {
    if let Ok(below) = real.strip_prefix(&regions.out) {
        return rebase(&script.out(), below, path);
    }
    if regions.sdks.iter().any(|sdk| real.starts_with(sdk)) {
        Ok(path.into())
    } else {
        Err(Invalid::Path {
            path: path.to_owned(),
            problem: elsewhere,
        })
    }
}

fn include_dir(path: &str, script: &Script<'_>, regions: &Regions) -> Result<Utf8PathBuf, Invalid> {
    let real = real(path, &regions.out, &regions.sdks, NOT_OFFERED)?;
    if !real.is_dir() {
        return Err(Invalid::Path {
            path: path.to_owned(),
            problem: "is not a directory",
        });
    }
    placed(path, &real, NOT_OFFERED, script, regions)
}

fn link_file(path: &str, script: &Script<'_>, regions: &Regions) -> Result<Utf8PathBuf, Invalid> {
    let real = real(path, &regions.out, &regions.sdks, NOT_LINKABLE)?;
    if !real.is_file() {
        return Err(Invalid::Path {
            path: path.to_owned(),
            problem: "is not a file",
        });
    }
    // Placed first: a link beneath `CABIN_OUT_DIR` may lead to a file the
    // script may not read, which is then not opened.
    let placed = placed(path, &real, NOT_LINKABLE, script, regions)?;
    crate::library::check(path, &real, script.msvc, script.machine)?;
    Ok(placed)
}

/// A generated source, relative to `CABIN_OUT_DIR`.
fn source(path: &str, regions: &Regions) -> Result<Utf8PathBuf, Invalid> {
    let problem = |problem| Invalid::Path {
        path: path.to_owned(),
        problem,
    };
    let real = real(path, &regions.out, &[], NOT_OUTPUT)?;
    let below = real
        .strip_prefix(&regions.out)
        .map_err(|_| problem(NOT_OUTPUT))?;
    if !real.is_file() {
        return Err(problem("is not a file"));
    }
    rebase(Utf8Path::new(""), below, path)
}

fn input(path: &str, regions: &Regions) -> Result<PathBuf, Invalid> {
    let real = real(path, &regions.root, &regions.sdks, UNWATCHED)?;
    let in_package = real
        .strip_prefix(&regions.root)
        .is_ok_and(|below| below.iter().next().is_some_and(|top| regions.reads(top)));
    if in_package || regions.sdks.iter().any(|sdk| real.starts_with(sdk)) {
        Ok(real)
    } else {
        Err(Invalid::Path {
            path: path.to_owned(),
            problem: UNWATCHED,
        })
    }
}

#[test]
fn the_handler_runs_once_per_line_through_the_first_refusal() {
    let mut calls = Vec::new();
    let mut visitor = Visitor::new(|number, raw| {
        calls.push((number, raw));
        if raw == b"bad" {
            Err("refused")
        } else {
            Ok(())
        }
    });
    assert_eq!(
        visit_lines(b"ok\n\nbad\nlater\n", &mut visitor),
        Err((3, "refused"))
    );
    assert_eq!(calls, [(1, &b"ok"[..]), (2, b""), (3, b"bad")]);
}
