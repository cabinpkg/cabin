//! Compiler / tool detection on top of a [`ResolvedToolchain`].
//!
//! Detection runs three short-lived subprocesses in the worst
//! case (`cxx --version`, `cc --version`, `ar --version`) side by
//! side, captures their output, and hands it to the pure parsers in
//! `cabin_core::compiler`.  The result is a typed
//! [`ToolchainDetectionReport`] that downstream crates consume
//! without re-running anything.
//!
//! No network access.  No probe compilations in this step.  The
//! [`ToolRunner`] trait makes the subprocess layer injectable so
//! tests can exercise every code path without touching the
//! filesystem or PATH.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use cabin_core::{
    ArchiverCapabilities, ArchiverIdentity, CompilerCapabilities, CompilerIdentity, ResolvedTool,
    ResolvedToolchain, ToolDetection, ToolKind, ToolchainDetectionReport, derive_ar_capabilities,
    derive_cxx_capabilities, parse_ar_version_output, parse_cxx_version_output,
};
use shared_child::SharedChild;
use thiserror::Error;

use crate::path_search::{clang_cl_suffix, split_exe};

/// Run a tool with `args` and capture its merged output.
///
/// The trait abstracts over `std::process::Command` so the unit
/// tests in this module can drive every detection branch without
/// real binaries on PATH.  The default production runner is
/// [`ProcessRunner`].  Detection runs several tools at once, so a
/// runner is shared between threads.
pub trait ToolRunner: Sync {
    /// Spawn `path` with `args` and capture its stdout/stderr.
    /// The runner must not hang on hostile binaries: a deadline
    /// or fast subprocess form is the implementation's
    /// responsibility.
    ///
    /// # Errors
    /// Returns [`RunError`]: `Spawn` if `path` cannot be launched,
    /// `Read` if capturing the child's output fails, and `Timeout`
    /// if the runner's deadline elapses before the process exits.
    fn run(&self, path: &Path, args: &[&str]) -> Result<RunOutput, RunError>;
}

/// Captured output of one [`ToolRunner::run`] invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
#[vstd::prelude::verus_verify]
pub struct RunOutput {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

impl RunOutput {
    /// Combined `stdout + stderr` string used by the parsers.
    /// Some tools print version info on stderr (MSVC `cl.exe`
    /// prints its banner there); concatenating both lets us
    /// recognize them without per-tool branching.
    pub fn combined(&self) -> String {
        let mut s = self.stdout.clone();
        if !self.stderr.is_empty() {
            if !s.is_empty() && !s.ends_with('\n') {
                s.push('\n');
            }
            s.push_str(&self.stderr);
        }
        s
    }
}

/// Errors produced by [`ToolRunner::run`].
#[derive(Debug, Error)]
pub enum RunError {
    #[error("failed to spawn {path}", path = path.display())]
    Spawn {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to read output from {path}", path = path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(
        "timed out after {seconds:.1}s running {path}",
        path = path.display(),
        seconds = timeout.as_secs_f64()
    )]
    Timeout { path: PathBuf, timeout: Duration },
}

/// Production [`ToolRunner`] backed by `std::process::Command`.
#[derive(Debug, Default, Clone, Copy)]
pub struct ProcessRunner;

impl ProcessRunner {
    /// Deadline for one tool run, version probe and probe step alike,
    /// there to stop a tool that never exits.  Under an `SDKROOT` its
    /// lookup cache has not seen, an `xcrun` shim such as `/usr/bin/c++`
    /// runs `xcodebuild` twice before the tool, and `--version` took up
    /// to 12.5 s on a loaded Mac.
    pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
}

impl ToolRunner for ProcessRunner {
    fn run(&self, path: &Path, args: &[&str]) -> Result<RunOutput, RunError> {
        run_process_with_timeout(path, args, Self::DEFAULT_TIMEOUT)
    }
}

fn run_process_with_timeout(
    path: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<RunOutput, RunError> {
    let mut command = Command::new(path);
    command.args(args);
    run_command_with_timeout(command, path, timeout)
}

/// Run `command`, whose program is `path`, and capture its output.
pub(crate) fn run_command_with_timeout(
    command: Command,
    path: &Path,
    timeout: Duration,
) -> Result<RunOutput, RunError> {
    // A probe must never wait for user input.
    run_command_with_stdin(command, path, timeout, Stdio::null())
}

pub(crate) fn run_command_with_stdin(
    mut command: Command,
    path: &Path,
    timeout: Duration,
    stdin: Stdio,
) -> Result<RunOutput, RunError> {
    let child = SharedChild::spawn(
        command
            // The registry credentials are Cabin's input, not the probed
            // tool's: scrub them so a custom compiler / archiver / wrapper
            // binary can never read them from its environment.
            .env_remove(cabin_env::CABIN_REGISTRY_TOKEN)
            .env_remove(cabin_env::ACTIONS_ID_TOKEN_REQUEST_TOKEN)
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )
    .map_err(|source| RunError::Spawn {
        path: path.to_path_buf(),
        source,
    })?;

    let stdout = child.take_stdout().expect("stdout pipe requested");
    let stderr = child.take_stderr().expect("stderr pipe requested");
    let stdout_reader = thread::spawn(move || read_pipe(stdout));
    // The stderr reader also waits for the exit, so the deadline needs
    // no polling and no third thread, and the child can still be
    // killed meanwhile.
    let child = Arc::new(child);
    let (finished, finish) = mpsc::channel();
    thread::spawn({
        let child = Arc::clone(&child);
        move || {
            let stderr = read_pipe(stderr);
            let _ = finished.send((stderr, child.wait()));
        }
    });
    let (stderr, status) = match finish.recv_timeout(timeout) {
        Ok(finished) => finished,
        // The deadline is for the exit: a process the tool left behind
        // may hold stderr open longer, and its output is waited for.
        Err(_) if matches!(child.try_wait(), Ok(Some(_))) => {
            finish.recv().expect("the stderr reader always reports")
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(RunError::Timeout {
                path: path.to_path_buf(),
                timeout,
            });
        }
    };
    let read = |source| RunError::Read {
        path: path.to_path_buf(),
        source,
    };
    let status = status.map_err(read)?;
    let stderr = stderr.map_err(read)?;
    let stdout = stdout_reader
        .join()
        .map_err(|_| read(std::io::Error::other("output reader thread panicked")))?
        .map_err(read)?;
    Ok(RunOutput {
        status: status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy_owned(stdout),
        stderr: String::from_utf8_lossy_owned(stderr),
    })
}

fn read_pipe(mut pipe: impl Read) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    pipe.read_to_end(&mut out)?;
    Ok(out)
}

/// Errors produced by [`detect_toolchain`].
#[derive(Debug, Error)]
pub enum DetectionError {
    #[error(
        "failed to run {label} `{spec}` for version detection",
        label = kind.human_label(),
    )]
    SubprocessFailed {
        kind: ToolKind,
        spec: String,
        #[source]
        source: RunError,
    },
}

/// Detect identity and capabilities for every tool in `toolchain`.
///
/// `runner` is responsible for spawning each tool.  Production
/// callers pass [`ProcessRunner`]; tests inject a fake.  The
/// returned [`ToolchainDetectionReport`] is consumed by the build
/// planner (which validates that the resolved compiler / archiver
/// can run the commands the planner emits) and by the
/// `cabin metadata` view.
///
/// # Errors
/// Returns [`DetectionError::SubprocessFailed`] when `runner` fails
/// to spawn or capture output from a tool's `--version` probe; the
/// underlying [`RunError`] is propagated as its source.  A non-zero
/// exit status is not an error: the captured output is still
/// classified.
#[tracing::instrument(level = "info", skip_all)]
pub fn detect_toolchain(
    toolchain: &ResolvedToolchain,
    runner: &dyn ToolRunner,
) -> Result<ToolchainDetectionReport, DetectionError> {
    // A probe mostly waits for the tool to load (an `xcrun` shim
    // finds and starts the real tool first), so the probes run side
    // by side.  The trace capture is scoped to this thread, so each
    // helper is handed its dispatcher.
    let dispatch = tracing::dispatcher::get_default(Clone::clone);
    thread::scope(|scope| {
        let cc = toolchain.cc.as_ref().map(|tool| {
            scope
                .spawn(|| tracing::dispatcher::with_default(&dispatch, || detect_cxx(tool, runner)))
        });
        let ar = scope.spawn(|| {
            tracing::dispatcher::with_default(&dispatch, || detect_ar(&toolchain.ar, runner))
        });
        let cxx = toolchain.cxx.as_ref().map(|tool| detect_cxx(tool, runner));
        Ok(ToolchainDetectionReport {
            cxx: cxx.transpose()?,
            cc: cc.map(join).transpose()?,
            ar: join(ar)?,
        })
    })
}

pub(crate) fn join<T>(thread: thread::ScopedJoinHandle<'_, T>) -> T {
    thread
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// Both streams of `tool --version`, whatever it exits with.
fn version_output(tool: &ResolvedTool, runner: &dyn ToolRunner) -> Result<String, DetectionError> {
    let output = runner
        .run(tool.path().as_std_path(), &["--version"])
        .map_err(|source| DetectionError::SubprocessFailed {
            kind: tool.kind,
            spec: tool.spec.display(),
            source,
        })?;
    Ok(output.combined())
}

#[tracing::instrument(name = "version_probe", level = "debug", skip_all, fields(tool = tool.kind.as_key()))]
fn detect_cxx(
    tool: &ResolvedTool,
    runner: &dyn ToolRunner,
) -> Result<ToolDetection<CompilerIdentity, CompilerCapabilities>, DetectionError> {
    let combined = version_output(tool, runner)?;
    // Parse the captured banner regardless of exit status: MSVC
    // `cl.exe` prints its `Microsoft (R) ... Compiler Version ...`
    // banner to stderr, then fails for want of a source file
    // (`D8003`).  An unrecognizable banner is `Unknown` either way.
    let mut identity = parse_cxx_version_output(&combined);
    // `clang-cl` prints a `clang version …` banner, so the banner
    // parser classifies it as plain Clang.  Reclassify it by the
    // invoked name: it is Clang under the hood but speaks the MSVC
    // command line, so it must drive the MSVC dialect, not GNU.
    if identity.kind == cabin_core::CompilerKind::Clang && invoked_as_clang_cl(tool) {
        identity.kind = cabin_core::CompilerKind::ClangCl;
    }
    let capabilities = derive_cxx_capabilities(&identity);
    Ok(ToolDetection {
        path: tool.path.clone(),
        identity,
        capabilities,
    })
}

#[tracing::instrument(name = "version_probe", level = "debug", skip_all, fields(tool = tool.kind.as_key()))]
fn detect_ar(
    tool: &ResolvedTool,
    runner: &dyn ToolRunner,
) -> Result<ToolDetection<ArchiverIdentity, ArchiverCapabilities>, DetectionError> {
    let combined = version_output(tool, runner)?;
    // BSD `ar` (Apple's included) and `llvm-lib` do not implement
    // `--version`, so identity-by-output is unreliable for
    // archivers.  When parsing yields `Unknown`, fall back to the
    // conservative name-based `classify_ar_by_basename`.
    let mut identity = parse_ar_version_output(&combined);
    if matches!(identity.kind, cabin_core::ArchiverKind::Unknown)
        && let Some(by_name) = classify_ar_by_basename(tool)
    {
        identity.kind = by_name;
    }
    let capabilities = derive_ar_capabilities(&identity);
    Ok(ToolDetection {
        path: tool.path.clone(),
        identity,
        capabilities,
    })
}

/// Whether the resolved C/C++ compiler was invoked as `clang-cl`
/// (LLVM's `cl.exe`-compatible driver).  Its `--version` banner is
/// indistinguishable from plain Clang's, so the dialect-deciding
/// signal is the invoked name.  The version-suffixed driver names LLVM
/// ships (`clang-cl-17`, `clang-cl-18`, …) are accepted too, mirroring
/// the `llvm-ar-` handling in [`classify_ar_by_basename`].
fn invoked_as_clang_cl(tool: &ResolvedTool) -> bool {
    let basename = tool.path.file_name().unwrap_or("").to_ascii_lowercase();
    clang_cl_suffix(split_exe(&basename).0).is_some()
}

/// Conservative basename-based classification used as a fallback
/// for archivers that do not implement `--version`.  Recognizes
/// only the `lib` / `llvm-lib`, `llvm-ar`, and `ar` families.
/// Anything else stays [`cabin_core::ArchiverKind::Unknown`].
fn classify_ar_by_basename(tool: &ResolvedTool) -> Option<cabin_core::ArchiverKind> {
    let basename = tool.path.file_name().unwrap_or("").to_ascii_lowercase();
    let stem = split_exe(&basename).0;
    // `lib.exe` (MSVC) and `llvm-lib` (LLVM) both archive with `/OUT:`
    // syntax, so both are the `Lib` dialect. `llvm-lib` does not implement
    // `--version` - it prints `ignoring unknown argument: --version` and
    // exits 0, so the banner parser yields `Unknown` and this fallback is
    // what classifies it.
    if stem == "lib" || stem == "llvm-lib" || stem.starts_with("llvm-lib-") {
        return Some(cabin_core::ArchiverKind::Lib);
    }
    if stem == "llvm-ar" || stem.starts_with("llvm-ar-") {
        return Some(cabin_core::ArchiverKind::LlvmAr);
    }
    if stem == "ar" || stem.starts_with("ar-") {
        return Some(cabin_core::ArchiverKind::Ar);
    }
    None
}

pub(crate) fn first_non_empty_line(s: &str) -> String {
    s.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_owned()
}

/// Shared test fixtures for the `detect` / `wrapper` tool runners.
#[cfg(test)]
pub(crate) mod test_support {
    use super::{RunError, RunOutput, ToolRunner};
    use cabin_core::{
        ArchiverCapabilities, ArchiverIdentity, ArchiverKind, ToolDetection, derive_ar_capabilities,
    };
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    /// A detected `ar` at `path`, for reports whose archiver does not matter.
    pub(crate) fn ar_at(path: &str) -> ToolDetection<ArchiverIdentity, ArchiverCapabilities> {
        let identity = ArchiverIdentity {
            kind: ArchiverKind::Ar,
            version: None,
            raw_version_line: String::new(),
        };
        ToolDetection {
            path: path.into(),
            capabilities: derive_ar_capabilities(&identity),
            identity,
        }
    }

    /// In-memory `ToolRunner`: maps `(absolute path, args)` to a
    /// fixed `RunOutput`.  Anything not in the map returns a spawn
    /// error so the test surfaces the missing fixture instead of
    /// silently picking up a real binary on PATH.
    pub(crate) struct FakeRunner {
        outputs: HashMap<(PathBuf, Vec<String>), RunOutput>,
    }

    impl FakeRunner {
        pub(crate) fn new() -> Self {
            Self {
                outputs: HashMap::new(),
            }
        }

        pub(crate) fn with(
            mut self,
            path: impl Into<PathBuf>,
            args: &[&str],
            stdout: &str,
            stderr: &str,
            status: i32,
        ) -> Self {
            let key = (
                path.into(),
                args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(),
            );
            self.outputs.insert(
                key,
                RunOutput {
                    status,
                    stdout: stdout.to_owned(),
                    stderr: stderr.to_owned(),
                },
            );
            self
        }
    }

    impl ToolRunner for FakeRunner {
        fn run(&self, path: &Path, args: &[&str]) -> Result<RunOutput, RunError> {
            let key = (
                path.to_path_buf(),
                args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(),
            );
            self.outputs
                .get(&key)
                .cloned()
                .ok_or_else(|| RunError::Spawn {
                    path: path.to_path_buf(),
                    source: std::io::Error::new(std::io::ErrorKind::NotFound, "fake-runner-miss"),
                })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::FakeRunner;
    use super::*;
    use cabin_core::{
        ArchiverKind, CompilerKind, ResolvedTool, ResolvedToolchain, ToolKind, ToolSource, ToolSpec,
    };
    use std::assert_matches;
    use std::time::Duration;

    use camino::Utf8PathBuf;

    fn tool(kind: ToolKind, path: &str, spec: &str) -> ResolvedTool {
        ResolvedTool {
            kind,
            path: Utf8PathBuf::from(path),
            spec: ToolSpec::Name(spec.into()),
            source: ToolSource::Default,
        }
    }

    fn toolchain_with(cxx: ResolvedTool, ar: ResolvedTool) -> ResolvedToolchain {
        ResolvedToolchain {
            cxx: Some(cxx),
            ar,
            cc: None,
        }
    }

    #[test]
    fn detects_clang_and_gnu_ar() {
        let cxx = tool(ToolKind::CxxCompiler, "/bin/clang++", "clang++");
        let ar = tool(ToolKind::Archiver, "/bin/ar", "ar");
        let runner = FakeRunner::new()
            .with(
                "/bin/clang++",
                &["--version"],
                "clang version 17.0.6\nTarget: x86_64-unknown-linux-gnu\n",
                "",
                0,
            )
            .with(
                "/bin/ar",
                &["--version"],
                "GNU ar (GNU Binutils for Debian) 2.40\n",
                "",
                0,
            );
        let report = detect_toolchain(&toolchain_with(cxx, ar), &runner).unwrap();
        assert_eq!(
            report.cxx.as_ref().unwrap().identity.kind,
            CompilerKind::Clang
        );
        assert!(
            report
                .cxx
                .as_ref()
                .unwrap()
                .capabilities
                .gcc_style_flags
                .supported
        );
        assert_eq!(report.ar.identity.kind, ArchiverKind::Ar);
        assert!(report.ar.capabilities.ar_crs.supported);
    }

    #[test]
    fn reclassifies_clang_cl_by_name_to_msvc_dialect() {
        // `clang-cl --version` prints a `clang version` banner, so the
        // banner parser sees plain Clang; the invoked name is what
        // makes it the MSVC-dialect `ClangCl`.  Paired with `lib.exe`
        // it is a coherent MSVC toolchain.
        let cxx = tool(ToolKind::CxxCompiler, "/llvm/bin/clang-cl.exe", "clang-cl");
        let ar = tool(ToolKind::Archiver, "/llvm/bin/lib.exe", "lib");
        let runner = FakeRunner::new()
            .with(
                "/llvm/bin/clang-cl.exe",
                &["--version"],
                "clang version 17.0.6\nTarget: x86_64-pc-windows-msvc\n",
                "",
                0,
            )
            .with(
                "/llvm/bin/lib.exe",
                &["--version"],
                "Microsoft (R) Library Manager Version 14.39.33523.0\n",
                "",
                0,
            );
        let report = detect_toolchain(&toolchain_with(cxx, ar), &runner).unwrap();
        assert_eq!(
            report.cxx.as_ref().unwrap().identity.kind,
            CompilerKind::ClangCl
        );
        assert!(
            report
                .cxx
                .as_ref()
                .unwrap()
                .capabilities
                .msvc_style_flags
                .supported
        );
        assert!(
            !report
                .cxx
                .as_ref()
                .unwrap()
                .capabilities
                .gcc_style_flags
                .supported
        );
        assert!(
            cabin_core::cxx_standard_capability(
                &report.cxx.as_ref().unwrap().identity,
                cabin_core::CxxStandard::Cxx17
            )
            .supported
        );
        assert_eq!(report.ar.identity.kind, ArchiverKind::Lib);
    }

    #[test]
    fn version_suffixed_clang_cl_is_still_msvc_dialect() {
        // LLVM ships version-suffixed driver names (`clang-cl-18`); the
        // `clang version` banner is identical to plain Clang's, so the
        // suffixed name must still classify as the MSVC-dialect `ClangCl`
        // - otherwise the build would pick the GNU dialect and reject the
        //   paired `lib` archiver.
        let cxx = tool(ToolKind::CxxCompiler, "/usr/bin/clang-cl-18", "clang-cl-18");
        let ar = tool(ToolKind::Archiver, "/usr/bin/llvm-lib", "llvm-lib");
        let runner = FakeRunner::new()
            .with(
                "/usr/bin/clang-cl-18",
                &["--version"],
                "clang version 18.1.8\nTarget: x86_64-pc-windows-msvc\n",
                "",
                0,
            )
            .with(
                "/usr/bin/llvm-lib",
                &["--version"],
                "ignoring unknown argument: --version\n",
                "",
                0,
            );
        let report = detect_toolchain(&toolchain_with(cxx, ar), &runner).unwrap();
        assert_eq!(
            report.cxx.as_ref().unwrap().identity.kind,
            CompilerKind::ClangCl
        );
        assert!(
            report
                .cxx
                .as_ref()
                .unwrap()
                .capabilities
                .msvc_style_flags
                .supported
        );
    }

    #[test]
    fn llvm_lib_falls_back_to_lib_dialect_by_name() {
        // `llvm-lib` does not implement `--version`: it prints
        // `ignoring unknown argument: --version` and exits 0, so the
        // banner parser yields `Unknown` and the basename fallback must
        // classify it as the `/OUT:`-syntax `Lib` family - not `LlvmAr` -
        // so a `clang-cl` + `llvm-lib` LLVM install is a coherent MSVC
        // toolchain rather than a rejected GNU/MSVC mix.
        let cxx = tool(ToolKind::CxxCompiler, "/llvm/bin/clang-cl", "clang-cl");
        let ar = tool(ToolKind::Archiver, "/llvm/bin/llvm-lib", "llvm-lib");
        let runner = FakeRunner::new()
            .with(
                "/llvm/bin/clang-cl",
                &["--version"],
                "clang version 18.1.8\n",
                "",
                0,
            )
            .with(
                "/llvm/bin/llvm-lib",
                &["--version"],
                "ignoring unknown argument: --version\nwarning: no input files\n",
                "",
                0,
            );
        let report = detect_toolchain(&toolchain_with(cxx, ar), &runner).unwrap();
        assert_eq!(report.ar.identity.kind, ArchiverKind::Lib);
        // `Lib` archives with `/OUT:`, not `ar crs`.
        assert!(!report.ar.capabilities.ar_crs.supported);
        // Distributions version it beside `clang-cl-18`.
        let versioned = tool(ToolKind::Archiver, "/usr/bin/llvm-lib-18", "llvm-lib-18");
        assert_eq!(classify_ar_by_basename(&versioned), Some(ArchiverKind::Lib));
    }

    #[test]
    fn detects_apple_clang_and_falls_back_to_ar_by_name() {
        // BSD `ar` (notably Apple's) does not accept `--version`
        // and prints usage to stderr.  The basename-based fallback
        // recognizes it as an `ar`-family archiver so that
        // building on macOS without GNU binutils still works.
        let cxx = tool(ToolKind::CxxCompiler, "/usr/bin/c++", "c++");
        let ar = tool(ToolKind::Archiver, "/usr/bin/ar", "ar");
        let runner = FakeRunner::new()
            .with(
                "/usr/bin/c++",
                &["--version"],
                "Apple clang version 14.0.3 (clang-1403.0.22.14.1)\nTarget: arm64-apple-darwin22.5.0\n",
                "",
                0,
            )
            .with(
                "/usr/bin/ar",
                &["--version"],
                "",
                "usage: ar [-cdmpqrstx] [...]\n",
                1,
            );
        let report = detect_toolchain(&toolchain_with(cxx, ar), &runner).unwrap();
        assert_eq!(
            report.cxx.as_ref().unwrap().identity.kind,
            CompilerKind::AppleClang
        );
        // Name-based fallback classifies BSD `ar` as the GNU/BSD
        // family for capability purposes.
        assert_eq!(report.ar.identity.kind, ArchiverKind::Ar);
        assert!(report.ar.capabilities.ar_crs.supported);
    }

    #[test]
    fn unknown_archiver_with_non_ar_basename_stays_unknown() {
        // Basename-based fallback is intentionally narrow:
        // `funky-archiver` does not match `ar` / `llvm-ar` /
        // `lib`, so it remains `Unknown`.
        let cxx = tool(ToolKind::CxxCompiler, "/bin/clang++", "clang++");
        let ar = tool(ToolKind::Archiver, "/bin/funky-archiver", "funky-archiver");
        let runner = FakeRunner::new()
            .with(
                "/bin/clang++",
                &["--version"],
                "clang version 17.0.6\n",
                "",
                0,
            )
            .with(
                "/bin/funky-archiver",
                &["--version"],
                "weird banner\n",
                "",
                0,
            );
        let report = detect_toolchain(&toolchain_with(cxx, ar), &runner).unwrap();
        assert_eq!(report.ar.identity.kind, ArchiverKind::Unknown);
        assert!(!report.ar.capabilities.ar_crs.supported);
    }

    #[test]
    fn nonzero_compiler_exit_yields_unknown() {
        let cxx = tool(ToolKind::CxxCompiler, "/bin/funky-cxx", "funky-cxx");
        let ar = tool(ToolKind::Archiver, "/bin/ar", "ar");
        let banner = "boom ".repeat(100);
        let runner = FakeRunner::new()
            .with("/bin/funky-cxx", &["--version"], "", &banner, 1)
            .with("/bin/ar", &["--version"], "GNU ar 2.40\n", "", 0);
        let report = detect_toolchain(&toolchain_with(cxx, ar), &runner).unwrap();
        assert_eq!(
            report.cxx.as_ref().unwrap().identity.kind,
            CompilerKind::Unknown
        );
        assert!(
            !report
                .cxx
                .as_ref()
                .unwrap()
                .capabilities
                .gcc_style_flags
                .supported
        );
        // The reported line is kept, and bounded like every banner's.
        assert_eq!(
            report.cxx.as_ref().unwrap().identity.raw_version_line,
            banner[..256]
        );
    }

    #[test]
    fn detects_msvc_compiler() {
        let cxx = tool(ToolKind::CxxCompiler, "/bin/cl", "cl");
        let ar = tool(ToolKind::Archiver, "/bin/lib", "lib");
        let runner = FakeRunner::new()
            .with(
                "/bin/cl",
                &["--version"],
                "Microsoft (R) C/C++ Optimizing Compiler Version 19.39.0 for x64\n",
                "",
                0,
            )
            .with(
                "/bin/lib",
                &["--version"],
                "Microsoft (R) Library Manager Version 14.39.0\n",
                "",
                0,
            );
        let report = detect_toolchain(&toolchain_with(cxx, ar), &runner).unwrap();
        assert_eq!(
            report.cxx.as_ref().unwrap().identity.kind,
            CompilerKind::Msvc
        );
        assert!(
            !report
                .cxx
                .as_ref()
                .unwrap()
                .capabilities
                .gcc_style_flags
                .supported
        );
        assert_eq!(report.ar.identity.kind, ArchiverKind::Lib);
        assert!(!report.ar.capabilities.ar_crs.supported);
    }

    #[test]
    fn detects_msvc_compiler_despite_nonzero_exit_on_version() {
        // Real `cl.exe` does not implement `--version`: it always
        // prints its banner to *stderr*, then exits non-zero for want
        // of a source file (`D8003`).  Detection must
        // still identify it as MSVC from the banner - otherwise the
        // dialect falls back to GCC-style and the build is rejected.
        let cxx = tool(ToolKind::CxxCompiler, "/bin/cl", "cl");
        let ar = tool(ToolKind::Archiver, "/bin/lib", "lib");
        let runner = FakeRunner::new()
            .with(
                "/bin/cl",
                &["--version"],
                "",
                r"Microsoft (R) C/C++ Optimizing Compiler Version 19.44.35211 for x64
Copyright (C) Microsoft Corporation.  All rights reserved.

cl : Command line error D8003 : missing source filename
",
                2,
            )
            .with(
                "/bin/lib",
                &["--version"],
                "",
                "Microsoft (R) Library Manager Version 14.44.35211.0\n",
                1,
            );
        let report = detect_toolchain(&toolchain_with(cxx, ar), &runner).unwrap();
        assert_eq!(
            report.cxx.as_ref().unwrap().identity.kind,
            CompilerKind::Msvc
        );
        assert!(
            report
                .cxx
                .as_ref()
                .unwrap()
                .capabilities
                .msvc_style_flags
                .supported
        );
        assert_eq!(report.ar.identity.kind, ArchiverKind::Lib);
    }

    #[test]
    fn probes_run_side_by_side() {
        // Each probe waits for the other two to start; one after
        // another, the first would give up instead.
        struct Rendezvous(std::sync::Mutex<usize>, std::sync::Condvar);
        impl ToolRunner for Rendezvous {
            fn run(&self, path: &Path, _: &[&str]) -> Result<RunOutput, RunError> {
                let timeout = Duration::from_secs(10);
                let mut started = self.0.lock().unwrap();
                *started += 1;
                self.1.notify_all();
                let (started, wait) = self
                    .1
                    .wait_timeout_while(started, timeout, |started| *started < 3)
                    .unwrap();
                drop(started);
                if wait.timed_out() {
                    return Err(RunError::Timeout {
                        path: path.to_path_buf(),
                        timeout,
                    });
                }
                Ok(RunOutput {
                    status: 0,
                    stdout: "clang version 17.0.6\n".to_owned(),
                    stderr: String::new(),
                })
            }
        }
        let toolchain = ResolvedToolchain {
            cxx: Some(tool(ToolKind::CxxCompiler, "/bin/clang++", "clang++")),
            cc: Some(tool(ToolKind::CCompiler, "/bin/clang", "clang")),
            ar: tool(ToolKind::Archiver, "/bin/ar", "ar"),
        };
        let runner = Rendezvous(std::sync::Mutex::new(0), std::sync::Condvar::new());
        let report = detect_toolchain(&toolchain, &runner).unwrap();
        assert_eq!(
            report.cxx.as_ref().unwrap().identity.kind,
            CompilerKind::Clang
        );
    }

    #[test]
    fn subprocess_spawn_failure_surfaces_typed_error() {
        let cxx = tool(ToolKind::CxxCompiler, "/nonexistent/cxx", "cxx");
        let ar = tool(ToolKind::Archiver, "/nonexistent/ar", "ar");
        let runner = FakeRunner::new();
        let err = detect_toolchain(&toolchain_with(cxx, ar), &runner).unwrap_err();
        match err {
            DetectionError::SubprocessFailed { kind, spec, .. } => {
                assert_eq!(kind, ToolKind::CxxCompiler);
                assert_eq!(spec, "cxx");
            }
        }
    }

    #[test]
    fn ar_with_nonzero_status_falls_back_to_name_based_kind() {
        // `--version` returns nonzero with no recognizable banner,
        // but the executable is named `ar`, so the name-based
        // fallback classifies it as the GNU/BSD `ar` family.
        let cxx = tool(ToolKind::CxxCompiler, "/bin/clang++", "clang++");
        let ar = tool(ToolKind::Archiver, "/usr/bin/ar", "ar");
        let runner = FakeRunner::new()
            .with(
                "/bin/clang++",
                &["--version"],
                "clang version 17.0.6\n",
                "",
                0,
            )
            .with("/usr/bin/ar", &["--version"], "", "boom\n", 2);
        let report = detect_toolchain(&toolchain_with(cxx, ar), &runner).unwrap();
        assert_eq!(report.ar.identity.kind, ArchiverKind::Ar);
    }

    #[test]
    fn cc_is_detected_when_present() {
        let cxx = tool(ToolKind::CxxCompiler, "/bin/clang++", "clang++");
        let cc = tool(ToolKind::CCompiler, "/bin/clang", "clang");
        let ar = tool(ToolKind::Archiver, "/bin/ar", "ar");
        let runner = FakeRunner::new()
            .with(
                "/bin/clang++",
                &["--version"],
                "clang version 17.0.6\n",
                "",
                0,
            )
            .with(
                "/bin/clang",
                &["--version"],
                "clang version 17.0.6\n",
                "",
                0,
            )
            .with("/bin/ar", &["--version"], "GNU ar 2.40\n", "", 0);
        let toolchain = ResolvedToolchain {
            cxx: Some(cxx),
            ar,
            cc: Some(cc),
        };
        let report = detect_toolchain(&toolchain, &runner).unwrap();
        let cc_detection = report.cc.expect("cc detected");
        assert_eq!(cc_detection.identity.kind, CompilerKind::Clang);
    }

    #[test]
    fn process_runner_times_out_hanging_tool() {
        let exe = std::env::current_exe().expect("current test executable");

        let err = run_process_with_timeout(
            &exe,
            &[
                "--ignored",
                "--exact",
                "detect::tests::process_runner_timeout_helper",
            ],
            Duration::from_millis(25),
        )
        .expect_err("sleeping helper should exceed runner deadline");

        assert_matches!(
            err,
            RunError::Timeout { .. },
            "expected timeout error, got {err:?}"
        );
    }

    #[ignore = "spawned by process_runner_times_out_hanging_tool"]
    #[test]
    fn process_runner_timeout_helper() {
        thread::sleep(Duration::from_secs(30));
    }

    #[test]
    fn process_runner_waits_for_output_a_leftover_process_holds() {
        let exe = std::env::current_exe().expect("current test executable");

        let output = run_process_with_timeout(
            &exe,
            &[
                "--ignored",
                "--exact",
                "detect::tests::process_runner_leftover_helper",
            ],
            Duration::from_secs(1),
        )
        .expect("the tool exited before its deadline");

        assert_eq!(output.status, 0);
    }

    /// Exits at once, leaving a process that holds its output open
    /// past the caller's deadline.
    #[ignore = "spawned by process_runner_waits_for_output_a_leftover_process_holds"]
    #[test]
    #[allow(clippy::zombie_processes)] // the leftover outlives this process by design
    fn process_runner_leftover_helper() {
        let exe = std::env::current_exe().expect("current test executable");
        Command::new(exe)
            .args([
                "--ignored",
                "--exact",
                "detect::tests::process_runner_leftover_sleeper",
            ])
            .spawn()
            .expect("spawn the leftover process");
    }

    #[ignore = "spawned by process_runner_leftover_helper"]
    #[test]
    fn process_runner_leftover_sleeper() {
        thread::sleep(Duration::from_secs(2));
    }

    #[test]
    fn clang_cl_is_known_by_its_name() {
        for (name, expected) in [
            ("clang-cl", true),
            ("clang-cl.exe", true),
            ("CLANG-CL.EXE", true),
            ("Clang-Cl-18", true),
            ("clang-cl-18.exe", true),
            ("clang-cl-", true),
            ("clang", false),
            ("clang-cl18", false),
            ("clang-clx.exe", false),
            ("clang-cl.exe.exe", false),
            ("clang-cl.bat", false),
            ("x86_64-w64-mingw32-clang-cl", false),
            ("cl.exe", false),
        ] {
            let tool = tool(ToolKind::CxxCompiler, &format!("/llvm/bin/{name}"), name);
            assert_eq!(invoked_as_clang_cl(&tool), expected, "{name}");
        }
    }
}
