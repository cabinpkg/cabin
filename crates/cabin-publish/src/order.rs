//! The order `--keep-going` verifies the packages of a batch in, and
//! the packages each one waits for.

use vstd::prelude::*;

verus! {

broadcast use vstd::seq_lib::lemma_seq_contains_after_push;

/// A package of the batch, and the names it needs verified first.
pub struct Member<'a> {
    pub name: &'a str,
    pub needs: Vec<&'a str>,
}

/// `member` needs every package of the batch that has this name,
/// whatever its version.
pub open spec fn needs(member: Member<'_>, name: Seq<char>) -> bool {
    exists|k: int| 0 <= k < member.needs@.len() && (#[trigger] member.needs@[k])@ == name
}

/// `user` goes after `on`. Versions of one package never hold each
/// other back.
pub open spec fn follows(batch: Seq<Member<'_>>, user: int, on: int) -> bool {
    needs(batch[user], batch[on].name@) && batch[user].name@ != batch[on].name@
}

/// Everything `user` goes after is in `done`.
pub open spec fn ready(batch: Seq<Member<'_>>, done: Seq<usize>, user: int) -> bool {
    forall|on: int|
        0 <= on < batch.len() && #[trigger] follows(batch, user, on) ==> done.contains(on as usize)
}

pub open spec fn left(batch: Seq<Member<'_>>, done: Seq<usize>, i: int) -> bool {
    0 <= i < batch.len() && !done.contains(i as usize)
}

/// After `done` comes the first package left that is ready or, when a
/// cycle leaves none, the first one left.
pub open spec fn is_next(batch: Seq<Member<'_>>, done: Seq<usize>, next: int) -> bool {
    &&& left(batch, done, next)
    &&& if exists|i: int| #[trigger] left(batch, done, i) && ready(batch, done, i) {
        ready(batch, done, next) && forall|i: int|
            i < next && #[trigger] left(batch, done, i) ==> !ready(batch, done, i)
    } else {
        forall|i: int| i < next ==> !#[trigger] left(batch, done, i)
    }
}

/// The batch has no cycle: some ranking puts each package above all it
/// goes after.
pub open spec fn acyclic(batch: Seq<Member<'_>>) -> bool {
    exists|rank: spec_fn(int) -> nat| #[trigger] ranks(batch, rank)
}

pub open spec fn ranks(batch: Seq<Member<'_>>, rank: spec_fn(int) -> nat) -> bool {
    forall|user: int, on: int|
        0 <= user < batch.len() && 0 <= on < batch.len() && #[trigger] follows(batch, user, on)
            ==> rank(on) < rank(user)
}

/// The positions of the batch in the order to verify them in, and for
/// each place in that order the earlier places it waits for. Every
/// package comes once.
pub fn plan(batch: &[Member<'_>]) -> (plan: (Vec<usize>, Vec<Vec<usize>>))
    ensures
        plan.0.len() == batch.len(),
        plan.0@.no_duplicates(),
        forall|p: int| 0 <= p < plan.0.len() ==> #[trigger] plan.0[p] < batch.len(),
        forall|p: int|
            0 <= p < plan.0.len() ==> is_next(batch@, plan.0@.take(p), #[trigger] plan.0[p] as int),
        acyclic(batch@) ==> forall|p: int|
            0 <= p < plan.0.len() ==> ready(batch@, plan.0@.take(p), #[trigger] plan.0[p] as int),
        waits_for(batch@, plan.0@, plan.1@),
{
    let order = order(batch);
    proof {
        if acyclic(batch@) {
            let rank = choose|rank: spec_fn(int) -> nat| #[trigger] ranks(batch@, rank);
            assert forall|p: int| 0 <= p < order.len() implies ready(
                batch@,
                order@.take(p),
                #[trigger] order[p] as int,
            ) by {
                lemma_some_ready(batch@, order@.take(p), order[p] as int, rank);
            }
        }
    }
    let waits = waits(batch, &order);
    (order, waits)
}

/// A place waits for each earlier one whose name its package needs, so
/// it never waits for a later one.
pub open spec fn waits_for(
    batch: Seq<Member<'_>>,
    order: Seq<usize>,
    waits: Seq<Vec<usize>>,
) -> bool {
    &&& waits.len() == order.len()
    &&& forall|p: int, q: usize|
        0 <= p < order.len() ==> (#[trigger] waits[p]@.contains(q) <==> q < p && needs(
            batch[order[p] as int],
            batch[order[q as int] as int].name@,
        ))
}

/// Following unmet needs downwards ends at a package that is ready.
proof fn lemma_some_ready(
    batch: Seq<Member<'_>>,
    done: Seq<usize>,
    user: int,
    rank: spec_fn(int) -> nat,
)
    requires
        batch.len() <= usize::MAX,
        ranks(batch, rank),
        0 <= user < batch.len(),
        !done.contains(user as usize),
    ensures
        exists|i: int| #[trigger] left(batch, done, i) && ready(batch, done, i),
    decreases rank(user),
{
    assert(left(batch, done, user));
    if !ready(batch, done, user) {
        let on = choose|on: int|
            0 <= on < batch.len() && #[trigger] follows(batch, user, on) && !done.contains(
                on as usize,
            );
        lemma_some_ready(batch, done, on, rank);
    }
}

fn needs_name(member: &Member<'_>, name: &str) -> (found: bool)
    ensures
        found == needs(*member, name@),
{
    for need in seen: &member.needs
        invariant
            forall|j: int| 0 <= j < seen.index() ==> (#[trigger] member.needs@[j])@ != name@,
    {
        if *need == name {
            assert(member.needs@[seen.index() as int]@ == name@);
            return true;
        }
    }
    false
}

/// Whether `graph` lists for each package those it goes after.
spec fn lists(batch: Seq<Member<'_>>, graph: Seq<Vec<usize>>) -> bool {
    &&& graph.len() == batch.len()
    &&& forall|user: int, on: usize|
        0 <= user < batch.len() ==> (#[trigger] graph[user]@.contains(on) <==> on < batch.len()
            && follows(batch, user, on as int))
}

fn followed(batch: &[Member<'_>]) -> (graph: Vec<Vec<usize>>)
    ensures
        lists(batch@, graph@),
{
    let mut graph: Vec<Vec<usize>> = Vec::with_capacity(batch.len());
    for user in 0..batch.len()
        invariant
            graph.len() == user,
            forall|u: int, on: usize|
                0 <= u < user ==> (#[trigger] graph@[u]@.contains(on) <==> on < batch.len()
                    && follows(batch@, u, on as int)),
    {
        let mut ons: Vec<usize> = Vec::new();
        for on in 0..batch.len()
            invariant
                user < batch.len(),
                forall|o: usize| #[trigger]
                    ons@.contains(o) <==> o < on && follows(batch@, user as int, o as int),
        {
            if needs_name(&batch[user], batch[on].name) && batch[user].name != batch[on].name {
                ons.push(on);
            }
        }
        graph.push(ons);
    }
    graph
}

/// `left` holds in order, and `order` in some order, what `done` says.
spec fn split(left: Seq<usize>, done: Seq<bool>, order: Seq<usize>) -> bool {
    &&& left.len() + order.len() == done.len()
    &&& order.no_duplicates()
    &&& forall|i: int, j: int| 0 <= i < j < left.len() ==> left[i] < left[j]
    &&& forall|i: usize| #[trigger] left.contains(i) <==> i < done.len() && !done[i as int]
    &&& forall|i: usize| #[trigger] order.contains(i) <==> i < done.len() && done[i as int]
}

/// All of `ons` are `done`.
pub open spec fn clear(ons: Seq<usize>, done: Seq<bool>) -> bool {
    forall|k: int| 0 <= k < ons.len() ==> done[#[trigger] ons[k] as int]
}

pub(crate) fn is_clear(ons: &[usize], done: &[bool]) -> (r: bool)
    requires
        forall|k: int| 0 <= k < ons.len() ==> #[trigger] ons[k] < done.len(),
    ensures
        r == clear(ons@, done@),
{
    for k in 0..ons.len()
        invariant
            forall|k: int| 0 <= k < ons.len() ==> #[trigger] ons[k] < done.len(),
            forall|j: int| 0 <= j < k ==> done[#[trigger] ons[j] as int],
    {
        if !done[ons[k]] {
            assert(!done[ons[k as int] as int]);
            return false;
        }
    }
    true
}

proof fn lemma_clear_is_ready(
    batch: Seq<Member<'_>>,
    graph: Seq<Vec<usize>>,
    done: Seq<bool>,
    order: Seq<usize>,
    user: int,
)
    requires
        batch.len() == done.len() <= usize::MAX,
        lists(batch, graph),
        forall|i: usize| #[trigger] order.contains(i) <==> i < done.len() && done[i as int],
        0 <= user < batch.len(),
    ensures
        clear(graph[user]@, done) == ready(batch, order, user),
{
    let ons = graph[user]@;
    if clear(ons, done) {
        assert forall|on: int| 0 <= on < batch.len() && #[trigger] follows(
            batch,
            user,
            on,
        ) implies order.contains(on as usize) by {
            assert(graph[user]@.contains(on as usize));
            let k = ons.index_of(on as usize);
            assert(done[ons[k] as int]);
        }
    }
    if ready(batch, order, user) {
        assert forall|k: int| 0 <= k < ons.len() implies done[#[trigger] ons[k] as int] by {
            assert(graph[user]@.contains(ons[k]));
            assert(follows(batch, user, ons[k] as int));
            assert(order.contains(ons[k]));
        }
    }
}

/// The first of `left` that is ready.
pub(crate) fn first_ready(graph: &[Vec<usize>], left: &[usize], done: &[bool]) -> (at: Option<usize>)
    requires
        graph.len() == done.len(),
        forall|u: int, k: int|
            0 <= u < graph.len() && 0 <= k < graph[u].len() ==> #[trigger] graph[u]@[k]
                < done.len(),
        forall|k: int| 0 <= k < left.len() ==> #[trigger] left[k] < done.len(),
    ensures
        match at {
            Some(k) => k < left.len() && clear(graph[left[k as int] as int]@, done@),
            None => true,
        },
        forall|j: int|
            0 <= j < (match at {
                Some(k) => k as int,
                None => left.len() as int,
            }) ==> !clear(graph[#[trigger] left[j] as int]@, done@),
{
    let mut k = 0;
    while k < left.len()
        invariant
            k <= left.len(),
            graph.len() == done.len(),
            forall|u: int, k: int|
                0 <= u < graph.len() && 0 <= k < graph[u].len() ==> #[trigger] graph[u]@[k]
                    < done.len(),
            forall|k: int| 0 <= k < left.len() ==> #[trigger] left[k] < done.len(),
            forall|j: int| 0 <= j < k ==> !clear(graph[#[trigger] left[j] as int]@, done@),
        decreases left.len() - k,
    {
        if is_clear(&graph[left[k]], done) {
            return Some(k);
        }
        k += 1;
    }
    None
}

fn order(batch: &[Member<'_>]) -> (order: Vec<usize>)
    ensures
        order.len() == batch.len(),
        order@.no_duplicates(),
        forall|p: int| 0 <= p < order.len() ==> #[trigger] order[p] < batch.len(),
        forall|p: int|
            0 <= p < order.len() ==> is_next(batch@, order@.take(p), #[trigger] order[p] as int),
{
    let graph = followed(batch);
    proof {
        assert forall|u: int, k: int| 0 <= u < graph.len() && 0 <= k < graph[u].len() implies
            #[trigger] graph[u]@[k] < batch.len() by {
            assert(graph@[u]@.contains(graph[u]@[k]));
        }
    }
    let mut left: Vec<usize> = Vec::with_capacity(batch.len());
    let mut done: Vec<bool> = Vec::with_capacity(batch.len());
    let mut order: Vec<usize> = Vec::with_capacity(batch.len());
    for i in 0..batch.len()
        invariant
            left.len() == i,
            done.len() == i,
            forall|j: int| 0 <= j < i ==> left@[j] == j,
            forall|j: int| 0 <= j < i ==> !done@[j],
    {
        left.push(i);
        done.push(false);
    }
    proof {
        assert forall|i: usize| #[trigger] left@.contains(i) <==> i < done.len() && !done[i as int] by {
            if i < done.len() {
                assert(left@[i as int] == i);
            }
        }
    }
    while !left.is_empty()
        invariant
            done.len() == batch.len(),
            lists(batch@, graph@),
            forall|u: int, k: int|
                0 <= u < graph.len() && 0 <= k < graph[u].len() ==> #[trigger] graph[u]@[k]
                    < batch.len(),
            split(left@, done@, order@),
            forall|p: int|
                0 <= p < order.len() ==> is_next(batch@, order@.take(p), #[trigger] order[p] as int),
        decreases left.len(),
    {
        proof {
            assert forall|k: int| 0 <= k < left.len() implies #[trigger] left[k] < done.len() by {
                assert(left@.contains(left[k]));
            }
        }
        let first = first_ready(&graph, &left, &done);
        let at = first.unwrap_or(0);
        let ghost was = (left@, done@);
        let next = left.remove(at);
        done.set(next, true);
        proof {
            lemma_chosen(batch@, graph@, was.0, was.1, order@, first, at as int);
            lemma_moved(was.0, was.1, order@, at as int);
            assert(left@ == was.0.remove(at as int));
            assert(done@ == was.1.update(next as int, true));
            let longer = order@.push(next);
            assert forall|p: int| 0 <= p < longer.len() implies is_next(
                batch@,
                longer.take(p),
                #[trigger] longer[p] as int,
            ) by {
                assert(longer.take(p) =~= order@.take(p));
                if p == order@.len() {
                    assert(order@.take(p) =~= order@);
                }
            }
        }
        order.push(next);
    }
    proof {
        assert forall|p: int| 0 <= p < order.len() implies #[trigger] order[p] < batch.len() by {
            assert(order@.contains(order[p]));
        }
    }
    order
}

/// The choice `first_ready` leads to is the one [`is_next`] describes.
proof fn lemma_chosen(
    batch: Seq<Member<'_>>,
    graph: Seq<Vec<usize>>,
    lefts: Seq<usize>,
    done: Seq<bool>,
    order: Seq<usize>,
    first: Option<usize>,
    at: int,
)
    requires
        batch.len() == done.len() <= usize::MAX,
        lists(batch, graph),
        split(lefts, done, order),
        0 <= at < lefts.len(),
        match first {
            Some(k) => at == k && clear(graph[lefts[at] as int]@, done),
            None => at == 0,
        },
        forall|j: int|
            0 <= j < (match first {
                Some(k) => k as int,
                None => lefts.len() as int,
            }) ==> !clear(graph[#[trigger] lefts[j] as int]@, done),
    ensures
        is_next(batch, order, lefts[at] as int),
{
    let next = lefts[at] as int;
    assert(lefts.contains(lefts[at]));
    lemma_clear_is_ready(batch, graph, done, order, next);
    assert(left(batch, order, next));
    assert forall|i: int| #[trigger] left(batch, order, i) && (first is None || i < next) implies !ready(
        batch,
        order,
        i,
    ) && i >= lefts[0] by {
        assert(lefts.contains(i as usize));
        let j = lefts.index_of(i as usize);
        assert(lefts[j] == i);
        if first is Some && j >= at {
            assert(lefts[at] <= lefts[j]);
        }
        assert(!clear(graph[lefts[j] as int]@, done));
        lemma_clear_is_ready(batch, graph, done, order, i);
    }
}

/// Moving the chosen package from `lefts` to the end of `order`.
proof fn lemma_moved(lefts: Seq<usize>, done: Seq<bool>, order: Seq<usize>, at: int)
    requires
        done.len() <= usize::MAX,
        split(lefts, done, order),
        0 <= at < lefts.len(),
    ensures
        split(lefts.remove(at), done.update(lefts[at] as int, true), order.push(lefts[at])),
{
    let next = lefts[at];
    let rest = lefts.remove(at);
    let marked = done.update(next as int, true);
    assert(lefts.contains(next));
    assert(!order.contains(next));
    assert forall|i: usize| #[trigger] rest.contains(i) <==> i < marked.len() && !marked[i as int] by {
        if rest.contains(i) {
            let j = rest.index_of(i);
            let k = if j < at { j } else { j + 1 };
            assert(lefts[k] == i);
            assert(lefts.contains(i));
        }
        if i < marked.len() && !marked[i as int] {
            assert(lefts.contains(i));
            let k = lefts.index_of(i);
            assert(rest[if k < at { k } else { k - 1 }] == i);
        }
    }
}

fn waits(batch: &[Member<'_>], order: &[usize]) -> (waits: Vec<Vec<usize>>)
    requires
        forall|p: int| 0 <= p < order.len() ==> #[trigger] order[p] < batch.len(),
    ensures
        waits_for(batch@, order@, waits@),
{
    let mut waits: Vec<Vec<usize>> = Vec::with_capacity(order.len());
    for p in 0..order.len()
        invariant
            forall|p: int| 0 <= p < order.len() ==> #[trigger] order[p] < batch.len(),
            waits.len() == p,
            forall|r: int, q: usize|
                0 <= r < p ==> (#[trigger] waits@[r]@.contains(q) <==> q < r && needs(
                    batch@[order[r] as int],
                    batch@[order[q as int] as int].name@,
                )),
    {
        let member = &batch[order[p]];
        let mut earlier: Vec<usize> = Vec::new();
        for q in 0..p
            invariant
                forall|p: int| 0 <= p < order.len() ==> #[trigger] order[p] < batch.len(),
                p < order.len(),
                *member == batch@[order[p as int] as int],
                forall|r: usize| #[trigger]
                    earlier@.contains(r) <==> r < q && needs(
                        *member,
                        batch@[order[r as int] as int].name@,
                    ),
        {
            if needs_name(member, batch[order[q]].name) {
                earlier.push(q);
            }
        }
        waits.push(earlier);
    }
    waits
}

} // verus!
