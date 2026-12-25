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

use cabin_manifest::edit::{self, Declaration};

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

    /// Report the change without writing the manifest.
    #[arg(short = 'n', long)]
    pub dry_run: bool,

    /// Path to the cabin.toml manifest.  Defaults to the current
    /// package's manifest.
    #[arg(short = 'm', long, value_name = "PATH")]
    pub manifest_path: Option<PathBuf>,

    /// Workspace package-selection flags.  Inside a workspace, a single
    /// `--package <name>` chooses which member's manifest to edit; the
    /// default is the package of the current directory.
    #[command(flatten)]
    pub workspace_selection: super::WorkspaceSelectionArgs,
}

pub(crate) fn remove(args: &RemoveArgs, reporter: Reporter) -> Result<()> {
    let manifest_path = super::manifest_edit::selected_manifest(
        args.manifest_path.as_deref(),
        &args.workspace_selection,
        "remove",
    )?;
    let mut doc = super::manifest_edit::read_document(&manifest_path)?;

    let table = edit::DepTable::from_flags(args.dev, args.build);
    let table_label = table.header();

    let mut removed = Vec::new();
    for dep in &args.deps {
        if !edit::remove_dependency(&mut doc, table, dep) {
            bail!(
                "the dependency `{dep}` could not be found in `{table_label}`{}",
                elsewhere(&edit::declarations(&doc), dep)
            );
        }
        removed.push((dep, table_label.to_owned()));
    }
    for dep in &args.deps {
        let places = edit::remove_dependency_uses(&mut doc, dep);
        removed.extend(places.into_iter().map(|place| (dep, place)));
    }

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
        let flag = match place.as_str() {
            "dev-dependencies" => "--dev",
            "build-dependencies" => "--build",
            _ => return format!("\n\nhelp: a dependency with the same name exists in `{place}`"),
        };
        format!("pass `{flag}` to remove `{dep}` from `{place}`")
    } else if let Some(Declaration { name, .. }) = declared.iter().find(|it| unscoped(&it.name)) {
        format!("a dependency with a similar name exists: `{name}`")
    } else {
        return String::new();
    };
    format!("\n\nhelp: {help}")
}
