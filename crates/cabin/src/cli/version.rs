//! Glue between the CLI's `version` subcommand and the typed
//! [`crate::version_info::VersionInfo`].
//!
//! `cabin version` and `cabin --version` (a Cabin-owned flag; clap's
//! auto version flag is disabled) both run [`version`]: concise output
//! by default, a stable key/value block under the global `-v`.
//!
//! Output is written directly to stdout rather than through the
//! status [`crate::cli::term_verbosity::Reporter`]: a user
//! asking for `cabin version -q` still wants the version line -
//! quiet only suppresses Cabin-owned status / progress messages.

use std::io::Write as _;

use anyhow::{Context, Result};
use cabin_core::Verbosity;
use clap::Args;
use vstd::prelude::*;

use crate::version_info::{VersionInfo, VersionOutputMode};

verus! {

/// A matched subcommand includes the `...` shortcut for `--list`.
fn conflicts_with_action(version: bool, list: bool, has_command: bool) -> (conflict: bool)
    ensures
        conflict == (version && (list || has_command)),
{
    version && (list || has_command)
}

} // verus!

pub(crate) fn conflicting_flags(
    result: &clap::error::Result<clap::ArgMatches>,
    arguments: &[std::ffi::OsString],
) -> bool {
    let conflict = |matches: &clap::ArgMatches| {
        conflicts_with_action(
            matches.get_one::<bool>("version") == Some(&true),
            matches.get_one::<bool>("list") == Some(&true),
            matches.subcommand_name().is_some(),
        )
    };
    match result {
        Ok(matches) => conflict(matches),
        // Clap returns help before validating the rest of the arguments.
        // For this check only, recognize version flags on either side of
        // a command and parse `help` itself as a command.
        Err(err) if err.kind() == clap::error::ErrorKind::DisplayHelp => {
            crate::term_setup::clap_output_command()
                .subcommand(clap::Command::new("help"))
                .mut_arg("version", |arg| arg.global(true))
                .try_get_matches_from(arguments)
                .as_ref()
                .is_ok_and(conflict)
        }
        Err(_) => false,
    }
}

/// Arguments accepted by `cabin version`.  The subcommand has
/// no positional or flag inputs of its own - verbose output is
/// driven entirely by the global `-v` / `--verbose` flag so the
/// surface stays small.
#[derive(Debug, Args)]
pub(crate) struct VersionArgs {}

/// Decide which output mode to emit, given Cabin's resolved
/// verbosity.  Quiet does *not* downgrade the mode - quiet
/// only suppresses status messages, not requested command output.
fn output_mode_for(verbosity: Verbosity) -> VersionOutputMode {
    if verbosity.shows_verbose() {
        VersionOutputMode::Verbose
    } else {
        VersionOutputMode::Concise
    }
}

/// Top-level entry point for `cabin version`.  The result string
/// already carries a trailing newline so the function writes
/// with `write_all` instead of `println!`.
pub(crate) fn version(_args: VersionArgs, verbosity: Verbosity) -> Result<()> {
    let info = VersionInfo::current();
    let output = info.format(output_mode_for(verbosity));
    let stdout = std::io::stdout();
    let mut handle = stdout.lock();
    handle
        .write_all(output.as_bytes())
        .context("failed to write version output")?;
    Ok(())
}
