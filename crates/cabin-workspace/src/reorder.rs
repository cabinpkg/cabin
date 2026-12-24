//! Moving the nodes of a graph into the order [`crate::topo`] gives.

use vstd::prelude::*;

#[cfg(verus_only)]
use crate::topo::{in_bounds, is_edge, lemma_distinct_bounded, lemma_distinct_push, topological};

verus! {

/// `order` lists each index below `n` once.
pub open spec fn permutes(order: Seq<usize>, n: nat) -> bool {
    &&& order.len() == n
    &&& order.no_duplicates()
    &&& forall|p: int| 0 <= p < order.len() ==> #[trigger] order[p] < n
}

/// `positions` says where in `order` each index comes.
pub open spec fn locates(order: Seq<usize>, positions: Seq<usize>) -> bool {
    &&& positions.len() == order.len()
    &&& forall|p: int| 0 <= p < order.len() ==> positions[#[trigger] order[p] as int] == p
    &&& forall|i: int|
        0 <= i < positions.len() ==> (#[trigger] positions[i]) < order.len()
            && order[positions[i] as int] == i
}

/// `items` in `order`, and where each of them went. `None` when `order`
/// does not list each of them once.
pub fn reorder<T>(items: Vec<T>, order: &[usize]) -> (result: Option<(Vec<T>, Vec<usize>)>)
    ensures
        result is Some <==> permutes(order@, items@.len()),
        match result {
            Some((sorted, positions)) => {
                &&& sorted@ == Seq::new(items@.len(), |p: int| items@[order@[p] as int])
                &&& locates(order@, positions@)
            },
            None => true,
        },
{
    if order.len() != items.len() {
        return None;
    }
    let ghost all = items@;
    let mut positions = vec![0; items.len()];
    let mut slots: Vec<Option<T>> = Vec::with_capacity(items.len());
    for item in seen: items
        invariant
            slots@ == Seq::new(seen.index() as nat, |i: int| Some(all[i])),
            seen.seq() == all,
    {
        slots.push(Some(item));
        assert(slots@ =~= Seq::new(seen.index() as nat + 1, |i: int| Some(all[i])));
    }
    let mut sorted: Vec<T> = Vec::with_capacity(order.len());
    for old in seen: order
        invariant
            order.len() == all.len(),
            slots.len() == all.len(),
            positions.len() == all.len(),
            sorted@ == Seq::new(seen.index() as nat, |p: int| all[order@[p] as int]),
            forall|p: int| 0 <= p < seen.index() ==> (#[trigger] order@[p]) < all.len()
                && positions@[order@[p] as int] == p && slots@[order@[p] as int] is None,
            forall|i: int| 0 <= i < all.len() ==> #[trigger] slots@[i] == Some(all[i])
                || slots@[i] is None && order@.take(seen.index() as int).contains(i as usize),
    {
        let ghost k = seen.index() as int;
        assert(*old == order@[k]);
        if *old >= slots.len() {
            return None;
        }
        let Some(item) = slots[*old].take() else {
            proof {
                let p = order@.take(k).index_of(*old);
                assert(order@[p] == order@[k]);
            }
            return None;
        };
        assert forall|i: int| 0 <= i < all.len() implies #[trigger] slots@[i] == Some(all[i])
            || slots@[i] is None && order@.take(k + 1).contains(i as usize) by {
            let next = order@.take(k + 1);
            assert(next[k] == *old);
            if order@.take(k).contains(i as usize) {
                assert(next[order@.take(k).index_of(i as usize)] == i);
            }
        }
        positions[*old] = sorted.len();
        sorted.push(item);
        assert(sorted@ =~= Seq::new((k + 1) as nat, |p: int| all[order@[p] as int]));
    }
    proof {
        assert(order@.no_duplicates()) by {
            assert forall|p: int, q: int| 0 <= p < order.len() && 0 <= q < order.len() && p != q
                implies order@[p] != order@[q] by {
                assert(positions@[order@[p] as int] == p && positions@[order@[q] as int] == q);
            }
        }
        lemma_located(order@, positions@);
    }
    Some((sorted, positions))
}

proof fn lemma_located(order: Seq<usize>, positions: Seq<usize>)
    requires
        permutes(order, positions.len()),
        positions.len() <= usize::MAX,
        forall|p: int| 0 <= p < order.len() ==> positions[#[trigger] order[p] as int] == p,
    ensures
        locates(order, positions),
{
    assert forall|i: int| 0 <= i < positions.len() implies (#[trigger] positions[i]) < order.len()
        && order[positions[i] as int] == i by {
        if !order.contains(i as usize) {
            lemma_distinct_push(order, i as usize);
            lemma_distinct_bounded(order.push(i as usize), positions.len() as usize);
        }
        let p = order.index_of(i as usize);
        assert(positions[order[p] as int] == p);
    }
}

/// Theorem: moving the nodes of a graph into a topological order puts
/// every successor before the nodes that list it.
pub proof fn lemma_successors_first(
    graph: Seq<Vec<usize>>,
    order: Seq<usize>,
    positions: Seq<usize>,
    from: usize,
    to: usize,
)
    requires
        topological(graph, order),
        locates(order, positions),
        in_bounds(graph),
        is_edge(graph, from, to),
    ensures
        positions[to as int] < positions[from as int] < graph.len(),
{
    let k = graph[from as int]@.index_of(to);
    assert(graph[from as int]@[k] < graph.len());
    assert(order[positions[from as int] as int] == from && order[positions[to as int] as int] == to);
}

} // verus!
