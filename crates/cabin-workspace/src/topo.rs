//! The one topological sort of this crate's dependency graphs.
//!
//! The callers that build the graphs are not verified code, so the two
//! entry points ask nothing of a graph: each checks that every
//! successor and root names a node, and answers `None` when one does
//! not.  The walk recurses as deep as the longest chain of edges.

use vstd::prelude::*;

verus! {

/// Every successor index names a node.
pub open spec fn in_bounds(graph: Seq<Vec<usize>>) -> bool {
    forall|from: int, k: int|
        0 <= from < graph.len() && 0 <= k < graph[from]@.len() ==> #[trigger] graph[from]@[k]
            < graph.len()
}

/// `to` is listed among the successors of `from`.
pub open spec fn is_edge(graph: Seq<Vec<usize>>, from: usize, to: usize) -> bool {
    from < graph.len() && graph[from as int]@.contains(to)
}

/// `order` lists every node once, each one after all its successors.
pub open spec fn topological(graph: Seq<Vec<usize>>, order: Seq<usize>) -> bool {
    &&& order.len() == graph.len()
    &&& forall|p: int| 0 <= p < order.len() ==> #[trigger] order[p] < graph.len()
    &&& forall|node: usize| node < graph.len() ==> #[trigger] order.contains(node)
    &&& order.no_duplicates()
    &&& forall|p: int, q: int|
        0 <= p < order.len() && 0 <= q < order.len() && is_edge(graph, order[p], order[q]) ==> q
            < p
}

/// `cycle` is a closed walk: each node has an edge to the next, and
/// the last to the first.
pub open spec fn is_cycle(graph: Seq<Vec<usize>>, cycle: Seq<usize>) -> bool {
    &&& cycle.len() > 0
    &&& forall|k: int|
        0 <= k < cycle.len() - 1 ==> is_edge(graph, #[trigger] cycle[k], cycle[k + 1])
    &&& is_edge(graph, cycle.last(), cycle[0])
}

/// `walk` is a chain of edges: each node has an edge to the next.  One
/// node alone is a walk.
pub open spec fn is_walk(graph: Seq<Vec<usize>>, walk: Seq<usize>) -> bool {
    &&& walk.len() > 0
    &&& forall|k: int| 0 <= k < walk.len() - 1 ==> is_edge(graph, #[trigger] walk[k], walk[k + 1])
}

/// Some walk starts at `from` and ends at `to`.
pub open spec fn reaches(graph: Seq<Vec<usize>>, from: usize, to: usize) -> bool {
    exists|walk: Seq<usize>| #[trigger] is_walk(graph, walk) && walk[0] == from && walk.last() == to
}

/// `node` is reached from some node of `roots`.
pub open spec fn reached(graph: Seq<Vec<usize>>, roots: Seq<usize>, node: usize) -> bool {
    exists|k: int| 0 <= k < roots.len() && #[trigger] reaches(graph, roots[k], node)
}

/// Every root names a node.
pub open spec fn roots_in_bounds(graph: Seq<Vec<usize>>, roots: Seq<usize>) -> bool {
    forall|k: int| 0 <= k < roots.len() ==> #[trigger] roots[k] < graph.len()
}

/// `order` lists once each node `roots` reach and no other, each one
/// after all its successors.
pub open spec fn postorder(graph: Seq<Vec<usize>>, roots: Seq<usize>, order: Seq<usize>) -> bool {
    &&& order.no_duplicates()
    &&& forall|p: int| 0 <= p < order.len() ==> #[trigger] order[p] < graph.len()
    &&& forall|node: usize| #[trigger] order.contains(node) <==> reached(graph, roots, node)
    &&& forall|p: int, q: int|
        0 <= p < order.len() && 0 <= q < order.len() && is_edge(
            graph,
            #[trigger] order[p],
            #[trigger] order[q],
        ) ==> q < p
}

/// Reversing an order whose nodes follow their successors puts each
/// node before the nodes it has an edge to: in the reversed order,
/// whose place `p` holds `order[order.len() - 1 - p]`.
pub proof fn lemma_reversed_order(graph: Seq<Vec<usize>>, order: Seq<usize>)
    requires
        forall|p: int, q: int|
            0 <= p < order.len() && 0 <= q < order.len() && is_edge(graph, order[p], order[q]) ==> q
                < p,
    ensures
        forall|p: int, q: int|
            0 <= p < order.len() && 0 <= q < order.len() && is_edge(
                graph,
                #[trigger] order[order.len() - 1 - p],
                #[trigger] order[order.len() - 1 - q],
            ) ==> p < q,
{
    assert forall|p: int, q: int|
        0 <= p < order.len() && 0 <= q < order.len() && is_edge(
            graph,
            #[trigger] order[order.len() - 1 - p],
            #[trigger] order[order.len() - 1 - q],
        ) implies p < q by {
        assert(0 <= order.len() - 1 - p < order.len());
        assert(0 <= order.len() - 1 - q < order.len());
    }
}

pub proof fn lemma_reaches_self(graph: Seq<Vec<usize>>, node: usize)
    ensures
        reaches(graph, node, node),
{
    let walk = seq![node];
    assert(is_walk(graph, walk));
}

proof fn lemma_reaches_step(graph: Seq<Vec<usize>>, from: usize, mid: usize, to: usize)
    requires
        is_edge(graph, from, mid),
        reaches(graph, mid, to),
    ensures
        reaches(graph, from, to),
{
    let walk = choose|walk: Seq<usize>| #[trigger] is_walk(graph, walk) && walk[0] == mid && walk.last() == to;
    let longer = seq![from].add(walk);
    assert(longer[0] == from);
    assert(longer[1] == mid);
    assert forall|k: int| 0 <= k < longer.len() - 1 implies is_edge(graph, #[trigger] longer[k], longer[k + 1]) by {
        if k > 0 {
            assert(longer[k] == walk[k - 1]);
            assert(longer[k + 1] == walk[k]);
        }
    }
    assert(longer.last() == to);
    assert(is_walk(graph, longer));
}

/// Where `node` stands in `order`.
spec fn position(order: Seq<usize>, node: usize) -> int {
    choose|p: int| 0 <= p < order.len() && order[p] == node
}

/// Each step along a chain of edges moves at least one place towards
/// the front of `order`.
proof fn lemma_walk_descends(graph: Seq<Vec<usize>>, order: Seq<usize>, walk: Seq<usize>, k: int)
    requires
        topological(graph, order),
        forall|j: int| 0 <= j < walk.len() ==> #[trigger] walk[j] < graph.len(),
        forall|j: int| 0 <= j < walk.len() - 1 ==> is_edge(graph, #[trigger] walk[j], walk[j + 1]),
        0 <= k < walk.len(),
    ensures
        position(order, walk[k]) + k <= position(order, walk[0]),
    decreases k,
{
    if k > 0 {
        lemma_walk_descends(graph, order, walk, k - 1);
        assert(order.contains(walk[k - 1]));
        assert(order.contains(walk[k]));
        let p = position(order, walk[k - 1]);
        let q = position(order, walk[k]);
        assert(is_edge(graph, order[p], order[q]));
    }
}

/// A graph that has an order has no cycle, so [`topological_order`]
/// returns an order for exactly the graphs in bounds without one.
pub proof fn lemma_ordered_is_acyclic(graph: Seq<Vec<usize>>, order: Seq<usize>, cycle: Seq<usize>)
    requires
        topological(graph, order),
        is_cycle(graph, cycle),
    ensures
        false,
{
    assert forall|j: int| 0 <= j < cycle.len() implies #[trigger] cycle[j] < graph.len() by {
        if j < cycle.len() - 1 {
            assert(is_edge(graph, cycle[j], cycle[j + 1]));
        } else {
            assert(cycle[j] == cycle.last());
        }
    }
    lemma_walk_descends(graph, order, cycle, cycle.len() - 1);
    assert(order.contains(cycle.last()));
    assert(order.contains(cycle[0]));
    let p = position(order, cycle.last());
    let q = position(order, cycle[0]);
    assert(is_edge(graph, order[p], order[q]));
}

/// `nodes` holds distinct nodes below `n`: at most `n` of them, and
/// exactly `n` if it lists every such node.
pub(crate) proof fn lemma_distinct_bounded(nodes: Seq<usize>, n: usize)
    requires
        nodes.no_duplicates(),
        forall|k: int| 0 <= k < nodes.len() ==> nodes[k] < n,
    ensures
        nodes.len() <= n,
        (forall|v: usize| v < n ==> nodes.contains(v)) ==> nodes.len() == n,
{
    let f = |v: usize| v as int;
    let ids = nodes.map_values(f);
    let range = vstd::set_lib::set_int_range(0, n as int);
    nodes.lemma_no_duplicates_injective(f);
    ids.unique_seq_to_set();
    ids.to_set_ensures();
    vstd::set_lib::lemma_int_range(0, n as int);
    vstd::set_lib::lemma_len_subset(ids.to_set(), range);
    if forall|v: usize| v < n ==> nodes.contains(v) {
        assert forall|i: int| #[trigger] range.contains(i) implies ids.contains(i) by {
            let v = i as usize;
            assert(nodes.contains(v));
            let k = choose|k: int| 0 <= k < nodes.len() && nodes[k] == v;
            assert(ids[k] == i);
        }
        vstd::set_lib::lemma_len_subset(range, ids.to_set());
    }
}

pub(crate) proof fn lemma_distinct_push(nodes: Seq<usize>, node: usize)
    requires
        nodes.no_duplicates(),
        !nodes.contains(node),
    ensures
        nodes.push(node).no_duplicates(),
{
    let longer = nodes.push(node);
    assert forall|i: int, j: int| 0 <= i < longer.len() && 0 <= j < longer.len() && i != j implies longer[i]
        != longer[j] by {
        if i < nodes.len() {
            assert(longer[i] == nodes[i]);
        }
        if j < nodes.len() {
            assert(longer[j] == nodes[j]);
        }
    }
}

proof fn lemma_distinct_subrange(nodes: Seq<usize>, from: int, to: int)
    requires
        nodes.no_duplicates(),
        0 <= from <= to <= nodes.len(),
    ensures
        nodes.subrange(from, to).no_duplicates(),
{
    let part = nodes.subrange(from, to);
    assert forall|i: int, j: int| 0 <= i < part.len() && 0 <= j < part.len() && i != j implies part[i]
        != part[j] by {
        assert(part[i] == nodes[from + i]);
        assert(part[j] == nodes[from + j]);
    }
}

#[derive(Clone, Copy)]
enum Mark {
    New,
    Open,
    Done,
}

/// The state of the walk: `path` is the open nodes, a chain of edges,
/// and `order` is the done nodes, each after its successors.
#[verifier::opaque]
spec fn walking(graph: Seq<Vec<usize>>, marks: Seq<Mark>, path: Seq<usize>, order: Seq<usize>) -> bool {
    &&& marks.len() == graph.len()
    &&& forall|k: int|
        0 <= k < path.len() ==> #[trigger] path[k] < graph.len() && marks[path[k] as int] is Open
    &&& forall|v: usize| v < marks.len() && #[trigger] marks[v as int] is Open ==> path.contains(v)
    &&& forall|k: int| 0 <= k < path.len() - 1 ==> is_edge(graph, #[trigger] path[k], path[k + 1])
    &&& path.no_duplicates()
    &&& forall|p: int|
        0 <= p < order.len() ==> #[trigger] order[p] < graph.len() && marks[order[p] as int] is Done
    &&& forall|v: usize| v < marks.len() && #[trigger] marks[v as int] is Done ==> order.contains(v)
    &&& order.no_duplicates()
    &&& forall|p: int, to: usize|
        0 <= p < order.len() && #[trigger] is_edge(graph, order[p], to) ==> exists|q: int|
            0 <= q < p && #[trigger] order[q] == to
}

/// Opening `node` keeps the walk's state.
proof fn lemma_open(
    graph: Seq<Vec<usize>>,
    marks: Seq<Mark>,
    path: Seq<usize>,
    order: Seq<usize>,
    node: usize,
)
    requires
        walking(graph, marks, path, order),
        node < graph.len(),
        marks[node as int] is New,
        path.len() > 0 ==> is_edge(graph, path.last(), node),
    ensures
        walking(graph, marks.update(node as int, Mark::Open), path.push(node), order),
{
    reveal(walking);
    let opened = marks.update(node as int, Mark::Open);
    let longer = path.push(node);
    assert forall|a: int| 0 <= a < path.len() implies path[a] != node by {
        assert(marks[path[a] as int] is Open);
    }
    lemma_distinct_push(path, node);
    assert forall|v: usize| v < opened.len() && #[trigger] opened[v as int] is Open implies longer.contains(v) by {
        if v == node {
            assert(longer[longer.len() - 1] == node);
        } else {
            let k = choose|k: int| 0 <= k < path.len() && path[k] == v;
            assert(longer[k] == v);
        }
    }
}

/// Closing the open node whose successors are all done keeps the
/// walk's state.
proof fn lemma_close(
    graph: Seq<Vec<usize>>,
    marks: Seq<Mark>,
    path: Seq<usize>,
    order: Seq<usize>,
    node: usize,
)
    requires
        in_bounds(graph),
        walking(graph, marks, path, order),
        path.len() > 0,
        path.last() == node,
        forall|j: int|
            0 <= j < graph[node as int]@.len() ==> marks[#[trigger] graph[node as int]@[j] as int] is Done,
    ensures
        walking(graph, marks.update(node as int, Mark::Done), path.drop_last(), order.push(node)),
{
    reveal(walking);
    let closed = marks.update(node as int, Mark::Done);
    let shorter = path.drop_last();
    let longer = order.push(node);
    assert(path[path.len() - 1] == node);
    assert forall|p: int| 0 <= p < order.len() implies order[p] != node by {
        assert(marks[order[p] as int] is Done);
    }
    lemma_distinct_push(order, node);
    lemma_distinct_subrange(path, 0, path.len() - 1);
    assert(shorter == path.subrange(0, path.len() - 1));
    assert forall|k: int| 0 <= k < shorter.len() implies #[trigger] shorter[k] < graph.len()
        && closed[shorter[k] as int] is Open by {
        assert(path[k] == shorter[k]);
    }
    assert forall|v: usize| v < closed.len() && #[trigger] closed[v as int] is Open implies shorter.contains(v) by {
        let k = choose|k: int| 0 <= k < path.len() && path[k] == v;
        assert(shorter[k] == v);
    }
    assert forall|v: usize| v < closed.len() && #[trigger] closed[v as int] is Done implies longer.contains(v) by {
        if v == node {
            assert(longer[longer.len() - 1] == node);
        } else {
            let p = choose|p: int| 0 <= p < order.len() && order[p] == v;
            assert(longer[p] == v);
        }
    }
    assert forall|p: int, to: usize| 0 <= p < longer.len() && #[trigger] is_edge(graph, longer[p], to) implies exists|q: int|
        0 <= q < p && #[trigger] longer[q] == to by {
        let q = if p == longer.len() - 1 {
            let j = choose|j: int| 0 <= j < graph[node as int]@.len() && graph[node as int]@[j] == to;
            assert(graph[node as int]@[j] < graph.len());
            choose|q: int| 0 <= q < order.len() && order[q] == to
        } else {
            choose|q: int| 0 <= q < p && order[q] == to
        };
        assert(longer[q] == to);
    }
}

/// An edge back to an open node closes a cycle: the path from that
/// node onwards, which passes no node twice.
proof fn lemma_back_edge(
    graph: Seq<Vec<usize>>,
    marks: Seq<Mark>,
    path: Seq<usize>,
    order: Seq<usize>,
    node: usize,
)
    requires
        walking(graph, marks, path, order),
        node < graph.len(),
        marks[node as int] is Open,
        path.len() > 0 ==> is_edge(graph, path.last(), node),
    ensures
        path.contains(node),
        forall|start: int|
            0 <= start < path.len() && path[start] == node ==> is_cycle(
                graph,
                #[trigger] path.subrange(start, path.len() as int),
            ) && path.subrange(start, path.len() as int).no_duplicates(),
{
    reveal(walking);
    assert forall|start: int| 0 <= start < path.len() && path[start] == node implies is_cycle(
        graph,
        #[trigger] path.subrange(start, path.len() as int),
    ) && path.subrange(start, path.len() as int).no_duplicates() by {
        let cycle = path.subrange(start, path.len() as int);
        lemma_distinct_subrange(path, start, path.len() as int);
        assert(cycle.last() == path.last());
        assert forall|k: int| 0 <= k < cycle.len() - 1 implies is_edge(graph, #[trigger] cycle[k], cycle[k + 1]) by {
            assert(cycle[k] == path[start + k]);
            assert(cycle[k + 1] == path[start + k + 1]);
        }
    }
}

/// Everything a done node reaches is done.
proof fn lemma_done_reaches(
    graph: Seq<Vec<usize>>,
    marks: Seq<Mark>,
    path: Seq<usize>,
    order: Seq<usize>,
    from: usize,
    to: usize,
)
    requires
        walking(graph, marks, path, order),
        from < marks.len(),
        marks[from as int] is Done,
        reaches(graph, from, to),
    ensures
        to < marks.len(),
        marks[to as int] is Done,
{
    let walk = choose|walk: Seq<usize>| #[trigger] is_walk(graph, walk) && walk[0] == from && walk.last() == to;
    lemma_done_along(graph, marks, path, order, walk, walk.len() - 1);
}

proof fn lemma_done_along(
    graph: Seq<Vec<usize>>,
    marks: Seq<Mark>,
    path: Seq<usize>,
    order: Seq<usize>,
    walk: Seq<usize>,
    k: int,
)
    requires
        walking(graph, marks, path, order),
        is_walk(graph, walk),
        walk[0] < marks.len(),
        marks[walk[0] as int] is Done,
        0 <= k < walk.len(),
    ensures
        walk[k] < marks.len(),
        marks[walk[k] as int] is Done,
    decreases k,
{
    reveal(walking);
    if k > 0 {
        lemma_done_along(graph, marks, path, order, walk, k - 1);
        assert(is_edge(graph, walk[k - 1], walk[k]));
        let p = choose|p: int| 0 <= p < order.len() && order[p] == walk[k - 1];
        let q = choose|q: int| 0 <= q < p && order[q] == walk[k];
    }
}

fn visit(
    graph: &[Vec<usize>],
    node: usize,
    marks: &mut Vec<Mark>,
    path: &mut Vec<usize>,
    order: &mut Vec<usize>,
) -> (result: Result<(), Vec<usize>>)
    requires
        in_bounds(graph@),
        node < graph.len(),
        old(marks)@.len() == graph@.len(),
        walking(graph@, old(marks)@, old(path)@, old(order)@),
        old(path)@.len() > 0 ==> is_edge(graph@, old(path)@.last(), node),
        old(path)@.len() <= graph@.len(),
    ensures
        match result {
            Ok(()) => {
                &&& walking(graph@, final(marks)@, final(path)@, final(order)@)
                &&& final(path)@ == old(path)@
                &&& final(marks)@.len() == graph@.len()
                &&& final(marks)@[node as int] is Done
                &&& forall|v: int|
                    0 <= v < old(marks)@.len() && old(marks)@[v] is Done ==> #[trigger] final(marks)@[v] is Done
                &&& forall|v: usize|
                    v < final(marks)@.len() && #[trigger] final(marks)@[v as int] is Done ==> old(
                        marks,
                    )@[v as int] is Done || reaches(graph@, node, v)
            },
            Err(cycle) => {
                &&& is_cycle(graph@, cycle@)
                &&& cycle@.no_duplicates()
                &&& reaches(graph@, node, cycle@[0])
            },
        },
    decreases graph@.len() - old(path)@.len(),
{
    match marks[node] {
        Mark::Done => return Ok(()),
        Mark::Open => {
            proof {
                lemma_back_edge(graph@, marks@, path@, order@, node);
            }
            let mut start = 0;
            while path[start] != node
                invariant
                    start < path.len(),
                    exists|k: int| start <= k < path@.len() && path@[k] == node,
                decreases path.len() - start,
            {
                start += 1;
            }
            let mut cycle = Vec::new();
            let mut k = start;
            while k < path.len()
                invariant
                    start <= k <= path.len(),
                    cycle@ =~= path@.subrange(start as int, k as int),
                decreases path.len() - k,
            {
                cycle.push(path[k]);
                k += 1;
            }
            proof {
                assert(cycle@ == path@.subrange(start as int, path@.len() as int));
                assert(cycle@[0] == node);
                lemma_reaches_self(graph@, node);
            }
            return Err(cycle);
        },
        Mark::New => {},
    }
    proof {
        lemma_open(graph@, marks@, path@, order@, node);
        reveal(walking);
        lemma_distinct_bounded(path@.push(node), graph.len());
    }
    marks.set(node, Mark::Open);
    path.push(node);
    let mut k = 0;
    while k < graph[node].len()
        invariant
            in_bounds(graph@),
            node < graph.len(),
            walking(graph@, marks@, path@, order@),
            path@ == old(path)@.push(node),
            path@.len() <= graph@.len(),
            marks@.len() == graph@.len(),
            k <= graph@[node as int]@.len(),
            forall|j: int| 0 <= j < k ==> marks@[#[trigger] graph@[node as int]@[j] as int] is Done,
            forall|v: int|
                0 <= v < marks@.len() && old(marks)@[v] is Done ==> #[trigger] marks@[v] is Done,
            forall|v: usize|
                v < marks@.len() && #[trigger] marks@[v as int] is Done ==> old(marks)@[v as int] is Done
                    || reaches(graph@, node, v),
        decreases graph@[node as int]@.len() - k,
    {
        let next = graph[node][k];
        assert(graph@[node as int]@[k as int] == next);
        assert(path@.last() == node);
        proof {
            assert(is_edge(graph@, node, next));
            assert forall|v: usize| #[trigger] reaches(graph@, next, v) implies reaches(graph@, node, v) by {
                lemma_reaches_step(graph@, node, next, v);
            }
        }
        visit(graph, next, marks, path, order)?;
        k += 1;
    }
    proof {
        assert(path@.last() == node);
        lemma_close(graph@, marks@, path@, order@, node);
        assert(path@.drop_last() =~= old(path)@);
    }
    path.pop();
    let ghost open = marks@;
    marks.set(node, Mark::Done);
    order.push(node);
    proof {
        lemma_reaches_self(graph@, node);
        assert forall|v: usize|
            v < marks@.len() && #[trigger] marks@[v as int] is Done implies old(marks)@[v as int] is Done
            || reaches(graph@, node, v) by {
            if v != node {
                assert(open[v as int] is Done);
            }
        }
    }
    Ok(())
}

/// The walk of [`postorder_from`], for a graph and roots in bounds.
fn walk_from(graph: &[Vec<usize>], roots: &[usize]) -> (result: Result<Vec<usize>, Vec<usize>>)
    requires
        in_bounds(graph@),
        roots_in_bounds(graph@, roots@),
    ensures
        match result {
            Ok(order) => postorder(graph@, roots@, order@),
            Err(cycle) => {
                &&& is_cycle(graph@, cycle@)
                &&& cycle@.no_duplicates()
                &&& reached(graph@, roots@, cycle@[0])
            },
        },
{
    let mut marks = Vec::new();
    while marks.len() < graph.len()
        invariant
            marks.len() <= graph.len(),
            forall|v: int| 0 <= v < marks@.len() ==> #[trigger] marks@[v] is New,
        decreases graph.len() - marks.len(),
    {
        marks.push(Mark::New);
    }
    proof {
        reveal(walking);
    }
    let mut path = Vec::new();
    let mut order = Vec::new();
    let mut i = 0;
    while i < roots.len()
        invariant
            in_bounds(graph@),
            roots_in_bounds(graph@, roots@),
            i <= roots.len(),
            marks@.len() == graph@.len(),
            walking(graph@, marks@, path@, order@),
            path@.len() == 0,
            forall|k: int| 0 <= k < i ==> marks@[#[trigger] roots@[k] as int] is Done,
            forall|v: usize|
                v < marks@.len() && #[trigger] marks@[v as int] is Done ==> exists|k: int|
                    0 <= k < i && #[trigger] reaches(graph@, roots@[k], v),
        decreases roots.len() - i,
    {
        let ghost before = marks@;
        visit(graph, roots[i], &mut marks, &mut path, &mut order)?;
        proof {
            assert forall|v: usize|
                v < marks@.len() && #[trigger] marks@[v as int] is Done implies exists|k: int|
                0 <= k < i + 1 && #[trigger] reaches(graph@, roots@[k], v) by {
                if !(before[v as int] is Done) {
                    assert(reaches(graph@, roots@[i as int], v));
                }
            }
        }
        i += 1;
    }
    proof {
        reveal(walking);
        assert forall|node: usize| #[trigger] order@.contains(node) <==> reached(graph@, roots@, node) by {
            if order@.contains(node) {
                let p = choose|p: int| 0 <= p < order@.len() && order@[p] == node;
                assert(marks@[order@[p] as int] is Done);
            }
            if reached(graph@, roots@, node) {
                let k = choose|k: int| 0 <= k < roots@.len() && #[trigger] reaches(graph@, roots@[k], node);
                lemma_done_reaches(graph@, marks@, path@, order@, roots@[k], node);
            }
        }
        assert forall|p: int, q: int|
            0 <= p < order@.len() && 0 <= q < order@.len() && is_edge(
                graph@,
                #[trigger] order@[p],
                #[trigger] order@[q],
            ) implies q < p by {
            let earlier = choose|e: int| 0 <= e < p && order@[e] == order@[q];
        }
    }
    Ok(order)
}

/// The walk of [`topological_order`], for a graph in bounds.
fn walk_all(graph: &[Vec<usize>]) -> (result: Result<Vec<usize>, Vec<usize>>)
    requires
        in_bounds(graph@),
    ensures
        match result {
            Ok(order) => topological(graph@, order@),
            Err(cycle) => is_cycle(graph@, cycle@) && cycle@.no_duplicates(),
        },
{
    let mut roots = Vec::new();
    while roots.len() < graph.len()
        invariant
            forall|k: int| 0 <= k < roots@.len() ==> #[trigger] roots@[k] == k,
            roots.len() <= graph.len(),
        decreases graph.len() - roots.len(),
    {
        roots.push(roots.len());
    }
    let order = walk_from(graph, &roots)?;
    proof {
        assert forall|node: usize| node < graph@.len() implies #[trigger] order@.contains(node) by {
            lemma_reaches_self(graph@, node);
            assert(reaches(graph@, roots@[node as int], node));
        }
        lemma_distinct_bounded(order@, graph.len());
    }
    Ok(order)
}

/// Whether each of `indices` is below `bound`.
pub fn all_below(indices: &[usize], bound: usize) -> (below: bool)
    ensures
        below == forall|k: int| 0 <= k < indices@.len() ==> #[trigger] indices@[k] < bound,
{
    let mut k = 0;
    while k < indices.len()
        invariant
            k <= indices@.len(),
            forall|j: int| 0 <= j < k ==> #[trigger] indices@[j] < bound,
        decreases indices.len() - k,
    {
        if indices[k] >= bound {
            return false;
        }
        k += 1;
    }
    true
}

/// Whether every successor index names a node.
fn bounded(graph: &[Vec<usize>]) -> (bounded: bool)
    ensures
        bounded == in_bounds(graph@),
{
    let mut from = 0;
    while from < graph.len()
        invariant
            from <= graph@.len(),
            forall|f: int, k: int|
                0 <= f < from && 0 <= k < graph@[f]@.len() ==> #[trigger] graph@[f]@[k] < graph@.len(),
        decreases graph.len() - from,
    {
        if !all_below(graph[from].as_slice(), graph.len()) {
            return false;
        }
        from += 1;
    }
    true
}

/// The nodes `roots` reach, each after all its successors, or a cycle.
/// `None` for a graph whose successors or roots do not all name a node.
///
/// The order is the one a depth-first walk from each root in turn
/// finishes nodes in, following successors as listed.
///
/// # Errors
/// A cycle reachable from one of the roots, with no node repeated.
pub fn postorder_from(graph: &[Vec<usize>], roots: &[usize]) -> (result: Option<
    Result<Vec<usize>, Vec<usize>>,
>)
    ensures
        result is Some <==> in_bounds(graph@) && roots_in_bounds(graph@, roots@),
        match result {
            Some(Ok(order)) => postorder(graph@, roots@, order@),
            Some(Err(cycle)) => {
                &&& is_cycle(graph@, cycle@)
                &&& cycle@.no_duplicates()
                &&& reached(graph@, roots@, cycle@[0])
            },
            None => true,
        },
{
    if bounded(graph) && all_below(roots, graph.len()) {
        Some(walk_from(graph, roots))
    } else {
        None
    }
}

/// Sort the nodes of `graph` so that each follows its successors, or
/// return a cycle.  `graph[node]` lists the successors of `node`.
/// `None` for a graph with a successor that names no node.
///
/// The order is the one a depth-first walk from node 0 upwards
/// finishes nodes in, following successors as listed.
///
/// # Errors
/// A cycle of `graph` that passes no node twice: each node has an
/// edge to the next, and the last to the first.
pub fn topological_order(graph: &[Vec<usize>]) -> (result: Option<Result<Vec<usize>, Vec<usize>>>)
    ensures
        result is Some <==> in_bounds(graph@),
        match result {
            Some(Ok(order)) => topological(graph@, order@),
            Some(Err(cycle)) => is_cycle(graph@, cycle@) && cycle@.no_duplicates(),
            None => true,
        },
{
    if bounded(graph) {
        Some(walk_all(graph))
    } else {
        None
    }
}

} // verus!

#[cfg(test)]
mod tests {
    use super::{postorder_from, topological_order};

    /// Verus proves the answer is valid; which valid answer comes
    /// back is plain code, and build plans follow it.
    #[test]
    fn finishes_nodes_depth_first_from_node_zero() {
        // 0 -> {2, 1}, 1 -> 3, 2 -> 3, and 4 alone.
        let graph = [vec![2, 1], vec![3], vec![3], vec![], vec![]];
        assert_eq!(topological_order(&graph), Some(Ok(vec![3, 2, 1, 0, 4])));
    }

    #[test]
    fn finishes_only_the_nodes_the_roots_reach() {
        // 0 -> {2, 1}, 1 -> 3, 2 -> 3, and 4 -> 3 unreachable from the roots.
        let graph = [vec![2, 1], vec![3], vec![3], vec![], vec![3]];
        assert_eq!(postorder_from(&graph, &[0]), Some(Ok(vec![3, 2, 1, 0])));
        assert_eq!(postorder_from(&graph, &[1, 0]), Some(Ok(vec![3, 1, 2, 0])));
    }

    #[test]
    fn reports_only_a_cycle_the_roots_reach() {
        // 0 stands alone, 1 loops on itself, and 2 leads to 3 -> 4 -> 3.
        let graph = [vec![], vec![1], vec![3], vec![4], vec![3]];
        assert_eq!(postorder_from(&graph, &[]), Some(Ok(vec![])));
        assert_eq!(postorder_from(&graph, &[0]), Some(Ok(vec![0])));
        assert_eq!(postorder_from(&graph, &[1]), Some(Err(vec![1])));
        assert_eq!(postorder_from(&graph, &[0, 2]), Some(Err(vec![3, 4])));
    }

    #[test]
    fn reports_the_first_cycle_from_the_node_it_closes_on() {
        // 0 -> 1 -> 2 -> 1.
        let graph = [vec![1], vec![2], vec![1]];
        assert_eq!(topological_order(&graph), Some(Err(vec![1, 2])));
    }

    #[test]
    fn answers_none_for_a_successor_or_a_root_that_names_no_node() {
        // 1 -> 2 names no node, and no root reaches it.
        let graph = [vec![], vec![2]];
        assert_eq!(topological_order(&graph), None);
        assert_eq!(postorder_from(&graph, &[0]), None);
        assert_eq!(postorder_from(&[vec![]], &[1]), None);
    }
}
