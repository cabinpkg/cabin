//! Which package of a batch to verify next while others are under way.

use vstd::prelude::*;

use crate::order::{Member, first_ready, is_clear, plan};
#[cfg(verus_only)]
use crate::order::{acyclic, clear, follows, needs, waits_for};

verus! {

/// The places of the order [`schedule`] gives: those left to start,
/// those done, and which of these were verified.
pub struct Queue {
    left: Vec<usize>,
    done: Vec<bool>,
    verified: Vec<bool>,
}

pub enum Step<'a> {
    Start(usize),
    /// This place needs a package of this name that was not verified.
    Skip(usize, &'a str),
    /// Nothing left can start before some place under way is finished.
    Wait,
    /// Every place was started or skipped.
    Finished,
}

/// A place waits only for earlier ones, and only for what it needs.
pub open spec fn justified(
    batch: Seq<Member<'_>>,
    order: Seq<usize>,
    waits: Seq<Vec<usize>>,
) -> bool {
    &&& waits.len() == order.len()
    &&& forall|p: int| 0 <= p < order.len() ==> #[trigger] order[p] < batch.len()
    &&& forall|p: int, k: int|
        0 <= p < waits.len() && 0 <= k < waits[p].len() ==> (#[trigger] waits[p]@[k]) < p && needs(
            batch[order[p] as int],
            batch[order[waits[p]@[k] as int] as int].name@,
        )
}

/// A place `p` waits for has this name and was not verified.
pub open spec fn missing(
    batch: Seq<Member<'_>>,
    order: Seq<usize>,
    ons: Seq<usize>,
    verified: Seq<bool>,
    name: Seq<char>,
) -> bool {
    exists|k: int|
        0 <= k < ons.len() && !verified[#[trigger] ons[k] as int] && batch[order[ons[k] as int] as int].name@
            == name
}

/// `p` is the first of the places left, `before`, that waits only for
/// ones done, and all but it are left `after`.
pub open spec fn took(
    before: Seq<usize>,
    after: Seq<usize>,
    done: Seq<bool>,
    waits: Seq<Vec<usize>>,
    p: usize,
) -> bool {
    exists|at: int| {
        &&& 0 <= at < before.len() && #[trigger] before[at] == p
        &&& after == before.remove(at)
        &&& clear(waits[p as int]@, done)
        &&& forall|j: int| 0 <= j < at ==> !clear(waits[#[trigger] before[j] as int]@, done)
    }
}

/// Every package a verified one goes after was verified.
pub open spec fn dependencies_verified(
    batch: Seq<Member<'_>>,
    order: Seq<usize>,
    verified: Seq<bool>,
) -> bool {
    forall|p: int, on: int|
        0 <= p < order.len() && verified[p] && 0 <= on < batch.len() && #[trigger] follows(
            batch,
            order[p] as int,
            on,
        ) ==> exists|q: int| 0 <= q < p && #[trigger] order[q] == on && verified[q]
}

/// The order to verify the batch in, what each place in it waits for,
/// and the queue of its places: [`plan`]'s with `keep_going`, else the
/// batch's own order, in which nothing waits.
pub fn schedule(batch: &[Member<'_>], keep_going: bool) -> (r: (Vec<usize>, Vec<Vec<usize>>, Queue))
    ensures
        r.0.len() == batch.len(),
        r.0@.no_duplicates(),
        justified(batch@, r.0@, r.1@),
        sound(r.2, r.1@),
        places_left(r.2) == Seq::new(batch.len() as nat, |i: int| i as usize),
        !keep_going ==> forall|p: int| 0 <= p < batch.len() ==> #[trigger] r.0[p] == p && r.1[p].len() == 0,
        keep_going ==> waits_for(batch@, r.0@, r.1@),
        // [`next`] and [`finish`] keep the queue sound.
        keep_going && acyclic(batch@) ==> forall|queue: Queue| #[trigger]
            sound(queue, r.1@) ==> dependencies_verified(batch@, r.0@, places_verified(queue)),
{
    if keep_going {
        let (order, waits) = plan(batch);
        proof {
            assert forall|p: int, k: int| 0 <= p < waits.len() && 0 <= k < waits[p].len() implies (
            #[trigger] waits[p]@[k]) < p && needs(
                batch[order[p] as int],
                batch[order[waits[p]@[k] as int] as int].name@,
            ) by {
                assert(waits[p]@.contains(waits[p]@[k]));
            }
            if acyclic(batch@) {
                assert forall|queue: Queue| #[trigger] sound(queue, waits@) implies dependencies_verified(
                    batch@,
                    order@,
                    places_verified(queue),
                ) by {
                    lemma_dependencies_verified(batch@, order@, waits@, queue);
                }
            }
        }
        let queue = new_queue(&waits);
        return (order, waits, queue);
    }
    let mut order: Vec<usize> = Vec::with_capacity(batch.len());
    let mut waits: Vec<Vec<usize>> = Vec::with_capacity(batch.len());
    for place in 0..batch.len()
        invariant
            order.len() == place,
            waits.len() == place,
            forall|p: int| 0 <= p < place ==> #[trigger] order[p] == p,
            forall|p: int| 0 <= p < place ==> (#[trigger] waits[p]).len() == 0,
    {
        order.push(place);
        waits.push(Vec::new());
    }
    let queue = new_queue(&waits);
    (order, waits, queue)
}

proof fn lemma_dependencies_verified(
    batch: Seq<Member<'_>>,
    order: Seq<usize>,
    waits: Seq<Vec<usize>>,
    queue: Queue,
)
    requires
        batch.len() <= usize::MAX,
        order.len() == batch.len(),
        waits_for(batch, order, waits),
        forall|p: int|
            0 <= p < order.len() ==> crate::order::ready(batch, order.take(p), #[trigger] order[p] as int),
        sound(queue, waits),
    ensures
        dependencies_verified(batch, order, places_verified(queue)),
{
    let verified = places_verified(queue);
    assert forall|p: int, on: int|
        0 <= p < order.len() && verified[p] && 0 <= on < batch.len() && #[trigger] follows(
            batch,
            order[p] as int,
            on,
        ) implies exists|q: int| 0 <= q < p && #[trigger] order[q] == on && verified[q] by {
        assert(crate::order::ready(batch, order.take(p), order[p] as int));
        assert(order.take(p).contains(on as usize));
        let q = order.take(p).index_of(on as usize);
        assert(order[q] == on);
        assert(waits[p]@.contains(q as usize));
        let k = waits[p]@.index_of(q as usize);
        assert(p < places_done(queue).len());
        assert(places_verified(queue)[p]);
        assert(clear(waits[p]@, verified));
        assert(verified[waits[p]@[k] as int]);
    }
}

fn is_missing(
    batch: &[Member<'_>],
    order: &[usize],
    ons: &[usize],
    verified: &[bool],
    name: &str,
) -> (found: bool)
    requires
        verified.len() == order.len(),
        forall|p: int| 0 <= p < order.len() ==> #[trigger] order[p] < batch.len(),
        forall|k: int| 0 <= k < ons.len() ==> #[trigger] ons[k] < order.len(),
    ensures
        found == missing(batch@, order@, ons@, verified@, name@),
{
    for on in seen: ons
        invariant
            verified.len() == order.len(),
            forall|p: int| 0 <= p < order.len() ==> #[trigger] order[p] < batch.len(),
            forall|k: int| 0 <= k < ons.len() ==> #[trigger] ons[k] < order.len(),
            forall|k: int|
                0 <= k < seen.index() ==> verified[#[trigger] ons[k] as int]
                    || batch[order[ons[k] as int] as int].name@ != name@,
    {
        assert(*on == ons[seen.index() as int]);
        if !verified[*on] && batch[order[*on]].name == name {
            return true;
        }
    }
    false
}

/// The first name `member` needs that is [`missing`].
fn first_missing<'a>(
    member: &Member<'a>,
    batch: &[Member<'a>],
    order: &[usize],
    ons: &[usize],
    verified: &[bool],
) -> (name: &'a str)
    requires
        verified.len() == order.len(),
        forall|p: int| 0 <= p < order.len() ==> #[trigger] order[p] < batch.len(),
        forall|k: int|
            0 <= k < ons.len() ==> #[trigger] ons[k] < order.len() && needs(
                *member,
                batch[order[ons[k] as int] as int].name@,
            ),
        !clear(ons@, verified@),
    ensures
        missing(batch@, order@, ons@, verified@, name@),
        exists|n: int| {
            &&& 0 <= n < member.needs.len() && #[trigger] member.needs[n]@ == name@
            &&& forall|m: int|
                0 <= m < n ==> !missing(batch@, order@, ons@, verified@, (#[trigger] member.needs[m])@)
        },
{
    let ghost k = choose|k: int| 0 <= k < ons.len() && !verified[#[trigger] ons[k] as int];
    let ghost named = batch[order[ons[k] as int] as int].name@;
    let ghost last = choose|m: int| 0 <= m < member.needs.len() && (#[trigger] member.needs[m])@ == named;
    assert(missing(batch@, order@, ons@, verified@, member.needs[last]@));
    let mut n = 0;
    while !is_missing(batch, order, ons, verified, member.needs[n])
        invariant
            verified.len() == order.len(),
            forall|p: int| 0 <= p < order.len() ==> #[trigger] order[p] < batch.len(),
            forall|k: int| 0 <= k < ons.len() ==> #[trigger] ons[k] < order.len(),
            n <= last < member.needs.len(),
            missing(batch@, order@, ons@, verified@, member.needs[last]@),
            forall|m: int|
                0 <= m < n ==> !missing(batch@, order@, ons@, verified@, (#[trigger] member.needs[m])@),
        decreases last - n,
    {
        n += 1;
    }
    member.needs[n]
}

proof fn lemma_taken(before: Seq<usize>, after: Seq<usize>, at: int)
    requires
        0 <= at < before.len(),
        after == before.remove(at),
        forall|i: int, j: int| 0 <= i < j < before.len() ==> before[i] < before[j],
    ensures
        forall|i: int, j: int| 0 <= i < j < after.len() ==> after[i] < after[j],
        forall|p: usize| #[trigger] after.contains(p) <==> before.contains(p) && p != before[at],
{
    assert forall|p: usize| #[trigger] after.contains(p) <==> before.contains(p) && p != before[at] by {
        if before.contains(p) && p != before[at] {
            let i = before.index_of(p);
            assert(after[if i < at { i } else { i - 1 }] == p);
        }
        if after.contains(p) {
            let i = after.index_of(p);
            assert(before[if i < at { i } else { i + 1 }] == p);
        }
    }
}

pub closed spec fn places_left(queue: Queue) -> Seq<usize> {
    queue.left@
}

pub closed spec fn places_done(queue: Queue) -> Seq<bool> {
    queue.done@
}

pub closed spec fn places_verified(queue: Queue) -> Seq<bool> {
    queue.verified@
}

/// Started and not done.
pub open spec fn under_way(queue: Queue, p: usize) -> bool {
    p < places_done(queue).len() && !places_left(queue).contains(p) && !places_done(queue)[p as int]
}

/// Nothing starts, and so nothing is verified, before all it waits
/// for was verified.
pub open spec fn sound(queue: Queue, waits: Seq<Vec<usize>>) -> bool {
    &&& places_done(queue).len() == waits.len()
    &&& places_verified(queue).len() == waits.len()
    &&& forall|i: int, j: int| 0 <= i < j < places_left(queue).len() ==> places_left(queue)[i] < places_left(queue)[j]
    &&& forall|i: int|
        0 <= i < places_left(queue).len() ==> (#[trigger] places_left(queue)[i]) < waits.len()
            && !places_done(queue)[places_left(queue)[i] as int]
    &&& forall|p: int| 0 <= p < waits.len() && #[trigger] places_verified(queue)[p] ==> places_done(queue)[p]
    &&& forall|p: usize| #[trigger]
        under_way(queue, p) ==> clear(waits[p as int]@, places_verified(queue))
    &&& forall|p: int|
        0 <= p < waits.len() && #[trigger] places_verified(queue)[p] ==> clear(
            waits[p]@,
            places_verified(queue),
        )
}

fn new_queue(waits: &[Vec<usize>]) -> (queue: Queue)
    ensures
        sound(queue, waits@),
        places_left(queue) == Seq::new(waits.len() as nat, |i: int| i as usize),
{
    let mut queue = Queue { left: Vec::new(), done: Vec::new(), verified: Vec::new() };
    for place in 0..waits.len()
        invariant
            queue.left@ == Seq::new(place as nat, |i: int| i as usize),
            queue.done@ == Seq::new(place as nat, |i: int| false),
            queue.verified@ == queue.done@,
    {
        queue.left.push(place);
        queue.done.push(false);
        queue.verified.push(false);
        assert(queue.left@ =~= Seq::new(place as nat + 1, |i: int| i as usize));
        assert(queue.done@ =~= Seq::new(place as nat + 1, |i: int| false));
    }
    assert forall|p: usize| p < waits.len() implies !#[trigger] under_way(queue, p) by {
        assert(queue.left@[p as int] == p);
    }
    queue
}

/// Take the first place left that waits for nothing more.
///
/// The caller has to [`finish`] each place started, and then let those
/// told to wait ask again: that no wait is for ever rests on it.
#[verifier::spinoff_prover]
pub fn next<'a>(
    queue: &mut Queue,
    batch: &[Member<'a>],
    order: &[usize],
    waits: &[Vec<usize>],
) -> (step: Step<'a>)
    requires
        sound(*old(queue), waits@),
        justified(batch@, order@, waits@),
    ensures
        sound(*final(queue), waits@),
        places_verified(*final(queue)) == places_verified(*old(queue)),
        match step {
            Step::Start(p) => {
                &&& took(places_left(*old(queue)), places_left(*final(queue)), places_done(*old(queue)), waits@, p)
                &&& clear(waits[p as int]@, places_verified(*old(queue)))
                &&& places_done(*final(queue)) == places_done(*old(queue))
                &&& under_way(*final(queue), p)
            },
            Step::Skip(p, name) => {
                let needed = batch[order[p as int] as int].needs@;
                let ons = waits[p as int]@;
                &&& took(places_left(*old(queue)), places_left(*final(queue)), places_done(*old(queue)), waits@, p)
                &&& places_done(*final(queue)) == places_done(*old(queue)).update(p as int, true)
                &&& missing(batch@, order@, ons, places_verified(*old(queue)), name@)
                // The first such name in the package's own order.
                &&& exists|n: int| {
                    &&& 0 <= n < needed.len() && #[trigger] needed[n]@ == name@
                    &&& forall|m: int|
                        0 <= m < n ==> !missing(
                            batch@,
                            order@,
                            ons,
                            places_verified(*old(queue)),
                            (#[trigger] needed[m])@,
                        )
                }
            },
            Step::Wait => {
                &&& *final(queue) == *old(queue)
                &&& places_left(*old(queue)).len() > 0
                &&& forall|i: int|
                    0 <= i < places_left(*old(queue)).len() ==> !clear(
                        waits[#[trigger] places_left(*old(queue))[i] as int]@,
                        places_done(*old(queue)),
                    )
                &&& exists|p: usize| #[trigger] under_way(*old(queue), p)
            },
            Step::Finished => *final(queue) == *old(queue) && places_left(*final(queue)).len() == 0,
        },
{
    if queue.left.is_empty() {
        return Step::Finished;
    }
    assert forall|k: int| 0 <= k < queue.left.len() implies #[trigger] queue.left[k]
        < queue.done.len() by {
        assert(places_left(*queue)[k] < waits.len());
    }
    let Some(at) = first_ready(waits, &queue.left, &queue.done) else {
        proof {
            // The first place left waits only for earlier ones.
            let first = queue.left@[0] as int;
            let k = choose|k: int|
                0 <= k < waits[first].len() && !queue.done@[#[trigger] waits[first]@[k] as int];
            assert(under_way(*queue, waits[first]@[k]));
        }
        return Step::Wait;
    };
    let place = queue.left.remove(at);
    proof { lemma_taken(old(queue).left@, queue.left@, at as int); }
    assert(took(old(queue).left@, queue.left@, queue.done@, waits@, place));
    if is_clear(&waits[place], &queue.verified) {
        assert forall|p: usize| #[trigger] under_way(*queue, p) implies clear(
            waits[p as int]@,
            places_verified(*queue),
        ) by {
            assert(p == place || under_way(*old(queue), p));
        }
        return Step::Start(place);
    }
    let name = first_missing(&batch[order[place]], batch, order, &waits[place], &queue.verified);
    queue.done.set(place, true);
    assert forall|p: usize| #[trigger] under_way(*queue, p) implies under_way(*old(queue), p) by {}
    Step::Skip(place, name)
}

/// Record what became of a place [`next`] started, once for each.
pub fn finish(queue: &mut Queue, place: usize, verified: bool)
    requires
        under_way(*old(queue), place),
        places_verified(*old(queue)).len() == places_done(*old(queue)).len(),
    ensures
        places_left(*final(queue)) == places_left(*old(queue)),
        places_done(*final(queue)) == places_done(*old(queue)).update(place as int, true),
        places_verified(*final(queue)) == places_verified(*old(queue)).update(place as int, verified),
        forall|waits: Seq<Vec<usize>>| #[trigger]
            sound(*old(queue), waits) ==> sound(*final(queue), waits),
{
    queue.done.set(place, true);
    queue.verified.set(place, verified);
    assert forall|waits: Seq<Vec<usize>>| #[trigger]
        sound(*old(queue), waits) implies sound(*queue, waits) by {
        assert(!places_verified(*old(queue))[place as int]);
        assert forall|p: usize| #[trigger] under_way(*queue, p) implies clear(
            waits[p as int]@,
            places_verified(*queue),
        ) by {
            assert(under_way(*old(queue), p));
        }
        assert forall|p: int| 0 <= p < waits.len() && #[trigger] places_verified(*queue)[p] implies clear(
            waits[p]@,
            places_verified(*queue),
        ) by {
            assert(p == place || places_verified(*old(queue))[p]);
        }
    }
    assert(queue.verified@ == old(queue).verified@.update(place as int, verified));
}

} // verus!

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_names_the_first_failed_dependency_in_the_members_order() {
        let batch = [
            Member {
                name: "app",
                needs: vec!["external", "ok", "b", "a"],
            },
            Member {
                name: "ok",
                needs: vec![],
            },
            Member {
                name: "a",
                needs: vec![],
            },
            Member {
                name: "b",
                needs: vec![],
            },
        ];
        let (order, waits, mut queue) = schedule(&batch, true);
        assert_eq!(order, [1, 2, 3, 0]);
        let take = |queue: &mut Queue| next(queue, &batch, &order, &waits);
        for place in 0..3 {
            assert!(matches!(take(&mut queue), Step::Start(p) if p == place));
        }
        finish(&mut queue, 1, false);
        finish(&mut queue, 0, true);
        assert!(matches!(take(&mut queue), Step::Wait));
        finish(&mut queue, 2, false);
        assert!(matches!(take(&mut queue), Step::Skip(3, "b")));
        assert!(matches!(take(&mut queue), Step::Finished));
    }
}
