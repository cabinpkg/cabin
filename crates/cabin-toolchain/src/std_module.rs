//! Discovery of the installed C++ standard library module for a particular compile.

use std::io::Write as _;
use std::path::Path;
use std::process::Command;

use crate::{ProcessRunner, RunError, RunOutput, ToolRunner};
use cabin_core::{Checksum, CxxStandard, LanguageStandard, LanguageStandardSettings};
#[cfg(verus_only)]
use cabin_driver::dialect::rsp_encodes;
#[cfg(verus_only)]
use cabin_driver::path_text;
use cabin_driver::std_module::StdModule;
use cabin_driver::{CompileAction, Dialect, ModuleFormat, join_args, path_str};
use camino::{Utf8Path, Utf8PathBuf};
use serde::{Deserialize, Serialize};
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::iter::IteratorSpec;

#[derive(Deserialize)]
#[serde(remote = "Metadata")]
#[verus_verify]
struct Metadata {
    version: u32,
    revision: u32,
    modules: Vec<Module>,
}

cabin_core::impl_serde!(Deserialize for Metadata);

#[derive(Deserialize)]
#[serde(remote = "Module", rename_all = "kebab-case")]
#[verus_verify]
struct Module {
    logical_name: String,
    is_std_library: bool,
    source_path: Utf8PathBuf,
    #[serde(default)]
    local_arguments: LocalArguments,
}

cabin_core::impl_serde!(Deserialize for Module);

#[derive(Default, Deserialize)]
#[serde(
    remote = "LocalArguments",
    rename_all = "kebab-case",
    deny_unknown_fields
)]
#[verus_verify]
struct LocalArguments {
    #[serde(default)]
    system_include_directories: Vec<Utf8PathBuf>,
}

cabin_core::impl_serde!(Deserialize for LocalArguments);

/// What Microsoft's STL installs beside its headers.
#[derive(Deserialize)]
#[serde(remote = "StlMetadata", rename_all = "kebab-case")]
#[verus_verify]
struct StlMetadata {
    version: u32,
    revision: u32,
    library: String,
    module_sources: Vec<Utf8PathBuf>,
}

cabin_core::impl_serde!(Deserialize for StlMetadata);

// cl.exe has no option that prints macros. The preprocessor replaces each
// macro here by its value and leaves the name of an undefined one.
const STL_PROBE: &str = r"#include <version>
cabin_mode _MSVC_LANG
cabin_library _MSVC_STL_VERSION
cabin_update _MSVC_STL_UPDATE
cabin_module __cpp_lib_modules
cabin_compiler _MSC_FULL_VER
";

/// Runs `cl.exe` in Ninja's directory, whose lock keeps other commands
/// away from the files there.
struct ClProbe<'a>(&'a Utf8Path);

impl ToolRunner for ClProbe<'_> {
    fn run(&self, path: &Path, args: &[&str]) -> Result<RunOutput, RunError> {
        let mut command = Command::new(path);
        // The flags of a compile that Ninja passes in a response file are
        // too long for this command line too. Short ones take the same way.
        if let Some(text) = response_text(args) {
            let file = ".std/probe.rsp";
            std::fs::write(self.0.join(file), text).map_err(|source| RunError::Spawn {
                path: path.to_owned(),
                source,
            })?;
            command.arg(format!("@{file}"));
        } else {
            command.args(args);
        }
        // Without a developer prompt, `cl.exe` finds no headers by itself.
        // Another toolset's headers would select that toolset's module.
        command
            .envs(crate::msvc_environment(crate::path_is_discovered_msvc_cl(
                path,
            )))
            .current_dir(self.0);
        crate::detect::run_command_with_timeout(command, path, ProcessRunner::DEFAULT_TIMEOUT)
    }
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
    let stl = matches!(format, ModuleFormat::Msvc);
    let dialect = if stl { Dialect::Msvc } else { Dialect::GnuLike };
    let argv = cabin_driver::lower::probe_argv(dialect, compile)
        .ok_or("the compiler has no flag for the target's C++ standard")?;
    if stl {
        return discover_stl(compile.standard, &argv, directory, &ClProbe(directory));
    }
    discover(
        format,
        compile.standard,
        compile.gnu_extensions,
        &argv,
        &VersionProbe(directory),
    )
}

// cl.exe reads no source from stdin. The build directory's lock keeps
// other commands away from this file.
fn stl_headers(
    argv: &[String],
    directory: &Utf8Path,
    runner: &dyn ToolRunner,
) -> Result<RunOutput, String> {
    let source = directory.join(".std/version.cpp");
    std::fs::create_dir_all(directory.join(".std"))
        .and_then(|()| std::fs::write(&source, STL_PROBE))
        .map_err(|e| format!("{source}: {e}"))?;
    query(runner, argv, &["/E", ".std/version.cpp"])
}

/// Microsoft's STL keeps its module sources beside its headers. Start from
/// the header the compile reads, so that both come from one toolset.
fn discover_stl(
    standard: LanguageStandard,
    argv: &[String],
    directory: &Utf8Path,
    runner: &dyn ToolRunner,
) -> Result<StdModule, String> {
    let probe = stl_headers(argv, directory, runner)
        .map_err(|e| format!("cannot inspect the selected C++ library's <version> header: {e}"))?;
    compatible(
        ModuleFormat::Msvc,
        standard,
        false,
        &Headers::read_stl(&probe.stdout),
    )?;
    let header = version_header(&probe.stdout)
        .ok_or("`cl.exe` does not report the path of the <version> header")?;
    let modules = header.with_file_name("../modules");
    let metadata = canonical(&modules.join("modules.json"))
        .map_err(|e| format!("Microsoft's STL is installed without its module sources: {e}"))?;
    let json = std::fs::read_to_string(&metadata).map_err(|e| format!("{metadata}: {e}"))?;
    let entries: StlMetadata =
        serde_json::from_str(&json).map_err(|e| format!("{metadata}: {e}"))?;
    let files = stl_sources(&entries, &metadata, |path| {
        canonical(&metadata.with_file_name(path))
    })?;
    let mut provider = argv.to_vec();
    cabin_driver::std_module::provider_flags(&mut provider, &[]);
    // Ninja ignores the headers `cl.exe` reports from Visual Studio's
    // directories, so the text of the modules identifies them.
    let sources = [&files.0, &files.1];
    let read = ["/EP", "/TP", sources[0].as_str(), sources[1].as_str()];
    let text = query(runner, &provider, &read)?;
    let inputs = identity_inputs(
        &provider,
        &probe,
        &probe,
        (&metadata, &json),
        sources,
        &text,
    )?;
    let key = serde_json::to_vec(&inputs).expect("strings and UTF-8 paths serialize");
    Ok(provider_of(Checksum::of_bytes(&key), files, Vec::new()))
}

// The first line of a file follows `#line 1 "path"`, with each backslash
// of the path doubled.
fn version_header(output: &str) -> Option<Utf8PathBuf> {
    output.lines().find_map(|line| {
        let path = line.strip_prefix("#line 1 \"")?.strip_suffix('"')?;
        let path = Utf8PathBuf::from(path.replace(r"\\", r"\"));
        path.file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("version"))
            .then_some(path)
    })
}

/// Check an ordinary C++ compile in a link that takes a standard module.
/// Pass its own probe arguments: a header its flags name may need its
/// include directories. The ordinary source may have an older language mode than the importer.
pub fn standard_runtime(format: ModuleFormat, argv: &[String], directory: &Utf8Path) -> bool {
    if matches!(format, ModuleFormat::Msvc) {
        return stl_headers(argv, directory, &ClProbe(directory))
            .is_ok_and(|output| matching_library(format, &Headers::read_stl(&output.stdout)));
    }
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
    let mut system_include_dirs = Vec::new();
    let files = module_sources(&entries, &metadata, |module| {
        installed_files(&metadata, module, &mut system_include_dirs)
    })?;
    let sources = [&files.0, &files.1];
    let mut provider = argv.to_vec();
    cabin_driver::std_module::provider_flags(&mut provider, &system_include_dirs);
    let effective = query(runner, &provider, &["-E", "-dM", "-x", "c++", "-"])?;
    // A depfile tracks changes to the headers already read. Asking the
    // compiler again also detects a new header earlier in the search path.
    let headers = query(
        runner,
        &provider,
        &[
            "-M",
            "-MT",
            "std",
            "-MF",
            "-",
            "-x",
            "c++",
            sources[0].as_str(),
            sources[1].as_str(),
        ],
    )?;
    let inputs = identity_inputs(
        &provider,
        &probe,
        &effective,
        (&metadata, &json),
        sources,
        &headers,
    )?;
    let key = serde_json::to_vec(&inputs).expect("strings and UTF-8 paths serialize");
    Ok(provider_of(
        Checksum::of_bytes(&key),
        files,
        system_include_dirs,
    ))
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
        let errors: Vec<_> = output
            .lines()
            .filter(|l| l.contains("error:") || l.contains("error C"))
            .collect();
        let reason = if errors.is_empty() {
            output.trim().to_owned()
        } else {
            errors.join("\n")
        };
        format!("`{driver} {}` failed: {reason}", options.join(" "))
    })
}

// Vendor paths are relative to the installed JSON, including the
// search directories the compiler needs only for the module sources.
fn installed_files(
    metadata: &Utf8Path,
    module: &Module,
    includes: &mut Vec<Utf8PathBuf>,
) -> Result<Utf8PathBuf, String> {
    let base = metadata.parent().expect("absolute metadata file");
    let resolve = |path: &Utf8PathBuf| canonical(&base.join(path));
    let source = resolve(&module.source_path)?;
    if !source.is_file() {
        return Err(format!(
            "expected a standard module source file at `{source}`"
        ));
    }
    for path in &module.local_arguments.system_include_directories {
        let directory = resolve(path)?;
        if !directory.is_dir() {
            return Err(format!(
                "expected a system include directory at `{directory}`"
            ));
        }
        if !includes.contains(&directory) {
            includes.push(directory);
        }
    }
    Ok(source)
}

/// Serde encodes these fields before hashing. The compiler supplies the
/// version, search paths and dependencies for this target and sysroot.
#[derive(Serialize)]
#[serde(remote = "IdentityInputs")]
#[verus_verify]
struct IdentityInputs<'a> {
    command: &'a [String],
    macros: &'a str,
    toolchain: &'a str,
    metadata: (&'a Utf8PathBuf, &'a str),
    sources: [&'a Utf8PathBuf; 2],
    headers: &'a str,
}

impl Serialize for IdentityInputs<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Self::serialize(self, serializer)
    }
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
    /// Microsoft's STL, and the version of its `std` module in this mode.
    stl: u32,
    stl_module: u32,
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
            stl: 0,
            stl_module: 0,
        }
    }

    // `cl.exe` has no GNU mode, so its modes are all strict.
    fn read_stl(output: &str) -> Self {
        let number = |name: &str| {
            output
                .lines()
                .find_map(|line| {
                    line.strip_prefix(name)?
                        .trim()
                        .trim_end_matches('L')
                        .parse()
                        .ok()
                })
                .unwrap_or(0)
        };
        Self {
            cplusplus: number("cabin_mode "),
            strict: true,
            clang: (0, 0, 0),
            gcc: 0,
            libcxx: 0,
            libstdcxx: 0,
            stl: number("cabin_library "),
            stl_module: number("cabin_module "),
        }
    }
}

verus! {

/// `cl.exe` reads no response file from within another one, and a line
/// break in one would start another option. Whether another control
/// character does too is not documented.
spec fn in_response(arg: Seq<char>) -> bool {
    &&& arg.len() > 0 ==> arg[0] != '@'
    &&& forall|i: int| 0 <= i < arg.len() ==> #[trigger] arg[i] >= ' '
}

fn fits_response(arg: &str) -> (fits: bool)
    ensures fits == in_response(arg@),
{
    let mut first = true;
    for c in chars: arg.chars()
        invariant
            chars.seq() == arg@,
            first == (chars.index() == 0),
            chars.index() > 0 ==> arg@[0] != '@',
            forall|i: int| 0 <= i < chars.index() ==> #[trigger] arg@[i] >= ' ',
    {
        assert(arg@[chars.index()] == c);
        if c < ' ' || first && c == '@' {
            return false;
        }
        first = false;
    }
    true
}

/// The response file that passes `args` to `cl.exe`, or None if they can
/// only be on its command line.
fn response_text(args: &[&str]) -> (text: Option<String>)
    ensures match text {
        Some(text) => exists|words: Seq<String>, line: String| {
            &&& #[trigger] rsp_encodes(true, words, line@)
            &&& text@ == "\u{feff}"@ + line@
            &&& words.len() == args.len()
            &&& forall|i: int| 0 <= i < args.len() ==>
                (#[trigger] words[i])@ == args@[i]@ && in_response(args@[i]@)
        },
        None => exists|i: int| 0 <= i < args.len() && !in_response(#[trigger] args@[i]@),
    },
{
    let mut words = Vec::new();
    for arg in rows: args
        invariant
            words.len() == rows.index(),
            forall|i: int| 0 <= i < rows.index() ==>
                (#[trigger] words@[i])@ == args@[i]@ && in_response(args@[i]@),
    {
        assert(args@[rows.index() as int] == *arg);
        if !fits_response(arg) {
            return None;
        }
        words.push((*arg).to_owned());
    }
    let line = join_args(true, &words);
    let mut text = Dialect::Msvc.response_file_header().to_owned();
    text.push_str(line.as_str());
    assert(rsp_encodes(true, words@, line@));
    Some(text)
}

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
    metadata: (&'a Utf8PathBuf, &'a str), sources: [&'a Utf8PathBuf; 2], headers: &'a RunOutput,
) -> (result: Result<IdentityInputs<'a>, &'static str>)
    ensures
        result is Ok <==> probe.stdout@ == effective.stdout@,
        result matches Ok(key) ==> key.command == command && key.metadata == metadata
            && key.sources == sources && key.macros@ == probe.stdout@
            && key.toolchain@ == probe.stderr@ && key.headers@ == headers.stdout@,
{
    if probe.stdout != effective.stdout {
        return Err("the installed `std` module and its importer select different <version> headers or configuration");
    }
    Ok(IdentityInputs {
        command, macros: probe.stdout.as_str(), toolchain: probe.stderr.as_str(),
        metadata, sources, headers: headers.stdout.as_str(),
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
        ModuleFormat::ClangCl => Err("`import-std` is unsupported with clang-cl"),
        ModuleFormat::Msvc => Err("`cl.exe` cannot look up a file by name"),
    }
}

/// Metadata version and revision describe the schema. Entry `i` is the
/// only one named `name`, and marked as a standard module.
spec fn is_entry(metadata: Metadata, name: Seq<char>, i: int) -> bool {
    &&& metadata.version == 1 && metadata.revision == 1
    &&& 0 <= i < metadata.modules@.len()
    &&& metadata.modules@[i].is_std_library
    &&& metadata.modules@[i].logical_name@ == name
    &&& forall|j: int| 0 <= j < metadata.modules@.len()
        && #[trigger] metadata.modules@[j].logical_name@ == name ==> j == i
}

fn select<'a>(metadata: &'a Metadata, name: &str) -> (result: Result<&'a Module, &'static str>)
    ensures
        match result {
            Ok(entry) => exists|i: int| #[trigger] is_entry(*metadata, name@, i)
                && *entry == metadata.modules@[i],
            Err(_) => forall|i: int| !#[trigger] is_entry(*metadata, name@, i),
        },
{
    if metadata.version != 1 || metadata.revision != 1 {
        return Err("unsupported standard module metadata version (expected 1, revision 1)");
    }
    let mut found: Option<&Module> = None;
    for entry in iter: &metadata.modules
        invariant
            match found {
                None => forall|i: int| 0 <= i < iter.index() ==>
                    #[trigger] metadata.modules@[i].logical_name@ != name@,
                Some(m) => exists|i: int| 0 <= i < iter.index()
                    && #[trigger] metadata.modules@[i] == *m
                    && m.logical_name@ == name@ && m.is_std_library
                    && forall|j: int| 0 <= j < iter.index()
                        && #[trigger] metadata.modules@[j].logical_name@ == name@ ==> j == i,
            },
    {
        if entry.logical_name.as_str() == name {
            if found.is_some() || !entry.is_std_library {
                return Err("ambiguous or non-standard module entry");
            }
            found = Some(entry);
        }
    }
    match found {
        Some(entry) => {
            let ghost i = choose|i: int| 0 <= i < metadata.modules@.len()
                && #[trigger] metadata.modules@[i] == *entry
                && forall|j: int| 0 <= j < metadata.modules@.len()
                    && #[trigger] metadata.modules@[j].logical_name@ == name@ ==> j == i;
            assert(is_entry(*metadata, name@, i));
            Ok(entry)
        },
        None => Err("no module entry"),
    }
}

/// `text` says that the metadata in `file` gives no `name`.
spec fn refuses(text: Seq<char>, file: Utf8PathBuf, name: Seq<char>) -> bool {
    exists|reason: Seq<char>| text == #[trigger] refusal_text(file, name, reason)
}

spec fn refusal_text(file: Utf8PathBuf, name: Seq<char>, reason: Seq<char>) -> Seq<char> {
    path_text(file) + ": `"@ + name + "`: "@ + reason
}

fn refusal(metadata: &Utf8PathBuf, name: &str, reason: &str) -> (text: String)
    ensures text@ == refusal_text(*metadata, name@, reason@),
{
    let mut text = path_str(metadata).to_owned();
    text.push_str(": `");
    text.push_str(name);
    text.push_str("`: ");
    text.push_str(reason);
    text
}

/// The files of `std` and of `std.compat`, each found by `resolve` from
/// the entry of that module in the metadata, read from `file`. An error is
/// that of `resolve`, or names the first module that has no usable entry.
fn module_sources<'a, F: FnMut(&'a Module) -> Result<Utf8PathBuf, String>>(
    metadata: &'a Metadata, file: &Utf8PathBuf, resolve: F,
) -> (result: Result<(Utf8PathBuf, Utf8PathBuf), String>)
    requires forall|module: &'a Module| #[trigger] resolve.requires((module,)),
    ensures
        result matches Ok(files) ==> exists|std: int, compat: int| {
            &&& #[trigger] is_entry(*metadata, "std"@, std)
            &&& #[trigger] is_entry(*metadata, "std.compat"@, compat)
            &&& resolve.ensures((&metadata.modules@[std],), Ok(files.0))
            &&& resolve.ensures((&metadata.modules@[compat],), Ok(files.1))
        },
        result matches Err(text) ==> {
            ||| (forall|i: int| !#[trigger] is_entry(*metadata, "std"@, i)) && refuses(text@, *file, "std"@)
            ||| (exists|i: int| #[trigger] is_entry(*metadata, "std"@, i))
                && (forall|i: int| !#[trigger] is_entry(*metadata, "std.compat"@, i))
                && refuses(text@, *file, "std.compat"@)
            ||| exists|i: int| #[trigger] is_entry(*metadata, "std"@, i)
                && resolve.ensures((&metadata.modules@[i],), Err(text))
            ||| exists|i: int| #[trigger] is_entry(*metadata, "std.compat"@, i)
                && resolve.ensures((&metadata.modules@[i],), Err(text))
        },
{
    let mut resolve = resolve;
    let std = match select(metadata, "std") {
        Ok(entry) => resolve(entry)?,
        Err(reason) => return Err(refusal(file, "std", reason)),
    };
    let compat = match select(metadata, "std.compat") {
        Ok(entry) => resolve(entry)?,
        Err(reason) => return Err(refusal(file, "std.compat", reason)),
    };
    Ok((std, compat))
}

spec fn lists(metadata: StlMetadata, name: Seq<char>, path: Utf8PathBuf) -> bool {
    &&& metadata.version == 1 && metadata.revision == 0 && metadata.library@ == "microsoft/STL"@
    &&& metadata.module_sources@.contains(path) && path_text(path) == name
}

/// [`module_sources`] for Microsoft's STL.
fn stl_sources<'a, F: FnMut(&'a Utf8PathBuf) -> Result<Utf8PathBuf, String>>(
    metadata: &'a StlMetadata, file: &Utf8PathBuf, resolve: F,
) -> (result: Result<(Utf8PathBuf, Utf8PathBuf), String>)
    requires forall|path: &'a Utf8PathBuf| #[trigger] resolve.requires((path,)),
    ensures
        result matches Ok(files) ==> exists|std: &'a Utf8PathBuf, compat: &'a Utf8PathBuf| {
            &&& #[trigger] lists(*metadata, "std.ixx"@, *std)
            &&& #[trigger] lists(*metadata, "std.compat.ixx"@, *compat)
            &&& resolve.ensures((std,), Ok(files.0))
            &&& resolve.ensures((compat,), Ok(files.1))
        },
        result matches Err(text) ==> {
            ||| (forall|path: Utf8PathBuf| !#[trigger] lists(*metadata, "std.ixx"@, path))
                && refuses(text@, *file, "std.ixx"@)
            ||| (exists|path: Utf8PathBuf| #[trigger] lists(*metadata, "std.ixx"@, path))
                && (forall|path: Utf8PathBuf| !#[trigger] lists(*metadata, "std.compat.ixx"@, path))
                && refuses(text@, *file, "std.compat.ixx"@)
            ||| exists|path: &'a Utf8PathBuf| #[trigger] lists(*metadata, "std.ixx"@, *path)
                && resolve.ensures((path,), Err(text))
            ||| exists|path: &'a Utf8PathBuf| #[trigger] lists(*metadata, "std.compat.ixx"@, *path)
                && resolve.ensures((path,), Err(text))
        },
{
    let mut resolve = resolve;
    let std = match select_stl(metadata, "std.ixx") {
        Ok(path) => {
            assert(lists(*metadata, "std.ixx"@, *path));
            resolve(path)?
        },
        Err(reason) => return Err(refusal(file, "std.ixx", reason)),
    };
    let compat = match select_stl(metadata, "std.compat.ixx") {
        Ok(path) => {
            assert(lists(*metadata, "std.compat.ixx"@, *path));
            resolve(path)?
        },
        Err(reason) => return Err(refusal(file, "std.compat.ixx", reason)),
    };
    Ok((std, compat))
}

/// `files` are the sources of `std` and of `std.compat`.
fn provider_of(
    identity: Checksum, files: (Utf8PathBuf, Utf8PathBuf), system_include_dirs: Vec<Utf8PathBuf>,
) -> (provider: StdModule)
    ensures
        provider == (StdModule {
            identity, source: files.0, compat_source: files.1, system_include_dirs,
        }),
{
    StdModule { identity, source: files.0, compat_source: files.1, system_include_dirs }
}

/// The metadata names the source file of each module after it.
fn select_stl<'a>(metadata: &'a StlMetadata, name: &str) -> (result: Result<&'a Utf8PathBuf, &'static str>)
    ensures
        result is Ok <==> metadata.version == 1 && metadata.revision == 0
            && metadata.library@ == "microsoft/STL"@
            && exists|i: int| 0 <= i < metadata.module_sources@.len()
                && path_text(#[trigger] metadata.module_sources@[i]) == name@,
        result matches Ok(path) ==> path_text(*path) == name@
            && metadata.module_sources@.contains(*path),
{
    if metadata.version != 1 || metadata.revision != 0 || metadata.library.as_str() != "microsoft/STL" {
        return Err("unsupported standard module metadata (expected version 1, revision 0 of microsoft/STL)");
    }
    for path in iter: &metadata.module_sources
        invariant
            metadata.version == 1 && metadata.revision == 0,
            metadata.library@ == "microsoft/STL"@,
            forall|i: int| 0 <= i < iter.index() ==>
                path_text(#[trigger] metadata.module_sources@[i]) != name@,
    {
        assert(metadata.module_sources@[iter.index()] == *path);
        if path_str(path) == name {
            return Ok(path);
        }
    }
    Err("no such module source")
}

/// Each compiler takes the library of its own release: libc++ from 18,
/// libstdc++ from 15, the first to install the module. Microsoft's STL
/// itself refuses a `cl.exe` that is too old for it.
spec fn own_library(format: ModuleFormat, headers: Headers) -> bool {
    match format {
        ModuleFormat::Clang => headers.clang.0 >= 18
            && headers.libcxx / 10000 == headers.clang.0 && headers.libstdcxx == 0,
        ModuleFormat::Gcc => headers.gcc >= 15
            && headers.libstdcxx == headers.gcc && headers.libcxx == 0,
        ModuleFormat::Msvc => headers.stl > 0,
        ModuleFormat::ClangCl => false,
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
        ModuleFormat::Msvc => headers.stl > 0,
        ModuleFormat::ClangCl => false,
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
            &&& format is Msvc ==> headers.stl_module > 0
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
        return Err("`import-std` needs C++20 or later with flags matching the target's language mode");
    }
    let selected = matching_library(format, headers);
    if matches!(format, ModuleFormat::Gcc) {
        return if selected { Ok(()) } else {
            Err("`import-std` needs GCC 15 or later and the libstdc++ headers of the same release. Check the flags that select headers")
        };
    }
    if matches!(format, ModuleFormat::Msvc) {
        return if selected && headers.stl_module > 0 { Ok(()) } else {
            Err("`import-std` needs Microsoft's STL of Visual Studio 2022 17.8 or later. Check the flags that select headers")
        };
    }
    // The 18.1.2 minimum applies to Clang. libc++ 18 reports 180100
    // even when shipped with later Clang 18 patch releases.
    let (major, minor, patch) = headers.clang;
    if !selected || (major == 18 && (minor < 1 || (minor == 1 && patch < 2))) {
        return Err("`import-std` needs LLVM Clang 18.1.2 or later and matching libc++ headers. Check `-stdlib=libc++` and the sysroot");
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
                        compat,
                    ],
                ) => {
                    format!("std: {source} value.h\nstd: {compat}")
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
    fn an_option_after_a_line_break_stays_out_of_the_response_file() {
        let text = |args: &[&str]| response_text(args);
        let plain = "\u{feff}/E \"/DA=b c\" d.cpp";
        assert_eq!(text(&["/E", "/DA=b c", "d.cpp"]).as_deref(), Some(plain));
        for arg in ["/DA=1\n/Fob", "/DA=1\r/Fob", "/DA=1\u{b}/Fob", "@flags.rsp"] {
            assert_eq!(text(&["/E", arg]), None, "{arg:?}");
        }
    }

    /// `cl.exe` with the STL headers in `include`.
    struct Cl<'a> {
        include: &'a Utf8Path,
        values: &'a str,
        text: &'a str,
    }

    impl ToolRunner for Cl<'_> {
        fn run(&self, path: &Path, args: &[&str]) -> Result<RunOutput, RunError> {
            assert_eq!(path, Path::new("cl"));
            let stdout = match args {
                ["/std:c++20", "/E", source] => {
                    let header = self.include.join("version");
                    let header = header.as_str().replace('\\', r"\\");
                    format!(
                        "#line 1 \"{source}\"\n#line 1 \"{header}\"\n{}",
                        self.values
                    )
                }
                ["/std:c++20", "-w", "/EP", "/TP", source, compat] => {
                    assert!(source.ends_with("std.ixx") && !source.starts_with(r"\\?\"));
                    assert!(compat.ends_with("std.compat.ixx"));
                    self.text.to_owned()
                }
                _ => panic!("unexpected probe: {args:?}"),
            };
            Ok(RunOutput {
                status: 0,
                stdout,
                stderr: String::new(),
            })
        }
    }

    #[test]
    fn the_stl_module_is_installed_beside_the_selected_headers() {
        const VALUES: &str = "cabin_mode 202002L\ncabin_library 145\ncabin_module 202207L\n";
        let tmp = TempDir::new().unwrap();
        let root = canonical(Utf8Path::from_path(tmp.path()).unwrap()).unwrap();
        let include = root.join("include");
        tmp.child("include").create_dir_all().unwrap();
        let argv = ["cl".to_owned(), "/std:c++20".to_owned()];
        let find = |values: &str, text: &str| {
            let cl = Cl {
                include: &include,
                values,
                text,
            };
            let standard = LanguageStandard::Cxx(CxxStandard::Cxx20);
            discover_stl(standard, &argv, &root, &cl)
        };
        let json = r#"{"version": 1, "revision": 0, "library": "microsoft/STL",
            "module-sources": ["std.compat.ixx", "std.ixx"]}"#;
        assert!(
            find(VALUES, "")
                .unwrap_err()
                .contains("without its module sources")
        );
        let metadata = tmp.child("modules/modules.json");
        metadata.write_str(json).unwrap();
        tmp.child("modules/std.ixx").touch().unwrap();
        tmp.child("modules/std.compat.ixx").touch().unwrap();
        let found = find(VALUES, "one").unwrap();
        assert_eq!(found.source, root.join("modules/std.ixx"));
        assert_eq!(found.compat_source, root.join("modules/std.compat.ixx"));
        assert_eq!(found.identity, find(VALUES, "one").unwrap().identity);
        // Ninja does not see a changed header of the STL.
        assert_ne!(found.identity, find(VALUES, "two").unwrap().identity);
        for (old, new) in [
            ("cabin_mode 202002L", "cabin_mode 202400L"),
            ("cabin_library 145", "cabin_library _MSVC_STL_VERSION"),
            ("cabin_module 202207L", "cabin_module __cpp_lib_modules"),
        ] {
            assert!(find(&VALUES.replace(old, new), "one").is_err(), "{new}");
        }
        let unsupported = "`std.ixx`: unsupported standard module metadata (expected version 1, revision 0 of microsoft/STL)";
        for (old, new, reason) in [
            ("microsoft/STL", "other", unsupported),
            ("\"revision\": 0", "\"revision\": 1", unsupported),
            (
                "\"std.ixx\"",
                "\"other.ixx\"",
                "`std.ixx`: no such module source",
            ),
            (
                "\"std.compat.ixx\"",
                "\"other.ixx\"",
                "`std.compat.ixx`: no such module source",
            ),
        ] {
            metadata.write_str(&json.replace(old, new)).unwrap();
            let error = find(VALUES, "one").unwrap_err();
            assert!(error.ends_with(&format!(": {reason}")), "{error}");
        }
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

    const METADATA: &str = r#"{
        "version": 1, "revision": 1,
        "modules": [{
            "logical-name": "std", "is-std-library": true,
            "source-path": "../../share/libc++/v1/std.cppm",
            "local-arguments": {"system-include-directories": ["../../share/libc++/v1"]}
        }, {
            "logical-name": "std.compat", "is-std-library": true,
            "source-path": "../../share/libc++/v1/std.compat.cppm",
            "local-arguments": {"system-include-directories": ["../../share/libc++/v1"]}
        }]
    }"#;

    #[test]
    fn metadata_is_located_by_the_driver_and_paths_are_relative_to_it() {
        let tmp = TempDir::new().unwrap();
        let root = canonical(Utf8Path::from_path(tmp.path()).unwrap()).unwrap();
        // By component: a message prints it as the system spells it.
        let file = root.join("lib").join("c++").join("libc++.modules.json");
        let source = root.join("share/libc++/v1/std.cppm");
        let json = METADATA;
        let write = |json: &str| tmp.child(&file).write_str(json).unwrap();
        write(json);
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
        let compat = source.with_file_name("std.compat.cppm");
        assert!(native(&driver).unwrap_err().contains("std.compat.cppm"));
        tmp.child(&compat).touch().unwrap();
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
        assert_eq!((&found.source, &found.compat_source), (&source, &compat));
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
        write(&json.replace("v1/std.cppm", "v1/./std.cppm"));
        let changed = native(&driver).unwrap();
        assert_eq!(found.source, changed.source);
        assert_ne!(found.identity, changed.identity);
        write(&json.replace("v1\"", "missing\""));
        assert!(native(&driver).unwrap_err().contains("missing"));
        write(&json.replace("system-include-directories", "other"));
        assert!(native(&driver).is_err());
        write(&json.replace("\"revision\": 1", "\"revision\": 2"));
        assert_eq!(
            native(&driver).unwrap_err(),
            format!(
                "{file}: `std`: unsupported standard module metadata version (expected 1, revision 1)"
            )
        );
        write(&json.replace("\"std.compat\"", "\"other\""));
        assert_eq!(
            native(&driver).unwrap_err(),
            format!("{file}: `std.compat`: no module entry")
        );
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
        assert!(select(&metadata, "std").is_err());
        metadata.modules.push(entry("std"));
        for name in ["std", "std.compat"] {
            let module = select(&metadata, name).unwrap();
            assert_eq!(module.source_path, format!("{name}.cppm"));
        }
        metadata.modules.push(entry("std"));
        assert!(select(&metadata, "std").is_err());
        metadata.modules.pop();
        metadata.modules[1].is_std_library = false;
        assert!(select(&metadata, "std").is_err());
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
