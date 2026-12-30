//! Resolve the active patch set for one Cabin invocation.
//!
//! The CLI calls [`load_patch_manifests`] after loading the
//! initial workspace graph and the merged effective config.  The
//! returned [`ActivePatchSet`] is the typed input the rest of
//! the pipeline consumes:
//!
//! - the artifact pipeline filters out patched names so a
//!   patched dep is never re-fetched from the registry;
//! - the workspace loader stitches the patched manifests in via
//!   [`crate::PatchedPackageSource`];
//! - the lockfile records each entry so `--locked` can detect
//!   stale patch policy;
//! - the metadata view reports each entry deterministically.
//!
//! Paths, manifests and names are checked when loading the forks.
//! Dependency requirements apply only to the packages the command
//! reaches, which can include the forks themselves.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use cabin_core::{
    DependencySource, Package, PackageName, PatchProvenance, PatchSource, PatchValidationError,
};
use cabin_manifest::ManifestError;
use camino::Utf8PathBuf;
use miette::Diagnostic;
use thiserror::Error;

use crate::graph::PackageGraph;
use crate::loader::PatchedPackageSource;

/// One fully-resolved patch entry.  Pairs the typed source with
/// the loaded patch [`Package`] so downstream consumers do not
/// need to re-parse the patched `cabin.toml`.
#[derive(Debug, Clone)]
pub struct ActivePatch {
    pub name: PackageName,
    pub source: PatchSource,
    pub provenance: PatchProvenance,
    /// Absolute path of the patched package's `cabin.toml`.
    pub manifest_path: PathBuf,
    /// Absolute path of the patched package's directory.
    pub manifest_dir: PathBuf,
    /// The path *as written* in the declaring file.  Useful for
    /// metadata / lockfile output where we prefer to show the
    /// user-visible relative form rather than the absolute
    /// canonical path.  Cabin-owned model data, so kept UTF-8.
    pub declared_path: Utf8PathBuf,
    /// Parsed patched [`Package`].
    pub package: Package,
}

/// Container for the active patch set.  Ordered by package name
/// for deterministic iteration.
#[derive(Debug, Clone, Default)]
pub struct ActivePatchSet {
    entries: Vec<ActivePatch>,
}

impl ActivePatchSet {
    /// Iterate entries in deterministic (package-name) order.
    pub fn iter(&self) -> std::slice::Iter<'_, ActivePatch> {
        self.entries.iter()
    }
}

impl<'a> IntoIterator for &'a ActivePatchSet {
    type Item = &'a ActivePatch;
    type IntoIter = std::slice::Iter<'a, ActivePatch>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.iter()
    }
}

impl ActivePatchSet {
    /// Whether the set carries any entries.  Used by the CLI to
    /// short-circuit the no-patches path.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Number of active patches.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Lookup by package name.
    pub fn get(&self, name: &PackageName) -> Option<&ActivePatch> {
        self.entries.iter().find(|p| &p.name == name)
    }

    /// Check mandatory normal and build requirements of the given packages
    /// across platforms. Dependency resolution also checks enabled optional
    /// and dev edges when collecting the selected closure.
    ///
    /// # Errors
    /// Returns [`PatchResolutionError::Validation`] for an incompatible fork.
    pub fn validate_versions<'a>(
        &self,
        packages: impl IntoIterator<Item = &'a Package>,
    ) -> Result<(), PatchResolutionError> {
        if self.is_empty() {
            return Ok(());
        }
        let requirements = collect_version_requirements(packages, self);
        for patch in self {
            let Some(reqs) = requirements.get(&patch.name) else {
                continue;
            };
            for req in reqs {
                check_patch_version(&patch.package, req).map_err(|source| {
                    PatchResolutionError::Validation {
                        package: patch.name.as_str().to_owned(),
                        source,
                    }
                })?;
            }
        }
        Ok(())
    }

    /// Patched package names as owned strings.  Convenient for
    /// callers that need to hold the set across the loader /
    /// artifact-pipeline boundary without lifetime juggling.
    pub fn owned_patched_names(&self) -> BTreeSet<String> {
        self.entries
            .iter()
            .map(|p| p.name.as_str().to_owned())
            .collect()
    }

    /// Adapt this set into the workspace loader's
    /// [`PatchedPackageSource`] shape.  The loader stitches each
    /// entry as a local-kind package whose `(name, version,
    /// manifest_path)` is supplied here.
    pub fn workspace_sources(&self) -> Vec<PatchedPackageSource> {
        self.entries
            .iter()
            .map(|entry| PatchedPackageSource {
                name: entry.name.clone(),
                version: entry.package.version.clone(),
                manifest_path: entry.manifest_path.clone(),
            })
            .collect()
    }
}

/// The per-dependency filter shared by the patch-side collectors
/// below: active kind (dev deps are declaration-only here),
/// non-optional, and a registry `Version` source, whatever the
/// `cfg(...)` condition (the lockfile serves every platform).
/// Returns the requirement when `dep` passes, keeping
/// [`collect_patched_versioned_deps`] and
/// [`collect_version_requirements`] on the same policy.
fn active_versioned_req(dep: &cabin_core::Dependency) -> Option<&semver::VersionReq> {
    if !dep.kind.is_resolved_by_default() {
        return None;
    }
    if dep.optional {
        return None;
    }
    match &dep.source {
        DependencySource::Version(req) => Some(req),
        DependencySource::Path(_) | DependencySource::Workspace { .. } => None,
    }
}

/// Versioned dependencies declared by the patched manifests
/// themselves.
///
/// The normal workspace-closure walker only sees packages that
/// have already been stitched into the [`PackageGraph`].  Patch
/// resolution happens earlier, so callers use this helper to add
/// registry dependencies introduced by patched packages to the
/// resolver input.  The filtering policy matches
/// `collect_closure_versioned_deps_excluding_with_dev` for a
/// non-test build with no optional dependency enabled: `Normal` and
/// `Build` deps are active, dev deps are declaration-only, optional
/// deps are skipped, target predicates are ignored, and patched names
/// are excluded.
///
/// Only patches in `referenced_names` contribute - the names the
/// closure walk actually reached on active edges.  A `[patch]`
/// entry for a package this invocation never depends on is dormant
/// and must not inject dependencies (phantom fetches, lockfile
/// entries, false `links` collisions).  A referenced patch whose
/// own deps reach another patched name activates that patch too
/// (chains resolve to a fixed point).
///
/// # Errors
/// Returns [`crate::WorkspaceError::UncombinableRequirements`] when
/// the requirements collected for a single dependency name cannot be
/// combined into one [`semver::VersionReq`] (see
/// [`crate::selection::combine_version_reqs`]).
pub fn collect_patched_versioned_deps(
    active_patches: &ActivePatchSet,
    excluded_names: &BTreeSet<String>,
    referenced_names: &BTreeSet<String>,
) -> Result<PatchedVersionedDeps, crate::WorkspaceError> {
    let mut combined: BTreeMap<PackageName, Vec<String>> = BTreeMap::new();

    let mut worklist: Vec<&ActivePatch> = active_patches
        .into_iter()
        .filter(|patch| referenced_names.contains(patch.name.as_str()))
        .collect();
    let mut folded: BTreeSet<&str> = worklist.iter().map(|patch| patch.name.as_str()).collect();
    while let Some(patch) = worklist.pop() {
        for dep in &patch.package.dependencies {
            let Some(req) = active_versioned_req(dep) else {
                continue;
            };
            if excluded_names.contains(dep.name.as_str()) {
                if folded.insert(dep.name.as_str())
                    && let Some(chained) = active_patches
                        .into_iter()
                        .find(|candidate| candidate.name.as_str() == dep.name.as_str())
                {
                    worklist.push(chained);
                }
                continue;
            }
            combined
                .entry(dep.name.clone())
                .or_default()
                .push(req.to_string());
        }
    }
    let activated: BTreeSet<String> = folded.into_iter().map(str::to_owned).collect();

    Ok(PatchedVersionedDeps {
        deps: combine_folded_reqs(combined)?,
        activated,
    })
}

/// Combine the per-name requirement lists a fold collected into
/// single [`semver::VersionReq`]s.
fn combine_folded_reqs(
    combined: BTreeMap<PackageName, Vec<String>>,
) -> Result<BTreeMap<PackageName, semver::VersionReq>, crate::WorkspaceError> {
    let mut out = BTreeMap::new();
    for (name, mut reqs) in combined {
        reqs.sort();
        reqs.dedup();
        let parsed =
            crate::selection::combine_version_reqs(&reqs).map_err(|(requirements, source)| {
                crate::WorkspaceError::UncombinableRequirements {
                    name: name.as_str().to_owned(),
                    requirements,
                    source,
                }
            })?;
        out.insert(name, parsed);
    }
    Ok(out)
}

/// [`collect_patched_versioned_deps`]'s result: the folded
/// requirements plus every patch the fold actually reached - the
/// referenced seed AND the patches discovered through fork
/// dependency chains.  Consumers that attribute per-patch state
/// (fork `links` claims, upstream-claim suppression) must use
/// `activated`, not the seed, or a chained fork's claims vanish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchedVersionedDeps {
    pub deps: BTreeMap<PackageName, semver::VersionReq>,
    pub activated: BTreeSet<String>,
}

/// Graph indices of the `activated` patches' fork packages - the
/// roots the CLI's feature-aware fork claim pass grows from.
#[must_use]
pub fn activated_fork_indices(
    graph: &PackageGraph,
    active_patches: &ActivePatchSet,
    activated: &BTreeSet<String>,
) -> Vec<usize> {
    active_patches
        .into_iter()
        .filter(|patch| activated.contains(patch.name.as_str()))
        .filter_map(|patch| graph.index_of(patch.name.as_str()))
        .collect()
}

/// Inputs to [`resolve_active_patches`].
pub struct PatchResolutionInputs<'a> {
    /// Loaded initial workspace graph.  Its `root_dir` anchors
    /// relative manifest patch paths, and its packages supply the
    /// version requirements on patched names.
    pub graph: &'a PackageGraph,
    /// Manifest-declared patches.
    pub manifest_patches: &'a cabin_core::PatchManifestSettings,
    /// Config-derived patches keyed by package name.  Each entry
    /// carries the path of the config file that declared it so
    /// relative paths resolve against that file's directory.
    pub config_patches: &'a BTreeMap<PackageName, ConfigPatchInput>,
}

/// One config-derived patch entry as the orchestration layer
/// hands it off to the resolver.  The orchestration layer maps
/// `cabin_config::EffectivePatch` into this shape so this crate
/// stays free of `cabin-config` dependency.
#[derive(Debug, Clone)]
pub struct ConfigPatchInput {
    pub source: PatchSource,
    pub provenance: PatchProvenance,
    /// Path of the config file that declared this patch.
    pub declared_in: PathBuf,
}

/// Load patches and check mandatory requirements across the whole input
/// graph. For a package selection, start with [`load_patch_manifests`].
///
/// # Errors
/// Returns a [`PatchResolutionError`] when a merged patch fails to
/// resolve: [`PatchResolutionError::Validation`] when the patched
/// `cabin.toml` is missing, declares no `[package]`, names a
/// different package, or violates a non-optional normal or build
/// requirement; and [`PatchResolutionError::ManifestParse`] when the
/// patched manifest cannot be loaded or its path canonicalized.
pub fn resolve_active_patches(
    inputs: &PatchResolutionInputs<'_>,
) -> Result<ActivePatchSet, PatchResolutionError> {
    let patches = load_patch_manifests(inputs)?;
    patches.validate_versions(inputs.graph.packages.iter().map(|p| &p.package))?;
    Ok(patches)
}

/// Load local forks before package selection. Config entries override
/// manifest entries of the same name. Version checks depend on which
/// packages the command reaches through the resulting graph.
///
/// # Errors
/// Returns [`PatchResolutionError`] for an invalid path, manifest or name.
pub fn load_patch_manifests(
    inputs: &PatchResolutionInputs<'_>,
) -> Result<ActivePatchSet, PatchResolutionError> {
    let root_dir = inputs.graph.root_dir.clone();

    let mut merged: BTreeMap<PackageName, MergedEntry> = BTreeMap::new();
    for (name, source) in &inputs.manifest_patches.entries {
        merged.insert(
            name.clone(),
            MergedEntry {
                source: source.clone(),
                provenance: PatchProvenance::Manifest,
                base_dir: root_dir.clone(),
            },
        );
    }
    for (name, entry) in inputs.config_patches {
        let base_dir = entry
            .declared_in
            .parent()
            .map_or_else(|| root_dir.clone(), Path::to_path_buf);
        merged.insert(
            name.clone(),
            MergedEntry {
                source: entry.source.clone(),
                provenance: entry.provenance,
                base_dir,
            },
        );
    }

    let mut entries: Vec<ActivePatch> = Vec::with_capacity(merged.len());
    for (name, entry) in merged {
        let resolved = resolve_one_patch(&name, entry)?;
        entries.push(resolved);
    }
    entries.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));

    Ok(ActivePatchSet { entries })
}

struct MergedEntry {
    source: PatchSource,
    provenance: PatchProvenance,
    base_dir: PathBuf,
}

fn collect_version_requirements<'a>(
    packages: impl IntoIterator<Item = &'a Package>,
    patches: &ActivePatchSet,
) -> BTreeMap<PackageName, Vec<semver::VersionReq>> {
    let mut out: BTreeMap<PackageName, Vec<semver::VersionReq>> = BTreeMap::new();
    for package in packages {
        for dep in &package.dependencies {
            if patches.get(&dep.name).is_none() {
                continue;
            }
            let Some(req) = active_versioned_req(dep) else {
                continue;
            };
            out.entry(dep.name.clone()).or_default().push(req.clone());
        }
    }
    for reqs in out.values_mut() {
        reqs.sort_by_cached_key(std::string::ToString::to_string);
        reqs.dedup_by(|a, b| a.to_string() == b.to_string());
    }
    out
}

pub(crate) fn check_patch_version(
    package: &Package,
    requirement: &semver::VersionReq,
) -> Result<(), PatchValidationError> {
    if requirement.matches(&package.version) {
        return Ok(());
    }
    Err(PatchValidationError::VersionMismatch {
        package: package.name.as_str().to_owned(),
        version: package.version.to_string(),
        requirement: requirement.to_string(),
    })
}

fn resolve_one_patch(
    name: &PackageName,
    entry: MergedEntry,
) -> Result<ActivePatch, PatchResolutionError> {
    let MergedEntry {
        source,
        provenance,
        base_dir,
    } = entry;
    match source {
        PatchSource::Path {
            path: declared_path,
        } => {
            // `declared_path` is the Cabin-owned UTF-8 path as
            // written in the declaration.  Patch resolution from here
            // is a filesystem operation, so `absolute_dir` (used to
            // locate `cabin.toml` on disk) is a `std::path` value.
            let absolute_dir = if declared_path.is_absolute() {
                declared_path.as_std_path().to_path_buf()
            } else {
                base_dir.join(declared_path.as_std_path())
            };
            let manifest_path = absolute_dir.join("cabin.toml");
            if !manifest_path.is_file() {
                return Err(PatchResolutionError::Validation {
                    package: name.as_str().to_owned(),
                    source: PatchValidationError::MissingManifest {
                        package: name.as_str().to_owned(),
                        path: declared_path.as_str().to_owned(),
                    },
                });
            }
            let parsed = cabin_manifest::load_manifest(&manifest_path).map_err(|err| {
                PatchResolutionError::ManifestParse {
                    package: name.as_str().to_owned(),
                    source: PatchManifestLoadError::Parse(Box::new(err)),
                }
            })?;
            let package = parsed
                .package
                .ok_or_else(|| PatchResolutionError::Validation {
                    package: name.as_str().to_owned(),
                    source: PatchValidationError::ManifestHasNoPackage {
                        package: name.as_str().to_owned(),
                        path: declared_path.as_str().to_owned(),
                    },
                })?;
            if &package.name != name {
                return Err(PatchResolutionError::Validation {
                    package: name.as_str().to_owned(),
                    source: PatchValidationError::PackageNameMismatch {
                        package: name.as_str().to_owned(),
                        actual: package.name.as_str().to_owned(),
                    },
                });
            }
            if package.inherited.version {
                return Err(PatchResolutionError::Validation {
                    package: name.as_str().to_owned(),
                    source: PatchValidationError::InheritedVersion {
                        package: name.as_str().to_owned(),
                    },
                });
            }
            // Canonicalize the manifest path so the workspace
            // loader's dedup-by-canonical-path machinery sees a
            // consistent value - via the project's single canonicalize
            // boundary, so the two never disagree on Windows (where
            // `\\?\` would otherwise leak in only on this path).
            let canonical_manifest = cabin_fs::canonicalize(&manifest_path).map_err(|err| {
                PatchResolutionError::ManifestParse {
                    package: name.as_str().to_owned(),
                    source: PatchManifestLoadError::Canonicalize {
                        path: manifest_path.clone(),
                        source: err,
                    },
                }
            })?;
            let canonical_dir = canonical_manifest
                .parent()
                .map_or(absolute_dir, Path::to_path_buf);
            Ok(ActivePatch {
                name: name.clone(),
                source: PatchSource::Path {
                    path: declared_path.clone(),
                },
                provenance,
                manifest_path: canonical_manifest,
                manifest_dir: canonical_dir,
                declared_path,
                package,
            })
        }
    }
}

/// Errors loading patches or checking their versions.
#[derive(Debug, Error, Diagnostic)]
pub enum PatchResolutionError {
    /// A patch failed structural validation (missing source,
    /// missing cabin.toml, name mismatch, version mismatch, …).
    /// Wraps the typed [`PatchValidationError`] from `cabin-core`
    /// so the inner error carries its own user-readable wording.
    #[error("invalid patch for `{package}`: {source}")]
    Validation {
        package: String,
        #[source]
        source: PatchValidationError,
    },

    /// Cabin could not load the patched manifest.  Wraps the
    /// typed [`PatchManifestLoadError`] so callers can inspect
    /// the failure kind.
    #[error("invalid patch for `{package}`: {source}")]
    #[diagnostic(forward(source))]
    ManifestParse {
        package: String,
        #[source]
        source: PatchManifestLoadError,
    },
}

/// Why a patched manifest failed to load: the manifest did not
/// parse, or its path could not be canonicalized.  The parse error
/// is boxed to keep this enum (and the containing
/// [`PatchResolutionError`]) small.
#[derive(Debug, Error, Diagnostic)]
pub enum PatchManifestLoadError {
    #[error(transparent)]
    #[diagnostic(transparent)]
    Parse(Box<ManifestError>),
    #[error("failed to resolve {path}: {source}", path = path.display())]
    Canonicalize {
        path: PathBuf,
        source: std::io::Error,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load_workspace;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use std::assert_matches;

    /// Build a workspace where `app` references `fmt` through
    /// `dep_block` and patches it with a local fork at version
    /// `0.1.0`.  The block is the user's chance to switch dep kind
    /// / optional / target condition while keeping the rest of the
    /// fixture identical.
    fn fixture(parent: &TempDir, dep_block: &str) -> PackageGraph {
        parent
            .child("fmt/cabin.toml")
            .write_str(
                r#"[package]
name = "fmt"
version = "0.1.0"
"#,
            )
            .unwrap();
        let manifest = format!(
            r#"[package]
name = "app"
version = "0.1.0"

{dep_block}

[patch]
fmt = {{ path = "../fmt" }}
"#,
        );
        parent.child("app/cabin.toml").write_str(&manifest).unwrap();
        load_workspace(parent.path().join("app/cabin.toml")).unwrap()
    }

    fn resolve_with(graph: &PackageGraph) -> Result<ActivePatchSet, PatchResolutionError> {
        let manifest_patches = &graph.root_settings.patches;
        let empty: BTreeMap<PackageName, ConfigPatchInput> = BTreeMap::new();
        resolve_active_patches(&PatchResolutionInputs {
            graph,
            manifest_patches,
            config_patches: &empty,
        })
    }

    #[test]
    fn patch_error_displays_the_manifest_path_once() {
        let dir = TempDir::new().unwrap();
        let graph = fixture(&dir, "");
        for (manifest, reason) in [
            ("[package", "could not parse"),
            (
                r#"[package]
name = "fmt"
version = "bad"
"#,
                "invalid version",
            ),
        ] {
            dir.child("fmt/cabin.toml").write_str(manifest).unwrap();
            let err = resolve_with(&graph).unwrap_err();
            assert_matches!(err, PatchResolutionError::ManifestParse { .. });
            let message = err.to_string();
            assert!(message.contains(reason), "{message}");
            assert_eq!(message.matches("cabin.toml").count(), 1, "{message}");
        }
    }

    #[test]
    fn patch_with_an_inherited_version_is_refused() {
        let dir = TempDir::new().unwrap();
        let graph = fixture(&dir, "[dependencies]\nfmt = \">=0.1\"");
        dir.child("fmt/cabin.toml")
            .write_str("[package]\nname = \"fmt\"\nversion.workspace = true\n")
            .unwrap();
        assert_matches!(
            resolve_with(&graph).unwrap_err(),
            PatchResolutionError::Validation {
                source: PatchValidationError::InheritedVersion { .. },
                ..
            }
        );
    }

    #[test]
    fn patch_target_without_package_table_reports_no_package() {
        // The patched directory's `cabin.toml` exists and parses
        // but is a pure `[workspace]` root with no `[package]`.
        // The error must say the manifest declares no `[package]`,
        // not the misleading "does not contain a cabin.toml".
        let dir = TempDir::new().unwrap();
        let graph = fixture(&dir, "[dependencies]\nfmt = \">=0.1\"");
        // Overwrite the patched `fmt` manifest with a workspace-only
        // table: it parses fine but exposes no package to patch in.
        dir.child("fmt/cabin.toml")
            .write_str("[workspace]\nmembers = []\n")
            .unwrap();
        let err = resolve_with(&graph).expect_err("workspace-only patch target must be rejected");
        match err {
            PatchResolutionError::Validation { source, .. } => {
                assert_matches!(
                    source,
                    PatchValidationError::ManifestHasNoPackage { .. },
                    "expected ManifestHasNoPackage, got {source:?}"
                );
            }
            PatchResolutionError::ManifestParse { .. } => {
                panic!("expected Validation error, got ManifestParse")
            }
        }
    }

    #[test]
    fn dev_dependency_constrains_the_patch_version_only_when_active() {
        let dir = TempDir::new().unwrap();
        let graph = fixture(&dir, "[dev-dependencies]\nfmt = \">=99\"");
        let resolved = resolve_with(&graph).expect("dev-only requirement must not gate patch");
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved.iter().next().unwrap().name.as_str(), "fmt");

        let dev_for = BTreeSet::from(["app".to_owned()]);
        let graph = crate::load_workspace_with_options(
            dir.path().join("app/cabin.toml"),
            &crate::WorkspaceLoadOptions {
                registry: &[],
                patches: &resolved.workspace_sources(),
                registry_policy: crate::RegistryPolicy::Strict,
                include_dev_for: &dev_for,
            },
        )
        .unwrap();
        let selection =
            crate::resolve_package_selection(&graph, &crate::PackageSelection::current_package())
                .unwrap();
        let deps = crate::collect_closure_versioned_deps_excluding_with_dev(
            &graph,
            &selection.closure(&graph),
            |_, _| false,
            &resolved.owned_patched_names(),
            &dev_for,
        );
        assert_matches!(
            deps,
            Err(crate::WorkspaceError::PatchRequirement {
                source: PatchValidationError::VersionMismatch { .. },
                ..
            })
        );
    }

    #[test]
    fn optional_dep_does_not_block_patch_version() {
        // The selected closure checks the requirement after feature resolution.
        let dir = TempDir::new().unwrap();
        let graph = fixture(
            &dir,
            "[dependencies]\nfmt = { version = \">=99\", optional = true }",
        );
        let resolved = resolve_with(&graph).expect("optional requirement must not gate patch");
        assert_eq!(resolved.len(), 1);
    }

    #[test]
    fn target_conditional_dep_validates_patch_version() {
        // The lockfile serves every platform, so a requirement gated
        // to a platform this machine is not still bounds the patch.
        let dir = TempDir::new().unwrap();
        let graph = fixture(
            &dir,
            "[target.'cfg(os = \"never-an-os\")'.dependencies]\nfmt = \">=99\"",
        );
        let err = resolve_with(&graph).expect_err("a gated requirement must reject the patch");
        assert_matches!(
            err,
            PatchResolutionError::Validation {
                source: PatchValidationError::VersionMismatch { .. },
                ..
            }
        );
    }

    #[test]
    fn active_normal_dep_still_validates_patch_version() {
        // Negative control for the dev and optional tests above: an
        // active normal dep with an unsatisfiable requirement still
        // surfaces `VersionMismatch`.
        let dir = TempDir::new().unwrap();
        let graph = fixture(&dir, "[dependencies]\nfmt = \">=99\"");
        let err = resolve_with(&graph).expect_err("active requirement must reject patch");
        match err {
            PatchResolutionError::Validation { source, .. } => {
                assert_matches!(
                    source,
                    PatchValidationError::VersionMismatch { .. },
                    "expected VersionMismatch, got {source:?}"
                );
            }
            PatchResolutionError::ManifestParse { .. } => {
                panic!("expected Validation error, got ManifestParse")
            }
        }
    }

    #[test]
    fn patched_manifest_versioned_deps_follow_workspace_policy() {
        let dir = TempDir::new().unwrap();
        dir.child("fmt/cabin.toml")
            .write_str(
                r#"[package]
name = "fmt"
version = "0.1.0"

[dependencies]
logging = "^1"
fmt = "^99"
optional-lib = { version = "^2", optional = true }
optional-registry = { version = "^3", optional = true }

[dev-dependencies]
testkit = "^1"

[target.'cfg(os = "never-an-os")'.dependencies]
target-only = "^1"
"#,
            )
            .unwrap();
        for (name, version, dependency) in [
            ("logging", "1.0.0", "spdlog"),
            ("optional-lib", "2.0.0", "unused"),
        ] {
            dir.child(format!("{name}/cabin.toml"))
                .write_str(&format!(
                    r#"[package]
name = "{name}"
version = "{version}"

[dependencies]
{dependency} = "^1.13"
"#
                ))
                .unwrap();
        }
        dir.child("app/cabin.toml")
            .write_str(
                r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=0.1"

[patch]
fmt = { path = "../fmt" }
logging = { path = "../logging" }
optional-lib = { path = "../optional-lib" }
"#,
            )
            .unwrap();

        let graph = load_workspace(dir.path().join("app/cabin.toml")).unwrap();
        let patches = resolve_with(&graph).unwrap();
        let excluded = patches.owned_patched_names();

        let referenced = BTreeSet::from(["fmt".to_owned()]);
        let collected = collect_patched_versioned_deps(&patches, &excluded, &referenced).unwrap();
        assert_eq!(
            collected.activated,
            BTreeSet::from(["fmt".to_owned(), "logging".to_owned()])
        );
        let rendered: BTreeMap<_, _> = collected
            .deps
            .iter()
            .map(|(name, req)| (name.as_str().to_owned(), req.to_string()))
            .collect();

        assert_eq!(
            rendered,
            BTreeMap::from([
                ("spdlog".to_owned(), "^1.13".to_owned()),
                ("target-only".to_owned(), "^1".to_owned()),
            ])
        );
    }
}
