//! Library half of the `cabin` CLI binary.
//!
//! The bin (`src/main.rs`) is intentionally a thin shim that
//! calls [`run`]; the typed parser ([`Cli`]), the command
//! dispatcher, and the per-command glue modules under `cli/`
//! live here so integration tests can re-use the same surface
//! the binary does - `Cli::command()` is the single source of
//! truth for which subcommands exist and which are hidden.

#![allow(
    clippy::struct_excessive_bools,
    clippy::too_many_lines,
    clippy::unused_self,
    // Remaining hits are `root_settings: Default::default()` in test
    // graph fixtures, where the typed-default suggestion is MaybeIncorrect.
    clippy::default_trait_access
)]
#![deny(clippy::print_stdout, reason = "it panics where `outln!` fails")]

use std::process::ExitCode;

use clap::FromArgMatches;
use vstd::prelude::*;

pub use crate::cli::Cli;
use crate::term_setup::{EarlyTerminalState, resolve_early_terminal_state};

/// `println!`, but a failed write, as into a closed pipe or a full
/// disk, is an error where `println!` panics.
macro_rules! outln {
    ($($arg:tt)*) => {
        $crate::print_stdout(format_args!("{}\n", format_args!($($arg)*)))
    };
}

// `cli` stays private; integration tests reach `Cli` through the
// crate-root re-export above.
mod cli;
mod command_list;
mod completions;
mod diagnostic_registry;
mod error_rendering;
mod help_rendering;
mod manpages;
mod stamp;
mod term_setup;
mod trace;
mod version_info;

/// Return the English plural suffix for a count: empty for one,
/// `s` for everything else.  Used across the reporter glue files
/// to keep `"<n> file"` / `"<n> files"` consistent.
pub(crate) fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

pub(crate) fn print_stdout(text: std::fmt::Arguments<'_>) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::io::Write;
    std::io::stdout()
        .write_fmt(text)
        .context("failed to write to stdout")
}

/// Serialize `value` as pretty-printed JSON and write it to stdout
/// followed by a newline. `error_context` is attached to any
/// serialization failure, matching `anyhow::Context::context`.
pub(crate) fn print_pretty_json<T>(value: &T, error_context: &'static str) -> anyhow::Result<()>
where
    T: serde::Serialize + ?Sized,
{
    use anyhow::Context;
    let body = serde_json::to_string_pretty(value).context(error_context)?;
    outln!("{}", cabin_core::escape_json_for_terminal(&body))
}

/// Serialize `value` as one compact JSON line.  The `publish` flows
/// use this instead of [`print_pretty_json`]: a batch emits each
/// package's report the moment its receipt arrives, so the output is
/// JSON Lines - a pretty multi-object stream would not parse, and a
/// single enclosing document could be left unclosed by a mid-batch
/// failure.
pub(crate) fn print_json_line<T>(value: &T, error_context: &'static str) -> anyhow::Result<()>
where
    T: serde::Serialize + ?Sized,
{
    use anyhow::Context;
    let body = serde_json::to_string(value).context(error_context)?;
    outln!("{}", cabin_core::escape_json_for_terminal(&body))
}

/// One top-level subcommand row: the canonical name first,
/// followed by each visible alias, paired with the short about
/// text.  Shared by the `--list` renderer ([`crate::command_list`])
/// and the `--help` Commands block ([`crate::help_rendering`]);
/// each keeps its own render loop (color sink vs.  ANSI string,
/// sorted vs. declaration order, all subcommands vs. visible-only),
/// but the row extraction and column-width computation are
/// identical, so they live here.
#[derive(Debug, Clone)]
pub(crate) struct SubcommandRow {
    /// Rendered joined by `, ` to match cargo's `cargo --list` style.
    pub(crate) tokens: Vec<String>,
    pub(crate) about: String,
}

impl SubcommandRow {
    /// Display width of the `<name>[, <alias>…]` cell.  Computed from
    /// the plain-text `, ` join so embedded ANSI escapes (which do not
    /// advance the cursor) never inflate the width.
    pub(crate) fn width(&self) -> usize {
        self.tokens.join(", ").len()
    }
}

/// Extract the [`SubcommandRow`] for a single clap subcommand: its
/// name plus any visible aliases, and the first line of its about
/// block (the short summary clap uses in `--help`).
pub(crate) fn row_from_subcommand(sub: &clap::Command) -> SubcommandRow {
    let mut tokens = vec![sub.get_name().to_owned()];
    for alias in sub.get_visible_aliases() {
        tokens.push(alias.to_string());
    }
    let about = sub
        .get_about()
        .map_or_default(|s| s.to_string().lines().next().unwrap_or("").trim().to_owned());
    SubcommandRow { tokens, about }
}

/// The widest row's [`SubcommandRow::width`], used to align the about
/// column.
pub(crate) fn rows_display_width(rows: &[SubcommandRow]) -> usize {
    rows.iter().map(SubcommandRow::width).max().unwrap_or(0)
}

verus! {

/// Clap uses zero for requested output and a nonzero status for usage
/// errors. A failed diagnostic must preserve the original usage status.
fn clap_exit<E>(code: i32, printed: Result<(), E>) -> (outcome: (i32, Option<E>))
    ensures
        (code != 0 || printed is Ok) ==> outcome == (code, None),
        (code == 0 && printed is Err) ==> outcome == (1, Some(printed->Err_0)),
{
    match printed {
        Err(error) if code == 0 => (1, Some(error)),
        _ => (code, None),
    }
}

} // verus!

/// Exit with a clap error. Clap quotes argv verbatim into some errors
/// (an unrecognized subcommand, a rejected value), so when any argument
/// carries a control or bidi character, or the error shows a credential, it
/// prints through clap's `Display`, which drops all styling (the argument's
/// own escape sequences included), with the credential hidden and the
/// remaining controls escaped. Help and version output are Cabin's own text
/// and keep their styling, as do all other errors.
pub(crate) fn exit_clap_error(err: &clap::Error, arguments: &[std::ffi::OsString]) -> ! {
    use clap::error::ErrorKind;
    use std::io::Write as _;
    let hostile = arguments.iter().any(|argument| {
        let argument = argument.to_string_lossy();
        cabin_core::escape_control_chars(&argument) != argument
    });
    let help = matches!(
        err.kind(),
        ErrorKind::DisplayHelp
            | ErrorKind::DisplayVersion
            | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
    );
    let text = err.to_string();
    let hidden = cabin_core::hide_credentials_in_message(&text);
    if (hostile || hidden != text) && !help {
        let escaped = cabin_core::escape_control_chars_keeping_lines(&hidden);
        let _ = std::io::stderr().write_all(escaped.as_bytes());
        std::process::exit(err.exit_code());
    }
    // Error::exit discards write errors. Verus cannot model clap or the
    // streams. Pass the status and print result of the same error.
    let (code, failure) = clap_exit(err.exit_code(), err.print());
    if let Some(error) = failure {
        let mut stderr = term_setup::stderr_stream(term_setup::early_color(arguments));
        let _ = error_rendering::write_plain_error(
            &mut stderr,
            &format!("failed to write to stdout: {error}"),
        );
    }
    std::process::exit(code)
}

/// Run the `cabin` CLI to completion using the given argv
/// iterator.  Owns parsing, color/verbosity resolution,
/// dispatch, and top-level error rendering.  The binary
/// `main` calls this with the process's own arguments.
pub fn run<I, T>(args: I) -> ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    // Dispatch internal Ninja commands before clap so they stay out
    // of the user-facing command surface.
    let started = std::time::Instant::now();
    let arguments: Vec<std::ffi::OsString> = args.into_iter().map(Into::into).collect();
    if let Some(code) = stamp::dispatch(&arguments) {
        return code;
    }

    let mut cmd = help_rendering::prepare_top_level_command(&arguments);
    let result = cmd.try_get_matches_from_mut(&arguments);
    if cli::version::conflicting_flags(&result, &arguments) {
        let color = term_setup::clap_output_color(&arguments);
        let err = cmd.color(color).error(
            clap::error::ErrorKind::ArgumentConflict,
            "the argument '--version' cannot be used with a command or '--list'",
        );
        exit_clap_error(&err, &arguments);
    }
    let matches = match result {
        Ok(m) => m,
        Err(err) => {
            // `clap::Error::print` writes `--help` to stdout and
            // real errors to stderr.  An explicit `always` / `never`
            // applies as Cabin resolves it; `auto` is clap's own
            // detection, which differs from Cabin's (see
            // docs/environment-variables.md).
            let color = term_setup::clap_output_color(&arguments);
            exit_clap_error(&err.with_cmd(&cmd.color(color)), &arguments);
        }
    };
    // `cabin ...` is a help-row affordance that doubles as a
    // shortcut for `cabin --list`.  The unmapped subcommand
    // produces `command: None` after `from_arg_matches`; promote
    // it to `list = true` so the downstream dispatcher renders
    // the listing with the same color-aware code path as the
    // real flag.
    let dots_shortcut = matches.subcommand_name() == Some(help_rendering::DOTS_HINT);
    let mut parsed = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(err) => exit_clap_error(&err, &arguments),
    };
    // clap checks conflicts at each level before propagating global flags.
    // Both flags can survive when they straddle a subcommand.
    if cabin_core::term_verbosity::conflicting_flags(parsed.verbose, parsed.quiet) {
        let color = term_setup::clap_output_color(&arguments);
        let err = cmd.color(color).error(
            clap::error::ErrorKind::ArgumentConflict,
            "the argument '--quiet' cannot be used with '--verbose'",
        );
        exit_clap_error(&err, &arguments);
    }
    // The matches own their values. Release the command tree before dispatch.
    drop(cmd);

    if dots_shortcut {
        parsed.list = true;
    }

    let EarlyTerminalState { color, reporter } =
        match resolve_early_terminal_state(parsed.color, parsed.verbose, parsed.quiet) {
            Ok(state) => state,
            Err(exit_code) => return exit_code,
        };

    let command = matches.subcommand_name().unwrap_or("cabin");
    let trace = match trace::TraceSession::from_env(command, started) {
        Ok(trace) => trace,
        Err(message) => {
            let mut stderr = term_setup::stderr_stream(color);
            let _ = error_rendering::write_plain_error(&mut stderr, &message);
            return ExitCode::FAILURE;
        }
    };
    let execute = || match cli::run(parsed, reporter, color) {
        Ok(code) => code,
        Err(error) => {
            error_rendering::render_error(&error, color);
            ExitCode::FAILURE
        }
    };
    match trace {
        Some(trace) => trace.run(reporter, execute),
        None => execute(),
    }
}
