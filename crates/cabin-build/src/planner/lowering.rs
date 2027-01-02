#[verus_verify]
mod interface;
#[verus_verify]
mod names;
#[verus_verify]
mod walk;

pub(super) use names::SystemNames;

use crate::ModuleExport;
use crate::error::BuildError;
use crate::{CompileCommand, LibraryExport, PlannedStandardError, StandardViolation};
use cabin_core::standard_compatibility::sees;
use cabin_core::{ResolvedToolchain, SourceLanguage, Target, TargetKind, macro_name};
#[cfg(verus_only)]
use cabin_driver::lower::{compile_argv_words, compile_lowerable, words};
use cabin_driver::{CompileAction, Dialect, PchUse, compile_argv};
use cabin_workspace::PackageGraph;
#[cfg(verus_only)]
use cabin_workspace::topo::{
    in_bounds, is_cycle, is_edge, lemma_reversed_order, postorder, reached, roots_in_bounds,
};
use cabin_workspace::topo::{postorder_from, topological_order};
use camino::{Utf8Component, Utf8Path, Utf8PathBuf};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::hash::{hash_map_get_ensures, hash_map_insert_ensures};

use super::compile::{ByReader, Interface, has_own_interface};
use super::link::objective_c_argument;
use super::sources::{conflict_object, target_sources};
use super::{
    PlanRequest, PreparedAssembly, PreparedSource, SystemTargetInterface, TargetDepEdge, TargetId,
    find_target, format_target_id, lookup_target, settings,
};

/// Resolve one declared `deps` entry into a graph edge.  The alias
/// forms (`foo` as a same-package target or as a dependency
/// package's library-like target) resolve *before* the declared
/// visibility is attached, so the recorded edge always names the
/// concrete (package, target) and downstream code never sees
/// pre-alias names.
pub(super) fn resolve_target_dep_edge(
    decl: &cabin_core::TargetDep,
    consumer: &TargetId,
    dev_deps_visible: bool,
    req: &PlanRequest<'_>,
) -> Result<TargetDepEdge, BuildError> {
    let to = resolve_target_dep(&decl.reference, consumer, dev_deps_visible, req)?;
    let left_out = crate::standard_compat::left_out(consumer, &to, req)?;
    Ok(TargetDepEdge {
        to,
        public: decl.public,
        left_out,
    })
}

pub(super) fn resolve_target_dep(
    raw: &str,
    consumer: &TargetId,
    dev_deps_visible: bool,
    req: &PlanRequest<'_>,
) -> Result<TargetId, BuildError> {
    let (graph, platform) = (req.graph, &req.platform);
    let pkg_idx = consumer.0;
    let pkg = &graph.packages[pkg_idx];

    // Cross-package target lookups see Normal-kind dependency
    // edges, plus Dev-kind edges when the referencing target is a
    // dev-only kind (`test` / `example`) of the target context, each
    // active on the platform being built for and, when optional,
    // enabled for this package in this plan's context: another
    // consumer or the other context reaching the same package
    // activates nothing here.  Dev
    // edges only exist in the graph when the command had the loader
    // activate them for the owning package, one of the selected ones,
    // so any other plan never resolves through them.
    let find_dep_edge = |name: &str| -> Option<usize> {
        req.visible_edges(pkg_idx, dev_deps_visible)
            .map(|edge| edge.index)
            .find(|&di| graph.packages[di].package.name.as_str() == name)
    };
    // A lookup of `name` that found no edge because the manifest's
    // declaration for this platform is optional and not enabled.
    let disabled_optional = |name: &str| -> Option<BuildError> {
        let declared = pkg.package.dependencies.iter().any(|d| {
            d.optional
                && d.kind == cabin_core::DependencyKind::Normal
                && d.name.as_str() == name
                && d.matches_platform(platform)
        });
        (declared && !req.enabled_optional_deps_of(pkg_idx).contains(name)).then(|| {
            // Whether `entries` enable `name`: `Some(true)` through a
            // `dep:` entry, which does nothing else.
            let enabler = |entries: &[String]| {
                let enables = |entry| match cabin_core::FeatureEntry::parse(entry) {
                    Ok(cabin_core::FeatureEntry::OptionalDep(dep)) if dep == name => Some(true),
                    Ok(cabin_core::FeatureEntry::DepFeature { dep, .. }) if dep == name => {
                        Some(false)
                    }
                    _ => None,
                };
                entries.iter().filter_map(|entry| enables(entry)).max()
            };
            let feature = (pkg.package.features.features.iter())
                .filter_map(|(feature, entries)| Some((enabler(entries)?, feature)))
                .min_by_key(|(direct, _)| !direct)
                .map(|(_, feature)| feature.as_str());
            let roots = req.selected_packages.unwrap_or(&graph.primary_packages);
            let package = pkg.package.name.as_str();
            // Feature flags reach the selected packages of the target
            // context and must name a feature of each, so they are
            // the fix only where this package is the one selected.
            let flags = !req.build_context && roots == [pkg_idx];
            BuildError::OptionalDependencyNotEnabled {
                consumer: format_target_id(consumer, graph),
                reference: raw.to_owned(),
                package: package.to_owned(),
                fix: crate::error::optional_dep_fix(name, package, feature, flags),
            }
        })
    };
    // Whether the owning manifest declares `name` under
    // `[dev-dependencies]` at all - used to turn a failed lookup
    // into the targeted dev-dependency diagnostic instead of a
    // generic unknown-reference error.
    let declared_as_dev = |name: &str| -> bool {
        pkg.package
            .dependencies
            .iter()
            .any(|d| d.kind == cabin_core::DependencyKind::Dev && d.name.as_str() == name)
    };

    if let Some((p_name, t_name)) = raw.split_once(':') {
        // Qualified `package:target`.  The package must be either this
        // package itself or one of its visible dependency edges.
        let dep_idx = if p_name == pkg.package.name.as_str() {
            pkg_idx
        } else if let Some(di) = find_dep_edge(p_name) {
            di
        } else if let Some(disabled) = disabled_optional(p_name) {
            return Err(disabled);
        } else if declared_as_dev(p_name) {
            return Err(BuildError::DevDependencyNotActive {
                dep: p_name.to_owned(),
                package: pkg.package.name.as_str().to_owned(),
            });
        } else {
            return Err(BuildError::UnknownPackageInTargetSelector {
                package: p_name.to_owned(),
                selector: raw.to_owned(),
            });
        };
        let dep_pkg = &graph.packages[dep_idx];
        if find_target(&dep_pkg.package, t_name).is_none() {
            return Err(BuildError::UnknownTargetInPackage {
                package: p_name.to_owned(),
                target: t_name.to_owned(),
            });
        }
        return Ok((dep_idx, t_name.to_owned()));
    }

    // Unqualified.  A bare name is a same-package target reference
    // first.
    if find_target(&pkg.package, raw).is_some() {
        return Ok((pkg_idx, raw.to_owned()));
    }

    // Otherwise a bare name that matches a visible dependency
    // package resolves to one of that package's library-like targets
    // (library, shared library or header-only), whatever it is named
    // (`deps = ["zlib"]` links `zlib:z`): the one [`bare_library`]
    // picks.  An executable contributes no include dirs or archives,
    // so depending on one needs the explicit `package:target`
    // spelling.  Without a pick, several candidates are an error
    // listing them in the package's target order (name-sorted for
    // parsed manifests).
    if let Some(dep_idx) = find_dep_edge(raw) {
        let dep_pkg = &graph.packages[dep_idx];
        let candidates: Vec<&Target> = dep_pkg
            .package
            .targets
            .iter()
            .filter(|t| t.kind.is_library_like())
            .collect();
        let gated: Vec<bool> = candidates
            .iter()
            .map(|t| !t.required_features.is_empty())
            .collect();
        return match bare_library(&gated) {
            Some(at) => Ok((dep_idx, candidates[at].name.as_str().to_owned())),
            None if candidates.is_empty() => Err(BuildError::NoLibraryTargetInDependency {
                package: dep_pkg.package.name.as_str().to_owned(),
            }),
            None => Err(BuildError::AmbiguousLibraryTargetInDependency {
                package: dep_pkg.package.name.as_str().to_owned(),
                candidates: candidates
                    .iter()
                    .map(|t| format!("{}:{}", dep_pkg.package.name.as_str(), t.name.as_str()))
                    .collect(),
            }),
        };
    }

    if let Some(disabled) = disabled_optional(raw) {
        return Err(disabled);
    }
    if declared_as_dev(raw) {
        return Err(BuildError::DevDependencyNotActive {
            dep: raw.to_owned(),
            package: pkg.package.name.as_str().to_owned(),
        });
    }
    Err(BuildError::UnknownTargetReference(raw.to_owned()))
}

/// Refuse a dev dependency that an ordinary target would link through
/// a test or example in its `deps`: a link takes what those reach too.
///
/// This resolves once more, without Dev edges, the `deps` of the tests
/// and examples that ordinary targets reach.  That changes no edge,
/// since an active Normal edge comes first either way, and it fails where
/// only a Dev edge had led on.
///
/// The walk is proven, and so is [`TargetKind::is_dev_only`].  That the
/// walk starts at every ordinary target, and that each test and example
/// it meets is resolved again, is not: Verus has no model of the package
/// graph, where both look targets up.  The planner tests
/// `ordinary_target_cannot_link_dev_dependency_through_tests_or_examples`
/// and `disabled_optional_dependency_leaves_other_lookups_alone` cover it.
pub(super) fn check_dev_dependencies_stay_out(
    topo: &[TargetId],
    resolved: &HashMap<TargetId, Vec<TargetDepEdge>>,
    req: &PlanRequest<'_>,
) -> Result<(), BuildError> {
    let dev_only = |tid: &&TargetId| kind_of(req, tid).is_some_and(TargetKind::is_dev_only);
    let ordinary = topo.iter().filter(|tid| !dev_only(tid)).collect();
    let reached = reverse_postorder(ordinary, |tid| {
        resolved[tid].iter().map(|edge| &edge.to).collect()
    });
    for tid in reached.into_iter().filter(dev_only) {
        for decl in &lookup_target(tid, req.graph)?.deps {
            resolve_target_dep(&decl.reference, tid, false, req)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// internal: target topological sort
// ---------------------------------------------------------------------------

pub(super) fn topo_sort_targets(
    reachable: &HashSet<TargetId>,
    resolved: &HashMap<TargetId, Vec<TargetDepEdge>>,
    graph: &PackageGraph,
) -> Result<Vec<TargetId>, BuildError> {
    let mut targets: Vec<&TargetId> = reachable.iter().collect();
    targets.sort();
    // `reachable` holds every target an edge in `resolved` names.
    let index = |target: &TargetId| targets.binary_search(&target).expect("a reachable target");
    let edges: Vec<Vec<usize>> = targets
        .iter()
        .map(|target| {
            let deps = resolved.get(*target).into_iter().flatten();
            deps.map(|dep| index(&dep.to)).collect()
        })
        .collect();
    match topological_order(&edges).expect("each edge names a reachable target") {
        Ok(order) => Ok(order.into_iter().map(|at| targets[at].clone()).collect()),
        Err(cycle) => {
            let name = |at: &usize| format_target_id(targets[*at], graph);
            // The cycle closes on the target it starts from.
            let names = cycle.iter().chain(&cycle[..1]).map(name).collect();
            Err(BuildError::DependencyCycle(names))
        }
    }
}

// ---------------------------------------------------------------------------
// internal: include dir + link lib collection
// ---------------------------------------------------------------------------

/// Collect the consumer interface `start` compiles against: each
/// direct dependency's, plus what that dependency re-exports through
/// public edges, transitively.  A private edge's own dependencies stay
/// invisible.  [`interface::visit`] proves which those are; targets
/// compare and hash by value, as it asks.  It does not prove the order
/// of its visits, which is the search order among the plain directories
/// and among the system directories.  The planner test
/// `conflicting_interface_defines_name_both_paths` checks that of two
/// direct dependencies the last-declared one comes first.
/// `reader` is the language of the sources it is for, or `None` for those
/// that see every dependency.
/// Two visible dependencies whose `interface-defines`, of the manifest or
/// of a build script, define one macro differently are recorded
/// against `object`, that of one of `start`'s sources.  The `cabin check`
/// rewrite keeps the conflict only with the compile of that source.  An
/// empty `object` says that no source compiles with this interface, and
/// the caller decides what the conflict means.
/// [`settings::offer`] proves that it finds each of them.
#[tracing::instrument(level = "debug", skip_all)]
pub(super) fn collect_interface(
    start: &TargetId,
    include_dirs: &[Utf8PathBuf],
    resolved: &HashMap<TargetId, Vec<TargetDepEdge>>,
    req: &PlanRequest<'_>,
    reader: Option<SourceLanguage>,
    object: &Utf8Path,
    violations: &mut Vec<StandardViolation>,
) -> Result<Interface, BuildError> {
    let graph = req.graph;
    let manifest_dir = promote_dir(&graph.packages[start.0].manifest_dir)?;
    let reported = |tid: &TargetId| req.build_script_outputs.get(tid).into_iter();
    let mut collected = Interface {
        user: include_dirs
            .iter()
            .map(|d| manifest_dir.join(d))
            .chain(reported(start).flat_map(|r| r.include_dirs.iter().cloned()))
            .collect(),
        system: Vec::new(),
        defines: Vec::new(),
        args: Vec::new(),
        visible: Vec::new(),
    };
    let visits = interface::visit(start, |tid| {
        let edges = resolved.get(tid).into_iter().flatten();
        edges
            .filter(|edge| tid != start || sees(reader, edge.left_out))
            .map(|edge| (&edge.to, edge.public))
            .collect()
    });
    // Each visited target and the target it was reached through, for
    // the paths a conflicting definition names.
    let reached_via: HashMap<&TargetId, &TargetId> =
        visits.iter().map(|visit| (visit.node, visit.via)).collect();
    // The target each of `collected.defines` is from.
    let mut origins: Vec<&TargetId> = Vec::new();
    for tid in visits.iter().map(|visit| visit.node) {
        let dep_pkg = &graph.packages[tid.0];
        let Some(dep_target) = find_target(&dep_pkg.package, &tid.1) else {
            continue;
        };
        if dep_target.kind.is_library_like() {
            collected.visible.push(tid.clone());
            // Provenance decides the bucket: registry archives are
            // third-party code, while workspace
            // members, plain path deps, and `[patch]`ed packages are
            // the user's own (a patched dependency intentionally
            // surfaces its warnings again).  A dir already collected
            // keeps its first-seen bucket so no path is ever spelled
            // both `-I` and `-isystem` on one command line.
            let third_party = dep_pkg.kind == cabin_workspace::PackageKind::Registry;
            let dep_manifest = promote_dir(&dep_pkg.manifest_dir)?;
            let provided = provided(req, tid);
            // What the manifest declares describes the library Cabin
            // would build, not the one a script supplies in its place.
            let built = !reported(tid).any(|r| r.external);
            let declared = dep_target
                .include_dirs
                .iter()
                .filter(|_| built)
                .map(|inc| dep_manifest.join(inc))
                .chain(reported(tid).flat_map(|r| r.include_dirs.iter().cloned()))
                .map(|inc| (inc, third_party));
            let supplied = provided.into_iter().flat_map(|system| {
                let plain = system.include_dirs.iter().map(|dir| (dir.clone(), false));
                plain.chain(
                    system
                        .system_include_dirs
                        .iter()
                        .map(|dir| (dir.clone(), true)),
                )
            });
            settings::add_folders(
                &mut collected.user,
                &mut collected.system,
                declared.chain(supplied).collect(),
            );
            if let Some(system) = provided {
                collected.args.extend(system.compile_args.iter().cloned());
            }
            let reported_defines = reported(tid).flat_map(|r| &r.interface_defines);
            let offered: Vec<&String> = dep_target
                .interface_defines_for(&req.platform)
                .into_iter()
                .filter(|_| built)
                .chain(reported_defines)
                .collect();
            let clashes = settings::offer(&mut collected.defines, &offered);
            origins.resize(collected.defines.len(), tid);
            for (at, k) in clashes {
                let (first, origin, define) = (&collected.defines[at], origins[at], offered[k]);
                let path_to = |end: &TargetId| {
                    let mut hops = vec![format_target_id(end, graph)];
                    let mut at = end;
                    while let Some(prev) = reached_via.get(at) {
                        hops.push(format_target_id(prev, graph));
                        at = prev;
                    }
                    hops.reverse();
                    hops.join(" -> ")
                };
                // Registry-supplied values: escape them before
                // they reach the terminal.
                violations.push(StandardViolation {
                    object: object.to_owned(),
                    error: PlannedStandardError::ConflictingInterfaceDefines {
                        target: format_target_id(start, graph),
                        name: macro_name(define).to_owned(),
                        first: format!(
                            "`{}` from {}",
                            cabin_core::escape_control_chars(first),
                            path_to(origin)
                        ),
                        second: format!(
                            "`{}` from {}",
                            cabin_core::escape_control_chars(define),
                            path_to(tid)
                        ),
                    },
                });
            }
        }
    }
    Ok(collected)
}

/// The interfaces the sources of `start` compile against, one for a
/// language that an edge leaves out.  A definition conflict in one of
/// these interfaces is recorded against one source that reads it, if
/// any does, and a module source if there is one: the `cabin check`
/// rewrite keeps a conflict only with its compile, and of a package that
/// is not selected it keeps only the compiles of module sources.
pub(super) fn collect_interfaces(
    start: &TargetId,
    include_dirs: &[Utf8PathBuf],
    (prepared, assembly): (&[PreparedSource], &[PreparedAssembly]),
    resolved: &HashMap<TargetId, Vec<TargetDepEdge>>,
    req: &PlanRequest<'_>,
    violations: &mut Vec<StandardViolation>,
) -> Result<ByReader<Interface>, BuildError> {
    let edges = resolved.get(start).map_or(&[][..], Vec::as_slice);
    let own = (
        has_own_interface(edges, SourceLanguage::C),
        has_own_interface(edges, SourceLanguage::Cxx),
    );
    let mut collect = |reader: Option<SourceLanguage>| -> Result<Interface, BuildError> {
        let object = conflict_object(prepared, assembly, reader, own);
        let mut met = Vec::new();
        let interface = collect_interface(
            start,
            include_dirs,
            resolved,
            req,
            reader,
            object.map_or(Utf8Path::new(""), |object| object),
            &mut met,
        )?;
        if object.is_some() {
            violations.append(&mut met);
        }
        Ok(interface)
    };
    Ok(ByReader {
        c: own
            .0
            .then(|| collect(Some(SourceLanguage::C)))
            .transpose()?,
        cxx: own
            .1
            .then(|| collect(Some(SourceLanguage::Cxx)))
            .transpose()?,
        all: collect(None)?,
    })
}

/// Every node reachable from `roots`, each before the nodes it
/// reaches (the reverse postorder of a depth-first walk).
///
/// The walked graph is acyclic: its edges are target edges, which
/// `topo_sort_targets` has already ordered, or the package edges those
/// lie along, which the workspace loader has.
///
/// A node's successors are walked in the order `successors` lists
/// them, which the order of a link line's libraries follows.
///
/// This caller is not verified. The nodes, targets and package indices,
/// compare and hash by value, as [`walk::lawful`] asks.
fn reverse_postorder<T: Copy + Eq + std::hash::Hash + std::fmt::Debug + DeepView>(
    roots: Vec<T>,
    successors: impl Fn(T) -> Vec<T>,
) -> Vec<T> {
    walk::try_reverse_postorder(roots, successors)
        .expect("the target and package graphs a link walks are acyclic")
}

pub(super) use walk::try_reverse_postorder;

verus! {

/// Whether a link of a package runs again whenever the package's build
/// script has.  `ldflags` can name a file Cabin does not see, such as a
/// linker script, so a link that takes any does.  `of_script`, the link
/// of the script itself, comes before the run and never waits for it.
pub(super) fn link_follows_script(
    ldflags: &[String], of_script: bool, script_ran: bool,
) -> (follows: bool)
    ensures follows == (ldflags@.len() > 0 && !of_script && script_ran),
{
    !ldflags.is_empty() && !of_script && script_ran
}

/// Whether a bare dependency name means the library `at`, where
/// `gated` tells of each library of the dependency whether it declares
/// `required-features`: its only library, or else its only ungated one.
spec fn is_bare_library(gated: Seq<bool>, at: int) -> bool {
    &&& 0 <= at < gated.len()
    &&& gated.len() == 1 || !gated[at]
    &&& forall|other: int| 0 <= other < gated.len() && other != at ==> #[trigger] gated[other]
}

/// The library a bare dependency name means, if any.  `gated` is what
/// the manifest declares, not which features are enabled: a feature,
/// which any package of the graph may enable, must not change what
/// another package's `deps` entry links or make it ambiguous.
fn bare_library(gated: &[bool]) -> (library: Option<usize>)
    ensures match library {
        Some(at) => is_bare_library(gated@, at as int),
        None => forall|at: int| !is_bare_library(gated@, at),
    },
{
    if gated.len() == 1 {
        return Some(0);
    }
    let mut ungated: Option<usize> = None;
    let mut at = 0;
    while at < gated.len()
        invariant
            gated.len() != 1,
            at <= gated.len(),
            match ungated {
                Some(found) => found < at && !gated@[found as int] && forall|other: int|
                    0 <= other < at && other != found ==> #[trigger] gated@[other],
                None => forall|other: int| 0 <= other < at ==> #[trigger] gated@[other],
            },
        decreases gated.len() - at,
    {
        if !gated[at] {
            if ungated.is_some() {
                return None;
            }
            ungated = Some(at);
        }
        at += 1;
    }
    ungated
}

/// Keep the identity at each position of the reverse postorder. The
/// graph's indices distinguish nodes even if their values coincide.
pub(super) open spec fn projects<T>(
    nodes: Seq<T>, graph: Seq<Vec<usize>>, roots: Seq<usize>, post: Seq<usize>, items: Seq<T>,
) -> bool {
    &&& postorder(graph, roots, post)
    &&& items.len() == post.len()
    &&& forall|p: int| 0 <= p < items.len() ==>
        #[trigger] items[p] == nodes[post[post.len() - 1 - p] as int]
    &&& forall|p: int, q: int|
        0 <= p < post.len() && 0 <= q < post.len() && is_edge(
            graph, #[trigger] post[post.len() - 1 - p], #[trigger] post[post.len() - 1 - q],
        ) ==> p < q
}

fn project_nodes<T, F: FnMut(usize) -> T>(order: Vec<usize>, f: F) -> (items: Vec<T>)
    requires forall|p: int| 0 <= p < order.len() ==> f.requires((#[trigger] order@[p],)),
    ensures
        items.len() == order.len(),
        forall|p: int| 0 <= p < items.len() ==> f.ensures((order@[p],), #[trigger] items@[p]),
{
    order.into_iter().map(f).collect()
}

pub(super) open spec fn projects_cycle<T>(
    nodes: Seq<T>, graph: Seq<Vec<usize>>, roots: Seq<usize>, cycle: Seq<usize>, items: Seq<T>,
) -> bool {
    &&& is_cycle(graph, cycle)
    &&& reached(graph, roots, cycle[0])
    &&& cycle.no_duplicates()
    &&& items.len() == cycle.len() + 1
    &&& forall|p: int| 0 <= p < cycle.len() ==>
        #[trigger] items[p] == nodes[cycle[p] as int]
    &&& items.last() == items[0]
}

fn project_postorder<T: Copy>(
    nodes: &[T], graph: &[Vec<usize>], roots: &[usize],
) -> (result: Option<Result<Vec<T>, Vec<T>>>)
    ensures
        result is Some <==> nodes.len() == graph.len()
            && in_bounds(graph@) && roots_in_bounds(graph@, roots@),
        match result {
            Some(Ok(items)) => exists|post: Seq<usize>|
                #[trigger] projects(nodes@, graph@, roots@, post, items@),
            Some(Err(items)) => exists|cycle: Seq<usize>|
                #[trigger] projects_cycle(nodes@, graph@, roots@, cycle, items@),
            None => true,
        },
{
    if nodes.len() != graph.len() {
        return None;
    }
    let project = |node: usize| -> (item: T)
        requires node < nodes.len(),
        ensures item == nodes@[node as int],
    {
        nodes[node]
    };
    let mut order = match postorder_from(graph, roots)? {
        Ok(order) => order,
        Err(cycle) => {
            let ghost path = cycle@;
            assert forall|p: int| 0 <= p < path.len() implies
                #[trigger] path[p] < nodes.len() by {
                if p == path.len() - 1 {
                    assert(path[p] == path.last());
                } else {
                    assert(is_edge(graph@, path[p], path[p + 1]));
                }
            }
            let first = nodes[cycle[0]];
            let mut items = project_nodes(cycle, project);
            items.push(first);
            assert(projects_cycle(nodes@, graph@, roots@, path, items@));
            let result = Some(Err(items));
            assert(result matches Some(Err(v)) && projects_cycle(nodes@, graph@, roots@, path, v@));
            return result;
        },
    };
    let ghost post = order@;
    proof { lemma_reversed_order(graph@, post); }
    order.reverse();
    let items = project_nodes(order, project);
    assert(projects(nodes@, graph@, roots@, post, items@));
    let result = Some(Ok(items));
    assert(result matches Some(Ok(v)) && projects(nodes@, graph@, roots@, post, v@));
    result
}

} // verus!

/// Every target `start` depends on, through any edge but one to a
/// plugin: nothing links a plugin, so what lies past one is in another
/// linked image.
pub(super) fn dependencies_of<'a>(
    start: &'a TargetId,
    resolved: &'a HashMap<TargetId, Vec<TargetDepEdge>>,
    req: &'a PlanRequest<'_>,
) -> Vec<&'a TargetId> {
    let deps = |tid: &'a TargetId| -> Vec<&'a TargetId> {
        let edges = resolved.get(tid).into_iter().flatten();
        let linked = edges.filter(|edge| !is_plugin(req, &edge.to));
        linked.map(|edge| &edge.to).collect()
    };
    reverse_postorder(deps(start), deps)
}

pub(super) fn kind_of(req: &PlanRequest<'_>, tid: &TargetId) -> Option<TargetKind> {
    find_target(&req.graph.packages[tid.0].package, &tid.1).map(|target| target.kind)
}

pub(super) fn is_shared_library(req: &PlanRequest<'_>, tid: &TargetId) -> bool {
    kind_of(req, tid) == Some(TargetKind::SharedLibrary)
}

/// Whether a dependent of `tid` only has it built: its link reaches
/// neither a plugin nor anything through one.
pub(super) fn is_plugin(req: &PlanRequest<'_>, tid: &TargetId) -> bool {
    kind_of(req, tid) == Some(TargetKind::Plugin)
}

/// Where the link of `start` goes on from each target it reaches.  A
/// link ignores visibility: an archive holds its own objects only, so
/// whatever links it takes its dependencies too, private ones included.
/// A shared library other than `start` is linked as it is, with what
/// its own link took, so past one the link follows the public edges
/// only: the ones through which `start`'s sources may name what lies
/// there, and so must link it themselves.
fn link_successors<'a>(
    start: &'a TargetId,
    resolved: &'a HashMap<TargetId, Vec<TargetDepEdge>>,
    req: &'a PlanRequest<'_>,
) -> impl Fn(&'a TargetId) -> Vec<&'a TargetId> {
    move |tid| {
        let linked_whole = tid != start && is_shared_library(req, tid);
        resolved
            .get(tid)
            .into_iter()
            .flatten()
            .filter(|edge| edge.public || !linked_whole)
            .filter(|edge| !is_plugin(req, &edge.to))
            .map(|edge| &edge.to)
            .collect()
    }
}

/// Every target the link of `start` reaches, dependents before
/// dependencies.  The target graph is acyclic, so this order resolves
/// every archive in one left-to-right pass and no linker group is
/// needed.
pub(super) fn link_closure<'a>(
    start: &'a TargetId,
    resolved: &'a HashMap<TargetId, Vec<TargetDepEdge>>,
    req: &'a PlanRequest<'_>,
) -> Vec<&'a TargetId> {
    let successors = link_successors(start, resolved, req);
    reverse_postorder(successors(start), &successors)
}

/// The sources of the archives that the link of `start` takes for itself:
/// those it reaches without passing a shared library.  Of the shared
/// libraries on the way to any other archive, the last one takes it for
/// itself.  It is in this link too, ahead of the archive, so on its own the
/// archive is no reason to load the classes a second time.
///
/// The walk is proven, and so is [`objective_c_argument`] for the sources
/// that this returns.  That they are those of the right archives is not:
/// Verus has no model of the package graph, where the closure that the
/// walk asks for successors looks targets up.  The planner tests
/// `apple_links_load_objective_c_from_archives`,
/// `objective_c_behind_a_shared_library_is_not_loaded_again` and
/// `objective_c_of_a_platform_or_a_build_script_counts` cover it.
pub(super) fn archived_sources<'a>(
    start: &'a TargetId,
    resolved: &'a HashMap<TargetId, Vec<TargetDepEdge>>,
    req: &'a PlanRequest<'_>,
) -> Vec<&'a Utf8Path> {
    let successors = link_successors(start, resolved, req);
    let archives = reverse_postorder(successors(start), |tid| {
        if is_shared_library(req, tid) {
            Vec::new()
        } else {
            successors(tid)
        }
    });
    archives
        .into_iter()
        .filter_map(|tid| {
            let target = find_target(&req.graph.packages[tid.0].package, &tid.1)?;
            target.kind.produces_archive().then_some((tid, target))
        })
        .flat_map(|(tid, target)| {
            let reported = req.build_script_outputs.get(tid);
            let conditional = &target.conditional_sources;
            target_sources(&target.sources, conditional, &req.platform, reported)
        })
        .map(|(source, _)| source.as_path())
        .collect()
}

/// The link reaches packages through linked targets only, dependents
/// before dependencies. A script contributes its own names first, then
/// its package's only if the link reaches one of the package's targets.
pub(super) fn collect_link_names(
    start: &TargetId,
    script: Option<&cabin_core::ResolvedProfileFlags>,
    resolved: &HashMap<TargetId, Vec<TargetDepEdge>>,
    req: &PlanRequest<'_>,
    apple: bool,
) -> SystemNames {
    let successors = link_successors(start, resolved, req);
    let linked: Vec<&TargetId> = std::iter::once(start)
        .chain(link_closure(start, resolved, req))
        .collect();
    // Package edges come from linked targets only: a target the link
    // never reaches must not reorder its package.
    let roots = if script.is_none() {
        vec![start.0]
    } else {
        let direct = resolved.get(start).into_iter().flatten();
        direct.map(|edge| edge.to.0).collect()
    };
    let packages = reverse_postorder(roots, |pkg| {
        linked
            .iter()
            .filter(|tid| tid.0 == pkg)
            .flat_map(|&tid| successors(tid))
            .map(|to| to.0)
            .filter(|&to| to != pkg)
            .collect()
    });
    names::ordered(script, &packages, req.build_flags, apple)
}

/// What the system supplies for `tid`: what pkg-config gave a library
/// a build script supplies.
fn provided<'a>(req: &PlanRequest<'a>, tid: &TargetId) -> Option<&'a SystemTargetInterface> {
    let reported = req.build_script_outputs.get(tid);
    reported.map(|reported| &reported.provided)
}

verus! {

/// `-flto`, or `-flto=` with a value such as `auto` or `thin`.
pub open spec fn lto_on(flag: Seq<char>) -> bool {
    ||| flag == seq!['-', 'f', 'l', 't', 'o']
    ||| flag.len() >= 6 && flag.take(6) == seq!['-', 'f', 'l', 't', 'o', '=']
}

pub open spec fn lto_off(flag: Seq<char>) -> bool {
    flag == seq!['-', 'f', 'n', 'o', '-', 'l', 't', 'o']
}

/// The last of `flags` that turns link-time optimization on or off
/// turns it on.
pub open spec fn list_asks_for_lto(flags: Seq<String>) -> bool {
    exists|i: int|
        0 <= i < flags.len() && lto_on(#[trigger] flags[i]@) && forall|j: int|
            i < j < flags.len() ==> !lto_off(#[trigger] flags[j]@)
}

pub open spec fn profile_asks_for_lto(flags: cabin_core::ResolvedProfileFlags) -> bool {
    ||| list_asks_for_lto(flags.extra_compile_args@)
    ||| list_asks_for_lto(flags.cflags@)
    ||| list_asks_for_lto(flags.cxxflags@)
    ||| list_asks_for_lto(flags.ldflags@)
}

fn is_lto_on(flag: &str) -> (on: bool)
    ensures
        on == lto_on(flag@),
{
    let len = flag.unicode_len();
    if len < 5 {
        return false;
    }
    let on = flag.get_char(0) == '-' && flag.get_char(1) == 'f' && flag.get_char(2) == 'l'
        && flag.get_char(3) == 't' && flag.get_char(4) == 'o' && (len == 5 || flag.get_char(5)
        == '=');
    proof {
        if on {
            if len == 5 {
                assert(flag@ =~= seq!['-', 'f', 'l', 't', 'o']);
            } else {
                assert(flag@.take(6) =~= seq!['-', 'f', 'l', 't', 'o', '=']);
            }
        }
        if len >= 6 && flag@.take(6) == seq!['-', 'f', 'l', 't', 'o', '='] {
            assert(flag@.take(6)[0] == '-' && flag@.take(6)[1] == 'f' && flag@.take(6)[2] == 'l');
            assert(flag@.take(6)[3] == 't' && flag@.take(6)[4] == 'o' && flag@.take(6)[5] == '=');
        }
    }
    on
}

fn is_lto_off(flag: &str) -> (off: bool)
    ensures
        off == lto_off(flag@),
{
    if flag.unicode_len() != 8 {
        return false;
    }
    let off = flag.get_char(0) == '-' && flag.get_char(1) == 'f' && flag.get_char(2) == 'n'
        && flag.get_char(3) == 'o' && flag.get_char(4) == '-' && flag.get_char(5) == 'l'
        && flag.get_char(6) == 't' && flag.get_char(7) == 'o';
    proof {
        if off {
            assert(flag@ =~= seq!['-', 'f', 'n', 'o', '-', 'l', 't', 'o']);
        }
    }
    off
}

fn asks_for_lto(flags: &[String]) -> (asks: bool)
    ensures
        asks == list_asks_for_lto(flags@),
{
    let mut i = flags.len();
    while i > 0
        invariant
            i <= flags.len(),
            forall|j: int|
                i <= j < flags.len() ==> !lto_on(#[trigger] flags@[j]@) && !lto_off(flags@[j]@),
        decreases i,
    {
        i -= 1;
        let flag = flags[i].as_str();
        if is_lto_on(flag) {
            return true;
        }
        if is_lto_off(flag) {
            proof {
                assert forall|k: int|
                    0 <= k < flags@.len() && lto_on(#[trigger] flags@[k]@) implies exists|j: int|
                    k < j < flags@.len() && lto_off(#[trigger] flags@[j]@) by {
                    assert(k < i);
                    assert(lto_off(flags@[i as int]@));
                }
            }
            return false;
        }
    }
    false
}

/// Whether one of the flag lists of `flags` asks for link-time
/// optimization.
fn flags_ask_for_lto(flags: &cabin_core::ResolvedProfileFlags) -> (asks: bool)
    ensures
        asks == profile_asks_for_lto(*flags),
{
    asks_for_lto(flags.extra_compile_args.as_slice()) || asks_for_lto(flags.cflags.as_slice())
        || asks_for_lto(flags.cxxflags.as_slice()) || asks_for_lto(flags.ldflags.as_slice())
}

/// The arguments of a link.  A GNU link uses link-time optimization
/// only when a flag asks for it.
pub(super) fn with_lto_default(
    dialect: Dialect,
    lto: bool,
    arguments: Vec<String>,
) -> (out: Vec<String>)
    ensures
        dialect == Dialect::GnuLike && !lto ==> {
            &&& out@.len() == arguments@.len() + 1
            &&& out@.last()@ == "-fno-lto"@
            &&& out@.drop_last() == arguments@
        },
        !(dialect == Dialect::GnuLike && !lto) ==> out@ == arguments@,
{
    let mut out = arguments;
    if matches!(dialect, Dialect::GnuLike) && !lto {
        // Last, so that it also stands against what precedes it.
        out.push("-fno-lto".to_owned());
        proof {
            assert(out@.drop_last() =~= arguments@);
        };
    }
    out
}

/// The provider arguments of a compile, which come ahead of every flag
/// of the user's.  A GNU compile without a precompiled header of
/// Cabin's starts them with `-imacros` and the empty `header`.
pub(super) fn with_empty_imacros(
    dialect: Dialect,
    pch: bool,
    header: String,
    arguments: Vec<String>,
) -> (out: Vec<String>)
    ensures
        dialect == Dialect::GnuLike && !pch ==> {
            &&& out@.len() == arguments@.len() + 2
            &&& out@[0]@ == "-imacros"@
            &&& out@[1]@ == header@
            &&& out@.skip(2) == arguments@
        },
        !(dialect == Dialect::GnuLike && !pch) ==> out@ == arguments@,
{
    let mut out = arguments;
    if matches!(dialect, Dialect::GnuLike) && !pch {
        out.insert(0, header);
        out.insert(0, "-imacros".to_owned());
        proof {
            assert(out@.skip(2) =~= arguments@);
        };
    }
    out
}

} // verus!

/// Whether the profile and environment flags of a link's packages ask
/// for link-time optimization: `own`, the flags of `start`'s package
/// (for a build script, the script's), or those of a package the link
/// closure reaches.
///
/// Not verified: the closure and the lookups are glue over
/// [`link_closure`].  What each package's flags ask is
/// `profile_asks_for_lto`.
pub(super) fn link_asks_for_lto(
    start: &TargetId,
    own: Option<&cabin_core::ResolvedProfileFlags>,
    resolved: &HashMap<TargetId, Vec<TargetDepEdge>>,
    req: &PlanRequest<'_>,
) -> bool {
    let closure = link_closure(start, resolved, req);
    own.into_iter()
        .chain(closure.iter().filter_map(|tid| req.build_flags.get(&tid.0)))
        .any(flags_ask_for_lto)
}

/// The link arguments of the system-supplied targets the link of
/// `start` reaches, dependents before dependencies, each target's in
/// its provider's order.  They follow the archives.  A system library
/// may be an archive itself, which a linker that reads left to right
/// searches once, so with `repeat` the libraries a target depends on
/// follow its arguments again.
// shortcut: those libraries stand among the inputs as well, ahead of
// the arguments, so of a symbol both define the link takes theirs;
// give link arguments a place among the inputs when a build needs the
// system library's.
pub(super) fn collect_system_link_args(
    start: &TargetId,
    resolved: &HashMap<TargetId, Vec<TargetDepEdge>>,
    req: &PlanRequest<'_>,
    output_for_target: &HashMap<TargetId, Utf8PathBuf>,
    repeat: bool,
) -> Vec<String> {
    let mut arguments = Vec::new();
    for tid in link_closure(start, resolved, req) {
        let Some(system) = provided(req, tid).filter(|system| !system.link_args.is_empty()) else {
            continue;
        };
        arguments.extend(system.link_args.iter().cloned());
        if repeat {
            let needed = collect_link_libs(tid, resolved, req, output_for_target);
            arguments.extend(needed.into_iter().map(String::from));
        }
    }
    arguments
}

/// The libraries the link of `start` takes, dependents before
/// dependencies: each shared library, and each library target's
/// archive, or the files a build script supplies in its place.
#[tracing::instrument(level = "debug", skip_all)]
pub(super) fn collect_link_libs(
    start: &TargetId,
    resolved: &HashMap<TargetId, Vec<TargetDepEdge>>,
    req: &PlanRequest<'_>,
    output_for_target: &HashMap<TargetId, Utf8PathBuf>,
) -> Vec<Utf8PathBuf> {
    link_closure(start, resolved, req)
        .into_iter()
        .filter(|tid| {
            find_target(&req.graph.packages[tid.0].package, &tid.1)
                .is_some_and(|target| target.kind.is_linkable())
        })
        .flat_map(|tid| {
            let supplied = req.build_script_outputs.get(tid);
            let files = supplied
                .into_iter()
                .flat_map(|reported| &reported.link_files);
            output_for_target.get(tid).into_iter().chain(files).cloned()
        })
        .collect()
}

verus! {

/// An importer also has a collation, but only a target with a module
/// source provides a table to dependents. The map has the same key and
/// hasher assumptions as `visible_providers` below.
pub(super) fn record_provider(
    tables: &mut HashMap<TargetId, ModuleExport>, id: TargetId,
    module: Option<&PreparedSource>, provider: ModuleExport,
)
    ensures if module.is_some() {
        exists|previous| #[trigger] hash_map_insert_ensures(
            old(tables), final(tables), id, provider, previous,
        )
    } else { *final(tables) == *old(tables) },
{
    if module.is_some() {
        let _previous = tables.insert(id, provider);
        assert(hash_map_insert_ensures(old(tables), tables, id, provider, _previous));
    }
}

/// Whether `tables` has none. A lookup finds none then, and nobody has to
/// walk to all that a target reaches to ask.
pub(super) fn none_provides(tables: &HashMap<TargetId, ModuleExport>) -> (none: bool)
    ensures none == forall|id: TargetId| !tables@.contains_key(id),
{
    tables.is_empty()
}

/// As with `HashMap::get`, interpreting the rows as lookups assumes
/// lawful hashing and equality of (package index, target name), the
/// identity borrow, a valid default hasher and a well-formed map.
spec fn visible_providers<'a>(
    visible: Seq<TargetId>, tables: &HashMap<TargetId, ModuleExport>,
    rows: Seq<Option<&'a ModuleExport>>, modules: Seq<&'a ModuleExport>,
) -> bool {
    &&& rows.len() == visible.len()
    &&& forall|i: int| 0 <= i < rows.len() ==>
        #[trigger] hash_map_get_ensures(tables, &visible[i], rows[i])
    &&& modules == rows.filter_map(|row: Option<&ModuleExport>| row)
}

/// Take tables in the order of the visible interface. A private
/// link edge alone never puts a target on this list.
fn visible_modules<'a>(
    visible: &[TargetId], tables: &'a HashMap<TargetId, ModuleExport>,
) -> (modules: Vec<&'a ModuleExport>)
    ensures exists|rows: Seq<Option<&'a ModuleExport>>|
        #[trigger] visible_providers(visible@, tables, rows, modules@),
{
    let mut modules = Vec::new();
    let ghost mut rows = Seq::<Option<&ModuleExport>>::empty();
    for id in ids: visible
        invariant
            visible_providers(visible@.take(ids.index() as int), tables, rows, modules@),
    {
        let row = tables.get(id);
        let ghost old_modules = modules@;
        if let Some(provider) = row {
            modules.push(provider);
            assert(modules@ =~= old_modules + seq![provider]);
        }
        proof {
            let before = rows;
            rows = rows.push(row);
            let i = ids.index() as int;
            assert(rows.drop_last() =~= before);
            assert(rows.last() == row);
            assert(visible@[i] == *id);
            assert forall|j: int| 0 <= j <= i implies
                #[trigger] hash_map_get_ensures(tables, &visible@[j], rows[j]) by {
                if j < i {
                    assert(hash_map_get_ensures(tables, &visible@.take(i)[j], before[j]));
                }
            }
            assert(modules@ == rows.filter_map(|r: Option<&ModuleExport>| r));
            assert(visible_providers(visible@.take(i + 1), tables, rows, modules@));
        };
    }
    assert(visible@.take(visible.len() as int) =~= visible@);
    assert(visible_providers(visible@, tables, rows, modules@));
    modules
}

} // verus!

/// What a build outside this one needs to use the library `tid`.  A
/// target whose one dependency is `tid` stands in for that build, so
/// the export is what Cabin's own dependents of `tid` get.
///
/// # Errors
///
/// When that includes a library a build script supplies or a conflict
/// a dependent would have to resolve.
pub(super) fn library_export(
    tid: &TargetId,
    resolved: &HashMap<TargetId, Vec<TargetDepEdge>>,
    req: &PlanRequest<'_>,
    output_for_target: &HashMap<TargetId, Utf8PathBuf>,
    module_tables: &HashMap<TargetId, ModuleExport>,
    links_cxx: bool,
) -> Result<LibraryExport, BuildError> {
    // No manifest names a target with a space, and an error names this one.
    let dependent: TargetId = (tid.0, format!("a dependent of {}", tid.1));
    let mut resolved = resolved.clone();
    let edge = TargetDepEdge {
        to: tid.clone(),
        public: false,
        left_out: None,
    };
    resolved.insert(dependent.clone(), vec![edge]);
    let mut conflicts = Vec::new();
    let interface = collect_interface(
        &dependent,
        &[],
        &resolved,
        req,
        None,
        Utf8Path::new(""),
        &mut conflicts,
    )?;
    // A dependent would be refused for this conflict, so the export is
    // too, rather than pick one of the two definitions.
    if let Some(conflict) = conflicts.into_iter().next() {
        return Err(BuildError::PlannedStandard(conflict.error));
    }
    let named = |tid: &TargetId| format_target_id(tid, req.graph);
    for reached in link_closure(&dependent, &resolved, req)
        .into_iter()
        .chain(&interface.visible)
    {
        let reported = req.build_script_outputs.get(reached);
        if reported.is_some_and(|reported| reported.external) {
            return Err(BuildError::ExportOfSuppliedLibrary {
                target: named(tid),
                supplied: named(reached),
            });
        }
    }
    let modules = visible_modules(&interface.visible, module_tables);
    let (mut c_standard, mut cxx_standard) = (None, None);
    for seen in &interface.visible {
        let package = &req.graph.packages[seen.0].package;
        let target = lookup_target(seen, req.graph)?;
        let standards = req.language_standards.get(&seen.0);
        let standards = standards.copied().unwrap_or_default();
        let imposes =
            |language| cabin_core::imposes_requirement(target, &package.language, language);
        if imposes(SourceLanguage::C) {
            let interface = cabin_core::interface_c(&standards, &package.language, target);
            c_standard = c_standard.max(interface.and_then(|i| i.requirement.min()));
        }
        if imposes(SourceLanguage::Cxx) {
            let interface = cabin_core::interface_cxx(&standards, &package.language, target);
            cxx_standard = cxx_standard.max(interface.and_then(|i| i.requirement.min()));
        }
    }
    // As the link of a program names them.
    let apple = super::link::apple(req.platform.os.as_str());
    let system = collect_link_names(&dependent, None, &resolved, req, apple);
    let archived = archived_sources(&dependent, &resolved, req);
    Ok(LibraryExport {
        libraries: collect_link_libs(&dependent, &resolved, req, output_for_target),
        modules: modules.into_iter().cloned().collect(),
        include_dirs: interface.user.into_iter().chain(interface.system).collect(),
        defines: interface.defines,
        link_libs: system.link_libs,
        frameworks: system.frameworks,
        weak_frameworks: system.weak_frameworks,
        objective_c: objective_c_argument(&req.platform.os, &archived),
        c_standard,
        cxx_standard,
        links_cxx,
        own_file: output_for_target.contains_key(tid),
        shared_libraries: loaded_libraries(&dependent, &resolved, req, output_for_target)?,
        shared: is_shared_library(req, tid),
    })
}

/// The shared libraries `start` loads when it runs, those its shared
/// libraries and the plugins it names load in turn included, each
/// ahead of what it loads.
///
/// # Errors
///
/// [`BuildError::SharedLibraryNameCollision`] when two of them, `start`
/// and the plugins it names included, share a file name: the loader
/// finds a loaded file by its name, so a process holds one of the two.
/// Names that differ only in case are one name to Windows and to a
/// file system that ignores case.
pub(super) fn loaded_libraries(
    start: &TargetId,
    resolved: &HashMap<TargetId, Vec<TargetDepEdge>>,
    req: &PlanRequest<'_>,
    output_for_target: &HashMap<TargetId, Utf8PathBuf>,
) -> Result<Vec<Utf8PathBuf>, BuildError> {
    let deps = |tid: &TargetId| -> Vec<&TargetId> {
        let edges = resolved.get(tid).into_iter().flatten();
        // A plugin is loaded by the target that names it.
        let loaded = edges.filter(|edge| tid == start || !is_plugin(req, &edge.to));
        loaded.map(|edge| &edge.to).collect()
    };
    let mut named: HashMap<String, &TargetId> = HashMap::new();
    let mut files: Vec<Utf8PathBuf> = Vec::new();
    for tid in reverse_postorder(vec![start], deps) {
        let file = match kind_of(req, tid) {
            Some(TargetKind::SharedLibrary) => {
                req.dialect.shared_library_name(&tid.1, &req.platform)
            }
            Some(TargetKind::Plugin) => req.dialect.plugin_name(&tid.1, &req.platform),
            _ => continue,
        };
        if let Some(first) = named.insert(file.to_ascii_lowercase(), tid) {
            return Err(BuildError::SharedLibraryNameCollision {
                target: format_target_id(start, req.graph),
                first: format_target_id(first, req.graph),
                second: format_target_id(tid, req.graph),
            });
        }
        // Beside what a link takes for it, which on Windows is its
        // import library.
        if tid != start
            && !is_plugin(req, tid)
            && let Some(dir) = output_for_target.get(tid).and_then(|lib| lib.parent())
        {
            files.push(dir.join(req.dialect.shared_library_name(&tid.1, &req.platform)));
        }
    }
    Ok(files)
}

/// The per-language parts of one source's compile.
#[verus_verify]
pub(super) struct CompileDispatch<'a> {
    /// Driver executable (the compiler binary).
    pub(super) driver: &'a Utf8PathBuf,
    /// Short human-readable tag (`CC` or `CXX`) used in Ninja
    /// `description = ...` lines.
    pub(super) description_tag: &'static str,
}

/// Failure modes for [`compile_dispatch`].  Carry only the
/// language-level reason; the planner attaches target / source
/// context via [`CompileDispatchError::attach_target_path`].
#[verus_verify]
pub(super) enum CompileDispatchError {
    MissingCCompiler,
    MissingCxxCompiler,
}

impl CompileDispatchError {
    pub(super) fn attach_target_path(
        self,
        tid: &TargetId,
        graph: &PackageGraph,
        path: &Utf8Path,
    ) -> BuildError {
        match self {
            Self::MissingCCompiler => BuildError::MissingCCompiler {
                target: format_target_id(tid, graph),
                path: path.to_path_buf(),
            },
            Self::MissingCxxCompiler => BuildError::MissingCxxCompiler {
                target: format_target_id(tid, graph),
                path: path.to_path_buf(),
            },
        }
    }
}

verus! {

pub(super) open spec fn compiler_path(
    language: SourceLanguage,
    tools: ResolvedToolchain,
) -> Option<Utf8PathBuf> {
    let slot = match language {
        SourceLanguage::C => tools.cc,
        SourceLanguage::Cxx => tools.cxx,
    };
    match slot {
        Some(tool) => Some(tool.path),
        None => None,
    }
}

/// Choose the compiler for this language. The other compiler cannot
/// stand in for a missing one, even when it leads the toolchain.
pub(super) fn compile_dispatch(
    language: SourceLanguage,
    tools: &ResolvedToolchain,
) -> (result: Result<CompileDispatch<'_>, CompileDispatchError>)
    ensures
        match result {
            Ok(dispatch) => {
                &&& compiler_path(language, *tools) == Some(*dispatch.driver)
                &&& dispatch.description_tag@ == if language is C { "CC"@ } else { "CXX"@ }
            },
            Err(CompileDispatchError::MissingCCompiler) => language is C && tools.cc is None,
            Err(CompileDispatchError::MissingCxxCompiler) => language is Cxx && tools.cxx is None,
        },
{
    let (slot, tag, missing) = match language {
        SourceLanguage::C => (&tools.cc, "CC", CompileDispatchError::MissingCCompiler),
        SourceLanguage::Cxx => (&tools.cxx, "CXX", CompileDispatchError::MissingCxxCompiler),
    };
    let Some(tool) = slot else {
        return Err(missing);
    };
    Ok(CompileDispatch { driver: &tool.path, description_tag: tag })
}

/// Compilers use a binary header that editor tools cannot read. The
/// database uses the source header even for a modular compile.
pub(super) open spec fn database_compile(compile: CompileAction) -> CompileAction {
    match compile.pch {
        Some(PchUse::Binary(binary)) => CompileAction {
            pch: Some(PchUse::Text(binary.header)),
            ..compile
        },
        _ => compile,
    }
}

/// Clang's `cl` driver ignores `/std:c++23` and then reads the source as
/// C++14. It knows the name the flag had before `cl` 19.52.
pub(super) open spec fn clang_word(word: Seq<char>) -> Seq<char> {
    if word == "/std:c++23"@ { "/std:c++23preview"@ } else { word }
}

fn clang_words(arguments: Vec<String>) -> (result: Vec<String>)
    ensures
        words(result@) == words(arguments@).map_values(|word| clang_word(word)),
{
    let ghost all = arguments@;
    let mut result = Vec::with_capacity(arguments.len());
    for word in rows: arguments
        invariant
            rows.seq() == all,
            result.len() == rows.index(),
            forall|i: int| 0 <= i < rows.index() ==>
                (#[trigger] result@[i])@ == clang_word(all[i]@),
    {
        assert(all[rows.index() as int] == word);
        if word.as_str() == "/std:c++23" {
            result.push("/std:c++23preview".to_owned());
        } else {
            result.push(word);
        }
    }
    assert(words(result@) =~= words(all).map_values(|word| clang_word(word)));
    result
}

/// Append the unwrapped command, leaving the build action intact. The
/// planner passes the object compile before enabling clang-cl depfiles
/// and records MSVC-dialect violations separately.
pub(super) fn record_command(
    commands: &mut Vec<CompileCommand>,
    directory: Utf8PathBuf,
    dialect: Dialect,
    compile: &mut CompileAction,
)
    ensures
        *final(compile) == *old(compile),
        ({
            let original = *old(compile);
            let after = final(commands)@;
            if !compile_lowerable(dialect, database_compile(original)) {
                after == old(commands)@
            } else {
                &&& after.len() == old(commands)@.len() + 1
                &&& after.drop_last() == old(commands)@
                &&& after.last().directory == directory
                &&& after.last().file == original.source
                &&& after.last().output == original.object
                &&& words(after.last().arguments@) == compile_argv_words(
                    dialect,
                    database_compile(original),
                ).map_values(|word| clang_word(word))
            }
        }),
{
    let arguments = if let Some(PchUse::Binary(pch)) = &compile.pch {
        let text = PchUse::Text(pch.header.clone());
        let saved = compile.pch.take();
        compile.pch = Some(text);
        let result = compile_argv(dialect, compile);
        compile.pch = saved;
        result
    } else {
        compile_argv(dialect, compile)
    };
    if let Ok(arguments) = arguments {
        commands.push(CompileCommand {
            directory,
            file: compile.source.clone(),
            arguments: clang_words(arguments),
            output: compile.object.clone(),
        });
    }
}

} // verus!

pub(super) fn object_path(
    pkg_build_dir: &Utf8Path,
    target: &str,
    source: &Utf8Path,
    dialect: Dialect,
) -> Result<Utf8PathBuf, String> {
    let mut sanitized = Utf8PathBuf::new();
    for component in source.components() {
        match component {
            // No file name holds a NUL, and the output-path check
            // compares keys in which NUL stands for a separator.
            Utf8Component::Normal(name) if name.contains('\0') => {
                return Err("NUL characters are not supported".to_owned());
            }
            // Windows reads `C:` as a drive, which `push` would take for
            // a new root outside the build directory.
            Utf8Component::Normal(name) if cfg!(windows) && name.contains(':') => {
                return Err("':' is not supported on Windows".to_owned());
            }
            Utf8Component::Normal(name) => sanitized.push(name),
            Utf8Component::CurDir => {}
            Utf8Component::ParentDir => {
                return Err("parent directory components ('..') are not supported".to_owned());
            }
            Utf8Component::RootDir | Utf8Component::Prefix(_) => {
                return Err("absolute source paths are not supported".to_owned());
            }
        }
    }
    if sanitized.as_str().is_empty() {
        return Err("source path is empty".to_owned());
    }
    let parent = sanitized.parent().map_or_default(Utf8Path::to_path_buf);
    let name = format!(
        "{}.{}",
        sanitized.file_name().unwrap(),
        dialect.object_extension()
    );
    Ok(pkg_build_dir
        .join(crate::layout::OBJECT_DIR)
        .join(target)
        .join(parent)
        .join(name))
}

verus! {

pub(super) fn side_path(object: &Utf8PathBuf, suffix: &str) -> (path: Utf8PathBuf)
    ensures
        cabin_driver::path_text(path) == cabin_driver::path_text(*object) + suffix@,
{
    let mut text = cabin_driver::path_str(object).to_owned();
    text.push_str(suffix);
    crate::trusted::path_from(text)
}

pub(super) fn depfile_path(object: &Utf8PathBuf) -> (path: Utf8PathBuf)
    ensures
        cabin_driver::path_text(path) == cabin_driver::path_text(*object) + ".d"@,
{
    side_path(object, ".d")
}

} // verus!

/// Promote an OS-canonicalized directory into a [`Utf8Path`],
/// rejecting non-UTF-8 paths with [`BuildError::NonUtf8Path`].  The
/// planner anchors every source, include, and output path on these
/// directories, so they must be valid UTF-8 to enter the semantic IR.
pub(super) fn promote_dir(p: &Path) -> Result<&Utf8Path, BuildError> {
    Utf8Path::from_path(p).ok_or_else(|| BuildError::NonUtf8Path(p.to_path_buf()))
}
