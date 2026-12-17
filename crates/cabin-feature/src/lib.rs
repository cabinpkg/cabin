//! Cabin feature resolver.
//!
//! Given a [`PackageGraph`], a set of
//! selected root packages, and a [`RootFeatureRequest`], computes
//! the *additive* closure of:
//!
//! - which features are enabled on each reachable package;
//! - which optional dependencies are enabled on each reachable
//!   package;
//! - which features each dependency edge requests on the
//!   depended-on package (defaults requested by default, plus
//!   per-edge `features = [...]` requests, plus
//!   `<dep>/<feature>` requests from `[features]`).
//!
//! Resolution is deterministic (fixed iteration order, FIFO
//! fixed-point worklist) and never touches the network.  It only
//! operates on the typed package graph that `cabin-workspace`
//! already loaded.
//!
//! Feature entry syntax is validated generically by
//! `cabin-core`'s [`FeatureEntry::parse`]; characters and
//! separators outside the documented alphabet are rejected with
//! a uniform error.

#![allow(
    // `root_settings: Default::default()` in a test graph fixture.
    clippy::default_trait_access
)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use cabin_core::{
    DEFAULT_FEATURE_KEY, DependencyKind, DependencySource, FeatureEntry, InvalidFeatureEntryKind,
    PackageName, TargetPlatform,
};
use cabin_workspace::{PackageGraph, WorkspacePackage};
use thiserror::Error;

/// What the user (typically through CLI flags) is asking for on
/// each *selected root* package.  Non-root packages always inherit
/// requests through dependency edges, never directly from this
/// struct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootFeatureRequest {
    /// Whether the root packages' `default` feature should be
    /// enabled. `--no-default-features` flips this to `false`.
    pub include_defaults: bool,
    /// `--all-features`: enable every feature each root declares,
    /// in addition to `default` when `include_defaults` holds.
    pub all_features: bool,
    /// `--features` names, requested whatever `all_features` is.
    /// Each must be `default` or declared by every selected root.
    pub explicit_features: BTreeSet<String>,
}

impl Default for RootFeatureRequest {
    fn default() -> Self {
        Self {
            include_defaults: true,
            all_features: false,
            explicit_features: BTreeSet::new(),
        }
    }
}

impl From<&cabin_core::SelectionRequest> for RootFeatureRequest {
    /// Map a CLI [`cabin_core::SelectionRequest`] into a root feature
    /// request, flipping the `no_default_features` polarity into
    /// `include_defaults`.
    fn from(request: &cabin_core::SelectionRequest) -> Self {
        Self {
            include_defaults: !request.no_default_features,
            all_features: request.all_features,
            explicit_features: request.features.clone(),
        }
    }
}

/// Per-package feature resolution outcome.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedPackageFeatures {
    /// Features enabled on this package (always includes
    /// `default` when it was requested by some path).
    pub enabled_features: BTreeSet<String>,
    /// Names of optional dependencies declared on this package
    /// that are now enabled.
    pub enabled_optional_deps: BTreeSet<String>,
}

/// Whole-graph resolution result keyed by package index.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FeatureResolution {
    pub per_package: BTreeMap<usize, ResolvedPackageFeatures>,
    /// The packages actually included in resolution: the selected
    /// roots plus every package reached through active dependency
    /// edges (non-optional or feature-enabled, platform-matching,
    /// dev edges only where activated).  `per_package` is seeded
    /// for every graph index, so this - not its key set - is the
    /// exact reachable set; consumers that must not observe
    /// disabled optional path dependencies (the `links` uniqueness
    /// check) scope to it.
    pub included: BTreeSet<usize>,
    /// Active edges of included packages onto versioned dependencies
    /// the graph holds no package for (registry dependencies before
    /// resolution), keyed by dependency name, with the features they
    /// request: `default` for an edge that keeps default features,
    /// plus edge `features` and `<dep>/<feature>` requests.  Registry
    /// resolution unifies these with the index's own requests.
    pub versioned_requests: BTreeMap<PackageName, BTreeSet<String>>,
}

impl FeatureResolution {
    /// Lookup helper.  Returns an empty resolution for packages
    /// outside the resolution scope so callers can iterate any
    /// graph index uniformly.
    pub fn for_package(&self, idx: usize) -> std::borrow::Cow<'_, ResolvedPackageFeatures> {
        match self.per_package.get(&idx) {
            Some(r) => std::borrow::Cow::Borrowed(r),
            None => std::borrow::Cow::Owned(ResolvedPackageFeatures::default()),
        }
    }

    /// Whether the named optional dependency is enabled on the
    /// given package.  Returns `false` if the package is outside
    /// the resolution scope.
    pub fn is_optional_dep_enabled(&self, package: usize, dep_name: &str) -> bool {
        self.per_package
            .get(&package)
            .is_some_and(|r| r.enabled_optional_deps.contains(dep_name))
    }

    /// Enabled declarations, identified across graph reloads by package,
    /// kind and dependency. Pass the platform used to resolve this context.
    pub fn enabled_optional_edges(
        &self,
        graph: &PackageGraph,
        platform: Option<&TargetPlatform>,
    ) -> impl Iterator<Item = (PackageName, DependencyKind, PackageName)> {
        self.included.iter().flat_map(move |&idx| {
            let package = &graph.packages[idx].package;
            package
                .dependencies
                .iter()
                .filter(move |dep| {
                    dep.optional
                        && self.is_optional_dep_enabled(idx, dep.name.as_str())
                        && platform.is_none_or(|p| dep.matches_platform(p))
                })
                .map(|dep| (package.name.clone(), dep.kind, dep.name.clone()))
        })
    }
}

/// Errors resolving or checking package features.
#[derive(Debug, Error)]
pub enum FeatureResolverError {
    #[error("unknown feature {feature:?} for package {package:?}")]
    UnknownRootFeature { package: String, feature: String },

    #[error("unknown feature {feature:?} for package {package:?} (requested by {referrer})")]
    UnknownFeature {
        package: String,
        feature: String,
        referrer: FeatureRequestSource,
    },

    #[error(
        "feature {feature:?} in package {package:?} references unknown dependency {dependency:?}"
    )]
    UnknownDependency {
        package: String,
        feature: String,
        dependency: String,
    },

    #[error(
        "feature resolution enables {} dependency `{dependency}` of `{package}`, which dependency resolution did not select",
        .kind.as_str()
    )]
    UnselectedDependency {
        package: PackageName,
        kind: DependencyKind,
        dependency: PackageName,
    },

    #[error(
        "versioned dependency `{dependency}` cannot link to the local package without an active `[patch]` entry"
    )]
    UnpatchedLocalDependency { dependency: PackageName },

    #[error(
        "feature {feature:?} in package {package:?} enables dependency {dependency:?}, but {dependency:?} is not optional"
    )]
    DepIsNotOptional {
        package: String,
        feature: String,
        dependency: String,
    },

    #[error(
        "dependency {dependency:?} of package {package:?} requests feature {feature:?}, but {dependency:?} does not declare that feature"
    )]
    DepFeatureRequestUnknown {
        package: String,
        dependency: String,
        feature: String,
    },

    #[error(
        "invalid feature entry {entry:?} in feature {feature:?} of package {package:?}: {message}"
    )]
    InvalidFeatureEntry {
        package: String,
        feature: String,
        entry: String,
        message: &'static str,
    },
}

/// Where a feature request originated from.  Used in error
/// messages so the user can find the chain that asked for a
/// missing feature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeatureRequestSource {
    Root,
    LocalImplication { from_feature: String },
    DependencyEdge { from_package: String },
}

impl std::fmt::Display for FeatureRequestSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FeatureRequestSource::Root => f.write_str("root request"),
            FeatureRequestSource::LocalImplication { from_feature } => {
                write!(f, "feature {from_feature:?}")
            }
            FeatureRequestSource::DependencyEdge { from_package } => {
                write!(f, "dependency edge from package {from_package:?}")
            }
        }
    }
}

/// Resolve feature requests across the package graph.
///
/// `selected_roots` are the package indices that receive the
/// `request`.  Their reachable closure (over normal edges plus
/// enabled optional edges) is then walked iteratively until no
/// new features or optional dependencies become enabled.
///
/// `platform` filters target-conditional dependency declarations:
/// `[target.'cfg(...)'.<kind>]` entries whose condition does not
/// evaluate to `true` against it are not visible to the resolver, so
/// non-matching optional dependencies cannot be enabled, and
/// dependency feature requests against non-matching declarations do
/// not propagate.  `None` admits every declaration whatever its
/// condition: dependency resolution locks every platform's
/// dependencies.
///
/// `dev_active_for` names the packages whose `[dev-dependencies]`
/// are activated for this invocation (`cabin test` passes the
/// selected primary packages; ordinary commands pass an empty
/// set).  Dev declarations of listed packages participate in
/// resolution even before a registry edge is materialized, so a
/// feature entry referencing a versioned dev dep resolves instead
/// of erroring pre-fetch.  Activation never propagates: only the
/// listed packages' dev declarations participate.
///
/// # Errors
/// Returns [`FeatureResolverError::UnknownRootFeature`] when the
/// `request`'s `explicit_features` names a feature not declared by a
/// selected root (other than `default`).  While draining the worklist
/// it propagates the other [`FeatureResolverError`] variants raised
/// by feature and dependency-feature resolution:
/// [`FeatureResolverError::UnknownFeature`],
/// [`FeatureResolverError::UnknownDependency`],
/// [`FeatureResolverError::DepIsNotOptional`],
/// [`FeatureResolverError::DepFeatureRequestUnknown`], and
/// [`FeatureResolverError::InvalidFeatureEntry`].
#[tracing::instrument(level = "info", skip_all, fields(roots = selected_roots.len(), packages = graph.packages.len()))]
pub fn resolve_features(
    graph: &PackageGraph,
    selected_roots: &[usize],
    request: &RootFeatureRequest,
    platform: Option<&TargetPlatform>,
    dev_active_for: &BTreeSet<String>,
) -> Result<FeatureResolution, FeatureResolverError> {
    let mut state = ResolverState::new(graph, platform, dev_active_for);

    // Seed: every selected root is *included* and receives the
    // root request.  `IncludePackage` triggers expansion of its
    // non-optional package-dep edges (which carry `features` /
    // `default-features` requests), so this seed alone is enough
    // to set up the whole closure.
    for &root in selected_roots {
        state
            .work
            .push_back(WorkItem::IncludePackage { package: root });
        let pkg = &graph.packages[root];
        let package = &pkg.package;
        let declared = &package.features;

        if request.include_defaults {
            // Even when the package has no `default` group declared
            // we record `default` so consumers see a uniform shape.
            state.queue_feature(
                root,
                DEFAULT_FEATURE_KEY.to_owned(),
                FeatureRequestSource::Root,
            );
        }
        if request.all_features {
            for name in declared.features.keys() {
                state.queue_feature(root, name.clone(), FeatureRequestSource::Root);
            }
        }
        for name in &request.explicit_features {
            if !declared.features.contains_key(name) && name != DEFAULT_FEATURE_KEY {
                return Err(FeatureResolverError::UnknownRootFeature {
                    package: package.name.as_str().to_owned(),
                    feature: name.clone(),
                });
            }
            state.queue_feature(root, name.clone(), FeatureRequestSource::Root);
        }
    }

    state.drain(graph)?;

    Ok(state.finalize())
}

/// Feature resolution over patch-fork islands: roots the ordinary
/// selection never reaches, so no selected package carries a
/// feature request onto them.
///
/// The pass deliberately under-approximates by seeding the islands
/// with no request at all (defaults off, nothing explicit, dev
/// edges inactive).  Resolution is additive, so only mandatory
/// members - those included under *every* possible incoming edge
/// request - are `included`: the roots and what their non-optional
/// edges reach, including optional dependencies those edges' own
/// feature requests enable.  The real request
/// belongs to the dependents' edges (`features` /
/// `default-features`), which the callers' resolution layer does
/// not interpret for index edges - and assuming any particular
/// request (defaults, say) would include packages the real edges
/// disable.  Exact, edge-aware consumers must re-resolve over the
/// final graph once those edges are known.
///
/// # Errors
/// Propagates [`resolve_features`]'s worklist errors.  The empty
/// request cannot raise `UnknownRootFeature`, but the islands'
/// own feature tables still drain: a fork's manifest can carry
/// any of the other [`FeatureResolverError`] variants.
pub fn resolve_fork_island_features(
    graph: &PackageGraph,
    fork_roots: &[usize],
    platform: Option<&TargetPlatform>,
) -> Result<FeatureResolution, FeatureResolverError> {
    resolve_features(
        graph,
        fork_roots,
        &RootFeatureRequest {
            include_defaults: false,
            all_features: false,
            explicit_features: BTreeSet::new(),
        },
        platform,
        &BTreeSet::new(),
    )
}

/// Feature resolution for the build context: the packages that
/// `target`'s `[build-dependencies]` edges reach, unified among
/// themselves and never with the target context.
///
/// Each edge is seeded from a package `target` includes, with its
/// `cfg(...)` condition evaluated against `target_platform` - the
/// declaring unit's platform.  An optional one is seeded when
/// `target` enabled it, and a `<dep>/<feature>` entry of a feature
/// `target` enabled on the package requests `<feature>` here, on the
/// build-machine unit, as it does on the target-context unit of a
/// normal dependency of that name.  From there the pass follows
/// normal and build edges against `build_machine`, since every unit
/// it reaches runs on the build machine.  Dev edges never
/// participate.  `None` platforms admit every declaration, as in
/// [`resolve_features`].
///
/// # Errors
/// Returns [`FeatureResolverError::DepFeatureRequestUnknown`] when a
/// build edge requests a feature its dependency does not declare,
/// and propagates [`resolve_features`]'s worklist errors.
pub fn resolve_build_context_features(
    graph: &PackageGraph,
    target: &FeatureResolution,
    target_platform: Option<&TargetPlatform>,
    build_machine: Option<&TargetPlatform>,
) -> Result<FeatureResolution, FeatureResolverError> {
    let mut state = ResolverState::new(graph, build_machine, &BTreeSet::new());
    state.build_context = true;
    for &package in &target.included {
        let manifest = &graph.packages[package].package;
        let enabled = target.for_package(package);
        let requests: Vec<(String, String)> = enabled
            .enabled_features
            .iter()
            .filter_map(|feature| manifest.features.features.get(feature))
            .flatten()
            .filter_map(|entry| match FeatureEntry::parse(entry) {
                Ok(FeatureEntry::DepFeature { dep, feature }) => Some((dep, feature)),
                _ => None,
            })
            .collect();
        for declared in &manifest.dependencies {
            if declared.kind != DependencyKind::Build
                || target_platform.is_some_and(|platform| !declared.matches_platform(platform))
                || (declared.optional
                    && !enabled
                        .enabled_optional_deps
                        .contains(declared.name.as_str()))
            {
                continue;
            }
            let mut declared = declared.clone();
            declared.features.extend(
                requests
                    .iter()
                    .filter(|(dep, _)| dep == declared.name.as_str())
                    .map(|(_, feature)| feature.clone()),
            );
            state.expand_declared_edge(graph, package, &declared)?;
        }
    }
    state.drain(graph)?;
    Ok(state.finalize())
}

#[derive(Debug)]
struct ResolverState {
    per_package: BTreeMap<usize, ResolvedPackageFeatures>,
    /// Packages whose non-optional resolvable-kind edges have
    /// been expanded.  The same package never produces those
    /// requests twice, regardless of how many features get
    /// enabled on it.
    included: BTreeSet<usize>,
    /// Tracks dependency edges already expanded (per declared
    /// kind) so we do not re-emit `default-features` /
    /// `features = [...]` requests on every fixed-point
    /// iteration.
    edges_expanded: BTreeSet<(usize, usize, DependencyKind)>,
    versioned_requests: BTreeMap<PackageName, BTreeSet<String>>,
    work: VecDeque<WorkItem>,
    /// Evaluation context for `[target.'cfg(...)']` filtering;
    /// `None` admits every declaration.
    platform: Option<TargetPlatform>,
    /// Names of packages whose `[dev-dependencies]` are activated
    /// for this invocation.  Mirrors the workspace loader's
    /// `include_dev_for` policy.
    dev_active_for: BTreeSet<String>,
    /// Whether this pass resolves the build context, where build
    /// edges participate in place of dev edges.
    build_context: bool,
}

#[derive(Debug)]
enum WorkItem {
    /// Mark a package as included in resolution and expand its
    /// non-optional package-dep edges (queuing `default-features`
    /// and per-edge feature requests onto each target).
    IncludePackage {
        package: usize,
    },
    EnableFeature {
        package: usize,
        feature: String,
        source: FeatureRequestSource,
    },
    EnableOptionalDep {
        package: usize,
        dep_name: String,
    },
    DepFeatureRequest {
        from_package: usize,
        dep_name: String,
        feature: String,
    },
}

impl ResolverState {
    /// Whether a declared dependency participates in feature
    /// resolution: `Normal` always, `Dev` only when the owning
    /// package is in `dev_active_for`, `Build` only in the
    /// build-context pass.
    fn dep_participates(&self, pkg: &WorkspacePackage, declared: &cabin_core::Dependency) -> bool {
        match declared.kind {
            DependencyKind::Normal => true,
            DependencyKind::Dev => self.dev_active_for.contains(pkg.package.name.as_str()),
            DependencyKind::Build => self.build_context,
        }
    }

    fn on_platform(&self, declared: &cabin_core::Dependency) -> bool {
        self.platform
            .as_ref()
            .is_none_or(|platform| declared.matches_platform(platform))
    }

    fn new(
        graph: &PackageGraph,
        platform: Option<&TargetPlatform>,
        dev_active_for: &BTreeSet<String>,
    ) -> Self {
        let per_package: BTreeMap<usize, ResolvedPackageFeatures> = (0..graph.packages.len())
            .map(|i| (i, ResolvedPackageFeatures::default()))
            .collect();
        Self {
            per_package,
            included: BTreeSet::new(),
            edges_expanded: BTreeSet::new(),
            versioned_requests: BTreeMap::new(),
            work: VecDeque::new(),
            platform: platform.cloned(),
            dev_active_for: dev_active_for.clone(),
            build_context: false,
        }
    }

    fn queue_feature(&mut self, package: usize, feature: String, source: FeatureRequestSource) {
        self.work.push_back(WorkItem::EnableFeature {
            package,
            feature,
            source,
        });
    }

    fn pop(&mut self) -> Option<WorkItem> {
        self.work.pop_front()
    }

    fn apply_feature(
        &mut self,
        graph: &PackageGraph,
        package: usize,
        feature: &str,
        source: FeatureRequestSource,
    ) -> Result<(), FeatureResolverError> {
        let pkg = &graph.packages[package];
        let manifest = &pkg.package;
        let features = &manifest.features;

        // The reserved `default` key expands to the package's
        // declared default features.
        if feature == DEFAULT_FEATURE_KEY {
            for name in &features.default {
                self.queue_feature(
                    package,
                    name.clone(),
                    FeatureRequestSource::LocalImplication {
                        from_feature: DEFAULT_FEATURE_KEY.to_owned(),
                    },
                );
            }
            // Record so consumers can see that defaults flowed through.
            self.per_package
                .entry(package)
                .or_default()
                .enabled_features
                .insert(DEFAULT_FEATURE_KEY.to_owned());
            return Ok(());
        }

        if !features.features.contains_key(feature) {
            return Err(FeatureResolverError::UnknownFeature {
                package: manifest.name.as_str().to_owned(),
                feature: feature.to_owned(),
                referrer: source,
            });
        }
        let resolved = self.per_package.entry(package).or_default();
        if !resolved.enabled_features.insert(feature.to_owned()) {
            return Ok(());
        }

        let entries = features
            .features
            .get(feature)
            .expect("checked above")
            .clone();
        for raw in entries {
            let entry = FeatureEntry::parse(&raw)
                .map_err(|kind| map_invalid_entry(manifest.name.as_str(), feature, &raw, kind))?;
            match entry {
                FeatureEntry::Local(local) => {
                    self.queue_feature(
                        package,
                        local,
                        FeatureRequestSource::LocalImplication {
                            from_feature: feature.to_owned(),
                        },
                    );
                }
                FeatureEntry::OptionalDep(dep_name) => {
                    // When inactive on the evaluated platform, a
                    // `dep:foo` entry is a silent no-op.  When active,
                    // a declaration of the dep must be optional, on
                    // this platform or another: dependency resolution
                    // judges a registry package the same way, for
                    // every platform at once.
                    let named = self.named_deps(pkg, feature, &dep_name)?;
                    if named
                        .iter()
                        .any(|dep| dep.optional && self.on_platform(dep))
                    {
                        self.work
                            .push_back(WorkItem::EnableOptionalDep { package, dep_name });
                    } else if named.iter().any(|dep| self.on_platform(dep))
                        && !named.iter().any(|dep| dep.optional)
                    {
                        return Err(FeatureResolverError::DepIsNotOptional {
                            package: manifest.name.as_str().to_owned(),
                            feature: feature.to_owned(),
                            dependency: dep_name,
                        });
                    }
                }
                FeatureEntry::DepFeature {
                    dep,
                    feature: requested_feature,
                } => {
                    let mut named = self.named_deps(pkg, feature, &dep)?;
                    named.retain(|dep| self.on_platform(dep));
                    if named.iter().any(|dep| dep.optional) {
                        self.work.push_back(WorkItem::EnableOptionalDep {
                            package,
                            dep_name: dep.clone(),
                        });
                    }
                    // A build declaration has no edge outside the build
                    // context: `resolve_build_context_features` applies
                    // the request to it.
                    if named.iter().any(|dep| self.dep_participates(pkg, dep)) {
                        self.work.push_back(WorkItem::DepFeatureRequest {
                            from_package: package,
                            dep_name: dep,
                            feature: requested_feature,
                        });
                    }
                }
            }
        }
        Ok(())
    }

    fn apply_include_package(
        &mut self,
        graph: &PackageGraph,
        package: usize,
    ) -> Result<(), FeatureResolverError> {
        if !self.included.insert(package) {
            return Ok(());
        }
        let pkg = &graph.packages[package];
        // Expand every non-optional participating edge so the
        // target package receives the per-edge `default-features`
        // / `features = [...]` requests (and inherits its own
        // included status through the queued `IncludePackage`).
        for declared in &pkg.package.dependencies {
            if !self.dep_participates(pkg, declared) {
                continue;
            }
            if declared.optional {
                continue;
            }
            if !self.on_platform(declared) {
                continue;
            }
            self.expand_edge_for_dep(graph, package, declared.name.as_str())?;
        }
        Ok(())
    }

    fn apply_optional_dep(
        &mut self,
        graph: &PackageGraph,
        package: usize,
        dep_name: &str,
    ) -> Result<(), FeatureResolverError> {
        let resolved = self.per_package.entry(package).or_default();
        if !resolved.enabled_optional_deps.insert(dep_name.to_owned()) {
            return Ok(());
        }
        // `edges_expanded` skips any declaration of `dep_name`
        // already expanded, e.g. a non-optional one.
        self.expand_edge_for_dep(graph, package, dep_name)
    }

    fn apply_dep_feature_request(
        &mut self,
        graph: &PackageGraph,
        from_package: usize,
        dep_name: &str,
        feature: &str,
    ) -> Result<(), FeatureResolverError> {
        // An optional dep is already enabled here: `apply_feature`
        // queues `EnableOptionalDep` ahead of every request on one,
        // and the worklist drains FIFO.
        let pkg = &graph.packages[from_package];
        let dep_entry = pkg
            .package
            .dependencies
            .iter()
            .find(|dep| {
                dep.name.as_str() == dep_name
                    && self.dep_participates(pkg, dep)
                    && self.on_platform(dep)
            })
            .expect("queued only for an active declaration");
        let Some(edge) = pkg.deps.iter().find(|e| {
            graph.packages[e.index].package.name.as_str() == dep_name && e.kind == dep_entry.kind
        }) else {
            // A registry dependency not materialized yet: registry
            // resolution validates and applies the request.
            if matches!(dep_entry.source, DependencySource::Version(_)) {
                self.versioned_requests
                    .entry(dep_entry.name.clone())
                    .or_default()
                    .insert(feature.to_owned());
            }
            return Ok(());
        };
        let target_idx = edge.index;
        let target_pkg = &graph.packages[target_idx];
        if feature != DEFAULT_FEATURE_KEY
            && !target_pkg.package.features.features.contains_key(feature)
        {
            return Err(FeatureResolverError::DepFeatureRequestUnknown {
                package: pkg.package.name.as_str().to_owned(),
                dependency: dep_name.to_owned(),
                feature: feature.to_owned(),
            });
        }
        self.queue_feature(
            target_idx,
            feature.to_owned(),
            FeatureRequestSource::DependencyEdge {
                from_package: pkg.package.name.as_str().to_owned(),
            },
        );
        Ok(())
    }

    /// Once a dependency is *included* (non-optional, or newly
    /// enabled optional), expand each active declaration of it.  One
    /// name may also be declared optional under another kind; that
    /// declaration stays out until enabled.
    fn expand_edge_for_dep(
        &mut self,
        graph: &PackageGraph,
        from_package: usize,
        dep_name: &str,
    ) -> Result<(), FeatureResolverError> {
        let pkg = &graph.packages[from_package];
        let enabled = self
            .per_package
            .get(&from_package)
            .is_some_and(|r| r.enabled_optional_deps.contains(dep_name));
        for declared in &pkg.package.dependencies {
            if declared.name.as_str() == dep_name
                && self.dep_participates(pkg, declared)
                && self.on_platform(declared)
                && (!declared.optional || enabled)
            {
                self.expand_declared_edge(graph, from_package, declared)?;
            }
        }
        Ok(())
    }

    /// Drain the worklist to a fixed point.
    fn drain(&mut self, graph: &PackageGraph) -> Result<(), FeatureResolverError> {
        while let Some(work) = self.pop() {
            match work {
                WorkItem::IncludePackage { package } => {
                    self.apply_include_package(graph, package)?;
                }
                WorkItem::EnableFeature {
                    package,
                    feature,
                    source,
                } => self.apply_feature(graph, package, &feature, source)?,
                WorkItem::EnableOptionalDep { package, dep_name } => {
                    self.apply_optional_dep(graph, package, &dep_name)?;
                }
                WorkItem::DepFeatureRequest {
                    from_package,
                    dep_name,
                    feature,
                } => self.apply_dep_feature_request(graph, from_package, &dep_name, &feature)?,
            }
        }
        Ok(())
    }

    /// Include the package one declaration reaches and apply its
    /// `default-features` and `features = [...]` requests, idempotent
    /// via `edges_expanded`.  The requests are queued for this edge
    /// directly: a [`WorkItem::DepFeatureRequest`] looks its dependency
    /// up by name, which could pick another kind's declaration, and
    /// would evaluate a seeded build edge's condition against the build
    /// machine instead of the declaring unit's platform.
    fn expand_declared_edge(
        &mut self,
        graph: &PackageGraph,
        from_package: usize,
        declared: &cabin_core::Dependency,
    ) -> Result<(), FeatureResolverError> {
        let pkg = &graph.packages[from_package];
        let Some(edge) = pkg.deps.iter().find(|e| {
            e.kind == declared.kind && graph.packages[e.index].package.name == declared.name
        }) else {
            if matches!(declared.source, DependencySource::Version(_)) {
                let requests = self
                    .versioned_requests
                    .entry(declared.name.clone())
                    .or_default();
                if declared.default_features {
                    requests.insert(DEFAULT_FEATURE_KEY.to_owned());
                }
                requests.extend(declared.features.iter().cloned());
            }
            return Ok(());
        };
        if !self
            .edges_expanded
            .insert((from_package, edge.index, declared.kind))
        {
            return Ok(());
        }
        self.work.push_back(WorkItem::IncludePackage {
            package: edge.index,
        });
        let source = || FeatureRequestSource::DependencyEdge {
            from_package: pkg.package.name.as_str().to_owned(),
        };
        if declared.default_features {
            self.queue_feature(edge.index, DEFAULT_FEATURE_KEY.to_owned(), source());
        }
        let declared_features = &graph.packages[edge.index].package.features.features;
        for feature in &declared.features {
            if feature != DEFAULT_FEATURE_KEY && !declared_features.contains_key(feature) {
                return Err(FeatureResolverError::DepFeatureRequestUnknown {
                    package: pkg.package.name.as_str().to_owned(),
                    dependency: declared.name.as_str().to_owned(),
                    feature: feature.clone(),
                });
            }
            self.queue_feature(edge.index, feature.clone(), source());
        }
        Ok(())
    }

    /// The declarations of `dep_name` that a `[features]` entry of
    /// `pkg` names, whatever their platform: those of a participating
    /// kind, and build declarations, which
    /// [`resolve_build_context_features`] seeds from this pass's
    /// result.  Where a `cfg(...)` the evaluated platform fails gates
    /// every one (never without a platform), the entry is a no-op for
    /// this evaluation.
    ///
    /// `Err(UnknownDependency)` when no such declaration names
    /// `dep_name`.
    fn named_deps<'a>(
        &self,
        pkg: &'a WorkspacePackage,
        referring_feature: &str,
        dep_name: &str,
    ) -> Result<Vec<&'a cabin_core::Dependency>, FeatureResolverError> {
        let declared: Vec<_> = pkg
            .package
            .dependencies
            .iter()
            .filter(|dep| {
                dep.name.as_str() == dep_name
                    && (dep.kind == DependencyKind::Build || self.dep_participates(pkg, dep))
            })
            .collect();
        if declared.is_empty() {
            return Err(FeatureResolverError::UnknownDependency {
                package: pkg.package.name.as_str().to_owned(),
                feature: referring_feature.to_owned(),
                dependency: dep_name.to_owned(),
            });
        }
        Ok(declared)
    }

    fn finalize(self) -> FeatureResolution {
        FeatureResolution {
            per_package: self.per_package,
            included: self.included,
            versioned_requests: self.versioned_requests,
        }
    }
}

fn map_invalid_entry(
    package: &str,
    feature: &str,
    raw: &str,
    kind: InvalidFeatureEntryKind,
) -> FeatureResolverError {
    FeatureResolverError::InvalidFeatureEntry {
        package: package.to_owned(),
        feature: feature.to_owned(),
        entry: raw.to_owned(),
        message: kind.message(),
    }
}

#[cfg(test)]
mod tests;
