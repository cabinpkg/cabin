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

use crate::{ProbeRunner, ProcessRunner, ToolRunner};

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
    let older_than = |major: u32| {
        cxx.identity
            .version
            .as_ref()
            .filter(|version| version.major < major)
    };
    match cxx.identity.kind {
        CompilerKind::Clang => {
            if let Some(version) = older_than(16) {
                return Err(format!("Clang {version} is older than Clang 16"));
            }
            let scanner = clang_scan_deps(&cxx.path).ok_or_else(|| {
                format!(
                    "`clang-scan-deps`, which finds the modules a source imports, is not installed beside `{}`",
                    cxx.path
                )
            })?;
            Ok(ModuleSupport {
                format: ModuleFormat::Clang,
                scanner: Some(scanner),
                scan_compiler: cxx.path.canonicalize_utf8().ok(),
            })
        }
        CompilerKind::Gcc => match older_than(14) {
            Some(version) => Err(format!("GCC {version} is older than GCC 14")),
            None => Ok(ModuleSupport {
                format: ModuleFormat::Gcc,
                scanner: None,
                scan_compiler: None,
            }),
        },
        CompilerKind::AppleClang => Err(
            "Apple Clang comes without `clang-scan-deps`, which finds the modules a source imports; use LLVM's Clang or GCC"
                .to_owned(),
        ),
        CompilerKind::ClangCl => clang_cl_support(&cxx.identity, clang_cl_scan_deps(&cxx.path))
            .map_err(|reason| format!("{reason} (compiler `{}`)", cxx.path)),
        CompilerKind::Msvc => {
            msvc_support(&cxx.identity, CompilerVersion::to_display_string)
        }
        CompilerKind::Unknown => Err("Cabin does not know its C++ compiler".to_owned()),
    }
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
    if matching_release(version, output.status, detected.as_ref()) {
        Ok(())
    } else {
        let found = detected.map_or_else(|| "unknown".to_owned(), |v| v.to_string());
        Err(format!(
            "clang-cl {version} needs a matching clang-scan-deps, but `{scanner}` reported {found} (exit status {})",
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

/// The caller passes a clang-cl identity. Keep the invoked name.
/// Resolving a clang-cl symlink to clang makes the scanner parse MSVC
/// arguments in GNU mode.
fn clang_cl_support(
    compiler: &CompilerIdentity, scanner: Option<Utf8PathBuf>,
) -> (support: Result<ModuleSupport, &'static str>)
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

fn matching_release(
    compiler: &CompilerVersion, status: i32, scanner: Option<&CompilerVersion>,
) -> (valid: bool)
    ensures
        valid == (status == 0 && (scanner matches Some(v)
            && v.major == compiler.major && v.minor == compiler.minor && v.patch == compiler.patch)),
{
    status == 0 && matches!(scanner, Some(v) if
        v.major == compiler.major && v.minor == compiler.minor && v.patch == compiler.patch)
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

/// The caller passes an MSVC identity.
///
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
    requires forall|v: &CompilerVersion| display.requires((v,)),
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

    #[test]
    fn msvc_scans_require_a_known_toolset_and_microsoft_driver() {
        let support = |compiler: &CompilerIdentity| {
            let ar = cabin_core::parse_ar_version_output("GNU ar 2.40");
            module_support(&ToolchainDetectionReport {
                cxx: Some(cabin_core::ToolDetection {
                    path: "cl.exe".into(),
                    capabilities: cabin_core::derive_cxx_capabilities(compiler),
                    identity: compiler.clone(),
                }),
                cc: None,
                ar: cabin_core::ToolDetection {
                    path: "ar".into(),
                    capabilities: cabin_core::derive_ar_capabilities(&ar),
                    identity: ar,
                },
            })
        };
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
