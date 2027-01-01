//! Command-line shim for the dist packaging steps; the steps live in
//! the library.

use std::process::ExitCode;

use anyhow::{Context as _, Result};
use clap::{Parser, Subcommand};
use xtask_dist::{build, check, notices, package};

/// Build Cabin's release binary, package it, and check the archive and
/// the third-party notices that it carries. Run through the Cargo aliases.
#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Build the release binary in one of the configurations that `cargo
    /// perf evaluate` compares (`cargo dist-build`).
    Build(BuildArgs),
    /// Generate the third-party notices, archive them with the binary,
    /// README and license, and print the archive's path (`cargo dist-package`).
    Package(PackageArgs),
    /// Unpack the archive, check its documents and run the binary
    /// (`cargo dist-check`).
    Check(CheckArgs),
    /// Check that every release target's notices can be generated, and
    /// that somebody has read what the linked crates' sources say about
    /// code from elsewhere (`cargo dist-notices`).
    Notices {
        /// Record the present statements in `origins.lock`.
        #[arg(long)]
        accept_origins: bool,
    },
}

#[derive(clap::Parser)]
struct BuildArgs {
    /// The target triple, which this host must be able to run.
    #[arg(long)]
    target: String,
    /// `a` to `f` (crates/xtask-dist/src/build.rs), or what the target's
    /// release archive ships.
    #[arg(long)]
    config: Option<build::Config>,
    /// Optimize with this merged profile instead of training a new one.
    #[arg(long, value_name = "FILE")]
    profile: Option<std::path::PathBuf>,
}

/// The archive `package` printed and the run's ref, as the workflow
/// step forwards them.
#[derive(clap::Parser)]
struct CheckArgs {
    /// The archive path `package` printed.
    archive: std::path::PathBuf,
    /// The target triple `package` was given.
    #[arg(long)]
    target: String,
    /// The record that `cargo dist-build` wrote of the binary in the
    /// archive.
    #[arg(long, value_name = "FILE")]
    record: Option<std::path::PathBuf>,
    /// `$GITHUB_REF_NAME`, which a tag build requires to be the
    /// workspace version.
    #[arg(long)]
    ref_name: String,
    /// `$GITHUB_REF_TYPE`.
    #[arg(long, default_value = "")]
    ref_type: String,
}

/// The flags the workflow step passes, which this shim translates into
/// the library's own [`package::Arguments`].  Each may be empty: the
/// step forwards `$GITHUB_*` values, and a set-but-empty one is a
/// value.
#[derive(clap::Parser)]
struct PackageArgs {
    /// The target triple the release binary was built for.
    #[arg(long)]
    target: String,
    /// `$GITHUB_REF_NAME`, the version for a tag build.
    #[arg(long)]
    ref_name: String,
    /// `$GITHUB_REF_TYPE`; anything but `tag` versions the package
    /// `dev-<SHA[..12]>`.
    #[arg(long, default_value = "")]
    ref_type: String,
    /// `$GITHUB_SHA`.
    #[arg(long)]
    sha: String,
}

impl From<&PackageArgs> for package::Arguments {
    fn from(args: &PackageArgs) -> Self {
        Self {
            target: args.target.clone(),
            ref_name: args.ref_name.clone(),
            ref_type: args.ref_type.clone(),
            sha: args.sha.clone(),
        }
    }
}

fn main() -> ExitCode {
    match run(&Cli::parse().command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: &Command) -> Result<()> {
    match command {
        Command::Build(args) => {
            let config = build::choose(args.config, &args.target)
                .with_context(|| format!("no release archive is for {}", args.target))?;
            let record = build::run(&build::Arguments {
                target: args.target.clone(),
                config,
                profile: args.profile.clone(),
            })?;
            println!("{}", serde_json::to_string_pretty(&record)?);
            Ok(())
        }
        Command::Package(args) => package::run(&args.into()),
        Command::Check(args) => check::run(
            &args.archive,
            &args.target,
            args.record.as_deref(),
            &args.ref_name,
            &args.ref_type,
        ),
        Command::Notices { accept_origins } => notices::check(*accept_origins),
    }
}
