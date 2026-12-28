//! Glue layer for `cabin tree`.
//!
//! The default graph is local like `cabin metadata`. With `--resolved`
//! take the graph of a frozen build before it looks for any tools.
//! Both views use the same `cabin-explain` walk and renderers.

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Args, ValueEnum};

use cabin_core::DependencyKind;

use super::build_prep::{DevActivation, WorkspacePipelineArgs, resolve_workspace};
use super::workspace_prep::WorkspacePrep;
use crate::cli::{
    ConfigSelectionArgs, Reporter, ResolveFormat, WorkspaceSelectionArgs, build_selection_request,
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

    /// Include registry dependencies using the lockfile and cached
    /// packages. Never contact a registry or populate the cache.
    #[arg(long)]
    pub resolved: bool,

    /// Read this local index for the resolved tree.
    #[arg(
        long,
        value_name = "PATH",
        requires = "resolved",
        conflicts_with = "index_url"
    )]
    pub index_path: Option<PathBuf>,

    /// Read the saved copy of this sparse index for the resolved tree.
    #[arg(long, value_name = "URL", requires = "resolved")]
    pub index_url: Option<String>,

    /// Locate the saved index and packages in this cache.
    #[arg(long, value_name = "PATH", requires = "resolved")]
    pub cache_dir: Option<PathBuf>,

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

pub(crate) fn tree(args: &TreeArgs, reporter: Reporter) -> Result<()> {
    if args.resolved {
        const PREPARE: &str = "`cabin tree --resolved` uses --frozen. For missing inputs, run \
            `cabin fetch` (use `-p <member>` inside a workspace member) or `cabin build` with \
            the same packages, features, index and cache. If you suspect a damaged cache, \
            prepare with `--locked` in an empty `--cache-dir`, then inspect that cache";
        // Verus checks LockPolicy, not clap or the filesystem. Keep this
        // frozen and outside install mode, which can allow cache writes.
        // The sparse HTTP test checks the cache and request log.
        let prepared = resolve_workspace(
            &WorkspacePipelineArgs {
                manifest_path: args.manifest_path.as_deref(),
                offline: true,
                cache_dir: args.cache_dir.as_deref(),
                build_dir: None,
                locked: false,
                frozen: true,
                no_patches: args.no_patches,
                features: &args.selection.features,
                all_features: args.selection.all_features,
                no_default_features: args.selection.no_default_features,
                index_path: args.index_path.as_deref(),
                index_url: args.index_url.as_deref(),
                profile: None,
                release: false,
                workspace_selection: &args.workspace_selection,
                toolchain: &Default::default(),
                dev: DevActivation::Disabled,
                build_context: false,
                install: false,
            },
            None,
            reporter,
        )
        .inspect_err(|error| {
            // The renderer shows rich diagnostics alone,
            // dropping the context on a missing or stale pin.
            if crate::error_rendering::shows_only_a_diagnostic(error) {
                reporter.help(PREPARE);
            }
        })
        .context(PREPARE)?;
        let graph = &prepared.workspace.graph;
        let lockfile = if let Some(resolution) = &prepared.resolution {
            for pkg in graph.packages.iter().filter(|pkg| pkg.kind.is_registry()) {
                cabin_resolver::output::validate_registry_manifest(
                    &resolution.index,
                    &pkg.package,
                    &super::seed::manifest_metadata(graph, pkg),
                )?;
            }
            Some(&resolution.lockfile)
        } else {
            None
        };
        return render(
            args,
            &prepared.workspace,
            lockfile,
            &prepared.resolved_selection,
            &prepared.platform,
            &prepared.feature_resolution,
            &prepared.build_features,
        );
    }

    let invocation = resolve_invocation(args.manifest_path.as_deref())?;
    let tree_selection = invocation.scope(build_workspace_selection(&args.workspace_selection))?;
    let manifest_path = invocation.manifest_path;
    let workspace =
        super::workspace_prep::load_workspace_and_patches(&manifest_path, args.no_patches)?;
    let graph = &workspace.graph;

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
    let resolved_selection = cabin_workspace::resolve_package_selection(graph, &tree_selection)?;
    let platform = cabin_core::TargetPlatform::current();
    let feature_resolution = compute_feature_resolution(
        graph,
        &resolved_selection,
        &request,
        Some(&platform),
        &std::collections::BTreeSet::new(),
    )?;
    let build_features = cabin_feature::resolve_build_context_features(
        graph,
        &feature_resolution,
        Some(&platform),
        Some(&platform),
    )?;
    crate::cli::patch::validate_patch_versions(
        graph,
        &workspace.active_patches,
        feature_resolution.included.union(&build_features.included),
    )?;
    render(
        args,
        &workspace,
        lockfile.as_ref(),
        &resolved_selection,
        &platform,
        &feature_resolution,
        &build_features,
    )
}

fn render(
    args: &TreeArgs,
    workspace: &WorkspacePrep,
    lockfile: Option<&cabin_lockfile::Lockfile>,
    selection: &cabin_workspace::ResolvedSelection,
    platform: &cabin_core::TargetPlatform,
    features: &cabin_feature::FeatureResolution,
    build_features: &cabin_feature::FeatureResolution,
) -> Result<()> {
    let context = |enabled_optional_deps| cabin_explain::PathContext {
        platform,
        enabled_optional_deps,
    };
    let (target, build) = (
        crate::cli::enabled_optional_deps_by_package(features),
        crate::cli::enabled_optional_deps_by_package(build_features),
    );

    let inputs = cabin_explain::TreeInputs {
        graph: &workspace.graph,
        roots: &selection.packages,
        lockfile,
        active_patches: Some(&workspace.active_patches),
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
