//! `cabin remove` - remove a dependency from a `cabin.toml` manifest.
//!
//! Deletes `[dependencies]` (or, with `--dev` / `--build`,
//! `[dev-dependencies]` / `[build-dependencies]`) entries by name, and
//! the `[features]` entries and target `deps` that no declaration left
//! makes work.  The rest of the manifest - comments, ordering, unrelated
//! tables - stays untouched.  If the table becomes empty it is removed
//! too, matching `cargo remove`.

use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::Args;

use cabin_manifest::edit::{self, Declaration, DepTable};

use crate::cli::term_verbosity::Reporter;

#[derive(Debug, Args)]
pub(crate) struct RemoveArgs {
    /// Dependencies (package names) to remove.
    #[arg(value_name = "DEP", required = true)]
    pub deps: Vec<String>,

    /// Remove from `[dev-dependencies]` instead of `[dependencies]`.
    #[arg(long, conflicts_with = "build")]
    pub dev: bool,

    /// Remove from `[build-dependencies]` instead of `[dependencies]`.
    #[arg(long)]
    pub build: bool,

    /// Remove the entry that is only for the platforms that match <CFG>, such as
    /// `cfg(os = "linux")`.
    #[arg(long, value_name = "CFG")]
    pub platform: Option<String>,

    /// Report the change without writing the manifest.
    #[arg(short = 'n', long)]
    pub dry_run: bool,

    /// Path to the cabin.toml manifest.  Defaults to the current
    /// package's manifest.
    #[arg(short = 'm', long, value_name = "PATH")]
    pub manifest_path: Option<PathBuf>,

    /// The package whose manifest to edit, by its exact name.  Defaults
    /// to that of `--manifest-path` or the current directory.  A workspace
    /// root without `[package]` needs the flag.
    #[arg(short = 'p', long, value_name = "PACKAGE", value_parser = super::parse_package_name)]
    pub package: Option<String>,
}

pub(crate) fn remove(args: &RemoveArgs, reporter: Reporter) -> Result<()> {
    let manifest_path = super::manifest_edit::selected_manifest(
        args.manifest_path.as_deref(),
        args.package.as_deref(),
        "remove",
    )?;
    let mut doc = super::manifest_edit::read_document(&manifest_path)?;

    let place = super::manifest_edit::place(&doc, args.dev, args.build, args.platform.as_deref())?;

    let before = doc.clone();
    let mut removed = Vec::new();
    for dep in &args.deps {
        if !edit::remove_dependency(&mut doc, place.clone(), dep) {
            bail!(
                "the dependency `{dep}` could not be found in `{place}`{}",
                elsewhere(&edit::declarations(&doc), dep)
            );
        }
        removed.push((dep, place.to_string()));
    }
    for dep in &args.deps {
        let places = edit::remove_dependency_uses(&mut doc, dep);
        removed.extend(places.into_iter().map(|place| (dep, place)));
    }
    edit::keep_separate_comments(before, &mut doc);

    edit::check_condition_order(&doc)?;
    // All the flag decides here is whether the file is written, an effect
    // Verus has no model of.  That nothing else writes the manifest is
    // assumed; `a_dry_run_of_add_or_remove_leaves_the_manifest_alone`
    // covers both.
    if !args.dry_run {
        super::manifest_edit::write_document(&manifest_path, &doc)?;
    }

    for (dep, place) in removed {
        reporter.status("Removing", format_args!("{dep} from {place}"));
    }
    if args.dry_run {
        reporter.warning(format_args!("aborting remove due to dry run"));
    }
    Ok(())
}

/// Where the manifest declares `dep` instead, or a dependency whose name
/// differs only in its scope.  Text for people, which Verus has nothing
/// to say about; `remove_names_where_a_missing_dependency_is` covers it.
fn elsewhere(declared: &[Declaration], dep: &str) -> String {
    let unscoped = |name: &str| name.rsplit('/').next() == dep.rsplit('/').next();
    let help = if let Some(Declaration { place, .. }) = declared.iter().find(|it| it.name == dep) {
        let kind = match place.table {
            DepTable::Normal => None,
            DepTable::Dev => Some("--dev".to_owned()),
            DepTable::Build => Some("--build".to_owned()),
        };
        let platform = place.condition.as_ref();
        let platform = platform.map(|condition| format!("--platform '{condition}'"));
        let flags: Vec<String> = kind.into_iter().chain(platform).collect();
        if flags.is_empty() {
            format!("a dependency with the same name exists in `{place}`")
        } else {
            let flags = flags.join(" ");
            format!("pass `{flags}` to remove `{dep}` from `{place}`")
        }
    } else if let Some(Declaration { name, .. }) = declared.iter().find(|it| unscoped(&it.name)) {
        format!("a dependency with a similar name exists: `{name}`")
    } else {
        return String::new();
    };
    format!("\n\nhelp: {help}")
}
