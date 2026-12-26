//! Glue between Cabin's CLI surface and the typed
//! [`cabin_core::Verbosity`].
//!
//! Two pieces live here:
//! - [`resolve_verbosity`] applies Cabin's documented precedence
//!   rule: CLI > `CABIN_TERM_VERBOSE` / `CABIN_TERM_QUIET` env
//!   vars > config `term.verbose` / `term.quiet` > default;
//! - [`Reporter`] is the small, typed display context every
//!   subcommand uses to emit Cabin-owned status / verbose /
//!   very-verbose lines.  It honors `--quiet` and `--verbose`
//!   so the verbosity check does not have to be re-implemented
//!   per call site.
//!
//! Stream policy: human-facing commands (`cabin build`, `cabin
//! run`, `cabin test`, `cabin clean`, `cabin vendor`, `cabin
//! init`, `cabin new`, `cabin package`, `cabin publish`) emit
//! status to **stdout**; JSON-emitting commands (`cabin resolve
//! --format json`, `cabin update --format json`, …) emit
//! progress to **stderr** so the JSON document on stdout stays
//! machine-parseable.  The reporter's status method only takes
//! the stdout-bound, banner-formatted spelling - JSON-emitting
//! commands surface progress through `aux_verbose` instead so
//! the default-verbosity stdout stays empty.
//!
//! Work that runs beside other work on threads of its own can have
//! what its reporters write [`capture`]d and written in one piece once
//! it is done, so one piece of work's lines never interleave with
//! another's.

use std::cell::RefCell;
use std::fmt;
use std::io::{self, Write};
use std::sync::{Arc, Mutex, PoisonError};

use cabin_config::{
    ConfigDiscoveryInputs, EffectiveConfig, discover_config_files, merge_loaded_files,
};
use cabin_core::{ConfigValueSource, Verbosity, VerbosityEnvError};

/// Discover the user-level Cabin config (no workspace context)
/// and return an [`EffectiveConfig`] suitable for passing to
/// [`resolve_verbosity`].  Errors are swallowed and an empty
/// effective config is returned: a missing or unparsable
/// config must not block the early reporter setup.  The
/// subcommand-level dispatcher will surface any parse errors
/// later through its normal error chain.
pub(crate) fn discover_early_config_verbosity() -> EffectiveConfig {
    let inputs = ConfigDiscoveryInputs::from_process(None);
    match discover_config_files(&inputs) {
        Ok(discovery) => merge_loaded_files(discovery.loaded_files),
        Err(_) => EffectiveConfig::default(),
    }
}

/// Verbosity inputs at the CLI boundary.  Mirrors the raw `Cli`
/// flags one-for-one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CliVerbosity {
    /// Number of `-v` / `--verbose` occurrences; clap's
    /// `ArgAction::Count` saturates at `u8::MAX`.
    pub(crate) verbose_count: u8,
    /// Whether `-q` / `--quiet` was passed.
    pub(crate) quiet: bool,
}

impl CliVerbosity {
    /// Translate the raw flag pair into a typed [`Verbosity`] if
    /// the user explicitly opted in / out, or `None` when neither
    /// flag was supplied so the next layer in the precedence
    /// chain can take over.
    fn into_verbosity(self) -> Option<Verbosity> {
        if self.quiet {
            return Some(Verbosity::Quiet);
        }
        if self.verbose_count > 0 {
            return Some(Verbosity::from_verbose_count(self.verbose_count));
        }
        None
    }
}

/// Apply Cabin's verbosity precedence:
/// 1. `--quiet` / `-v` / `--verbose` flags;
/// 2. `CABIN_TERM_QUIET` / `CABIN_TERM_VERBOSE` env vars;
/// 3. config `term.quiet` / `term.verbose`;
/// 4. default [`Verbosity::Normal`],
///
/// returning the level and the layer it came from.
///
/// The function is pure: callers pass an env lookup closure so
/// tests can drive every branch without touching the process
/// environment.  An invalid env value bubbles up as a
/// [`VerbosityEnvError`].  Clap already rejects the `--quiet
/// --verbose` combination at parse time, so a CLI-level conflict
/// is never observed here.
pub(crate) fn resolve_verbosity<F>(
    cli: CliVerbosity,
    env: F,
    config: &EffectiveConfig,
) -> Result<(Verbosity, ConfigValueSource), VerbosityEnvError>
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(level) = cli.into_verbosity() {
        return Ok((level, ConfigValueSource::Cli));
    }

    let env_quiet = read_bool_env(&env, cabin_env::CABIN_TERM_QUIET)?;
    let env_verbose = read_bool_env(&env, cabin_env::CABIN_TERM_VERBOSE)?;
    if env_quiet || env_verbose {
        // Env vars are independent variables; an explicit truthy
        // value on either one wins over the config layer.  When
        // both are set the typed combiner rejects the pair.
        let combined =
            Verbosity::from_config_pair(env_verbose.then_some(true), env_quiet.then_some(true))
                .map_err(|_| VerbosityEnvError::Conflict)?;
        if let Some(level) = combined {
            return Ok((level, ConfigValueSource::Env));
        }
    }

    if let Some(setting) = &config.term.verbosity {
        return Ok((
            setting.level,
            crate::cli::config::config_value_source(setting.source),
        ));
    }
    Ok((Verbosity::default(), ConfigValueSource::BuiltinDefault))
}

fn read_bool_env<F>(env: &F, key: &'static str) -> Result<bool, VerbosityEnvError>
where
    F: Fn(&str) -> Option<String>,
{
    match env(key) {
        None => Ok(false),
        Some(raw) => Verbosity::parse_bool_env(key, &raw),
    }
}

/// Stream the [`Reporter`] should send a single line to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stream {
    Stdout,
    Stderr,
}

thread_local! {
    static CAPTURE: RefCell<Option<Arc<Captured>>> = const { RefCell::new(None) };
}

/// What [`capture`] collected: the writes in the order written.
#[derive(Debug, Default)]
pub(crate) struct Captured(Mutex<Vec<Chunk>>);

/// Writes [`capture`] collected one after another, all bound for
/// `stream` and all checked alike.
#[derive(Debug)]
struct Chunk {
    stream: Stream,
    checked: Checked,
    bytes: Vec<u8>,
}

/// Whose a write is whose loss fails the replay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Checked {
    /// None's: its loss does not.
    No,
    /// A [`Reporter::checked`]'s.
    Reporter,
    /// A [`diagnostic_stderr`]'s.
    Diagnostic,
}

impl Captured {
    /// Write what was collected to the streams it was bound for, and
    /// fail if what a [`Reporter::checked`] or [`diagnostic_stderr`]
    /// wrote was not written, with whose write was lost first.
    pub(crate) fn replay(&self) -> Result<(), (Checked, io::Error)> {
        let (stdout, stderr) = (io::stdout(), io::stderr());
        self.replay_to(&mut stdout.lock(), &mut stderr.lock())
    }

    fn replay_to(
        &self,
        stdout: &mut impl Write,
        stderr: &mut impl Write,
    ) -> Result<(), (Checked, io::Error)> {
        let chunks = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut lost = None;
        for chunk in chunks.iter() {
            let written = match chunk.stream {
                // Flushed, so a terminal shows both streams in order.
                Stream::Stdout => stdout.write_all(&chunk.bytes).and_then(|()| stdout.flush()),
                Stream::Stderr => stderr.write_all(&chunk.bytes),
            };
            if let (true, Err(error)) = (chunk.checked != Checked::No, written) {
                lost.get_or_insert((chunk.checked, error));
            }
        }
        lost.map_or(Ok(()), Err)
    }
}

/// Run `f`, collecting what every [`Reporter`] on this thread writes,
/// and the output of the builds and tests it reports, instead of
/// writing it.
pub(crate) fn capture<T>(f: impl FnOnce() -> T) -> (T, Arc<Captured>) {
    struct Restore(Option<Arc<Captured>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CAPTURE.set(self.0.take());
        }
    }
    let captured = Arc::new(Captured::default());
    let _restore = Restore(CAPTURE.replace(Some(Arc::clone(&captured))));
    (f(), captured)
}

/// Writes bound for `stream`, into what [`capture`] collects.
struct CaptureWriter {
    captured: Arc<Captured>,
    stream: Stream,
    checked: Checked,
}

impl Write for CaptureWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut chunks = self
            .captured
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match chunks.last_mut() {
            Some(last) if last.stream == self.stream && last.checked == self.checked => {
                last.bytes.extend_from_slice(buf);
            }
            _ => chunks.push(Chunk {
                stream: self.stream,
                checked: self.checked,
                bytes: buf.to_vec(),
            }),
        }
        Ok(buf.len())
    }

    // Formatted whole first, so a line another thread writes meanwhile,
    // to the other stream, does not split it.
    fn write_fmt(&mut self, args: std::fmt::Arguments<'_>) -> io::Result<()> {
        self.write_all(args.to_string().as_bytes())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A writer for `stream`: into what [`capture`] collects on this
/// thread, when it runs, and otherwise the process's own.
fn sink(stream: Stream, checked: Checked) -> Box<dyn Write + Send> {
    match (CAPTURE.with_borrow(Clone::clone), stream) {
        (Some(captured), stream) => Box::new(CaptureWriter {
            captured,
            stream,
            checked,
        }),
        (None, Stream::Stdout) => Box::new(io::stdout()),
        (None, Stream::Stderr) => Box::new(io::stderr()),
    }
}

/// A stderr writer for a diagnostic that colors as `choice` says,
/// into what [`capture`] collects on this thread when it runs.  Its
/// callers fail on a failed write, so it writes as a
/// [`Reporter::checked`] does.
pub(crate) fn diagnostic_stderr(choice: cabin_core::ColorChoice) -> Box<dyn termcolor::WriteColor> {
    let stream = crate::term_setup::stderr_stream(choice);
    let Some(captured) = CAPTURE.with_borrow(Clone::clone) else {
        return Box::new(stream);
    };
    let writer = CaptureWriter {
        captured,
        stream: Stream::Stderr,
        checked: Checked::Diagnostic,
    };
    if emits_ansi(&stream) {
        Box::new(termcolor::Ansi::new(writer))
    } else {
        Box::new(termcolor::NoColor::new(writer))
    }
}

/// Whether raw ANSI escapes written to `stream` render as styling.
/// A synchronous writer is a Windows console without virtual
/// terminal processing, which colors through the console API and
/// prints raw escapes as text.
fn emits_ansi(stream: &termcolor::StandardStream) -> bool {
    use termcolor::WriteColor as _;
    stream.supports_color() && !stream.is_synchronous()
}

/// Column the banner verb (`Compiling`, `Finished`, `Created`,
/// …) is right-aligned to inside [`Reporter::status`].  Matches
/// cargo's own banner layout.
const COLUMN_WIDTH: usize = 12;

/// Display context every subcommand uses to print Cabin-owned
/// status and verbose / very-verbose context lines.
///
/// It holds the resolved verbosity and styling, not a writer;
/// each write locks the process's stdout or stderr handle.

#[derive(Debug, Clone, Copy)]
pub(crate) struct Reporter {
    verbosity: Verbosity,
    /// Whether styled writes to each stream may emit ANSI escape
    /// sequences; `false` guarantees plain text.  Either stream can
    /// be redirected without the other, so each is decided alone.
    stdout_styled: bool,
    stderr_styled: bool,
    /// See [`Reporter::on_stderr`].
    on_stderr: bool,
    /// See [`Reporter::checked`].
    checked: Checked,
}

impl Reporter {
    /// Build a reporter that styles each stream as the diagnostic
    /// renderer would for the resolved [`cabin_core::ColorChoice`].
    pub(crate) fn with_color(verbosity: Verbosity, color: cabin_core::ColorChoice) -> Self {
        Self {
            verbosity,
            stdout_styled: emits_ansi(&crate::term_setup::stdout_stream(color)),
            stderr_styled: emits_ansi(&crate::term_setup::stderr_stream(color)),
            on_stderr: false,
            checked: Checked::No,
        }
    }

    /// This reporter for a caller that fails on a failed write: where
    /// [`capture`] holds its writes, writing them fails the replay, as
    /// a failed write of no other line does.
    pub(crate) fn checked(self) -> Self {
        Self {
            checked: Checked::Reporter,
            ..self
        }
    }

    /// This reporter with every line it would write to stdout, and
    /// the output of a build it reports, on stderr instead: for a
    /// build inside a command whose stdout is a machine-readable
    /// document.
    pub(crate) fn on_stderr(self) -> Self {
        Self {
            stdout_styled: self.stderr_styled,
            on_stderr: true,
            ..self
        }
    }

    /// Where status lines and a build's output go: stdout, unless
    /// [`Reporter::on_stderr`] moved them.  Each write locks the
    /// stream for its own length.
    pub(crate) fn out(self) -> Box<dyn Write + Send> {
        let stream = if self.on_stderr {
            Stream::Stderr
        } else {
            Stream::Stdout
        };
        sink(stream, self.checked)
    }

    /// Where warnings and the diagnostics of a build go: stderr.  Each
    /// write locks the stream for its own length.
    pub(crate) fn err(self) -> Box<dyn Write + Send> {
        sink(Stream::Stderr, self.checked)
    }

    /// The resolved verbosity.
    pub(crate) fn verbosity(self) -> Verbosity {
        self.verbosity
    }

    /// Emit a Cabin-owned status banner on stdout: `<verb> <rest>`,
    /// where the verb (`Compiling`, `Finished`, `Created`, …) is
    /// right-aligned to [`COLUMN_WIDTH`] as in cargo's banner, and
    /// renders bold green when the reporter is styled and as plain
    /// text otherwise.  Suppressed in `Quiet` mode.
    pub(crate) fn status(self, verb: &str, args: fmt::Arguments<'_>) {
        if !self.verbosity.shows_status() {
            return;
        }
        let args = escaped(args);
        // Pad spaces before the styled span so the leading
        // alignment is plain text; only the verb itself carries
        // the ANSI escape.
        let padding = COLUMN_WIDTH.saturating_sub(verb.len());
        let mut handle = self.out();
        let _ = if self.stdout_styled {
            // SGR 1 (bold) + 32 (green foreground), reset
            // afterwards so the rest of the line stays plain.
            writeln!(
                handle,
                "{:padding$}\x1b[1;32m{verb}\x1b[0m {args}",
                "",
                padding = padding,
            )
        } else {
            writeln!(handle, "{:padding$}{verb} {args}", "", padding = padding)
        };
    }

    /// Emit a plain stdout line at the same verbosity gate as
    /// [`Reporter::status`].  Used for continuation lines and
    /// follow-up instructions that pair with a status banner but
    /// don't carry a verb of their own (the `cabin clean
    /// --dry-run` path list, the `To build offline, run: …` hint
    /// after `cabin vendor`).  Suppressed under `--quiet` so
    /// quiet runs stay silent end-to-end.
    pub(crate) fn note(self, args: fmt::Arguments<'_>) {
        if self.verbosity.shows_status() {
            self.write(Stream::Stdout, args);
        }
    }

    /// Emit a user-facing warning on stderr.  Warnings are not
    /// verbosity-gated: they report a degraded or partial result
    /// rather than ordinary progress.
    pub(crate) fn warning(self, args: fmt::Arguments<'_>) {
        write_warning(&mut self.err(), args);
    }

    /// Forward captured subprocess stderr to the user's stderr
    /// verbatim.  Used by commands that wrap an external tool
    /// whose diagnostic output is itself the user-facing payload
    /// (currently `cabin fmt --check`, which echoes
    /// clang-format's per-file warnings the same way `cargo fmt
    /// --check` echoes rustfmt's diff).  Not verbosity-gated:
    /// the wrapped tool's output is the only explanation for a
    /// non-zero exit code, so silencing it under `--quiet`
    /// would defeat the purpose.
    pub(crate) fn tool_stderr(self, body: &str) {
        let _ = writeln!(self.err(), "{body}");
    }

    /// Emit a Rust-compiler-style `help:` block on stderr,
    /// styled to match what `cabin-diagnostics` paints for typed
    /// errors:
    ///
    /// - one blank line of separation from the preceding error,
    /// - the literal `help:` in cyan + bold when styling is on,
    /// - the first line of `body` after a single space,
    /// - every continuation line indented six columns so its
    ///   first non-space byte lines up under the first
    ///   non-`help:` byte of line one (`help: ` is six bytes),
    /// - blank lines inside `body` are emitted as empty
    ///   lines (no trailing whitespace) so paragraph breaks
    ///   stay clean,
    /// - no blank line after the final line: the leading blank
    ///   line is the only separator.
    ///
    /// Used by failure sites that have extra context which
    /// helps the user fix the underlying problem (e.g. the
    /// linker-error diagnostic that points at a declared-but-
    /// unlinked `[dependencies]` entry).
    pub(crate) fn help(self, body: &str) {
        // Written in one piece, as the block it is.
        let mut block = Vec::new();
        let _ = writeln!(block);
        let body = escaped(format_args!("{body}"));
        let mut lines = body.lines();
        if let Some(first) = lines.next() {
            if self.stderr_styled {
                // SGR 1 (bold) + 36 (cyan foreground), reset
                // afterwards so the body stays plain.
                let _ = writeln!(block, "\x1b[1;36mhelp:\x1b[0m {first}");
            } else {
                let _ = writeln!(block, "help: {first}");
            }
        }
        for line in lines {
            if line.is_empty() {
                let _ = writeln!(block);
            } else {
                let _ = writeln!(block, "      {line}");
            }
        }
        let _ = self.err().write_all(&block);
    }

    /// Verbose-only status line on stdout.  Suppressed below
    /// `Verbose`.  Used to surface the resolved profile, build
    /// directory, and similar Cabin-owned context.
    pub(crate) fn verbose(self, args: fmt::Arguments<'_>) {
        if self.verbosity.shows_verbose() {
            self.write(Stream::Stdout, args);
        }
    }

    /// Same as [`Reporter::verbose`] but routes to stderr for
    /// shared orchestration paths that may run under
    /// machine-readable stdout commands.
    pub(crate) fn aux_verbose(self, args: fmt::Arguments<'_>) {
        if self.verbosity.shows_verbose() {
            self.write(Stream::Stderr, args);
        }
    }

    /// Very-verbose status line on stdout.  Suppressed below
    /// `VeryVerbose`.  Used for executed command lines and
    /// similar local-build diagnostics.
    pub(crate) fn very_verbose(self, args: fmt::Arguments<'_>) {
        if self.verbosity.shows_very_verbose() {
            self.write(Stream::Stdout, args);
        }
    }

    /// Same as [`Reporter::very_verbose`] but routes to stderr for
    /// shared orchestration paths that may run under
    /// machine-readable stdout commands.
    pub(crate) fn aux_very_verbose(self, args: fmt::Arguments<'_>) {
        if self.verbosity.shows_very_verbose() {
            self.write(Stream::Stderr, args);
        }
    }

    fn write(self, stream: Stream, args: fmt::Arguments<'_>) {
        let args = escaped(args);
        match stream {
            Stream::Stdout => {
                let _ = writeln!(self.out(), "{args}");
            }
            Stream::Stderr => {
                let _ = writeln!(self.err(), "{args}");
            }
        }
    }
}

fn write_warning(handle: &mut impl Write, args: fmt::Arguments<'_>) {
    let _ = writeln!(handle, "cabin: warning: {}", escaped(args));
}

/// Reporter payloads quote untrusted text (manifest and config values,
/// paths), so only the styling the reporter adds itself may reach the
/// terminal as control sequences, and no credentials.
fn escaped(args: fmt::Arguments<'_>) -> String {
    cabin_core::escape_control_chars_keeping_lines(&cabin_core::hide_credentials_in_message(
        &args.to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stream that stops taking writes stops only its own replay.
    #[test]
    fn replay_writes_on_to_the_stream_that_still_takes_writes() {
        /// Refuses the first `refusals` writes, each with its count, and
        /// takes the rest.
        struct Flaky {
            refusals: usize,
            refused: usize,
            taken: Vec<u8>,
        }
        impl Write for Flaky {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if self.refused < self.refusals {
                    self.refused += 1;
                    return Err(io::Error::other(format!("refusal {}", self.refused)));
                }
                self.taken.write(buf)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        // Only a lost checked write fails the replay, with the first
        // such error, and a lost write does not stop the stream.
        for (refusals, checked, error, taken) in [
            (
                usize::MAX,
                Checked::No,
                Some((Checked::Diagnostic, "refusal 3")),
                "",
            ),
            (
                usize::MAX,
                Checked::Reporter,
                Some((Checked::Reporter, "refusal 2")),
                "",
            ),
            (1, Checked::Reporter, None, "23"),
        ] {
            let captured = Captured(Mutex::new(
                [
                    (Stream::Stdout, "1", Checked::No),
                    (Stream::Stderr, "a", Checked::No),
                    (Stream::Stdout, "2", checked),
                    (Stream::Stderr, "b", Checked::Reporter),
                    (Stream::Stdout, "3", Checked::Diagnostic),
                ]
                .map(|(stream, text, checked)| Chunk {
                    stream,
                    checked,
                    bytes: text.as_bytes().to_vec(),
                })
                .into(),
            ));
            let mut stdout = Flaky {
                refusals,
                refused: 0,
                taken: Vec::new(),
            };
            let mut stderr = Vec::new();
            let replayed = captured.replay_to(&mut stdout, &mut stderr);
            let replayed = replayed.err().map(|(by, error)| (by, error.to_string()));
            assert_eq!(
                replayed.as_ref().map(|(by, error)| (*by, error.as_str())),
                error,
                "{refusals} {checked:?}"
            );
            assert_eq!(stdout.taken, taken.as_bytes());
            assert_eq!(stderr, b"ab");
        }
    }

    /// A checked reporter's writes and a diagnostic's fail the replay of
    /// what they could not write, each as its own, as their callers fail
    /// on their writes without capture.
    #[test]
    fn a_lost_checked_write_fails_the_replay_as_its_own() {
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("full"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let ((), captured) = capture(|| {
            write!(diagnostic_stderr(cabin_core::ColorChoice::Never), "note").unwrap();
            let reporter = Reporter::with_color(Verbosity::Normal, cabin_core::ColorChoice::Never);
            // Unchecked, so it must not take in the checked write after it.
            write!(reporter.out(), "status").unwrap();
            write!(reporter.checked().out(), "result").unwrap();
        });
        assert!(captured.replay_to(&mut Vec::new(), &mut io::sink()).is_ok());
        assert!(matches!(
            captured.replay_to(&mut Vec::new(), &mut Full),
            Err((Checked::Diagnostic, _))
        ));
        assert!(matches!(
            captured.replay_to(&mut Full, &mut io::sink()),
            Err((Checked::Reporter, _))
        ));
    }

    #[test]
    fn warning_escapes_control_characters_in_its_payload() {
        let mut out = Vec::new();
        write_warning(
            &mut out,
            format_args!("wrapper `missing\u{1b}]0;title\u{7}`"),
        );
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "cabin: warning: wrapper `missing\\u{1b}]0;title\\u{7}`\n"
        );
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn env_with<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |key| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    fn cfg() -> EffectiveConfig {
        EffectiveConfig::default()
    }

    fn cfg_with_verbosity(level: Verbosity) -> EffectiveConfig {
        let mut effective = EffectiveConfig::default();
        effective.term.verbosity = Some(cabin_config::EffectiveVerbosity {
            level,
            source: cabin_config::ConfigSource::User,
        });
        effective
    }

    fn cli(verbose_count: u8, quiet: bool) -> CliVerbosity {
        CliVerbosity {
            verbose_count,
            quiet,
        }
    }

    #[test]
    fn defaults_to_normal_with_no_inputs() {
        let (resolved, source) = resolve_verbosity(cli(0, false), no_env, &cfg()).unwrap();
        assert_eq!(resolved, Verbosity::Normal);
        assert_eq!(source, ConfigValueSource::BuiltinDefault);
        assert!(!resolved.shows_verbose());
    }

    #[test]
    fn cli_quiet_overrides_config_verbose() {
        let resolved = resolve_verbosity(
            cli(0, true),
            no_env,
            &cfg_with_verbosity(Verbosity::Verbose),
        )
        .unwrap();
        assert_eq!(resolved, (Verbosity::Quiet, ConfigValueSource::Cli));
    }

    #[test]
    fn env_overrides_config() {
        let resolved = resolve_verbosity(
            cli(0, false),
            env_with(&[(cabin_env::CABIN_TERM_QUIET, "1")]),
            &cfg_with_verbosity(Verbosity::Verbose),
        )
        .unwrap();
        assert_eq!(resolved, (Verbosity::Quiet, ConfigValueSource::Env));
    }

    #[test]
    fn env_both_truthy_is_rejected() {
        let err = resolve_verbosity(
            cli(0, false),
            env_with(&[
                (cabin_env::CABIN_TERM_VERBOSE, "1"),
                (cabin_env::CABIN_TERM_QUIET, "1"),
            ]),
            &cfg(),
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "CABIN_TERM_VERBOSE and CABIN_TERM_QUIET cannot both be true"
        );
    }

    #[test]
    fn invalid_env_value_bubbles_up_as_typed_error() {
        let err = resolve_verbosity(
            cli(0, false),
            env_with(&[(cabin_env::CABIN_TERM_VERBOSE, "loud")]),
            &cfg(),
        )
        .unwrap_err();
        assert_eq!(
            err,
            VerbosityEnvError::Invalid {
                variable: cabin_env::CABIN_TERM_VERBOSE,
                value: "loud".to_owned(),
            }
        );
    }

    #[test]
    fn config_applies_when_cli_and_env_silent() {
        let resolved = resolve_verbosity(
            cli(0, false),
            no_env,
            &cfg_with_verbosity(Verbosity::Verbose),
        )
        .unwrap();
        assert_eq!(
            resolved,
            (Verbosity::Verbose, ConfigValueSource::UserConfig)
        );
    }

    #[test]
    fn empty_env_falls_through_to_config() {
        let resolved = resolve_verbosity(
            cli(0, false),
            env_with(&[(cabin_env::CABIN_TERM_VERBOSE, "")]),
            &cfg_with_verbosity(Verbosity::Quiet),
        )
        .unwrap();
        assert_eq!(resolved, (Verbosity::Quiet, ConfigValueSource::UserConfig));
    }
}
