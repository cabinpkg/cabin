use std::collections::{BTreeMap, BTreeSet};

use cabin_core::{DEFAULT_FEATURE_KEY, DependencyKind, FeatureEntry, PackageName, SourceLanguage};
use cabin_index::{IndexPackageDependency, PackageIndex, VersionMetadata};
use pubgrub::SelectedDependencies;
use semver::Version;
use vstd::prelude::*;

use crate::input::ResolveInput;
use crate::provider::{Node, version_metadata};

/// Resolution result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolveOutput {
    /// Resolved packages, including the root, sorted with the root first
    /// and the rest (index and local) alphabetical by name.
    pub packages: Vec<ResolvedPackage>,
    /// Standard-compatibility notes of an
    /// [`IncompatibleStandards::Fallback`](cabin_core::IncompatibleStandards::Fallback)
    /// resolution, at most one per index package; see [`HeldBack`] for
    /// the three shapes.  Empty under `Allow`; ordinary semver
    /// hold-backs are never reported.  Sorted by package name.
    pub held_back: Vec<HeldBack>,
}

impl ResolveOutput {
    /// Declarations selected below the root, including local packages
    /// reached through the index. Use the input and index of this solve.
    #[must_use]
    pub fn selected_edges(
        &self,
        input: &ResolveInput,
        index: &PackageIndex,
    ) -> BTreeSet<(PackageName, DependencyKind, PackageName)> {
        let mut edges = BTreeSet::new();
        for pkg in &self.packages {
            if pkg.source == ResolvedSource::Root {
                continue;
            }
            let Some(meta) = version_metadata(input, index, &pkg.name, &pkg.version) else {
                continue;
            };
            let active = active_dependency(meta, &pkg.features);
            for (kind, dependencies) in [
                (DependencyKind::Normal, &meta.dependencies),
                (DependencyKind::Build, &meta.build_dependencies),
            ] {
                for (name, dep) in dependencies {
                    if active(name, dep) {
                        edges.insert((pkg.name.clone(), kind, name.clone()));
                    }
                }
            }
        }
        edges
    }
}

/// Check the graph inputs of one registry manifest against the same
/// index, with the same pinned revisions, that produced the resolution.
/// Pass the manifest's full normal and build tables, before activating
/// features or evaluating conditions for either build.
///
/// # Errors
/// [`crate::ResolveError::RegistryManifestMismatch`] if the selected
/// revision's graph inputs are missing or differ in either direction.
pub fn validate_registry_manifest(
    index: &PackageIndex,
    package: &cabin_core::Package,
    manifest: &VersionMetadata,
) -> Result<(), crate::ResolveError> {
    // Verus cannot check BTreeMap equality over semver requirements
    // and recursive conditions. These typed comparisons must preserve
    // names, requirements, conditions and every feature setting.
    // The CLI tests alter one declaration or feature table at a time.
    let agreement = index
        .package(&package.name)
        .and_then(|entry| entry.versions.get(&package.version))
        .map(|selected| Agreement {
            normal: selected.dependencies == manifest.dependencies,
            build: selected.build_dependencies == manifest.build_dependencies,
            features: selected.features == manifest.features,
        });
    if let Some(section) = mismatch(agreement) {
        return Err(crate::ResolveError::RegistryManifestMismatch {
            name: package.name.clone(),
            version: package.version.clone(),
            section,
        });
    }
    Ok(())
}

verus! {

#[derive(Clone, Copy)]
struct Agreement {
    normal: bool,
    build: bool,
    features: bool,
}

fn mismatch(tables: Option<Agreement>) -> (section: Option<&'static str>)
    ensures
        section.is_none() == (tables matches Some(t) && t.normal && t.build && t.features),
        section == match tables {
            None => Some("package version"),
            Some(t) => if !t.normal { Some("dependencies") }
                else if !t.build { Some("build-dependencies") }
                else if !t.features { Some("features") }
                else { None },
        },
{
    match tables {
        None => Some("package version"),
        Some(Agreement { normal: false, .. }) => Some("dependencies"),
        Some(Agreement { build: false, .. }) => Some("build-dependencies"),
        Some(Agreement { features: false, .. }) => Some("features"),
        Some(_) => None,
    }
}

} // verus!

/// A standard-compatibility note about a resolved package.  Three
/// shapes, distinguished by `newest` and `blocked_by`:
/// - a newer version was passed over because it is **incompatible**
///   (`newest` = `Some`, `blocked_by` non-empty);
/// - a newer version was passed over only because it is **undeclared**
///   and preference ranks a declared-compatible version above it
///   (`newest` = `Some`, `blocked_by` empty);
/// - the selected version is **itself incompatible** because nothing in
///   range satisfies the consumer (`newest` = `None`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldBack {
    pub name: PackageName,
    /// The version preference mode selected.
    pub selected: Version,
    /// The newer in-range version passed over, or `None` when the
    /// selected version is the newest and is itself incompatible.
    pub newest: Option<Version>,
    /// The blocking interface requirement(s), in a fixed C-before-C++
    /// order for deterministic output - of `newest` when it is
    /// incompatible, of `selected` when `newest` is `None`, and empty when
    /// the newer version was passed over only for being undeclared.
    pub blocked_by: Vec<BlockedRequirement>,
}

impl HeldBack {
    /// The update-facing one-line message, e.g.
    /// `foo v1.4.0 (available: v2.3.0, requires interface c++20 or
    /// newer)`; `foo v1.4.0 (available: v2.3.0, preferred as
    /// declared-compatible over the undeclared newer version)`; or
    /// `foo v2.0.0 (requires interface c++20 or newer; no compatible
    /// version in range)` when the selected version is itself
    /// incompatible.
    #[must_use]
    pub fn message(&self) -> String {
        let clauses = self
            .blocked_by
            .iter()
            .map(BlockedRequirement::clause)
            .collect::<Vec<_>>()
            .join("; ");
        match (&self.newest, self.blocked_by.is_empty()) {
            (Some(newest), false) => format!(
                "{} v{} (available: v{newest}, {clauses})",
                self.name.as_str(),
                self.selected,
            ),
            (Some(newest), true) => format!(
                "{} v{} (available: v{newest}, preferred as declared-compatible over the undeclared newer version)",
                self.name.as_str(),
                self.selected,
            ),
            (None, _) => format!(
                "{} v{} ({clauses}; no compatible version in range)",
                self.name.as_str(),
                self.selected,
            ),
        }
    }
}

/// One interface requirement of a held-back version that the
/// workspace consumer fails to satisfy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockedRequirement {
    /// The consumer language whose requirement is unmet.
    pub language: SourceLanguage,
    /// The accepted consumer range, rendered (`c++20 or newer`,
    /// `c++11..c++17`), or `None` when the version accepts no
    /// consumer of the language at all - a declared `"none"`, the
    /// strict cross-language default, or an empty intersection of
    /// its rows' ranges.
    pub accepted: Option<String>,
}

impl BlockedRequirement {
    /// The requirement clause used inside [`HeldBack::message`].
    #[must_use]
    fn clause(&self) -> String {
        match &self.accepted {
            Some(range) => format!("requires interface {range}"),
            None => format!("not consumable from {}", self.language_str()),
        }
    }

    fn language_str(&self) -> &'static str {
        match self.language {
            SourceLanguage::C => "c",
            SourceLanguage::Cxx => "c++",
        }
    }
}

/// One package selected by the resolver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPackage {
    pub name: PackageName,
    pub version: semver::Version,
    pub source: ResolvedSource,
    /// Features enabled on this package, `default` expanded to the
    /// features it lists.
    pub features: BTreeSet<String>,
    /// Names of this package's active dependency edges under
    /// `features`: every non-optional dependency, whatever its
    /// `cfg(...)` condition, plus the optional ones an enabled feature
    /// turns on.  For the root,
    /// every root dependency and feature-request name.
    pub dependencies: BTreeSet<PackageName>,
}

/// Where a [`ResolvedPackage`] came from.
///
/// Deliberately not serde-serializable: every output path renders it
/// through [`ResolvedSource::as_str`], which owns the stable `"root"` /
/// `"index"` / `"local"` spellings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[vstd::prelude::verus_verify]
pub enum ResolvedSource {
    /// The root package being resolved for.
    Root,
    /// Selected from the package index.
    Index,
    /// Supplied by the workspace
    /// ([`ResolveInput::local_packages`]).
    Local,
}

impl ResolvedSource {
    /// Only index results supply registry metadata and replace pins.
    #[vstd::prelude::verus_spec(result => ensures result == (self is Index))]
    pub fn is_index(self) -> bool {
        matches!(self, Self::Index)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ResolvedSource::Root => "root",
            ResolvedSource::Index => "index",
            ResolvedSource::Local => "local",
        }
    }
}

/// Assemble the public [`ResolveOutput`] from `PubGrub`'s
/// [`SelectedDependencies`] map.
///
/// Package nodes become [`ResolvedPackage`]s and feature nodes fold
/// into their package's `features`.  The output keeps the root first
/// and sorts the rest by name.  `PubGrub` types stay confined to this
/// boundary - callers see only Cabin-owned [`ResolvedPackage`] values.
pub(crate) fn selected_dependencies_to_output(
    input: &ResolveInput,
    index: &PackageIndex,
    solution: SelectedDependencies<Node, Version>,
) -> ResolveOutput {
    let mut selected: BTreeMap<PackageName, Version> = BTreeMap::new();
    let mut features: BTreeMap<PackageName, BTreeSet<String>> = BTreeMap::new();
    for (node, version) in solution {
        match node {
            Node::Root(_) => {}
            Node::Package(name) => {
                selected.insert(name, version);
            }
            Node::Feature(name, feature) => {
                if feature != DEFAULT_FEATURE_KEY {
                    features.entry(name).or_default().insert(feature);
                }
            }
        }
    }

    let mut packages = Vec::with_capacity(selected.len() + 1);
    packages.push(ResolvedPackage {
        name: input.root_name.clone(),
        version: input.root_version.clone(),
        source: ResolvedSource::Root,
        features: BTreeSet::new(),
        dependencies: input
            .root_dependencies
            .keys()
            .chain(input.root_features.keys())
            .cloned()
            .collect(),
    });
    for (name, version) in selected {
        let features = features.remove(&name).unwrap_or_default();
        let dependencies = version_metadata(input, index, &name, &version).map_or_default(|meta| {
            meta.resolved_dependencies(active_dependency(meta, &features))
                .into_keys()
                .cloned()
                .collect()
        });
        let source = if input.local_packages.contains_key(&name) {
            ResolvedSource::Local
        } else {
            ResolvedSource::Index
        };
        packages.push(ResolvedPackage {
            name,
            version,
            source,
            features,
            dependencies,
        });
    }
    ResolveOutput {
        packages,
        held_back: Vec::new(),
    }
}

/// Whether a declaration of `meta` is active once `features` are
/// enabled: the test the provider applied to it.
pub(crate) fn active_dependency(
    meta: &VersionMetadata,
    features: &BTreeSet<String>,
) -> impl Fn(&PackageName, &IndexPackageDependency) -> bool {
    let enabled: BTreeSet<String> = features
        .iter()
        .filter_map(|feature| meta.features.features.get(feature))
        .flatten()
        .filter_map(|raw| match FeatureEntry::parse(raw) {
            Ok(FeatureEntry::OptionalDep(dep) | FeatureEntry::DepFeature { dep, .. }) => Some(dep),
            _ => None,
        })
        .collect();
    move |name, dep| !dep.optional || enabled.contains(name.as_str())
}
