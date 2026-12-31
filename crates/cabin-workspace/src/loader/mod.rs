use crate::error::WorkspaceError;
use crate::graph::{DependencyEdge, PackageGraph, PackageKind, WorkspacePackage};
use crate::reorder::reorder;
use cabin_core::{DependencyKind, DependencySource, PackageName};
use cabin_manifest::{ParsedManifest, RootSettings};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use vstd::prelude::*;

mod members;
mod own_workspace;
#[cfg(test)]
mod tests;
mod topo;

pub(crate) use self::members::{WorkspaceMembers, expand_workspace_members};
use self::members::{
    expand_pattern, resolve_workspace_dependencies, resolve_workspace_package,
    resolve_workspace_standards,
};
use self::own_workspace::Workspaces;
use self::topo::topo_sort;

/// One registry package source that has already been fetched and
/// extracted by `cabin-artifact`. `cabin-workspace` accepts these
/// pre-resolved entries via [`load_workspace_with_options`] so it can
/// fold them into the package graph alongside local packages.
#[derive(Debug, Clone)]
pub struct RegistryPackageSource {
    pub name: PackageName,
    pub version: semver::Version,
    /// Absolute path to the extracted package's `cabin.toml`.
    pub manifest_path: PathBuf,
}

/// One patched package source.  Like [`RegistryPackageSource`],
/// the loader stitches the supplied `(name, version,
/// manifest_path)` into the graph; unlike a registry entry, the
/// resulting [`WorkspacePackage`] is tagged `kind = PackageKind::Local`
/// because the user pointed Cabin at a local working copy.  The
/// orchestration layer in `cabin` filters the regular
/// registry list so a patched name's only entry comes from
/// `patches`.
#[derive(Debug, Clone)]
pub struct PatchedPackageSource {
    pub name: PackageName,
    pub version: semver::Version,
    /// Absolute path to the patched package's `cabin.toml`.
    pub manifest_path: PathBuf,
}

/// Load a workspace or a single package starting from the given manifest
/// path.  Workspace members and local path dependencies are resolved
/// recursively against the filesystem; a topologically-sorted
/// [`PackageGraph`] is returned.
///
/// This is the convenience form for callers that only have local
/// packages.  For registry / patch / dev-dep policy, use
/// [`load_workspace_with_options`].
///
/// # Errors
/// Returns a [`WorkspaceError`] when loading fails - the manifest is
/// missing or unreadable, contains neither `[package]` nor
/// `[workspace]`, a workspace member or local path dependency cannot
/// be resolved, package names collide, or a dependency cycle is
/// detected.
pub fn load_workspace(manifest_path: impl AsRef<Path>) -> Result<PackageGraph, WorkspaceError> {
    load_workspace_inner(
        manifest_path,
        &[],
        &[],
        &RegistryPolicy::Strict,
        &BTreeSet::new(),
    )
}

/// Options bag for the workspace loader.  Threads custom policy
/// (registry / patches / dev-dep activation) through
/// a single call.
#[derive(Debug, Clone)]
pub struct WorkspaceLoadOptions<'a> {
    /// Already-resolved registry package sources.
    pub registry: &'a [RegistryPackageSource],
    /// Active patches (resolved by [`crate::patch`]).
    pub patches: &'a [PatchedPackageSource],
    /// How the loader treats a missing-registry edge: every parent
    /// is strict by default; pre-resolution loads use
    /// [`RegistryPolicy::StrictFor`] to scope enforcement (or
    /// disable it with an empty set).
    pub registry_policy: RegistryPolicy<'a>,
    /// Names of packages whose `[dev-dependencies]` should be
    /// loaded as real graph edges.  Empty matches the
    /// `cabin build` policy of treating dev-deps as
    /// declaration-only; `cabin test` populates this with the
    /// names of the test-running packages.
    pub include_dev_for: &'a BTreeSet<String>,
}

verus! {

/// The caller must use the same selected dev edges for both loads.
/// Without resolution or patches there are no sources to add, so a
/// stricter registry policy has no effect. Verus cannot check filesystem
/// reads in `load_workspace_inner`. We assume stable manifests. See
/// `registry_strictness_does_not_change_a_dev_graph_without_sources`.
pub fn needs_registry_reload(resolved: bool, patch_count: usize) -> (reload: bool)
    ensures
        !reload <==> !resolved && patch_count == 0,
{
    resolved || patch_count != 0
}

/// Whether to refuse the tables of a manifest that only take effect in
/// the root's: `[profile.*]`, `[toolchain]` and `[build]`.  In a
/// `registry` package they are for its author's own builds, and a
/// project that depends on it cannot remove them, so there they have no
/// effect instead.
fn refuses_root_tables(root: bool, registry: bool) -> (refuses: bool)
    ensures
        refuses == (!root && !registry),
{
    !root && !registry
}

} // verus!

/// How the loader treats a versioned dependency edge whose name is
/// in neither `registry` nor `patches`.  The policy applies
/// only when at least one of them is supplied; with none, every
/// versioned edge is skipped.  A pre-resolution load carries no
/// registry yet but may carry patches; [`RegistryPolicy::StrictFor`]
/// with an empty set keeps such a load from reporting the
/// not-yet-fetched dependencies as missing.
#[derive(Debug, Clone, Default)]
pub enum RegistryPolicy<'a> {
    /// Every parent's registry deps must be present in `registry`.
    /// Default.
    #[default]
    Strict,
    /// Strict only for parents whose names appear in the set;
    /// names outside silently skip a missing-registry edge.
    /// Passing an empty set tolerates every parent - used by
    /// pre-resolution loads.
    StrictFor(&'a BTreeSet<String>),
}

impl RegistryPolicy<'_> {
    fn requires_registry_for(&self, parent_name: &str) -> bool {
        match self {
            Self::Strict => true,
            Self::StrictFor(set) => set.contains(parent_name),
        }
    }
}

/// Load the workspace with registry sources, patches, and dev-dependency
/// activation from `options`.  Packages listed in `include_dev_for`
/// contribute their `[dev-dependencies]` as graph edges; dev-deps do not
/// propagate transitively.
///
/// # Errors
/// Returns a [`WorkspaceError`] when loading fails - covering the
/// manifest, member-expansion, local-path, duplicate-name, and
/// cycle failures of [`load_workspace`], plus the variants registry
/// and patch sources enable: registry-source name/version mismatches,
/// a patch sharing a registry source's manifest or name, a registry
/// package declaring a `path` dependency or a `{ workspace = true }`
/// marker, and unresolved registry dependencies for parents the
/// registry policy treats as strict.
pub fn load_workspace_with_options(
    manifest_path: impl AsRef<Path>,
    options: &WorkspaceLoadOptions<'_>,
) -> Result<PackageGraph, WorkspaceError> {
    load_workspace_inner(
        manifest_path,
        options.registry,
        options.patches,
        &options.registry_policy,
        options.include_dev_for,
    )
}

#[allow(clippy::too_many_lines)] // linear scan-then-load pipeline; splitting would scatter the load loop
#[tracing::instrument(name = "load_workspace", level = "info", skip_all)]
fn load_workspace_inner(
    manifest_path: impl AsRef<Path>,
    registry: &[RegistryPackageSource],
    patches: &[PatchedPackageSource],
    policy: &RegistryPolicy<'_>,
    include_dev_for: &BTreeSet<String>,
) -> Result<PackageGraph, WorkspaceError> {
    let manifest_path = canonicalize(manifest_path.as_ref())?;
    let root_dir = manifest_path
        .parent()
        .ok_or_else(|| WorkspaceError::Io {
            path: manifest_path.clone(),
            source: std::io::Error::other("manifest path has no parent directory"),
        })?
        .to_path_buf();

    let mut root_manifest = parse_manifest(&manifest_path)?;
    if root_manifest.package.is_none() && root_manifest.workspace.is_none() {
        return Err(WorkspaceError::EmptyManifest {
            path: manifest_path,
        });
    }

    let is_workspace_root = root_manifest.workspace.is_some();
    let has_root_package = root_manifest.package.is_some();

    // By canonical path, the manifests read before their package is
    // loaded: neither its load nor another dependent reads one again.
    let mut parsed = HashMap::new();
    let WorkspaceRootScan {
        primary_manifest_paths,
        excluded_member_paths,
        default_members: workspace_default_members,
    } = scan_workspace_root(&root_manifest, &root_dir, &manifest_path, &mut parsed)?;
    // The root package, when present, precedes the sorted members even if
    // its manifest path sorts after theirs. Keep this order for the graph.
    let (root_package_path, member_paths) =
        primary_manifest_paths.split_at(usize::from(root_manifest.package.is_some()));
    // `workspaces` holds the root's own table.
    parsed.insert(
        manifest_path.clone(),
        ParsedManifest {
            package: root_manifest.package.take(),
            workspace: None,
            root_settings: RootSettings::default(),
        },
    );
    let mut workspaces = Workspaces::new(&manifest_path, root_manifest.workspace.as_ref());

    let registry_lookup = build_registry_lookup(registry, patches)?;

    let mut loader = Loader::default();
    let mut to_load = initial_load_queue(&primary_manifest_paths, registry, patches)?;
    let root_manifest_path = manifest_path.clone();
    let ctx = DepResolutionContext {
        registry: &registry_lookup,
        policy,
        include_dev_for,
    };
    while let Some(manifest_path) = to_load.pop() {
        if loader.manifest_index.contains_key(&manifest_path) {
            continue;
        }
        let manifest = match parsed.remove(&manifest_path) {
            Some(manifest) => manifest,
            None => parse_manifest(&manifest_path)?,
        };
        // Members and path dependencies are checked for a [package]
        // before they are queued, so only a registry or patch
        // manifest can lack one here (`verify_dep_path_names` reports
        // the same error when another source reaches it first).
        let package = manifest
            .package
            .ok_or_else(|| WorkspaceError::PackageSourceIsWorkspace {
                path: manifest_path.clone(),
            })?;

        reject_member_manifest_overrides(
            &package,
            &manifest_path,
            &root_manifest_path,
            &registry_lookup,
        )?;
        validate_registry_pin(&package, &manifest_path, &registry_lookup)?;

        let manifest_dir = manifest_path
            .parent()
            .expect("canonicalized manifest path has a parent")
            .to_path_buf();

        // Registry-materialized manifests never reach the workspace
        // rewrites: their markers (dependency or `[package]` field) are
        // rejected defensively first.
        reject_external_workspace_markers(&package, &manifest_path, &registry_lookup)?;

        let (package, inherits_from) = if package.workspace_marker().is_some() {
            let shared = if own_workspace::is_primary(
                root_package_path.contains(&manifest_path),
                member_paths.binary_search(&manifest_path),
            ) {
                workspaces.loaded(&package, &manifest_path)?
            } else {
                workspaces.nearest(&package, &manifest_path, manifest.workspace.as_ref())?
            };
            let package = resolve_workspace_dependencies(package, shared)?;
            let package = resolve_workspace_standards(package, shared, &manifest_path)?;
            let package = resolve_workspace_package(package, shared, &manifest_path)?;
            (package, Some(shared.manifest_path.clone()))
        } else {
            (package, None)
        };

        // With every declaration resolved, reject a target whose
        // implementation standard lies outside its interface range
        // (below the minimum or above the maximum) - its own sources
        // could not include its own public headers.
        if let Some(contradiction) = cabin_core::find_interface_standard_contradictions(&package)
            .into_iter()
            .next()
        {
            return Err(WorkspaceError::InterfaceStandardContradiction {
                path: manifest_path,
                source: contradiction,
            });
        }

        let dep_paths = resolve_dep_paths(&ctx, &package, &manifest_path, &manifest_dir)?;
        verify_dep_path_names(&dep_paths, &registry_lookup, &loader, &mut parsed)?;

        let index = loader.packages.len();
        loader.manifest_index.insert(manifest_path.clone(), index);
        loader.packages.push(LoadedPackage {
            package,
            manifest_path,
            manifest_dir,
            inherits_from,
            dep_paths,
        });
        for dep in &loader.packages[index].dep_paths {
            to_load.push(dep.path.clone());
        }
    }

    drop(parsed);

    reject_duplicate_package_names(&loader.packages)?;
    let packages = link_workspace_packages(&loader, &registry_lookup);
    // Only the path index is needed once the graph owns its packages.
    // Release the original manifests before allocating the topological order.
    drop(loader.packages);
    let (sorted, new_position) = apply_topo_order(packages)?;

    let primary_packages: Vec<usize> = primary_manifest_paths
        .iter()
        .map(|p| new_position[loader.manifest_index[p]])
        .collect();

    let root_package =
        has_root_package.then(|| new_position[loader.manifest_index[&manifest_path]]);

    let default_members = resolve_default_members(
        &workspace_default_members,
        &root_dir,
        &loader.manifest_index,
        &new_position,
        &primary_packages,
    )?;

    Ok(PackageGraph {
        root_manifest_path: manifest_path,
        root_dir,
        is_workspace_root,
        root_package,
        root_settings: root_manifest.root_settings.into(),
        primary_packages,
        default_members,
        excluded_members: excluded_member_paths,
        packages: sorted,
    })
}

/// Workspace-root facts collected before the load loop runs: the
/// primary manifest set (root package plus expanded members), the
/// excluded member paths, and the raw `default-members` entries.
struct WorkspaceRootScan {
    primary_manifest_paths: Vec<PathBuf>,
    excluded_member_paths: Vec<PathBuf>,
    default_members: Vec<String>,
}

/// Seed the primary-package set from the root manifest and, when a
/// `[workspace]` table is present, expand member globs (rejecting
/// nested workspaces).  Adds the members' manifests to `parsed`.
fn scan_workspace_root(
    root_manifest: &ParsedManifest,
    root_dir: &Path,
    manifest_path: &Path,
    parsed: &mut HashMap<PathBuf, ParsedManifest>,
) -> Result<WorkspaceRootScan, WorkspaceError> {
    let mut primary_manifest_paths: Vec<PathBuf> = Vec::new();

    if root_manifest.package.is_some() {
        primary_manifest_paths.push(manifest_path.to_path_buf());
    }

    let mut default_members: Vec<String> = Vec::new();
    let mut excluded_member_paths: Vec<PathBuf> = Vec::new();
    if let Some(workspace) = &root_manifest.workspace {
        let WorkspaceMembers { included, excluded } =
            expand_workspace_members(root_dir, &workspace.members, &workspace.exclude)?;
        for canonical in included {
            let member = parse_manifest(&canonical)?;
            if member.workspace.is_some() {
                return Err(WorkspaceError::NestedWorkspace { path: canonical });
            }
            parsed.insert(canonical.clone(), member);
            primary_manifest_paths.push(canonical);
        }
        excluded_member_paths = excluded;
        default_members.clone_from(&workspace.default_members);
    }
    Ok(WorkspaceRootScan {
        primary_manifest_paths,
        excluded_member_paths,
        default_members,
    })
}

/// Name / canonical-path lookup maps for registry and patch
/// sources, canonicalizing paths so the dedup-by-canonical-path
/// steps see a consistent value.  Patches contribute the same
/// `(name, version, manifest_path)` information as registry entries
/// but ultimately produce local-kind packages.
struct RegistryLookup<'a> {
    /// name -> canonical manifest path (registry entries and
    /// patches); the loader resolves versioned deps through this.
    by_name: HashMap<&'a str, PathBuf>,
    /// Canonical manifest path -> the pinned entry, so loading can
    /// compare the actual manifest contents against what the
    /// resolver pinned.
    entries: HashMap<PathBuf, RegistryEntry<'a>>,
}

struct RegistryEntry<'a> {
    name: &'a PackageName,
    version: &'a semver::Version,
    /// Came from `patches`: stays `PackageKind::Local`.
    is_patch: bool,
}

impl RegistryLookup<'_> {
    /// Whether `manifest_path` came from an untrusted registry
    /// archive: the one predicate behind the
    /// registry-only guards and `PackageKind::Registry`.  Patches are
    /// user-controlled local working copies, so they never count.
    fn is_registry(&self, manifest_path: &Path) -> bool {
        self.entries
            .get(manifest_path)
            .is_some_and(|entry| !entry.is_patch)
    }
}

fn build_registry_lookup<'a>(
    registry: &'a [RegistryPackageSource],
    patches: &'a [PatchedPackageSource],
) -> Result<RegistryLookup<'a>, WorkspaceError> {
    let mut by_name: HashMap<&str, PathBuf> = HashMap::new();
    let mut entries: HashMap<PathBuf, RegistryEntry<'a>> = HashMap::new();
    for entry in registry {
        let canonical = canonicalize(&entry.manifest_path)?;
        by_name.insert(entry.name.as_str(), canonical.clone());
        entries.insert(
            canonical,
            RegistryEntry {
                name: &entry.name,
                version: &entry.version,
                is_patch: false,
            },
        );
    }
    // Reject overlap so a caller bug never turns a registry package
    // into a trusted local patch.
    for entry in patches {
        let canonical = canonicalize(&entry.manifest_path)?;
        if entries.contains_key(&canonical) {
            return Err(WorkspaceError::PatchConflictsWithRegistry {
                package: entry.name.as_str().to_owned(),
                path: canonical,
            });
        }
        if let Some(existing) = by_name.insert(entry.name.as_str(), canonical.clone()) {
            return Err(WorkspaceError::DuplicatePackageName {
                name: entry.name.as_str().to_owned(),
                first: existing,
                second: canonical,
            });
        }
        entries.insert(
            canonical,
            RegistryEntry {
                name: &entry.name,
                version: &entry.version,
                is_patch: true,
            },
        );
    }
    Ok(RegistryLookup { by_name, entries })
}

/// Assemble the initial load queue: every primary manifest plus the
/// registry and patch manifests.  The externals are not primary, but
/// they must appear in the package graph.
fn initial_load_queue(
    primary_manifest_paths: &[PathBuf],
    registry: &[RegistryPackageSource],
    patches: &[PatchedPackageSource],
) -> Result<Vec<PathBuf>, WorkspaceError> {
    let mut to_load: Vec<PathBuf> = primary_manifest_paths.to_vec();
    for entry in registry {
        to_load.push(canonicalize(&entry.manifest_path)?);
    }
    for entry in patches {
        to_load.push(canonicalize(&entry.manifest_path)?);
    }
    Ok(to_load)
}

/// Refuse a package that declares `[profile.*]`, `[toolchain]` or
/// `[build]`, which have no effect unless it is the root of a build.
///
/// # Errors
/// Returns the [`WorkspaceError`] for the first of them it declares.
pub fn reject_root_only_tables(
    package: &cabin_core::Package,
    manifest_path: &Path,
) -> Result<(), WorkspaceError> {
    if !package.profiles.is_empty() {
        return Err(WorkspaceError::MemberDeclaresProfiles {
            package: package.name.as_str().to_owned(),
            path: manifest_path.to_path_buf(),
        });
    }
    if !package.toolchain.is_empty() {
        return Err(WorkspaceError::MemberDeclaresToolchain {
            package: package.name.as_str().to_owned(),
            path: manifest_path.to_path_buf(),
        });
    }
    if package.compiler_wrapper.is_some() {
        return Err(WorkspaceError::MemberDeclaresCompilerWrapper {
            package: package.name.as_str().to_owned(),
            path: manifest_path.to_path_buf(),
        });
    }
    Ok(())
}

/// `[profile.*]`, `[toolchain]`, `[build]`, and `[patch]`
/// tables are only honored on the entry-point manifest.  Member and
/// path-dep manifests that declare them surface a clear error
/// rather than being silently ignored, so a single workspace key
/// cannot mean different things in different members.  Of a registry
/// package only `[patch]` is refused, which no registry accepts either:
/// see [`refuses_root_tables`].
fn reject_member_manifest_overrides(
    package: &cabin_core::Package,
    manifest_path: &Path,
    root_manifest_path: &Path,
    registry: &RegistryLookup<'_>,
) -> Result<(), WorkspaceError> {
    let root = manifest_path == root_manifest_path;
    if refuses_root_tables(root, registry.is_registry(manifest_path)) {
        reject_root_only_tables(package, manifest_path)?;
    }
    if !root && !package.patches.is_empty() {
        return Err(WorkspaceError::MemberDeclaresPatches {
            package: package.name.as_str().to_owned(),
            path: manifest_path.to_path_buf(),
        });
    }
    Ok(())
}

/// Refuse a registry or patch manifest whose `[package]` name or
/// version differs from its pinned `(name, version)` entry: the
/// directory may hold a different package (a malicious or wrongly
/// extracted artifact).  `cabin-artifact` already validates extracted
/// archives against the pin; the loader repeats the check as the
/// user-visible reporter.
fn validate_registry_pin(
    package: &cabin_core::Package,
    manifest_path: &Path,
    registry: &RegistryLookup<'_>,
) -> Result<(), WorkspaceError> {
    let Some(expected) = registry.entries.get(manifest_path) else {
        return Ok(());
    };
    if expected.name.as_str() != package.name.as_str() {
        return Err(WorkspaceError::RegistryPackageNameMismatch {
            name: expected.name.as_str().to_owned(),
            actual_name: package.name.as_str().to_owned(),
            path: manifest_path.to_path_buf(),
        });
    }
    if &package.version != expected.version {
        return Err(WorkspaceError::RegistryPackageMismatch {
            name: expected.name.as_str().to_owned(),
            version: expected.version.to_string(),
            actual_name: package.name.as_str().to_owned(),
            actual_version: package.version.to_string(),
            path: manifest_path.to_path_buf(),
        });
    }
    Ok(())
}

/// Reject `{ workspace = true }` markers - `[package]` fields and
/// dependency sources alike - on manifests that were materialized
/// from a registry archive.  Their
/// fields and dependency requirements must be self-contained
/// literal values - resolving a marker against the *consuming*
/// workspace's `[workspace]` tables would silently let an external
/// package's compile standard or dependency source be chosen by the
/// consumer.  Publish-side normalization keeps legitimately
/// published archives marker-free, so this guard only fires on
/// hand-crafted inputs.
///
/// Patches are not registry-origin (see
/// [`RegistryLookup::is_registry`]): a patched working copy is
/// user-controlled, so it resolves markers like any other local
/// manifest.
fn reject_external_workspace_markers(
    package: &cabin_core::Package,
    manifest_path: &Path,
    registry: &RegistryLookup<'_>,
) -> Result<(), WorkspaceError> {
    if !registry.is_registry(manifest_path) {
        return Ok(());
    }
    if let Some(field) = package.workspace_marker_field() {
        return Err(WorkspaceError::ExternalPackageDeclaresWorkspaceField {
            package: package.name.as_str().to_owned(),
            field,
            path: manifest_path.to_path_buf(),
        });
    }
    if let Some(dep) = package
        .dependencies
        .iter()
        .find(|dep| matches!(dep.source, DependencySource::Workspace { .. }))
    {
        return Err(WorkspaceError::ExternalPackageDeclaresWorkspaceDependency {
            package: package.name.as_str().to_owned(),
            dep_name: dep.name.as_str().to_owned(),
            path: manifest_path.to_path_buf(),
        });
    }
    Ok(())
}

/// Loop-invariant inputs for [`resolve_dep_paths`]: the prepared
/// lookup maps and the active policies every per-package dependency
/// walk consults.
struct DepResolutionContext<'a> {
    registry: &'a RegistryLookup<'a>,
    policy: &'a RegistryPolicy<'a>,
    include_dev_for: &'a BTreeSet<String>,
}

/// Resolve one loaded package's dependency declarations into
/// [`DepPath`] entries, applying the kind-activation and registry
/// policies.  Platform conditions do not filter here: the lockfile
/// serves every platform, so a `[target.'cfg(...)'.<kind>]` path
/// dependency loads everywhere and its edge keeps the condition for
/// per-platform consumers.
fn resolve_dep_paths(
    ctx: &DepResolutionContext<'_>,
    package: &cabin_core::Package,
    manifest_path: &Path,
    manifest_dir: &Path,
) -> Result<Vec<DepPath>, WorkspaceError> {
    // Dev dependencies are declaration-only for ordinary
    // commands but become real graph edges when the loader is
    // told to "include dev for" this package - typically by
    // `cabin test` for the test-running packages.  The opt-in
    // never propagates: a transitive dep's own dev-deps stay
    // declaration-only.
    let dev_active_for_this_pkg = ctx.include_dev_for.contains(package.name.as_str());
    // A downloaded registry package is untrusted.  The publish step
    // rejects `path` dependencies (see cabin-package's `validate`),
    // so a legitimately published package only ever depends
    // on other packages by version.  Enforce the same invariant on the
    // consumer side: otherwise a malicious archive could ship a nested
    // `path` sub-package, which the loader would classify as a trusted
    // `PackageKind::Local` package and honor its compiler/linker flags -
    // build-time code execution one dependency hop away.
    //
    // Patches are not registry-origin: a patched fork that happens to
    // replace a registry entry is still user-controlled and may
    // legitimately declare path deps.
    let parent_is_registry = ctx.registry.is_registry(manifest_path);
    let mut dep_paths: Vec<DepPath> = Vec::with_capacity(package.dependencies.len());
    for dep in &package.dependencies {
        let kind_active = dep.kind.is_resolved_by_default()
            || (dev_active_for_this_pkg && dep.kind == DependencyKind::Dev);
        if !kind_active {
            continue;
        }
        if parent_is_registry {
            match &dep.source {
                DependencySource::Path(_) => {
                    return Err(WorkspaceError::RegistryPackageDeclaresPathDependency {
                        package: package.name.as_str().to_owned(),
                        dep_name: dep.name.as_str().to_owned(),
                        path: manifest_path.to_path_buf(),
                    });
                }
                DependencySource::Version(_) | DependencySource::Workspace { .. } => {}
            }
        }
        let Some(canonical) =
            resolve_dep_manifest_path(ctx, dep, package.name.as_str(), manifest_dir)?
        else {
            continue;
        };
        dep_paths.push(DepPath {
            name: dep.name.as_str().to_owned(),
            path: canonical,
            kind: dep.kind,
            condition: dep.condition.clone(),
            ignore_interface_standard: dep.ignore_interface_standard,
            targets: dep.targets.clone(),
        });
    }
    Ok(dep_paths)
}

/// Resolve one dependency declaration to the canonical manifest
/// path of its source package.  Returns `Ok(None)` for a versioned
/// dep the loader skips: no registry or patch source was
/// supplied, an optional dep resolution left out, or a missing entry
/// under a parent the policy does not treat as strict.
fn resolve_dep_manifest_path(
    ctx: &DepResolutionContext<'_>,
    dep: &cabin_core::Dependency,
    parent_name: &str,
    manifest_dir: &Path,
) -> Result<Option<PathBuf>, WorkspaceError> {
    let canonical = match &dep.source {
        DependencySource::Path(rel) => {
            let candidate = manifest_dir.join(rel).join("cabin.toml");
            if !candidate.is_file() {
                return Err(WorkspaceError::LocalDependencyManifestMissing {
                    dep_name: dep.name.as_str().to_owned(),
                    expected: candidate,
                });
            }
            canonicalize(&candidate)?
        }
        DependencySource::Version(_) => {
            // No registry or patch source: this load
            // materializes no versioned dependency.
            if ctx.registry.by_name.is_empty() {
                return Ok(None);
            }
            if let Some(path) = ctx.registry.by_name.get(dep.name.as_str()) {
                path.clone()
            } else if dep.optional {
                // Resolution leaves an optional dependency out exactly
                // when no feature enables it; the build's feature pass
                // refuses one it enables without an edge.
                return Ok(None);
            } else {
                // A missing entry is an error only when the parent is
                // one the caller flagged as strict (typically a member
                // of the selected closure): an unselected member may
                // declare versioned deps this command did not fetch.
                if !ctx.policy.requires_registry_for(parent_name) {
                    return Ok(None);
                }
                return Err(WorkspaceError::UnresolvedRegistryDependency {
                    dep_name: dep.name.as_str().to_owned(),
                    parent: parent_name.to_owned(),
                });
            }
        }
        DependencySource::Workspace { .. } => {
            unreachable!("the load loop has replaced or refused every `Workspace` source")
        }
    };
    Ok(Some(canonical))
}

/// Verify each dependency key matches the actual package name of
/// the manifest it resolved to.  We peek at the dep's manifest
/// before fully loading it.
///
/// The name comes from the loaded package, whose name no workspace
/// table changes, or from `parsed`.  Verus has no model of file I/O or
/// of maps keyed by paths.  This assumes that no manifest changes during
/// a load; `every_dependent_names_a_shared_dependency_right` covers both
/// places.
fn verify_dep_path_names(
    dep_paths: &[DepPath],
    registry: &RegistryLookup<'_>,
    loader: &Loader,
    parsed: &mut HashMap<PathBuf, ParsedManifest>,
) -> Result<(), WorkspaceError> {
    for DepPath {
        name: dep_name,
        path: dep_manifest_path,
        ..
    } in dep_paths
    {
        let package = if let Some(&index) = loader.manifest_index.get(dep_manifest_path) {
            Some(&loader.packages[index].package)
        } else {
            if !parsed.contains_key(dep_manifest_path) {
                let manifest = parse_manifest(dep_manifest_path)?;
                parsed.insert(dep_manifest_path.clone(), manifest);
            }
            parsed[dep_manifest_path].package.as_ref()
        };
        let actual = package.ok_or_else(|| {
            if registry.entries.contains_key(dep_manifest_path) {
                WorkspaceError::PackageSourceIsWorkspace {
                    path: dep_manifest_path.clone(),
                }
            } else {
                WorkspaceError::LocalDependencyIsWorkspace {
                    dep_name: dep_name.clone(),
                    path: dep_manifest_path.clone(),
                }
            }
        })?;
        if actual.name.as_str() != dep_name {
            return Err(WorkspaceError::DependencyNameMismatch {
                dep_name: dep_name.clone(),
                actual_name: actual.name.as_str().to_owned(),
                path: dep_manifest_path.clone(),
            });
        }
    }
    Ok(())
}

/// Detect duplicate package names *across* the loader's packages
/// (different filesystem paths, but the same `[package].name`).
fn reject_duplicate_package_names(packages: &[LoadedPackage]) -> Result<(), WorkspaceError> {
    let mut seen: HashMap<&str, &PathBuf> = HashMap::new();
    for pkg in packages {
        let name = pkg.package.name.as_str();
        if let Some(prev) = seen.insert(name, &pkg.manifest_path) {
            return Err(WorkspaceError::DuplicatePackageName {
                name: name.to_owned(),
                first: prev.clone(),
                second: pkg.manifest_path.clone(),
            });
        }
    }
    Ok(())
}

/// Resolve dep edges (path -> index in `loader.packages`) and
/// classify each package's [`PackageKind`].
fn link_workspace_packages(
    loader: &Loader,
    registry: &RegistryLookup<'_>,
) -> Vec<WorkspacePackage> {
    let mut packages: Vec<WorkspacePackage> = Vec::with_capacity(loader.packages.len());
    for pkg in &loader.packages {
        let mut deps = Vec::with_capacity(pkg.dep_paths.len());
        for dep in &pkg.dep_paths {
            let idx = *loader
                .manifest_index
                .get(&dep.path)
                .expect("dep manifest should have been loaded");
            deps.push(DependencyEdge {
                index: idx,
                kind: dep.kind,
                condition: dep.condition.clone(),
                ignore_interface_standard: dep.ignore_interface_standard,
                targets: dep.targets.clone(),
            });
        }
        let kind = if registry.is_registry(&pkg.manifest_path) {
            PackageKind::Registry
        } else {
            PackageKind::Local
        };
        packages.push(WorkspacePackage {
            package: pkg.package.clone(),
            manifest_path: pkg.manifest_path.clone(),
            manifest_dir: pkg.manifest_dir.clone(),
            inherits_from: pkg.inherits_from.clone(),
            deps,
            kind,
        });
    }
    packages
}

/// Apply the topological permutation: sort the packages list and
/// rewrite every dep index so it refers to the new, sorted
/// positions.  Returns the sorted list plus the new index of each
/// old one.
///
/// [`reorder`] is verified; rewriting the edges here is plain code.
fn apply_topo_order(
    packages: Vec<WorkspacePackage>,
) -> Result<(Vec<WorkspacePackage>, Vec<usize>), WorkspaceError> {
    let topo = topo_sort(&packages)?;
    let (mut sorted, new_position) =
        reorder(packages, &topo).expect("topo order visits each package exactly once");
    for pkg in &mut sorted {
        for edge in &mut pkg.deps {
            edge.index = new_position[edge.index];
        }
    }
    Ok((sorted, new_position))
}

/// The members that each `workspace.default-members` entry matches, in
/// the order of the entries and sorted within one, each once.  An entry
/// that matches none is an error.
///
/// Which directories a glob matches and which manifest a path leads to
/// rests on `read_dir`, `globset` and `canonicalize`, of which Verus has
/// no model; `default_member_globs_take_the_members_they_match` and
/// `a_default_member_can_have_a_linked_manifest` cover it.
fn resolve_default_members(
    entries: &[String],
    root_dir: &Path,
    manifest_index: &HashMap<PathBuf, usize>,
    new_position: &[usize],
    primary_packages: &[usize],
) -> Result<Vec<usize>, WorkspaceError> {
    let mut default_members: Vec<usize> = Vec::new();
    for entry in entries {
        let members: Vec<usize> = expand_pattern(root_dir, entry, "workspace.default-members")?
            .into_iter()
            // The manifest itself can be a link, and `members` follows it too.
            .filter_map(|dir| canonicalize(&dir.join("cabin.toml")).ok())
            .filter_map(|manifest| Some(new_position[*manifest_index.get(&manifest)?]))
            .filter(|package| primary_packages.contains(package))
            .collect();
        if members.is_empty() {
            return Err(WorkspaceError::DefaultMemberNotInMembers {
                member: entry.clone(),
            });
        }
        for member in members {
            if !default_members.contains(&member) {
                default_members.push(member);
            }
        }
    }
    Ok(default_members)
}

#[derive(Default)]
struct Loader {
    packages: Vec<LoadedPackage>,
    /// Map canonical manifest path -> index in `packages`.
    manifest_index: HashMap<PathBuf, usize>,
}

struct LoadedPackage {
    package: cabin_core::Package,
    manifest_path: PathBuf,
    manifest_dir: PathBuf,
    inherits_from: Option<PathBuf>,
    /// One entry per resolved dep edge: kinds resolved by default,
    /// plus `Dev` for packages in `include_dev_for`.
    dep_paths: Vec<DepPath>,
}

#[derive(Debug, Clone)]
struct DepPath {
    name: String,
    path: PathBuf,
    kind: cabin_core::DependencyKind,
    /// Condition under which this edge was declared.  `None`
    /// for unconditional edges.
    condition: Option<cabin_core::Condition>,
    /// The declaration's `ignore-interface-standard` opt-out,
    /// carried onto the graph edge for the standard-compatibility
    /// check.
    ignore_interface_standard: bool,
    targets: BTreeSet<cabin_core::TargetName>,
}

fn parse_manifest(path: &Path) -> Result<ParsedManifest, WorkspaceError> {
    cabin_manifest::load_manifest(path).map_err(|source| WorkspaceError::Manifest {
        path: path.to_path_buf(),
        source: Box::new(source),
    })
}

/// Canonicalize a manifest path and map any I/O failure onto the
/// crate's diagnostic error type.
///
/// Routes through [`cabin_fs::canonicalize`] so every manifest-path
/// identity - dedup, nested-workspace detection, member lookup - shares
/// the project's single Windows-safe canonical spelling (no `\\?\`
/// verbatim prefix, which MSVC's front-end cannot open).
pub(crate) fn canonicalize(path: &Path) -> Result<PathBuf, WorkspaceError> {
    cabin_fs::canonicalize(path).map_err(|source| classify_manifest_io(path, source))
}

/// Classify an I/O error from a load-time `canonicalize` call.
/// `NotFound` becomes the dedicated [`WorkspaceError::ManifestNotFound`]
/// variant so the diagnostic layer can emit a structured report with
/// help text.  Everything else maps to
/// [`WorkspaceError::ManifestUnreadable`] (permission denied, the
/// path is a directory, …).
fn classify_manifest_io(path: &Path, source: std::io::Error) -> WorkspaceError {
    match source.kind() {
        std::io::ErrorKind::NotFound => WorkspaceError::ManifestNotFound {
            path: path.to_path_buf(),
        },
        _ => WorkspaceError::ManifestUnreadable {
            path: path.to_path_buf(),
            source,
        },
    }
}
