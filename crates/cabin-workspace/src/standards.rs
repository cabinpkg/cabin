//! Effective-requirement composition over the target dependency
//! graph.
//!
//! Implements the recursion `R_L` of D10 (identifiers:
//! `cabin_core::standard_compatibility`) on top of the per-target `ReqOf`
//! values of `cabin_core::standard_compatibility`: for each language,
//! `R_L(t) = own(t, L) ⊔ ⨆ { R_L(d) : (t, d) ∈ E_pub }`, computed
//! for every target in one topological pass - `O(|V| + |E|)` per
//! language.  `own(t, L)` is `ReqOf(t, L)` for a target with an
//! interface and the join's identity (unconstrained) for one without
//! ([`TargetNode::has_interface`]).  Verus proves the closed form of
//! the recursion (T1) for the pass itself: a level satisfies a
//! target's composed requirement exactly when it satisfies `own` of
//! every target reachable over public edges, whichever topological
//! order the pass takes, for any level type whose order is lawful
//! (`cargo verify`).
//!
//! Alongside each value the pass records *provenance* per bound:
//! which declaration (or header-only inference, or cross-language
//! default) attains the composed lower bound, and which the upper
//! bound - the two may come from different targets, because the
//! join intersects ranges (D4) and no single source has to
//! determine a composed requirement.  Each bound stores only a
//! parent pointer, keeping the pass linear;
//! [`provenance_c`] / [`provenance_cxx`] materialize full chains on
//! demand, carrying manifest paths and optional `miette` spans so a
//! later diagnostic can render, e.g., "requires c++20 or newer via
//! public dependency baz:baz (path/to/manifest, line N)" - or, for
//! an empty intersection, both clashing chains.
//!
//! The node slice is the caller's index space: `cabin-build` resolves
//! raw manifest `deps` references to concrete targets and hands this
//! module an already-resolved target graph; enumerating resolver
//! candidates stays in `cabin-resolver`.

use std::path::PathBuf;

use cabin_core::standard_compatibility::{
    BoundedRange, DependencyAttributes, EffectiveRequirements, ReqOfSource, Requirement,
    req_of_c_with_source, req_of_cxx_with_source,
};
#[cfg(verus_only)]
use cabin_core::standard_compatibility::{at_most, lemma_chain};
use cabin_core::{CStandard, CxxStandard};
#[cfg(verus_only)]
use vstd::laws_cmp::obeys_cmp;
use vstd::prelude::*;

use crate::topo::topological_order;
#[cfg(verus_only)]
use crate::topo::{in_bounds, is_cycle, is_edge, lemma_ordered_is_acyclic, topological};

/// One target node of the compatibility graph.  [`TargetEdge::to`]
/// indices refer to positions in the slice handed to
/// [`effective_requirements`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetNode {
    /// Display name for diagnostics, conventionally `package:target`.
    pub name: String,
    /// Manifest that declares this target - the provenance site for
    /// requirements with no declaration to point at (D9 rows 4-6).
    pub manifest_path: PathBuf,
    /// D6 resolved attributes, the inputs to `ReqOf`.
    pub attributes: DependencyAttributes,
    /// Where the populated fields of `attributes` were declared.
    pub sites: DeclarationSites,
    /// Whether the target has an interface of its own.  Without one
    /// (an executable-like target) its own `ReqOf`, at most the strict
    /// C++-to-C default, stays out of `R_L`; its public dependencies'
    /// requirements still pass through it.
    pub has_interface: bool,
    /// Dependency edges in declaration order.  Only public edges
    /// propagate requirements (D10); private edges may be
    /// passed along unfiltered and are ignored here.
    pub deps: Vec<TargetEdge>,
}

/// One resolved dependency edge of the compatibility graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[verus_verify]
pub struct TargetEdge {
    /// Index of the depended-on target in the node slice.
    pub to: usize,
    /// D5: whether the edge is in `E_pub`.
    pub public: bool,
}

/// A manifest location a provenance origin points at.  The manifest
/// path may differ from the target's own when the value was
/// inherited from a workspace root.  The span is optional because
/// the typed manifest model does not retain per-field spans today;
/// carrying `miette::SourceSpan` here means a span-aware loader
/// plugs in without changing any type downstream of this module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclarationSite {
    pub manifest_path: PathBuf,
    pub span: Option<miette::SourceSpan>,
}

/// Declaration sites for provenance, one per [`DependencyAttributes`]
/// field that can anchor a requirement.  Absent sites degrade
/// gracefully: provenance then falls back to the target's manifest
/// path with no span.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeclarationSites {
    /// Site of the `interface-c-standard` declaration (D9 rows 1-2).
    pub decl_c: Option<DeclarationSite>,
    /// Site of the `interface-cxx-standard` declaration (D9 rows 1-2).
    pub decl_cxx: Option<DeclarationSite>,
    /// Site of the effective C implementation standard, anchoring
    /// header-only inference (D9 row 3).
    pub impl_c: Option<DeclarationSite>,
    /// Site of the effective C++ implementation standard (D9 row 3).
    pub impl_cxx: Option<DeclarationSite>,
}

/// `R_L` for one target across both languages, with provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct EffectiveTarget {
    /// D10: `R_C(t)`.
    pub c: Effective<CStandard>,
    /// D10: `R_C++(t)`.
    pub cxx: Effective<CxxStandard>,
}

impl EffectiveTarget {
    /// The bare requirement pair for D13 edge-compatibility
    /// checks (`cabin_core::standard_compatibility::edge_compatible`).
    #[must_use]
    #[verus_spec(pair =>
        ensures
            pair.c == self.c.requirement,
            pair.cxx == self.cxx.requirement,
    )]
    pub fn requirements(&self) -> EffectiveRequirements {
        EffectiveRequirements {
            c: self.c.requirement,
            cxx: self.cxx.requirement,
        }
    }
}

/// `R_L(t)` for one language, with per-bound parent pointers
/// anchoring its provenance chains.
///
/// Pointer population, by requirement shape:
/// - `Unconstrained`: both pointers `None`.
/// - `Min`: `min_attained` only.
/// - `Bounded`: both pointers - the two bounds may be attained by
///   different contributions.
/// - `Forbidden` from a single contribution (a declared `"none"`,
///   the strict cross-language default, or a propagated forbidden):
///   `min_attained` only.
/// - `Forbidden` from an **empty intersection** at this target:
///   both pointers, naming the clashing lower- and upper-bound
///   contributions.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct Effective<S> {
    /// D10: the effective requirement `R_L(t)`.
    pub requirement: Requirement<S>,
    /// How the composed lower bound (or the forbidden verdict) is
    /// attained at this target.
    pub min_attained: Option<Attained>,
    /// How the composed upper bound is attained at this target.
    pub max_attained: Option<Attained>,
}

/// Parent pointer of one bound's provenance chain.  T1 makes
/// the *value* of `R_L` unique, but several sources may attain the
/// same bound; keeping any one chain is acceptable.  For
/// deterministic diagnostics the pass keeps the target's own
/// `ReqOf` when it attains the bound, and otherwise the first
/// attaining public dependency in declaration order.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub enum Attained {
    /// The target's own `ReqOf` (D9) attains the bound; the
    /// chain ends here.
    Own(Origin),
    /// The bound of the public dependency at this node index
    /// attains it; follow that target's matching bound pointer to
    /// reach the origin.
    Via(usize),
}

/// The declaration-shaped end of a provenance chain.
// Language pairing carries each origin unchanged. Its declaration
// site and source are opaque to the proof.
#[cfg_attr(verus_only, verifier::external_body)]
#[verus_verify]
pub struct Origin {
    /// Which D9 row produced the requirement.
    pub source: ReqOfSource,
    /// The manifest location a diagnostic points at: the interface
    /// declaration for D9 rows 1-2, the implementation standard for
    /// row 3 (header-only inference), and the target's own manifest
    /// (spanless) for rows 4-6, which impose without a declaration
    /// to cite.
    pub site: DeclarationSite,
}

// Verus verifies derived implementations, but it cannot look into this type.
impl std::fmt::Debug for Origin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { source, site } = self;
        f.debug_struct("Origin")
            .field("source", source)
            .field("site", site)
            .finish()
    }
}

impl Clone for Origin {
    fn clone(&self) -> Self {
        Self {
            source: self.source,
            site: self.site.clone(),
        }
    }
}

impl PartialEq for Origin {
    fn eq(&self, other: &Self) -> bool {
        let Self { source, site } = self;
        *source == other.source && *site == other.site
    }
}

impl Eq for Origin {}

/// Compute `R_L` for every target and both languages (D10) in
/// one topological pass over the public-edge subgraph - `O(|V| +
/// |E|)` per language.  The returned vector is parallel to
/// `targets`.
///
/// # Panics
/// Panics on a public dependency cycle or an out-of-bounds edge
/// index.  The graph handed to this model is a finite DAG (a
/// dependency cycle is an error upstream of compatibility
/// filtering), so either is a caller bug, not a user-facing error.
#[must_use]
pub fn effective_requirements(targets: &[TargetNode]) -> Vec<EffectiveTarget> {
    let graph: Vec<Vec<usize>> = targets
        .iter()
        .map(|target| public_edges(&target.deps))
        .collect();
    let c = effective(targets, &graph, req_of_c_with_source, |sites| {
        (sites.decl_c.as_ref(), sites.impl_c.as_ref())
    });
    let cxx = effective(targets, &graph, req_of_cxx_with_source, |sites| {
        (sites.decl_cxx.as_ref(), sites.impl_cxx.as_ref())
    });
    // Each call to `effective` must preserve one entry per target:
    // `pair_languages` pairs only the common prefix.
    pair_languages(c, cxx)
}

verus! {

spec fn public_ids(edges: Seq<TargetEdge>) -> Seq<usize> {
    edges.filter(|e: TargetEdge| e.public).map_values(|e: TargetEdge| e.to)
}

/// D10 follows exactly the public subsequence, including duplicates
/// in declaration order for the provenance tie-break.
fn public_edges(edges: &[TargetEdge]) -> (ids: Vec<usize>)
    ensures
        ids@ == public_ids(edges@),
{
    reveal(Seq::<_>::filter);
    let mut ids = Vec::new();
    for edge in iter: edges
        invariant
            ids@ == public_ids(edges@.take(iter.index())),
    {
        if edge.public {
            ids.push(edge.to);
        }
        proof {
            let prefix = edges@.take(iter.index() + 1);
            assert(prefix.drop_last() =~= edges@.take(iter.index()));
            assert(prefix.last() == *edge);
            reveal(Seq::<_>::filter);
            assert(public_ids(prefix) =~= ids@);
        };
    }
    assert(edges@.take(edges@.len() as int) =~= edges@);
    ids
}

#[verifier::prophetic]
spec fn records<F: Fn(usize) -> Origin>(
    pointer: Option<Attained>, from: Option<Contributor>, index: usize, own: F,
) -> bool {
    match from {
        None => pointer is None,
        Some(Contributor::Own) => pointer matches Some(Attained::Own(site)) && own.ensures((index,), site),
        Some(Contributor::Dependency(dep)) => pointer == Some(Attained::Via(dep)),
    }
}

/// Keep the winning contributor on each side of the range, including
/// a clash. The caller supplies the local declaration at each index.
fn attach_origins<S, F: Fn(usize) -> Origin + Copy>(
    composed: Vec<Composed<S>>, own: F,
) -> (out: Vec<Effective<S>>)
    requires
        forall|i: usize| i < composed@.len() ==> own.requires((i,)),
    ensures
        out@.len() == composed@.len(),
        forall|i: int| 0 <= i < out@.len() ==> {
            &&& (#[trigger] out@[i]).requirement == composed@[i].requirement
            &&& records(out@[i].min_attained, composed@[i].min_from, i as usize, own)
            &&& records(out@[i].max_attained, composed@[i].max_from, i as usize, own)
        },
{
    let mut out = Vec::<Effective<S>>::with_capacity(composed.len());
    for item in iter: composed
        invariant
            forall|i: usize| i < composed@.len() ==> own.requires((i,)),
            out@.len() == iter.index(),
            forall|i: int| 0 <= i < out@.len() ==> {
                &&& (#[trigger] out@[i]).requirement == composed@[i].requirement
                &&& records(out@[i].min_attained, composed@[i].min_from, i as usize, own)
                &&& records(out@[i].max_attained, composed@[i].max_from, i as usize, own)
            },
    {
        let index = out.len();
        let attained = |from: Contributor| -> (a: Attained)
            ensures records(Some(a), Some(from), index, own),
        {
            match from {
                Contributor::Own => Attained::Own(own(index)),
                Contributor::Dependency(dependency) => Attained::Via(dependency),
            }
        };
        out.push(Effective {
            requirement: item.requirement,
            min_attained: item.min_from.map(attained),
            max_attained: item.max_from.map(attained),
        });
    }
    out
}

fn pair_languages(c: Vec<Effective<CStandard>>, cxx: Vec<Effective<CxxStandard>>)
    -> (pairs: Vec<EffectiveTarget>)
    ensures
        pairs@.len() == if c@.len() <= cxx@.len() { c@.len() } else { cxx@.len() },
        forall|i: int| 0 <= i < pairs@.len() ==> {
            &&& (#[trigger] pairs@[i]).c == c@[i]
            &&& pairs@[i].cxx == cxx@[i]
        },
{
    let pairs = c.into_iter().zip(cxx);
    pairs.map(|p: (Effective<CStandard>, Effective<CxxStandard>)| -> (target: EffectiveTarget)
        ensures target.c == p.0, target.cxx == p.1,
    {
        EffectiveTarget { c: p.0, cxx: p.1 }
    }).collect()
}

} // verus!

/// `R_L` of every target for one language: [`compose`] over the
/// targets' own requirements, with each attaining contributor turned
/// into its provenance pointer.
fn effective<S: Copy + Ord>(
    targets: &[TargetNode],
    graph: &[Vec<usize>],
    req_of: impl Fn(&DependencyAttributes) -> (Requirement<S>, ReqOfSource),
    sites: impl Fn(&DeclarationSites) -> (Option<&DeclarationSite>, Option<&DeclarationSite>),
) -> Vec<Effective<S>> {
    let declared: Vec<_> = targets
        .iter()
        .map(|node| req_of(&node.attributes))
        .collect();
    // A target without an interface imposes nothing of its own.
    let own: Vec<Requirement<S>> = targets
        .iter()
        .zip(&declared)
        .map(|(node, (requirement, _))| {
            if node.has_interface {
                *requirement
            } else {
                Requirement::Unconstrained
            }
        })
        .collect();
    let composed = compose(graph, &own).expect("every public edge names a target");
    let composed = composed.unwrap_or_else(|cycle| {
        panic!(
            "public dependency cycle through `{}`: the target graph must be a DAG (D5)",
            targets[cycle[0]].name
        )
    });
    // declared and own have one entry per target. A successful composition
    // preserves that length, so both lookups exist for every origin.
    attach_origins(composed, |index| {
        let node = &targets[index];
        let (decl_site, impl_site) = sites(&node.sites);
        origin(node, declared[index].1, decl_site, impl_site)
    })
}

/// Materialize the C-side provenance for `target` from the results
/// of [`effective_requirements`].  Walks the stored parent
/// pointers, so the cost is the chain length, not the graph size.
#[must_use]
pub fn provenance_c(results: &[EffectiveTarget], target: usize) -> RequirementProvenance<'_> {
    provenance(results, target, |dep| &dep.c)
}

/// Materialize the C++-side provenance for `target`.
#[must_use]
pub fn provenance_cxx(results: &[EffectiveTarget], target: usize) -> RequirementProvenance<'_> {
    provenance(results, target, |dep| &dep.cxx)
}

/// A materialized provenance chain for one bound of one target and
/// language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provenance<'a> {
    /// Node indices from the queried target down to the origin
    /// target, inclusive on both ends; each consecutive pair is a
    /// public edge.  A single entry means the target's own `ReqOf`
    /// attains the bound.
    pub path: Vec<usize>,
    /// The declaration (or inference, or default) the chain ends at.
    pub origin: &'a Origin,
}

/// The materialized provenance of one composed requirement.  A
/// composed value has up to two independently attributed bounds, so
/// no single chain can always explain it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequirementProvenance<'a> {
    /// `Unconstrained`: nothing to attribute.
    Unconstrained,
    /// A single chain explains the value: a minimum-only
    /// requirement, or a forbidden that originates at one
    /// declaration (`"none"`), inference, or cross-language
    /// default.
    Single(Provenance<'a>),
    /// A bounded requirement: the lower and upper bound chains,
    /// possibly ending at different targets.
    Bounds {
        min: Provenance<'a>,
        max: Provenance<'a>,
    },
    /// Forbidden because two contributions intersect to the empty
    /// range: the clashing lower- and upper-bound chains.  The
    /// chains share their prefix down to the target where the
    /// intersection collapsed.
    EmptyIntersection {
        min: Provenance<'a>,
        max: Provenance<'a>,
    },
}

impl<'a> RequirementProvenance<'a> {
    /// The chain explaining the lower bound (or single forbidden
    /// origin), when one exists.
    #[must_use]
    pub fn min(&self) -> Option<&Provenance<'a>> {
        match self {
            Self::Unconstrained => None,
            Self::Single(min) | Self::Bounds { min, .. } | Self::EmptyIntersection { min, .. } => {
                Some(min)
            }
        }
    }
}

fn provenance<'a, S: Copy + 'a>(
    results: &'a [EffectiveTarget],
    target: usize,
    of: impl Fn(&'a EffectiveTarget) -> &'a Effective<S> + Copy,
) -> RequirementProvenance<'a> {
    // `effective` must carry over `Composed::has_origins`, which
    // excludes an upper pointer alone.
    let start = of(&results[target]);
    match (&start.min_attained, &start.max_attained) {
        (None, None) => RequirementProvenance::Unconstrained,
        (Some(_), Some(_)) => {
            let min = walk_bound(results, vec![target], of, |e| &e.min_attained);
            let max = walk_bound(results, vec![target], of, |e| &e.max_attained);
            if matches!(start.requirement, Requirement::Forbidden) {
                RequirementProvenance::EmptyIntersection { min, max }
            } else {
                RequirementProvenance::Bounds { min, max }
            }
        }
        (Some(_), None) => {
            if matches!(start.requirement, Requirement::Forbidden) {
                walk_forbidden(results, target, of)
            } else {
                RequirementProvenance::Single(walk_bound(results, vec![target], of, |e| {
                    &e.min_attained
                }))
            }
        }
        (None, Some(_)) => unreachable!(
            "an upper-bound pointer only exists alongside a lower-bound pointer (Bounded or empty intersection)"
        ),
    }
}

/// Follow one bound's parent pointers from the last node of `path`
/// to its `Own` origin. For `Composed` under `obeys_cmp`, `credited`
/// picks an attaining contribution and `has_origins` supplies its
/// pointer. This walk relies on `effective` preserving both and the
/// caller starting with the target or the prefix to a clash.
fn walk_bound<'a, S: 'a>(
    results: &'a [EffectiveTarget],
    mut path: Vec<usize>,
    of: impl Fn(&'a EffectiveTarget) -> &'a Effective<S>,
    pick: impl Fn(&'a Effective<S>) -> &'a Option<Attained>,
) -> Provenance<'a> {
    let mut current = *path.last().expect("bound walks start non-empty");
    loop {
        match pick(of(&results[current]))
            .as_ref()
            .expect("every node on a bound chain stores that bound's pointer")
        {
            Attained::Own(origin) => return Provenance { path, origin },
            Attained::Via(next) => {
                current = *next;
                path.push(current);
            }
        }
    }
}

/// Follow a single-pointer forbidden chain.  It either ends at an
/// `Own` origin (a declared `"none"` or the strict cross-language
/// default) or reaches a node whose forbidden arose from an empty
/// intersection - the walk then forks into that node's two bound
/// chains, keeping the shared prefix. For `Composed` under `obeys_cmp`,
/// `credited` picks the first forbidden contribution before the fork.
/// The walk relies on `effective` preserving its lower pointer so
/// each step follows a public DAG edge.
fn walk_forbidden<'a, S: Copy + 'a>(
    results: &'a [EffectiveTarget],
    target: usize,
    of: impl Fn(&'a EffectiveTarget) -> &'a Effective<S> + Copy,
) -> RequirementProvenance<'a> {
    let mut path = vec![target];
    let mut current = target;
    loop {
        let node = of(&results[current]);
        if path.len() > 1 && node.max_attained.is_some() {
            // A forbidden node with both pointers is an
            // empty-intersection site (reached via propagation).
            let min = walk_bound(results, path.clone(), of, |e| &e.min_attained);
            let max = walk_bound(results, path, of, |e| &e.max_attained);
            return RequirementProvenance::EmptyIntersection { min, max };
        }
        match node
            .min_attained
            .as_ref()
            .expect("a forbidden requirement stores its origin pointer")
        {
            Attained::Own(origin) => {
                return RequirementProvenance::Single(Provenance { path, origin });
            }
            Attained::Via(next) => {
                current = *next;
                path.push(current);
            }
        }
    }
}

verus! {

/// `path` follows an edge from each of its nodes to the next.
pub open spec fn is_path(graph: Seq<Vec<usize>>, path: Seq<usize>) -> bool {
    &&& path.len() > 0
    &&& forall|k: int| 0 <= k < path.len() - 1 ==> is_edge(graph, #[trigger] path[k], path[k + 1])
}

/// `to` is `from` or a node its edges lead to (D5).
pub open spec fn reaches(graph: Seq<Vec<usize>>, from: usize, to: usize) -> bool {
    exists|path: Seq<usize>| #[trigger] is_path(graph, path) && path[0] == from && path.last() == to
}

/// Every node `node` reaches accepts `level` by its own requirement:
/// the closed form of D10 (T1).
pub open spec fn reached_accept<S: Ord>(
    graph: Seq<Vec<usize>>,
    own: Seq<Requirement<S>>,
    node: usize,
    level: S,
) -> bool {
    forall|to: usize| to < own.len() && #[trigger] reaches(graph, node, to) ==> own[to as int].accepts(level)
}

/// Every node `node` reaches that `own` has a requirement for has one
/// that `holds`.
spec fn reached_all<S: Ord>(
    graph: Seq<Vec<usize>>,
    own: Seq<Requirement<S>>,
    node: usize,
    holds: spec_fn(Requirement<S>) -> bool,
) -> bool {
    forall|to: usize| to < own.len() && #[trigger] reaches(graph, node, to) ==> holds(own[to as int])
}

/// Imposing nothing.
spec fn unconstrained<S>() -> spec_fn(Requirement<S>) -> bool {
    |requirement: Requirement<S>| requirement is Unconstrained
}

/// Unbounded above: nothing, or a minimum alone.
spec fn open_above<S>() -> spec_fn(Requirement<S>) -> bool {
    |requirement: Requirement<S>| requirement is Unconstrained || requirement is Min
}

/// The nodes `node` reaches are itself and what its successors reach.
proof fn lemma_reached_all_unfolds<S: Ord>(
    graph: Seq<Vec<usize>>,
    own: Seq<Requirement<S>>,
    node: usize,
    holds: spec_fn(Requirement<S>) -> bool,
)
    requires
        in_bounds(graph),
        own.len() == graph.len(),
        node < graph.len(),
    ensures
        reached_all(graph, own, node, holds) <==> holds(own[node as int]) && forall|k: int|
            0 <= k < graph[node as int]@.len() ==> reached_all(
                graph,
                own,
                #[trigger] graph[node as int]@[k],
                holds,
            ),
{
    let successors = graph[node as int]@;
    if reached_all(graph, own, node, holds) {
        assert(is_path(graph, seq![node]) && seq![node][0] == node && seq![node].last() == node);
        assert(reaches(graph, node, node));
        assert forall|k: int| 0 <= k < successors.len() implies reached_all(
            graph,
            own,
            #[trigger] successors[k],
            holds,
        ) by {
            assert forall|to: usize| to < own.len() && #[trigger] reaches(graph, successors[k], to) implies holds(
                own[to as int],
            ) by {
                let path = choose|path: Seq<usize>|
                    #[trigger] is_path(graph, path) && path[0] == successors[k] && path.last() == to;
                let longer = seq![node] + path;
                assert(is_path(graph, longer)) by {
                    assert forall|j: int| 0 <= j < longer.len() - 1 implies is_edge(
                        graph,
                        #[trigger] longer[j],
                        longer[j + 1],
                    ) by {
                        if j > 0 {
                            assert(longer[j] == path[j - 1]);
                            assert(longer[j + 1] == path[j]);
                        }
                    }
                }
                assert(longer[0] == node && longer.last() == to);
                assert(reaches(graph, node, to));
            }
        }
    }
    if holds(own[node as int]) && forall|k: int|
        0 <= k < successors.len() ==> reached_all(graph, own, #[trigger] successors[k], holds) {
        assert forall|to: usize| to < own.len() && #[trigger] reaches(graph, node, to) implies holds(
            own[to as int],
        ) by {
            let path = choose|path: Seq<usize>|
                #[trigger] is_path(graph, path) && path[0] == node && path.last() == to;
            if path.len() > 1 {
                assert(is_edge(graph, path[0], path[1]));
                let k = choose|k: int| 0 <= k < successors.len() && successors[k] == path[1];
                let shorter = path.subrange(1, path.len() as int);
                assert(is_path(graph, shorter)) by {
                    assert forall|j: int| 0 <= j < shorter.len() - 1 implies is_edge(
                        graph,
                        #[trigger] shorter[j],
                        shorter[j + 1],
                    ) by {
                        assert(shorter[j] == path[j + 1]);
                        assert(shorter[j + 1] == path[j + 2]);
                    }
                }
                assert(shorter[0] == successors[k] && shorter.last() == to);
                assert(reaches(graph, successors[k], to));
                assert(reached_all(graph, own, successors[k], holds));
            }
        }
    }
}

/// [`lemma_reached_all_unfolds`] for accepting `level`.
proof fn lemma_reached_accept_unfolds<S: Ord>(
    graph: Seq<Vec<usize>>,
    own: Seq<Requirement<S>>,
    node: usize,
    level: S,
)
    requires
        in_bounds(graph),
        own.len() == graph.len(),
        node < graph.len(),
    ensures
        reached_accept(graph, own, node, level) <==> own[node as int].accepts(level) && forall|k: int|
            0 <= k < graph[node as int]@.len() ==> reached_accept(
                graph,
                own,
                #[trigger] graph[node as int]@[k],
                level,
            ),
{
    lemma_reached_all_unfolds(graph, own, node, |requirement: Requirement<S>| requirement.accepts(level));
}

/// T2, C1, C2: requirements only grow.  With every edge kept and no
/// requirement loosened, a level the reached nodes accept afterwards
/// was accepted before.
pub proof fn lemma_reached_accept_shrinks<S: Ord>(
    graph: Seq<Vec<usize>>,
    own: Seq<Requirement<S>>,
    grown_graph: Seq<Vec<usize>>,
    grown_own: Seq<Requirement<S>>,
    node: usize,
    level: S,
)
    requires
        own.len() == grown_own.len(),
        forall|from: usize, to: usize| is_edge(graph, from, to) ==> is_edge(grown_graph, from, to),
        forall|to: int| 0 <= to < own.len() && #[trigger] grown_own[to].accepts(level) ==> own[to].accepts(level),
        reached_accept(grown_graph, grown_own, node, level),
    ensures
        reached_accept(graph, own, node, level),
{
    assert forall|to: usize| to < own.len() && #[trigger] reaches(graph, node, to) implies own[to as int].accepts(
        level,
    ) by {
        let path = choose|path: Seq<usize>|
                #[trigger] is_path(graph, path) && path[0] == node && path.last() == to;
        assert(is_path(grown_graph, path));
        assert(reaches(grown_graph, node, to));
    }
}

/// The contribution that attains a bound of a composed requirement:
/// the node's own requirement, or the successor at this index.
#[derive(Clone, Copy)]
enum Contributor {
    Own,
    Dependency(usize),
}

/// A node's composed requirement and who attains each of its bounds,
/// populated as [`Effective`] documents.
struct Composed<S> {
    requirement: Requirement<S>,
    min_from: Option<Contributor>,
    max_from: Option<Contributor>,
}

impl<S> Composed<S> {
    /// The cases on which the diagnostic walks dispatch. Forbidden
    /// has two pointers only at the node where two bounds clash.
    spec fn has_origins(self) -> bool {
        &&& self.min_from is None <==> self.requirement is Unconstrained
        &&& self.max_from is Some ==> self.requirement is Bounded || self.requirement is Forbidden
        &&& self.requirement is Bounded ==> self.max_from is Some
    }
}

/// The join of the contributions folded so far, kept as bounds so
/// that each remembers its contributor.  The upper bound sits inside
/// the lower one's `Option`: only a bounded range carries one, and it
/// carries a lower bound too.
struct Joining<S> {
    forbidden: Option<Contributor>,
    bounds: Option<(Bound<S>, Option<Bound<S>>)>,
}

/// A bound and the contributor that attains it.
type Bound<S> = (S, Contributor);

/// In diagnostic order: the node itself, then its public dependencies.
#[cfg(verus_only)]
type Input<S> = (Requirement<S>, Contributor);

/// An entry offers a lower or upper bound, or no bound on this side.
spec fn endpoint<S>(r: Requirement<S>, upper: bool) -> Option<S> {
    match r {
        Requirement::Bounded(range) => Some(if upper { range.high() } else { range.low() }),
        Requirement::Min(m) if !upper => Some(m),
        _ => None,
    }
}

/// `a` is at least as tight as `b` on the indicated side.
spec fn tighter_or_equal<S: Ord>(upper: bool, a: S, b: S) -> bool {
    if upper { at_most(a, b) } else { at_most(b, a) }
}

spec fn first_at<S: Ord>(
    inputs: Seq<Input<S>>,
    upper: bool,
    value: S,
    i: int,
) -> bool {
    &&& endpoint(inputs[i].0, upper) == Some(value)
    &&& forall|j: int| 0 <= j < inputs.len() ==>
        (endpoint((#[trigger] inputs[j]).0, upper) matches Some(other) ==> {
            &&& tighter_or_equal(upper, value, other)
            &&& j < i ==> !tighter_or_equal(upper, other, value)
        })
}

/// The contributor offers this value, no entry beats it and no
/// earlier entry even ties it.
spec fn first_bound<S: Ord>(
    inputs: Seq<Input<S>>,
    upper: bool,
    winner: Option<Bound<S>>,
) -> bool {
    match winner {
        None => forall|i: int| 0 <= i < inputs.len() ==>
            endpoint((#[trigger] inputs[i]).0, upper) is None,
        Some(bound) => exists|i: int| 0 <= i < inputs.len() &&
            (#[trigger] inputs[i]).1 == bound.1 && first_at(inputs, upper, bound.0, i),
    }
}

/// The earliest outright refusal takes precedence over any clash of bounds.
spec fn first_forbidden<S>(inputs: Seq<Input<S>>, winner: Option<Contributor>) -> bool {
    match winner {
        None => forall|i: int| 0 <= i < inputs.len() ==> !((#[trigger] inputs[i]).0 is Forbidden),
        Some(from) => exists|i: int| {
            &&& 0 <= i < inputs.len()
            &&& (#[trigger] inputs[i]).1 == from
            &&& inputs[i].0 is Forbidden
            &&& forall|j: int| 0 <= j < i ==> !((#[trigger] inputs[j]).0 is Forbidden)
        },
    }
}

spec fn clash<S: Ord>(inputs: Seq<Input<S>>, lower: Contributor, upper: Contributor) -> bool {
    exists|lo: S, hi: S| {
        &&& !at_most(lo, hi)
        &&& #[trigger] first_bound(inputs, false, Some((lo, lower)))
        &&& #[trigger] first_bound(inputs, true, Some((hi, upper)))
    }
}

/// A bounded result has a witness. An empty intersection must
/// instead keep its clashing contributors as a refusal. Only an
/// unconstrained requirement may lack a witness on an empty type.
spec fn valid_result<S: Ord>(r: Requirement<S>) -> bool {
    &&& r matches Requirement::Bounded(range) ==> at_most(range.low(), range.high())
    &&& r is Forbidden <==> !(r is Unconstrained)
        && forall|level: S| !#[trigger] r.accepts(level)
}

/// The first forbidden contribution, or the first tightest bound on
/// each side. A clash retains its two witnesses even though the
/// resulting requirement has lost the values.
spec fn credited<S: Ord>(result: Composed<S>, inputs: Seq<Input<S>>) -> bool {
    &&& result.has_origins()
    &&& valid_result(result.requirement)
    &&& if result.requirement is Forbidden && result.max_from is None {
        first_forbidden(inputs, result.min_from)
    } else {
        &&& first_forbidden(inputs, None)
        &&& match result.requirement {
            Requirement::Unconstrained =>
                first_bound(inputs, false, None) && first_bound(inputs, true, None),
            Requirement::Min(lo) => {
                &&& first_bound(inputs, false, Some((lo, result.min_from->Some_0)))
                &&& first_bound(inputs, true, None)
            },
            Requirement::Bounded(range) => {
                &&& first_bound(inputs, false, Some((range.low(), result.min_from->Some_0)))
                &&& first_bound(inputs, true, Some((range.high(), result.max_from->Some_0)))
            },
            Requirement::Forbidden =>
                clash(inputs, result.min_from->Some_0, result.max_from->Some_0),
        }
    }
}

spec fn contributions<S>(
    deps: Seq<usize>,
    own: Requirement<S>,
    composed: Seq<Composed<S>>,
) -> Seq<Input<S>> {
    seq![(own, Contributor::Own)] + deps.map_values(
        |d: usize| (composed[d as int].requirement, Contributor::Dependency(d)),
    )
}

spec fn keep_first<S: Ord>(
    upper: bool,
    before: Option<Bound<S>>,
    entry: Input<S>,
    after: Option<Bound<S>>,
) -> bool {
    match endpoint(entry.0, upper) {
        Some(value) if before matches Some(old) && tighter_or_equal(upper, old.0, value) =>
            after == before,
        Some(value) => after == Some((value, entry.1)),
        None => after == before,
    }
}

/// A strictly tighter new offer beats even the earliest previous
/// winner. Otherwise that winner still beats every earlier entry.
proof fn lemma_first_bound<S: Ord>(
    inputs: Seq<Input<S>>,
    upper: bool,
    before: Option<Bound<S>>,
    entry: Input<S>,
    after: Option<Bound<S>>,
)
    requires
        obeys_cmp::<S>(),
        first_bound(inputs, upper, before),
        keep_first(upper, before, entry, after),
    ensures
        first_bound(inputs.push(entry), upper, after),
{
    lemma_chain::<S>();
    let longer = inputs.push(entry);
    if let Some((value, from)) = before {
        let i = choose|i: int| 0 <= i < inputs.len() &&
            (#[trigger] inputs[i]).1 == from && first_at(inputs, upper, value, i);
        if after == before {
            assert(first_at(longer, upper, value, i));
            assert(first_bound(longer, upper, after));
        } else {
            let new = endpoint(entry.0, upper)->Some_0;
            assert forall|j: int| 0 <= j < longer.len() implies
                (endpoint((#[trigger] longer[j]).0, upper) matches Some(other) ==> {
                    &&& tighter_or_equal(upper, new, other)
                    &&& j < inputs.len() ==> !tighter_or_equal(upper, other, new)
                }) by {
                if j < inputs.len() {
                    assert(longer[j] == inputs[j]);
                }
            }
            assert(after == Some((new, entry.1)));
            assert(longer[inputs.len() as int] == entry);
            assert(first_at(longer, upper, new, inputs.len() as int));
        }
    } else if let Some(value) = endpoint(entry.0, upper) {
        assert(after == Some((value, entry.1)));
        assert(longer[inputs.len() as int] == entry);
        assert(first_at(longer, upper, value, inputs.len() as int));
    } else {
        assert(first_bound(longer, upper, after));
    }
}

proof fn lemma_first_forbidden<S>(
    inputs: Seq<Input<S>>,
    before: Option<Contributor>,
    entry: Input<S>,
    after: Option<Contributor>,
)
    requires
        first_forbidden(inputs, before),
        after == if before is None && entry.0 is Forbidden { Some(entry.1) } else { before },
    ensures
        first_forbidden(inputs.push(entry), after),
{
    if let Some(from) = before {
        let i = choose|i: int| {
            &&& 0 <= i < inputs.len()
            &&& (#[trigger] inputs[i]).1 == from
            &&& inputs[i].0 is Forbidden
            &&& forall|j: int| 0 <= j < i ==> !((#[trigger] inputs[j]).0 is Forbidden)
        };
        assert(inputs.push(entry)[i] == inputs[i]);
    } else {
        assert(inputs.push(entry)[inputs.len() as int] == entry);
    }
}

impl<S: Copy + Ord> Joining<S> {
    spec fn bound(self, upper: bool) -> Option<Bound<S>> {
        match self.bounds {
            Some((lo, hi)) => if upper { hi } else { Some(lo) },
            None => None,
        }
    }

    spec fn tracks(self, inputs: Seq<Input<S>>) -> bool {
        &&& first_forbidden(inputs, self.forbidden)
        &&& first_bound(inputs, false, self.bound(false))
        &&& first_bound(inputs, true, self.bound(true))
    }

    proof fn lemma_tracks(self, inputs: Seq<Input<S>>, entry: Input<S>, after: Self)
        requires
            obeys_cmp::<S>(),
            self.tracks(inputs),
            after.forbidden == if self.forbidden is None && entry.0 is Forbidden {
                Some(entry.1)
            } else {
                self.forbidden
            },
            keep_first(false, self.bound(false), entry, after.bound(false)),
            keep_first(true, self.bound(true), entry, after.bound(true)),
        ensures
            after.tracks(inputs.push(entry)),
    {
        lemma_first_forbidden(inputs, self.forbidden, entry, after.forbidden);
        lemma_first_bound(inputs, false, self.bound(false), entry, after.bound(false));
        lemma_first_bound(inputs, true, self.bound(true), entry, after.bound(true));
    }

    spec fn accepts(self, level: S) -> bool {
        &&& self.forbidden is None
        &&& self.bounds matches Some(bounds) ==> {
            &&& at_most(bounds.0.0, level)
            &&& bounds.1 matches Some(upper) ==> at_most(level, upper.0)
        }
    }

    /// Nothing folded so far imposes anything.
    spec fn free(self) -> bool {
        self.forbidden is None && self.bounds is None
    }

    /// Nothing folded so far forbids or bounds above.
    spec fn open(self) -> bool {
        self.forbidden is None && (self.bounds matches Some(bounds) ==> bounds.1 is None)
    }

    /// Fold in one contribution.  A bound moves only for a strictly
    /// tighter one, so the earliest contributor to attain it is kept.
    fn join(self, requirement: Requirement<S>, from: Contributor) -> (joined: Self)
        ensures
            obeys_cmp::<S>() ==> forall|level: S|
                #[trigger] joined.accepts(level) == (self.accepts(level) && requirement.accepts(level)),
            joined.free() <==> self.free() && unconstrained()(requirement),
            joined.open() <==> self.open() && open_above()(requirement),
            joined.forbidden == if self.forbidden is None && requirement is Forbidden {
                Some(from)
            } else {
                self.forbidden
            },
            obeys_cmp::<S>() ==> keep_first(false, self.bound(false), (requirement, from), joined.bound(false)),
            obeys_cmp::<S>() ==> keep_first(true, self.bound(true), (requirement, from), joined.bound(true)),
    {
        proof {
            if obeys_cmp::<S>() {
                lemma_chain::<S>();
            }
        }
        let (min, max) = match requirement {
            Requirement::Unconstrained => return self,
            Requirement::Forbidden => {
                return Joining {
                    forbidden: if self.forbidden.is_none() {
                        Some(from)
                    } else {
                        self.forbidden
                    },
                    bounds: self.bounds,
                };
            },
            Requirement::Min(min) => (min, None),
            Requirement::Bounded(range) => (range.min(), Some(range.max())),
        };
        let (lower, upper) = match self.bounds {
            None => ((min, from), None),
            Some((lower, upper)) => (
                if min > lower.0 {
                    (min, from)
                } else {
                    lower
                },
                upper,
            ),
        };
        let upper = match (max, upper) {
            (Some(max), Some(upper)) => Some(
                if max < upper.0 {
                    (max, from)
                } else {
                    upper
                },
            ),
            (Some(max), None) => Some((max, from)),
            (None, upper) => upper,
        };
        Joining { forbidden: self.forbidden, bounds: Some((lower, upper)) }
    }

    /// The requirement the folded bounds denote.  A forbidden
    /// contribution absorbs (L2): its one contributor explains the
    /// result whatever bounds accumulated.  An empty intersection
    /// collapses to forbidden and keeps both contributors, so that
    /// diagnostics can name the two that clash.
    fn finish(self) -> (composed: Composed<S>)
        ensures
            obeys_cmp::<S>() ==> forall|level: S|
                #[trigger] composed.requirement.accepts(level) == self.accepts(level),
            unconstrained()(composed.requirement) <==> self.free(),
            open_above()(composed.requirement) <==> self.open(),
            composed.has_origins(),
            obeys_cmp::<S>() ==> valid_result(composed.requirement),
            obeys_cmp::<S>() ==> forall|inputs: Seq<Input<S>>|
                #[trigger] self.tracks(inputs) ==> credited(composed, inputs),
    {
        proof {
            if obeys_cmp::<S>() {
                lemma_chain::<S>();
                assert forall|r: Requirement<S>|
                    (r matches Requirement::Bounded(range) ==> at_most(range.low(), range.high()))
                    implies #[trigger] valid_result(r) by {
                    match r {
                        Requirement::Min(lo) => assert(r.accepts(lo)),
                        Requirement::Bounded(range) => assert(r.accepts(range.low())),
                        _ => {},
                    }
                }
                if let Some(((lo, lower), Some((hi, upper)))) = self.bounds {
                    assert forall|xs: Seq<Input<S>>| #[trigger] self.tracks(xs)
                        && !at_most(lo, hi) implies clash(xs, lower, upper) by {
                        assert(first_bound(xs, false, Some((lo, lower))));
                        assert(first_bound(xs, true, Some((hi, upper))));
                    }
                }
            }
        }
        if let Some(from) = self.forbidden {
            return Composed { requirement: Requirement::Forbidden, min_from: Some(from), max_from: None };
        }
        match self.bounds {
            None => Composed { requirement: Requirement::Unconstrained, min_from: None, max_from: None },
            Some(((min, from), None)) => Composed {
                requirement: Requirement::Min(min),
                min_from: Some(from),
                max_from: None,
            },
            Some(((min, min_from), Some((max, max_from)))) => Composed {
                requirement: match BoundedRange::new(min, max) {
                    Some(range) => Requirement::Bounded(range),
                    None => Requirement::Forbidden,
                },
                min_from: Some(min_from),
                max_from: Some(max_from),
            },
        }
    }
}

/// The first `count` successors of `node` have composed requirements
/// that accept `level`.
spec fn successors_accept<S: Ord>(
    graph: Seq<Vec<usize>>,
    composed: Seq<Composed<S>>,
    node: usize,
    count: int,
    level: S,
) -> bool {
    forall|k: int|
        0 <= k < count ==> composed[#[trigger] graph[node as int]@[k] as int].requirement.accepts(level)
}

/// The first `count` successors of `node` have composed requirements
/// that `holds`.
spec fn successors_all<S: Ord>(
    graph: Seq<Vec<usize>>,
    composed: Seq<Composed<S>>,
    node: usize,
    count: int,
    holds: spec_fn(Requirement<S>) -> bool,
) -> bool {
    forall|k: int|
        0 <= k < count ==> holds(composed[#[trigger] graph[node as int]@[k] as int].requirement)
}

/// `node`'s own requirement joined with its successors' composed
/// ones: the node first, then the successors as listed.
fn compose_node<S: Copy + Ord>(
    graph: &[Vec<usize>],
    own: &[Requirement<S>],
    composed: &[Composed<S>],
    node: usize,
) -> (result: Composed<S>)
    requires
        in_bounds(graph@),
        own@.len() == graph@.len(),
        composed@.len() == graph@.len(),
        node < graph@.len(),
    ensures
        obeys_cmp::<S>() ==> forall|level: S|
            #[trigger] result.requirement.accepts(level) == (own@[node as int].accepts(level)
                && successors_accept(graph@, composed@, node, graph@[node as int]@.len() as int, level)),
        result.has_origins(),
        obeys_cmp::<S>() ==> valid_result(result.requirement),
        obeys_cmp::<S>() ==> credited(
            result, contributions(graph@[node as int]@, own@[node as int], composed@),
        ),
        unconstrained()(result.requirement) <==> unconstrained()(own@[node as int]) && successors_all(
            graph@,
            composed@,
            node,
            graph@[node as int]@.len() as int,
            unconstrained(),
        ),
        open_above()(result.requirement) <==> open_above()(own@[node as int]) && successors_all(
            graph@,
            composed@,
            node,
            graph@[node as int]@.len() as int,
            open_above(),
        ),
{
    let successors = &graph[node];
    let ghost inputs = contributions(successors@, own@[node as int], composed@);
    let empty = Joining { forbidden: None, bounds: None };
    let mut joining = empty.join(own[node], Contributor::Own);
    proof {
        if obeys_cmp::<S>() {
            let first = (own@[node as int], Contributor::Own);
            empty.lemma_tracks(seq![], first, joining);
            assert(inputs.take(1) =~= seq![first]);
        }
    }
    let mut k = 0;
    while k < successors.len()
        invariant
            in_bounds(graph@),
            composed@.len() == graph@.len(),
            node < graph@.len(),
            successors@ == graph@[node as int]@,
            k <= successors@.len(),
            inputs == contributions(successors@, own@[node as int], composed@),
            obeys_cmp::<S>() ==> joining.tracks(inputs.take(k + 1)),
            joining.free() <==> unconstrained()(own@[node as int]) && successors_all(
                graph@,
                composed@,
                node,
                k as int,
                unconstrained(),
            ),
            joining.open() <==> open_above()(own@[node as int]) && successors_all(
                graph@,
                composed@,
                node,
                k as int,
                open_above(),
            ),
            obeys_cmp::<S>() ==> forall|level: S|
                #[trigger] joining.accepts(level) == (own@[node as int].accepts(level) && successors_accept(
                    graph@,
                    composed@,
                    node,
                    k as int,
                    level,
                )),
        decreases successors@.len() - k,
    {
        let successor = successors[k];
        let ghost before = joining;
        joining = joining.join(composed[successor].requirement, Contributor::Dependency(successor));
        proof {
            assert(graph@[node as int]@[k as int] == successor);
            if obeys_cmp::<S>() {
                let entry = (composed@[successor as int].requirement, Contributor::Dependency(successor));
                before.lemma_tracks(inputs.take(k + 1), entry, joining);
                assert(inputs.take(k + 1).push(entry) =~= inputs.take(k + 2));
                assert forall|level: S|
                    #[trigger] joining.accepts(level) == (own@[node as int].accepts(level) && successors_accept(
                        graph@,
                        composed@,
                        node,
                        k + 1,
                        level,
                    )) by {
                    assert(joining.accepts(level) == (before.accepts(level)
                        && composed@[successor as int].requirement.accepts(level)));
                }
            }
        }
        k += 1;
    }
    assert(inputs.take(successors@.len() as int + 1) =~= inputs);
    joining.finish()
}

/// `node`'s composed requirement `holds` exactly when the own
/// requirement of every node it reaches does.
spec fn shaped<S: Ord>(
    graph: Seq<Vec<usize>>,
    own: Seq<Requirement<S>>,
    composed: Seq<Composed<S>>,
    node: usize,
    holds: spec_fn(Requirement<S>) -> bool,
) -> bool {
    holds(composed[node as int].requirement) <==> reached_all(graph, own, node, holds)
}

/// Each pointer comes from this node's own requirement or from the
/// first public dependency attaining the bound or refusal.
spec fn origins<S: Ord>(
    graph: Seq<Vec<usize>>,
    own: Seq<Requirement<S>>,
    composed: Seq<Composed<S>>,
    node: usize,
) -> bool {
    credited(
        composed[node as int],
        contributions(graph[node as int]@, own[node as int], composed),
    )
}

/// Storing the next result cannot change the inputs of this or
/// earlier results: all their dependencies precede the store.
proof fn lemma_origins_stay<S: Ord>(
    graph: Seq<Vec<usize>>,
    own: Seq<Requirement<S>>,
    composed: Seq<Composed<S>>,
    order: Seq<usize>,
    p: int,
    joined: Composed<S>,
)
    requires
        in_bounds(graph),
        own.len() == graph.len(),
        composed.len() == graph.len(),
        topological(graph, order),
        0 <= p < order.len(),
        forall|q: int| 0 <= q < p ==> origins(graph, own, composed, #[trigger] order[q]),
        credited(joined, contributions(graph[order[p] as int]@, own[order[p] as int], composed)),
    ensures
        forall|q: int| 0 <= q <= p ==> origins(
            graph, own, composed.update(order[p] as int, joined), #[trigger] order[q],
        ),
{
    let stored = composed.update(order[p] as int, joined);
    assert forall|q: int| 0 <= q <= p implies origins(graph, own, stored, #[trigger] order[q]) by {
        let node = order[q];
        let deps = graph[node as int]@;
        let here = own[node as int];
        let before = contributions(deps, here, composed);
        let after = contributions(deps, here, stored);
        assert(before =~= after) by {
            assert forall|i: int| 0 <= i < before.len() implies before[i] == after[i] by {
                if i > 0 {
                    assert(deps.contains(deps[i - 1]));
                    assert(is_edge(graph, order[q], deps[i - 1]));
                    assert(deps[i - 1] != order[p]);
                }
            }
        }
        if q < p {
            assert(order[q] != order[p]);
            assert(origins(graph, own, composed, order[q]));
        }
    }
}

/// What [`compose_node`] joined for the `p`th node of `order` is
/// [`shaped`], when the nodes before it are, and they stay so with it
/// stored.
proof fn lemma_node_shaped<S: Ord>(
    graph: Seq<Vec<usize>>,
    own: Seq<Requirement<S>>,
    composed: Seq<Composed<S>>,
    order: Seq<usize>,
    p: int,
    joined: Composed<S>,
    holds: spec_fn(Requirement<S>) -> bool,
)
    requires
        in_bounds(graph),
        own.len() == graph.len(),
        composed.len() == graph.len(),
        topological(graph, order),
        0 <= p < order.len(),
        forall|q: int| 0 <= q < p ==> shaped(graph, own, composed, #[trigger] order[q], holds),
        holds(joined.requirement) <==> holds(own[order[p] as int]) && successors_all(
            graph,
            composed,
            order[p],
            graph[order[p] as int]@.len() as int,
            holds,
        ),
    ensures
        forall|q: int|
            0 <= q < p + 1 ==> shaped(
                graph,
                own,
                composed.update(order[p] as int, joined),
                #[trigger] order[q],
                holds,
            ),
{
    let node = order[p];
    let successors = graph[node as int]@;
    let stored = composed.update(node as int, joined);
    lemma_reached_all_unfolds(graph, own, node, holds);
    assert forall|k: int| 0 <= k < successors.len() implies (holds(
        composed[#[trigger] successors[k] as int].requirement,
    ) <==> reached_all(graph, own, successors[k], holds)) by {
        assert(is_edge(graph, node, successors[k]));
        assert(order.contains(successors[k]));
        let q = choose|q: int| 0 <= q < order.len() && order[q] == successors[k];
        assert(is_edge(graph, order[p], order[q]));
    }
    assert forall|q: int| 0 <= q < p + 1 implies shaped(
        graph,
        own,
        stored,
        #[trigger] order[q],
        holds,
    ) by {
        if q < p {
            assert(order[q] != order[p]);
        }
    }
}

/// D10 for one language: every node's own requirement joined with the
/// composed requirements of its successors, or a cycle of `graph`.
/// `graph[node]` lists the successors of `node`, its public
/// dependencies.
///
/// A level satisfies a node's composed requirement exactly when it
/// satisfies the own requirement of every node that one reaches.  That
/// requirement is `Unconstrained` exactly when each of those is, and
/// unbounded above exactly when each is. Ties credit the node's own
/// contribution first, then its dependencies in the order supplied.
/// Requirements come back only for a graph without a cycle, and
/// `None` when an edge names no node or `own` is not one requirement
/// for each node.
fn compose<S: Copy + Ord>(graph: &[Vec<usize>], own: &[Requirement<S>]) -> (result: Option<
    Result<Vec<Composed<S>>, Vec<usize>>,
>)
    ensures
        result is Some <==> in_bounds(graph@) && own@.len() == graph@.len(),
        match result {
            Some(Ok(composed)) => {
                &&& forall|cycle: Seq<usize>| !#[trigger] is_cycle(graph@, cycle)
                &&& composed@.len() == graph@.len()
                &&& forall|i: int| 0 <= i < composed@.len() ==> #[trigger] composed@[i].has_origins()
                &&& obeys_cmp::<S>() ==> forall|node: usize| node < graph@.len() ==>
                    #[trigger] origins(graph@, own@, composed@, node)
                &&& obeys_cmp::<S>() ==> forall|node: usize| node < graph@.len() ==>
                    #[trigger] valid_result(composed@[node as int].requirement)
                &&& obeys_cmp::<S>() ==> forall|node: usize, level: S|
                    node < graph@.len() ==> (#[trigger] composed@[node as int].requirement.accepts(level)
                        <==> reached_accept(graph@, own@, node, level))
                &&& forall|node: usize|
                    node < graph@.len() ==> #[trigger] shaped(
                        graph@,
                        own@,
                        composed@,
                        node,
                        unconstrained(),
                    )
                &&& forall|node: usize|
                    node < graph@.len() ==> #[trigger] shaped(graph@, own@, composed@, node, open_above())
            },
            Some(Err(cycle)) => is_cycle(graph@, cycle@),
            None => true,
        },
{
    if own.len() != graph.len() {
        return None;
    }
    let order = match topological_order(graph)? {
        Ok(order) => order,
        Err(cycle) => {
            return Some(Err(cycle));
        },
    };
    let mut composed = Vec::new();
    while composed.len() < graph.len()
        invariant
            composed@.len() <= graph@.len(),
            forall|i: int| 0 <= i < composed@.len() ==> #[trigger] composed@[i].has_origins(),
        decreases graph@.len() - composed@.len(),
    {
        composed.push(Composed { requirement: Requirement::Unconstrained, min_from: None, max_from: None });
    }
    let mut p = 0;
    while p < order.len()
        invariant
            in_bounds(graph@),
            own@.len() == graph@.len(),
            composed@.len() == graph@.len(),
            forall|i: int| 0 <= i < composed@.len() ==> #[trigger] composed@[i].has_origins(),
            topological(graph@, order@),
            p <= order@.len(),
            obeys_cmp::<S>() ==> forall|q: int|
                0 <= q < p ==> origins(graph@, own@, composed@, #[trigger] order@[q]),
            obeys_cmp::<S>() ==> forall|q: int, level: S|
                0 <= q < p ==> (#[trigger] composed@[order@[q] as int].requirement.accepts(level)
                    <==> reached_accept(graph@, own@, order@[q], level)),
            forall|q: int|
                0 <= q < p ==> shaped(graph@, own@, composed@, #[trigger] order@[q], unconstrained()),
            forall|q: int|
                0 <= q < p ==> shaped(graph@, own@, composed@, #[trigger] order@[q], open_above()),
        decreases order@.len() - p,
    {
        let node = order[p];
        let joined = compose_node(graph, own, &composed, node);
        proof {
            lemma_node_shaped(graph@, own@, composed@, order@, p as int, joined, unconstrained());
            lemma_node_shaped(graph@, own@, composed@, order@, p as int, joined, open_above());
            if obeys_cmp::<S>() {
                lemma_origins_stay(graph@, own@, composed@, order@, p as int, joined);
                assert forall|level: S|
                    #[trigger] joined.requirement.accepts(level) <==> reached_accept(graph@, own@, node, level) by {
                    lemma_reached_accept_unfolds(graph@, own@, node, level);
                    let successors = graph@[node as int]@;
                    assert forall|k: int| 0 <= k < successors.len() implies (composed@[#[trigger] successors[k] as int].requirement.accepts(
                        level,
                    ) <==> reached_accept(graph@, own@, successors[k], level)) by {
                        assert(is_edge(graph@, node, successors[k]));
                        assert(order@.contains(successors[k]));
                        let q = choose|q: int| 0 <= q < order@.len() && order@[q] == successors[k];
                        assert(is_edge(graph@, order@[p as int], order@[q]));
                    }
                }
            }
        }
        composed.set(node, joined);
        p += 1;
    }
    proof {
        assert forall|cycle: Seq<usize>| !#[trigger] is_cycle(graph@, cycle) by {
            if is_cycle(graph@, cycle) {
                lemma_ordered_is_acyclic(graph@, order@, cycle);
            }
        }
        if obeys_cmp::<S>() {
            assert forall|node: usize, level: S| node < graph@.len() implies (#[trigger] composed@[node as int].requirement.accepts(
                level,
            ) <==> reached_accept(graph@, own@, node, level)) by {
                assert(order@.contains(node));
                let q = choose|q: int| 0 <= q < order@.len() && order@[q] == node;
            }
        }
        assert forall|node: usize|
            #![trigger shaped(graph@, own@, composed@, node, unconstrained())]
            #![trigger shaped(graph@, own@, composed@, node, open_above())]
            #![trigger origins(graph@, own@, composed@, node)]
            #![trigger valid_result(composed@[node as int].requirement)]
            node < graph@.len() implies {
                &&& shaped(graph@, own@, composed@, node, unconstrained())
                &&& shaped(graph@, own@, composed@, node, open_above())
                &&& obeys_cmp::<S>() ==> origins(graph@, own@, composed@, node)
                &&& obeys_cmp::<S>() ==> valid_result(composed@[node as int].requirement)
            } by {
            assert(order@.contains(node));
            let q = choose|q: int| 0 <= q < order@.len() && order@[q] == node;
        }
    }
    Some(Ok(composed))
}

} // verus!

/// The provenance origin for a target whose own `ReqOf` attains the
/// join: route the D9 row to the manifest site that declared it.
fn origin(
    node: &TargetNode,
    source: ReqOfSource,
    decl_site: Option<&DeclarationSite>,
    impl_site: Option<&DeclarationSite>,
) -> Origin {
    let site = match source {
        ReqOfSource::DeclaredNone | ReqOfSource::Declared => decl_site,
        ReqOfSource::HeaderOnlyInference => impl_site,
        // Rows 4-6 impose without a declaration; point at the
        // target's own manifest.
        ReqOfSource::CompiledNoDeclaration | ReqOfSource::CrossLanguageDefault => None,
    };
    Origin {
        source,
        site: site.cloned().unwrap_or_else(|| DeclarationSite {
            manifest_path: node.manifest_path.clone(),
            span: None,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cabin_core::standard_compatibility::DependencyKind;
    use cabin_core::{InterfaceRequirement, StandardLevel, StandardRequirement};

    fn interface_min<S>(min: S) -> InterfaceRequirement<S> {
        InterfaceRequirement::Requirement(StandardRequirement::at_least(min))
    }

    fn interface_range<S: StandardLevel>(min: S, max: S) -> InterfaceRequirement<S> {
        InterfaceRequirement::Requirement(StandardRequirement::bounded(min, Some(max)).unwrap())
    }

    /// Unwrap a provenance expected to be a single chain.
    fn single(provenance: RequirementProvenance<'_>) -> Provenance<'_> {
        match provenance {
            RequirementProvenance::Single(chain) => chain,
            other => panic!("expected a single provenance chain, got {other:?}"),
        }
    }

    /// A compiled target with no declarations - D9 row 4 for
    /// languages it implements, rows 5-6 otherwise.
    fn compiled(impl_c: Option<CStandard>, impl_cxx: Option<CxxStandard>) -> DependencyAttributes {
        DependencyAttributes {
            kind: DependencyKind::Compiled,
            impl_c,
            impl_cxx,
            decl_c: None,
            decl_cxx: None,
        }
    }

    fn site(path: &str, offset: usize) -> DeclarationSite {
        DeclarationSite {
            manifest_path: PathBuf::from(path),
            span: Some(miette::SourceSpan::new(offset.into(), 8)),
        }
    }

    /// Fake relative manifest paths are fine here: these are pure
    /// model tests that never touch the filesystem.
    fn node(name: &str, attributes: DependencyAttributes, deps: &[(usize, bool)]) -> TargetNode {
        TargetNode {
            name: name.to_owned(),
            manifest_path: PathBuf::from(format!("{name}/cabin.toml")),
            attributes,
            sites: DeclarationSites::default(),
            has_interface: true,
            deps: deps
                .iter()
                .map(|&(to, public)| TargetEdge { to, public })
                .collect(),
        }
    }

    /// Linear chain root → a → b over public edges: b's explicit
    /// interface declarations (D9 row 2) propagate to the root by
    /// D10's join, in both languages, and the provenance chain
    /// carries b's manifest path and span - everything a diagnostic
    /// needs to render "requires c++20 via public dependency b:b
    /// (b/cabin.toml, line N)".
    #[test]
    fn linear_chain_propagates_declarations_with_provenance() {
        let mut b = node(
            "b:b",
            compiled(Some(CStandard::C17), Some(CxxStandard::Cxx23)),
            &[],
        );
        b.attributes.decl_c = Some(interface_min(CStandard::C17));
        b.attributes.decl_cxx = Some(interface_min(CxxStandard::Cxx20));
        b.sites.decl_c = Some(site("b/cabin.toml", 100));
        b.sites.decl_cxx = Some(site("b/cabin.toml", 200));
        let targets = vec![
            node(
                "root:root",
                compiled(Some(CStandard::C23), Some(CxxStandard::Cxx23)),
                &[(1, true)],
            ),
            node(
                "a:a",
                compiled(Some(CStandard::C23), Some(CxxStandard::Cxx23)),
                &[(2, true)],
            ),
            b,
        ];
        let results = effective_requirements(&targets);

        assert_eq!(
            results[0].cxx.requirement,
            Requirement::Min(CxxStandard::Cxx20)
        );
        assert_eq!(results[0].c.requirement, Requirement::Min(CStandard::C17));
        assert_eq!(
            results[1].cxx.requirement,
            Requirement::Min(CxxStandard::Cxx20)
        );

        let cxx = single(provenance_cxx(&results, 0));
        assert_eq!(cxx.path, [0, 1, 2]);
        assert_eq!(cxx.origin.source, ReqOfSource::Declared);
        assert_eq!(cxx.origin.site, site("b/cabin.toml", 200));

        let c = single(provenance_c(&results, 0));
        assert_eq!(c.path, [0, 1, 2]);
        assert_eq!(c.origin.source, ReqOfSource::Declared);
        assert_eq!(c.origin.site, site("b/cabin.toml", 100));

        // The chain's names and site suffice for the rendered form.
        assert_eq!(targets[*cxx.path.last().unwrap()].name, "b:b");
    }

    /// A target without an interface imposes nothing of its own, in
    /// either language, and what its public dependencies require
    /// still passes through it.
    #[test]
    fn a_target_without_an_interface_only_passes_requirements_on() {
        let mut dep = node(
            "dep:dep",
            compiled(Some(CStandard::C23), Some(CxxStandard::Cxx23)),
            &[],
        );
        dep.attributes.decl_c = Some(interface_min(CStandard::C11));
        dep.attributes.decl_cxx = Some(interface_min(CxxStandard::Cxx17));
        let mut tool = node(
            "tool:tool",
            compiled(None, Some(CxxStandard::Cxx23)),
            &[(1, true)],
        );
        tool.attributes.decl_cxx = Some(interface_min(CxxStandard::Cxx20));
        tool.has_interface = false;
        let results = effective_requirements(&[tool, dep]);

        assert_eq!(
            results[0].cxx.requirement,
            Requirement::Min(CxxStandard::Cxx17)
        );
        assert_eq!(results[0].cxx.min_attained, Some(Attained::Via(1)));
        // The tool compiles no C, which alone would forbid C consumers
        // (D9 row 6).
        assert_eq!(results[0].c.requirement, Requirement::Min(CStandard::C11));
        assert_eq!(results[0].c.min_attained, Some(Attained::Via(1)));
    }

    /// Diamond root → {a, b} → z: z's requirement is joined into
    /// the root once even though z is publicly reachable along two
    /// paths, because idempotence of D4's join means path
    /// multiplicity cannot double-count (T1's closed form is over
    /// the *set* `PubReach`).  The kept chain is the first attaining
    /// one in declaration order (any one chain is acceptable; see
    /// [`Attained`]).
    #[test]
    fn diamond_joins_once_and_keeps_one_chain() {
        let mut a = node(
            "a:a",
            compiled(Some(CStandard::C11), Some(CxxStandard::Cxx23)),
            &[(3, true)],
        );
        a.attributes.decl_c = Some(interface_min(CStandard::C99));
        a.attributes.decl_cxx = Some(interface_min(CxxStandard::Cxx17));
        let mut z = node(
            "z:z",
            compiled(Some(CStandard::C11), Some(CxxStandard::Cxx23)),
            &[],
        );
        z.attributes.decl_c = Some(interface_min(CStandard::C11));
        z.attributes.decl_cxx = Some(interface_min(CxxStandard::Cxx20));
        let targets = vec![
            node(
                "root:root",
                compiled(Some(CStandard::C23), Some(CxxStandard::Cxx23)),
                &[(1, true), (2, true)],
            ),
            a,
            node(
                "b:b",
                compiled(Some(CStandard::C11), Some(CxxStandard::Cxx23)),
                &[(3, true)],
            ),
            z,
        ];
        let results = effective_requirements(&targets);

        // The join over PubReach(root) = {root, a, b, z}: z's
        // declarations are the maximum in both languages.
        assert_eq!(
            results[0].cxx.requirement,
            Requirement::Min(CxxStandard::Cxx20)
        );
        assert_eq!(results[0].c.requirement, Requirement::Min(CStandard::C11));

        // Both root → a → z and root → b → z attain the join; the
        // first declared edge (a) is kept, deterministically.
        assert_eq!(single(provenance_cxx(&results, 0)).path, [0, 1, 3]);
        assert_eq!(single(provenance_c(&results, 0)).path, [0, 1, 3]);

        // a's own c++17 declaration is exceeded by z's c++20.
        assert_eq!(
            results[1].cxx.requirement,
            Requirement::Min(CxxStandard::Cxx20)
        );
        assert_eq!(single(provenance_cxx(&results, 1)).path, [1, 3]);
    }

    /// When the target's own declaration attains the join, the chain
    /// ends at the target itself even if a public dependency imposes
    /// the same requirement (the documented tie preference).
    #[test]
    fn own_declaration_wins_ties_over_dependencies() {
        let mut root = node(
            "root:root",
            compiled(None, Some(CxxStandard::Cxx23)),
            &[(1, true)],
        );
        root.attributes.decl_cxx = Some(interface_min(CxxStandard::Cxx20));
        root.sites.decl_cxx = Some(site("root/cabin.toml", 40));
        let mut dep = node("dep:dep", compiled(None, Some(CxxStandard::Cxx23)), &[]);
        dep.attributes.decl_cxx = Some(interface_min(CxxStandard::Cxx20));
        let targets = vec![root, dep];
        let results = effective_requirements(&targets);

        let cxx = single(provenance_cxx(&results, 0));
        assert_eq!(
            results[0].cxx.requirement,
            Requirement::Min(CxxStandard::Cxx20)
        );
        assert_eq!(cxx.path, [0]);
        assert_eq!(cxx.origin.site, site("root/cabin.toml", 40));
    }

    /// Private edges do not propagate (D10 folds public dependencies
    /// only): even a forbidden requirement behind a private edge
    /// leaves the consumer and its ancestors untouched - Example 3's
    /// private variant.
    #[test]
    fn private_edges_do_not_propagate() {
        let mut b = node(
            "b:b",
            compiled(Some(CStandard::C23), Some(CxxStandard::Cxx23)),
            &[],
        );
        b.attributes.decl_cxx = Some(InterfaceRequirement::None);
        b.attributes.decl_c = Some(interface_min(CStandard::C23));
        let targets = vec![
            node(
                "root:root",
                compiled(None, Some(CxxStandard::Cxx17)),
                &[(1, true)],
            ),
            node(
                "a:a",
                compiled(None, Some(CxxStandard::Cxx17)),
                &[(2, false)],
            ),
            b,
        ];
        let results = effective_requirements(&targets);

        // b itself is forbidden for C++ (D9 row 1) ...
        assert_eq!(results[2].cxx.requirement, Requirement::Forbidden);
        // ... but a's private edge keeps it out of the join: a and
        // the root stay at their own row-4 / row-6 requirements.
        assert_eq!(results[1].cxx.requirement, Requirement::Unconstrained);
        assert_eq!(results[0].cxx.requirement, Requirement::Unconstrained);
        assert_eq!(results[1].c.requirement, Requirement::Forbidden);
        // Unconstrained composed values have nothing to attribute.
        assert_eq!(
            provenance_cxx(&results, 1),
            RequirementProvenance::Unconstrained
        );
        assert_eq!(
            provenance_cxx(&results, 0),
            RequirementProvenance::Unconstrained
        );
        // The forbidden C side of `a` (D9 row 6) keeps its single
        // origin chain.
        assert_eq!(single(provenance_c(&results, 1)).path, [1]);
    }

    /// Example 3: a declared `"none"` on a transitive public
    /// dependency poisons every ancestor for that language, and the
    /// provenance chain points at the origin of the `none` - its
    /// manifest path and span included.
    #[test]
    fn declared_none_poisons_public_ancestors_with_provenance() {
        let mut b = node("b:b", compiled(None, Some(CxxStandard::Cxx17)), &[]);
        b.attributes.decl_cxx = Some(InterfaceRequirement::None);
        b.sites.decl_cxx = Some(site("b/cabin.toml", 64));
        let targets = vec![
            node(
                "root:root",
                compiled(None, Some(CxxStandard::Cxx26)),
                &[(1, true)],
            ),
            node(
                "a:a",
                compiled(None, Some(CxxStandard::Cxx17)),
                &[(2, true)],
            ),
            b,
        ];
        let results = effective_requirements(&targets);

        // The absorbing element of L2: once forbidden enters the
        // join, nothing recovers, at any consumer level.
        assert_eq!(results[0].cxx.requirement, Requirement::Forbidden);
        assert_eq!(results[1].cxx.requirement, Requirement::Forbidden);

        let cxx = single(provenance_cxx(&results, 0));
        assert_eq!(cxx.path, [0, 1, 2]);
        assert_eq!(cxx.origin.source, ReqOfSource::DeclaredNone);
        assert_eq!(cxx.origin.site, site("b/cabin.toml", 64));
    }

    /// The strict C++-to-C default (D9 row 6) poisons C consumers
    /// through public chains the same way an explicit `"none"` does,
    /// with provenance pointing at the C++-only dependency - there
    /// is no declaration to cite, so the site is its manifest,
    /// spanless.
    #[test]
    fn strict_cxx_to_c_default_poisons_c_ancestors() {
        let targets = vec![
            node(
                "root:root",
                compiled(Some(CStandard::C17), None),
                &[(1, true)],
            ),
            node(
                "mid:mid",
                compiled(Some(CStandard::C17), None),
                &[(2, true)],
            ),
            node(
                "cxxlib:cxxlib",
                compiled(None, Some(CxxStandard::Cxx20)),
                &[],
            ),
        ];
        let results = effective_requirements(&targets);

        assert_eq!(results[0].c.requirement, Requirement::Forbidden);
        let c = single(provenance_c(&results, 0));
        assert_eq!(c.path, [0, 1, 2]);
        assert_eq!(c.origin.source, ReqOfSource::CrossLanguageDefault);
        assert_eq!(
            c.origin.site,
            DeclarationSite {
                manifest_path: PathBuf::from("cxxlib:cxxlib/cabin.toml"),
                span: None,
            }
        );

        // The permissive C-to-C++ default (row 5) leaves the C++
        // side of the same chain unconstrained below cxxlib.
        assert_eq!(results[1].cxx.requirement, Requirement::Unconstrained);
    }

    /// Header-only inference (D9 row 3) feeds composition: the
    /// inferred minimum joins into every public ancestor, with the
    /// origin pointing at the implementation-standard site that the
    /// inference read.
    #[test]
    fn header_only_inference_feeds_composition() {
        let mut h = TargetNode {
            name: "h:h".to_owned(),
            manifest_path: PathBuf::from("h/cabin.toml"),
            attributes: DependencyAttributes {
                kind: DependencyKind::HeaderOnly,
                impl_c: Some(CStandard::C17),
                impl_cxx: Some(CxxStandard::Cxx20),
                decl_c: None,
                decl_cxx: None,
            },
            sites: DeclarationSites::default(),
            has_interface: true,
            deps: Vec::new(),
        };
        h.sites.impl_c = Some(site("h/cabin.toml", 10));
        h.sites.impl_cxx = Some(site("h/cabin.toml", 20));
        let targets = vec![
            node(
                "root:root",
                compiled(Some(CStandard::C23), Some(CxxStandard::Cxx23)),
                &[(1, true)],
            ),
            node(
                "a:a",
                compiled(Some(CStandard::C23), Some(CxxStandard::Cxx23)),
                &[(2, true)],
            ),
            h,
        ];
        let results = effective_requirements(&targets);

        assert_eq!(
            results[0].cxx.requirement,
            Requirement::Min(CxxStandard::Cxx20)
        );
        assert_eq!(results[0].c.requirement, Requirement::Min(CStandard::C17));

        let cxx = single(provenance_cxx(&results, 0));
        assert_eq!(cxx.path, [0, 1, 2]);
        assert_eq!(cxx.origin.source, ReqOfSource::HeaderOnlyInference);
        assert_eq!(cxx.origin.site, site("h/cabin.toml", 20));
        assert_eq!(
            single(provenance_c(&results, 0)).origin.site,
            site("h/cabin.toml", 10)
        );
    }

    /// The two bounds of a composed range may come from different
    /// targets: no single source determines the requirement, and
    /// each bound carries its own chain.
    #[test]
    fn bounds_attributed_to_different_dependencies() {
        let mut floor = node("floor:floor", compiled(None, Some(CxxStandard::Cxx23)), &[]);
        floor.attributes.decl_cxx = Some(interface_min(CxxStandard::Cxx17));
        floor.sites.decl_cxx = Some(site("floor/cabin.toml", 10));
        let mut cap = node("cap:cap", compiled(None, Some(CxxStandard::Cxx17)), &[]);
        cap.attributes.decl_cxx = Some(interface_range(CxxStandard::Cxx11, CxxStandard::Cxx20));
        cap.sites.decl_cxx = Some(site("cap/cabin.toml", 20));
        let targets = vec![
            node(
                "root:root",
                compiled(None, Some(CxxStandard::Cxx17)),
                &[(1, true), (2, true)],
            ),
            floor,
            cap,
        ];
        let results = effective_requirements(&targets);

        assert_eq!(
            results[0].cxx.requirement,
            Requirement::bounded(CxxStandard::Cxx17, CxxStandard::Cxx20).unwrap()
        );
        let RequirementProvenance::Bounds { min, max } = provenance_cxx(&results, 0) else {
            panic!("expected per-bound provenance");
        };
        assert_eq!(min.path, [0, 1]);
        assert_eq!(min.origin.site, site("floor/cabin.toml", 10));
        assert_eq!(max.path, [0, 2]);
        assert_eq!(max.origin.site, site("cap/cabin.toml", 20));
    }

    /// Two public dependencies whose accepted ranges do not overlap
    /// forbid the consumer outright, and the provenance names both
    /// clashing chains.
    #[test]
    fn empty_intersection_forbids_with_both_chains() {
        let mut modern = node(
            "modern:modern",
            compiled(None, Some(CxxStandard::Cxx23)),
            &[],
        );
        modern.attributes.decl_cxx = Some(interface_min(CxxStandard::Cxx23));
        modern.sites.decl_cxx = Some(site("modern/cabin.toml", 30));
        let mut legacy = node(
            "legacy:legacy",
            compiled(None, Some(CxxStandard::Cxx14)),
            &[],
        );
        legacy.attributes.decl_cxx = Some(interface_range(CxxStandard::Cxx11, CxxStandard::Cxx17));
        legacy.sites.decl_cxx = Some(site("legacy/cabin.toml", 40));
        let targets = vec![
            node(
                "root:root",
                compiled(None, Some(CxxStandard::Cxx17)),
                &[(1, true), (2, true)],
            ),
            modern,
            legacy,
        ];
        let results = effective_requirements(&targets);

        assert_eq!(results[0].cxx.requirement, Requirement::Forbidden);
        let RequirementProvenance::EmptyIntersection { min, max } = provenance_cxx(&results, 0)
        else {
            panic!("expected empty-intersection provenance");
        };
        assert_eq!(min.path, [0, 1]);
        assert_eq!(min.origin.site, site("modern/cabin.toml", 30));
        assert_eq!(max.path, [0, 2]);
        assert_eq!(max.origin.site, site("legacy/cabin.toml", 40));
    }

    /// A forbidden born from an empty intersection propagates like
    /// any forbidden; querying an ancestor keeps the shared prefix
    /// and forks at the target where the ranges collapsed.
    #[test]
    fn propagated_empty_intersection_keeps_the_fork() {
        let mut modern = node(
            "modern:modern",
            compiled(None, Some(CxxStandard::Cxx23)),
            &[],
        );
        modern.attributes.decl_cxx = Some(interface_min(CxxStandard::Cxx23));
        let mut legacy = node(
            "legacy:legacy",
            compiled(None, Some(CxxStandard::Cxx14)),
            &[],
        );
        legacy.attributes.decl_cxx = Some(interface_range(CxxStandard::Cxx11, CxxStandard::Cxx17));
        let targets = vec![
            node(
                "root:root",
                compiled(None, Some(CxxStandard::Cxx26)),
                &[(1, true)],
            ),
            node(
                "mid:mid",
                compiled(None, Some(CxxStandard::Cxx17)),
                &[(2, true), (3, true)],
            ),
            modern,
            legacy,
        ];
        let results = effective_requirements(&targets);

        assert_eq!(results[0].cxx.requirement, Requirement::Forbidden);
        assert_eq!(results[1].cxx.requirement, Requirement::Forbidden);
        let RequirementProvenance::EmptyIntersection { min, max } = provenance_cxx(&results, 0)
        else {
            panic!("expected empty-intersection provenance");
        };
        assert_eq!(min.path, [0, 1, 2]);
        assert_eq!(max.path, [0, 1, 3]);
    }

    /// A declared `"none"` absorbs even when bounded contributions
    /// are present: the single forbidden chain explains the result.
    #[test]
    fn declared_none_absorbs_over_bounds() {
        let mut none = node("none:none", compiled(None, Some(CxxStandard::Cxx17)), &[]);
        none.attributes.decl_cxx = Some(InterfaceRequirement::None);
        none.sites.decl_cxx = Some(site("none/cabin.toml", 50));
        let mut cap = node("cap:cap", compiled(None, Some(CxxStandard::Cxx17)), &[]);
        cap.attributes.decl_cxx = Some(interface_range(CxxStandard::Cxx11, CxxStandard::Cxx20));
        let targets = vec![
            node(
                "root:root",
                compiled(None, Some(CxxStandard::Cxx17)),
                &[(1, true), (2, true)],
            ),
            none,
            cap,
        ];
        let results = effective_requirements(&targets);

        assert_eq!(results[0].cxx.requirement, Requirement::Forbidden);
        let chain = single(provenance_cxx(&results, 0));
        assert_eq!(chain.path, [0, 1]);
        assert_eq!(chain.origin.source, ReqOfSource::DeclaredNone);
        assert_eq!(chain.origin.site, site("none/cabin.toml", 50));
    }

    /// T1 (confluence): computing `R_L` along two different
    /// topological orders of the same DAG yields identical results.
    /// The pass derives its processing order from the node slice's
    /// layout, so materializing the same logical graph under two
    /// index assignments makes it run in two genuinely different
    /// topological orders; T1's uniqueness proof says the values
    /// must agree, and the deterministic tie policy makes even the
    /// kept chains agree.
    #[test]
    fn confluence_across_two_topological_orders() {
        // Logical graph: root → {a, b} public, a → z, b → z public,
        // z → w public; z declares c++20 / c11, w declares c++23
        // (the join's maximum) and c99.
        fn build(mapping: [usize; 5]) -> Vec<TargetNode> {
            let [root, a, b, z, w] = mapping;
            let mut nodes = vec![node("placeholder", compiled(None, None), &[]); 5];
            nodes[root] = node(
                "root:root",
                compiled(Some(CStandard::C23), Some(CxxStandard::Cxx23)),
                &[(a, true), (b, true)],
            );
            nodes[a] = node(
                "a:a",
                compiled(Some(CStandard::C23), Some(CxxStandard::Cxx23)),
                &[(z, true)],
            );
            nodes[b] = node(
                "b:b",
                compiled(Some(CStandard::C23), Some(CxxStandard::Cxx23)),
                &[(z, true)],
            );
            nodes[z] = {
                let mut z_node = node(
                    "z:z",
                    compiled(Some(CStandard::C11), Some(CxxStandard::Cxx20)),
                    &[(w, true)],
                );
                z_node.attributes.decl_c = Some(interface_min(CStandard::C11));
                z_node.attributes.decl_cxx = Some(interface_min(CxxStandard::Cxx20));
                z_node
            };
            nodes[w] = {
                let mut w_node = node(
                    "w:w",
                    compiled(Some(CStandard::C99), Some(CxxStandard::Cxx23)),
                    &[],
                );
                w_node.attributes.decl_c = Some(interface_min(CStandard::C99));
                w_node.attributes.decl_cxx = Some(interface_min(CxxStandard::Cxx23));
                w_node
            };
            nodes
        }

        // Identity layout processes root-first (DFS discovers w
        // deepest); the reversed layout starts its scan at w, so the
        // pass folds targets in a different topological order.
        let forward: [usize; 5] = [0, 1, 2, 3, 4];
        let backward: [usize; 5] = [4, 3, 2, 1, 0];
        let forward_results = effective_requirements(&build(forward));
        let backward_results = effective_requirements(&build(backward));

        for logical in 0..5 {
            let fwd = &forward_results[forward[logical]];
            let bwd = &backward_results[backward[logical]];
            assert_eq!(
                fwd.requirements(),
                bwd.requirements(),
                "T1 confluence at logical node {logical}"
            );
        }

        // The kept chains also agree once mapped back to logical
        // indices, because ties break by declaration order in both
        // layouts.
        let map_back = |path: &[usize], mapping: [usize; 5]| -> Vec<usize> {
            path.iter()
                .map(|&index| mapping.iter().position(|&m| m == index).unwrap())
                .collect()
        };
        let fwd_chain = map_back(
            &single(provenance_cxx(&forward_results, forward[0])).path,
            forward,
        );
        let bwd_chain = map_back(
            &single(provenance_cxx(&backward_results, backward[0])).path,
            backward,
        );
        assert_eq!(fwd_chain, bwd_chain);
        assert_eq!(fwd_chain, [0, 1, 3, 4]);
    }
}
