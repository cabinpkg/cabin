//! Whether, and how, a detected C++ compiler builds C++ modules.

use std::path::Path;

use camino::{Utf8Path, Utf8PathBuf};
use vstd::prelude::*;

#[cfg(verus_only)]
use vstd::string::{StringSliceAdditionalSpecFns, is_ascii_spec_bytes};
#[cfg(verus_only)]
use vstd::utf8::{
    encode_utf8, encode_utf8_valid_utf8, is_char_boundary, length_of_first_scalar,
    pop_first_scalar, valid_utf8,
};

use cabin_core::{CompilerIdentity, CompilerKind, CompilerVersion, ToolchainDetectionReport};
#[cfg(verus_only)]
use cabin_driver::path_text;
use cabin_driver::{BuildAction, CompileMode, ModuleFormat, ModuleSupport, path_str};

use crate::{ProbeRunner, ProcessRunner, RunError, ToolRunner};

/// The absolute directories where GCC searches for `<...>` headers under
/// the settings in `command`, in order and as GCC spells them. It runs in
/// `dir`, where flags such as `-save-temps` make it write files. None if it
/// does not run, which the compiles themselves report. It only
/// preprocesses, which on its own reads no precompiled header;
/// `-save-temps` makes GCC consider them again.
pub fn gcc_include_dirs(
    command: &[String],
    dir: &Path,
    runner: &dyn ProbeRunner,
) -> Vec<Utf8PathBuf> {
    let mut argv = command.to_vec();
    argv.extend(["-E", "-v", "-x", "c++", "-"].map(str::to_owned));
    // GCC translates the heading of the list.
    let env = [("LC_ALL".into(), "C".into())];
    let Ok(output) = runner.run_in(&argv, &env, dir) else {
        return Vec::new();
    };
    output
        .stderr
        .lines()
        .skip_while(|line| *line != "#include <...> search starts here:")
        .skip(1)
        .map_while(|line| line.strip_prefix(' '))
        .map(Utf8PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .collect()
}

/// The options that a GCC or Clang driver lists for `query`, a command of
/// `cabin_driver::lower::option_query`.  It runs in `dir`, Ninja's working
/// directory, which a relative path counts from.  Empty if the driver lists
/// none.  Its compiles then fail too, unless it takes them but does not
/// answer the query.
///
/// Verus has no model of a process, a search in text or `shlex`.  The
/// caller relies on the driver to list the options, whatever the language
/// is, and to change no file of the user's: GCC lists those it was given,
/// Clang 7 or later those of its first job.
/// `a_flag_in_a_response_file_counts_as_one_that_cabin_sees` and
/// `asking_clang_for_its_options_changes_no_file` test that with the
/// installed compilers, and `options_are_read_from_the_compiler_s_own_list`
/// the reading.  `cabin_driver::lower::query_end_words` states the one
/// exception for files.
///
/// # Errors
/// What `runner` reports if the driver does not run to its end.
pub fn reported_flags(
    query: &[String],
    dir: &Path,
    runner: &dyn ProbeRunner,
) -> Result<Vec<String>, RunError> {
    let output = runner.run_in(query, &[], dir)?;
    let text = format!("\n{}\n", output.stderr.replace("\r\n", "\n"));
    // The first line that is a list of GCC's or a job of Clang's.
    let mut lines = text.match_indices('\n').map(|(at, _)| &text[at + 1..]);
    let is_job = |rest: &str| {
        let line = rest.lines().next().unwrap_or_default();
        line.starts_with(" \"") && line.contains("\" \"-cc1\"")
    };
    let options = lines
        .find_map(|rest| match rest.strip_prefix("COLLECT_GCC_OPTIONS=") {
            None if is_job(rest) => Some(rest),
            list => list,
        })
        .unwrap_or_default();
    // An option can hold line breaks.  The list ends with the first line
    // that leaves no quote open.
    let mut ends = options.match_indices('\n');
    let options = ends.find_map(|(end, _)| shlex::split(&options[..end]));
    Ok(options.unwrap_or_default())
}

/// The absolute directories where `cl` searches for `<...>` headers under
/// `command`, in order: those of its options and then those of `INCLUDE`.
///
/// Verus has no model of the environment or of absolute paths. The caller
/// relies on `cl` searching these directories in this order.
/// `system_header_search_uses_the_compiler_and_tracks_its_result` tests
/// that with an installed `cl`, and
/// `msvc_searches_the_directories_of_its_options_in_order` the order here.
pub fn msvc_include_dirs(command: &[String]) -> Vec<Utf8PathBuf> {
    let mut dirs: Vec<Utf8PathBuf> = option_dirs(command).into_iter().map(Into::into).collect();
    let discovered = crate::path_is_discovered_msvc_cl(Path::new(&command[0]));
    let include = crate::msvc_environment(discovered)
        .into_iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("INCLUDE"))
        .map(|(_, value)| value)
        .or_else(|| std::env::var_os("INCLUDE"))
        .unwrap_or_default();
    dirs.extend(std::env::split_paths(&include).filter_map(|dir| dir.try_into().ok()));
    dirs.retain(|dir| dir.is_absolute());
    dirs
}

/// How `report`'s C++ compiler builds C++ modules, or the reason it
/// cannot, which completes "this toolchain cannot build C++ modules:".
///
/// Cabin supports P1689 scans with Clang 16 or newer and its separate
/// `clang-scan-deps` program, clang-cl 20 or newer with a matching
/// scanner, GCC 14 or newer and MSVC 19.34 or newer.
/// Only Clang and GCC accept an unknown version.
///
/// # Errors
/// See above.
pub fn module_support(report: &ToolchainDetectionReport) -> Result<ModuleSupport, String> {
    let Some(cxx) = &report.cxx else {
        return Err("it has no C++ compiler".to_owned());
    };
    // Only the LLVM drivers scan with a separate program. How each names
    // the one of its own release differs.
    let (scanner, scan_compiler) = match cxx.identity.kind {
        CompilerKind::Clang => (
            clang_scan_deps(&cxx.path),
            cxx.path.canonicalize_utf8().ok(),
        ),
        CompilerKind::ClangCl => (clang_cl_scan_deps(&cxx.path), None),
        _ => (None, None),
    };
    support_of(
        &cxx.identity,
        &cxx.path,
        scanner,
        scan_compiler,
        CompilerVersion::to_display_string,
    )
}

/// Check the version of the scanner actually used by clang-cl.
///
/// # Errors
/// The scanner failed or its LLVM release differs from the driver's.
pub fn validate_module_scanner(
    report: &ToolchainDetectionReport,
    actions: &[BuildAction],
) -> Result<(), String> {
    let Some(cxx) = &report.cxx else {
        return Ok(());
    };
    let Some(scanner) = scanner_for(actions, &cxx.path) else {
        return Ok(());
    };
    let version = cxx
        .identity
        .version
        .as_ref()
        .ok_or_else(|| "Cabin could not read the clang-cl version".to_owned())?;
    check_scanner(&ProcessRunner, scanner, version)
}

fn check_scanner(
    runner: &dyn ToolRunner,
    scanner: &Utf8Path,
    version: &CompilerVersion,
) -> Result<(), String> {
    let output = runner
        .run(scanner.as_std_path(), &["--version"])
        .map_err(|e| format!("cannot check `{scanner}` for clang-cl {version}: {e}"))?;
    let banner = output.combined();
    let detected = cabin_core::compiler::parse_llvm_version(&banner.lines().collect::<Vec<_>>());
    // Verus lacks contracts for split_whitespace, split('.') and parsing
    // u32. Assume parse_llvm_version preserves the first parseable LLVM
    // token and parse_with_suffix reads leading digits per component as
    // for the driver. clang_cl_and_its_scanner_read_suffixed_releases_alike
    // exercises both parsers before matching_release.
    let parsed = detected
        .as_ref()
        .and_then(|v| CompilerVersion::parse_with_suffix(&v.raw));
    if matching_release(version, output.status, parsed.as_ref()) {
        Ok(())
    } else {
        let found = detected.map_or_else(
            || "unknown".to_owned(),
            |v| cabin_core::escape_control_chars(&v.raw),
        );
        Err(format!(
            "clang-cl {} needs a matching clang-scan-deps, but `{scanner}` reported {found} (exit status {})",
            cabin_core::escape_control_chars(&version.raw),
            output.status,
        ))
    }
}

verus! {

/// Each byte of an ASCII prefix is a character, so what follows one starts
/// at a character too.
proof fn lemma_after_ascii(bytes: Seq<u8>, n: int)
    requires
        valid_utf8(bytes),
        0 <= n <= bytes.len(),
        forall|i: int| 0 <= i < n ==> #[trigger] bytes[i] < 0x80,
    ensures is_char_boundary(bytes, n),
    decreases n,
{
    if n > 0 {
        assert(bytes[0] < 0x80);
        let rest = pop_first_scalar(bytes);
        assert(length_of_first_scalar(bytes) == 1);
        assert forall|i: int| 0 <= i < n - 1 implies #[trigger] rest[i] < 0x80 by {
            assert(rest[i] == bytes[i + 1]);
        }
        lemma_after_ascii(rest, n - 1);
    }
}

spec fn after(text: Seq<u8>, prefix: Seq<u8>) -> Option<Seq<u8>> {
    if prefix.is_prefix_of(text) { Some(text.skip(prefix.len() as int)) } else { None }
}

fn strip<'a>(text: &'a str, prefix: &str) -> (rest: Option<&'a str>)
    requires forall|i: int| 0 <= i < prefix.spec_bytes().len()
        ==> #[trigger] prefix.spec_bytes()[i] < 0x80,
    ensures
        match rest {
            Some(rest) => after(text.spec_bytes(), prefix.spec_bytes()) == Some(rest.spec_bytes()),
            None => after(text.spec_bytes(), prefix.spec_bytes()) is None,
        },
{
    let ghost (bytes, start) = (text.spec_bytes(), prefix.spec_bytes());
    let prefix = prefix.as_bytes();
    if !text.as_bytes().starts_with(prefix) {
        return None;
    }
    proof {
        assert(bytes.take(start.len() as int) =~= start);
        assert forall|i: int| 0 <= i < start.len() implies #[trigger] bytes[i] < 0x80 by {
            assert(bytes[i] == start[i]);
        }
        encode_utf8_valid_utf8(text@);
        lemma_after_ascii(bytes, start.len() as int);
    }
    let rest = text.split_at(prefix.len()).1;
    assert(rest.spec_bytes() =~= bytes.skip(start.len() as int));
    Some(rest)
}

/// The directory of an include option, empty when the next word names it.
spec fn option_dir(word: Seq<u8>) -> Option<Seq<u8>> {
    if let Some(dir) = after(word, "/I".spec_bytes()) {
        Some(dir)
    } else if let Some(dir) = after(word, "-I".spec_bytes()) {
        Some(dir)
    } else if let Some(dir) = after(word, "/external:I".spec_bytes()) {
        Some(dir)
    } else {
        after(word, "-external:I".spec_bytes())
    }
}

/// The directories that the include options in `words` name, in order.
spec fn dirs_of(words: Seq<String>) -> Seq<Seq<u8>>
    decreases words.len(),
{
    if words.len() == 0 {
        seq![]
    } else {
        let rest = words.skip(1);
        match option_dir(encode_utf8(words[0]@)) {
            None => dirs_of(rest),
            Some(dir) if dir.len() > 0 => seq![dir] + dirs_of(rest),
            Some(_) if rest.len() > 0 => seq![encode_utf8(rest[0]@)] + dirs_of(rest.skip(1)),
            Some(_) => seq![],
        }
    }
}

fn option_dirs(command: &[String]) -> (dirs: Vec<&str>)
    ensures dirs@.map_values(|dir: &str| dir.spec_bytes()) == dirs_of(command@),
{
    let mut dirs: Vec<&str> = Vec::new();
    let mut i = 0;
    let ghost bytes = |dir: &str| dir.spec_bytes();
    assert(command@.skip(0) =~= command@);
    assert(dirs@.map_values(bytes) + dirs_of(command@) =~= dirs_of(command@));
    while i < command.len()
        invariant
            i <= command@.len(),
            bytes == |dir: &str| dir.spec_bytes(),
            dirs@.map_values(bytes) + dirs_of(command@.skip(i as int)) == dirs_of(command@),
        decreases command@.len() - i,
    {
        let word = command[i].as_str();
        proof {
            for_options();
            assert(command@.skip(i as int).skip(1) =~= command@.skip(i + 1));
        }
        let ghost (before, words) = (dirs@, command@.skip(i as int));
        i += 1;
        let dir = match strip(word, "/I") {
            Some(dir) => Some(dir),
            None => match strip(word, "-I") {
                Some(dir) => Some(dir),
                None => match strip(word, "/external:I") {
                    Some(dir) => Some(dir),
                    None => strip(word, "-external:I"),
                },
            },
        };
        let Some(dir) = dir else { continue };
        if !dir.is_empty() {
            dirs.push(dir);
        } else if i < command.len() {
            assert(command@.skip(i as int).skip(1) =~= command@.skip(i + 1));
            dirs.push(command[i].as_str());
            i += 1;
        }
        assert(dirs@.map_values(bytes) + dirs_of(command@.skip(i as int))
            =~= before.map_values(bytes) + dirs_of(words));
    }
    assert(command@.skip(i as int).len() == 0);
    assert(dirs@.map_values(bytes) =~= dirs_of(command@));
    dirs
}

/// The spellings of the options are ASCII.
proof fn for_options()
    ensures
        forall|i: int| 0 <= i < 2 ==> #[trigger] "/I".spec_bytes()[i] < 0x80,
        forall|i: int| 0 <= i < 2 ==> #[trigger] "-I".spec_bytes()[i] < 0x80,
        forall|i: int| 0 <= i < 11 ==> #[trigger] "/external:I".spec_bytes()[i] < 0x80,
        forall|i: int| 0 <= i < 11 ==> #[trigger] "-external:I".spec_bytes()[i] < 0x80,
        "/I".spec_bytes().len() == 2,
        "-I".spec_bytes().len() == 2,
        "/external:I".spec_bytes().len() == 11,
        "-external:I".spec_bytes().len() == 11,
{
    reveal_strlit("/I");
    reveal_strlit("-I");
    reveal_strlit("/external:I");
    reveal_strlit("-external:I");
    is_ascii_spec_bytes("/I");
    is_ascii_spec_bytes("-I");
    is_ascii_spec_bytes("/external:I");
    is_ascii_spec_bytes("-external:I");
}

/// Whether Cabin builds modules with this kind and version of compiler.
/// Clang and GCC may hide their version.
spec fn builds_modules(compiler: CompilerIdentity) -> bool {
    match (compiler.kind, compiler.version) {
        (CompilerKind::Clang, Some(v)) => v.major >= 16,
        (CompilerKind::Gcc, Some(v)) => v.major >= 14,
        (CompilerKind::Clang | CompilerKind::Gcc, None) => true,
        (CompilerKind::ClangCl, Some(v)) => v.major >= 20,
        (CompilerKind::Msvc, Some(v)) => v.major > 19
            || (v.major == 19 && (v.minor matches Some(m) && m >= 34)),
        _ => false,
    }
}

spec fn supported(
    compiler: CompilerIdentity, scanner: Option<Utf8PathBuf>, scan_compiler: Option<Utf8PathBuf>,
) -> Option<ModuleSupport> {
    let llvm = compiler.kind is Clang || compiler.kind is ClangCl;
    if !builds_modules(compiler) || (llvm && scanner is None) {
        None
    } else {
        Some(ModuleSupport {
            format: match compiler.kind {
                CompilerKind::Clang => ModuleFormat::Clang,
                CompilerKind::ClangCl => ModuleFormat::ClangCl,
                CompilerKind::Gcc => ModuleFormat::Gcc,
                _ => ModuleFormat::Msvc,
            },
            scanner: if llvm { scanner } else { None },
            scan_compiler: if compiler.kind is Clang { scan_compiler } else { None },
        })
    }
}

/// How the C++ compiler at `path` builds modules. `scanner` is the
/// `clang-scan-deps` found for it, and `scan_compiler` the file the `path`
/// of a Clang leads to: [`module_support`] asks the file system for them,
/// which `a_linked_clang_scans_as_the_file_it_is` and
/// `clang_cl_scans_with_the_program_of_its_own_suffix` test. `display`
/// formats a version, as for [`msvc_support`].
fn support_of<F: Fn(&CompilerVersion) -> String>(
    compiler: &CompilerIdentity, path: &Utf8PathBuf, scanner: Option<Utf8PathBuf>,
    scan_compiler: Option<Utf8PathBuf>, display: F,
) -> (result: Result<ModuleSupport, String>)
    requires forall|v: &CompilerVersion| display.requires((v,)),
    ensures
        match result {
            Ok(support) => Some(support) == supported(*compiler, scanner, scan_compiler),
            Err(_) => supported(*compiler, scanner, scan_compiler) is None,
        },
{
    match compiler.kind {
        CompilerKind::Clang => {
            match &compiler.version {
                Some(v) if v.major < 16 => {
                    return Err(around("Clang ", &display(v), " is older than Clang 16"));
                },
                _ => {},
            }
            if scanner.is_none() {
                return Err(around(
                    "`clang-scan-deps`, which finds the modules a source imports, is not installed beside `",
                    path_str(path), "`",
                ));
            }
            Ok(ModuleSupport { format: ModuleFormat::Clang, scanner, scan_compiler })
        },
        CompilerKind::Gcc => match &compiler.version {
            Some(v) if v.major < 14 => Err(around("GCC ", &display(v), " is older than GCC 14")),
            _ => Ok(ModuleSupport { format: ModuleFormat::Gcc, scanner: None, scan_compiler: None }),
        },
        CompilerKind::AppleClang => Err(
            "Apple Clang comes without `clang-scan-deps`, which finds the modules a source imports; use LLVM's Clang or GCC"
                .to_owned(),
        ),
        CompilerKind::ClangCl => match clang_cl_support(compiler, scanner) {
            Ok(support) => Ok(support),
            Err(reason) => {
                let mut message = around(reason, " (compiler `", path_str(path));
                message.push_str("`)");
                Err(message)
            },
        },
        CompilerKind::Msvc => msvc_support(compiler, display),
        CompilerKind::Unknown => Err("Cabin does not know its C++ compiler".to_owned()),
    }
}

fn around(before: &str, middle: &str, after: &str) -> (text: String)
    ensures text@ == before@ + middle@ + after@,
{
    let mut text = before.to_owned();
    text.push_str(middle);
    text.push_str(after);
    text
}

/// Keep the invoked name. Resolving a clang-cl symlink to clang makes the
/// scanner parse MSVC arguments in GNU mode.
fn clang_cl_support(
    compiler: &CompilerIdentity, scanner: Option<Utf8PathBuf>,
) -> (support: Result<ModuleSupport, &'static str>)
    requires compiler.kind is ClangCl,
    ensures
        if compiler.version matches Some(v) && v.major >= 20 {
            match scanner {
                Some(path) => support == Ok(ModuleSupport {
                    format: ModuleFormat::ClangCl, scanner: Some(path), scan_compiler: None,
                }),
                None => support matches Err(s) && s@ ==
                    "clang-cl needs clang-scan-deps beside the compiler"@,
            }
        } else {
            support matches Err(s) && s@ == "C++ modules require clang-cl 20 or later"@
        },
{
    if !matches!(&compiler.version, Some(v) if v.major >= 20) {
        return Err("C++ modules require clang-cl 20 or later");
    }
    let Some(path) = scanner else {
        return Err("clang-cl needs clang-scan-deps beside the compiler");
    };
    Ok(ModuleSupport { format: ModuleFormat::ClangCl, scanner: Some(path), scan_compiler: None })
}

spec fn scans_with(action: BuildAction, compiler: Utf8PathBuf, path: Utf8PathBuf) -> bool {
    action matches BuildAction::Compile(c) && c.clang_cl
        && path_text(c.compiler) == path_text(compiler)
        && (c.mode matches CompileMode::Scan { scanner: Some(file), .. } && file == path)
}

/// A plan can contain both build-machine and target compilers. Only
/// probe the scanner used by this driver, once, after check pruning.
fn scanner_for<'a>(
    actions: &'a [BuildAction], compiler: &Utf8PathBuf,
) -> (scanner: Option<&'a Utf8PathBuf>)
    ensures
        match scanner {
            Some(path) => exists|i: int| 0 <= i < actions@.len()
                && scans_with(#[trigger] actions@[i], *compiler, *path),
            None => forall|i: int, path: Utf8PathBuf| #![trigger scans_with(actions@[i], *compiler, path)]
                0 <= i < actions@.len() ==> !scans_with(actions@[i], *compiler, path),
        },
{
    for action in iter: actions
        invariant
            forall|j: int, path: Utf8PathBuf| #![trigger scans_with(actions@[j], *compiler, path)]
                0 <= j < iter.index() ==> !scans_with(actions@[j], *compiler, path),
    {
        let BuildAction::Compile(c) = action else { continue };
        let CompileMode::Scan { scanner: Some(file), .. } = &c.mode else { continue };
        if c.clang_cl && path_str(&c.compiler) == path_str(compiler) {
            assert(scans_with(actions@[iter.index()], *compiler, *file));
            return Some(file);
        }
    }
    None
}

spec fn digits_and_dots(bytes: Seq<u8>) -> bool {
    forall|i: int| 0 <= i < bytes.len() ==> #[trigger] bytes[i] == b'.'
        || b'0' <= bytes[i] <= b'9'
}

fn numeric_token(raw: &str) -> (numeric: bool)
    ensures numeric == digits_and_dots(raw.spec_bytes()),
{
    for byte in seen: raw.as_bytes()
        invariant
            forall|j: int| 0 <= j < seen.index() ==> #[trigger] raw.spec_bytes()[j] == b'.'
                || b'0' <= raw.spec_bytes()[j] <= b'9',
    {
        if *byte != b'.' && (*byte < b'0' || *byte > b'9') {
            assert(raw.spec_bytes()[seen.index()] == *byte);
            return false;
        }
    }
    true
}

/// The shared archiver parser supplies the scanner token. Read it like
/// the Clang driver and require identical tokens for suffixed releases.
/// Numeric releases compare by component, including leading zeroes.
fn matching_release(
    compiler: &CompilerVersion, status: i32, scanner: Option<&CompilerVersion>,
) -> (valid: bool)
    ensures
        valid == (status == 0 && (scanner matches Some(v)
            && v.major == compiler.major && v.minor == compiler.minor && v.patch == compiler.patch
            && (v.raw@ == compiler.raw@ || (digits_and_dots(encode_utf8(v.raw@))
                && digits_and_dots(encode_utf8(compiler.raw@)))))),
{
    status == 0 && matches!(scanner, Some(v) if
        v.major == compiler.major && v.minor == compiler.minor && v.patch == compiler.patch
        && (v.raw == compiler.raw || (numeric_token(&v.raw) && numeric_token(&compiler.raw))))
}

/// Filter [`module_support`] for the compile database that `cabin tidy` generates.
///
/// # Errors
/// Reject MSVC module maps because `clang-tidy` cannot read their IFC files.
pub fn tidy_module_support(support: ModuleSupport) -> (result: Result<ModuleSupport, String>)
    ensures
        match support.format {
            ModuleFormat::Msvc => result matches Err(message)
                && message@ == "clang-tidy cannot read MSVC compiled module interfaces"@,
            _ => result == Ok(support),
        },
{
    match support.format {
        ModuleFormat::Msvc => Err(
            "clang-tidy cannot read MSVC compiled module interfaces".to_owned(),
        ),
        _ => Ok(support),
    }
}

/// VS 17.3 could put `is-interface` on the scan rule. Cabin needs it
/// on the provider to identify internal partitions, so it uses the
/// same minimum as [CMake].
///
/// Verus cannot check `std::fmt`. The caller supplies the numeric version
/// formatter, exercised by `msvc_scans_require_a_known_toolset_and_microsoft_driver`.
///
/// [CMake]: https://github.com/Kitware/CMake/commit/0e9782b336dbfd544257bee1da9a63cf84cfb058
fn msvc_support<F: Fn(&CompilerVersion) -> String>(
    compiler: &CompilerIdentity, display: F,
) -> (result: Result<ModuleSupport, String>)
    requires
        compiler.kind is Msvc,
        forall|v: &CompilerVersion| display.requires((v,)),
    ensures
        result is Ok <==> (compiler.version matches Some(v)
            && (v.major > 19 || (v.major == 19 && (v.minor matches Some(m) && m >= 34)))),
        result matches Ok(s) ==> s.format is Msvc && s.scanner is None && s.scan_compiler is None,
        result matches Err(message) ==> {
            let reason = if compiler.version is None {
                "Cabin could not read the MSVC version. C++ modules require MSVC 19.34 or later"@
            } else {
                "C++ modules require MSVC 19.34 (Visual Studio 2022 17.4) or later"@
            };
            match compiler.version {
                None => message@ == reason,
                Some(v) => exists|text: String| #[trigger] display.ensures((&v,), text)
                    && message@ == (reason + " (detected "@ + text@).push(')'),
            }
        },
{
    let reason = if let Some(v) = &compiler.version {
        if v.major > 19 || (v.major == 19 && matches!(v.minor, Some(m) if m >= 34)) {
            return Ok(ModuleSupport { format: ModuleFormat::Msvc, scanner: None, scan_compiler: None });
        }
        "C++ modules require MSVC 19.34 (Visual Studio 2022 17.4) or later"
    } else {
        "Cabin could not read the MSVC version. C++ modules require MSVC 19.34 or later"
    };
    let mut message = reason.to_owned();
    if let Some(v) = &compiler.version {
        let text = display(v);
        message.push_str(" (detected ");
        message.push_str(&text);
        message.push(')');
    }
    Err(message)
}

} // verus!

/// The `clang-scan-deps` of the Clang at `compiler`: beside it under
/// its version suffix (`clang++-18` has `clang-scan-deps-18`), or
/// beside the file `compiler` links to, where a distribution that
/// links its compilers into a shared `bin` keeps the rest of the
/// release.
fn clang_scan_deps(compiler: &Utf8Path) -> Option<Utf8PathBuf> {
    let (stem, exe) = split_exe(compiler.file_name()?);
    let version = stem
        .rsplit_once("clang++")
        .or_else(|| stem.rsplit_once("clang"))
        .map_or("", |(_, version)| version);
    find_scanner(compiler, version, exe)
}

// Match the basename accepted by detect::invoked_as_clang_cl without
// folding the case of a GNU driver's version suffix on Unix.
fn clang_cl_scan_deps(compiler: &Utf8Path) -> Option<Utf8PathBuf> {
    let file = compiler.file_name()?.to_ascii_lowercase();
    let (stem, exe) = split_exe(&file);
    find_scanner(compiler, stem.strip_prefix("clang-cl")?, exe)
}

fn split_exe(file: &str) -> (&str, &str) {
    file.strip_suffix(".exe")
        .map_or((file, ""), |stem| (stem, ".exe"))
}

fn find_scanner(compiler: &Utf8Path, version: &str, exe: &str) -> Option<Utf8PathBuf> {
    let beside = compiler.with_file_name(format!("clang-scan-deps{version}{exe}"));
    let linked = compiler
        .canonicalize_utf8()
        .map(|path| path.with_file_name(format!("clang-scan-deps{exe}")));
    std::iter::once(beside)
        .chain(linked)
        .find(|scanner| scanner.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    use assert_fs::TempDir;
    use assert_fs::prelude::*;

    /// What GCC 15 and Clang 21 print for `"-DNOTE=two<line break>lines"`
    /// and `-save-temps`, shortened.
    #[test]
    fn options_are_read_from_the_compiler_s_own_list() {
        struct Prints(&'static str);
        impl ProbeRunner for Prints {
            fn run_in(
                &self,
                _argv: &[String],
                _env: &[(std::ffi::OsString, std::ffi::OsString)],
                _dir: &Path,
            ) -> Result<crate::RunOutput, crate::RunError> {
                // clang-cl lists its jobs and still fails under `/WX`.
                Ok(crate::RunOutput {
                    status: 1,
                    stdout: String::new(),
                    stderr: self.0.to_owned(),
                })
            }
        }
        let gcc = r#"Using built-in specs.
COLLECT_GCC=gcc
gcc: warning: it's a note
COLLECT_AS_OPTIONS='-I' 'two
 "lines"'
COLLECT_GCC_OPTIONS='-D' 'NOTE=two
lines' '-save-temps' '-c'
 /usr/libexec/gcc/cc1 -E -quiet -D 'NOTE=two
lines' - -o -.i
COLLECT_GCC_OPTIONS='-later'
"#;
        let clang = r#"clang version 21.1.8
clang: warning: it's a note
 (in-process)
 "/usr/bin/clang" "-cc1" "-save-temps=cwd" "-D" "NOTE=two
COLLECT_GCC_OPTIONS=
lines" "-x" "c" "-"
 "/usr/bin/clang" "-cc1" "-later"
"#;
        let read = |text| reported_flags(&[], Path::new("."), &Prints(text)).unwrap();
        assert_eq!(read(gcc), ["-D", "NOTE=two\nlines", "-save-temps", "-c"]);
        assert_eq!(
            read(clang),
            [
                "/usr/bin/clang",
                "-cc1",
                "-save-temps=cwd",
                "-D",
                "NOTE=two\nCOLLECT_GCC_OPTIONS=\nlines",
                "-x",
                "c",
                "-"
            ]
        );
        assert!(read("cc: fatal error: no input files\n").is_empty());
    }

    /// Both kinds of `cl` option are searched in the order of the command.
    #[test]
    fn msvc_searches_the_directories_of_its_options_in_order() {
        let root = Utf8PathBuf::from(if cfg!(windows) { "C:\\" } else { "/" });
        let dir = |name: &str| root.join(name).into_string();
        let command = [
            dir("cl.exe"),
            "/I".into(),
            dir("a"),
            "/external:W0".into(),
            "/external:I".into(),
            dir("b c"),
            format!("/I{}", dir("d")),
            "/DI".into(),
            format!("-external:I{}", dir("e")),
            "-I".into(),
            dir("f"),
            "/Irelative".into(),
            "/Zs".into(),
        ];
        let found = msvc_include_dirs(&command);
        assert!(
            found.starts_with(&["a", "b c", "d", "e", "f"].map(|name| root.join(name))),
            "{found:?}"
        );
        assert!(found.iter().all(|dir| dir.is_absolute()));
    }

    fn support_at(path: Utf8PathBuf, cxx: &CompilerIdentity) -> Result<ModuleSupport, String> {
        let ar = cabin_core::parse_ar_version_output("GNU ar 2.40");
        module_support(&ToolchainDetectionReport {
            cxx: Some(cabin_core::ToolDetection {
                path,
                capabilities: cabin_core::derive_cxx_capabilities(cxx),
                identity: cxx.clone(),
            }),
            cc: None,
            ar: cabin_core::ToolDetection {
                path: "ar".into(),
                capabilities: cabin_core::derive_ar_capabilities(&ar),
                identity: ar,
            },
        })
    }

    #[test]
    fn a_refusal_names_the_compiler_and_what_it_lacks() {
        for (kind, version, expected) in [
            (
                CompilerKind::Clang,
                "15.0.7",
                "Clang 15.0.7 is older than Clang 16",
            ),
            (
                CompilerKind::Clang,
                "16.0.0",
                "`clang-scan-deps`, which finds the modules a source imports, is not installed beside `missing/cxx`",
            ),
            (
                CompilerKind::Gcc,
                "13.2.0",
                "GCC 13.2.0 is older than GCC 14",
            ),
            (
                CompilerKind::AppleClang,
                "17.0.0",
                "Apple Clang comes without `clang-scan-deps`, which finds the modules a source imports; use LLVM's Clang or GCC",
            ),
            (
                CompilerKind::ClangCl,
                "19.1.0",
                "C++ modules require clang-cl 20 or later (compiler `missing/cxx`)",
            ),
            (
                CompilerKind::ClangCl,
                "20.1.8",
                "clang-cl needs clang-scan-deps beside the compiler (compiler `missing/cxx`)",
            ),
            (
                CompilerKind::Unknown,
                "1.0.0",
                "Cabin does not know its C++ compiler",
            ),
        ] {
            let mut cxx = cabin_core::parse_cxx_version_output(&format!("clang version {version}"));
            cxx.kind = kind;
            assert_eq!(
                support_at("missing/cxx".into(), &cxx).unwrap_err(),
                expected
            );
        }
    }

    #[test]
    fn clang_cl_scans_with_the_program_of_its_own_suffix() {
        let dir = TempDir::new().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        dir.child("clang-scan-deps-20.exe").touch().unwrap();
        let mut cxx = cabin_core::parse_cxx_version_output("clang version 20.1.8");
        cxx.kind = CompilerKind::ClangCl;
        assert_eq!(
            support_at(root.join("clang-cl-20.exe"), &cxx),
            Ok(ModuleSupport {
                format: ModuleFormat::ClangCl,
                scanner: Some(root.join("clang-scan-deps-20.exe")),
                scan_compiler: None,
            })
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_linked_clang_scans_as_the_file_it_is() {
        let dir = TempDir::new().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().canonicalize().unwrap()).unwrap();
        for file in ["llvm/clang++", "llvm/clang-scan-deps"] {
            dir.child(file).touch().unwrap();
        }
        let link = root.join("c++");
        std::os::unix::fs::symlink(root.join("llvm/clang++"), &link).unwrap();
        let cxx = cabin_core::parse_cxx_version_output("clang version 18.1.3");
        assert_eq!(
            support_at(link, &cxx),
            Ok(ModuleSupport {
                format: ModuleFormat::Clang,
                scanner: Some(root.join("llvm/clang-scan-deps")),
                scan_compiler: Some(root.join("llvm/clang++")),
            })
        );
    }

    #[test]
    fn msvc_scans_require_a_known_toolset_and_microsoft_driver() {
        let support = |compiler: &CompilerIdentity| support_at("cl.exe".into(), compiler);
        let mut cl = cabin_core::parse_cxx_version_output(
            "Microsoft (R) C/C++ Optimizing Compiler Version 19.34.31937 for x64",
        );
        assert_eq!(support(&cl).unwrap().format, ModuleFormat::Msvc);
        assert!(support(&cl).and_then(tidy_module_support).is_err());
        cl.kind = CompilerKind::ClangCl;
        assert!(support(&cl).unwrap_err().contains("clang-cl 20"));
        cl.kind = CompilerKind::Msvc;
        cl.version.as_mut().unwrap().minor = Some(33);
        let old = support(&cl).unwrap_err();
        assert!(old.contains("19.34") && old.ends_with(" (detected 19.33.31937)"));
        cl.version = None;
        let unknown = support(&cl).unwrap_err();
        assert!(
            unknown.contains("could not read the MSVC version") && !unknown.contains("detected")
        );
    }

    #[test]
    fn clang_cl_and_its_scanner_read_suffixed_releases_alike() {
        let scanner = Utf8Path::new("clang-scan-deps.exe");
        for (driver, tool, status, matches) in [
            ("21.0.0git", "21.0.0git", 0, true),
            ("20.1.2-rc2", "20.1.2-rc2", 0, true),
            ("20.1.2-rc2", "20.1.2-rc2", 1, false),
            ("20.1.2-rc2", "20.1.3-rc2", 0, false),
            ("20.1.2-rc2", "20.1.2-rc3", 0, false),
            ("20.1.2", "20.1.2-rc2", 0, false),
            ("20.1.2-rc2", "20.1.2", 0, false),
            ("20.01.2", "20.1.2", 0, true),
        ] {
            let compiler = cabin_core::parse_cxx_version_output(&format!("clang version {driver}"));
            let runner = crate::detect::test_support::FakeRunner::new().with(
                scanner.as_std_path(),
                &["--version"],
                &format!("LLVM version {tool}"),
                "",
                status,
            );
            let checked = check_scanner(&runner, scanner, compiler.version.as_ref().unwrap());
            assert_eq!(checked.is_ok(), matches, "{driver}, {tool}: {checked:?}");
            if let Err(reason) = checked {
                assert!(
                    reason.contains(&format!("clang-cl {driver} needs")),
                    "{reason}"
                );
                assert!(reason.contains(&format!("reported {tool} (")), "{reason}");
            }
        }
    }

    #[test]
    fn scanner_mismatches_escape_both_version_tokens() {
        let scanner = Utf8Path::new("clang-scan-deps.exe");
        let compiler = cabin_core::parse_cxx_version_output("clang version 20.1.2\u{1b}[2K");
        let runner = crate::detect::test_support::FakeRunner::new().with(
            scanner.as_std_path(),
            &["--version"],
            "LLVM version 20.1.2\u{202e}rc",
            "",
            0,
        );
        let reason =
            check_scanner(&runner, scanner, compiler.version.as_ref().unwrap()).unwrap_err();
        assert!(
            reason.contains(r"clang-cl 20.1.2\u{1b}[2K needs"),
            "{reason}"
        );
        assert!(reason.contains(r"reported 20.1.2\u{202e}rc ("), "{reason}");
    }

    #[test]
    fn clang_cl_keeps_its_driver_mode_and_needs_the_same_llvm_release() {
        let mut compiler = cabin_core::parse_cxx_version_output("clang version 20.1.8");
        compiler.kind = CompilerKind::ClangCl;
        let scanner = Utf8PathBuf::from("LLVM/bin/clang-scan-deps.exe");
        let modules = clang_cl_support(&compiler, Some(scanner.clone())).unwrap();
        assert_eq!(modules.format, ModuleFormat::ClangCl);
        assert_eq!(modules.scanner.as_ref(), Some(&scanner));
        assert!(modules.scan_compiler.is_none());
        assert!(tidy_module_support(modules).is_ok());
        assert!(clang_cl_support(&compiler, None).is_err());
        let version = compiler.version.as_ref().unwrap();
        let runner = crate::detect::test_support::FakeRunner::new();
        assert!(check_scanner(&runner, &scanner, version).is_err());
        for (text, status, expected) in [
            ("LLVM version 20.1.8", 0, true),
            ("LLVM version 20.1.8", 1, false),
            ("LLVM version 20.1.7", 0, false),
            ("LLVM version 21.1.8", 0, false),
            ("unknown", 0, false),
        ] {
            let runner = crate::detect::test_support::FakeRunner::new().with(
                scanner.as_std_path(),
                &["--version"],
                "clang-scan-deps\n",
                text,
                status,
            );
            let checked = check_scanner(&runner, &scanner, version);
            assert_eq!(checked.is_ok(), expected);
            if let Err(reason) = checked {
                assert!(
                    reason.contains("clang-cl 20.1.8") && reason.contains(scanner.as_str()),
                    "{reason}"
                );
            }
        }
        compiler.version = None;
        assert!(clang_cl_support(&compiler, Some(scanner)).is_err());
    }

    /// The scanner is found beside the compiler under the compiler's
    /// version suffix, and beside what an unversioned link leads to.
    #[test]
    fn clang_scan_deps_is_found_beside_the_compiler_or_what_it_links_to() {
        let dir = TempDir::new().unwrap();
        let utf8 = |path: &str| Utf8PathBuf::from_path_buf(dir.path().join(path)).unwrap();
        for file in ["bin/clang++-18", "bin/clang-scan-deps-18", "llvm/clang++"] {
            dir.child(file).touch().unwrap();
        }
        assert_eq!(
            clang_scan_deps(&utf8("bin/clang++-18")),
            Some(utf8("bin/clang-scan-deps-18"))
        );
        assert_eq!(clang_scan_deps(&utf8("llvm/clang++")), None);
        dir.child("bin/clang-scan-deps-20.exe").touch().unwrap();
        assert_eq!(
            clang_cl_scan_deps(&utf8("bin/CLANG-CL-20.EXE")),
            Some(utf8("bin/clang-scan-deps-20.exe"))
        );
        dir.child("bin/clang-scan-deps-RC").touch().unwrap();
        assert_eq!(
            clang_scan_deps(&utf8("bin/clang++-RC")),
            Some(utf8("bin/clang-scan-deps-RC"))
        );

        dir.child("llvm/clang-scan-deps").touch().unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(utf8("llvm/clang++"), utf8("bin/c++")).unwrap();
            let found = clang_scan_deps(&utf8("bin/c++")).unwrap();
            assert_eq!(found.file_name(), Some("clang-scan-deps"));
            assert_eq!(found.parent().unwrap().file_name(), Some("llvm"));
        }
    }
}
