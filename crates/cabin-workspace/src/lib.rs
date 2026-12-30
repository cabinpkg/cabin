//! Local workspace and package-graph loader for Cabin.
//!
//! Given a path to a `cabin.toml`, this crate discovers workspace members
//! (if any), follows local `path = "..."` dependencies, deduplicates by
//! canonical manifest path, detects duplicate `[package].name` and package
//! cycles, and returns a topologically-sorted [`PackageGraph`].
//!
//! Versioned dependencies are not resolved here.  The CLI resolves them,
//! fetches artifacts, and passes registry package sources back into this
//! crate through the registry-aware loading entry points.  Git sources are
//! not supported.

pub mod discovery;
pub mod error;
pub mod graph;
pub mod loader;
pub mod patch;
mod platform_typo;
#[vstd::prelude::verus_verify]
mod reorder;
pub mod selection;
pub mod standards;
#[vstd::prelude::verus_verify]
pub mod topo;

pub use discovery::{DiscoveredManifest, discover_manifest};
pub use error::{NoWorkspace, WorkspaceError};
pub use graph::{
    DependencyEdge, PackageGraph, PackageKind, RootSettings, WorkspacePackage,
    synthetic_root_identity,
};
pub use loader::{
    PatchedPackageSource, RegistryPackageSource, RegistryPolicy, WorkspaceLoadOptions,
    load_workspace, load_workspace_with_options, reject_root_only_tables,
};
pub use patch::{
    ActivePatch, ActivePatchSet, ConfigPatchInput, PatchManifestLoadError, PatchResolutionError,
    PatchResolutionInputs, PatchedVersionedDeps, activated_fork_indices,
    collect_patched_versioned_deps, resolve_active_patches,
};
pub use platform_typo::platform_typos;
pub use selection::{
    ClosureVersionedDeps, OnePackage, PackageSelection, PinGroup, PinNode, ResolvedSelection,
    Retention, SelectionMode, Supply, add_version_req,
    collect_closure_versioned_deps_excluding_with_dev, dependency_applies, entry_stays, keeps_edge,
    keeps_unselected_entries, lists_dependency, needs_dev_path, resolve_package_selection,
};
