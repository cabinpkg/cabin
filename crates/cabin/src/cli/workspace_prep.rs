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

use super::term_verbosity::Reporter;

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
    pub(crate) fn load_dev_paths(
        &mut self,
        manifest_path: &Path,
        reporter: Reporter,
    ) -> Result<()> {
        let all = PackageSelection {
            mode: SelectionMode::WholeWorkspace,
            exclude: Vec::new(),
        };
        let patches = self.active_patches.workspace_sources();
        let graph = self.graph.clone();
        (self.graph, _) = probe_workspace(manifest_path, graph, &all, &patches, true, reporter)?;
        Ok(())
    }
}

/// The initial graph omits dev edges. If selected packages declare any,
/// reload before resolution so normal dependencies of dev path packages
/// also reach the resolver.
///
/// Verus checks which primary indices activate dev edges. It cannot
/// check the filesystem loader. We rely on the selection indexing this
/// graph and on stable manifests and patches during one invocation.
/// The offline dev-path replay in `vendor_offline` exercises the reload.
pub(crate) fn probe_workspace(
    manifest_path: &Path,
    graph: PackageGraph,
    selection: &PackageSelection,
    patches: &[PatchedPackageSource],
    include_dev: bool,
    reporter: Reporter,
) -> Result<(PackageGraph, BTreeSet<String>)> {
    let selected = cabin_workspace::resolve_package_selection(&graph, selection)?;
    let Some(primaries) = cabin_workspace::selection::dev_primaries(&selected, include_dev) else {
        return Ok((graph, BTreeSet::new()));
    };
    let dev_for = primaries
        .iter()
        .map(|i| graph.packages[*i].package.name.as_str().to_owned())
        .collect();
    if !selected.declares_dev_dependencies(&graph) {
        return Ok((graph, dev_for));
    }
    let probe = cabin_workspace::load_workspace_with_options(
        manifest_path,
        &cabin_workspace::WorkspaceLoadOptions {
            registry: &[],
            patches,
            registry_policy: cabin_workspace::RegistryPolicy::StrictFor(&BTreeSet::new()),
            include_dev_for: &dev_for,
        },
    )?;
    warn_platform_typos(&probe, reporter);
    Ok((probe, dev_for))
}

/// [`warn_package_typos`] for each package of `graph`, which holds no
/// registry packages yet: whoever uses one of those cannot correct it.
/// A root without a package can still have `toolchain` tables.
///
/// Verus cannot look inside the graph;
/// `a_misspelled_platform_only_adds_a_warning` covers what is visited, and
/// `packaging_a_manifest_warns_about_a_misspelled_platform_once` a root
/// that is a package.
fn warn_platform_typos(graph: &PackageGraph, reporter: Reporter) {
    if graph.root_package.is_none() {
        for entry in &graph.root_settings.toolchain.conditional {
            warn_typos("the workspace root", &entry.condition, reporter);
        }
    }
    for pkg in &graph.packages {
        warn_package_typos(&pkg.package, reporter);
    }
}

/// Warn about conditions of `package` that look misspelled.  The warning
/// names the package, not its manifest, so that it comes once although
/// `cabin publish` loads the package again from its archive.
pub(crate) fn warn_package_typos(package: &cabin_core::Package, reporter: Reporter) {
    let place = format!("package `{}`", package.name.as_str());
    for condition in package.conditions() {
        warn_typos(&place, condition, reporter);
    }
}

fn warn_typos(place: &str, condition: &cabin_core::Condition, reporter: Reporter) {
    for typo in cabin_workspace::platform_typos(condition) {
        reporter.warning_once(&format!("{place}: {typo}"));
    }
}

/// Load the workspace with its `[patch]` table applied, and warn about
/// conditions in its manifests that look misspelled.
///
/// # Errors
/// Returns manifest, workspace-load, config-discovery, or patch
/// resolution failures.
#[tracing::instrument(level = "info", skip_all)]
pub(crate) fn load_workspace_and_patches(
    manifest_path: &Path,
    no_patches: bool,
    reporter: Reporter,
) -> Result<WorkspacePrep> {
    load(manifest_path, no_patches, false, reporter)
}

/// [`load_workspace_and_patches`] for `cabin install`: only the
/// user's config files apply, not the workspace's.
pub(crate) fn load_workspace_for_install(
    manifest_path: &Path,
    reporter: Reporter,
) -> Result<WorkspacePrep> {
    load(manifest_path, false, true, reporter)
}

fn load(
    manifest_path: &Path,
    no_patches: bool,
    user_config_only: bool,
    reporter: Reporter,
) -> Result<WorkspacePrep> {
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
    warn_platform_typos(&graph, reporter);
    Ok(WorkspacePrep {
        effective_config,
        active_patches,
        graph,
    })
}

#[cfg(test)]
mod tests {
    use assert_fs::prelude::*;

    use super::*;

    #[test]
    fn dev_activation_keeps_the_primary_even_without_dev_dependencies() {
        let dir = assert_fs::TempDir::new().unwrap();
        let manifest = dir.child("cabin.toml");
        manifest
            .write_str(
                r#"[package]
name = "app"
version = "0.1.0"
"#,
            )
            .unwrap();
        let graph = cabin_workspace::load_workspace(manifest.path()).unwrap();
        let selection = PackageSelection::current_package();
        let (_, dev_for) = probe_workspace(
            manifest.path(),
            graph,
            &selection,
            &[],
            true,
            Reporter::with_color(
                cabin_core::Verbosity::Normal,
                cabin_core::ColorChoice::Never,
            ),
        )
        .unwrap();
        assert_eq!(dev_for, BTreeSet::from(["app".to_owned()]));
    }
}
