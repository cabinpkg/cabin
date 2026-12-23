//! Shared workspace loading for the commands that operate on a
//! resolved graph.
//!
//! Loading is two-pass because `[patch]` entries are themselves
//! resolved against a graph: the first pass reads the unpatched
//! workspace so the patch table can be evaluated, and the second
//! re-loads with the patched manifests linked in, so member paths
//! point at the patched working copies rather than the upstream
//! packages.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::Result;
use cabin_workspace::selection::{PackageSelection, SelectionMode};
use cabin_workspace::{PackageGraph, PatchedPackageSource};

/// The loaded workspace plus the inputs every consumer needs
/// alongside it.
pub(crate) struct WorkspacePrep {
    pub effective_config: cabin_config::EffectiveConfig,
    /// Local forks loaded into `graph`. The command checks version
    /// requirements once it knows which packages are included.
    pub active_patches: cabin_workspace::ActivePatchSet,
    pub graph: PackageGraph,
}

impl WorkspacePrep {
    /// Reload the graph with the path dependencies of tests, which are
    /// local packages too.
    ///
    /// # Errors
    /// Returns the loader's failures and leaves the graph as it was.
    /// Most commands run while such a dependency does not load; until it
    /// does, what the others depend on by path is not known to be local.
    pub(crate) fn load_dev_paths(&mut self, manifest_path: &Path) -> Result<()> {
        let all = PackageSelection {
            mode: SelectionMode::WholeWorkspace,
            exclude: Vec::new(),
        };
        let patches = self.active_patches.workspace_sources();
        (self.graph, _) = probe_workspace(manifest_path, self.graph.clone(), &all, &patches, true)?;
        Ok(())
    }
}

/// The initial graph omits dev edges. Reload it before resolution so
/// normal dependencies of a dev path package also reach the resolver.
///
/// Verus checks which primary indices activate dev edges. It cannot
/// check the filesystem loader. We rely on the selection indexing this
/// graph and the reload binding those names to the same packages, as
/// exercised by the offline dev-path replay in `vendor_offline`.
pub(crate) fn probe_workspace(
    manifest_path: &Path,
    graph: PackageGraph,
    selection: &PackageSelection,
    patches: &[PatchedPackageSource],
    include_dev: bool,
) -> Result<(PackageGraph, BTreeSet<String>)> {
    let selected = cabin_workspace::resolve_package_selection(&graph, selection)?;
    let Some(primaries) = cabin_workspace::selection::dev_primaries(&selected, include_dev) else {
        return Ok((graph, BTreeSet::new()));
    };
    let dev_for = primaries
        .iter()
        .map(|i| graph.packages[*i].package.name.as_str().to_owned())
        .collect();
    let probe = cabin_workspace::load_workspace_with_options(
        manifest_path,
        &cabin_workspace::WorkspaceLoadOptions {
            registry: &[],
            patches,
            registry_policy: cabin_workspace::RegistryPolicy::StrictFor(&BTreeSet::new()),
            include_dev_for: &dev_for,
        },
    )?;
    Ok((probe, dev_for))
}

/// Load the workspace with its `[patch]` table applied.
///
/// # Errors
/// Returns manifest, workspace-load, config-discovery, or patch
/// resolution failures.
#[tracing::instrument(level = "info", skip_all)]
pub(crate) fn load_workspace_and_patches(
    manifest_path: &Path,
    no_patches: bool,
) -> Result<WorkspacePrep> {
    load(manifest_path, no_patches, false)
}

/// [`load_workspace_and_patches`] for `cabin install`: only the
/// user's config files apply, not the workspace's.
pub(crate) fn load_workspace_for_install(manifest_path: &Path) -> Result<WorkspacePrep> {
    load(manifest_path, false, true)
}

fn load(manifest_path: &Path, no_patches: bool, user_config_only: bool) -> Result<WorkspacePrep> {
    let unpatched = cabin_workspace::load_workspace(manifest_path)?;
    // Graph-keyed config discovery: the loader canonicalizes the
    // manifest path, so under a symlinked `--manifest-path` the
    // graph's root dir (and therefore the discovered workspace
    // config files) can differ from the raw manifest parent.  Both
    // loads share the same canonical root.
    let effective_config = if user_config_only {
        crate::cli::config::load_user_config()?
    } else {
        crate::cli::config::load_effective_config(&unpatched)?
    };
    let active_patches =
        crate::cli::patch::load_active_patches(&unpatched, &effective_config, no_patches)?;
    let patched_sources = active_patches.workspace_sources();
    let graph = if patched_sources.is_empty() {
        unpatched
    } else {
        cabin_workspace::load_workspace_with_options(
            manifest_path,
            &cabin_workspace::WorkspaceLoadOptions {
                registry: &[],
                patches: &patched_sources,
                registry_policy: cabin_workspace::RegistryPolicy::StrictFor(&BTreeSet::new()),
                include_dev_for: &BTreeSet::new(),
            },
        )?
    };
    Ok(WorkspacePrep {
        effective_config,
        active_patches,
        graph,
    })
}
