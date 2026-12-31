//! Early-stage terminal-state resolution.
//!
//! `cabin` resolves the user's color and verbosity choice
//! before dispatching to any subcommand so even errors emitted
//! while loading a workspace honor `--color` / `--verbose`.
//! [`resolve_early_terminal_state`] applies the documented
//! precedence chains (see [`crate::cli::term_color`] and
//! [`crate::cli::term_verbosity`]) and returns the bundle the
//! dispatcher passes down: a [`ColorChoice`] and a
//! pre-configured [`Reporter`].
//!
//! This is the only place terminal settings are resolved, and
//! it runs before any workspace is located, so it observes only
//! the user-level config (or the `CABIN_CONFIG` file); config
//! discovery rejects a workspace or package `[term]` table.

use std::ffi::OsString;
use std::io::IsTerminal as _;
use std::process::ExitCode;

use cabin_config::{
    ConfigDiscoveryInputs, EffectiveConfig, discover_config_files, merge_loaded_files,
};
use cabin_core::{ColorChoice, ConfigValueSource, Verbosity};
use clap::CommandFactory as _;
use termcolor::StandardStream;

use crate::cli::Cli;
use crate::cli::term_color::CliColorChoice;
use crate::cli::term_verbosity::{CliVerbosity, Reporter, resolve_verbosity};
use crate::error_rendering::write_plain_error;

/// Resolved terminal state available before any subcommand runs.
pub(crate) struct EarlyTerminalState {
    pub(crate) color: ColorChoice,
    pub(crate) reporter: Reporter,
}

/// A color choice and verbosity, each with the layer it came from.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TerminalSettings {
    pub(crate) color: ColorChoice,
    pub(crate) color_source: ConfigValueSource,
    pub(crate) verbosity: Verbosity,
    pub(crate) verbosity_source: ConfigValueSource,
}

impl TerminalSettings {
    /// `cabin metadata`'s `config.term` block.
    pub(crate) fn as_json(self) -> serde_json::Value {
        serde_json::json!({
            "color": {
                "value": self.color.as_str(),
                "value_source": self.color_source.as_key(),
            },
            "verbosity": {
                "value": self.verbosity.as_str(),
                "value_source": self.verbosity_source.as_key(),
            },
        })
    }
}

/// A stderr writer that colors as `choice` says.
pub(crate) fn stderr_stream(choice: ColorChoice) -> StandardStream {
    StandardStream::stderr(termcolor_choice(choice, std::io::stderr().is_terminal()))
}

/// A stdout writer that colors as `choice` says.
pub(crate) fn stdout_stream(choice: ColorChoice) -> StandardStream {
    StandardStream::stdout(termcolor_choice(choice, std::io::stdout().is_terminal()))
}

/// Map a [`ColorChoice`] to a [`termcolor::ColorChoice`] for a
/// stream.  termcolor's own `Auto` consults only `TERM` and
/// `NO_COLOR`, so `auto` also requires the stream to be a terminal.
///
/// `Always` maps to `AlwaysAnsi` so test output stays
/// platform-stable: on Windows, plain `Always` would attempt to
/// drive the console API instead of emitting ANSI escape
/// sequences, which would defeat the integration tests that
/// look for `\x1b[`.
fn termcolor_choice(choice: ColorChoice, is_terminal: bool) -> termcolor::ColorChoice {
    match choice {
        ColorChoice::Auto if is_terminal => termcolor::ColorChoice::Auto,
        ColorChoice::Auto | ColorChoice::Never => termcolor::ColorChoice::Never,
        ColorChoice::Always => termcolor::ColorChoice::AlwaysAnsi,
    }
}

/// Map a [`ColorChoice`] to clap's, for the help and usage errors
/// clap renders.  clap's `Auto` is already terminal-aware.
pub(crate) fn clap_color(choice: ColorChoice) -> clap::ColorChoice {
    match choice {
        ColorChoice::Auto => clap::ColorChoice::Auto,
        ColorChoice::Always => clap::ColorChoice::Always,
        ColorChoice::Never => clap::ColorChoice::Never,
    }
}

/// Reparse for output before dispatch, treating help as an ordinary flag.
pub(crate) fn clap_output_command() -> clap::Command {
    Cli::command()
        .subcommand(clap::Command::new(crate::help_rendering::DOTS_HINT))
        .ignore_errors(true)
        .disable_help_flag(true)
        .disable_help_subcommand(true)
        .arg(
            clap::Arg::new("help")
                .short('h')
                .long("help")
                .global(true)
                .action(clap::ArgAction::SetTrue),
        )
}

/// The color for output clap prints before Cabin dispatches: help
/// and usage errors.  The precedence is
/// [`resolve_early_terminal_state`]'s, except that an invalid
/// `CABIN_TERM_COLOR` falls back to `auto` instead of failing.
///
/// clap renders help as soon as it reads `-h` / `--help`, so a
/// later `--color` is never parsed.  The flag therefore comes from
/// a reparse of `arguments` that treats help as an ordinary flag
/// and tolerates errors.  That reparse still stops at the first
/// argument clap rejects, so a `--color` after it is not seen and
/// the environment decides the color of the error.
pub(crate) fn clap_output_color(arguments: &[OsString]) -> clap::ColorChoice {
    clap_color(early_color(arguments))
}

pub(crate) fn early_color(arguments: &[OsString]) -> ColorChoice {
    // `...` is the shortcut subcommand `prepare_top_level_command`
    // adds; without it the reparse would stop there.
    let flag = clap_output_command()
        .try_get_matches_from(arguments)
        .ok()
        .and_then(|matches| matches.get_one::<CliColorChoice>("color").copied());
    crate::cli::term_color::resolve_color_choice(
        flag.map(Into::into),
        |key| std::env::var(key).ok(),
        config_color(&discover_early_config()),
    )
    .map_or(ColorChoice::Auto, |(color, _)| color)
}

/// Resolve the color choice and reporter the dispatcher hands
/// to subcommands.
///
/// Color precedence: `--color` ▶ `CABIN_TERM_COLOR` ▶
/// user-level `[term] color` config ▶ `auto`.  Verbosity
/// precedence: CLI flags ▶ `CABIN_TERM_VERBOSE` /
/// `CABIN_TERM_QUIET` ▶ user-level `[term]` config ▶ default.
///
/// On an invalid env value the helper writes a plain `error:`
/// line and returns [`ExitCode::FAILURE`] so the dispatcher
/// can short-circuit.  The color-validation error uses
/// `ColorChoice::Auto` for its own styling because the
/// user-supplied color choice cannot be trusted; the
/// verbosity-validation error uses the already-resolved
/// color choice.
pub(crate) fn resolve_early_terminal_state(
    cli_color: Option<CliColorChoice>,
    verbose_count: u8,
    quiet: bool,
) -> Result<EarlyTerminalState, ExitCode> {
    let env = |key: &str| std::env::var(key).ok();
    let early_config = discover_early_config();
    let (color, _) = match crate::cli::term_color::resolve_color_choice(
        cli_color.map(Into::into),
        env,
        config_color(&early_config),
    ) {
        Ok(choice) => choice,
        Err(env_err) => {
            let mut stderr = stderr_stream(ColorChoice::Auto);
            let _ = write_plain_error(&mut stderr, &env_err.to_string());
            return Err(ExitCode::FAILURE);
        }
    };

    let cli_verbosity = CliVerbosity {
        verbose_count,
        quiet,
    };
    let (verbosity, _) = match resolve_verbosity(cli_verbosity, env, &early_config) {
        Ok(level) => level,
        Err(env_err) => {
            let mut stderr = stderr_stream(color);
            let _ = write_plain_error(&mut stderr, &env_err.to_string());
            return Err(ExitCode::FAILURE);
        }
    };
    let reporter = Reporter::with_color(verbosity, color);

    Ok(EarlyTerminalState { color, reporter })
}

/// Read the user-level Cabin config, which is all that applies before a
/// workspace is loaded.  Errors are swallowed: a missing or unparsable
/// config must not block early output, and a command that loads its own
/// [`EffectiveConfig`] reports them through its error chain.
fn discover_early_config() -> EffectiveConfig {
    let inputs = ConfigDiscoveryInputs::from_process(None);
    match discover_config_files(&inputs) {
        Ok(discovery) => merge_loaded_files(discovery.loaded_files),
        Err(_) => EffectiveConfig::default(),
    }
}

/// The `config` input of
/// [`resolve_color_choice`](crate::cli::term_color::resolve_color_choice).
fn config_color(config: &EffectiveConfig) -> Option<(ColorChoice, ConfigValueSource)> {
    config
        .term
        .color
        .as_ref()
        .map(|c| (c.choice, crate::cli::config::config_value_source(c.source)))
}

/// The color choice and verbosity a command run without `--color`,
/// `-v`, or `-q` uses: [`resolve_early_terminal_state`]'s resolution
/// minus the flags.  `cabin metadata` reports these as `config.term`;
/// like `-j`, the flags configure one invocation and are left out.
pub(crate) fn configured_terminal_settings() -> anyhow::Result<TerminalSettings> {
    let env = |key: &str| std::env::var(key).ok();
    let early_config = discover_early_config();
    let (color, color_source) =
        crate::cli::term_color::resolve_color_choice(None, env, config_color(&early_config))?;
    let no_flags = CliVerbosity {
        verbose_count: 0,
        quiet: false,
    };
    let (verbosity, verbosity_source) = resolve_verbosity(no_flags, env, &early_config)?;
    Ok(TerminalSettings {
        color,
        color_source,
        verbosity,
        verbosity_source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    #[test]
    fn automatic_color_remains_terminal_aware() {
        assert_matches!(
            termcolor_choice(ColorChoice::Auto, true),
            termcolor::ColorChoice::Auto
        );
        assert_matches!(
            termcolor_choice(ColorChoice::Auto, false),
            termcolor::ColorChoice::Never
        );
    }
}
