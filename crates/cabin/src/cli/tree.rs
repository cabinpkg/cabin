//! Glue layer for `cabin tree`.
//!
//! `cabin tree` walks the same resolved [`cabin_workspace::PackageGraph`] +
//! lockfile + active-patch state that `cabin metadata` already
//! exposes, and renders it either as a Unicode-drawing tree
//! (`--format human`, the default) or as a JSON document
//! (`--format json`).  All domain logic lives in `cabin-explain`;
//! this module orchestrates the typed inputs.

use std::path::PathBuf;

use anyhow::Result;
use clap::{Args, ValueEnum};

use cabin_core::DependencyKind;

use crate::cli::{
    ConfigSelectionArgs, ResolveFormat, WorkspaceSelectionArgs, build_selection_request,
    build_workspace_selection, compute_feature_resolution, lockfile_path_for,
    read_optional_lockfile, resolve_invocation,
};

/// Dependency-kind filter used by the `--kind` flag.
//
// Dev edges are intentionally not exposed here: tree/explain build their
// view through the ordinary workspace loader, which keeps dev deps
// declaration-only - only `cabin test` opts them into the graph.  A
// `--kind dev` filter would walk an empty edge set.
#[derive(Debug, Clone, Copy, ValueEnum)]
#[clap(rename_all = "kebab-case")]
pub(crate) enum TreeKindFilter {
    /// Walk every kind (default).
    All,
    /// `dependencies` edges only.
    Normal,
}

impl TreeKindFilter {
    fn to_filter(self) -> Option<DependencyKind> {
        match self {
            Self::All => None,
            Self::Normal => Some(DependencyKind::Normal),
        }
    }
}

#[derive(Debug, Args)]
pub(crate) struct TreeArgs {
    /// Path to the cabin.toml manifest.
    #[arg(short = 'm', long, value_name = "PATH")]
    pub manifest_path: Option<PathBuf>,

    /// Output format. `human` is a Unicode-drawing tree (the
    /// default); `json` is a structured document for tooling.
    #[arg(long, value_name = "FORMAT", default_value = "human")]
    pub format: ResolveFormat,

    /// Restrict the walk to one dependency kind.  Defaults to
    /// every kind.
    #[arg(long, value_name = "KIND", default_value = "all")]
    pub kind: TreeKindFilter,

    /// Root the tree at this package, and show the packages that depend
    /// on it below it.
    #[arg(short = 'i', long, value_name = "NAME", value_parser = crate::cli::parse_package_name)]
    pub invert: Option<String>,

    /// Show at most this many levels below the roots.
    #[arg(long, value_name = "DEPTH")]
    pub depth: Option<usize>,

    /// Workspace package-selection flags.  Same semantics as
    /// `cabin metadata` and `cabin build`.
    #[command(flatten)]
    pub workspace_selection: WorkspaceSelectionArgs,

    /// Feature selection flags.
    #[command(flatten)]
    pub selection: ConfigSelectionArgs,

    /// Disable every active patch and source-replacement entry
    /// for this invocation, mirroring `cabin metadata
    /// --no-patches`.
    #[arg(long)]
    pub no_patches: bool,
}

pub(crate) fn tree(args: &TreeArgs) -> Result<()> {
    let invocation = resolve_invocation(args.manifest_path.as_deref())?;
    let tree_selection = invocation.scope(build_workspace_selection(&args.workspace_selection))?;
    let manifest_path = invocation.manifest_path;
    let crate::cli::workspace_prep::WorkspacePrep {
        active_patches,
        graph,
        ..
    } = crate::cli::workspace_prep::load_workspace_and_patches(&manifest_path, args.no_patches)?;

    let lockfile_path = lockfile_path_for(&manifest_path);
    let lockfile = read_optional_lockfile(&lockfile_path)?;

    // Run the same selection / feature resolver `cabin metadata`
    // runs so unknown features / `dep:` errors surface here too, and
    // the tree shows only the dependencies the features activate.
    let request = build_selection_request(
        &args.selection.features,
        args.selection.all_features,
        args.selection.no_default_features,
    );
    let resolved_selection = cabin_workspace::resolve_package_selection(&graph, &tree_selection)?;
    let platform = cabin_core::TargetPlatform::current();
    let feature_resolution = compute_feature_resolution(
        &graph,
        &resolved_selection,
        &request,
        Some(&platform),
        &std::collections::BTreeSet::new(),
    )?;
    let build_features = cabin_feature::resolve_build_context_features(
        &graph,
        &feature_resolution,
        Some(&platform),
        Some(&platform),
    )?;
    crate::cli::patch::validate_patch_versions(
        &graph,
        &active_patches,
        feature_resolution.included.union(&build_features.included),
    )?;
    let context = |enabled_optional_deps| cabin_explain::PathContext {
        platform: &platform,
        enabled_optional_deps,
    };
    let (target, build) = (
        crate::cli::enabled_optional_deps_by_package(&feature_resolution),
        crate::cli::enabled_optional_deps_by_package(&build_features),
    );

    let inputs = cabin_explain::TreeInputs {
        graph: &graph,
        roots: &resolved_selection.packages,
        lockfile: lockfile.as_ref(),
        active_patches: Some(&active_patches),
        kind_filter: args.kind.to_filter(),
        scope: Some(cabin_explain::PathScope {
            target: context(&target),
            build: context(&build),
        }),
        invert: args.invert.as_deref(),
        depth: args.depth,
    };
    let forest = cabin_explain::build_tree(&inputs)?;

    match args.format {
        ResolveFormat::Human => {
            let rendered = cabin_explain::render_tree_human(&forest);
            crate::print_stdout(format_args!("{rendered}"))?;
        }
        ResolveFormat::Json => {
            crate::print_pretty_json(&forest, "failed to serialize tree as JSON")?;
        }
    }
    Ok(())
}
