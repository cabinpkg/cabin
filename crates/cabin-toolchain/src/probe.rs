//! A minimal program built against a sysroot with the target, compile
//! flags and raw link flags of a build that uses the sysroot, but
//! without the sources of that build, its `link-libs` and its
//! frameworks.  If it fails too, the sysroot, the flags or the tool may
//! not work, or the link flags need something that the probe leaves out,
//! such as a library that the build has not produced.
//!
//! A step that fails ([`Rejection`]) is told from a tool that gave no
//! answer ([`ProbeError`]).  Commands come from `cabin-driver`'s
//! lowering, as the build's do.  Nothing is cached: every probe runs
//! the current toolchain.

use std::ffi::OsString;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

use cabin_core::{LanguageStandard, SourceLanguage, Sysroot};
use cabin_driver::{
    BuildAction, CompileAction, CompileArguments, CompileMode, Dialect, LinkAction,
};
use camino::{Utf8Path, Utf8PathBuf};
use thiserror::Error;

use crate::detect::{ProcessRunner, RunError, RunOutput, run_command_with_timeout};

/// The program, valid in C and C++.
const PROGRAM: &str = "int main(void) { return 0; }\n";

/// A probe of [`Self::sysroot`], set up as one build uses it.  Only GCC
/// and Clang take a sysroot, so no other dialect is probed.
pub struct SysrootProbe<'a> {
    pub sysroot: &'a Sysroot,
    /// Compiler driver for the language of [`Self::standard`]; it links
    /// too.
    pub compiler: &'a Utf8Path,
    /// The `--target=` triple the build passes.
    pub target: Option<&'a str>,
    /// Language and standard the program compiles as.
    pub standard: LanguageStandard,
    /// Compile in the standard's GNU mode (`-std=gnu…`).
    pub gnu_extensions: bool,
    pub arguments: CompileArguments,
    /// Raw link flags, as a target's `ldflags`.
    pub link_flags: Vec<String>,
}

/// The step that exited non-zero, and what it printed.
#[derive(Debug, PartialEq, Eq)]
pub struct Rejection {
    pub step: Step,
    pub output: String,
}

/// A probe step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Compile,
    Link,
}

/// A probe that could not ask its question.
#[derive(Debug, Error)]
pub enum ProbeError {
    #[error("failed to prepare probe directory {path}")]
    Scratch {
        path: Utf8PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Run(#[from] RunError),
    #[error("{program} crashed or was killed by a signal")]
    Killed { program: String },
    #[error("the probe has no command line: {0}")]
    Unlowerable(#[from] cabin_driver::Unlowerable),
}

/// Runs a probe's commands; [`ProcessRunner`] spawns them.
pub trait ProbeRunner {
    /// Run `argv` in `dir` with `env` added to the environment.
    ///
    /// # Errors
    /// [`RunError`] when the program cannot be spawned, read, or
    /// finished within the deadline.
    fn run_in(
        &self,
        argv: &[String],
        env: &[(OsString, OsString)],
        dir: &Path,
    ) -> Result<RunOutput, RunError>;
}

impl ProbeRunner for ProcessRunner {
    fn run_in(
        &self,
        argv: &[String],
        env: &[(OsString, OsString)],
        dir: &Path,
    ) -> Result<RunOutput, RunError> {
        let (program, rest) = argv.split_first().expect("a probe command names a program");
        let mut command = Command::new(program);
        command
            .args(rest)
            .envs(env.iter().cloned())
            .current_dir(dir);
        run_command_with_timeout(command, Path::new(program), Self::DEFAULT_TIMEOUT)
    }
}

/// Compile and link the program in a fresh directory under `dir`, which
/// is removed afterwards.  `None` when both steps succeed.
///
/// `dir` is the absolute directory the build runs its commands in, so
/// relative paths in the flags mean what they mean there.
///
/// # Errors
/// [`ProbeError`] when the directory cannot be prepared, the arguments
/// have no command line, or a step's tool cannot be started, crashes,
/// is killed, runs out of time, or its output cannot be read.
pub fn probe_sysroot(
    probe: &SysrootProbe<'_>,
    dir: &Utf8Path,
    runner: &dyn ProbeRunner,
) -> Result<Option<Rejection>, ProbeError> {
    // Concurrent commands share the build directory, so each probe
    // builds in a directory of its own.
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let scratch = dir.join(format!(
        "probe-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let answer = std::fs::create_dir_all(&scratch)
        .map_err(|source| ProbeError::Scratch {
            path: scratch.clone(),
            source,
        })
        .and_then(|()| probe_in(probe, dir, &scratch, runner));
    let _ = std::fs::remove_dir_all(&scratch);
    answer
}

fn probe_in(
    probe: &SysrootProbe<'_>,
    dir: &Utf8Path,
    scratch: &Utf8Path,
    runner: &dyn ProbeRunner,
) -> Result<Option<Rejection>, ProbeError> {
    let dialect = Dialect::GnuLike;
    let source = scratch.join(match probe.standard.language() {
        SourceLanguage::C => "probe.c",
        SourceLanguage::Cxx => "probe.cc",
    });
    std::fs::write(&source, PROGRAM).map_err(|source_error| ProbeError::Scratch {
        path: source.clone(),
        source: source_error,
    })?;
    let object = scratch.join(format!("probe.{}", dialect.object_extension()));
    let compile = CompileAction {
        standard: probe.standard,
        gnu_extensions: probe.gnu_extensions,
        source,
        object: object.clone(),
        mode: CompileMode::Object,
        depfile: None,
        clang_depfile: false,
        module_response: None,
        clang_cl: false,
        compiler: probe.compiler.to_owned(),
        target: probe.target.map(str::to_owned),
        sysroot: Some(probe.sysroot.clone()),
        compiler_wrapper: None,
        arguments: probe.arguments.clone(),
        modules: None,
        header_units: Vec::new(),
        header_map: None,
        pch: None,
        flag_files: Vec::new(),
        description: String::new(),
    };
    let argv = cabin_driver::compile_argv(dialect, &compile)?;
    if let Some(rejection) = run_step(runner, dir, &argv, Step::Compile)? {
        return Ok(Some(rejection));
    }

    let link = BuildAction::Link(LinkAction {
        linker: probe.compiler.to_owned(),
        clang_cl: false,
        target: probe.target.map(str::to_owned),
        sysroot: Some(probe.sysroot.clone()),
        // Windows needs the `.exe`; elsewhere it is only a file name.
        output: scratch.join("probe.exe"),
        produces: cabin_driver::LinkOutput::Executable,
        rpath: Vec::new(),
        rpath_link: Vec::new(),
        inputs: vec![object],
        arguments: probe.link_flags.clone(),
        link_libs: Vec::new(),
        frameworks: Vec::new(),
        weak_frameworks: Vec::new(),
        rerun_stamp: None,
        flag_files: Vec::new(),
        description: String::new(),
    });
    let argv = cabin_driver::lower(dialect, &link)?.command;
    run_step(runner, dir, &argv, Step::Link)
}

/// Run one step; `None` when it succeeded.
fn run_step(
    runner: &dyn ProbeRunner,
    dir: &Utf8Path,
    argv: &[String],
    step: Step,
) -> Result<Option<Rejection>, ProbeError> {
    let output = runner.run_in(argv, &[], dir.as_std_path())?;
    match output.status {
        0 => Ok(None),
        // A tool killed by a signal (-1) or crashed (a negative NTSTATUS
        // on Windows) did not answer.
        ..0 => Err(ProbeError::Killed {
            program: argv[0].clone(),
        }),
        _ => Ok(Some(Rejection {
            step,
            output: output.combined(),
        })),
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::cell::RefCell;
    use std::path::PathBuf;

    use cabin_core::{CStandard, CxxStandard, OptLevel};

    use super::*;

    /// Answers each step with the next scripted exit status and
    /// records what it ran.
    struct Scripted {
        statuses: RefCell<Vec<Result<i32, ()>>>,
        ran: RefCell<Vec<(Vec<String>, PathBuf)>>,
    }

    impl Scripted {
        fn new(statuses: &[Result<i32, ()>]) -> Self {
            Self {
                statuses: RefCell::new(statuses.iter().rev().copied().collect()),
                ran: RefCell::new(Vec::new()),
            }
        }

        fn argvs(&self) -> Vec<Vec<String>> {
            self.ran
                .borrow()
                .iter()
                .map(|(argv, _)| argv.clone())
                .collect()
        }
    }

    impl ProbeRunner for Scripted {
        fn run_in(
            &self,
            argv: &[String],
            _env: &[(OsString, OsString)],
            dir: &Path,
        ) -> Result<RunOutput, RunError> {
            assert!(dir.is_dir(), "steps run in the build's directory");
            self.ran
                .borrow_mut()
                .push((argv.to_vec(), dir.to_path_buf()));
            match self
                .statuses
                .borrow_mut()
                .pop()
                .expect("an unexpected step ran")
            {
                Ok(status) => Ok(RunOutput {
                    status,
                    stdout: String::new(),
                    stderr: format!("status {status}"),
                }),
                Err(()) => Err(RunError::Spawn {
                    path: PathBuf::from(&argv[0]),
                    source: std::io::Error::from(std::io::ErrorKind::NotFound),
                }),
            }
        }
    }

    fn run(
        standard: LanguageStandard,
        runner: &Scripted,
    ) -> (Result<Option<Rejection>, ProbeError>, assert_fs::TempDir) {
        run_with("/bin/cc", standard, false, runner)
    }

    fn run_with(
        compiler: &str,
        standard: LanguageStandard,
        enable_cxx_modules: bool,
        runner: &dyn ProbeRunner,
    ) -> (Result<Option<Rejection>, ProbeError>, assert_fs::TempDir) {
        let scratch = assert_fs::TempDir::new().unwrap();
        let sysroot = Sysroot {
            path: "/sdk root".into(),
            apple: false,
        };
        let probe = SysrootProbe {
            sysroot: &sysroot,
            compiler: Utf8Path::new(compiler),
            target: Some("aarch64-unknown-linux-gnu"),
            standard,
            gnu_extensions: true,
            arguments: CompileArguments {
                opt_level: OptLevel::O0,
                debug_info: false,
                define_ndebug: false,
                include_dirs: Vec::new(),
                system_include_dirs: Vec::new(),
                defines: Vec::new(),
                instruction_sets: Vec::new(),
                fp_contract: None,
                float_store: false,
                strict_aliasing: true,
                wrapv: false,
                objc_arc: false,
                pic: false,
                dynamic_runtime: false,
                zc_cplusplus: false,
                enable_cxx_modules,
                provider_flags: Vec::new(),
                extra_flags: vec!["-Werror".to_owned()],
            },
            link_flags: vec!["-static".to_owned()],
        };
        let dir = Utf8Path::from_path(scratch.path()).unwrap();
        (probe_sysroot(&probe, dir, runner), scratch)
    }

    const C: LanguageStandard = LanguageStandard::C(CStandard::C11);

    #[test]
    fn a_failing_step_is_an_answer_naming_the_step() {
        for (statuses, step) in [
            (&[Ok(1)][..], Step::Compile),
            (&[Ok(0), Ok(3)][..], Step::Link),
        ] {
            let runner = Scripted::new(statuses);
            let (answer, _scratch) = run(C, &runner);
            let output = format!("status {}", statuses.last().unwrap().unwrap());
            assert_eq!(answer.unwrap(), Some(Rejection { step, output }));
        }
    }

    #[test]
    fn a_tool_that_cannot_run_is_an_error_not_an_answer() {
        let runner = Scripted::new(&[Err(())]);
        let (answer, _scratch) = run(C, &runner);
        assert_matches!(answer, Err(ProbeError::Run(RunError::Spawn { .. })));

        // Killed by a signal, and crashed with an access violation on Windows.
        for statuses in [&[Ok(0), Ok(-1)][..], &[Ok(-1_073_741_819)][..]] {
            let runner = Scripted::new(statuses);
            let (answer, _scratch) = run(C, &runner);
            assert_matches!(answer, Err(ProbeError::Killed { .. }));
        }
    }

    #[test]
    fn a_missing_compiler_is_an_error_not_an_answer() {
        let empty = assert_fs::TempDir::new().unwrap();
        let missing = Utf8PathBuf::from_path_buf(empty.path().join("cc")).unwrap();
        let (answer, _scratch) = run_with(missing.as_str(), C, false, &ProcessRunner);
        assert_matches!(answer, Err(ProbeError::Run(RunError::Spawn { .. })));
    }

    #[test]
    fn a_compile_without_a_command_line_runs_nothing() {
        let runner = Scripted::new(&[]);
        let cxx17 = LanguageStandard::Cxx(CxxStandard::Cxx17);
        let (answer, _scratch) = run_with("/bin/cc", cxx17, true, &runner);
        assert_matches!(answer, Err(ProbeError::Unlowerable(_)));
    }

    #[test]
    fn the_program_builds_as_the_build_does() {
        let runner = Scripted::new(&[Ok(0), Ok(0)]);
        let (answer, scratch) = run(LanguageStandard::Cxx(CxxStandard::Cxx17), &runner);
        assert_eq!(answer.unwrap(), None);
        assert!(
            runner
                .ran
                .borrow()
                .iter()
                .all(|(_, dir)| dir == scratch.path()),
            "steps run where the build runs its commands"
        );

        let [compile, link] = &runner.argvs()[..] else {
            panic!("expected two steps");
        };
        // Files live in a directory of the probe's own, removed afterwards.
        let source = Utf8Path::new(&compile[compile.len() - 3]);
        let dir = source.parent().unwrap();
        assert_eq!(dir.parent().unwrap(), scratch.path());
        assert!(!dir.exists());
        assert_eq!(source, dir.join("probe.cc"));
        assert_eq!(
            compile[..4],
            [
                "/bin/cc",
                "--target=aarch64-unknown-linux-gnu",
                "--sysroot=/sdk root",
                "-std=gnu++17"
            ]
        );
        assert!(compile.contains(&"-Werror".to_owned()));
        assert_eq!(
            link[..3],
            [
                "/bin/cc",
                "--target=aarch64-unknown-linux-gnu",
                "--sysroot=/sdk root"
            ]
        );
        assert!(link.contains(&dir.join("probe.o").into_string()));
        assert!(link.contains(&dir.join("probe.exe").into_string()));
        assert!(link.contains(&"-static".to_owned()));
    }
}
