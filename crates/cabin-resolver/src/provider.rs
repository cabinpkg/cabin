//! `PubGrub`-backed dependency provider.
//!
//! Cabin's manifest, index, and lockfile model is mapped onto
//! `PubGrub`'s [`DependencyProvider`] surface so the public
//! [`resolve`](crate::resolve) entry point can stay
//! Cabin-shaped while the actual conflict-driven backtracking
//! is delegated to `PubGrub`.
//!
//! ## Layering
//!
//! `PubGrub` solves over abstract packages, versions, and
//! version sets.  Cabin uses [`Node`] (a package, one of its
//! features, or the synthetic root), [`semver::Version`], and
//! [`Ranges<semver::Version>`](Ranges) (the latter built by
//! [`crate::range::req_to_range`]).  The root is the workspace
//! itself, which no index publishes; its edges are the root
//! dependencies and feature requests of [`ResolveInput`].  Packages
//! the workspace supplies locally are single-version candidates
//! that replace same-named index entries.
//!
//! ## Targeted errors
//!
//! `PubGrub`'s `NoSolution` variant only carries a derivation
//! tree, not Cabin's actionable error variants.  Root-level
//! errors (`UnknownPackage`, `NoMatchingVersion`,
//! `AllMatchingVersionsYanked`, every `Locked*` variant but
//! `LockedVersionLacksFeature` for direct dependencies) are
//! produced ahead of time in [`crate::preflight`].  Transitive
//! `Locked`-mode failures, and `LockedVersionLacksFeature` for any
//! package, surface here, returned through `PubGrub`'s
//! `ErrorRetrievingDependencies` or `ErrorChoosingVersion` as their
//! original [`ResolveError`].

use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Bound;
use std::rc::Rc;

use cabin_core::standard_compatibility::{ConsumerStandards, edge_compatible};
use cabin_core::{
    DEFAULT_FEATURE_KEY, FeatureEntry, IncompatibleStandards, PackageName, Requirement,
    StandardsMetadata, escape_control_chars,
};
use cabin_index::{IndexEntry, IndexPackageDependency, PackageIndex, VersionMetadata};
use pubgrub::{Dependencies, DependencyProvider, PackageResolutionStatistics, Ranges};
use semver::{Version, VersionReq};
use vstd::prelude::*;

use crate::error::ResolveError;
use crate::input::{LockedVersion, ResolveInput, ResolveMode};
use crate::locked::{selectable, validate_locked_metadata};
use crate::preflight::constraints_of;
use crate::range::{RangeConversionError, req_to_range};

/// A `PubGrub` package.  Feature requests are solver packages of
/// their own, so feature unification and version selection are one
/// problem: `Feature(b, f)`'s versions are the versions of `b` that
/// declare `f`, and selecting one pins `Package(b)` to that version.
/// A requested feature therefore selects an older version that
/// declares it over a newer one that does not, and a conflict
/// reached through a feature edge backtracks like any other.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[verus_verify]
pub(crate) enum Node<N = PackageName> {
    /// The synthetic root, labeled with the root package's name.
    Root(N),
    Package(N),
    Feature(N, String),
}

impl<N> Node<N> {
    #[verus_spec(result =>
        ensures result == match self {
            Node::Root(name) | Node::Package(name) | Node::Feature(name, _) => name,
        },
    )]
    pub(crate) fn package_name(&self) -> &N {
        match self {
            Node::Root(name) | Node::Package(name) | Node::Feature(name, _) => name,
        }
    }
}

impl fmt::Display for Node {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Node::Root(name) | Node::Package(name) => write!(f, "{name}"),
            // Index dependency edges carry feature strings no grammar
            // check has seen; keep them from steering the terminal.
            Node::Feature(name, feature) => write!(f, "{name}[{}]", escape_control_chars(feature)),
        }
    }
}

/// `name`'s candidate versions: the workspace's local entry when it
/// supplies the name, otherwise the index entry.
///
/// # Errors
/// [`ResolveError::ReservedRootName`] for a pure workspace's synthetic
/// root name, and [`ResolveError::MetadataNeeded`] when a lazily
/// loaded index has not fetched `name` yet.
pub(crate) fn lookup<'a>(
    input: &'a ResolveInput,
    index: &'a PackageIndex,
    name: &PackageName,
) -> Result<Option<&'a IndexEntry>, ResolveError> {
    if let Some(entry) = input.local_packages.get(name) {
        return Ok(Some(entry));
    }
    // A real root is a local package; only a pure workspace's
    // synthetic root name reaches here, and no index package may
    // stand in for it.
    if *name == input.root_name {
        return Err(ResolveError::ReservedRootName(name.to_string()));
    }
    if let Some(entry) = index.package(name) {
        return Ok(Some(entry));
    }
    if input.lazy_index {
        return Err(ResolveError::MetadataNeeded(BTreeSet::from([name.clone()])));
    }
    Ok(None)
}

/// The metadata of one selected `name@version`, local or indexed.
pub(crate) fn version_metadata<'a>(
    input: &'a ResolveInput,
    index: &'a PackageIndex,
    name: &PackageName,
    version: &Version,
) -> Option<&'a VersionMetadata> {
    input
        .local_packages
        .get(name)
        .or_else(|| index.package(name))
        .and_then(|entry| entry.versions.get(version))
}

/// Whether `meta` is a candidate for `feature` (`None` = the package
/// itself).  Every version offers `default`, possibly empty.
fn declares(meta: &VersionMetadata, feature: Option<&str>) -> bool {
    feature.is_none_or(|f| f == DEFAULT_FEATURE_KEY || meta.features.features.contains_key(f))
}

/// The three standard-preference tiers, ordered best-first: a
/// declared-and-compatible candidate is preferred to an undeclared
/// one (which merely does not deny compatibility), which is
/// preferred to a declared-but-incompatible one.  The derived `Ord` is exactly that preference order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum StandardTier {
    /// Declares an interface requirement the consumer satisfies.
    DeclaredCompatible,
    /// Declares nothing relevant to the consumer's languages
    /// (absent table, or all-unconstrained cells).
    Undeclared,
    /// Declares an interface requirement the consumer fails.
    DeclaredIncompatible,
}

/// Why a node's dependencies could not be produced: a fatal provider
/// error, or a version `PubGrub` should treat as unusable and
/// backtrack past. Keep the fatal diagnostic opaque so Verus can
/// check the distinction without modeling version requirements.
#[verus_verify]
enum EdgeError<E = ResolveError> {
    Fatal(E),
    Unavailable(String),
}

impl From<ResolveError> for EdgeError {
    fn from(err: ResolveError) -> Self {
        EdgeError::Fatal(err)
    }
}

/// The most intervals, past the first of each range, that one solve
/// puts into its constraints.  Each requirer and requested feature
/// keeps its own copy of a range, so without a bound their number
/// multiplies with the pre-releases that split it.
const MAX_SPLIT_INTERVALS: usize = 1_000_000;

/// Dependency constraints under construction.  A node required twice
/// (a package edge and a feature entry naming the same dependency)
/// keeps the intersection of its ranges. Share a range across the
/// requests on an edge until `PubGrub` needs owned constraints. Checking
/// a disabled edge need not copy long bounds for each requested feature.
type Constraints<'a> = BTreeMap<Node<&'a PackageName>, Rc<Ranges<Version>>>;

/// `PubGrub` [`DependencyProvider`] implementation used by
/// [`crate::resolve`].
pub(crate) struct Provider<'a> {
    input: &'a ResolveInput,
    index: &'a PackageIndex,
    root_dependencies: Vec<(PackageName, Ranges<Version>)>,
    locked: BTreeMap<PackageName, LockedVersion>,
    /// The names a lazily loaded index has not fetched that the solve
    /// reached, all reported when it stops for one of them.
    pub(crate) unfetched: RefCell<BTreeSet<PackageName>>,
    /// What is left of [`MAX_SPLIT_INTERVALS`].
    pub(crate) intervals_left: Cell<usize>,
}

impl<'a> Provider<'a> {
    pub(crate) fn new(
        input: &'a ResolveInput,
        index: &'a PackageIndex,
        locked: BTreeMap<PackageName, LockedVersion>,
        root_dependencies: Vec<(PackageName, Ranges<Version>)>,
    ) -> Self {
        Self {
            input,
            index,
            root_dependencies,
            locked,
            unfetched: RefCell::default(),
            intervals_left: Cell::new(MAX_SPLIT_INTERVALS),
        }
    }

    fn entry(&self, name: &PackageName) -> Result<Option<&'a IndexEntry>, ResolveError> {
        lookup(self.input, self.index, name)
    }

    /// What the lockfile pins of `entry`, when this Cabin cannot read it.
    ///
    /// Such a pin stays the candidate to keep, with dependencies unknown
    /// and so none required.  A solution that still has its package fails
    /// the run ([`crate::resolve_packages`]).  Leaving it out would let
    /// the solver move what requires it instead, for no reason but this
    /// Cabin.
    ///
    /// Verus has no model of the version-keyed maps it is looked up in, nor
    /// of the `PubGrub` ranges and constraints of its two callers;
    /// `an_unreadable_pin_moves_only_by_an_update` covers that
    /// `choose_version` keeps it, and
    /// `a_current_revision_does_not_speak_for_an_unreadable_pinned_one`
    /// and `a_feature_of_an_unreadable_pin_holds_its_package` that
    /// `package_constraints` requires nothing for it, and for a feature of
    /// it only the package itself.
    fn unreadable_pin(&self, entry: &IndexEntry) -> Option<&Version> {
        let pin = self.locked.get(&entry.name)?;
        entry.unreadable_pin(&pin.version, pin.checksum.as_ref())?;
        Some(&pin.version)
    }

    fn is_local(&self, name: &PackageName) -> bool {
        self.input.local_packages.contains_key(name)
    }

    /// Whether a lazily loaded index has yet to fetch `name`, which
    /// joins the names this round stops for.
    fn unfetched(&self, name: &PackageName) -> bool {
        let unfetched = matches!(self.entry(name), Err(ResolveError::MetadataNeeded(_)));
        if unfetched {
            self.unfetched.borrow_mut().insert(name.clone());
        }
        unfetched
    }

    /// Candidate versions of `name` in `range` offering `feature`,
    /// without fetching anything: `prioritize` cannot fail, and a
    /// missing entry counts zero so `choose_version` reports it next.
    fn candidate_count(
        &self,
        name: &PackageName,
        range: &Ranges<Version>,
        feature: Option<&str>,
    ) -> usize {
        self.input
            .local_packages
            .get(name)
            .or_else(|| self.index.package(name))
            .map_or(0, |entry| {
                entry
                    .versions
                    .iter()
                    .filter(|(v, meta)| range.contains(v) && declares(meta, feature))
                    .count()
            })
    }

    /// Whether any version of `name` in `range` declares a non-empty
    /// `default` list.  An edge onto a package with none requests no
    /// `default` node, which keeps conflict explanations of
    /// feature-free graphs unchanged.
    fn declares_default_features(
        &self,
        name: &PackageName,
        range: &Ranges<Version>,
    ) -> Result<bool, ResolveError> {
        let entry = match self.entry(name) {
            // The edge requires `name` itself, so a round that reaches
            // it stops for its metadata before it can succeed; the next
            // round reads its features.
            Err(ResolveError::MetadataNeeded(_)) => {
                self.unfetched.borrow_mut().insert(name.clone());
                return Ok(false);
            }
            entry => entry?,
        };
        Ok(entry.is_some_and(|entry| {
            entry
                .versions
                .iter()
                .any(|(v, meta)| range.contains(v) && !meta.features.default.is_empty())
        }))
    }

    /// In `Locked` mode, match each of `declared`, the active
    /// declarations of `dep_name` in `parent`, against the locked version.
    ///
    /// Verus has no model of `semver` requirements;
    /// `a_locked_edge_names_each_requirement_that_rejects_the_pin` covers
    /// it.
    fn check_locked_edge(
        &self,
        parent: &PackageName,
        dep_name: &PackageName,
        declared: &[&IndexPackageDependency],
    ) -> Result<(), EdgeError> {
        // Matched per edge, not when `dep_name` is decided: an edge
        // arriving after that decision would conflict with it, and
        // the backjump would report the edge's parent instead.
        if matches!(self.input.mode, ResolveMode::Locked)
            && let Some(locked) = self.locked.get(dep_name)
            && !self.is_local(dep_name)
        {
            let violated = declared.iter().map(|dep| &dep.req);
            let violated = violated.filter(|req| !req.matches(&locked.version));
            let constraints = constraints_of(parent, violated);
            if !constraints.is_empty() {
                return Err(EdgeError::Fatal(
                    ResolveError::LockedVersionViolatesConstraint {
                        name: dep_name.as_str().to_owned(),
                        version: locked.version.to_string(),
                        constraints,
                    },
                ));
            }
        }
        Ok(())
    }

    /// Intersect requirements for this node and charge new split
    /// ranges against [`MAX_SPLIT_INTERVALS`].
    fn require_range<'n>(
        &self,
        deps: &mut Constraints<'n>,
        node: Node<&'n PackageName>,
        range: &Rc<Ranges<Version>>,
    ) -> Result<(), ResolveError> {
        // Requiring the same range again stores nothing new.
        if deps.get(&node) == Some(range) {
            return Ok(());
        }
        let split = range.iter().count().saturating_sub(1);
        let left = self
            .intervals_left
            .get()
            .checked_sub(split)
            .ok_or_else(|| ResolveError::TooManySplitRanges {
                package: node.package_name().as_str().to_owned(),
                limit: MAX_SPLIT_INTERVALS,
            })?;
        self.intervals_left.set(left);
        deps.entry(node)
            .and_modify(|current| *current = Rc::new(current.intersection(range)))
            .or_insert_with(|| Rc::clone(range));
        Ok(())
    }

    /// The range of one dependency edge of `parent@version`: the
    /// versions of `dep_name` that each of `declared`, the active
    /// declarations of that name, admits by itself.
    ///
    /// An unsupported requirement syntax on a transitive dep is a
    /// backtrackable miss, not a fatal error: an older version of
    /// `parent` may declare the same dep with a syntax this build
    /// understands.  The root path catches unsupported syntax up front,
    /// where the error names the user-authored requirement.
    ///
    /// Verus has no model of `semver` requirements;
    /// `a_local_prerelease_must_satisfy_every_active_declaration` covers
    /// the check of a local version.
    fn edge_range(
        &self,
        parent: &PackageName,
        version: &Version,
        dep_name: &PackageName,
        declared: &[&IndexPackageDependency],
    ) -> Result<Rc<Ranges<Version>>, EdgeError> {
        self.check_locked_edge(parent, dep_name, declared)?;
        // The range already excludes a local pre-release that one of the
        // requirements rejects; failing the edge here names the local
        // version in the conflict instead of a range with a hole.
        if let Some(local) = self.input.local_packages.get(dep_name)
            && let Some(local_version) = local.versions.keys().find(|v| !v.pre.is_empty())
        {
            let reqs = declared.iter().map(|dep| &dep.req);
            let mut rejecting: Vec<String> = reqs
                .filter(|req| !req.matches(local_version))
                .map(ToString::to_string)
                .collect();
            rejecting.dedup();
            if !rejecting.is_empty() {
                return Err(EdgeError::Unavailable(format!(
                    "{parent} {version} requires {dep_name} {}, which the local {dep_name} {local_version} does not satisfy",
                    rejecting.join(" and ")
                )));
            }
        }
        let reqs = declared.iter().map(|dep| &dep.req);
        admitted_range(self.input, self.index, dep_name, reqs)
            .map(Rc::new)
            .map_err(|err| {
                EdgeError::Unavailable(format!(
                    "{parent} {version} declares an unsupported version requirement for {dep_name}: {}",
                    err.requirement,
                ))
            })
    }

    /// Require one active dependency edge of `parent@version`: the
    /// package itself plus the features that any of the `declared` ones
    /// requests.  Returns the edge's range.
    ///
    /// Verus has no model of index metadata;
    /// `a_name_in_both_kinds_satisfies_its_active_declarations` covers it.
    fn require_edge<'n>(
        &self,
        deps: &mut Constraints<'n>,
        parent: &PackageName,
        version: &Version,
        dep_name: &'n PackageName,
        declared: &[&IndexPackageDependency],
    ) -> Result<Rc<Ranges<Version>>, EdgeError> {
        let range = self.edge_range(parent, version, dep_name, declared)?;
        if declared.iter().any(|dep| dep.default_features)
            && self.declares_default_features(dep_name, &range)?
        {
            self.require_range(
                deps,
                Node::Feature(dep_name, DEFAULT_FEATURE_KEY.to_owned()),
                &range,
            )?;
        }
        for feature in declared.iter().flat_map(|dep| &dep.features) {
            self.require_range(deps, Node::Feature(dep_name, feature.clone()), &range)?;
        }
        self.require_range(deps, Node::Package(dep_name), &range)?;
        Ok(range)
    }

    fn constraints<'n>(
        &'n self,
        node: &'n Node,
        version: &Version,
    ) -> Result<Constraints<'n>, EdgeError> {
        let (name, feature) = match node {
            Node::Root(_) => {
                let mut deps = Constraints::default();
                for (name, range) in &self.root_dependencies {
                    self.require_range(&mut deps, Node::Package(name), &Rc::new(range.clone()))?;
                }
                for (name, features) in &self.input.root_features {
                    let range = Rc::new(
                        self.root_dependencies
                            .iter()
                            .find(|(dep, _)| dep == name)
                            .map_or_else(Ranges::full, |(_, range)| range.clone()),
                    );
                    self.require_range(&mut deps, Node::Package(name), &range)?;
                    for feature in features {
                        if feature == DEFAULT_FEATURE_KEY
                            && !self.declares_default_features(name, &range)?
                        {
                            continue;
                        }
                        let node = Node::Feature(name, feature.clone());
                        self.require_range(&mut deps, node, &range)?;
                    }
                }
                return Ok(deps);
            }
            Node::Package(name) => (name, None),
            Node::Feature(name, feature) => (name, Some(feature.as_str())),
        };

        self.package_constraints(name, feature, version)
    }

    fn package_constraints<'n>(
        &'n self,
        name: &'n PackageName,
        feature: Option<&str>,
        version: &Version,
    ) -> Result<Constraints<'n>, EdgeError> {
        let mut deps = Constraints::default();
        let entry = self
            .entry(name)?
            .ok_or_else(|| ResolveError::UnknownPackage(name.as_str().to_owned()))?;
        // Nobody knows what it depends on.  `resolve_packages` refuses the
        // solution, so no lockfile is written without that.
        if self.unreadable_pin(entry) == Some(version) {
            if feature.is_some() {
                let exact = Rc::new(Ranges::singleton(version.clone()));
                self.require_range(&mut deps, Node::Package(name), &exact)?;
            }
            return Ok(deps);
        }
        let Some(meta) = entry.versions.get(version) else {
            return Err(EdgeError::Unavailable(format!(
                "{name} {version} is not present in the index"
            )));
        };

        let Some(feature) = feature else {
            // Optional edges join through the features that enable
            // them.  A `cfg(...)`-gated edge participates whatever
            // its predicate: the lockfile serves every platform.
            for (dep_name, declared) in meta.resolved_dependencies(|_, dep| !dep.optional) {
                self.require_edge(&mut deps, name, version, dep_name, &declared)?;
            }
            return Ok(deps);
        };

        self.require_feature(&mut deps, name, version, meta, feature)?;
        Ok(deps)
    }

    /// Require what `feature` of `name@version` enables, besides that
    /// version of the package.
    ///
    /// Verus has no model of index metadata;
    /// `a_name_in_both_kinds_satisfies_its_active_declarations` covers it.
    fn require_feature<'n>(
        &self,
        deps: &mut Constraints<'n>,
        name: &'n PackageName,
        version: &Version,
        meta: &'n VersionMetadata,
        feature: &str,
    ) -> Result<(), EdgeError> {
        let exact = &Rc::new(Ranges::singleton(version.clone()));
        self.require_range(deps, Node::Package(name), exact)?;
        if feature == DEFAULT_FEATURE_KEY {
            for implied in &meta.features.default {
                self.require_range(deps, Node::Feature(name, implied.clone()), exact)?;
            }
            return Ok(());
        }
        let Some(entries) = meta.features.features.get(feature) else {
            return Err(EdgeError::Unavailable(format!(
                "{name} {version} does not declare feature {feature:?}"
            )));
        };
        // The range of each dependency whose edge an earlier entry
        // handled: entries naming it again reuse it.
        let mut edges = BTreeMap::new();
        for raw in entries {
            let entry = FeatureEntry::parse(raw).map_err(|kind| {
                EdgeError::Unavailable(format!(
                    "{name} {version} feature {feature:?} has an invalid entry {raw:?}: {}",
                    kind.message()
                ))
            })?;
            match entry {
                FeatureEntry::Local(implied) => {
                    self.require_range(deps, Node::Feature(name, implied), exact)?;
                }
                FeatureEntry::OptionalDep(dep_name) => {
                    let (dep_name, declared) =
                        declared_dep(name, version, feature, meta, &dep_name)?;
                    if !declared.iter().any(|dep| dep.optional) {
                        return Err(EdgeError::Unavailable(format!(
                            "{name} {version} feature {feature:?} enables {dep_name}, which is not optional"
                        )));
                    }
                    if let Entry::Vacant(slot) = edges.entry(dep_name) {
                        slot.insert(self.require_edge(deps, name, version, dep_name, &declared)?);
                    }
                }
                FeatureEntry::DepFeature {
                    dep: dep_name,
                    feature: requested,
                } => {
                    let (dep_name, declared) =
                        declared_dep(name, version, feature, meta, &dep_name)?;
                    let range = match edges.entry(dep_name) {
                        Entry::Occupied(slot) => slot.into_mut(),
                        Entry::Vacant(slot) => {
                            slot.insert(if declared.iter().any(|dep| dep.optional) {
                                self.require_edge(deps, name, version, dep_name, &declared)?
                            } else {
                                self.edge_range(name, version, dep_name, &declared)?
                            })
                        }
                    };
                    self.require_range(deps, Node::Feature(dep_name, requested), range)?;
                }
            }
        }
        Ok(())
    }
}

impl crate::ResolveOutput {
    /// Only the versions the solution selected have known registry
    /// supplies when checking an omitted activation.
    pub fn registry_versions(&self) -> impl Iterator<Item = (&PackageName, &Version)> {
        self.packages
            .iter()
            .filter(|p| p.source.is_index())
            .map(|p| (&p.name, &p.version))
    }
}

impl Node<&PackageName> {
    /// Only the solver stores owned keys.
    #[verus_spec(result =>
        ensures result == match self {
            Node::Root(name) => Node::Root(*name),
            Node::Package(name) => Node::Package(*name),
            Node::Feature(name, feature) => Node::Feature(*name, feature),
        },
    )]
    fn into_owned(self) -> Node {
        match self {
            Self::Root(name) => Node::Root(name.clone()),
            Self::Package(name) => Node::Package(name.clone()),
            Self::Feature(name, feature) => Node::Feature(name.clone(), feature),
        }
    }
}

/// The versions of `name` that every one of `reqs` admits by itself,
/// each trimmed by [`without_rejected_prereleases`].
///
/// Verus has no model of `PubGrub` ranges;
/// `prerelease_must_satisfy_every_requirement_in_either_order` covers it.
pub(crate) fn admitted_range<'r>(
    input: &ResolveInput,
    index: &PackageIndex,
    name: &PackageName,
    reqs: impl IntoIterator<Item = &'r VersionReq>,
) -> Result<Ranges<Version>, RangeConversionError> {
    let mut admitted = Ranges::full();
    for req in reqs {
        let range = without_rejected_prereleases(input, index, name, req, req_to_range(req)?);
        admitted = admitted.intersection(&range);
    }
    Ok(admitted)
}

/// `range`, the numeric range of `req` on `name`, without each
/// published pre-release of `name` that `req` rejects.  Semver's
/// pre-release rule binds every requirement on its own, which no
/// interval expresses; with each requirement's range trimmed, a
/// pre-release stays in their intersection only when every one
/// admits it, in whatever order `PubGrub` intersects them.  A name
/// a lazily loaded index has not fetched keeps its whole range: a
/// round that reaches it stops for its metadata before it can
/// succeed, and the next round trims it.
fn without_rejected_prereleases(
    input: &ResolveInput,
    index: &PackageIndex,
    name: &PackageName,
    req: &VersionReq,
    range: Ranges<Version>,
) -> Ranges<Version> {
    let Ok(Some(entry)) = lookup(input, index, name) else {
        return range;
    };
    // One hole `[first, last]` for each run of rejected pre-releases
    // that are neighbors among the published versions, the unreadable
    // ones included, which a lockfile can pin.  The unpublished ones a
    // hole also covers do not matter.  Verus has no model of `PubGrub`
    // ranges; `a_solution_without_an_unreadable_version_is_never_silent`
    // covers an unreadable neighbor.
    let published: BTreeSet<&Version> = entry.published().map(|(v, _)| v).collect();
    let mut holes: Vec<(&Version, &Version)> = Vec::new();
    let mut in_run = false;
    for v in published {
        let rejected = !v.pre.is_empty() && range.contains(v) && !req.matches(v);
        if rejected {
            match holes.last_mut() {
                Some(hole) if in_run => hole.1 = v,
                _ => holes.push((v, v)),
            }
        }
        in_run = rejected;
    }
    if holes.is_empty() {
        return range;
    }
    // The complement of the holes, built in one pass from the sorted
    // keys: `(<first1)`, `(last1, first2)`, ..., `(>lastn)`.
    let lower = std::iter::once(Bound::Unbounded).chain(
        holes
            .iter()
            .map(|(_, last)| Bound::Excluded((*last).clone())),
    );
    let upper = holes
        .iter()
        .map(|(first, _)| Bound::Excluded((*first).clone()))
        .chain(std::iter::once(Bound::Unbounded));
    range.intersection(&lower.zip(upper).collect())
}

/// The edge a feature entry naming `dep_name` enables: every
/// declaration of that name, the optional ones included.  An undeclared
/// one makes the version unusable: index metadata is not validated
/// against its own dependency tables.
fn declared_dep<'m>(
    name: &PackageName,
    version: &Version,
    feature: &str,
    meta: &'m VersionMetadata,
    dep_name: &str,
) -> Result<(&'m PackageName, Vec<&'m IndexPackageDependency>), EdgeError> {
    meta.resolved_dependencies(|declared, _| declared.as_str() == dep_name)
        .pop_first()
        .ok_or_else(|| {
            EdgeError::Unavailable(format!(
                "{name} {version} feature {feature:?} references undeclared dependency {dep_name}"
            ))
        })
}

impl DependencyProvider for Provider<'_> {
    type P = Node;
    type V = Version;
    type VS = Ranges<Version>;
    type M = String;
    /// Conflict count first, as `PubGrub` recommends; then feature
    /// nodes before package nodes, so a requested feature picks its
    /// package's version instead of the package picking its newest
    /// version and backtracking when that one lacks the feature;
    /// then fewest candidates first.
    type Priority = (u32, u8, Reverse<usize>);
    type Err = ResolveError;

    fn choose_version(
        &self,
        node: &Self::P,
        range: &Self::VS,
    ) -> Result<Option<Self::V>, Self::Err> {
        let (name, feature) = match node {
            Node::Root(_) => {
                let root = &self.input.root_version;
                return Ok(range.contains(root).then(|| root.clone()));
            }
            Node::Package(name) => (name, None),
            Node::Feature(name, feature) => (name, Some(feature.as_str())),
        };

        // A transitive package missing from the index is a
        // backtrackable miss, not a fatal error: an older
        // version of the parent might depend on a different
        // (present) package, and returning `Err` here would
        // abort resolution before `PubGrub` could try that
        // alternative.  Root-level unknowns are caught in
        // preflight where the error is unambiguous.
        let Some(entry) = self.entry(name)? else {
            return Ok(None);
        };

        // A local package offers exactly its working copy's version:
        // it is never yanked and never pinned by the lockfile.
        if self.is_local(name) {
            return Ok(entry
                .versions
                .iter()
                .find(|(v, meta)| range.contains(v) && declares(meta, feature))
                .map(|(v, _)| v.clone()));
        }

        if matches!(self.input.mode, ResolveMode::Locked) {
            let Some(version) = self.choose_locked_candidate(name, entry, range)? else {
                return Ok(None);
            };
            if let Some(feature) = feature
                && !entry
                    .versions
                    .get(&version)
                    .is_some_and(|meta| declares(meta, Some(feature)))
            {
                return Err(ResolveError::LockedVersionLacksFeature {
                    name: name.as_str().to_owned(),
                    version: version.to_string(),
                    feature: feature.to_owned(),
                });
            }
            return Ok(Some(version));
        }

        if let Some(pin) = self.unreadable_pin(entry)
            && range.contains(pin)
        {
            return Ok(Some(pin.clone()));
        }
        Ok(self.choose_compatible_candidate(name, entry, range, feature))
    }

    fn prioritize(
        &self,
        node: &Self::P,
        range: &Self::VS,
        package_conflicts_counts: &PackageResolutionStatistics,
    ) -> Self::Priority {
        let (count, tier) = match node {
            Node::Root(_) => (usize::from(range.contains(&self.input.root_version)), 0),
            Node::Package(name) => (self.candidate_count(name, range, None), 0),
            Node::Feature(name, feature) => (self.candidate_count(name, range, Some(feature)), 1),
        };
        if count == 0 {
            // A package a lazily loaded index has not fetched, which
            // counts zero, goes last, so a round decides everything it
            // can before it stops, and the next fetches every name it
            // reached at once.
            if let Node::Package(name) | Node::Feature(name, _) = node
                && self.unfetched(name)
            {
                return (0, 0, Reverse(usize::MAX));
            }
            return (u32::MAX, tier, Reverse(0));
        }
        (
            package_conflicts_counts.conflict_count(),
            tier,
            Reverse(count),
        )
    }

    fn get_dependencies(
        &self,
        node: &Self::P,
        version: &Self::V,
    ) -> Result<Dependencies<Self::P, Self::VS, Self::M>, Self::Err> {
        match self.constraints(node, version) {
            Ok(deps) => Ok(Dependencies::Available(
                deps.into_iter()
                    .map(|(node, range)| (node.into_owned(), Rc::unwrap_or_clone(range)))
                    .collect(),
            )),
            Err(EdgeError::Unavailable(reason)) => Ok(Dependencies::Unavailable(reason)),
            Err(EdgeError::Fatal(err)) => Err(err),
        }
    }
}

impl Provider<'_> {
    /// Pick a version of `entry` inside `range`, preferring the
    /// lockfile entry when it qualifies and otherwise applying the
    /// [`StandardTier`] ordering.
    ///
    /// The admissible set - pre-release-filtered versions in `range`,
    /// without the yanked ones the lockfile does not pin - is computed
    /// identically under both
    /// [`IncompatibleStandards`] values, and this method returns
    /// `None` in exactly the same cases (an empty admissible set), so
    /// standards never change solvability: `Fallback` only reorders
    /// choices the provider was already free to make.
    ///
    /// Returns `None` when no candidate qualifies; `PubGrub`
    /// then backtracks and may select a different version of a
    /// sibling package that loosens this range.
    fn choose_compatible_candidate(
        &self,
        package: &PackageName,
        entry: &IndexEntry,
        range: &Ranges<Version>,
        feature: Option<&str>,
    ) -> Option<Version> {
        let locked = self.locked.get(package).map(|pin| &pin.version);
        let candidates: Vec<&Version> = entry
            .versions
            .iter()
            .filter(|(v, meta)| {
                range.contains(*v)
                    && selectable(true, meta.yanked, locked == Some(*v))
                    && declares(meta, feature)
            })
            .map(|(v, _)| v)
            .collect();
        if candidates.is_empty() {
            return None;
        }

        // Lockfile stability wins: a locked version that still
        // qualifies is kept regardless of standards, and never counts as
        // a hold-back - metadata alone never churns a lockfile.
        if let Some(locked) = locked
            && candidates.contains(&locked)
        {
            return Some(locked.clone());
        }

        if self.input.incompatible_standards == IncompatibleStandards::Allow {
            // The pure-semver pick: the newest admissible version.
            return candidates.into_iter().max().cloned();
        }

        // Fallback: order by tier (best first), newest-first within a
        // tier.  Never filters, so the worst case is the newest of the
        // worst tier - the same version `Allow` selects.  Hold-back
        // reporting is not computed here; it is the diff against the
        // `Allow` solution (see [`crate::held_back_report`]).
        candidates
            .into_iter()
            .min_by(|a, b| {
                self.tier(entry, a)
                    .cmp(&self.tier(entry, b))
                    .then_with(|| b.cmp(a))
            })
            .cloned()
    }

    /// Classify a candidate version into its [`StandardTier`] against
    /// the consumer standards.
    fn tier(&self, entry: &IndexEntry, version: &Version) -> StandardTier {
        entry
            .versions
            .get(version)
            .map_or(StandardTier::Undeclared, |meta| {
                classify(self.input.consumer_standards, &meta.standards)
            })
    }

    /// Pick the locked version for `package` in `Locked` mode,
    /// emitting the more specific `Locked*` variants when the
    /// locked entry conflicts with the index.  Preflight matches
    /// root requirements and [`Self::check_locked_edge`] matches every
    /// transitive one against the locked version. If the solver's
    /// range excludes it, return `None` so `PubGrub` can explain the
    /// conflict, for example an unusable dependency of the pin.
    fn choose_locked_candidate(
        &self,
        package: &PackageName,
        entry: &IndexEntry,
        range: &Ranges<Version>,
    ) -> Result<Option<Version>, ResolveError> {
        let locked = self
            .locked
            .get(package)
            .ok_or_else(|| ResolveError::LockfileMissingPackage(package.as_str().to_owned()))?;
        validate_locked_metadata(package, locked, entry)?;
        Ok(range
            .contains(&locked.version)
            .then(|| locked.version.clone()))
    }
}

/// Classify a candidate version's declared standards into its
/// [`StandardTier`] against `consumer`.
/// The advertised requirement is the version-wide join (the transitive
/// fallback); "declared" means it constrains a language the consumer
/// actually compiles.  `!edge_compatible` is exactly the
/// declared-incompatible tier, since an unconstrained requirement is
/// satisfied at every level.
fn classify(consumer: ConsumerStandards, standards: &StandardsMetadata) -> StandardTier {
    let advertised = standards.version_wide_join();
    let declares_relevant = (consumer.c.is_some() && advertised.c != Requirement::Unconstrained)
        || (consumer.cxx.is_some() && advertised.cxx != Requirement::Unconstrained);
    if !declares_relevant {
        StandardTier::Undeclared
    } else if edge_compatible(consumer, advertised) {
        StandardTier::DeclaredCompatible
    } else {
        StandardTier::DeclaredIncompatible
    }
}
