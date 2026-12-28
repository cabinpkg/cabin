//! Which lockfile entries outlive a run that did not select them.

use vstd::prelude::*;

verus! {

/// Where a run takes the package of a name from.
#[derive(Debug, Clone, Copy)]
pub enum Supply {
    /// The registry, in a version that this run selected.
    Registry,
    /// A workspace member, a path dependency or a patch.
    Local,
    /// Nowhere: the run does not need it.
    Unused,
}

/// A local manifest, a step in feature activation or an entry of
/// the previous lockfile. Each walk uses its own indices.
#[derive(Debug)]
pub struct PinNode {
    /// Local declarations can reach any local manifest. Old registry
    /// edges stop at a selected version or a local override.
    pub eligible: bool,
    /// Each potential root contributes a reason to start here. For
    /// pins, one per requirement, recording whether the version fits.
    pub requirements: Vec<bool>,
    pub dependencies: Vec<usize>,
}

pub open spec fn is_left_out(entry: PinNode) -> bool {
    entry.eligible && entry.requirements@.len() > 0
}

/// Old pins start with no known requirements. The caller indexes
/// dependencies in the same lockfile, ignoring unlisted names.
pub fn locked_entry(supply: Supply, dependencies: Vec<usize>) -> (node: PinNode)
    ensures
        node.eligible == (supply is Unused),
        node.requirements@.len() == 0,
        node.dependencies == dependencies,
{
    PinNode {
        eligible: matches!(supply, Supply::Unused),
        requirements: Vec::new(),
        dependencies,
    }
}

/// A registry edge links to a local package only via a patch. A
/// successful solve has already selected each mandatory edge, even
/// if enabling its optional sibling would rule the fork out. For an
/// optional-only name the caller checks the joint version requirement.
pub fn registry_pin_source(
    patched: bool, normal_optional: Option<bool>, build_optional: Option<bool>, fits: bool,
) -> (source: bool)
    ensures source == (patched && (normal_optional == Some(false) || build_optional == Some(false) || fits)),
{
    patched && (matches!(normal_optional, Some(false)) || matches!(build_optional, Some(false)) || fits)
}

/// The loader reads dormant forks too. They cannot start a walk by
/// themselves, even when an unrelated package mentions a local name.
pub(super) fn local_manifest(start: bool, dependencies: Vec<usize>) -> (node: PinNode)
    ensures
        node.eligible,
        root(node) == start,
        node.dependencies == dependencies,
{
    PinNode { eligible: true, requirements: vec![start], dependencies }
}

pub(super) struct LocalRoutes {
    pub workspace: bool,
    pub resolver_root: bool,
    pub provider: bool,
}

/// Local patches must meet every active version requirement. A path
/// adds an exact version comparator in resolver metadata only. Thus a
/// path can opt a sibling into a pre-release there, but cannot do so in
/// the version requirements collected directly from the workspace.
pub(super) fn local_routes(
    patched: bool, path: bool, combined: Option<bool>, individual: &[bool], mixed: bool,
) -> (routes: LocalRoutes)
    ensures
        routes.workspace == (if patched { !individual@.contains(false) }
            else { path && combined != Some(false) }),
        routes.resolver_root == (!patched && combined == Some(true)),
        routes.provider == (if patched { !individual@.contains(false) }
            else if path && combined is Some { mixed } else { combined != Some(false) }),
{
    let fits = !individual.contains(&false);
    let compatible = !matches!(combined, Some(false));
    LocalRoutes {
        workspace: if patched { fits } else { path && compatible },
        resolver_root: !patched && matches!(combined, Some(true)),
        provider: if patched { fits } else if path && combined.is_some() { mixed } else { compatible },
    }
}

/// How a loaded manifest can contribute a declaration to the lockfile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinSource {
    Workspace,
    Shared,
    Provider,
    DormantPatch,
    Unreachable,
}

/// When the workspace and provider can both reach this package,
/// its actual feature requests determine if they must do so together.
pub(super) fn pin_source(workspace: bool, provider: bool, via_patch: bool) -> (source: PinSource)
    ensures
        source is Workspace <==> workspace && !provider,
        source is Shared <==> workspace && provider,
        source is Provider <==> !workspace && provider,
        source is DormantPatch <==> !workspace && !provider && via_patch,
        source is Unreachable <==> !workspace && !provider && !via_patch,
{
    match (workspace, provider) {
        (true, false) => PinSource::Workspace,
        (true, true) => PinSource::Shared,
        (false, true) => PinSource::Provider,
        _ if via_patch => PinSource::DormantPatch,
        _ => PinSource::Unreachable,
    }
}

/// Only the root and workspace members activate dev dependencies.
pub fn dependency_applies(dev: bool, by_primary: bool) -> (applies: bool)
    ensures applies == (dev ==> by_primary),
{
    !dev || by_primary
}

/// Requirements that can apply together for one local package and
/// dependency name. A feature enables both optional kinds at once.
/// Its mandatory sibling, if any, can also apply without it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PinGroup {
    Required,
    Enabled,
    Dev,
}

/// Only test selections of members outside the excluded set can
/// contribute dev declarations for this registry pin.
pub(super) fn activates_dev(
    primary: bool, index: usize, excluded: &[usize],
) -> (activate: bool)
    ensures activate == (primary && !excluded@.contains(index)),
{
    primary && !excluded.contains(&index)
}

/// A local package is preloaded (no owners) or supplied by at
/// least one test selection that does not supply the pin itself.
pub(super) fn available(owners: &[usize], excluded: &[usize]) -> (found: bool)
    ensures
        found == (owners@.len() == 0 || exists|i: int| 0 <= i < owners@.len()
                && !excluded@.contains(#[trigger] owners@[i])),
{
    for owner in it: owners
        invariant
            forall|i: int| 0 <= i < it.index() ==> excluded@.contains(#[trigger] owners@[i]),
    {
        if !excluded.contains(owner) {
            assert(!excluded@.contains(owners@[it.index()]));
            return true;
        }
    }
    owners.is_empty()
}

/// A dev path supplies a name for any selection that includes its owner.
pub(super) fn supplied(dev: &[usize], owners: &[usize]) -> (local: bool)
    ensures local == (owners@.len() == 0 ||
        exists|i: int| 0 <= i < owners@.len() && dev@.contains(#[trigger] owners@[i])),
{
    for owner in it: owners
        invariant
            forall|i: int| 0 <= i < it.index() ==> !dev@.contains(#[trigger] owners@[i]),
    {
        if dev.contains(owner) {
            assert(dev@.contains(owners@[it.index()]));
            return true;
        }
    }
    owners.is_empty()
}

pub(super) fn version_reference(dep: &cabin_core::Dependency) -> (versioned: bool)
    ensures versioned == (dep.source is Version),
{
    matches!(dep.source, cabin_core::DependencySource::Version(_))
}

/// The local pin graph contains paths and patches only. Restore these
/// edges from declarations when the loader left dev edges inactive.
pub fn local_pin_edge(dep: &cabin_core::Dependency, patched: bool) -> (local: bool)
    ensures local == (dep.source is Path || (patched && dep.source is Version)),
{
    matches!(dep.source, cabin_core::DependencySource::Path(_)) || (patched && version_reference(dep))
}

/// A partner can supply a pre-release opt-in in either mode. Other
/// interactions require test dependencies and a dev selection.
pub(super) fn other_primary(
    root: usize, member: usize, local: Option<usize>, tests: bool,
    donor: bool, interacting: bool, deps: &[cabin_core::Dependency],
) -> (consider: bool)
    ensures
        consider == (root != member && local is None && (donor ||
            (tests && interacting && exists|i: int| 0 <= i < deps@.len() && (#[trigger] deps@[i]).kind is Dev))),
{
    root != member && local.is_none() &&
        (donor || (tests && interacting && super::dev::declares_dev(deps)))
}

/// A local name supplied by this test group replaces a registry
/// version, even when the ordinary update selected that version.
pub(super) fn active_version<'a, V>(local: Option<&'a V>, registry: Option<&'a V>) -> (value: Option<&'a V>)
    ensures value == if local is Some { local } else { registry },
{
    match local {
        Some(v) => Some(v),
        None => registry,
    }
}

/// The same workspace may supply a pre-release opt-in from another
/// request. This only helps when the comparators themselves match.
/// A patch must satisfy every declaration on its own.
#[derive(Clone, Copy)]
pub(super) enum Admission {
    Rejected,
    Direct,
    Offers,
    Needs,
}

/// `joint` is present exactly for a pre-release with a potential
/// opt-in. Its value says whether the joined comparators fit.
pub(super) fn admission(
    patched: bool, direct: bool, joint: Option<bool>,
) -> (result: Admission)
    ensures
        result is Rejected <==> !direct && (patched || joint != Some(true)),
        result is Direct <==> direct && (patched || joint is None),
        result is Offers <==> direct && !patched && joint is Some,
        result is Needs <==> !direct && !patched && joint == Some(true),
{
    if patched || joint.is_none() {
        if direct { Admission::Direct } else { Admission::Rejected }
    } else if direct {
        Admission::Offers
    } else if matches!(joint, Some(true)) {
        Admission::Needs
    } else {
        Admission::Rejected
    }
}

pub(super) fn contributes(enabled: bool, donor: bool) -> (include: bool)
    ensures include == (enabled || donor),
{
    enabled || donor
}

/// A request that needs a separate provider check cannot supply
/// an opt-in to an independent workspace activation.
pub(super) fn usable_request(separate: bool, independent: bool) -> (include: bool)
    ensures include == !(independent && separate),
{
    !(independent && separate)
}

/// `source` is the route with all dev edges from excluded members
/// disabled. Also check the declaring member's own dev activation.
pub(super) fn claim_source(
    source: PinSource, parent: usize, group: PinGroup, excluded: &[usize],
) -> (claim: PinSource)
    ensures
        claim == (if group is Dev && excluded@.contains(parent) {
            PinSource::Unreachable
        } else {
            source
        }),
{
    if matches!(group, PinGroup::Dev) && excluded.contains(&parent) {
        PinSource::Unreachable
    } else {
        source
    }
}

/// Only a pre-release can require an optional sibling's opt-in.
/// Check actual requests when both routes can reach the declaration.
pub fn needs_feature_check(
    source: PinSource, group: PinGroup, eligible: bool, required: Option<bool>, fits: bool, prerelease: bool,
) -> (check: bool)
    ensures check == (source is Shared && group is Enabled && eligible && required == Some(false)
        && fits && prerelease),
{
    matches!(source, PinSource::Shared) && matches!(group, PinGroup::Enabled)
        && eligible && matches!(required, Some(false)) && fits && prerelease
}

/// Workspace declarations can opt into a pre-release jointly. A
/// package also required by the provider must pass the resolver's
/// separate mandatory constraint. In that case the required group alone
/// decides whether the pin can stay, even for a bare wildcard.
pub fn pin_group_matches(
    group: PinGroup, workspace: bool, has_required: bool, satisfies: bool,
) -> (accepts: bool)
    ensures accepts == (satisfies && ((group is Enabled && has_required) ==> workspace)),
{
    satisfies && (!matches!(group, PinGroup::Enabled) || !has_required || workspace)
}

/// Resolver metadata excludes dev edges. Check the mandatory group
/// separately even when activating its optional sibling would help.
pub(super) fn provider_edge(group: PinGroup, required: bool, fits: bool) -> (edge: bool)
    ensures edge == (!(group is Dev) && fits && !((group is Enabled) && required)),
{
    !matches!(group, PinGroup::Dev) && pin_group_matches(group, false, required, fits)
}

/// Group each normal or build dependency by which feature activates it.
pub(super) fn pin_group_includes(group: PinGroup, dev: bool, optional: bool) -> (include: bool)
    ensures include == (if dev {
        group is Dev
    } else {
        group is Enabled || (group is Required && !optional)
    }),
{
    match group {
        PinGroup::Required => !dev && !optional,
        PinGroup::Enabled => !dev,
        PinGroup::Dev => dev,
    }
}

/// Whether the run did not read the manifest of a path dependency that
/// applies, as a build does with a dev one.  `loaded` says of each
/// whether it did.
fn leaves_manifest_unread(loaded: &[bool]) -> (unread: bool)
    ensures unread == exists|i: int| 0 <= i < loaded@.len() && !#[trigger] loaded@[i],
{
    let mut i = 0;
    while i < loaded.len()
        invariant
            i <= loaded@.len(),
            forall|j: int| 0 <= j < i ==> #[trigger] loaded@[j],
        decreases loaded.len() - i,
    {
        if !loaded[i] {
            assert(!loaded@[i as int]);
            return true;
        }
        i += 1;
    }
    false
}

/// Whether the run left a locked dependency out, as a build does with dev
/// and disabled optional dependencies.
fn leaves_one_out(entries: &[PinNode]) -> (found: bool)
    ensures
        found == exists|i: int| 0 <= i < entries@.len() && is_left_out(#[trigger] entries@[i]),
{
    let mut i = 0;
    while i < entries.len()
        invariant
            i <= entries@.len(),
            forall|j: int| 0 <= j < i ==> !is_left_out(#[trigger] entries@[j]),
        decreases entries.len() - i,
    {
        if entries[i].eligible && !entries[i].requirements.is_empty() {
            assert(is_left_out(entries@[i as int]));
            return true;
        }
        i += 1;
    }
    false
}

/// A compatible omitted pin or a starting manifest.
pub open spec fn root(entry: PinNode) -> bool {
    entry.eligible && entry.requirements@.contains(true)
}

pub open spec fn follows(entries: Seq<PinNode>, i: int, j: usize) -> bool {
    &&& 0 <= i < entries.len()
    &&& entries[i].dependencies@.contains(j)
    &&& j < entries.len()
    &&& entries[j as int].eligible
}

/// A path and a version declaration may require another workspace
/// declaration to opt into a pre-release. Both declaring manifests
/// must be reachable. Neither can activate a disconnected fork alone.
pub struct WorkspaceJoin {
    pub target: usize,
    pub paths: Vec<usize>,
    pub versions: Vec<usize>,
}

/// In an activation chain, both the previous step and a donor
/// for this pre-release must be present.
pub(super) fn activation_step(from: usize, target: usize, donor: usize) -> (step: WorkspaceJoin)
    ensures
        step.target == target,
        step.paths@ == seq![from],
        step.versions@ == seq![donor],
{
    WorkspaceJoin { target, paths: vec![from], versions: vec![donor] }
}

/// Entry 1 is the requested dependency. Donating an opt-in alone
/// must not claim that dependency.
pub(super) fn finish_activation(edges: &mut Vec<usize>, requested: bool)
    ensures final(edges)@ == if requested { old(edges)@.push(1usize) } else { old(edges)@ },
{
    if requested {
        edges.push(1);
    }
}

pub(super) fn path_needs_opt_in(path: bool, routes: &LocalRoutes) -> (needs: bool)
    ensures needs == (path && !routes.workspace && routes.provider),
{
    path && !routes.workspace && routes.provider
}

pub open spec fn active(sources: Seq<usize>, mask: Seq<bool>) -> bool {
    exists|k: int| 0 <= k < sources.len() && #[trigger] sources[k] < mask.len()
        && mask[sources[k] as int]
}

fn has_source(sources: &[usize], mask: &[bool]) -> (found: bool)
    ensures found == active(sources@, mask@),
{
    for i in it: sources
        invariant
            forall|k: int| 0 <= k < it.index() && #[trigger] sources@[k] < mask@.len()
                ==> !mask@[sources@[k] as int],
    {
        if *i < mask.len() && mask[*i] {
            assert(sources@[it.index()] == *i);
            return true;
        }
    }
    false
}

pub open spec fn subset(small: Seq<WorkspaceJoin>, large: Seq<WorkspaceJoin>) -> bool {
    forall|i: int| 0 <= i < small.len() ==> large.contains(#[trigger] small[i])
}

/// A subset can supply all its own opt-ins if each opt-in has a
/// reachable source even when only these mixed paths are admitted.
pub open spec fn supported(entries: Seq<PinNode>, all: Seq<WorkspaceJoin>, part: Seq<WorkspaceJoin>) -> bool {
    &&& subset(part, all)
    &&& forall|mask: Seq<bool>| #[trigger] closed(entries, part, mask)
        ==> forall|i: int| 0 <= i < part.len() ==> active((#[trigger] part[i]).versions@, mask)
}

proof fn lemma_supported_survives(
    entries: Seq<PinNode>, all: Seq<WorkspaceJoin>, kept: Seq<WorkspaceJoin>, mask: Seq<bool>, k: int,
)
    requires
        0 <= k < kept.len(),
        closed(entries, kept, mask),
        !active(kept[k].versions@, mask),
        forall|part: Seq<WorkspaceJoin>| #[trigger] supported(entries, all, part) ==> subset(part, kept),
    ensures
        forall|part: Seq<WorkspaceJoin>| #[trigger] supported(entries, all, part) ==> subset(part, kept.remove(k)),
{
    assert forall|part: Seq<WorkspaceJoin>| #[trigger] supported(entries, all, part)
        implies subset(part, kept.remove(k)) by {
        assert(subset(part, kept));
        assert forall|i: int| 0 <= i < part.len() && enabled(#[trigger] part[i], mask)
            implies mask[part[i].target as int] by {
            let j = kept.index_of(part[i]);
            assert(kept[j] == part[i]);
            assert(enabled(kept[j], mask));
        }
        assert(closed(entries, part, mask));
        assert forall|i: int| 0 <= i < part.len() implies kept.remove(k).contains(#[trigger] part[i]) by {
            assert(active(part[i].versions@, mask));
            let j = kept.index_of(part[i]);
            assert(kept[j] == part[i]);
            assert(j != k);
            let next = if j < k { j } else { j - 1 };
            assert(kept.remove(k)[next] == part[i]);
        }
    }
}

/// Start with every structurally possible path. Two optional paths
/// can supply each other's version opt-in. Remove a path group only
/// after no declaring package can supply its opt-in. Removing paths
/// can only shrink the reachable set. Every supported subset survives.
pub(super) fn workspace_reachable(entries: &[PinNode], joins: Vec<WorkspaceJoin>) -> (mask: Vec<bool>)
    ensures
        mask@.len() == entries@.len(),
        exists|kept: Seq<WorkspaceJoin>|
            #[trigger] closed(entries@, kept, mask@)
            && (forall|part: Seq<WorkspaceJoin>| #[trigger] supported(entries@, joins@, part) ==> subset(part, kept))
            && subset(kept, joins@)
            && (forall|i: int| 0 <= i < kept.len() ==> active((#[trigger] kept[i]).versions@, mask@))
            && (forall|i: int| 0 <= i < mask@.len() && #[trigger] mask@[i] ==> needed(entries@, kept, i)),
{
    let mut kept = joins;
    loop
        invariant
            subset(kept@, joins@),
            forall|part: Seq<WorkspaceJoin>| #[trigger] supported(entries@, joins@, part) ==> subset(part, kept@),
        decreases kept.len(),
    {
        let mask = reachable(entries, &kept);
        let Some(k) = missing_opt_in(&kept, &mask) else {
            proof {
                assert(closed(entries@, kept@, mask@));
            }
            return mask;
        };
        let ghost before = kept@;
        proof { lemma_supported_survives(entries@, joins@, before, mask@, k as int); }
        kept.remove(k);
        assert forall|i: int| 0 <= i < kept@.len() implies joins@.contains(#[trigger] kept@[i]) by {
            let j = if i < k { i } else { i + 1 };
            assert(before[j] == kept@[i]);
        };
    }
}

fn missing_opt_in(joins: &[WorkspaceJoin], mask: &[bool]) -> (next: Option<usize>)
    ensures
        next is None ==> forall|k: int| 0 <= k < joins@.len()
            ==> active((#[trigger] joins@[k]).versions@, mask@),
        next matches Some(k) ==> k < joins@.len() && !active(joins@[k as int].versions@, mask@),
{
    for (k, join) in it: joins.iter().enumerate()
        invariant
            forall|j: int| 0 <= j < it.index() ==> active((#[trigger] joins@[j]).versions@, mask@),
    {
        if !has_source(&join.versions, mask) {
            return Some(k);
        }
    }
    None
}

pub open spec fn enabled(join: WorkspaceJoin, mask: Seq<bool>) -> bool {
    &&& join.target < mask.len()
    &&& active(join.paths@, mask)
}

pub open spec fn joined(joins: Seq<WorkspaceJoin>, mask: Seq<bool>) -> bool {
    forall|k: int| 0 <= k < joins.len() && enabled(#[trigger] joins[k], mask)
        ==> mask[joins[k].target as int]
}

fn next_join(joins: &[WorkspaceJoin], mask: &[bool]) -> (next: Option<usize>)
    ensures
        next is None ==> joined(joins@, mask@),
        next matches Some(k) ==> k < joins@.len() && enabled(joins@[k as int], mask@)
            && !mask@[joins@[k as int].target as int],
{
    for (k, join) in it: joins.iter().enumerate()
        invariant
            forall|j: int| 0 <= j < it.index() && enabled(#[trigger] joins@[j], mask@)
                ==> mask@[joins@[j].target as int],
    {
        if join.target < mask.len() && !mask[join.target] && has_source(&join.paths, mask)
        {
            return Some(k);
        }
    }
    None
}

pub open spec fn closed(entries: Seq<PinNode>, joins: Seq<WorkspaceJoin>, mask: Seq<bool>) -> bool {
    &&& joined(joins, mask)
    &&& mask.len() == entries.len()
    &&& forall|i: int| 0 <= i < entries.len() && root(#[trigger] entries[i]) ==> mask[i]
    &&& forall|i: int, j: usize| #[trigger] follows(entries, i, j) && mask[i] ==> mask[j as int]
}

pub open spec fn needed(entries: Seq<PinNode>, joins: Seq<WorkspaceJoin>, i: int) -> bool {
    forall|mask: Seq<bool>| #[trigger] closed(entries, joins, mask) ==> mask[i]
}

spec fn marked(entries: Seq<PinNode>, joins: Seq<WorkspaceJoin>, mask: Seq<bool>, queue: Seq<usize>) -> bool {
    &&& mask.len() == entries.len()
    &&& queue.no_duplicates()
    &&& forall|i: int| 0 <= i < queue.len() ==> #[trigger] queue[i] < entries.len()
    &&& forall|i: usize| #[trigger] queue.contains(i) <==> i < mask.len() && mask[i as int]
    &&& forall|i: int| 0 <= i < mask.len() && #[trigger] mask[i] ==> needed(entries, joins, i)
}

proof fn lemma_mark(
    entries: Seq<PinNode>, joins: Seq<WorkspaceJoin>, mask: Seq<bool>, queue: Seq<usize>, i: usize,
)
    requires
        marked(entries, joins, mask, queue), i < entries.len(), !mask[i as int], needed(entries, joins, i as int),
    ensures
        marked(entries, joins, mask.update(i as int, true), queue.push(i)),
{
    crate::topo::lemma_distinct_push(queue, i);
    let next = mask.update(i as int, true);
    assert forall|j: usize| #[trigger] queue.push(i).contains(j) <==> j < next.len() && next[j as int] by {
        vstd::seq_lib::lemma_seq_contains_after_push(queue, i, j);
    }
}

/// The union of declarations can be cyclic, e.g. two members may
/// test against one another. Queue each entry just once and compute
/// the least closed set without recursing on the length of the chain.
pub(super) fn reachable(entries: &[PinNode], joins: &[WorkspaceJoin]) -> (mask: Vec<bool>)
    ensures
        closed(entries@, joins@, mask@),
        forall|i: int| 0 <= i < mask@.len() && #[trigger] mask@[i] ==> needed(entries@, joins@, i),
{
    let mut mask = vec![false; entries.len()];
    let mut queue = Vec::new();
    for (i, entry) in it: entries.iter().enumerate()
        invariant
            marked(entries@, joins@, mask@, queue@),
            forall|j: int| 0 <= j < it.index() && root(#[trigger] entries@[j]) ==> mask@[j],
            forall|j: int| it.index() <= j < entries@.len() ==> !#[trigger] mask@[j],
    {
        if entry.eligible && entry.requirements.contains(&true) {
            proof {
                assert(root(entries@[i as int]));
                assert(needed(entries@, joins@, i as int));
                lemma_mark(entries@, joins@, mask@, queue@, i);
            }
            mask.set(i, true);
            queue.push(i);
        }
    }
    let mut pos = 0;
    loop
        invariant
            pos <= queue@.len(),
            marked(entries@, joins@, mask@, queue@),
            forall|j: int| 0 <= j < entries@.len() && root(#[trigger] entries@[j]) ==> mask@[j],
            forall|k: int, j: usize| 0 <= k < pos && #[trigger] follows(entries@, queue@[k] as int, j)
                ==> mask@[j as int],
        decreases entries.len() - pos,
    {
        if pos == queue.len() {
            // Follow the mixed paths once the ordinary edges are exhausted.
            let Some(k) = next_join(joins, &mask) else {
                proof {
                    assert(joined(joins@, mask@));
                    assert forall|i: int, j: usize| #[trigger] follows(entries@, i, j)
                        && mask@[i] implies mask@[j as int] by {
                        assert(queue@.contains(i as usize));
                        let k = queue@.index_of(i as usize);
                        assert(k < pos);
                        assert(queue@[k] == i);
                    }
                }
                return mask;
            };
            let j = joins[k].target;
            proof {
                let join = joins@[k as int];
                assert forall|other: Seq<bool>| #[trigger] closed(entries@, joins@, other)
                    implies other[j as int] by {
                    assert(active(join.paths@, other));
                    assert(enabled(joins@[k as int], other));
                }
                lemma_mark(entries@, joins@, mask@, queue@, j);
            }
            mask.set(j, true);
            queue.push(j);
        }
        proof {
            crate::topo::lemma_distinct_bounded(queue@, entries.len());
        }
        let i = queue[pos];
        assert(queue@.contains(i));
        let deps = &entries[i].dependencies;
        for j in it: deps
            invariant
                pos < queue@.len(),
                queue@[pos as int] == i,
                i < entries@.len(),
                deps@ == entries@[i as int].dependencies@,
                marked(entries@, joins@, mask@, queue@),
                mask@[i as int],
                forall|j: int| 0 <= j < entries@.len() && root(#[trigger] entries@[j]) ==> mask@[j],
                forall|p: int, j: usize| 0 <= p < pos && #[trigger] follows(entries@, queue@[p] as int, j)
                    ==> mask@[j as int],
                forall|p: int| 0 <= p < it.index() && follows(entries@, i as int, #[trigger] deps@[p])
                    ==> mask@[deps@[p] as int],
        {
            let j = *j;
            if j < entries.len() && entries[j].eligible && !mask[j] {
                proof {
                    assert(deps@.contains(j));
                    assert(follows(entries@, i as int, j));
                    assert(needed(entries@, joins@, j as int));
                    lemma_mark(entries@, joins@, mask@, queue@, j);
                }
                mask.set(j, true);
                queue.push(j);
            }
        }
        assert forall|j: usize| #[trigger] follows(entries@, i as int, j) implies mask@[j as int] by {
            let k = deps@.index_of(j);
            assert(deps@[k] == j);
        }
        pos += 1;
    }
}

/// The lockfile omits edges to local supplies. A kept registry pin
/// can therefore reach any patch, even one no visible edge reaches.
/// Call this before adding requirements from those disconnected forks.
pub fn consider_disconnected_patches(entries: &[PinNode]) -> (consider: bool)
    ensures
        consider == (exists|i: int| 0 <= i < entries@.len() && root(#[trigger] entries@[i])),
{
    let mut i = 0;
    while i < entries.len()
        invariant
            i <= entries@.len(),
            forall|j: int| 0 <= j < i ==> !root(#[trigger] entries@[j]),
        decreases entries.len() - i,
    {
        let entry = &entries[i];
        if entry.eligible && entry.requirements.contains(&true) {
            assert(root(entries@[i as int]));
            return true;
        }
        i += 1;
    }
    false
}

/// Other runs can depend on any old record when a workspace member or an
/// applicable path manifest is missing. Ordinary runs also preserve the
/// whole remainder when they leave a locked declaration out. An update
/// with full coverage follows the old edges of compatible omitted pins.
#[derive(Debug)]
pub enum Retention {
    All,
    Reachable(Vec<bool>),
}

pub fn keeps_unselected_entries(
    partial: bool, updating: bool, loaded: &[bool], entries: &[PinNode],
) -> (retention: Retention)
    ensures
        retention is All <==> partial
            || (exists|i: int| 0 <= i < loaded@.len() && !#[trigger] loaded@[i])
            || (!updating && exists|i: int| 0 <= i < entries@.len() && is_left_out(#[trigger] entries@[i])),
        retention matches Retention::Reachable(mask) ==> {
            &&& closed(entries@, seq![], mask@)
            &&& forall|i: int| 0 <= i < mask@.len() && #[trigger] mask@[i] ==> needed(entries@, seq![], i)
        },
{
    if partial || leaves_manifest_unread(loaded) || (!updating && leaves_one_out(entries)) {
        Retention::All
    } else {
        let none: &[WorkspaceJoin] = &[];
        assert(none@ =~= seq![]);
        Retention::Reachable(reachable(entries, none))
    }
}

/// Partial selection preserves all other entries. An empty remainder
/// cannot contribute a pin. In both cases skip reading dev manifests.
pub fn inspects_omitted(complete: bool, omitted: bool) -> (inspect: bool)
    ensures inspect == (complete && omitted),
{
    complete && omitted
}

/// Called only when a full selection leaves at least one pin out.
pub fn needs_dev_path(updating: bool, dep: &cabin_core::Dependency) -> (needed: bool)
    ensures needed == (updating && dep.kind is Dev && dep.source is Path),
{
    updating && matches!(dep.kind, cabin_core::DependencyKind::Dev)
        && matches!(dep.source, cabin_core::DependencySource::Path(_))
}

/// Use the previous lockfile's indices and the supplies used to
/// project its entries. A newly resolved registry version always wins.
pub fn entry_stays(retention: &Retention, i: usize, supply: Supply) -> (stays: bool)
    ensures
        stays == (!(supply is Registry) && match retention {
            Retention::All => true,
            Retention::Reachable(mask) => i < mask@.len() && mask@[i as int],
        }),
{
    !matches!(supply, Supply::Registry) && match retention {
        Retention::All => true,
        Retention::Reachable(mask) => i < mask.len() && mask[i],
    }
}

/// Reconcile previously listed edges only when pruning. In
/// particular, a local override no longer has a lockfile entry.
pub fn keeps_edge(retention: &Retention, supply: Supply, stays: bool) -> (keep: bool)
    ensures keep == (retention is All || supply is Registry || (supply is Unused && stays)),
{
    matches!(retention, Retention::All) || lists_dependency(supply, stays, true)
}

/// Whether the entry of a selected package lists a dependency it declares:
/// when the run selects that too, or keeps its old entry (`stays`) and
/// the package's old entry `listed` it.  So a run neither takes back
/// what another one listed nor makes the lockfile stale for it.
pub fn lists_dependency(supply: Supply, stays: bool, listed: bool) -> (lists: bool)
    ensures lists == (supply is Registry || (supply is Unused && stays && listed)),
{
    match supply {
        Supply::Registry => true,
        Supply::Local => false,
        Supply::Unused => stays && listed,
    }
}

} // verus!
