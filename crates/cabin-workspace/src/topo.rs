//! The one topological sort of this crate's dependency graphs.
//!
//! The callers that build the graphs are not verified code, so
//! `in_bounds` is theirs to keep: the walk panics on the bounds check
//! when it meets a successor or a root that names no node.  It recurses
//! as deep as the longest chain of edges.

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

/// No node occurs twice in `nodes`.  Opaque so that only the proofs
/// about a repeated node compare every pair.
#[verifier::opaque]
pub open spec fn distinct(nodes: Seq<usize>) -> bool {
    forall|a: int, b: int| 0 <= a < b < nodes.len() ==> nodes[a] != nodes[b]
}

/// `order` lists every node once, each one after all its successors.
pub open spec fn topological(graph: Seq<Vec<usize>>, order: Seq<usize>) -> bool {
    &&& order.len() == graph.len()
    &&& forall|p: int| 0 <= p < order.len() ==> #[trigger] order[p] < graph.len()
    &&& forall|node: usize| node < graph.len() ==> #[trigger] order.contains(node)
    &&& distinct(order)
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

proof fn lemma_reaches_self(graph: Seq<Vec<usize>>, node: usize)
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
/// returns an order for exactly the graphs without one.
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

#[derive(Clone, Copy)]
enum Mark {
    New,
    Open,
    Done,
}

spec fn new_count(marks: Seq<Mark>) -> nat
    decreases marks.len(),
{
    if marks.len() == 0 {
        0
    } else {
        new_count(marks.drop_last()) + if marks.last() is New {
            1nat
        } else {
            0nat
        }
    }
}

proof fn lemma_marked(marks: Seq<Mark>, at: int, mark: Mark)
    requires
        0 <= at < marks.len(),
        marks[at] is New,
        !(mark is New),
    ensures
        new_count(marks.update(at, mark)) + 1 == new_count(marks),
    decreases marks.len(),
{
    let after = marks.update(at, mark);
    if at == marks.len() - 1 {
        assert(after.drop_last() =~= marks.drop_last());
    } else {
        assert(after.drop_last() =~= marks.drop_last().update(at, mark));
        lemma_marked(marks.drop_last(), at, mark);
    }
}

proof fn lemma_remarked(marks: Seq<Mark>, at: int, mark: Mark)
    requires
        0 <= at < marks.len(),
        !(marks[at] is New),
        !(mark is New),
    ensures
        new_count(marks.update(at, mark)) == new_count(marks),
    decreases marks.len(),
{
    let after = marks.update(at, mark);
    if at == marks.len() - 1 {
        assert(after.drop_last() =~= marks.drop_last());
    } else {
        assert(after.drop_last() =~= marks.drop_last().update(at, mark));
        lemma_remarked(marks.drop_last(), at, mark);
    }
}

proof fn lemma_none_new(marks: Seq<Mark>)
    requires
        forall|v: int| 0 <= v < marks.len() ==> !(#[trigger] marks[v] is New),
    ensures
        new_count(marks) == 0,
    decreases marks.len(),
{
    if marks.len() > 0 {
        lemma_none_new(marks.drop_last());
    }
}

/// The state of the walk: `path` is the open nodes, a chain of edges,
/// and `order` is the done nodes, each after its successors.
#[verifier::opaque]
spec fn walking(graph: Seq<Vec<usize>>, marks: Seq<Mark>, path: Seq<usize>, order: Seq<usize>) -> bool {
    &&& marks.len() == graph.len()
    &&& path.len() + order.len() + new_count(marks) == graph.len()
    &&& forall|k: int|
        0 <= k < path.len() ==> #[trigger] path[k] < graph.len() && marks[path[k] as int] is Open
    &&& forall|v: usize| v < marks.len() && #[trigger] marks[v as int] is Open ==> path.contains(v)
    &&& forall|k: int| 0 <= k < path.len() - 1 ==> is_edge(graph, #[trigger] path[k], path[k + 1])
    &&& distinct(path)
    &&& forall|p: int|
        0 <= p < order.len() ==> #[trigger] order[p] < graph.len() && marks[order[p] as int] is Done
    &&& forall|v: usize| v < marks.len() && #[trigger] marks[v as int] is Done ==> order.contains(v)
    &&& distinct(order)
    &&& forall|p: int, q: int|
        0 <= p < order.len() && 0 <= q < order.len() && is_edge(graph, order[p], order[q]) ==> q
            < p
    &&& forall|p: int, to: usize|
        0 <= p < order.len() && #[trigger] is_edge(graph, order[p], to) ==> order.contains(to)
}

proof fn lemma_distinct_push(nodes: Seq<usize>, node: usize)
    requires
        distinct(nodes),
        !nodes.contains(node),
    ensures
        distinct(nodes.push(node)),
{
    reveal(distinct);
    let longer = nodes.push(node);
    assert forall|a: int, b: int| 0 <= a < b < longer.len() implies longer[a] != longer[b] by {
        assert(longer[a] == nodes[a]);
    }
}

proof fn lemma_distinct_subrange(nodes: Seq<usize>, from: int, to: int)
    requires
        distinct(nodes),
        0 <= from <= to <= nodes.len(),
    ensures
        distinct(nodes.subrange(from, to)),
{
    reveal(distinct);
    let part = nodes.subrange(from, to);
    assert forall|a: int, b: int| 0 <= a < b < part.len() implies part[a] != part[b] by {
        assert(part[a] == nodes[from + a]);
        assert(part[b] == nodes[from + b]);
    }
}

proof fn lemma_distinct_drop_last(nodes: Seq<usize>)
    requires
        distinct(nodes),
        nodes.len() > 0,
    ensures
        distinct(nodes.drop_last()),
        !nodes.drop_last().contains(nodes.last()),
{
    reveal(distinct);
    let shorter = nodes.drop_last();
    assert forall|a: int| 0 <= a < shorter.len() implies shorter[a] != nodes.last() by {
        assert(shorter[a] == nodes[a]);
    }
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
        new_count(marks.update(node as int, Mark::Open)) + 1 == new_count(marks),
{
    reveal(walking);
    let opened = marks.update(node as int, Mark::Open);
    let longer = path.push(node);
    lemma_marked(marks, node as int, Mark::Open);
    assert forall|a: int| 0 <= a < path.len() implies path[a] != node by {
        assert(marks[path[a] as int] is Open);
    }
    lemma_distinct_push(path, node);
    assert forall|v: usize| v < opened.len() && #[trigger] opened[v as int] is Open implies longer.contains(v) by {
        if v == node {
            assert(longer[longer.len() - 1] == node);
        } else {
            assert(marks[v as int] is Open);
            let k = choose|k: int| 0 <= k < path.len() && path[k] == v;
            assert(longer[k] == v);
        }
    }
    assert forall|v: usize| v < opened.len() && #[trigger] opened[v as int] is Done implies order.contains(v) by {
        assert(marks[v as int] is Done);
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
        new_count(marks.update(node as int, Mark::Done)) == new_count(marks),
{
    reveal(walking);
    let closed = marks.update(node as int, Mark::Done);
    let shorter = path.drop_last();
    let longer = order.push(node);
    assert(path[path.len() - 1] == node);
    assert(marks[node as int] is Open);
    lemma_remarked(marks, node as int, Mark::Done);
    assert forall|p: int| 0 <= p < order.len() implies order[p] != node by {
        assert(marks[order[p] as int] is Done);
    }
    lemma_distinct_push(order, node);
    lemma_distinct_drop_last(path);
    assert forall|k: int| 0 <= k < shorter.len() implies #[trigger] shorter[k] < graph.len()
        && closed[shorter[k] as int] is Open by {
        assert(path[k] == shorter[k]);
        assert(shorter.contains(shorter[k]));
    }
    assert forall|v: usize| v < closed.len() && #[trigger] closed[v as int] is Open implies shorter.contains(v) by {
        assert(marks[v as int] is Open);
        let k = choose|k: int| 0 <= k < path.len() && path[k] == v;
        assert(shorter[k] == v);
    }
    assert forall|v: usize| v < closed.len() && #[trigger] closed[v as int] is Done implies longer.contains(v) by {
        if v == node {
            assert(longer[longer.len() - 1] == node);
        } else {
            assert(marks[v as int] is Done);
            let p = choose|p: int| 0 <= p < order.len() && order[p] == v;
            assert(longer[p] == v);
        }
    }
    assert forall|p: int, to: usize| 0 <= p < longer.len() && #[trigger] is_edge(graph, longer[p], to) implies longer.contains(
        to,
    ) by {
        if p == longer.len() - 1 {
            let j = choose|j: int| 0 <= j < graph[node as int]@.len() && graph[node as int]@[j] == to;
            assert(graph[node as int]@[j] < graph.len());
            assert(marks[to as int] is Done);
            assert(order.contains(to));
        } else {
            assert(longer[p] == order[p]);
            assert(is_edge(graph, order[p], to));
        }
        let q = choose|q: int| 0 <= q < order.len() && order[q] == to;
        assert(longer[q] == to);
    }
    assert forall|p: int, q: int|
        0 <= p < longer.len() && 0 <= q < longer.len() && is_edge(graph, longer[p], longer[q]) implies q
        < p by {
        if p < longer.len() - 1 && q < longer.len() - 1 {
            assert(is_edge(graph, order[p], order[q]));
        } else if p < longer.len() - 1 {
            // An edge into the node being closed would make it done already.
            assert(is_edge(graph, order[p], node));
            assert(order.contains(node));
        } else if q == p {
            // The node being closed is not its own successor: those are done.
            let j = choose|j: int| 0 <= j < graph[node as int]@.len() && graph[node as int]@[j] == node;
            assert(marks[graph[node as int]@[j] as int] is Done);
        }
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
            ) && distinct(path.subrange(start, path.len() as int)),
{
    reveal(walking);
    assert forall|start: int| 0 <= start < path.len() && path[start] == node implies is_cycle(
        graph,
        #[trigger] path.subrange(start, path.len() as int),
    ) && distinct(path.subrange(start, path.len() as int)) by {
        let cycle = path.subrange(start, path.len() as int);
        lemma_distinct_subrange(path, start, path.len() as int);
        assert(cycle.last() == path.last());
        assert forall|k: int| 0 <= k < cycle.len() - 1 implies is_edge(graph, #[trigger] cycle[k], cycle[k + 1]) by {
            assert(cycle[k] == path[start + k]);
            assert(cycle[k + 1] == path[start + k + 1]);
        }
    }
}

/// A done node's successors are done.
proof fn lemma_done_step(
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
        is_edge(graph, from, to),
    ensures
        to < marks.len(),
        marks[to as int] is Done,
{
    reveal(walking);
    assert(order.contains(from));
    let p = choose|p: int| 0 <= p < order.len() && order[p] == from;
    assert(is_edge(graph, order[p], to));
    assert(order.contains(to));
    let q = choose|q: int| 0 <= q < order.len() && order[q] == to;
    assert(order[q] < graph.len() && marks[order[q] as int] is Done);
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
    if k > 0 {
        lemma_done_along(graph, marks, path, order, walk, k - 1);
        assert(is_edge(graph, walk[k - 1], walk[k]));
        lemma_done_step(graph, marks, path, order, walk[k - 1], walk[k]);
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
    ensures
        match result {
            Ok(()) => {
                &&& walking(graph@, final(marks)@, final(path)@, final(order)@)
                &&& final(path)@ == old(path)@
                &&& final(marks)@.len() == graph@.len()
                &&& final(marks)@[node as int] is Done
                &&& new_count(final(marks)@) <= new_count(old(marks)@)
                &&& forall|v: int|
                    0 <= v < old(marks)@.len() && old(marks)@[v] is Done ==> #[trigger] final(marks)@[v] is Done
                &&& forall|v: usize|
                    v < final(marks)@.len() && #[trigger] final(marks)@[v as int] is Done ==> old(
                        marks,
                    )@[v as int] is Done || reaches(graph@, node, v)
            },
            Err(cycle) => is_cycle(graph@, cycle@) && distinct(cycle@),
        },
    decreases new_count(old(marks)@),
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
            assert(cycle@ == path@.subrange(start as int, path@.len() as int));
            return Err(cycle);
        },
        Mark::New => {},
    }
    proof {
        lemma_open(graph@, marks@, path@, order@, node);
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
            marks@.len() == graph@.len(),
            k <= graph@[node as int]@.len(),
            forall|j: int| 0 <= j < k ==> marks@[#[trigger] graph@[node as int]@[j] as int] is Done,
            new_count(marks@) < new_count(old(marks)@),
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
        let ghost before = marks@;
        visit(graph, next, marks, path, order)?;
        proof {
            assert(is_edge(graph@, node, next));
            assert forall|v: usize|
                v < marks@.len() && #[trigger] marks@[v as int] is Done implies old(marks)@[v as int] is Done
                || reaches(graph@, node, v) by {
                if !(before[v as int] is Done) {
                    lemma_reaches_step(graph@, node, next, v);
                }
            }
        }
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

/// The marks of a walk that has not begun: every node new.
fn new_walk(graph: &[Vec<usize>]) -> (marks: Vec<Mark>)
    ensures
        marks@.len() == graph@.len(),
        forall|v: int| 0 <= v < marks@.len() ==> #[trigger] marks@[v] is New,
        walking(graph@, marks@, Seq::empty(), Seq::empty()),
{
    let mut marks = Vec::new();
    while marks.len() < graph.len()
        invariant
            marks.len() <= graph.len(),
            forall|v: int| 0 <= v < marks@.len() ==> #[trigger] marks@[v] is New,
            new_count(marks@) == marks@.len(),
        decreases graph.len() - marks.len(),
    {
        proof {
            assert(marks@.push(Mark::New).drop_last() =~= marks@);
        }
        marks.push(Mark::New);
    }
    proof {
        reveal(walking);
        reveal(distinct);
    }
    marks
}

/// The nodes `roots` reach, each after all its successors, or a cycle.
///
/// The order is the one a depth-first walk from each root in turn
/// finishes nodes in, following successors as listed.
///
/// # Errors
/// A cycle of `graph` that passes no node twice, as for
/// [`topological_order`].
pub fn postorder_from(graph: &[Vec<usize>], roots: &[usize]) -> (result: Result<Vec<usize>, Vec<usize>>)
    requires
        in_bounds(graph@),
        forall|k: int| 0 <= k < roots@.len() ==> #[trigger] roots@[k] < graph@.len(),
    ensures
        match result {
            Ok(order) => {
                &&& distinct(order@)
                &&& forall|node: usize| #[trigger] order@.contains(node) <==> reached(graph@, roots@, node)
                &&& forall|p: int, q: int|
                    0 <= p < order@.len() && 0 <= q < order@.len() && is_edge(
                        graph@,
                        #[trigger] order@[p],
                        #[trigger] order@[q],
                    ) ==> q < p
            },
            Err(cycle) => is_cycle(graph@, cycle@) && distinct(cycle@),
        },
{
    let mut marks = new_walk(graph);
    let mut path = Vec::new();
    let mut order = Vec::new();
    let mut i = 0;
    while i < roots.len()
        invariant
            in_bounds(graph@),
            forall|k: int| 0 <= k < roots@.len() ==> #[trigger] roots@[k] < graph@.len(),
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
            ) implies q < p by {}
    }
    Ok(order)
}

/// Sort the nodes of `graph` so that each follows its successors, or
/// return a cycle.  `graph[node]` lists the successors of `node`.
///
/// The order is the one a depth-first walk from node 0 upwards
/// finishes nodes in, following successors as listed.
///
/// # Errors
/// A cycle of `graph` that passes no node twice: each node has an
/// edge to the next, and the last to the first.
pub fn topological_order(graph: &[Vec<usize>]) -> (result: Result<Vec<usize>, Vec<usize>>)
    requires
        in_bounds(graph@),
    ensures
        match result {
            Ok(order) => topological(graph@, order@),
            Err(cycle) => is_cycle(graph@, cycle@) && distinct(cycle@),
        },
{
    let mut marks = new_walk(graph);
    let mut path = Vec::new();
    let mut order = Vec::new();
    let mut node = 0;
    while node < graph.len()
        invariant
            in_bounds(graph@),
            node <= graph.len(),
            marks@.len() == graph@.len(),
            walking(graph@, marks@, path@, order@),
            path@.len() == 0,
            forall|v: int| 0 <= v < node ==> #[trigger] marks@[v] is Done,
        decreases graph.len() - node,
    {
        visit(graph, node, &mut marks, &mut path, &mut order)?;
        node += 1;
    }
    proof {
        reveal(walking);
        lemma_none_new(marks@);
        assert forall|v: usize| v < graph@.len() implies #[trigger] order@.contains(v) by {
            assert(marks@[v as int] is Done);
        }
    }
    Ok(order)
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
        assert_eq!(topological_order(&graph), Ok(vec![3, 2, 1, 0, 4]));
    }

    #[test]
    fn finishes_only_the_nodes_the_roots_reach() {
        // 0 -> {2, 1}, 1 -> 3, 2 -> 3, and 4 -> 3 unreachable from the roots.
        let graph = [vec![2, 1], vec![3], vec![3], vec![], vec![3]];
        assert_eq!(postorder_from(&graph, &[0]), Ok(vec![3, 2, 1, 0]));
        assert_eq!(postorder_from(&graph, &[1, 0]), Ok(vec![3, 1, 2, 0]));
    }

    #[test]
    fn reports_the_first_cycle_from_the_node_it_closes_on() {
        // 0 -> 1 -> 2 -> 1.
        let graph = [vec![1], vec![2], vec![1]];
        assert_eq!(topological_order(&graph), Err(vec![1, 2]));
    }
}
