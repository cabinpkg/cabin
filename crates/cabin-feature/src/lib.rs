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
//! fixed-point worklist, `closure`) and never touches the network.  It only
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

#[vstd::prelude::verus_verify]
mod closure;
mod pins;

pub use pins::allows_workspace_opt_in;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use cabin_core::{
    DEFAULT_FEATURE_KEY, DependencyKind, DependencySource, FeatureEntry, InvalidFeatureEntryKind,
    PackageName, TargetPlatform,
};
use cabin_workspace::PackageGraph;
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
}

impl std::fmt::Display for FeatureRequestSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FeatureRequestSource::Root => f.write_str("root request"),
            FeatureRequestSource::LocalImplication { from_feature } => {
                write!(f, "feature {from_feature:?}")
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
    let facts = FactTable::new(graph);
    let resolver = facts.resolver(platform, dev_active_for, false);
    resolve_roots(&resolver, selected_roots, request)
}

fn resolve_roots(
    resolver: &Resolver<'_>,
    selected_roots: &[usize],
    request: &RootFeatureRequest,
) -> Result<FeatureResolution, FeatureResolverError> {
    let graph = resolver.graph;
    // Seed: every selected root is *included* and receives the
    // root request.  Being included expands its non-optional
    // package-dep edges (which carry `features` /
    // `default-features` requests), so this seed alone is enough
    // to set up the whole closure.
    let mut seeds = Vec::new();
    for &root in selected_roots {
        seeds.push(Ok(resolver.number(Fact::Included { package: root })));
        let package = &graph.packages[root].package;
        let declared = &package.features.features;
        let mut enable =
            |name: &str| seeds.push(resolver.feature(root, name, FeatureRequestSource::Root));

        if request.include_defaults {
            // Even when the package has no `default` group declared
            // we record `default` so consumers see a uniform shape.
            enable(DEFAULT_FEATURE_KEY);
        }
        if request.all_features {
            for name in declared.keys() {
                enable(name);
            }
        }
        for name in &request.explicit_features {
            if !declared.contains_key(name) && name != DEFAULT_FEATURE_KEY {
                return Err(FeatureResolverError::UnknownRootFeature {
                    package: package.name.as_str().to_owned(),
                    feature: name.clone(),
                });
            }
            enable(name);
        }
    }
    resolver.resolve(seeds, BTreeMap::new())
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
    resolve_build(
        &FactTable::new(graph),
        target,
        target_platform,
        build_machine,
    )
}

fn resolve_build(
    facts: &FactTable<'_>,
    target: &FeatureResolution,
    target_platform: Option<&TargetPlatform>,
    build_machine: Option<&TargetPlatform>,
) -> Result<FeatureResolution, FeatureResolverError> {
    let graph = facts.graph;
    let no_dev = BTreeSet::new();
    let resolver = facts.resolver(build_machine, &no_dev, true);
    let mut seeds = Vec::new();
    let mut versioned_requests = BTreeMap::new();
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
            resolver.expand_edge(package, &declared, &mut seeds, &mut versioned_requests)?;
        }
    }
    resolver.resolve(seeds, versioned_requests)
}

/// One thing a resolution can derive.  What follows from it depends on
/// nothing else the resolution derived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Fact<'a> {
    Included {
        package: usize,
    },
    Feature {
        package: usize,
        feature: &'a str,
    },
    OptionalDep {
        package: usize,
        dep_name: &'a str,
    },
    /// The request of a `<dep>/<feature>` entry of an enabled feature.
    DepFeature {
        package: usize,
        entry: &'a str,
    },
}

type Steps = Vec<closure::Step<FeatureResolverError>>;
type VersionedRequests = BTreeMap<PackageName, BTreeSet<String>>;

struct Resolver<'a> {
    graph: &'a PackageGraph,
    /// Evaluation context for `[target.'cfg(...)']` filtering;
    /// `None` admits every declaration.
    platform: Option<&'a TargetPlatform>,
    /// Names of packages whose `[dev-dependencies]` are activated
    /// for this invocation.  Mirrors the workspace loader's
    /// `include_dev_for` policy.
    dev_active_for: &'a BTreeSet<String>,
    /// Whether this pass resolves the build context, where build
    /// edges participate in place of dev edges.
    build_context: bool,
    /// Restore dev edges between already loaded packages during the
    /// pin probe. The indices name the active dev primaries.
    pin_probe: Option<(&'a cabin_workspace::selection::PinSources<'a>, &'a [usize])>,
    facts: &'a [Fact<'a>],
}

/// Changing the root request, dev primaries or build context does not
/// change the facts the graph can supply. Keep their numbering together
/// with the graph so a pin probe can reuse it for every activation.
struct FactTable<'a> {
    graph: &'a PackageGraph,
    /// Every fact the graph's packages can give, sorted: a fact's
    /// number is its position.
    facts: Vec<Fact<'a>>,
}

impl<'a> FactTable<'a> {
    fn new(graph: &'a PackageGraph) -> Self {
        let mut facts = BTreeSet::new();
        for (package, pkg) in graph.packages.iter().enumerate() {
            let feature = DEFAULT_FEATURE_KEY;
            facts.insert(Fact::Included { package });
            facts.insert(Fact::Feature { package, feature });
            for (feature, entries) in &pkg.package.features.features {
                facts.insert(Fact::Feature { package, feature });
                facts.extend(
                    entries
                        .iter()
                        .map(|entry| Fact::DepFeature { package, entry }),
                );
            }
            for declared in pkg.package.dependencies.iter().filter(|dep| dep.optional) {
                let dep_name = declared.name.as_str();
                facts.insert(Fact::OptionalDep { package, dep_name });
            }
        }
        Self {
            graph,
            facts: facts.into_iter().collect(),
        }
    }

    fn resolver<'b>(
        &'b self,
        platform: Option<&'b TargetPlatform>,
        dev_active_for: &'b BTreeSet<String>,
        build_context: bool,
    ) -> Resolver<'b> {
        Resolver {
            graph: self.graph,
            platform,
            dev_active_for,
            build_context,
            pin_probe: None,
            facts: &self.facts,
        }
    }
}

impl<'a> Resolver<'a> {
    fn number(&self, fact: Fact<'_>) -> usize {
        self.facts
            .binary_search(&fact)
            .expect("the graph's packages give the fact")
    }

    /// Enable `feature`, or fail on an undeclared one when its turn
    /// comes.
    fn feature(
        &self,
        package: usize,
        feature: &str,
        source: FeatureRequestSource,
    ) -> closure::Step<FeatureResolverError> {
        self.facts
            .binary_search(&Fact::Feature { package, feature })
            .map_err(|_| FeatureResolverError::UnknownFeature {
                package: self.name(package).to_owned(),
                feature: feature.to_owned(),
                referrer: source,
            })
    }

    fn name(&self, package: usize) -> &'a str {
        self.graph.packages[package].package.name.as_str()
    }

    /// Whether a declared dependency participates in feature
    /// resolution: `Normal` always, `Dev` only when the owning
    /// package is in `dev_active_for`, `Build` only in the
    /// build-context pass.
    fn dep_participates(&self, package: usize, declared: &cabin_core::Dependency) -> bool {
        match declared.kind {
            DependencyKind::Normal => true,
            DependencyKind::Dev => self.dev_active_for.contains(self.name(package)),
            DependencyKind::Build => self.build_context,
        }
    }

    fn on_platform(&self, declared: &cabin_core::Dependency) -> bool {
        self.platform
            .is_none_or(|platform| declared.matches_platform(platform))
    }

    /// Derive everything `seeds` lead to.  `versioned_requests` holds
    /// what the seeds themselves request of registry dependencies.
    fn resolve(
        &self,
        seeds: Steps,
        versioned_requests: VersionedRequests,
    ) -> Result<FeatureResolution, FeatureResolverError> {
        let versioned_requests = RefCell::new(versioned_requests);
        let follow =
            |number: usize| self.follow(self.facts[number], &mut versioned_requests.borrow_mut());
        let held = closure::closure(self.facts.len(), seeds, follow)
            .expect("every step names a numbered fact")?;

        let packages = 0..self.graph.packages.len();
        let mut resolution = FeatureResolution {
            per_package: packages
                .map(|p| (p, ResolvedPackageFeatures::default()))
                .collect(),
            included: BTreeSet::new(),
            versioned_requests: versioned_requests.into_inner(),
        };
        let facts = self.facts.iter().zip(held);
        for (&fact, _) in facts.filter(|&(_, held)| held) {
            let (package, feature, dep_name) = match fact {
                Fact::Included { package } => {
                    resolution.included.insert(package);
                    continue;
                }
                Fact::Feature { package, feature } => (package, Some(feature), None),
                Fact::OptionalDep { package, dep_name } => (package, None, Some(dep_name)),
                Fact::DepFeature { .. } => continue,
            };
            let resolved = resolution.per_package.entry(package).or_default();
            resolved.enabled_features.extend(feature.map(str::to_owned));
            resolved
                .enabled_optional_deps
                .extend(dep_name.map(str::to_owned));
        }
        Ok(resolution)
    }

    /// What `fact` leads to, and into `versioned` what it requests of
    /// registry dependencies the graph holds no package for.
    fn follow(
        &self,
        fact: Fact<'a>,
        versioned: &mut VersionedRequests,
    ) -> Result<Steps, FeatureResolverError> {
        let mut steps = Vec::new();
        match fact {
            // Every non-optional participating edge, so the target
            // package receives the per-edge `default-features` /
            // `features = [...]` requests and is included itself.
            Fact::Included { package } => {
                for declared in &self.graph.packages[package].package.dependencies {
                    if self.dep_participates(package, declared)
                        && !declared.optional
                        && self.on_platform(declared)
                    {
                        let name = declared.name.as_str();
                        self.expand_name(package, name, false, &mut steps, versioned)?;
                    }
                }
            }
            Fact::OptionalDep { package, dep_name } => {
                self.expand_name(package, dep_name, true, &mut steps, versioned)?;
            }
            Fact::Feature { package, feature } => {
                self.follow_feature(package, feature, &mut steps)?;
            }
            Fact::DepFeature { package, entry } => {
                self.follow_dep_feature(package, entry, &mut steps, versioned)?;
            }
        }
        Ok(steps)
    }

    fn follow_feature(
        &self,
        package: usize,
        feature: &'a str,
        steps: &mut Steps,
    ) -> Result<(), FeatureResolverError> {
        let implied = || FeatureRequestSource::LocalImplication {
            from_feature: feature.to_owned(),
        };
        let features = &self.graph.packages[package].package.features;

        // The reserved `default` key expands to the package's
        // declared default features.
        if feature == DEFAULT_FEATURE_KEY {
            steps.extend(
                (features.default.iter()).map(|name| self.feature(package, name, implied())),
            );
            return Ok(());
        }

        for raw in &features.features[feature] {
            let entry = FeatureEntry::parse(raw)
                .map_err(|kind| map_invalid_entry(self.name(package), feature, raw, kind))?;
            match entry {
                FeatureEntry::Local(local) => steps.push(self.feature(package, &local, implied())),
                FeatureEntry::OptionalDep(dep_name) => {
                    // When inactive on the evaluated platform, a
                    // `dep:foo` entry is a silent no-op.  When active,
                    // a declaration of the dep must be optional, on
                    // this platform or another: dependency resolution
                    // judges a registry package the same way, for
                    // every platform at once.
                    let named = self.named_deps(package, feature, &dep_name)?;
                    if named
                        .iter()
                        .any(|dep| dep.optional && self.on_platform(dep))
                    {
                        let dep_name = &dep_name;
                        steps.push(Ok(self.number(Fact::OptionalDep { package, dep_name })));
                    } else if named.iter().any(|dep| self.on_platform(dep))
                        && !named.iter().any(|dep| dep.optional)
                    {
                        return Err(FeatureResolverError::DepIsNotOptional {
                            package: self.name(package).to_owned(),
                            feature: feature.to_owned(),
                            dependency: dep_name,
                        });
                    }
                }
                FeatureEntry::DepFeature { dep, .. } => {
                    let mut named = self.named_deps(package, feature, &dep)?;
                    named.retain(|dep| self.on_platform(dep));
                    if named.iter().any(|dep| dep.optional) {
                        let dep_name = &dep;
                        steps.push(Ok(self.number(Fact::OptionalDep { package, dep_name })));
                    }
                    // A build declaration has no edge outside the build
                    // context: `resolve_build_context_features` applies
                    // the request to it.
                    if named.iter().any(|dep| self.dep_participates(package, dep)) {
                        let entry = raw;
                        steps.push(Ok(self.number(Fact::DepFeature { package, entry })));
                    }
                }
            }
        }
        Ok(())
    }

    fn follow_dep_feature(
        &self,
        from_package: usize,
        entry: &str,
        steps: &mut Steps,
        versioned: &mut VersionedRequests,
    ) -> Result<(), FeatureResolverError> {
        let Ok(FeatureEntry::DepFeature { dep, feature }) = FeatureEntry::parse(entry) else {
            unreachable!("only a `<dep>/<feature>` entry leads here");
        };
        let pkg = &self.graph.packages[from_package];
        let declared = (pkg.package.dependencies.iter())
            .find(|declared| {
                declared.name.as_str() == dep
                    && self.dep_participates(from_package, declared)
                    && self.on_platform(declared)
            })
            .expect("the entry names an active declaration");
        let Some(target) = self.target(from_package, declared) else {
            // A registry dependency not materialized yet: registry
            // resolution validates and applies the request.
            if matches!(declared.source, DependencySource::Version(_)) {
                let requests = versioned.entry(declared.name.clone()).or_default();
                requests.insert(feature);
            }
            return Ok(());
        };
        steps.push(Ok(self.requested(
            from_package,
            declared,
            target,
            &feature,
        )?));
        Ok(())
    }

    /// The graph's package behind a declaration, when it holds one.
    fn target(&self, from_package: usize, declared: &cabin_core::Dependency) -> Option<usize> {
        let mut deps = self.graph.packages[from_package].deps.iter();
        let edge = deps
            .find(|edge| {
                edge.kind == declared.kind
                    && self.graph.packages[edge.index].package.name == declared.name
            })
            .map(|edge| edge.index);
        let Some((sources, dev)) = self.pin_probe else {
            return edge;
        };
        pins::chosen_target(
            edge,
            declared,
            sources.is_patched(&declared.name),
            sources.local_index(&declared.name, dev),
        )
    }

    /// `feature`, as an edge requests it of the package `target`.
    fn requested(
        &self,
        from_package: usize,
        declared: &cabin_core::Dependency,
        target: usize,
        feature: &str,
    ) -> Result<usize, FeatureResolverError> {
        let package = target;
        self.facts
            .binary_search(&Fact::Feature { package, feature })
            .map_err(|_| FeatureResolverError::DepFeatureRequestUnknown {
                package: self.name(from_package).to_owned(),
                dependency: declared.name.as_str().to_owned(),
                feature: feature.to_owned(),
            })
    }

    /// Expand each active declaration of a dependency, an optional one
    /// only when `enabled`.  One name may also be declared optional
    /// under another kind; that declaration stays out until enabled.
    fn expand_name(
        &self,
        from_package: usize,
        dep_name: &str,
        enabled: bool,
        steps: &mut Steps,
        versioned: &mut VersionedRequests,
    ) -> Result<(), FeatureResolverError> {
        for declared in &self.graph.packages[from_package].package.dependencies {
            if declared.name.as_str() == dep_name
                && self.dep_participates(from_package, declared)
                && self.on_platform(declared)
                && (!declared.optional || enabled)
            {
                self.expand_edge(from_package, declared, steps, versioned)?;
            }
        }
        Ok(())
    }

    /// Include the package one declaration reaches and apply its
    /// `default-features` and `features = [...]` requests.  They go to
    /// this edge directly: a [`Fact::DepFeature`] looks its dependency
    /// up by name, which could pick another kind's declaration, and
    /// would evaluate a seeded build edge's condition against the build
    /// machine instead of the declaring unit's platform.
    fn expand_edge(
        &self,
        from_package: usize,
        declared: &cabin_core::Dependency,
        steps: &mut Steps,
        versioned: &mut VersionedRequests,
    ) -> Result<(), FeatureResolverError> {
        let default = (declared.default_features).then_some(DEFAULT_FEATURE_KEY);
        let features = default
            .into_iter()
            .chain(declared.features.iter().map(String::as_str));
        let Some(package) = self.target(from_package, declared) else {
            if matches!(declared.source, DependencySource::Version(_)) {
                let requests = versioned.entry(declared.name.clone()).or_default();
                requests.extend(features.map(str::to_owned));
            }
            return Ok(());
        };
        steps.push(Ok(self.number(Fact::Included { package })));
        for feature in features {
            steps.push(Ok(self.requested(
                from_package,
                declared,
                package,
                feature,
            )?));
        }
        Ok(())
    }

    /// The declarations of `dep_name` that a `[features]` entry of
    /// `package` names, whatever their platform: those of a participating
    /// kind, and build declarations, which
    /// [`resolve_build_context_features`] seeds from this pass's
    /// result.  Where a `cfg(...)` the evaluated platform fails gates
    /// every one (never without a platform), the entry is a no-op for
    /// this evaluation.
    ///
    /// `Err(UnknownDependency)` when no such declaration names
    /// `dep_name`.
    fn named_deps(
        &self,
        package: usize,
        referring_feature: &str,
        dep_name: &str,
    ) -> Result<Vec<&'a cabin_core::Dependency>, FeatureResolverError> {
        let declared: Vec<_> = (self.graph.packages[package].package.dependencies.iter())
            .filter(|dep| {
                dep.name.as_str() == dep_name
                    && (dep.kind == DependencyKind::Build || self.dep_participates(package, dep))
            })
            .collect();
        if declared.is_empty() {
            return Err(FeatureResolverError::UnknownDependency {
                package: self.name(package).to_owned(),
                feature: referring_feature.to_owned(),
                dependency: dep_name.to_owned(),
            });
        }
        Ok(declared)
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
