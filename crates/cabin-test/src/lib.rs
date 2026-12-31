//! Test plan + test runner for Cabin's `test` targets.
//!
//! `cabin test` is a thin layer on top of the build pipeline:
//!
//! 1. The CLI builds the selected `test` targets through the
//!    ordinary `cabin-build` planner.
//! 2. This crate turns the resulting [`cabin_build::BuildGraph`]
//!    into a deterministic [`TestPlan`].
//! 3. [`run_tests`] executes the plan, running up to
//!    [`TestRunOptions::jobs`] executables at once with the user's
//!    arguments, captures each one's stdout / stderr, and produces a
//!    [`TestSummary`] describing what passed and what failed.
//!
//! Crate boundary: this crate does not parse manifests, build
//! dependency graphs, generate Ninja, or know about config /
//! patches.  The CLI orchestrates those layers and hands a
//! finished `BuildGraph` and its `PackageGraph` to [`plan_tests`],
//! then the plan to [`run_tests`].

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use cabin_build::BuildGraph;
use cabin_core::{ExitStatusKind, TargetKind, exit_status_kind};
use cabin_workspace::PackageGraph;
use quick_junit::{NonSuccessKind, Report, TestCase, TestCaseStatus, TestSuite};
use shared_child::SharedChild;
use thiserror::Error;

/// One executable in a [`TestPlan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestExecutable {
    /// Workspace package the test belongs to.  Used both for
    /// summary output and for the executable's working directory.
    pub package: String,
    /// Manifest-declared target name (without any path / extension).
    pub target: String,
    /// Filesystem path of the linked test executable.
    pub executable: PathBuf,
    /// Manifest directory of the producing package.  Used as the
    /// working directory when the executable runs so tests can
    /// reach repository-relative fixture data deterministically.
    pub working_dir: PathBuf,
    /// Deterministic env overlay applied on top of the
    /// inherited environment when the executable runs.  Intended
    /// for `CABIN_*` keys produced by the orchestration layer
    /// via `cabin_env::package_env`.  Empty as built by
    /// [`plan_tests`].  The runner removes the registry credentials
    /// from the environment whatever the overlay holds.
    pub env: BTreeMap<String, OsString>,
}

/// A finalized, ordered list of `test` executables to run.
///
/// Ordering is deterministic: by package name, then by target
/// name.  Build it with [`plan_tests`] and consume it with
/// [`run_tests`].  Empty plans are allowed; the CLI decides
/// whether an empty plan is an error or a clean no-op.
#[derive(Debug, Clone, Default)]
pub struct TestPlan {
    executables: Vec<TestExecutable>,
}

impl TestPlan {
    /// Number of executables to run.
    pub fn len(&self) -> usize {
        self.executables.len()
    }

    /// `true` if the plan has no executables.
    pub fn is_empty(&self) -> bool {
        self.executables.is_empty()
    }

    /// Apply `f` to every executable in the plan.  Used by the
    /// orchestration layer to attach a `CABIN_*` env overlay
    /// after planning without exposing the executables vec
    /// directly.
    pub fn for_each_executable_mut(&mut self, mut f: impl FnMut(&mut TestExecutable)) {
        for exe in &mut self.executables {
            f(exe);
        }
    }
}

/// Build a [`TestPlan`] from a finished [`BuildGraph`] plus the
/// originating [`PackageGraph`].
///
/// The plan holds every selected `test` target the build graph
/// links (`build_graph.target_outputs`).  Callers select which
/// test targets to build (typically through the planner's
/// manifest-target selector list); a `test` target the planner did
/// not build is absent from the plan.
///
/// If `selected_packages` is `Some`, the plan is restricted to
/// those package indices; passing `None` walks the graph's
/// primary set, matching the planner's default selection.
///
/// Ordering is `(package_name, target_name)` ascending - the
/// same order `cabin metadata` and the planner emit, so plans
/// are deterministic across runs.
#[tracing::instrument(level = "info", skip_all)]
pub fn plan_tests(
    package_graph: &PackageGraph,
    build_graph: &BuildGraph,
    selected_packages: Option<&[usize]>,
) -> TestPlan {
    let pkg_indices: Vec<usize> = match selected_packages {
        Some(s) => s.to_vec(),
        None => package_graph.primary_packages.clone(),
    };

    let mut entries: Vec<TestExecutable> = Vec::new();
    for idx in pkg_indices {
        let package = &package_graph.packages[idx];
        for target in &package.package.targets {
            if target.kind != TargetKind::Test {
                continue;
            }
            let Some(exe) = build_graph.target_outputs.get(&(
                package.package.name.as_str().to_owned(),
                target.name.as_str().to_owned(),
            )) else {
                continue;
            };
            entries.push(TestExecutable {
                package: package.package.name.to_string(),
                target: target.name.to_string(),
                executable: exe.clone().into_std_path_buf(),
                working_dir: package.manifest_dir.clone(),
                env: BTreeMap::new(),
            });
        }
    }

    entries.sort_by(|a, b| {
        a.package
            .cmp(&b.package)
            .then_with(|| a.target.cmp(&b.target))
    });
    TestPlan {
        executables: entries,
    }
}

/// Result of running one test executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestRunResult {
    /// The executable that was run.
    pub executable: TestExecutable,
    /// Outcome classification.
    pub status: TestRunStatus,
    /// Time from starting the test until it exited or was killed;
    /// zero for a test that could not start.
    pub duration: Duration,
    /// Captured stdout, in order of arrival.
    pub stdout: Vec<u8>,
    /// Captured stderr, in order of arrival.
    pub stderr: Vec<u8>,
    /// `true` when a process the test started still held its output
    /// open a second after the test exited, so the runner stopped
    /// reading: anything written after that is missing above.
    pub output_cut_off: bool,
}

/// Outcome of one test executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestRunStatus {
    /// Process exited with status `0`.
    Passed,
    /// Process exited unsuccessfully: a non-zero exit code or, on
    /// Unix, a terminating signal.
    Failed(ExitStatusKind),
    /// Process was still running when the per-test timeout (carried
    /// here) passed, so the runner killed it.
    TimedOut(Duration),
    /// The OS could not start the executable; carries the error.
    SpawnFailed(String),
}

impl TestRunStatus {
    /// `true` for successful outcomes only.
    pub const fn is_success(&self) -> bool {
        matches!(self, TestRunStatus::Passed)
    }
}

/// Aggregate summary of one `cabin test` run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestSummary {
    /// Per-executable results in plan order.
    pub results: Vec<TestRunResult>,
    /// Wall-clock time the whole run took, measured by
    /// [`run_tests`] across every executable in the plan.
    pub elapsed: Duration,
}

impl TestSummary {
    /// Total number of executables run.
    pub fn total(&self) -> usize {
        self.results.len()
    }

    /// Number of executables that exited with status `0`.
    pub fn passed(&self) -> usize {
        self.results
            .iter()
            .filter(|r| r.status.is_success())
            .count()
    }

    /// Number of executables that did not pass: failed, timed out, or
    /// could not start.
    pub fn failed(&self) -> usize {
        self.results
            .iter()
            .filter(|r| !r.status.is_success())
            .count()
    }

    /// `true` if every executable in the summary passed.
    pub fn all_passed(&self) -> bool {
        self.results.iter().all(|r| r.status.is_success())
    }
}

/// Sink for test executable output.  The runner forwards stdout /
/// stderr to this sink (see [`run_tests`] for when), and also keeps
/// a full captured copy in [`TestRunResult`].
pub trait TestOutputSink {
    /// Called zero or more times per executable with stdout bytes.
    ///
    /// # Errors
    /// Returns the implementor's [`io::Error`] if the sink fails to
    /// write the supplied stdout bytes.
    fn write_stdout(&mut self, executable: &TestExecutable, bytes: &[u8]) -> io::Result<()>;
    /// Called zero or more times per executable with stderr bytes.
    ///
    /// # Errors
    /// Returns the implementor's [`io::Error`] if the sink fails to
    /// write the supplied stderr bytes.
    fn write_stderr(&mut self, executable: &TestExecutable, bytes: &[u8]) -> io::Result<()>;

    /// Called exactly once per executable, when it has finished and
    /// after its last output reached this sink.  Streaming sinks
    /// render the per-test result line here so multi-test runs
    /// report progress the way `cargo test` does.  The default
    /// implementation does nothing.
    ///
    /// # Errors
    /// Returns the implementor's [`io::Error`] if the sink fails to
    /// write the result line.
    fn test_finished(&mut self, result: &TestRunResult) -> io::Result<()> {
        let _ = result;
        Ok(())
    }
}

/// A `TestOutputSink` that streams bytes to the supplied
/// stdout/stderr writers.  Each non-empty write prepends a header
/// so the user can tell which executable is speaking.
pub struct StreamingSink<W1, W2> {
    /// Writer for captured stdout (typically the parent process's
    /// stdout).
    pub stdout: W1,
    /// Writer for captured stderr (typically the parent process's
    /// stderr).
    pub stderr: W2,
}

/// Stream `bytes` to `writer` under a `---- <label>: <pkg>:<target> ----`
/// header, appending a trailing newline when the payload lacks one.  A
/// no-op for empty `bytes`.
fn write_labeled<W: Write>(
    writer: &mut W,
    executable: &TestExecutable,
    bytes: &[u8],
    label: &str,
) -> io::Result<()> {
    if !bytes.is_empty() {
        writeln!(
            writer,
            "---- {label}: {}:{} ----",
            executable.package, executable.target
        )?;
        writer.write_all(bytes)?;
        if !bytes.ends_with(b"\n") {
            writer.write_all(b"\n")?;
        }
    }
    Ok(())
}

impl<W1: Write, W2: Write> TestOutputSink for StreamingSink<W1, W2> {
    fn write_stdout(&mut self, executable: &TestExecutable, bytes: &[u8]) -> io::Result<()> {
        write_labeled(&mut self.stdout, executable, bytes, "stdout")
    }
    fn write_stderr(&mut self, executable: &TestExecutable, bytes: &[u8]) -> io::Result<()> {
        write_labeled(&mut self.stderr, executable, bytes, "stderr")
    }
    fn test_finished(&mut self, result: &TestRunResult) -> io::Result<()> {
        writeln!(self.stdout, "{}", render_result_line(result))
    }
}

/// How [`run_tests`] runs a plan.
#[derive(Debug, Clone)]
pub struct TestRunOptions {
    /// Arguments passed to every executable, one `OsString` per
    /// argument.
    pub args: Vec<OsString>,
    /// Maximum number of executables running at once.
    pub jobs: NonZeroUsize,
    /// Wall-clock limit per executable; `None` waits indefinitely.
    pub timeout: Option<Duration>,
    /// A program and its arguments that run each executable, which
    /// they receive after `runner[1..]`; empty runs it directly.
    pub runner: Vec<String>,
}

/// Run every executable in `plan`, starting them in the order
/// produced by [`plan_tests`] with at most `options.jobs` running at
/// once.  Every executable runs, whatever the earlier ones did.  The
/// returned [`TestSummary`] keeps the plan's order; `sink` sees each
/// result as its executable finishes.
///
/// Every executable receives `options.args` as its argument list, one
/// `OsString` per argument, through [`Command::args`]: no shell
/// re-splits or quotes them, so empty arguments, spaces, and a
/// literal `--` reach the test framework unchanged.  Its stdin is
/// closed, since concurrent tests cannot share a terminal's input.
///
/// With one job, stdout / stderr chunks reach `sink` while the
/// process runs.  With more, each executable's captured output
/// reaches `sink` in one piece when it finishes, so concurrent tests
/// never interleave.  Either way [`TestRunResult`] keeps a full copy.
///
/// A test still running after `options.timeout` is killed and
/// reported as [`TestRunStatus::TimedOut`]; only the test process is
/// killed, not processes it started.  Once a test exits, the runner
/// waits at most a second for its output pipes to close, so a
/// leftover process holding them cannot stall the run (see
/// [`TestRunResult::output_cut_off`]).  A test that cannot start is
/// reported as [`TestRunStatus::SpawnFailed`].
///
/// # Panics
///
/// Panics if a spawned child process does not expose stdout or
/// stderr after the runner configured both streams as piped.
///
/// # Errors
/// Returns [`TestRunError`] when the runner itself fails: `Wait` or
/// `Kill` if waiting for or killing a running child fails, `OutputIo` if
/// reading a child's stdout/stderr fails, and `SinkIo` if forwarding
/// output or a result to `sink` fails.  Every test still running is
/// killed before the error returns.
#[tracing::instrument(level = "info", skip_all, fields(executables = plan.len()))]
pub fn run_tests<S: TestOutputSink>(
    plan: &TestPlan,
    options: &TestRunOptions,
    sink: &mut S,
) -> Result<TestSummary, TestRunError> {
    let started = Instant::now();
    let live = options.jobs.get() == 1;
    let (events, rx) = mpsc::channel();
    let mut queue = plan.executables.iter().enumerate();
    let mut running: Vec<RunningTest<'_>> = Vec::new();
    let mut results: Vec<Option<TestRunResult>> = vec![None; plan.executables.len()];
    loop {
        while running.len() < options.jobs.get() {
            let Some((index, executable)) = queue.next() else {
                break;
            };
            match RunningTest::spawn(index, executable, options, &events) {
                Ok(test) => running.push(test),
                Err(source) => {
                    let result = TestRunResult {
                        executable: executable.clone(),
                        status: TestRunStatus::SpawnFailed(source.to_string()),
                        duration: Duration::ZERO,
                        stdout: Vec::new(),
                        stderr: Vec::new(),
                        output_cut_off: false,
                    };
                    sink.test_finished(&result).map_err(TestRunError::SinkIo)?;
                    results[index] = Some(result);
                }
            }
        }
        if running.is_empty() {
            break;
        }
        // One event per pass, then a look at every test, so a test
        // flooding its pipes cannot hold off the others' timeouts.
        // Without a deadline the wait cannot hang: every running test
        // still owes an exit or end-of-file event.  The runner keeps a
        // sender, so the only error is a timeout.
        let next = running
            .iter()
            .filter_map(|test| test.deadline(options.timeout))
            .min();
        let event = match next {
            Some(deadline) => rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .ok(),
            None => rx.recv().ok(),
        };
        if let Some(event) = event {
            // Readers a cut-off test left behind may still deliver
            // events after it finished; they are dropped.
            if let Some(test) = running.iter_mut().find(|test| test.index == event.index) {
                test.record(event.kind, live, sink)?;
            }
        }
        // Sink writes block this loop, so a deadline is enforced late;
        // a test that exited before its kill keeps its own status.
        let now = Instant::now();
        let mut i = 0;
        while i < running.len() {
            running[i].enforce_timeout(options.timeout, now)?;
            if let Some((exited_at, status)) = running[i].finished(now).cloned() {
                let test = running.swap_remove(i);
                let index = test.index;
                results[index] = Some(test.finish(status, exited_at, live, sink)?);
            } else {
                i += 1;
            }
        }
    }
    Ok(TestSummary {
        results: results.into_iter().flatten().collect(),
        elapsed: started.elapsed(),
    })
}

/// How long the runner keeps reading a test's output after the test
/// exits.  A process the test started inherits its pipes and may
/// hold them open indefinitely.
const OUTPUT_GRACE: Duration = Duration::from_secs(1);

/// A test process the runner started and has not reported yet.
/// Dropping it before the child exits kills the child, so an
/// early error return or a panic never leaves a test running behind
/// Cabin.
struct RunningTest<'a> {
    index: usize,
    executable: &'a TestExecutable,
    /// Shared with a thread that waits for the exit, so the runner
    /// can kill the child meanwhile without racing PID reuse.
    child: Arc<SharedChild>,
    started: Instant,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    /// Pipes whose end of file has not been handled yet.
    open_streams: u8,
    /// Pipes whose reader has reached end of file.  This runs ahead of
    /// `open_streams` while the pipe's last events wait in the channel.
    pipes_closed: Arc<AtomicU8>,
    /// The timeout, once it passed and the child was killed.
    timed_out: Option<Duration>,
    /// When the runner saw the child exit, and how it ended.
    exited: Option<(Instant, TestRunStatus)>,
}

impl<'a> RunningTest<'a> {
    fn spawn(
        index: usize,
        executable: &'a TestExecutable,
        options: &TestRunOptions,
        events: &mpsc::Sender<TestEvent>,
    ) -> io::Result<Self> {
        let mut command = match options.runner.split_first() {
            Some((program, runner_args)) => {
                let mut command = Command::new(program);
                command.args(runner_args).arg(&executable.executable);
                command
            }
            None => Command::new(&executable.executable),
        };
        command
            .args(&options.args)
            .current_dir(&executable.working_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (key, value) in &executable.env {
            command.env(key, value);
        }
        // The registry credentials are Cabin's input, not the test's:
        // scrub them so arbitrary test code can never read them from
        // its environment.
        cabin_env::without_registry_credentials(&mut command);
        // Retry on `ETXTBSY`: Linux refuses to exec a file that any
        // process still holds open for writing, such as the linker of a
        // concurrent build that has not yet closed this executable.
        let child = retry_on_etxtbsy(SPAWN_RETRY_ATTEMPTS, SPAWN_RETRY_BASE_DELAY, || {
            SharedChild::spawn(&mut command)
        })
        .map_err(|error| match options.runner.first() {
            // The result line names the test, not the runner that failed.
            Some(program) => io::Error::new(error.kind(), format!("runner `{program}`: {error}")),
            None => error,
        })?;
        let stdout = child
            .take_stdout()
            .expect("stdout is piped before child spawn");
        let stderr = child
            .take_stderr()
            .expect("stderr is piped before child spawn");
        let test = Self {
            index,
            executable,
            child: Arc::new(child),
            started: Instant::now(),
            stdout: Vec::new(),
            stderr: Vec::new(),
            open_streams: 2,
            pipes_closed: Arc::new(AtomicU8::new(0)),
            timed_out: None,
            exited: None,
        };
        let closed = &test.pipes_closed;
        spawn_output_reader(
            index,
            OutputStream::Stdout,
            stdout,
            events.clone(),
            closed.clone(),
        );
        spawn_output_reader(
            index,
            OutputStream::Stderr,
            stderr,
            events.clone(),
            closed.clone(),
        );
        let child = Arc::clone(&test.child);
        let events = events.clone();
        thread::spawn(move || {
            let kind = TestEventKind::Exited(child.wait());
            let _ = events.send(TestEvent { index, kind });
        });
        Ok(test)
    }

    fn record<S: TestOutputSink>(
        &mut self,
        event: TestEventKind,
        live: bool,
        sink: &mut S,
    ) -> Result<(), TestRunError> {
        match event {
            TestEventKind::Output(OutputStream::Stdout, bytes) => {
                if live {
                    sink.write_stdout(self.executable, &bytes)
                        .map_err(TestRunError::SinkIo)?;
                }
                self.stdout.extend_from_slice(&bytes);
            }
            TestEventKind::Output(OutputStream::Stderr, bytes) => {
                if live {
                    sink.write_stderr(self.executable, &bytes)
                        .map_err(TestRunError::SinkIo)?;
                }
                self.stderr.extend_from_slice(&bytes);
            }
            TestEventKind::Closed => self.open_streams -= 1,
            TestEventKind::ReadFailed(source) => return Err(TestRunError::OutputIo(source)),
            TestEventKind::Exited(status) => self.record_exit(status)?,
        }
        Ok(())
    }

    /// Record the exit as seen now, which starts the output grace.
    /// The deadline check may have seen it first; the waiter's report
    /// then changes nothing.
    fn record_exit(&mut self, status: io::Result<ExitStatus>) -> Result<(), TestRunError> {
        if self.exited.is_some() {
            return Ok(());
        }
        let status = status.map_err(|source| TestRunError::Wait {
            package: self.executable.package.clone(),
            target: self.executable.target.clone(),
            executable: self.executable.executable.clone(),
            source,
        })?;
        let status = match self.timed_out {
            Some(limit) => TestRunStatus::TimedOut(limit),
            None if status.success() => TestRunStatus::Passed,
            None => TestRunStatus::Failed(exit_status_kind(status)),
        };
        self.exited = Some((Instant::now(), status));
        Ok(())
    }

    /// Kill the child once `timeout` has passed.  The kill does not
    /// wait: the exit arrives as an event like any other, so one stuck
    /// kill cannot stall the other tests.
    fn enforce_timeout(
        &mut self,
        timeout: Option<Duration>,
        now: Instant,
    ) -> Result<(), TestRunError> {
        if self.exited.is_some() || self.timed_out.is_some() {
            return Ok(());
        }
        let Some(limit) = timeout.filter(|&limit| now.duration_since(self.started) >= limit) else {
            return Ok(());
        };
        // An exit still queued behind the sink's writes keeps its own
        // status.
        if let Some(status) = self.child.try_wait().transpose() {
            return self.record_exit(status);
        }
        self.child.kill().map_err(|source| TestRunError::Kill {
            package: self.executable.package.clone(),
            target: self.executable.target.clone(),
            executable: self.executable.executable.clone(),
            source,
        })?;
        self.timed_out = Some(limit);
        Ok(())
    }

    /// When the runner must look at this test without an event: at
    /// its timeout while it runs, or once its output grace ends.
    /// `None` when only an event can move it on.
    fn deadline(&self, timeout: Option<Duration>) -> Option<Instant> {
        match &self.exited {
            None if self.timed_out.is_none() => self.started.checked_add(timeout?),
            Some((exited_at, _)) if self.only_held() => exited_at.checked_add(OUTPUT_GRACE),
            // Killed and awaiting its exit, or a pipe's end of file is queued.
            _ => None,
        }
    }

    /// Every pipe at end of file has been handled; the rest are held.
    fn only_held(&self) -> bool {
        self.open_streams == 2 - self.pipes_closed.load(Ordering::Relaxed)
    }

    /// The test's status once it has exited and its output has been
    /// handled to the end of both pipes, or once [`OUTPUT_GRACE`] has
    /// passed since the exit with a pipe still open.  A pipe that
    /// closed is always handled to its end, however slow the sink.
    fn finished(&self, now: Instant) -> Option<&(Instant, TestRunStatus)> {
        let exited = self.exited.as_ref()?;
        let done = self.open_streams == 0
            || (self.only_held() && now.duration_since(exited.0) >= OUTPUT_GRACE);
        done.then_some(exited)
    }

    fn finish<S: TestOutputSink>(
        mut self,
        status: TestRunStatus,
        exited_at: Instant,
        live: bool,
        sink: &mut S,
    ) -> Result<TestRunResult, TestRunError> {
        if !live {
            sink.write_stdout(self.executable, &self.stdout)
                .map_err(TestRunError::SinkIo)?;
            sink.write_stderr(self.executable, &self.stderr)
                .map_err(TestRunError::SinkIo)?;
        }
        let result = TestRunResult {
            executable: self.executable.clone(),
            status,
            duration: exited_at.duration_since(self.started),
            stdout: std::mem::take(&mut self.stdout),
            stderr: std::mem::take(&mut self.stderr),
            output_cut_off: self.open_streams > 0,
        };
        sink.test_finished(&result).map_err(TestRunError::SinkIo)?;
        Ok(result)
    }
}

impl Drop for RunningTest<'_> {
    fn drop(&mut self) {
        if self.exited.is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// Total spawn attempts before an `ETXTBSY` failure is surfaced.
const SPAWN_RETRY_ATTEMPTS: u32 = 8;
/// Backoff before the first spawn retry; doubles on each retry, so
/// eight attempts wait up to ~127ms in total before giving up.
const SPAWN_RETRY_BASE_DELAY: Duration = Duration::from_millis(1);

/// Call `attempt`, retrying with exponential backoff while it fails
/// with [`io::ErrorKind::ExecutableFileBusy`] (`ETXTBSY`).  Any other
/// outcome - success or a different error - returns immediately, and
/// the final attempt's result is returned even if still busy.  Always
/// calls `attempt` at least once.
fn retry_on_etxtbsy<T>(
    max_attempts: u32,
    base_delay: Duration,
    mut attempt: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let mut delay = base_delay;
    let mut result = attempt();
    for _ in 1..max_attempts {
        match &result {
            Err(err) if err.kind() == io::ErrorKind::ExecutableFileBusy => {}
            _ => return result,
        }
        thread::sleep(delay);
        delay = delay.saturating_mul(2);
        result = attempt();
    }
    result
}

#[derive(Debug, Clone, Copy)]
enum OutputStream {
    Stdout,
    Stderr,
}

/// What a reader thread observed on one of a test's pipes, or the
/// waiter thread on its process.
struct TestEvent {
    /// The test's position in the plan.
    index: usize,
    kind: TestEventKind,
}

enum TestEventKind {
    Output(OutputStream, Vec<u8>),
    /// The pipe reached end of file.
    Closed,
    ReadFailed(io::Error),
    /// The process exited, or waiting for it failed.
    Exited(io::Result<ExitStatus>),
}

/// Forward `reader` to the runner until end of file.  The thread is
/// detached: a process the test started can keep the pipe open after
/// the runner stops waiting, and a blocking read cannot be cancelled.
/// It exits on its next read once the runner has returned.
fn spawn_output_reader<R: Read + Send + 'static>(
    index: usize,
    stream: OutputStream,
    mut reader: R,
    events: mpsc::Sender<TestEvent>,
    pipes_closed: Arc<AtomicU8>,
) {
    thread::spawn(move || {
        let mut buf = [0_u8; 8192];
        loop {
            let (kind, last) = match reader.read(&mut buf) {
                Ok(0) => {
                    pipes_closed.fetch_add(1, Ordering::Relaxed);
                    (TestEventKind::Closed, true)
                }
                Ok(n) => (TestEventKind::Output(stream, buf[..n].to_vec()), false),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => (TestEventKind::ReadFailed(err), true),
            };
            if events.send(TestEvent { index, kind }).is_err() || last {
                break;
            }
        }
    });
}

/// Format the `cargo test`-shaped one-line summary:
/// `test result: ok. P passed; F failed; 0 ignored; 0 measured;
/// FO filtered out; finished in T.TTs`.  Centralized here so the
/// CLI does not invent its own format.
///
/// Cabin has no ignore or benchmark mechanism, so the `ignored`
/// and `measured` fields render as constant zeros to keep the
/// line shaped exactly like `cargo test`'s. `filtered_out` is
/// the number of `test` targets the invocation deselected (via
/// `--test <NAME>`), supplied by the orchestration layer.
pub fn render_summary_line(summary: &TestSummary, filtered_out: usize) -> String {
    let passed = summary.passed();
    let failed = summary.failed();
    let outcome = if failed == 0 { "ok" } else { "FAILED" };
    let elapsed = summary.elapsed.as_secs_f64();
    format!(
        "test result: {outcome}. {passed} passed; {failed} failed; 0 ignored; 0 measured; {filtered_out} filtered out; finished in {elapsed:.2}s"
    )
}

/// Render everything the CLI prints after the last per-test
/// result line: the `cargo test`-shaped `failures:` name recap
/// (only when something failed) followed by the summary line,
/// each preceded by a blank line.  The returned string carries no
/// trailing newline; callers terminate it themselves.
pub fn render_epilogue(summary: &TestSummary, filtered_out: usize) -> String {
    // Writing into a `String` is infallible, so the `writeln!`
    // results below are safely discarded.
    use std::fmt::Write as _;

    let mut out = String::new();
    let failed: Vec<&TestRunResult> = summary
        .results
        .iter()
        .filter(|r| !r.status.is_success())
        .collect();
    if !failed.is_empty() {
        out.push_str("\nfailures:\n");
        for result in failed {
            let _ = writeln!(
                out,
                "    {}:{}",
                result.executable.package, result.executable.target
            );
        }
    }
    out.push('\n');
    out.push_str(&render_summary_line(summary, filtered_out));
    out
}

/// Why a test failed, or `None` when it passed.
fn failure_reason(status: &TestRunStatus) -> Option<String> {
    Some(match status {
        TestRunStatus::Passed => return None,
        TestRunStatus::Failed(ExitStatusKind::Code(code)) => format!("exit {code}"),
        TestRunStatus::Failed(ExitStatusKind::Signal(signal)) => {
            format!("terminated by signal {signal}")
        }
        TestRunStatus::Failed(ExitStatusKind::Unknown) => "unknown exit status".to_owned(),
        TestRunStatus::TimedOut(limit) => format!("timed out after {}s", limit.as_secs_f64()),
        // The error can quote a runner name taken from configuration.
        TestRunStatus::SpawnFailed(error) => {
            format!(
                "could not start: {}",
                cabin_core::escape_control_chars(error)
            )
        }
    })
}

/// Render the per-test result line emitted after each executable
/// finishes.
pub fn render_result_line(result: &TestRunResult) -> String {
    let label = failure_reason(&result.status)
        .map_or_else(|| "ok".to_owned(), |reason| format!("FAILED ({reason})"));
    let cut_off = if result.output_cut_off {
        " (output cut off)"
    } else {
        ""
    };
    format!(
        "test {}:{} ... {label}{cut_off}",
        result.executable.package, result.executable.target
    )
}

/// Build the `--junit` report of `summary`: one `testsuite` per package
/// and one `testcase` per test executable, since Cabin observes
/// executables, not the test cases inside them.  A test that could
/// not start is an `error`, every other failure a `failure`.  A test
/// whose output was cut off has the property `output-cut-off` set to
/// `true`.
pub fn junit_report(summary: &TestSummary) -> Report {
    let mut report = Report::new("cabin test");
    report.set_time(summary.elapsed);
    // Plans are sorted by package, so each package's results are adjacent.
    for results in summary
        .results
        .chunk_by(|a, b| a.executable.package == b.executable.package)
    {
        let mut suite = TestSuite::new(results[0].executable.package.as_str());
        for result in results {
            let status = match failure_reason(&result.status) {
                None => TestCaseStatus::success(),
                Some(reason) => {
                    let kind = if matches!(result.status, TestRunStatus::SpawnFailed(_)) {
                        NonSuccessKind::Error
                    } else {
                        NonSuccessKind::Failure
                    };
                    let mut status = TestCaseStatus::non_success(kind);
                    status.set_message(reason);
                    status
                }
            };
            let mut case = TestCase::new(result.executable.target.as_str(), status);
            case.set_classname(result.executable.package.as_str())
                .set_time(result.duration)
                .set_system_out(xml_text(&result.stdout))
                .set_system_err(xml_text(&result.stderr));
            if result.output_cut_off {
                case.add_property(("output-cut-off", "true"));
            }
            suite.add_test_case(case);
        }
        report.add_test_suite(suite);
    }
    report
}

/// Test output as XML text, decoded lossily.  `quick-junit` drops
/// ANSI escapes and control characters but keeps U+FFFE and U+FFFF,
/// which XML also forbids, so they become replacement characters.
fn xml_text(output: &[u8]) -> String {
    String::from_utf8_lossy(output).replace(['\u{fffe}', '\u{ffff}'], "\u{fffd}")
}

/// Errors that stop the runner itself.  A test that fails, times
/// out, or cannot start is a [`TestRunStatus`], not an error.
#[derive(Debug, Error)]
pub enum TestRunError {
    /// Waiting for a running test executable to exit failed.
    #[error("failed to wait for test target `{package}:{target}` ({})", .executable.display())]
    Wait {
        package: String,
        target: String,
        executable: PathBuf,
        #[source]
        source: io::Error,
    },
    /// Killing a test executable that ran past its timeout failed.
    #[error("failed to kill timed-out test target `{package}:{target}` ({})", .executable.display())]
    Kill {
        package: String,
        target: String,
        executable: PathBuf,
        #[source]
        source: io::Error,
    },
    /// Reading stdout / stderr from the child process failed.
    #[error("failed to read captured test output")]
    OutputIo(#[source] io::Error),
    /// Writing captured stdout / stderr to the sink failed.  The
    /// runner stops at the first failure rather than continuing
    /// silently.
    #[error("failed to write captured test output")]
    SinkIo(#[source] io::Error),
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use std::assert_matches;
    use std::collections::BTreeSet;
    use std::path::Path;

    // The fixture-based tests below run a fake test executable.  On Unix
    // that fixture is a `#!/bin/sh` script marked executable; Windows
    // has no equivalent that `Command::new` can spawn directly (a
    // `.bat` needs `cmd`, a real `.exe` needs a compiler), so those
    // tests are Unix-only.  The production `cabin test` path is covered
    // on Windows by the `library-with-tests` example end-to-end test,
    // which runs real compiled `.exe` test targets.
    //
    // Only the `sh` child opens the fixture for writing: a child that
    // another test's thread forks while this process holds it open keeps
    // the descriptor until its own exec, and Linux refuses to exec a file
    // open for writing (ETXTBSY).
    #[cfg(unix)]
    fn write_executable(file: &assert_fs::fixture::ChildPath, body: &str) {
        let status = std::process::Command::new("sh")
            .args(["-c", r#"printf %s "$2" >"$1" && chmod 755 "$1""#, "sh"])
            .arg(file.path())
            .arg(body)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn plan_orders_executables_by_package_then_target() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[workspace]
members = ["alpha", "beta"]
"#,
            )
            .unwrap();
        for name in ["alpha", "beta"] {
            dir.child(format!("{name}/cabin.toml"))
                .write_str(&format!(
                    r#"[package]
name = "{name}"
version = "1.0.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.utility]
type = "library"
sources = ["lib.c"]

[target.zeta]
type = "test"
sources = ["test.c"]

[target.middle]
type = "test"
sources = ["test.cc"]
"#
                ))
                .unwrap();
        }
        let mut packages = cabin_workspace::load_workspace(dir.join("cabin.toml")).unwrap();
        let [alpha, beta] = ["alpha", "beta"].map(|name| packages.index_of(name).unwrap());
        packages.primary_packages = vec![beta, alpha];
        // Supply both dimensions in reverse order, regardless of manifest ordering.
        for package in &mut packages.packages {
            package.package.targets.sort_by(|a, b| b.name.cmp(&a.name));
        }
        let graph = BuildGraph {
            dialect: cabin_build::Dialect::GnuLike,
            actions: vec![],
            default_outputs: vec![],
            target_outputs: BTreeMap::from([
                (("alpha".into(), "utility".into()), "lib.a".into()),
                (("alpha".into(), "zeta".into()), "first-c".into()),
                (("alpha".into(), "middle".into()), "first-cxx".into()),
                (("beta".into(), "middle".into()), "second-cxx".into()),
            ]),
            shared_libraries: BTreeMap::new(),
            exports: BTreeMap::new(),
            plugins: BTreeMap::new(),
            planned_packages: BTreeSet::new(),
            build_context_packages: BTreeSet::new(),
            compile_commands: vec![],
            standard_violations: vec![],
            standard_compat_violations: vec![],
            pch_notes: vec![],
            flag_stamps: BTreeMap::new(),
        };
        let expected = |idx: usize, target: &str, path: &str| TestExecutable {
            package: packages.packages[idx].package.name.to_string(),
            target: target.to_owned(),
            executable: path.into(),
            working_dir: packages.packages[idx].manifest_dir.clone(),
            env: BTreeMap::new(),
        };
        let all = [
            expected(alpha, "middle", "first-cxx"),
            expected(alpha, "zeta", "first-c"),
            expected(beta, "middle", "second-cxx"),
        ];
        assert_eq!(plan_tests(&packages, &graph, None).executables, all);
        packages.primary_packages = vec![beta];
        assert_eq!(plan_tests(&packages, &graph, None).executables, all[2..]);
        assert!(plan_tests(&packages, &graph, Some(&[])).is_empty());
        let plan = plan_tests(&packages, &graph, Some(&[alpha]));
        assert_eq!(plan.executables, all[..2]);
        assert_eq!((plan.len(), plan.is_empty()), (2, false));

        let summary = TestSummary {
            results: plan
                .executables
                .iter()
                .map(|e| TestRunResult {
                    executable: e.clone(),
                    status: TestRunStatus::Passed,
                    duration: Duration::ZERO,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    output_cut_off: false,
                })
                .collect(),
            elapsed: Duration::ZERO,
        };
        assert_eq!(summary.total(), 2);
        assert_eq!(summary.passed(), 2);
        assert!(summary.all_passed());
        assert_eq!(
            render_summary_line(&summary, 0),
            "test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s"
        );
    }

    fn result_for(target: &str, status: TestRunStatus) -> TestRunResult {
        TestRunResult {
            executable: TestExecutable {
                target: target.into(),
                ..executable(Path::new("/tmp"), "x")
            },
            status,
            duration: Duration::ZERO,
            stdout: Vec::new(),
            stderr: Vec::new(),
            output_cut_off: false,
        }
    }

    #[test]
    fn junit_report_has_one_case_per_executable_grouped_by_package() {
        let mut passed = result_for("pass_test", TestRunStatus::Passed);
        passed.executable.package = "alpha".into();
        passed.duration = Duration::from_millis(1500);
        // A byte that is not UTF-8, then U+FFFE and U+FFFF.
        passed.stdout = b"<&> \xff \xef\xbf\xbe\xef\xbf\xbf".to_vec();
        passed.output_cut_off = true;
        let mut exited = result_for("exit_test", TestRunStatus::Failed(ExitStatusKind::Code(1)));
        exited.stderr = b"boom".to_vec();
        let summary = TestSummary {
            results: vec![
                passed,
                exited,
                result_for(
                    "signal_test",
                    TestRunStatus::Failed(ExitStatusKind::Signal("9".to_owned())),
                ),
                result_for("odd_test", TestRunStatus::Failed(ExitStatusKind::Unknown)),
                result_for("hang_test", TestRunStatus::TimedOut(Duration::from_secs(5))),
                result_for("gone_test", TestRunStatus::SpawnFailed("not found".into())),
            ],
            elapsed: Duration::from_secs(2),
        };

        let xml = junit_report(&summary).to_string().unwrap();
        let report = Report::deserialize_from_str(&xml).unwrap();

        let [alpha, demo] = &report.test_suites[..] else {
            panic!("expected two suites: {xml}");
        };
        assert_eq!((alpha.name.as_str(), alpha.tests), ("alpha", 1));
        assert_eq!(
            (demo.name.as_str(), demo.tests, demo.failures, demo.errors),
            ("demo", 5, 4, 1)
        );
        let pass = &alpha.test_cases[0];
        assert_eq!(pass.classname.as_ref().unwrap().as_str(), "alpha");
        assert_eq!(pass.time, Some(Duration::from_millis(1500)));
        assert_eq!(
            pass.system_out.as_ref().unwrap().as_str(),
            "<&> \u{fffd} \u{fffd}\u{fffd}"
        );
        let property = &pass.properties[0];
        assert_eq!(
            (property.name.as_str(), property.value.as_str()),
            ("output-cut-off", "true")
        );
        let exit = &demo.test_cases[0];
        assert_eq!(exit.system_err.as_ref().unwrap().as_str(), "boom");
        let outcomes: Vec<_> = demo
            .test_cases
            .iter()
            .map(|case| match &case.status {
                TestCaseStatus::NonSuccess { kind, message, .. } => {
                    (*kind, message.as_ref().unwrap().as_str())
                }
                status => panic!("unexpected {status:?}"),
            })
            .collect();
        assert_eq!(
            outcomes,
            [
                (NonSuccessKind::Failure, "exit 1"),
                (NonSuccessKind::Failure, "terminated by signal 9"),
                (NonSuccessKind::Failure, "unknown exit status"),
                (NonSuccessKind::Failure, "timed out after 5s"),
                (NonSuccessKind::Error, "could not start: not found"),
            ]
        );
    }

    #[test]
    fn epilogue_is_blank_line_plus_summary_when_everything_passes() {
        let summary = TestSummary {
            results: vec![result_for("pass_test", TestRunStatus::Passed)],
            elapsed: Duration::ZERO,
        };
        assert_eq!(
            render_epilogue(&summary, 2),
            "\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 2 filtered out; finished in 0.00s"
        );
    }

    #[test]
    fn epilogue_recaps_failed_test_names_before_the_summary() {
        let summary = TestSummary {
            results: vec![
                result_for("fail_test", TestRunStatus::Failed(ExitStatusKind::Code(1))),
                result_for("pass_test", TestRunStatus::Passed),
            ],
            elapsed: Duration::ZERO,
        };
        assert_eq!(
            render_epilogue(&summary, 0),
            r"
failures:
    demo:fail_test

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s"
        );
    }

    #[test]
    #[cfg(unix)]
    fn run_tests_reports_pass_and_fail_in_summary() {
        let dir = TempDir::new().unwrap();
        let plan = TestPlan {
            executables: vec![
                script(&dir, "fail_test", "exit 1\n"),
                script(&dir, "pass_test", "exit 0\n"),
            ],
        };
        let mut sink = Recorder::default();
        let summary = run_tests(&plan, &options(1, None), &mut sink).unwrap();
        assert_eq!(summary.total(), 2);
        assert_eq!(summary.passed(), 1);
        assert_eq!(summary.failed(), 1);
        assert!(!summary.all_passed());
        // execution order matches the plan's input order
        // (run_tests does not re-sort; that is plan_tests's job).
        assert_eq!(summary.results[0].executable.target, "fail_test");
        assert_eq!(
            summary.results[0].status,
            TestRunStatus::Failed(ExitStatusKind::Code(1))
        );
        assert_eq!(summary.results[1].executable.target, "pass_test");
        assert!(summary.results[1].status.is_success());
        // the sink saw each completion as it happened, in order.
        assert_eq!(sink.finished(), ["fail_test", "pass_test"]);
    }

    #[test]
    #[cfg(unix)]
    fn run_tests_forwards_output_before_process_exits() {
        struct MarkerSink {
            marker: PathBuf,
        }

        impl TestOutputSink for MarkerSink {
            fn write_stdout(
                &mut self,
                _executable: &TestExecutable,
                bytes: &[u8],
            ) -> io::Result<()> {
                if bytes
                    .windows("ready".len())
                    .any(|window| window == b"ready")
                {
                    std::fs::write(&self.marker, b"seen")?;
                }
                Ok(())
            }

            fn write_stderr(
                &mut self,
                _executable: &TestExecutable,
                _bytes: &[u8],
            ) -> io::Result<()> {
                Ok(())
            }
        }

        let dir = TempDir::new().unwrap();
        let marker = dir.child("sink-saw-output");
        let mut test = script(
            &dir,
            "streaming_test",
            r#"printf 'ready\n'
i=0
while [ "$i" -lt 40 ]; do
  if [ -f "$MARKER" ]; then
    exit 0
  fi
  i=$((i + 1))
  sleep 0.05
done
exit 42
"#,
        );
        test.env
            .insert("MARKER".to_owned(), marker.path().as_os_str().to_owned());
        let plan = TestPlan {
            executables: vec![test],
        };
        let mut sink = MarkerSink {
            marker: marker.to_path_buf(),
        };
        let summary = run_tests(&plan, &options(1, None), &mut sink).unwrap();

        assert!(summary.all_passed(), "{summary:?}");
        assert_eq!(summary.results[0].stdout, b"ready\n");
    }

    fn options(jobs: usize, timeout: Option<Duration>) -> TestRunOptions {
        TestRunOptions {
            args: Vec::new(),
            jobs: NonZeroUsize::new(jobs).unwrap(),
            timeout,
            runner: Vec::new(),
        }
    }

    /// Records every sink call, in order, as `(target, call, bytes)`.
    #[derive(Default)]
    struct Recorder {
        calls: Vec<(String, &'static str, Vec<u8>)>,
    }

    impl Recorder {
        fn finished(&self) -> Vec<&str> {
            self.calls
                .iter()
                .filter(|(_, call, _)| *call == "finished")
                .map(|(target, ..)| target.as_str())
                .collect()
        }
    }

    impl TestOutputSink for Recorder {
        fn write_stdout(&mut self, e: &TestExecutable, b: &[u8]) -> io::Result<()> {
            self.calls.push((e.target.clone(), "stdout", b.to_vec()));
            Ok(())
        }
        fn write_stderr(&mut self, e: &TestExecutable, b: &[u8]) -> io::Result<()> {
            self.calls.push((e.target.clone(), "stderr", b.to_vec()));
            Ok(())
        }
        fn test_finished(&mut self, result: &TestRunResult) -> io::Result<()> {
            self.calls
                .push((result.executable.target.clone(), "finished", Vec::new()));
            Ok(())
        }
    }

    /// The test `name` of package `demo`, at `dir/name` and run in `dir`.
    fn executable(dir: &Path, name: &str) -> TestExecutable {
        TestExecutable {
            package: "demo".into(),
            target: name.into(),
            executable: dir.join(name),
            working_dir: dir.to_path_buf(),
            env: BTreeMap::new(),
        }
    }

    /// A `#!/bin/sh` test executable named `name`, run in `dir`.
    #[cfg(unix)]
    fn script(dir: &TempDir, name: &str, body: &str) -> TestExecutable {
        write_executable(&dir.child(name), &format!("#!/bin/sh\n{body}"));
        executable(dir.path(), name)
    }

    #[test]
    #[cfg(unix)]
    fn run_tests_runs_executables_concurrently() {
        let dir = TempDir::new().unwrap();
        // Each waits up to ten seconds for the other to start, so
        // both pass only when they run at the same time.
        let rendezvous = |me: &str, other: &str| {
            script(
                &dir,
                &format!("{me}_test"),
                &format!(
                    r#"touch {me}.started
i=0
while [ ! -f {other}.started ]; do
  i=$((i + 1))
  [ "$i" -gt 200 ] && exit 3
  sleep 0.05
done
"#
                ),
            )
        };
        let plan = TestPlan {
            executables: vec![
                rendezvous("a", "b"),
                rendezvous("b", "a"),
                script(&dir, "fail_test", "exit 7\n"),
            ],
        };

        let summary = run_tests(&plan, &options(2, None), &mut Recorder::default()).unwrap();

        let statuses: Vec<(&str, &TestRunStatus)> = summary
            .results
            .iter()
            .map(|r| (r.executable.target.as_str(), &r.status))
            .collect();
        assert_eq!(
            statuses,
            [
                ("a_test", &TestRunStatus::Passed),
                ("b_test", &TestRunStatus::Passed),
                ("fail_test", &TestRunStatus::Failed(ExitStatusKind::Code(7))),
            ]
        );
    }

    #[test]
    #[cfg(unix)]
    fn run_tests_kills_a_test_past_its_timeout() {
        let dir = TempDir::new().unwrap();
        let plan = TestPlan {
            executables: vec![script(&dir, "hang_test", "exec sleep 30\n")],
        };
        let limit = Duration::from_millis(200);
        let started = Instant::now();

        let summary = run_tests(&plan, &options(1, Some(limit)), &mut Recorder::default()).unwrap();

        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(summary.results[0].status, TestRunStatus::TimedOut(limit));
        assert!(summary.results[0].duration >= limit);
        assert!(!summary.results[0].output_cut_off);
    }

    #[test]
    #[cfg(unix)]
    fn run_tests_credits_each_silent_exit_to_its_own_test() {
        let dir = TempDir::new().unwrap();
        // Silent tests have nothing but their exit to tell apart, and
        // distinct exit codes show an exit credited to the wrong test.
        let plan = TestPlan {
            executables: (0..12)
                .map(|code| script(&dir, &format!("t{code:02}_test"), &format!("exit {code}\n")))
                .collect(),
        };

        let summary = run_tests(&plan, &options(4, None), &mut Recorder::default()).unwrap();

        let statuses: Vec<TestRunStatus> = summary.results.into_iter().map(|r| r.status).collect();
        let expected: Vec<TestRunStatus> = (0..12)
            .map(|code| match code {
                0 => TestRunStatus::Passed,
                code => TestRunStatus::Failed(ExitStatusKind::Code(code)),
            })
            .collect();
        assert_eq!(statuses, expected);
    }

    #[test]
    #[cfg(unix)]
    fn run_tests_keeps_the_status_of_a_test_that_exited_before_its_kill() {
        // Long enough for the test to start and print on a loaded host.
        const LIMIT: Duration = Duration::from_secs(2);
        // Holds the runner until the test has exited and its timeout has
        // passed, so the runner kills a test whose exit is still queued
        // behind its output.
        struct StallingSink(PathBuf);
        impl TestOutputSink for StallingSink {
            fn write_stdout(&mut self, _e: &TestExecutable, _b: &[u8]) -> io::Result<()> {
                std::fs::write(self.0.join("seen"), b"")?;
                let pid = std::fs::read_to_string(self.0.join("test.pid"))?;
                let started = Instant::now();
                while Command::new("kill")
                    .args(["-0", pid.trim()])
                    .stderr(Stdio::null())
                    .status()?
                    .success()
                {
                    assert!(
                        started.elapsed() < Duration::from_secs(10),
                        "test never exited"
                    );
                    thread::sleep(Duration::from_millis(10));
                }
                thread::sleep(LIMIT);
                Ok(())
            }
            fn write_stderr(&mut self, _e: &TestExecutable, _b: &[u8]) -> io::Result<()> {
                Ok(())
            }
        }

        let dir = TempDir::new().unwrap();
        let plan = TestPlan {
            executables: vec![script(
                &dir,
                "quick_test",
                r"echo $$ > test.pid
echo hi
while [ ! -f seen ]; do sleep 0.01; done
exit 3
",
            )],
        };
        let mut sink = StallingSink(dir.path().to_path_buf());

        let summary = run_tests(&plan, &options(1, Some(LIMIT)), &mut sink).unwrap();

        assert_eq!(
            summary.results[0].status,
            TestRunStatus::Failed(ExitStatusKind::Code(3))
        );
    }

    #[test]
    #[cfg(unix)]
    fn run_tests_stops_reading_output_a_leftover_process_holds() {
        let dir = TempDir::new().unwrap();
        // The background `sleep` inherits the test's stdout and
        // stderr and outlives it.
        let plan = TestPlan {
            executables: vec![script(&dir, "leak_test", "echo before\nsleep 30 &\n")],
        };
        let started = Instant::now();

        let summary = run_tests(&plan, &options(1, None), &mut Recorder::default()).unwrap();

        assert!(started.elapsed() < Duration::from_secs(10));
        let result = &summary.results[0];
        assert_eq!(result.status, TestRunStatus::Passed);
        assert!(result.output_cut_off);
        assert_eq!(result.stdout, b"before\n");
        assert_eq!(
            render_result_line(result),
            "test demo:leak_test ... ok (output cut off)"
        );
    }

    #[test]
    #[cfg(unix)]
    fn run_tests_starts_the_output_grace_when_it_sees_the_exit() {
        // Holds the runner past the test's exit and its grace second.
        // The test waits for `seen`, so it exits only once the runner
        // is stalled here.
        struct StallingSink(PathBuf);
        impl TestOutputSink for StallingSink {
            fn write_stdout(&mut self, _e: &TestExecutable, b: &[u8]) -> io::Result<()> {
                if b.starts_with(b"before") {
                    std::fs::write(self.0.join("seen"), b"")?;
                    std::thread::sleep(Duration::from_secs(2));
                }
                Ok(())
            }
            fn write_stderr(&mut self, _e: &TestExecutable, _b: &[u8]) -> io::Result<()> {
                Ok(())
            }
        }

        let dir = TempDir::new().unwrap();
        // `after` is written within a second of the exit, by a leftover
        // that keeps stdout open.
        let plan = TestPlan {
            executables: vec![script(
                &dir,
                "late_test",
                r"echo before
while [ ! -f seen ]; do sleep 0.01; done
(sleep 0.3; echo after; sleep 30) &
",
            )],
        };
        let mut sink = StallingSink(dir.path().to_path_buf());

        let summary = run_tests(&plan, &options(1, None), &mut sink).unwrap();

        let result = &summary.results[0];
        assert!(result.output_cut_off);
        assert_eq!(result.stdout, b"before\nafter\n");
    }

    #[test]
    #[cfg(unix)]
    fn run_tests_handles_all_output_a_slow_sink_still_holds() {
        struct SlowSink(Vec<u8>);
        impl TestOutputSink for SlowSink {
            fn write_stdout(&mut self, _e: &TestExecutable, b: &[u8]) -> io::Result<()> {
                std::thread::sleep(Duration::from_millis(400));
                self.0.extend_from_slice(b);
                Ok(())
            }
            fn write_stderr(&mut self, _e: &TestExecutable, _b: &[u8]) -> io::Result<()> {
                Ok(())
            }
        }

        let dir = TempDir::new().unwrap();
        // Five separate writes, all made long before the sink has
        // taken them, and a leftover holding only stderr: stdout
        // closes while most writes still wait, and must not be cut.
        let plan = TestPlan {
            executables: vec![script(
                &dir,
                "chatty_test",
                "sleep 30 >/dev/null &\nfor i in 1 2 3 4 5; do echo \"$i\"; sleep 0.02; done\n",
            )],
        };
        let mut sink = SlowSink(Vec::new());

        let summary = run_tests(&plan, &options(1, None), &mut sink).unwrap();

        assert!(summary.results[0].output_cut_off);
        assert_eq!(summary.results[0].stdout, b"1\n2\n3\n4\n5\n");
        assert_eq!(sink.0, b"1\n2\n3\n4\n5\n");
    }

    #[test]
    fn run_tests_reports_spawn_failures_and_keeps_going() {
        let dir = TempDir::new().unwrap();
        let plan = TestPlan {
            executables: vec![
                executable(dir.path(), "a_test"),
                executable(dir.path(), "b_test"),
            ],
        };
        let mut sink = Recorder::default();

        let summary = run_tests(&plan, &options(1, None), &mut sink).unwrap();

        for result in &summary.results {
            assert_matches!(result.status, TestRunStatus::SpawnFailed(_), "{result:?}");
        }
        assert_eq!(summary.failed(), 2);
        assert_eq!(sink.finished(), ["a_test", "b_test"]);
    }

    #[test]
    #[cfg(unix)]
    fn run_tests_hands_each_executable_to_the_runner() {
        let dir = TempDir::new().unwrap();
        let runner = dir.child("runner");
        write_executable(&runner, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n");
        // Not executable: only the runner can start it.
        let test = dir.child("cross_test");
        test.write_str("").unwrap();
        let plan = TestPlan {
            executables: vec![executable(dir.path(), "cross_test")],
        };
        let options = TestRunOptions {
            args: vec!["--filter".into()],
            runner: vec![runner.to_str().unwrap().to_owned(), "-L".to_owned()],
            ..options(1, None)
        };

        let summary = run_tests(&plan, &options, &mut Recorder::default()).unwrap();

        assert!(summary.all_passed(), "{summary:?}");
        assert_eq!(
            String::from_utf8_lossy(&summary.results[0].stdout),
            format!("-L\n{}\n--filter\n", test.display())
        );
    }

    #[test]
    fn run_tests_names_a_runner_that_cannot_start() {
        let dir = TempDir::new().unwrap();
        let plan = TestPlan {
            executables: vec![executable(dir.path(), "cross_test")],
        };
        let missing = dir.path().join("no-such-runner");
        let options = TestRunOptions {
            runner: vec![missing.to_str().unwrap().to_owned()],
            ..options(1, None)
        };

        let summary = run_tests(&plan, &options, &mut Recorder::default()).unwrap();

        let TestRunStatus::SpawnFailed(error) = &summary.results[0].status else {
            panic!("{summary:?}");
        };
        assert!(
            error.contains(&format!("runner `{}`", missing.display())),
            "{error}"
        );
    }

    #[test]
    #[cfg(unix)]
    fn run_tests_hands_over_concurrent_output_whole() {
        const MIB: usize = 1 << 20;
        let dir = TempDir::new().unwrap();
        // A mebibyte per stream is far past a pipe's buffer, so a
        // runner that stopped draining would deadlock; `\377` is not
        // UTF-8.
        let body = |byte: char| {
            format!(
                r"head -c {MIB} /dev/zero | tr '\0' '{byte}'
printf '\377'
head -c {MIB} /dev/zero | tr '\0' '{byte}' >&2
"
            )
        };
        let plan = TestPlan {
            executables: vec![
                script(&dir, "a_test", &body('a')),
                script(&dir, "b_test", &body('b')),
            ],
        };
        let mut sink = Recorder::default();

        let summary = run_tests(&plan, &options(2, None), &mut sink).unwrap();

        for (result, byte) in summary.results.iter().zip(*b"ab") {
            let mut stdout = vec![byte; MIB];
            stdout.push(0xff);
            assert!(
                result.stdout == stdout,
                "{} stdout differs",
                result.executable.target
            );
            assert!(
                result.stderr == vec![byte; MIB],
                "{} stderr differs",
                result.executable.target
            );
        }
        // Each test's output reaches the sink in one piece per
        // stream, right before its result.
        let mut calls: Vec<(&str, &str, usize)> = sink
            .calls
            .iter()
            .map(|(target, call, bytes)| (target.as_str(), *call, bytes.len()))
            .collect();
        calls.sort_by_key(|&(target, ..)| target);
        assert_eq!(
            calls,
            [
                ("a_test", "stdout", MIB + 1),
                ("a_test", "stderr", MIB),
                ("a_test", "finished", 0),
                ("b_test", "stdout", MIB + 1),
                ("b_test", "stderr", MIB),
                ("b_test", "finished", 0),
            ]
        );
    }

    #[test]
    #[cfg(unix)]
    fn run_tests_kills_running_tests_when_the_sink_fails() {
        struct FailingSink;
        impl TestOutputSink for FailingSink {
            fn write_stdout(&mut self, _e: &TestExecutable, _b: &[u8]) -> io::Result<()> {
                Err(io::Error::other("sink closed"))
            }
            fn write_stderr(&mut self, _e: &TestExecutable, _b: &[u8]) -> io::Result<()> {
                Ok(())
            }
        }

        let dir = TempDir::new().unwrap();
        let plan = TestPlan {
            executables: vec![
                script(&dir, "hang_test", "echo $$ > hang.pid\nexec sleep 30\n"),
                script(
                    &dir,
                    "quick_test",
                    "while [ ! -s hang.pid ]; do sleep 0.01; done\necho done\n",
                ),
            ],
        };
        let started = Instant::now();

        let err = run_tests(&plan, &options(2, None), &mut FailingSink).unwrap_err();

        assert_matches!(err, TestRunError::SinkIo(_), "{err}");
        assert!(started.elapsed() < Duration::from_secs(10));
        let pid = std::fs::read_to_string(dir.child("hang.pid").path()).unwrap();
        let alive = Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(!alive, "the still-running test must be killed");
    }

    #[test]
    fn render_result_line_describes_each_outcome() {
        for (status, label) in [
            (TestRunStatus::Passed, "ok"),
            (
                TestRunStatus::Failed(ExitStatusKind::Code(42)),
                "FAILED (exit 42)",
            ),
            (
                TestRunStatus::Failed(ExitStatusKind::Signal("9".to_owned())),
                "FAILED (terminated by signal 9)",
            ),
            (
                TestRunStatus::TimedOut(Duration::from_secs(30)),
                "FAILED (timed out after 30s)",
            ),
            (
                TestRunStatus::SpawnFailed("permission denied".to_owned()),
                "FAILED (could not start: permission denied)",
            ),
            (
                TestRunStatus::SpawnFailed("`run\u{1b}]0;t\u{7}` not found".to_owned()),
                "FAILED (could not start: `run\\u{1b}]0;t\\u{7}` not found)",
            ),
        ] {
            assert_eq!(
                render_result_line(&result_for("fail_test", status)),
                format!("test demo:fail_test ... {label}")
            );
        }
    }

    #[test]
    fn streaming_sink_skips_empty_output() {
        let mut sink = StreamingSink {
            stdout: Vec::<u8>::new(),
            stderr: Vec::<u8>::new(),
        };
        let exe = executable(Path::new("/tmp"), "x");
        sink.write_stdout(&exe, &[]).unwrap();
        sink.write_stderr(&exe, &[]).unwrap();
        assert!(sink.stdout.is_empty());
        assert!(sink.stderr.is_empty());
        sink.write_stdout(&exe, b"hello").unwrap();
        sink.test_finished(&TestRunResult {
            executable: exe,
            status: TestRunStatus::Passed,
            duration: Duration::ZERO,
            stdout: Vec::new(),
            stderr: Vec::new(),
            output_cut_off: false,
        })
        .unwrap();
        let out = String::from_utf8(sink.stdout).unwrap();
        assert!(out.contains("---- stdout: demo:x ----"));
        assert!(out.contains("hello"));
        assert!(out.contains("test demo:x ... ok\n"));
        assert!(out.ends_with('\n'));
    }

    #[test]
    fn retry_on_etxtbsy_retries_until_spawn_succeeds() {
        let mut calls = 0;
        let result = retry_on_etxtbsy(8, Duration::ZERO, || {
            calls += 1;
            if calls < 3 {
                Err(io::Error::from(io::ErrorKind::ExecutableFileBusy))
            } else {
                Ok(99)
            }
        });
        assert_eq!(result.unwrap(), 99);
        assert_eq!(calls, 3);
    }

    #[test]
    fn retry_on_etxtbsy_gives_up_after_max_attempts() {
        let mut calls = 0;
        let result: io::Result<()> = retry_on_etxtbsy(4, Duration::ZERO, || {
            calls += 1;
            Err(io::Error::from(io::ErrorKind::ExecutableFileBusy))
        });
        assert_eq!(
            result.unwrap_err().kind(),
            io::ErrorKind::ExecutableFileBusy
        );
        assert_eq!(calls, 4);
    }

    #[test]
    fn retry_on_etxtbsy_does_not_retry_other_errors() {
        let mut calls = 0;
        let result: io::Result<()> = retry_on_etxtbsy(8, Duration::ZERO, || {
            calls += 1;
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(calls, 1);
    }

    #[test]
    fn streamed_output_is_labeled_by_its_stream_and_ends_a_line() {
        let test = result_for("x", TestRunStatus::Passed).executable;
        for payload in ["text", "text\n"] {
            let mut sink = StreamingSink {
                stdout: Vec::new(),
                stderr: Vec::new(),
            };
            sink.write_stdout(&test, payload.as_bytes()).unwrap();
            assert_eq!(sink.stdout, b"---- stdout: demo:x ----\ntext\n");
            assert_eq!(sink.stderr, b"");
            sink.stdout.clear();
            sink.write_stderr(&test, payload.as_bytes()).unwrap();
            assert_eq!(sink.stdout, b"");
            assert_eq!(sink.stderr, b"---- stderr: demo:x ----\ntext\n");
        }
    }

    /// The first two run until the third starts, or for at least 0.3 seconds.
    #[cfg(unix)]
    #[test]
    fn run_tests_starts_no_more_than_the_allowed_jobs() {
        let dir = TempDir::new().unwrap();
        let waits = r#"i=0
while [ "$i" -lt 30 ]; do
  if [ -f third ]; then
    [ -f ended ] && exit 0
    exit 4
  fi
  i=$((i + 1))
  sleep 0.01
done
touch ended
"#;
        let plan = TestPlan {
            executables: vec![
                script(&dir, "a", waits),
                script(&dir, "b", waits),
                script(&dir, "c", "touch third\n"),
            ],
        };
        let summary = run_tests(&plan, &options(2, None), &mut Recorder::default()).unwrap();
        assert_eq!(summary.results.len(), 3);
        assert!(summary.all_passed(), "{summary:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_test_starts_in_its_directory() {
        let dir = TempDir::new().unwrap();
        let inner = dir.child("inner");
        inner.create_dir_all().unwrap();
        let mut test = script(&dir, "x", "pwd -P\n");
        test.working_dir = inner.to_path_buf();
        let plan = TestPlan {
            executables: vec![test],
        };
        let limit = Some(Duration::from_secs(20));
        let summary = run_tests(&plan, &options(1, limit), &mut Recorder::default()).unwrap();
        assert!(summary.all_passed(), "{summary:?}");
        let inner = inner.path().canonicalize().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&summary.results[0].stdout),
            format!("{}\n", inner.display())
        );
    }

    /// Whether `error` keeps `cause`, perhaps among other words.
    fn says(error: &io::Error, cause: &str) -> bool {
        error.to_string().contains(cause)
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_read_sink_or_wait_has_its_own_kind() {
        use std::os::unix::process::ExitStatusExt;

        struct Broken;
        impl TestOutputSink for Broken {
            fn write_stdout(&mut self, _: &TestExecutable, _: &[u8]) -> io::Result<()> {
                Err(io::Error::other("sink-is-full"))
            }
            fn write_stderr(&mut self, _: &TestExecutable, _: &[u8]) -> io::Result<()> {
                Err(io::Error::other("sink-is-full"))
            }
        }

        let dir = TempDir::new().unwrap();
        let executable = script(&dir, "x", "exit 0\n");
        let (events, _rx) = mpsc::channel();
        // Each error ends the run, so each needs a run of its own.
        let spawn = || RunningTest::spawn(0, &executable, &options(1, None), &events).unwrap();
        let output = |stream| TestEventKind::Output(stream, b"text".to_vec());
        for (event, from_sink) in [
            (output(OutputStream::Stdout), true),
            (output(OutputStream::Stderr), true),
            (
                TestEventKind::ReadFailed(io::Error::other("pipe-is-lost")),
                false,
            ),
        ] {
            match spawn().record(event, true, &mut Broken).unwrap_err() {
                TestRunError::SinkIo(source) => {
                    assert!(from_sink && says(&source, "sink-is-full"), "{source}");
                }
                TestRunError::OutputIo(source) => {
                    assert!(!from_sink && says(&source, "pipe-is-lost"), "{source}");
                }
                other => panic!("{other}"),
            }
        }

        let failed = || Err(io::Error::other("child-is-gone"));
        assert_matches!(
            spawn().record_exit(failed()),
            Err(TestRunError::Wait { package, target, executable: path, source })
                if package == "demo"
                    && target == "x"
                    && path == executable.executable
                    && says(&source, "child-is-gone")
        );
        // The first exit stays, with its time.
        let mut test = spawn();
        test.record_exit(Ok(ExitStatus::from_raw(0))).unwrap();
        let first = test.exited.clone();
        assert_matches!(first, Some((_, TestRunStatus::Passed)));
        test.record_exit(Ok(ExitStatus::from_raw(9))).unwrap();
        test.record_exit(failed()).unwrap();
        assert_eq!(test.exited, first);
    }

    #[test]
    fn an_output_reader_goes_on_after_an_interruption_and_ends_at_an_error() {
        struct Scripted(std::vec::IntoIter<io::Result<&'static [u8]>>);
        impl Read for Scripted {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.0.next().unwrap_or(Ok(b""))?.read(buf)
            }
        }
        let (events, rx) = mpsc::channel();
        let closed = Arc::new(AtomicU8::new(0));
        let reader = Scripted(
            vec![
                Err(io::ErrorKind::Interrupted.into()),
                Ok(&b"text"[..]),
                Err(io::Error::other("pipe-is-lost")),
                Ok(&b"more"[..]),
            ]
            .into_iter(),
        );
        spawn_output_reader(3, OutputStream::Stderr, reader, events, closed.clone());
        let seen: Vec<TestEvent> = rx.iter().collect();
        assert!(seen.iter().all(|event| event.index == 3));
        let [output, failure] = <[TestEvent; 2]>::try_from(seen).ok().unwrap();
        assert!(matches!(
            output.kind,
            TestEventKind::Output(OutputStream::Stderr, text) if text == b"text"
        ));
        assert!(matches!(
            failure.kind,
            TestEventKind::ReadFailed(error) if says(&error, "pipe-is-lost")
        ));
        assert_eq!(closed.load(Ordering::Relaxed), 0, "no end of file");
    }
}
