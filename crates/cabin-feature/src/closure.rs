//! All that follows from some facts under a rule. Facts are numbers, and
//! each is worked out once. They are taken first come, first served,
//! which only decides the error reported when there are several: the
//! contract does not state it.

use std::collections::VecDeque;

use vstd::prelude::*;

verus! {

/// One consequence: a fact, or an error to report when its turn comes.
pub type Step<E> = Result<usize, E>;

/// `rule` may answer `steps` for `fact`.
#[verifier::prophetic]
pub open spec fn gives<E, R: Fn(usize) -> Result<Vec<Step<E>>, E>>(rule: R, fact: usize, steps: Seq<Step<E>>) -> bool {
    exists|v: Vec<Step<E>>| #[trigger] rule.ensures((fact,), Ok(v)) && v@ == steps
}

/// `trace` derives its facts in order: each is a seed or a step from an
/// earlier one, whose consequences `out` lists.
#[verifier::prophetic]
pub open spec fn derived<E, R: Fn(usize) -> Result<Vec<Step<E>>, E>>(
    seeds: Seq<Step<E>>, rule: R, trace: Seq<usize>, out: Seq<Seq<Step<E>>>,
) -> bool {
    &&& out.len() == trace.len()
    &&& forall|i: int| 0 <= i < trace.len() ==> gives(rule, trace[i], #[trigger] out[i])
    &&& forall|i: int| 0 <= i < trace.len() ==> reached(seeds, out.take(i), Ok(#[trigger] trace[i]))
}

/// `step` is a seed or a consequence `out` lists.
pub open spec fn reached<E>(seeds: Seq<Step<E>>, out: Seq<Seq<Step<E>>>, step: Step<E>) -> bool {
    seeds.contains(step) || exists|j: int| 0 <= j < out.len() && (#[trigger] out[j]).contains(step)
}

spec fn settled<E>(steps: Seq<Step<E>>, held: Seq<bool>, work: Seq<Step<E>>) -> bool {
    forall|k: int| 0 <= k < steps.len() ==> done(#[trigger] steps[k], held) || work.contains(steps[k])
}

pub open spec fn done<E>(step: Step<E>, held: Seq<bool>) -> bool {
    step matches Ok(f) && f < held.len() && held[f as int]
}

spec fn unheld(held: Seq<bool>) -> nat
    decreases held.len(),
{
    if held.len() == 0 { 0 } else { unheld(held.drop_last()) + if held.last() { 0nat } else { 1nat } }
}

proof fn lemma_unheld(held: Seq<bool>, i: int)
    requires 0 <= i < held.len(), !held[i],
    ensures unheld(held.update(i, true)) + 1 == unheld(held),
    decreases held.len(),
{
    let next = held.update(i, true);
    if i == held.len() - 1 {
        assert(next.drop_last() =~= held.drop_last());
    } else {
        lemma_unheld(held.drop_last(), i);
        assert(next.drop_last() =~= held.drop_last().update(i, true));
    }
}

fn push_all<T>(work: &mut VecDeque<T>, items: Vec<T>)
    ensures
        final(work)@ == old(work)@ + items@,
{
    let ghost all = items@;
    for item in it: items
        invariant
            it.seq() == all,
            work@ == old(work)@ + all.take(it.index() as int),
    {
        assert(all.take(it.index() + 1) =~= all.take(it.index() as int).push(item));
        work.push_back(item);
    }
    assert(all.take(all.len() as int) =~= all);
}

proof fn lemma_settled<E>(steps: Seq<Step<E>>, held: Seq<bool>, work: Seq<Step<E>>, f: usize, more: Seq<Step<E>>)
    requires
        settled(steps, held, work), work.len() > 0, work[0] == Step::<E>::Ok(f), f < held.len(),
    ensures
        settled(steps, held.update(f as int, true), work.skip(1) + more),
{
    let next = work.skip(1) + more;
    assert forall|k: int| 0 <= k < steps.len() implies done(#[trigger] steps[k], held.update(f as int, true))
        || next.contains(steps[k]) by {
        if !done(steps[k], held) {
            let i = work.index_of(steps[k]);
            if i > 0 { assert(next[i - 1] == steps[k]); }
        }
    }
}

proof fn lemma_reached<E>(seeds: Seq<Step<E>>, out: Seq<Seq<Step<E>>>, more: Seq<Step<E>>, step: Step<E>)
    requires reached(seeds, out, step),
    ensures reached(seeds, out.push(more), step),
{
    if !seeds.contains(step) {
        let j = choose|j: int| 0 <= j < out.len() && (#[trigger] out[j]).contains(step);
        assert(out.push(more)[j].contains(step));
    }
}

/// Where the loop stands: `trace` is what is held so far, and every
/// consequence is held or still queued in `work`.
#[verifier::prophetic]
spec fn standing<E, R: Fn(usize) -> Result<Vec<Step<E>>, E>>(
    seeds: Seq<Step<E>>, rule: R, trace: Seq<usize>, out: Seq<Seq<Step<E>>>, held: Seq<bool>, work: Seq<Step<E>>,
) -> bool {
    &&& derived(seeds, rule, trace, out)
    &&& trace.no_duplicates()
    &&& forall|f: usize| #[trigger] trace.contains(f) <==> f < held.len() && held[f as int]
    &&& settled(seeds, held, work)
    &&& forall|j: int| 0 <= j < out.len() ==> settled(#[trigger] out[j], held, work)
    &&& forall|k: int| 0 <= k < work.len() ==> reached(seeds, out, #[trigger] work[k])
}

/// With nothing queued, everything reached is held.
proof fn lemma_finished<E, R: Fn(usize) -> Result<Vec<Step<E>>, E>>(
    seeds: Seq<Step<E>>, rule: R, trace: Seq<usize>, out: Seq<Seq<Step<E>>>, held: Seq<bool>,
)
    requires standing(seeds, rule, trace, out, held, seq![]),
    ensures forall|s: Step<E>| reached(seeds, out, s) ==> #[trigger] done(s, held),
{
    let none = Seq::<Step<E>>::empty();
    assert forall|s: Step<E>| reached(seeds, out, s) implies #[trigger] done(s, held) by {
        if seeds.contains(s) {
            let k = seeds.index_of(s);
            assert(done(seeds[k], held) || none.contains(seeds[k]));
        } else {
            let j = choose|j: int| 0 <= j < out.len() && (#[trigger] out[j]).contains(s);
            let k = out[j].index_of(s);
            assert(done(out[j][k], held) || none.contains(out[j][k]));
        }
    }
}

/// A fact already held needs no more than leaving the queue.
proof fn lemma_known<E, R: Fn(usize) -> Result<Vec<Step<E>>, E>>(
    seeds: Seq<Step<E>>, rule: R, trace: Seq<usize>, out: Seq<Seq<Step<E>>>, held: Seq<bool>, work: Seq<Step<E>>, f: usize,
)
    requires
        standing(seeds, rule, trace, out, held, work),
        work.len() > 0, work[0] == Step::<E>::Ok(f), f < held.len(), held[f as int],
    ensures standing(seeds, rule, trace, out, held, work.skip(1)),
{
    let none = Seq::<Step<E>>::empty();
    assert(held.update(f as int, true) =~= held);
    assert(work.skip(1) + none =~= work.skip(1));
    lemma_settled(seeds, held, work, f, none);
    assert forall|j: int| 0 <= j < out.len() implies settled(#[trigger] out[j], held, work.skip(1)) by {
        lemma_settled(out[j], held, work, f, none);
    }
    assert forall|k: int| 0 <= k < work.len() - 1 implies reached(seeds, out, #[trigger] work.skip(1)[k]) by {
        assert(work.skip(1)[k] == work[k + 1]);
    }
}

/// A new fact is held, and its consequences join the queue.
proof fn lemma_followed<E, R: Fn(usize) -> Result<Vec<Step<E>>, E>>(
    seeds: Seq<Step<E>>, rule: R, trace: Seq<usize>, out: Seq<Seq<Step<E>>>, held: Seq<bool>, work: Seq<Step<E>>, f: usize, more: Seq<Step<E>>,
)
    requires
        standing(seeds, rule, trace, out, held, work),
        work.len() > 0, work[0] == Step::<E>::Ok(f), f < held.len(), !held[f as int],
        gives(rule, f, more),
    ensures
        standing(seeds, rule, trace.push(f), out.push(more), held.update(f as int, true), work.skip(1) + more),
{
    let next = work.skip(1) + more;
    let now = held.update(f as int, true);
    let told = out.push(more);
    let known = trace.push(f);
    assert(reached(seeds, out, work[0]));
    assert(!trace.contains(f));
    assert forall|i: int| 0 <= i < known.len() implies reached(seeds, told.take(i), Ok(#[trigger] known[i])) by {
        assert(told.take(i) =~= out.take(i));
        if i == trace.len() { assert(out.take(i) =~= out); }
    }
    assert forall|i: int| 0 <= i < known.len() implies gives(rule, known[i], #[trigger] told[i]) by {
        if i < trace.len() { assert(told[i] == out[i]); }
    }
    assert forall|g: usize| #[trigger] known.contains(g) <==> g < now.len() && now[g as int] by {
        vstd::seq_lib::lemma_seq_contains_after_push(trace, f, g);
    }
    lemma_settled(seeds, held, work, f, more);
    assert forall|j: int| 0 <= j < told.len() implies settled(#[trigger] told[j], now, next) by {
        if j < out.len() {
            lemma_settled(out[j], held, work, f, more);
        } else {
            assert forall|k: int| 0 <= k < more.len() implies next.contains(#[trigger] more[k]) by {
                assert(next[work.len() - 1 + k] == more[k]);
            }
        }
    }
    assert forall|k: int| 0 <= k < next.len() implies reached(seeds, told, #[trigger] next[k]) by {
        if k < work.len() - 1 {
            assert(next[k] == work[k + 1]);
            lemma_reached(seeds, out, more, work[k + 1]);
        } else {
            assert(next[k] == more[k - (work.len() - 1)]);
            assert(told[out.len() as int].contains(next[k]));
        }
    }
}

/// Which of the facts below `count` follow from `seeds` under `rule`, or
/// an error met on the way. `None` when a step names a fact past `count`.
pub fn closure<E, R: Fn(usize) -> Result<Vec<Step<E>>, E>>(count: usize, seeds: Vec<Step<E>>, rule: R) -> (r: Option<Result<Vec<bool>, E>>)
    requires
        forall|f: usize| f < count ==> #[trigger] rule.requires((f,)),
    ensures
        match r {
            // Nothing is missing, and nothing lacks a derivation.
            Some(Ok(held)) => exists|trace: Seq<usize>, out: Seq<Seq<Step<E>>>| {
                &&& #[trigger] derived(seeds@, rule, trace, out)
                &&& held.len() == count
                &&& trace.no_duplicates()
                &&& forall|f: usize| #[trigger] trace.contains(f) <==> f < count && held[f as int]
                &&& forall|s: Step<E>| reached(seeds@, out, s) ==> #[trigger] done(s, held@)
            },
            Some(Err(e)) => exists|trace: Seq<usize>, out: Seq<Seq<Step<E>>>| #[trigger]
                derived(seeds@, rule, trace, out) && (reached(seeds@, out, Err(e)) || exists|f: usize|
                    reached(seeds@, out, Ok(f)) && #[trigger] rule.ensures((f,), Err(e))),
            None => exists|trace: Seq<usize>, out: Seq<Seq<Step<E>>>, f: usize| #[trigger]
                derived(seeds@, rule, trace, out) && f >= count && #[trigger] reached(seeds@, out, Ok(f)),
        },
{
    let mut held = vec![false; count];
    let ghost first = seeds@;
    let mut work: VecDeque<Step<E>> = VecDeque::new();
    push_all(&mut work, seeds);
    let ghost mut trace: Seq<usize> = seq![];
    let ghost mut out: Seq<Seq<Step<E>>> = seq![];
    assert(work@ =~= first);
    loop
        invariant
            forall|f: usize| f < count ==> #[trigger] rule.requires((f,)),
            first == seeds@,
            held.len() == count,
            standing(first, rule, trace, out, held@, work@),
        decreases unheld(held@), work@.len(),
    {
        let ghost was = work@;
        let fact = match work.pop_front() {
            None => {
                assert(was =~= seq![]);
                proof { lemma_finished(first, rule, trace, out, held@); }
                return Some(Ok(held));
            },
            Some(Err(e)) => {
                assert(reached(first, out, was[0]));
                return Some(Err(e));
            },
            Some(Ok(fact)) => fact,
        };
        assert(work@ =~= was.skip(1));
        assert(was[0] == Step::<E>::Ok(fact));
        assert(reached(first, out, was[0]));
        if fact >= count {
            return None;
        }
        if held[fact] {
            proof { lemma_known(first, rule, trace, out, held@, was, fact); }
            continue;
        }
        let steps = match rule(fact) {
            Ok(steps) => steps,
            Err(e) => return Some(Err(e)),
        };
        proof {
            lemma_followed(first, rule, trace, out, held@, was, fact, steps@);
            lemma_unheld(held@, fact as int);
            trace = trace.push(fact);
            out = out.push(steps@);
        }
        held.set(fact, true);
        push_all(&mut work, steps);
    }
}

} // verus!
