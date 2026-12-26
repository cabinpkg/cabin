//! The walk a link's libraries are ordered by, over the caller's own
//! nodes. The order itself is that of [`cabin_workspace::topo`].

use std::collections::HashMap;
use std::hash::Hash;
use vstd::prelude::*;

use super::project_postorder;
#[cfg(verus_only)]
use super::{projects, projects_cycle};
#[cfg(verus_only)]
use cabin_workspace::topo::{is_edge, is_walk, lemma_reaches_self, postorder, reached, reaches};
#[cfg(verus_only)]
use vstd::laws_eq::obeys_deep_eq;
#[cfg(verus_only)]
use vstd::std_specs::hash::{
    hash_map_deep_view_impl, hash_map_inv, lemma_hash_map_get_ensures_if_obeys_deep_eq,
    lemma_hash_map_insert_ensures_if_obeys_deep_eq, obeys_key_model,
};

verus! {

/// Equal nodes hash alike, and are equal when their values are.
pub(in crate::planner) open spec fn lawful<T: Eq + Hash + DeepView>() -> bool {
    obeys_key_model::<T>() && obeys_deep_eq::<T>()
}

/// `places` are those of `wanted` in `nodes`, one for one.
pub(in crate::planner) open spec fn places_of<T: DeepView>(nodes: Seq<T>, places: Seq<usize>, wanted: Seq<T>) -> bool {
    &&& places.len() == wanted.len()
    &&& forall|i: int| 0 <= i < places.len() ==> (#[trigger] places[i]) < nodes.len()
        && nodes[places[i] as int].deep_view() == wanted[i].deep_view()
}

/// No value comes twice.
pub(in crate::planner) open spec fn distinct<T: DeepView>(nodes: Seq<T>) -> bool {
    forall|i: int, j: int| 0 <= i < j < nodes.len() ==> (#[trigger] nodes[i]).deep_view() != (#[trigger] nodes[j]).deep_view()
}

/// `index` holds the place of each of `nodes`, and nothing else.
spec fn indexed<T: Eq + Hash + DeepView>(nodes: Seq<T>, index: HashMap<T, usize>) -> bool {
    let at = index.deep_view();
    &&& hash_map_inv(&index)
    &&& forall|i: int| 0 <= i < nodes.len() ==> at.contains_key((#[trigger] nodes[i]).deep_view()) && at[nodes[i].deep_view()] == i
    &&& forall|value: T::V| #[trigger] at.contains_key(value) ==> at[value] < nodes.len()
        && nodes[at[value] as int].deep_view() == value
}

/// The places of `wanted`; what is not among `nodes` goes to their end.
fn place<T: Copy + Eq + Hash + DeepView>(
    wanted: Vec<T>, nodes: &mut Vec<T>, index: &mut HashMap<T, usize>,
) -> (places: Vec<usize>)
    requires
        lawful::<T>(),
        indexed(old(nodes)@, *old(index)),
    ensures
        indexed(final(nodes)@, *final(index)),
        old(nodes)@.is_prefix_of(final(nodes)@),
        places_of(final(nodes)@, places@, wanted@),
{
    broadcast use {
        lemma_hash_map_get_ensures_if_obeys_deep_eq,
        lemma_hash_map_insert_ensures_if_obeys_deep_eq,
        vstd::std_specs::hash::group_hash_axioms,
    };
    let ghost all = wanted@;
    let mut places = Vec::with_capacity(wanted.len());
    for node in seen: wanted
        invariant
            seen.seq() == all,
            lawful::<T>(),
            indexed(nodes@, *index),
            old(nodes)@.is_prefix_of(nodes@),
            places_of(nodes@, places@, all.take(seen.index() as int)),
    {
        let ghost before = nodes@;
        let at = if let Some(at) = index.get(&node) {
            *at
        } else {
            let at = nodes.len();
            nodes.push(node);
            index.insert(node, at);
            at
        };
        places.push(at);
        assert(all.take(seen.index() + 1) =~= all.take(seen.index() as int).push(node));
        assert(before.is_prefix_of(nodes@));
    }
    assert(all.take(all.len() as int) =~= all);
    places
}

/// An answer `successors` can give for `node`, by place: for a function
/// of the node alone, the one it gives.
#[verifier::prophetic]
pub(in crate::planner) open spec fn answered<T: DeepView, S: Fn(T) -> Vec<T>>(successors: S, nodes: Seq<T>, node: T, places: Seq<usize>) -> bool {
    exists|answer: Vec<T>| #[trigger] successors.ensures((node,), answer) && places_of(nodes, places, answer@)
}

/// The graph met from `roots`: every node once, the places of what
/// `successors` answers for each, and those of `roots`.
fn meet<T: Copy + Eq + Hash + DeepView, S: Fn(T) -> Vec<T>>(roots: Vec<T>, successors: S) -> (met: (
    Vec<T>, Vec<Vec<usize>>, Vec<usize>,
))
    requires
        lawful::<T>(),
        forall|node: T| successors.requires((node,)),
    ensures
        distinct(met.0@),
        met.1.len() == met.0.len(),
        places_of(met.0@, met.2@, roots@),
        forall|i: int| 0 <= i < met.0.len() ==> answered(successors, met.0@, #[trigger] met.0@[i], met.1@[i]@),
{
    broadcast use vstd::std_specs::hash::group_hash_axioms;
    let mut nodes: Vec<T> = Vec::new();
    let mut index = HashMap::new();
    assert(forall|value: T::V| !#[trigger] index.deep_view().contains_key(value)) by {
        reveal(hash_map_deep_view_impl);
    }
    let starts = place(roots, &mut nodes, &mut index);
    let mut graph: Vec<Vec<usize>> = Vec::new();
    while graph.len() < nodes.len()
        invariant
            lawful::<T>(),
            forall|node: T| successors.requires((node,)),
            indexed(nodes@, index),
            graph.len() <= nodes.len(),
            places_of(nodes@, starts@, roots@),
            forall|i: int| 0 <= i < graph.len() ==> answered(successors, nodes@, #[trigger] nodes@[i], graph@[i]@),
        // No list is longer. The caller's nodes run out long before.
        decreases usize::MAX - graph.len(),
    {
        let ghost before = nodes@;
        let node = nodes[graph.len()];
        let next = successors(node);
        let ghost answer = next;
        let places = place(next, &mut nodes, &mut index);
        assert(answered(successors, nodes@, node, places@)) by {
            assert(successors.ensures((node,), answer) && places_of(nodes@, places@, answer@));
        }
        assert forall|i: int| 0 <= i < graph.len() implies answered(successors, nodes@, #[trigger] nodes@[i], graph@[i]@) by {
            assert(answered(successors, before, before[i], graph@[i]@));
            let old = choose|answer: Vec<T>| #[trigger] successors.ensures((before[i],), answer) && places_of(before, graph@[i]@, answer@);
            assert(places_of(nodes@, graph@[i]@, old@));
        }
        graph.push(places);
    }
    (nodes, graph, starts)
}

/// What a walk that meets no cycle gives: no node twice, every root, and
/// behind each node all of an answer `successors` can give for it.
#[verifier::prophetic]
pub(in crate::planner) open spec fn in_link_order<T: DeepView, S: Fn(T) -> Vec<T>>(successors: S, roots: Seq<T>, items: Seq<T>) -> bool {
    &&& distinct(items)
    &&& forall|k: int| 0 <= k < roots.len() ==> comes_behind(items, -1, (#[trigger] roots[k]).deep_view())
    &&& forall|p: int| 0 <= p < items.len() ==> followed(successors, items, p, #[trigger] items[p])
}

/// A node of this value comes after place `p`.
pub(in crate::planner) open spec fn comes_behind<T: DeepView>(items: Seq<T>, p: int, value: T::V) -> bool {
    exists|q: int| p < q < items.len() && (#[trigger] items[q]).deep_view() == value
}

#[verifier::prophetic]
pub(in crate::planner) open spec fn followed<T: DeepView, S: Fn(T) -> Vec<T>>(successors: S, items: Seq<T>, p: int, node: T) -> bool {
    exists|answer: Vec<T>| #[trigger] successors.ensures((node,), answer)
        && forall|k: int| 0 <= k < answer.len() ==> comes_behind(items, p, (#[trigger] answer@[k]).deep_view())
}

/// In the graph built from the successor answers, an order lists exactly
/// what the roots reach and a reported cycle is reachable from a root.
#[verifier::prophetic]
pub(in crate::planner) open spec fn walked<T: DeepView, S: Fn(T) -> Vec<T>>(
    successors: S, roots: Seq<T>, result: Result<Vec<T>, Vec<T>>,
) -> bool {
    exists|nodes: Seq<T>, graph: Seq<Vec<usize>>, starts: Seq<usize>| {
        &&& #[trigger] met(successors, roots, nodes, graph, starts)
        &&& match result {
            Ok(items) => exists|post: Seq<usize>| #[trigger] projects(nodes, graph, starts, post, items@),
            Err(items) => exists|cycle: Seq<usize>| #[trigger] projects_cycle(nodes, graph, starts, cycle, items@),
        }
    }
}

#[verifier::prophetic]
pub(in crate::planner) open spec fn met<T: DeepView, S: Fn(T) -> Vec<T>>(
    successors: S, roots: Seq<T>, nodes: Seq<T>, graph: Seq<Vec<usize>>, starts: Seq<usize>,
) -> bool {
    &&& distinct(nodes)
    &&& graph.len() == nodes.len()
    &&& places_of(nodes, starts, roots)
    &&& forall|i: int| 0 <= i < nodes.len() ==> answered(successors, nodes, #[trigger] nodes[i], graph[i]@)
}

/// Every node `roots` reach, each before all it reaches, or the nodes
/// along a reachable cycle, the first repeated at the end.
///
/// The caller answers for its nodes: they compare and hash by value
/// ([`lawful`]).
pub(in crate::planner) fn try_reverse_postorder<T: Copy + Eq + Hash + DeepView, S: Fn(T) -> Vec<T>>(
    roots: Vec<T>, successors: S,
) -> (result: Result<Vec<T>, Vec<T>>)
    requires
        lawful::<T>(),
        forall|node: T| successors.requires((node,)),
    ensures
        walked(successors, roots@, result),
        result matches Ok(items) ==> in_link_order(successors, roots@, items@),
{
    let ghost wanted = roots@;
    let (nodes, graph, starts) = meet(roots, successors);
    assert(met(successors, wanted, nodes@, graph@, starts@));
    proof {
        assert forall|from: int, k: int| 0 <= from < graph.len() && 0 <= k < graph@[from]@.len() implies
            #[trigger] graph@[from]@[k] < graph.len() by {
            assert(answered(successors, nodes@, nodes@[from], graph@[from]@));
        }
    }
    let result = project_postorder(&nodes, &graph, &starts).expect("each successor and root is one of the nodes");
    proof {
        if result is Ok {
            let items = result->Ok_0;
            let post = choose|post: Seq<usize>| #[trigger] projects(nodes@, graph@, starts@, post, items@);
            lemma_in_link_order(successors, wanted, nodes@, graph@, starts@, post, items@);
        }
    }
    result
}

proof fn lemma_reaches_on(graph: Seq<Vec<usize>>, from: usize, mid: usize, to: usize)
    requires reaches(graph, from, mid), is_edge(graph, mid, to),
    ensures reaches(graph, from, to),
{
    let walk = choose|walk: Seq<usize>| #[trigger] is_walk(graph, walk) && walk[0] == from && walk.last() == mid;
    let longer = walk.push(to);
    assert forall|k: int| 0 <= k < longer.len() - 1 implies is_edge(graph, #[trigger] longer[k], longer[k + 1]) by {
        if k < walk.len() - 1 { assert(is_edge(graph, walk[k], walk[k + 1])); }
    }
    assert(is_walk(graph, longer));
}

proof fn lemma_in_link_order<T: DeepView, S: Fn(T) -> Vec<T>>(
    successors: S, roots: Seq<T>, nodes: Seq<T>, graph: Seq<Vec<usize>>, starts: Seq<usize>, post: Seq<usize>, items: Seq<T>,
)
    requires
        met(successors, roots, nodes, graph, starts),
        projects(nodes, graph, starts, post, items),
    ensures
        in_link_order(successors, roots, items),
{
    let n = post.len();
    assert forall|p: int, q: int| 0 <= p < q < items.len() implies
        (#[trigger] items[p]).deep_view() != (#[trigger] items[q]).deep_view() by {
        let (a, b) = (post[n - 1 - p], post[n - 1 - q]);
        assert(a != b);
        if a < b { assert(nodes[a as int].deep_view() != nodes[b as int].deep_view()); }
        else { assert(nodes[b as int].deep_view() != nodes[a as int].deep_view()); }
    }
    assert forall|k: int| 0 <= k < roots.len() implies comes_behind(items, -1, (#[trigger] roots[k]).deep_view()) by {
        let start = starts[k];
        lemma_reaches_self(graph, start);
        assert(reached(graph, starts, start));
        assert(post.contains(start));
        let at = n - 1 - post.index_of(start);
        assert(items[at] == nodes[post[n - 1 - at] as int]);
    }
    assert forall|p: int| 0 <= p < items.len() implies followed(successors, items, p, #[trigger] items[p]) by {
        let here = post[n - 1 - p];
        assert(answered(successors, nodes, nodes[here as int], graph[here as int]@));
        let answer = choose|answer: Vec<T>| #[trigger] successors.ensures((nodes[here as int],), answer)
            && places_of(nodes, graph[here as int]@, answer@);
        assert forall|k: int| 0 <= k < answer.len() implies comes_behind(items, p, (#[trigger] answer@[k]).deep_view()) by {
            let to = graph[here as int]@[k];
            assert(is_edge(graph, here, to));
            assert(post.contains(here));
            let r = choose|r: int| 0 <= r < starts.len() && #[trigger] reaches(graph, starts[r], here);
            lemma_reaches_on(graph, starts[r], here, to);
            assert(reached(graph, starts, to));
            assert(post.contains(to));
            let at = n - 1 - post.index_of(to);
            assert(post[n - 1 - at] == to);
            assert(items[at] == nodes[post[n - 1 - at] as int]);
        }
    }
}

} // verus!
