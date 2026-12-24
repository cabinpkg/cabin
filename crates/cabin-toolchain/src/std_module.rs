//! Discovery of the installed C++ standard library module for a particular compile.

use std::io::Write as _;
use std::path::Path;
use std::process::Command;

use crate::{ProcessRunner, RunError, RunOutput, ToolRunner};
use cabin_core::{Checksum, CxxStandard, LanguageStandard, LanguageStandardSettings};
use cabin_driver::std_module::StdModule;
use cabin_driver::{CompileAction, ModuleFormat};
use camino::{Utf8Path, Utf8PathBuf};
use serde::{Deserialize, Serialize};
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::iter::IteratorSpec;

#[derive(Deserialize)]
#[verus_verify(external_derive(Deserialize))]
struct Metadata {
    version: u32,
    revision: u32,
    modules: Vec<Module>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
#[verus_verify(external_derive(Deserialize))]
struct Module {
    logical_name: String,
    is_std_library: bool,
    source_path: Utf8PathBuf,
    #[serde(default)]
    local_arguments: LocalArguments,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[verus_verify(external_derive(Deserialize))]
struct LocalArguments {
    #[serde(default)]
    system_include_directories: Vec<Utf8PathBuf>,
}

// The driver's -include version also searches the current directory, where a
// project's VERSION file could shadow <version> on a case-insensitive volume.
struct VersionProbe<'a>(&'a Utf8Path);

impl ToolRunner for VersionProbe<'_> {
    fn run(&self, path: &Path, args: &[&str]) -> Result<RunOutput, RunError> {
        let spawn = |source| RunError::Spawn {
            path: path.to_owned(),
            source,
        };
        // One short directive fits in an empty pipe. Only the preprocessor
        // reads stdin, the driver's file-name queries ignore it.
        let (input, mut writer) = std::io::pipe().map_err(spawn)?;
        writer.write_all(b"#include <version>\n").map_err(spawn)?;
        drop(writer);
        let mut command = Command::new(path);
        command.args(args).current_dir(self.0);
        crate::detect::run_command_with_stdin(
            command,
            path,
            ProcessRunner::DEFAULT_TIMEOUT,
            input.into(),
        )
    }
}

/// Locate the standard library module for compiles with these
/// [`cabin_driver::std_module::settings`].
/// Supply Ninja's working directory, already created under the build lock.
///
/// # Errors
/// Returns a diagnostic if the toolchain, headers, language mode or
/// installed module sources cannot supply `std` for this configuration.
pub fn standard_module(
    format: ModuleFormat,
    compile: &CompileAction,
    directory: &Utf8Path,
) -> Result<StdModule, String> {
    discover(
        format,
        compile.standard,
        compile.gnu_extensions,
        &cabin_driver::lower::gnu_probe_argv(compile),
        &VersionProbe(directory),
    )
}

/// Check an ordinary C++ compile in a link that takes a standard module.
/// Pass its own probe arguments: a header its flags name may need its
/// include directories. The ordinary source may have an older language mode than the importer.
pub fn standard_runtime(format: ModuleFormat, argv: &[String], directory: &Utf8Path) -> bool {
    query(
        &VersionProbe(directory),
        argv,
        &["-E", "-dM", "-x", "c++", "-"],
    )
    .is_ok_and(|output| matching_library(format, &Headers::read(&output.stdout)))
}

fn discover(
    format: ModuleFormat,
    standard: LanguageStandard,
    gnu: bool,
    argv: &[String],
    runner: &dyn ToolRunner,
) -> Result<StdModule, String> {
    let (enable, queries) = metadata_queries(format)?;
    let mut argv = argv.to_vec();
    argv.extend(enable.map(str::to_owned));
    let argv = argv.as_slice();
    // -v reports the actual compiler, target, sysroot and header search
    // paths, including driver defaults. -dM reports the selected headers'
    // version and configuration. Neither query writes a build product.
    let probe = query(runner, argv, &["-v", "-E", "-dM", "-x", "c++", "-"])
        .map_err(|e| format!("cannot inspect the selected C++ library's <version> header: {e}"))?;
    compatible(format, standard, gnu, &Headers::read(&probe.stdout))?;
    let metadata = metadata_path(queries, argv, runner)?;
    let json = std::fs::read_to_string(&metadata).map_err(|e| format!("{metadata}: {e}"))?;
    let entries: Metadata = serde_json::from_str(&json).map_err(|e| format!("{metadata}: {e}"))?;
    let module = select(&entries).map_err(|e| format!("{metadata}: {e}"))?;
    let (source, system_include_dirs) = installed_files(&metadata, module)?;
    let mut provider = argv.to_vec();
    cabin_driver::std_module::provider_flags(&mut provider, &system_include_dirs);
    let effective = query(runner, &provider, &["-E", "-dM", "-x", "c++", "-"])?;
    // A depfile tracks changes to the headers already read. Asking the
    // compiler again also detects a new header earlier in the search path.
    let headers = query(
        runner,
        &provider,
        &["-M", "-MT", "std", "-MF", "-", "-x", "c++", source.as_str()],
    )?;
    let inputs = identity_inputs(
        &provider,
        &probe,
        &effective,
        (&metadata, &json),
        &source,
        &headers,
    )?;
    let key = serde_json::to_vec(&inputs).expect("strings and UTF-8 paths serialize");
    Ok(StdModule {
        identity: Checksum::of_bytes(&key),
        source,
        system_include_dirs,
    })
}

// The driver echoes the requested name when it cannot find the file.
// Never resolve that answer against Cabin's current working directory.
fn metadata_path(
    queries: &[&str],
    argv: &[String],
    runner: &dyn ToolRunner,
) -> Result<Utf8PathBuf, String> {
    let answers = queries.iter().map(|flag| {
        let output = query(runner, argv, &[flag])?;
        let path = Utf8Path::new(output.stdout.trim());
        Ok((path.to_owned(), path.is_absolute()))
    });
    canonical(&metadata_answer(answers)?)
}

fn canonical(path: &Utf8Path) -> Result<Utf8PathBuf, String> {
    let found = cabin_fs::canonicalize(path).map_err(|e| format!("{path}: {e}"))?;
    Utf8PathBuf::from_path_buf(found).map_err(|path| format!("{} is not UTF-8", path.display()))
}

fn query(runner: &dyn ToolRunner, argv: &[String], options: &[&str]) -> Result<RunOutput, String> {
    let (driver, flags) = argv.split_first().expect("the compile names a driver");
    let mut command: Vec<_> = flags.iter().map(String::as_str).collect();
    command.extend_from_slice(options);
    let output = runner
        .run(driver.as_ref(), &command)
        .map_err(|e| e.to_string())?;
    checked(output).map_err(|output| {
        // The reason of a failed `-v` query follows its whole trace.
        let errors: Vec<_> = output.lines().filter(|l| l.contains("error:")).collect();
        let reason = if errors.is_empty() {
            output.trim().to_owned()
        } else {
            errors.join("\n")
        };
        format!("`{driver} {}` failed: {reason}", options.join(" "))
    })
}

// Vendor paths are relative to the installed JSON, including the
// search directories the compiler needs only for the module source.
fn installed_files(
    metadata: &Utf8Path,
    module: &Module,
) -> Result<(Utf8PathBuf, Vec<Utf8PathBuf>), String> {
    let base = metadata.parent().expect("absolute metadata file");
    let resolve = |path: &Utf8PathBuf| canonical(&base.join(path));
    let source = resolve(&module.source_path)?;
    if !source.is_file() {
        return Err(format!(
            "expected a standard module source file at `{source}`"
        ));
    }
    let mut includes = Vec::new();
    for path in &module.local_arguments.system_include_directories {
        let directory = resolve(path)?;
        if !directory.is_dir() {
            return Err(format!(
                "expected a system include directory at `{directory}`"
            ));
        }
        includes.push(directory);
    }
    Ok((source, includes))
}

/// Serde encodes these fields before hashing. The compiler supplies the
/// version, search paths and dependencies for this target and sysroot.
#[derive(Serialize)]
#[verus_verify(external_derive(Serialize))]
struct IdentityInputs<'a> {
    command: &'a [String],
    macros: &'a str,
    toolchain: &'a str,
    metadata: (&'a Utf8PathBuf, &'a str),
    source: &'a Utf8PathBuf,
    headers: &'a str,
}

/// Facts reported by the driver's preprocessor after including <version>.
/// The driver and its headers are authoritative for this configuration.
#[verus_verify]
struct Headers {
    cplusplus: u32,
    strict: bool,
    clang: (u32, u32, u32),
    gcc: u32,
    libcxx: u32,
    libstdcxx: u32,
}

impl Headers {
    // The driver writes object-like definitions as "#define NAME value".
    // vstd has no contracts for lines, split_once or numeric parsing.
    // The compatibility check takes the decoded values as its input.
    fn read(output: &str) -> Self {
        let value = |name: &str| {
            output.lines().find_map(|line| {
                let (key, value) = line.strip_prefix("#define ")?.split_once(' ')?;
                (key == name).then_some(value)
            })
        };
        let number = |name| {
            value(name)
                .and_then(|v| v.trim_end_matches('L').parse().ok())
                .unwrap_or(0)
        };
        Self {
            cplusplus: number("__cplusplus"),
            strict: value("__STRICT_ANSI__").is_some(),
            clang: (
                number("__clang_major__"),
                number("__clang_minor__"),
                number("__clang_patchlevel__"),
            ),
            gcc: number("__GNUC__"),
            libcxx: number("_LIBCPP_VERSION"),
            libstdcxx: number("_GLIBCXX_RELEASE"),
        }
    }
}

verus! {

fn checked(output: RunOutput) -> (result: Result<RunOutput, String>)
    ensures result == if output.status == 0 { Ok(output) } else { Err(output.stderr) },
{
    if output.status == 0 { Ok(output) } else { Err(output.stderr) }
}

type Answer = Result<(Utf8PathBuf, bool), String>;

spec fn relative(answer: Answer) -> bool {
    answer matches Ok(pair) && !pair.1
}

/// Camino classifies each trimmed driver response. Given the answers in
/// query order, stop at the first absolute path or driver error.
fn metadata_answer<I: Iterator<Item = Answer>>(answers: I) -> (result: Result<Utf8PathBuf, String>)
    ensures answers.obeys_prophetic_iter_laws() ==> {
        let all = answers.remaining();
        ||| result is Err && forall|i: int| 0 <= i < all.len() ==> relative(#[trigger] all[i])
        ||| exists|i: int| 0 <= i < all.len() && !relative(#[trigger] all[i])
            && (forall|j: int| 0 <= j < i ==> relative(#[trigger] all[j]))
            && result == match all[i] { Ok(pair) => Ok(pair.0), Err(e) => Err(e) }
    },
{
    let mut answers = answers;
    let found = answers.find(|answer: &Answer| -> (stop: bool)
        ensures stop == !relative(*answer),
    { !matches!(answer, Ok((_, false))) });
    match found {
        Some(Ok((path, _))) => Ok(path),
        Some(Err(error)) => Err(error),
        None => Err("the compiler does not find `libc++.modules.json` or `libstdc++.modules.json`. Install its standard library's module sources".to_owned()),
    }
}

/// The vendor's extra includes must not select a different library
/// configuration from the one validated for the importer.
fn identity_inputs<'a>(
    command: &'a [String], probe: &'a RunOutput, effective: &RunOutput,
    metadata: (&'a Utf8PathBuf, &'a str), source: &'a Utf8PathBuf, headers: &'a RunOutput,
) -> (result: Result<IdentityInputs<'a>, &'static str>)
    ensures
        result is Ok <==> probe.stdout@ == effective.stdout@,
        result matches Ok(key) ==> key.command == command && key.metadata == metadata
            && key.source == source && key.macros@ == probe.stdout@
            && key.toolchain@ == probe.stderr@ && key.headers@ == headers.stdout@,
{
    if probe.stdout != effective.stdout {
        return Err("the installed `std` module and its importer select different <version> headers or configuration");
    }
    Ok(IdentityInputs {
        command, macros: probe.stdout.as_str(), toolchain: probe.stderr.as_str(),
        metadata, source, headers: headers.stdout.as_str(),
    })
}

/// A probe can run during planning, before the first Ninja invocation.
/// Pass the target settings of all packages in either build context.
pub fn needs_module_probe<'a, I: Iterator<Item = &'a LanguageStandardSettings>>(
    settings: I,
) -> (needed: bool)
    ensures settings.obeys_prophetic_iter_laws() ==> (needed <==>
        exists|i: int| 0 <= i < settings.remaining().len()
            && (#[trigger] settings.remaining()[i]).import_std),
{
    let mut settings = settings;
    settings.any(|s: &LanguageStandardSettings| -> (enabled: bool)
        ensures enabled == s.import_std,
    { s.import_std })
}

/// Ask the configured driver, including the c++ subdirectory used by
/// installations such as Homebrew's LLVM. GCC reads the module's source
/// only with the flag that enables modules, so every query gets it.
fn metadata_queries(format: ModuleFormat) -> (
    result: Result<(Option<&'static str>, &'static [&'static str]), &'static str>
)
    ensures
        result is Ok <==> format is Clang || format is Gcc,
        result matches Ok((enable, queries)) ==> if format is Clang {
            &&& enable is None
            &&& queries@ == seq![
                "-print-file-name=libc++.modules.json",
                "-print-file-name=c++/libc++.modules.json",
            ]
        } else {
            &&& enable == Some("-fmodules-ts")
            &&& queries@ == seq!["-print-file-name=libstdc++.modules.json"]
        },
{
    match format {
        ModuleFormat::Clang => Ok((None, &[
            "-print-file-name=libc++.modules.json",
            "-print-file-name=c++/libc++.modules.json",
        ])),
        ModuleFormat::Gcc => Ok((Some("-fmodules-ts"), &["-print-file-name=libstdc++.modules.json"])),
        ModuleFormat::ClangCl => Err("`import std;` is unsupported with clang-cl"),
        ModuleFormat::Msvc => Err("`import std;` requires LLVM Clang with libc++ or GCC with libstdc++"),
    }
}

/// Metadata version and revision describe the schema.
/// Accept exactly one entry named `std`, marked as a standard module.
fn select(metadata: &Metadata) -> (result: Result<&Module, &'static str>)
    ensures
        result is Ok <==> metadata.version == 1 && metadata.revision == 1
            && exists|i: int| 0 <= i < metadata.modules@.len()
                && #[trigger] metadata.modules@[i].is_std_library
                && metadata.modules@[i].logical_name@ == "std"@
                && forall|j: int| 0 <= j < metadata.modules@.len()
                    && #[trigger] metadata.modules@[j].logical_name@ == "std"@ ==> j == i,
        result matches Ok(entry) ==> metadata.modules@.contains(*entry)
            && entry.logical_name@ == "std"@ && entry.is_std_library,
{
    if metadata.version != 1 || metadata.revision != 1 {
        return Err("unsupported standard module metadata version (expected 1, revision 1)");
    }
    let mut found: Option<&Module> = None;
    for entry in iter: &metadata.modules
        invariant
            match found {
                None => forall|i: int| 0 <= i < iter.index() ==>
                    #[trigger] metadata.modules@[i].logical_name@ != "std"@,
                Some(m) => exists|i: int| 0 <= i < iter.index()
                    && #[trigger] metadata.modules@[i] == *m
                    && m.logical_name@ == "std"@ && m.is_std_library
                    && forall|j: int| 0 <= j < iter.index()
                        && #[trigger] metadata.modules@[j].logical_name@ == "std"@ ==> j == i,
            },
    {
        if entry.logical_name.as_str() == "std" {
            if found.is_some() || !entry.is_std_library {
                return Err("ambiguous or non-standard `std` module entry");
            }
            found = Some(entry);
        }
    }
    match found {
        Some(entry) => Ok(entry),
        None => Err("no `std` module entry"),
    }
}

/// Each compiler takes the library of its own release: libc++ from 18,
/// libstdc++ from 15, the first to install the module.
spec fn own_library(format: ModuleFormat, headers: Headers) -> bool {
    match format {
        ModuleFormat::Clang => headers.clang.0 >= 18
            && headers.libcxx / 10000 == headers.clang.0 && headers.libstdcxx == 0,
        ModuleFormat::Gcc => headers.gcc >= 15
            && headers.libstdcxx == headers.gcc && headers.libcxx == 0,
        _ => false,
    }
}

fn matching_library(format: ModuleFormat, headers: &Headers) -> (selected: bool)
    ensures selected == own_library(format, *headers),
{
    match format {
        ModuleFormat::Clang => headers.clang.0 >= 18
            && headers.libcxx / 10000 == headers.clang.0 && headers.libstdcxx == 0,
        ModuleFormat::Gcc => headers.gcc >= 15
            && headers.libstdcxx == headers.gcc && headers.libcxx == 0,
        ModuleFormat::ClangCl | ModuleFormat::Msvc => false,
    }
}

/// The scanner establishes the compiler family. The preprocessor identifies
/// the selected library and effective mode after the environment flags.
fn compatible(
    format: ModuleFormat, standard: LanguageStandard, gnu: bool, headers: &Headers,
) -> (result: Result<(), &'static str>)
    ensures
        result is Ok <==> {
            &&& own_library(format, *headers)
            &&& format is Clang && headers.clang.0 == 18 ==>
                headers.clang.1 > 1 || (headers.clang.1 == 1 && headers.clang.2 >= 2)
            &&& gnu != headers.strict
            &&& match standard {
                LanguageStandard::Cxx(CxxStandard::Cxx20) => headers.cplusplus == 202_002,
                LanguageStandard::Cxx(CxxStandard::Cxx23) => headers.cplusplus == 202_302,
                LanguageStandard::Cxx(CxxStandard::Cxx26) => headers.cplusplus > 202_302,
                _ => false,
            }
        },
{
    let mode = match standard {
        LanguageStandard::Cxx(CxxStandard::Cxx20) => headers.cplusplus == 202_002,
        LanguageStandard::Cxx(CxxStandard::Cxx23) => headers.cplusplus == 202_302,
        LanguageStandard::Cxx(CxxStandard::Cxx26) => headers.cplusplus > 202_302,
        _ => false,
    };
    if !mode || gnu == headers.strict {
        return Err("`import std;` needs C++20 or later with flags matching the target's language mode");
    }
    let selected = matching_library(format, headers);
    if matches!(format, ModuleFormat::Gcc) {
        return if selected { Ok(()) } else {
            Err("`import std;` needs GCC 15 or later and the libstdc++ headers of the same release. Check the flags that select headers")
        };
    }
    // The 18.1.2 minimum applies to Clang. libc++ 18 reports 180100
    // even when shipped with later Clang 18 patch releases.
    let (major, minor, patch) = headers.clang;
    if !selected || (major == 18 && (minor < 1 || (minor == 1 && patch < 2))) {
        return Err("`import std;` needs LLVM Clang 18.1.2 or later and matching libc++ headers. Check `-stdlib=libc++` and the sysroot");
    }
    Ok(())
}

} // verus!

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;

    const MACROS: &str = r"#define __clang_major__ 23
#define _LIBCPP_VERSION 230107
#define __cplusplus 202302L
#define __STRICT_ANSI__ 1
";
    struct Driver<'a> {
        metadata: Option<&'a Utf8Path>,
        macros: &'a str,
        trace: &'a str,
        fail_on: Option<&'a str>,
    }

    impl ToolRunner for Driver<'_> {
        fn run(&self, path: &std::path::Path, args: &[&str]) -> Result<RunOutput, crate::RunError> {
            assert_eq!(path, std::path::Path::new("chosen-clang++"));
            let [target, sysroot, "-stdlib=libc++", query @ ..] = args else {
                panic!("lost configuration: {args:?}")
            };
            assert!(target.starts_with("--target="));
            assert!(sysroot.starts_with("--sysroot="));
            let stdout = match (self.metadata, query) {
                (Some(file), ["-print-file-name=c++/libc++.modules.json"]) => format!("{file}\n"),
                (_, [flag]) => flag.strip_prefix("-print-file-name=").unwrap().to_owned(),
                (
                    _,
                    ["-v", "-E", "-dM", "-x", "c++", "-"]
                    | ["-isystem", _, "-w", "-E", "-dM", "-x", "c++", "-"],
                ) => self.macros.to_owned(),
                (
                    _,
                    [
                        "-isystem",
                        _,
                        "-w",
                        "-M",
                        "-MT",
                        "std",
                        "-MF",
                        "-",
                        "-x",
                        "c++",
                        source,
                    ],
                ) => {
                    format!("std: {source} value.h")
                }
                _ => panic!("unexpected probe: {args:?}"),
            };
            let option = match query {
                ["-isystem", _, _, option, ..] => *option,
                _ => query[0],
            };
            Ok(RunOutput {
                status: i32::from(self.fail_on == Some(option)),
                stdout,
                stderr: self.trace.to_owned(),
            })
        }
    }

    fn lookup(driver: &Driver<'_>, target: &str, sysroot: &str) -> Result<StdModule, String> {
        let argv = [
            "chosen-clang++".to_owned(),
            format!("--target={target}"),
            format!("--sysroot={sysroot}"),
            "-stdlib=libc++".to_owned(),
        ];
        discover(
            ModuleFormat::Clang,
            LanguageStandard::Cxx(CxxStandard::Cxx23),
            false,
            &argv,
            driver,
        )
    }

    #[test]
    fn clang_cl_is_rejected_before_any_gnu_query() {
        let error = discover(
            ModuleFormat::ClangCl,
            LanguageStandard::Cxx(CxxStandard::Cxx20),
            false,
            &["driver".to_owned()],
            &crate::detect::test_support::FakeRunner::new(),
        )
        .unwrap_err();
        assert!(error.contains("unsupported with clang-cl"));
    }

    #[test]
    fn gcc_needs_the_library_of_its_own_release() {
        let accepts = |macros: &str| {
            let standard = LanguageStandard::Cxx(CxxStandard::Cxx23);
            let headers = Headers::read(&format!(
                "#define __cplusplus 202302L\n#define __STRICT_ANSI__ 1\n{macros}"
            ));
            compatible(ModuleFormat::Gcc, standard, false, &headers).is_ok()
        };
        assert!(accepts(
            "#define __GNUC__ 15\n#define _GLIBCXX_RELEASE 15\n"
        ));
        assert!(!accepts(
            "#define __GNUC__ 14\n#define _GLIBCXX_RELEASE 14\n"
        ));
        assert!(!accepts(
            "#define __GNUC__ 16\n#define _GLIBCXX_RELEASE 15\n"
        ));
        assert!(!accepts(
            "#define __GNUC__ 16\n#define _LIBCPP_VERSION 230107\n"
        ));
    }

    #[test]
    fn metadata_is_located_by_the_driver_and_paths_are_relative_to_it() {
        let tmp = TempDir::new().unwrap();
        let root = Utf8Path::from_path(tmp.path())
            .unwrap()
            .canonicalize_utf8()
            .unwrap();
        let file = root.join("lib/c++/libc++.modules.json");
        let source = root.join("share/libc++/v1/std.cppm");
        let json = r#"{
            "version": 1, "revision": 1,
            "modules": [{
                "logical-name": "std", "is-std-library": true,
                "source-path": "../../share/libc++/v1/std.cppm",
                "local-arguments": {"system-include-directories": ["../../share/libc++/v1"]}
            }]
        }"#;
        let metadata = tmp.child(&file);
        metadata.write_str(json).unwrap();
        let driver = Driver {
            metadata: Some(&file),
            macros: MACROS,
            trace: "clang 23",
            fail_on: None,
        };
        let native = |driver: &Driver<'_>| lookup(driver, "arm64", "sdk");
        assert!(
            native(&Driver {
                metadata: None,
                macros: &MACROS.replace("_LIBCPP_VERSION 230107", "_GLIBCXX_RELEASE 16"),
                ..driver
            })
            .unwrap_err()
            .contains("-stdlib=libc++")
        );
        assert!(
            native(&Driver {
                metadata: None,
                ..driver
            })
            .unwrap_err()
            .contains("libc++.modules.json")
        );
        assert!(native(&driver).unwrap_err().contains("std.cppm"));
        tmp.child(&source).touch().unwrap();
        let found = native(&driver).unwrap();
        // Failed queries may still print a usable path or macro dump.
        for option in [
            "-v",
            "-print-file-name=libc++.modules.json",
            "-print-file-name=c++/libc++.modules.json",
            "-E",
            "-M",
        ] {
            let error = native(&Driver {
                fail_on: Some(option),
                trace: "search paths\nerror: incomplete probe",
                ..driver
            })
            .unwrap_err();
            assert!(
                error.contains(option) && error.ends_with("failed: error: incomplete probe"),
                "{error}"
            );
        }
        assert_eq!(found.source, source);
        assert_eq!(found.system_include_dirs, [source.parent().unwrap()]);
        assert_eq!(found.identity, native(&driver).unwrap().identity);
        for other in [
            lookup(&driver, "x86_64", "sdk"),
            lookup(&driver, "arm64", "other"),
            native(&Driver {
                trace: "clang 23.1",
                ..driver
            }),
            native(&Driver {
                macros: &MACROS.replace("230107", "230108"),
                ..driver
            }),
        ] {
            assert_ne!(found.identity, other.unwrap().identity);
        }
        metadata
            .write_str(&json.replace("v1/std.cppm", "v1/./std.cppm"))
            .unwrap();
        let changed = native(&driver).unwrap();
        assert_eq!(found.source, changed.source);
        assert_ne!(found.identity, changed.identity);
        metadata
            .write_str(&json.replace("v1\"", "missing\""))
            .unwrap();
        assert!(native(&driver).unwrap_err().contains("missing"));
        metadata
            .write_str(&json.replace("system-include-directories", "other"))
            .unwrap();
        assert!(native(&driver).is_err());
        metadata
            .write_str(&json.replace("\"revision\": 1", "\"revision\": 2"))
            .unwrap();
        assert!(native(&driver).is_err());
    }

    #[test]
    fn only_an_unambiguous_standard_module_supplies_std() {
        let entry = |name: &str| Module {
            logical_name: name.to_owned(),
            is_std_library: true,
            source_path: format!("{name}.cppm").into(),
            local_arguments: LocalArguments::default(),
        };
        let mut metadata = Metadata {
            version: 1,
            revision: 1,
            modules: vec![entry("std.compat")],
        };
        assert!(select(&metadata).is_err());
        metadata.modules.push(entry("std"));
        assert_eq!(select(&metadata).unwrap().source_path, "std.cppm");
        metadata.modules.push(entry("std"));
        assert!(select(&metadata).is_err());
        metadata.modules.pop();
        metadata.modules[1].is_std_library = false;
        assert!(select(&metadata).is_err());
    }

    #[test]
    fn the_effective_library_and_mode_must_match_the_request() {
        let output = MACROS;
        let accepts = |text: &str| {
            compatible(
                ModuleFormat::Clang,
                LanguageStandard::Cxx(CxxStandard::Cxx23),
                false,
                &Headers::read(text),
            )
            .is_ok()
        };
        assert!(accepts(output));
        let gnu26 = output
            .replace("202302L", "202400L")
            .replace("#define __STRICT_ANSI__ 1", "");
        assert!(!accepts(&gnu26));
        compatible(
            ModuleFormat::Clang,
            LanguageStandard::Cxx(CxxStandard::Cxx26),
            true,
            &Headers::read(&gnu26),
        )
        .unwrap();
        let clang18 = output.replace("230107", "180100").replace(
            "__clang_major__ 23",
            "__clang_major__ 18\n#define __clang_minor__ 1\n#define __clang_patchlevel__ 2",
        );
        assert!(accepts(&clang18));
        assert!(!accepts(
            &clang18.replace("patchlevel__ 2", "patchlevel__ 1")
        ));
        for text in [
            output.replace("_LIBCPP_VERSION 230107", "_GLIBCXX_RELEASE 16"),
            output.replace("230107", "220107"),
            output.replace("230107", "unknown"),
            output.replace("_LIBCPP_VERSION ", "_LIBCPP_VERSION_EXTRA "),
            output.replace("202302L", "202002L"),
            output.replace("__STRICT_ANSI__", "NOT_STRICT"),
        ] {
            assert!(!accepts(&text));
        }
    }
}
