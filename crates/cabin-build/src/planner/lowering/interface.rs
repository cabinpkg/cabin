//! Which dependencies a target compiles against.

use std::collections::HashSet;
use std::hash::Hash;
use vstd::prelude::*;

#[cfg(verus_only)]
use super::walk::lawful;
#[cfg(verus_only)]
use vstd::std_specs::hash::{hash_set_inv, lemma_hash_set_insert_ensures_if_obeys_deep_eq};

verus! {

/// A node a walk visits, and the one it was reached through.
pub(in crate::planner) struct Visit<T> {
    pub(in crate::planner) node: T,
    pub(in crate::planner) via: T,
}

pub(in crate::planner) open spec fn visited<T: DeepView>(visits: Seq<Visit<T>>, value: T::V) -> bool {
    exists|i: int| 0 <= i < visits.len() && (#[trigger] visits[i]).node.deep_view() == value
}

/// `edges` leads to this value, by a public edge or, with `private`, by any.
pub(in crate::planner) open spec fn among<T: DeepView>(edges: Seq<(T, bool)>, private: bool, value: T::V) -> bool {
    exists|k: int| 0 <= k < edges.len() && ((#[trigger] edges[k]).1 || private) && edges[k].0.deep_view() == value
}

/// `via` leads to `node`: it is the start, by any edge, or one of the first
/// `before` visits, by a public one.
pub(in crate::planner) open spec fn led<T: DeepView>(
    start: T, first: Seq<(T, bool)>, visits: Seq<Visit<T>>, answers: Seq<Seq<(T, bool)>>, before: int, visit: Visit<T>,
) -> bool {
    ||| visit.via.deep_view() == start.deep_view() && among(first, true, visit.node.deep_view())
    ||| exists|j: int| 0 <= j < before && (#[trigger] visits[j]).node.deep_view() == visit.via.deep_view()
        && among(answers[j], false, visit.node.deep_view())
}

/// The visits are those of all that `start` sees, each once and `start`
/// never: what any edge of its own leads to, and what a public edge of one
/// seen leads to. Each was reached through one visited before it, or from
/// the start. A node's edges are an answer `edges` can give for it, each
/// with whether it is public. The order of the visits is not said.
#[verifier::prophetic]
pub(in crate::planner) open spec fn sees<T: DeepView, S: Fn(T) -> Vec<(T, bool)>>(start: T, edges: S, visits: Seq<Visit<T>>) -> bool {
    exists|first: Seq<(T, bool)>, answers: Seq<Seq<(T, bool)>>| #[trigger] sees_by(start, edges, visits, first, answers)
}

#[verifier::prophetic]
pub(in crate::planner) open spec fn sees_by<T: DeepView, S: Fn(T) -> Vec<(T, bool)>>(
    start: T, edges: S, visits: Seq<Visit<T>>, first: Seq<(T, bool)>, answers: Seq<Seq<(T, bool)>>,
) -> bool {
    &&& answer_of(edges, start, first)
    &&& answers.len() == visits.len()
    &&& forall|i: int| 0 <= i < visits.len() ==> answer_of(edges, (#[trigger] visits[i]).node, answers[i])
    &&& forall|i: int, j: int| 0 <= i < j < visits.len()
        ==> (#[trigger] visits[i]).node.deep_view() != (#[trigger] visits[j]).node.deep_view()
    &&& !visited(visits, start.deep_view())
    &&& forall|value: T::V| #[trigger] among(first, true, value) ==> value == start.deep_view() || visited(visits, value)
    &&& forall|i: int, value: T::V| 0 <= i < answers.len() && #[trigger] among(answers[i], false, value)
        ==> value == start.deep_view() || visited(visits, value)
    &&& forall|i: int| 0 <= i < visits.len() ==> led(start, first, visits, answers, i, #[trigger] visits[i])
}

#[verifier::prophetic]
pub(in crate::planner) open spec fn answer_of<T, S: Fn(T) -> Vec<(T, bool)>>(edges: S, node: T, answer: Seq<(T, bool)>) -> bool {
    exists|given: Vec<(T, bool)>| #[trigger] edges.ensures((node,), given) && given@ == answer
}

/// A node to come is on the stack.
spec fn pending<T: DeepView>(stack: Seq<Visit<T>>, value: T::V) -> bool {
    exists|i: int| 0 <= i < stack.len() && (#[trigger] stack[i]).node.deep_view() == value
}

/// Put on the stack what `edges` of `via` leads to, by a public edge or,
/// with `private`, by any.
fn follow<T: Copy + DeepView>(edges: Vec<(T, bool)>, private: bool, via: T, stack: &mut Vec<Visit<T>>)
    ensures
        old(stack)@.is_prefix_of(final(stack)@),
        forall|i: int| old(stack).len() <= i < final(stack).len() ==> (#[trigger] final(stack)@[i]).via == via
            && among(edges@, private, final(stack)@[i].node.deep_view()),
        forall|value: T::V| #[trigger] among(edges@, private, value) ==> pending(final(stack)@, value),
{
    let ghost all = edges@;
    for edge in seen: edges
        invariant
            seen.seq() == all,
            old(stack)@.is_prefix_of(stack@),
            forall|i: int| old(stack).len() <= i < stack.len() ==> (#[trigger] stack@[i]).via == via
                && among(all, private, stack@[i].node.deep_view()),
            forall|k: int| 0 <= k < seen.index() && ((#[trigger] all[k]).1 || private) ==> pending(stack@, all[k].0.deep_view()),
    {
        let ghost before = stack@;
        assert(all[seen.index() as int] == edge);
        if edge.1 || private {
            stack.push(Visit { node: edge.0, via });
            assert(stack@[before.len() as int].node.deep_view() == edge.0.deep_view());
        }
        assert forall|value: T::V| #[trigger] pending(before, value) implies pending(stack@, value) by {
            let i = choose|i: int| 0 <= i < before.len() && (#[trigger] before[i]).node.deep_view() == value;
            assert(stack@[i].node.deep_view() == value);
        }
        assert(before.is_prefix_of(stack@));
    }
}

/// What `start` sees. The last edge of each list comes first, and each
/// visit is followed by those it leads to.
pub(in crate::planner) fn visit<T: Copy + Eq + Hash + DeepView, S: Fn(T) -> Vec<(T, bool)>>(start: T, edges: S) -> (visits: Vec<Visit<T>>)
    requires
        lawful::<T>(),
        forall|node: T| edges.requires((node,)),
    ensures
        sees(start, edges, visits@),
{
    broadcast use {lemma_hash_set_insert_ensures_if_obeys_deep_eq, vstd::std_specs::hash::group_hash_axioms};
    let mut met = HashSet::new();
    assert(met.deep_view() =~= Set::<T::V>::empty());
    met.insert(start);
    let mut stack: Vec<Visit<T>> = Vec::new();
    let own = edges(start);
    let ghost first = own@;
    follow(own, true, start, &mut stack);
    let mut visits: Vec<Visit<T>> = Vec::new();
    let ghost mut answers: Seq<Seq<(T, bool)>> = seq![];
    // The stack at the start of a round.
    let ghost mut whole = stack@;
    while let Some(next) = stack.pop()
        invariant
            whole == stack@,
            lawful::<T>(),
            hash_set_inv(&met),
            forall|node: T| edges.requires((node,)),
            answer_of(edges, start, first),
            answers.len() == visits.len(),
            forall|value: T::V| #[trigger] met.deep_view().contains(value) <==> value == start.deep_view() || visited(visits@, value),
            forall|i: int| 0 <= i < visits.len() ==> answer_of(edges, (#[trigger] visits@[i]).node, answers[i]),
            forall|i: int, j: int| 0 <= i < j < visits.len()
                ==> (#[trigger] visits@[i]).node.deep_view() != (#[trigger] visits@[j]).node.deep_view(),
            !visited(visits@, start.deep_view()),
            forall|value: T::V| #[trigger] among(first, true, value)
                ==> value == start.deep_view() || visited(visits@, value) || pending(stack@, value),
            forall|i: int, value: T::V| 0 <= i < answers.len() && #[trigger] among(answers[i], false, value)
                ==> value == start.deep_view() || visited(visits@, value) || pending(stack@, value),
            forall|i: int| 0 <= i < visits.len() ==> led(start, first, visits@, answers, i, #[trigger] visits@[i]),
            forall|i: int| 0 <= i < stack.len() ==> led(start, first, visits@, answers, visits.len() as int, #[trigger] stack@[i]),
        ensures
            stack.len() == 0,
        // No list is longer. The caller's nodes run out long before.
        decreases usize::MAX - visits.len(), stack.len(),
    {
        let ghost (before, rest, old_answers) = (visits@, stack@, answers);
        let ghost value = next.node.deep_view();
        proof {
            assert(whole == rest.push(next));
            assert forall|other: T::V| #[trigger] pending(whole, other) && other != value implies pending(rest, other) by {
                let i = choose|i: int| 0 <= i < whole.len() && (#[trigger] whole[i]).node.deep_view() == other;
                assert(rest[i].node.deep_view() == other);
            }
        }
        let node = next.node;
        if !met.insert(node) {
            proof { whole = rest; }
            continue;
        }
        let given = edges(node);
        let ghost answer = given@;
        visits.push(next);
        proof {
            answers = answers.push(answer);
            assert(answer_of(edges, node, answer));
            assert forall|other: T::V| #[trigger] visited(before, other) implies visited(visits@, other) by {
                let i = choose|i: int| 0 <= i < before.len() && (#[trigger] before[i]).node.deep_view() == other;
                assert(visits@[i].node.deep_view() == other);
            }
            assert(visits@[before.len() as int].node.deep_view() == value);
            assert forall|other: T::V| #[trigger] visited(visits@, other) implies other == value || visited(before, other) by {
                let i = choose|i: int| 0 <= i < visits.len() && (#[trigger] visits@[i]).node.deep_view() == other;
                if i < before.len() { assert(before[i].node.deep_view() == other); }
            }
            assert forall|bound: int, one: Visit<T>| 0 <= bound <= before.len() && #[trigger] led(start, first, before, old_answers, bound, one)
                implies led(start, first, visits@, answers, bound, one) by {
                if !(one.via.deep_view() == start.deep_view() && among(first, true, one.node.deep_view())) {
                    let j = choose|j: int| 0 <= j < bound && (#[trigger] before[j]).node.deep_view() == one.via.deep_view()
                        && among(old_answers[j], false, one.node.deep_view());
                    assert(visits@[j] == before[j] && answers[j] == old_answers[j]);
                }
            }
            assert forall|bound: int, one: Visit<T>| 0 <= bound <= before.len() && #[trigger] led(start, first, visits@, answers, bound, one)
                implies led(start, first, visits@, answers, visits.len() as int, one) by {}
        }
        follow(given, false, node, &mut stack);
        proof {
            assert forall|other: T::V| #[trigger] pending(rest, other) implies pending(stack@, other) by {
                let i = choose|i: int| 0 <= i < rest.len() && (#[trigger] rest[i]).node.deep_view() == other;
                assert(stack@[i].node.deep_view() == other);
            }
            assert forall|i: int| 0 <= i < stack.len() implies led(start, first, visits@, answers, visits.len() as int, #[trigger] stack@[i]) by {
                if i < rest.len() {
                    assert(led(start, first, before, old_answers, before.len() as int, rest[i]));
                } else {
                    assert(among(answers[before.len() as int], false, stack@[i].node.deep_view()));
                    assert(visits@[before.len() as int].node.deep_view() == stack@[i].via.deep_view());
                }
            }
            assert forall|i: int, other: T::V| 0 <= i < answers.len() && #[trigger] among(answers[i], false, other)
                implies other == start.deep_view() || visited(visits@, other) || pending(stack@, other) by {
                if i < before.len() { assert(answers[i] == old_answers[i]); }
            }
            whole = stack@;
        }
        assert(whole == stack@);
    }
    assert(sees_by(start, edges, visits@, first, answers));
    visits
}

} // verus!
