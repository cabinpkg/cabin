//! Distinguish a joint workspace pre-release request from one that
//! also forces a separate check of the required dependency.

use std::collections::{BTreeMap, BTreeSet};

use cabin_core::{DEFAULT_FEATURE_KEY, Dependency, DependencyKind, Features, PackageName};
use cabin_workspace::{
    PackageGraph,
    selection::{PinActivation, PinSources, local_pin_edge, permits_activation},
};
use vstd::prelude::*;

use super::{
    FactTable, FeatureResolution, FeatureResolverError, RootFeatureRequest, VersionedRequests,
    closure, resolve_build, resolve_roots,
};

type Request<'a> = (&'a PackageName, Option<String>);
type Offered<'a> = (&'a PackageName, Option<&'a str>);
type Expand<'a> = dyn Fn(Offered<'a>) -> Option<Vec<Request<'a>>> + 'a;
type Check<'a> = dyn for<'s> Fn(&[Offered<'s>], &'s Expand<'s>) -> Option<bool> + 'a;

/// Check whether a workspace can request this optional name without
/// requiring its parent separately through the provider. Supply the
/// expanded graph, matching package indices and obligations for the
/// selected revisions plus exactly the local supplies of each probe.
///
/// Only use a separate requirement to discard a pin when we can
/// check every interacting test group. A forwarded feature can have
/// different origins in different groups, even if the requests match.
///
/// The caller checks a shared workspace and provider route whose
/// combined declarations admit the pin but whose mandatory edge alone
/// excludes it. Uncertainty keeps just this compatible claim.
///
/// Verus checks the feature worklists and the final reductions, not the
/// completeness of these probes. Graph projection, feature maps, version matching
/// and source identity are tested against locked consumers in
/// `lockfile_pins`.
pub fn allows_workspace_opt_in(
    graph: &PackageGraph,
    sources: &PinSources<'_>,
    package: usize,
    dependency: &PackageName,
    probe: impl Fn(&BTreeSet<&PackageName>, &Check<'_>) -> Option<bool>,
) -> bool {
    let mut forced = Vec::new();
    let facts = FactTable::new(graph);
    for tests in [false, true] {
        let mut seen = BTreeSet::new();
        for &root in &graph.primary_packages {
            let others = sources.other_primaries(graph, root, dependency, tests);
            let Some(groups) = primary_groups(root, &others) else {
                return allows_joint_request(&forced, true);
            };
            for mut roots in groups {
                roots.sort_unstable();
                if !seen.insert(roots.clone()) {
                    continue;
                }
                let dev = if tests { roots.as_slice() } else { &[] };
                if let Some(separate) =
                    check_scope(&facts, sources, &roots, dev, package, dependency, &probe)
                {
                    forced.push(separate);
                    if !separate {
                        return allows_joint_request(&forced, false);
                    }
                }
            }
        }
    }
    allows_joint_request(&forced, false)
}

/// Single features can provide one another's pre-release opt-ins.
/// Keep the roots and dev supplies fixed while computing those joins.
/// A dev dependency on another primary is available only in a group
/// that actually includes it. Missing names across primaries all
/// trigger the same all-features request.
fn check_scope(
    facts: &FactTable<'_>,
    sources: &PinSources<'_>,
    roots: &[usize],
    dev: &[usize],
    package: usize,
    dependency: &PackageName,
    probe: &impl Fn(&BTreeSet<&PackageName>, &Check<'_>) -> Option<bool>,
) -> Option<bool> {
    let graph = facts.graph;
    if sources.local_index(dependency, dev).is_some() {
        return None;
    }
    let active = dev
        .iter()
        .map(|&i| graph.packages[i].package.name.as_str().to_owned())
        .collect();
    let mut workspace = facts.resolver(None, &active, false);
    workspace.pin_probe = Some((sources, dev));
    let required = &graph.packages[package].package.name;
    let features = distinct_features(
        roots
            .iter()
            .map(|&i| (i, &graph.packages[i].package.features)),
    );
    let mut tried_all = false;
    let mut claims = BTreeSet::new();
    for feature in [None, Some(DEFAULT_FEATURE_KEY)]
        .into_iter()
        .chain(features.into_iter().map(Some))
    {
        let request = RootFeatureRequest {
            include_defaults: false,
            all_features: false,
            explicit_features: feature.into_iter().map(str::to_owned).collect(),
        };
        let result = match resolve_roots(&workspace, roots, &request) {
            Err(FeatureResolverError::UnknownRootFeature { .. }) if !tried_all => {
                tried_all = true;
                let all = RootFeatureRequest {
                    include_defaults: false,
                    all_features: true,
                    explicit_features: BTreeSet::new(),
                };
                resolve_roots(&workspace, roots, &all)
            }
            result => result,
        };
        let Ok(target) = result else { continue };
        let Some((activation, seeds)) = requests(facts, sources, target, dev, package, dependency)
        else {
            continue;
        };
        let separate = probe(&sources.additions(dev), &|offered, expand| {
            requires_parent(&seeds, offered, expand, required, |name| {
                local_supply(
                    sources.local_index(name, dev),
                    graph.root_package,
                    sources.is_patched(name),
                )
            })
        });
        if let Some(separate) = separate {
            claims.insert((separate, activation));
        }
    }
    scope_effect(
        permits_activation(&claims, false),
        permits_activation(&claims, true),
    )
}

/// A named root feature contributes only its entries to dependency
/// activation, including forwarded build requests. Probe equal lists
/// once. Compare every primary, including the ones that lack the name:
/// adding a dev member can change the entries or trigger the fallback
/// to all features. Forwarded requests still use the original names.
fn distinct_features<'a>(
    primaries: impl Iterator<Item = (usize, &'a Features)>,
) -> BTreeSet<&'a str> {
    let mut definitions = BTreeMap::<_, Vec<_>>::new();
    for (primary, features) in primaries {
        for (name, entries) in &features.features {
            definitions
                .entry(name.as_str())
                .or_default()
                .push((primary, entries));
        }
    }
    let mut seen = BTreeSet::new();
    definitions
        .into_iter()
        .filter_map(|(name, entries)| seen.insert(entries).then_some(name))
        .collect()
}

fn requests<'a>(
    facts: &FactTable<'a>,
    sources: &PinSources<'_>,
    target: FeatureResolution,
    dev: &[usize],
    package: usize,
    dependency: &PackageName,
) -> Option<(PinActivation<'a>, [VersionedRequests; 2])> {
    let build = resolve_build(facts, &target, None, None).ok()?;
    let enabled = |i, name: &str| {
        requests_dependency(
            target.is_optional_dep_enabled(i, name),
            build.is_optional_dep_enabled(i, name),
        )
    };
    let activation = sources.pin_activation(
        facts.graph,
        enabled(package, dependency.as_str()),
        target.included.union(&build.included).copied(),
        enabled,
        dev,
    )?;
    // Keep each package name once even when a dormant dev edge
    // requests many features. The worklist unifies the two contexts.
    Some((
        activation,
        [target.versioned_requests, build.versioned_requests],
    ))
}

/// Only reached obligations matter. A missing registry record is opaque.
/// A missing feature on a known version or a registry edge to an
/// unpatched local name rules out this activation.
///
/// Number the offered requests once. Every seed and successor index
/// comes from this table. The callback accepts every offered request,
/// and the verified worklist expands each reached request at most once.
fn requires_parent<'s>(
    seeds: &[VersionedRequests],
    offered: &[Offered<'s>],
    expand: &'s Expand<'s>,
    required: &PackageName,
    supply: impl Fn(&PackageName) -> Supply,
) -> Option<bool> {
    let indices: BTreeMap<_, _> = offered
        .iter()
        .enumerate()
        .map(|(i, &key)| (key, i))
        .collect();
    // A group of features can all request the same long list of child
    // features. Keep one work item per request, even before it is popped.
    let queued = std::cell::RefCell::new(vec![false; offered.len()]);
    let push = |parent, request: Offered<'_>, work: &mut Vec<_>| {
        let index = indices.get(&request).copied();
        let known = index.is_some() || indices.contains_key(&(request.0, None));
        queue_request(
            parent,
            supply(request.0),
            index,
            known,
            &mut queued.borrow_mut(),
            work,
        )
    };
    let mut first = Vec::new();
    for (name, features) in seeds.iter().flatten() {
        push(Supply::Local, (name, None), &mut first).ok()?;
        for feature in features {
            push(Supply::Local, (name, Some(feature)), &mut first).ok()?;
        }
    }
    let follow = |i: usize| {
        let request = offered[i];
        let parent = supply(request.0);
        let mut next = Vec::new();
        for (name, feature) in expand(request).ok_or(())? {
            push(parent, (name, feature.as_deref()), &mut next)?;
        }
        Ok(next)
    };
    let active =
        closure::closure(offered.len(), first, follow).expect("all obligations are numbered");
    probe_effect(&active, indices.get(&(required, None)).copied())
}

verus! {

#[derive(Clone, Copy)]
enum Supply {
    Registry,
    PatchOrRoot,
    Local,
}

fn local_supply(package: Option<usize>, root: Option<usize>, patched: bool) -> (source: Supply)
    ensures
        source is Registry <==> package is None,
        source is PatchOrRoot <==> package is Some && (package == root || patched),
        source is Local <==> package is Some && package != root && !patched,
{
    if package.is_none() {
        Supply::Registry
    } else if package == root || patched {
        Supply::PatchOrRoot
    } else {
        Supply::Local
    }
}

/// A registry parent cannot use an unpatched local, even if a local
/// parent has queued that request. Unknown registry metadata adds no fact.
fn queue_request(
    parent: Supply, child: Supply, index: Option<usize>, known: bool,
    queued: &mut [bool], work: &mut Vec<Result<usize, ()>>,
) -> (result: Result<(), ()>)
    ensures
        result is Ok <==> !(parent is Registry && child is Local)
            && match index {
                Some(i) => i < old(queued)@.len(),
                None => child is Registry && !known,
            },
        match index {
            Some(i) if result is Ok && !old(queued)@[i as int] => {
                &&& final(queued)@ == old(queued)@.update(i as int, true)
                &&& final(work)@ == old(work)@.push(Ok(i))
            },
            _ => final(queued)@ == old(queued)@ && final(work)@ == old(work)@,
        },
{
    if matches!(parent, Supply::Registry) && matches!(child, Supply::Local) {
        return Err(());
    }
    let Some(i) = index else {
        return if matches!(child, Supply::Registry) && !known { Ok(()) } else { Err(()) };
    };
    if i >= queued.len() {
        return Err(());
    }
    if !queued[i] {
        queued[i] = true;
        work.push(Ok(i));
    }
    Ok(())
}

/// Only a valid activation establishes whether the parent is required.
fn probe_effect(active: &Result<Vec<bool>, ()>, parent: Option<usize>) -> (effect: Option<bool>)
    ensures match active {
        Err(_) => effect is None,
        Ok(mask) => effect == Some(match parent {
            Some(i) => i < mask@.len() && mask@[i as int],
            None => false,
        }),
    },
{
    let Ok(mask) = active else { return None; };
    let Some(i) = parent else { return Some(false); };
    Some(i < mask.len() && mask[i])
}

/// The root alone, each partner and both partners together. With
/// more partners this schedule would omit intermediate groups.
fn primary_groups(root: usize, others: &[usize]) -> (scopes: Option<Vec<Vec<usize>>>)
    ensures
        scopes is None <==> others@.len() > 2,
        scopes is Some ==> {
            let groups = scopes.unwrap()@;
            &&& groups.len() == if others@.len() == 2 { 4nat } else { 1 + others@.len() }
            &&& groups[0]@ == seq![root]
            &&& others@.len() >= 1 ==> groups[1]@ == seq![root, others@[0]]
            &&& others@.len() == 2 ==> groups[2]@ == seq![root, others@[1]]
            &&& others@.len() == 2 ==> groups[3]@ == seq![root, others@[0], others@[1]]
        },
{
    if others.len() > 2 {
        return None;
    }
    let mut groups = vec![vec![root]];
    if !others.is_empty() {
        groups.push(vec![root, others[0]]);
    }
    if others.len() == 2 {
        groups.push(vec![root, others[1]]);
        groups.push(vec![root, others[0], others[1]]);
    }
    Some(groups)
}

/// A group with no usable request cannot establish a separate check.
fn scope_effect(usable: bool, independent: bool) -> (effect: Option<bool>)
    ensures effect == (if usable { Some(!independent) } else { None }),
{
    if usable { Some(!independent) } else { None }
}

/// Use the actual edge when available. A graph without dev edges
/// may still contain a test helper as a patch or workspace member.
/// The caller checks manifest identity before pruning.
pub(super) fn chosen_target(
    edge: Option<usize>, dep: &Dependency, patched: bool, local: Option<usize>,
) -> (target: Option<usize>)
    ensures
        target == (if edge.is_some() { edge }
            else if dep.kind is Dev && (dep.source is Path || (dep.source is Version && patched)) {
                local
            } else {
                None
            }),
{
    if edge.is_some() {
        return edge;
    }
    if matches!(dep.kind, DependencyKind::Dev) && local_pin_edge(dep, patched) {
        local
    } else {
        None
    }
}

fn requests_dependency(target: bool, build: bool) -> (requested: bool)
    ensures requested == (target || build),
{
    target || build
}

/// Keep a compatible dormant declaration and any joint request we
/// cannot rule out, including unexamined combinations of test members.
fn allows_joint_request(forced: &[bool], incomplete: bool) -> (allow: bool)
    ensures allow == (incomplete || forced@.len() == 0 || forced@.contains(false)),
{
    incomplete || forced.is_empty() || forced.contains(&false)
}

} // verus!

#[test]
fn pin_probe_groups_only_features_with_the_same_effect_on_every_primary() {
    let mut root = Features::default();
    for i in 0..512 {
        root.features.insert(format!("unused{i}"), Vec::new());
    }
    let mut member = Features::default();
    member.features.insert("unused0".into(), Vec::new());
    for name in ["unused1", "unused2"] {
        member.features.insert(name.into(), vec!["dep:fork".into()]);
    }
    let cases = distinct_features([(0, &root), (1, &member)].into_iter());
    assert_eq!(cases.len(), 3);
    assert!(cases.contains("unused0"));
    assert!(cases.contains("unused1") ^ cases.contains("unused2"));
    assert!(
        cases
            .iter()
            .any(|name| !member.features.contains_key(*name))
    );
}

#[test]
fn pin_probe_queues_shared_children_once_and_still_checks_every_edge() {
    use Supply::{Local, Registry};

    let mut queued = [false; 64];
    let mut work = Vec::new();
    for _ in 0..64 {
        for i in 0..64 {
            queue_request(Local, Local, Some(i), true, &mut queued, &mut work).unwrap();
        }
    }
    assert_eq!(work, (0..64).map(Ok).collect::<Vec<_>>());
    assert!(queue_request(Registry, Local, Some(0), true, &mut queued, &mut work).is_err());
}

#[test]
fn pin_probe_only_expands_reached_obligations() {
    use std::cell::Cell;

    let fmt = PackageName::new("fmt").unwrap();
    let fork = PackageName::new("fork").unwrap();
    let extra = (&fmt, Some("extra"));
    let dormant = PackageName::new("d".repeat(4096)).unwrap();
    let features: Vec<_> = (0..256).map(|i| format!("unused{i}")).collect();
    let mut offered = vec![(&fmt, None), extra, (&fork, None), (&dormant, None)];
    offered.extend(features.iter().map(|f| (&dormant, Some(f.as_str()))));
    let count = Cell::new(0);
    let expand = |request: Offered<'_>| {
        count.set(count.get() + 1);
        assert_ne!(request.0, &dormant);
        Some(if request == extra {
            vec![(&fork, None)]
        } else {
            Vec::new()
        })
    };
    let unknown = PackageName::new("u".repeat(4096)).unwrap();
    let target = VersionedRequests::from([(fmt.clone(), BTreeSet::from(["extra".to_owned()]))]);
    let mut build = target.clone();
    build.insert(unknown, features.iter().cloned().collect());
    let seeds = [target, build];
    assert_eq!(
        requires_parent(&seeds, &offered, &expand, &fork, |_| Supply::Registry),
        Some(true)
    );
    assert_eq!(count.get(), 3);
}
