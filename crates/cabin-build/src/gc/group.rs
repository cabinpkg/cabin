//! Which catalog entries are the same file, as verified code
//! (`cargo verify`).  A new entry can connect two groups, one by its name
//! and one by the identity of its file.

use vstd::prelude::*;

verus! {

/// The last entry before one that is the same file by its identity, and by
/// its name but for case.
pub type Matches = (Option<usize>, Option<usize>);

pub open spec fn matched(matches: Matches, j: usize) -> bool {
    matches.0 == Some(j) || matches.1 == Some(j)
}

/// Each entry has matches before it only.
pub open spec fn earlier(matches: Seq<Matches>) -> bool {
    forall|i: int, j: usize| 0 <= i < matches.len() && #[trigger] matched(matches[i], j) ==> j < i
}

/// `label` is the same for any entry and its matches.
pub open spec fn respects(label: spec_fn(int) -> int, matches: Seq<Matches>) -> bool {
    forall|i: int, j: usize| 0 <= i < matches.len() && #[trigger] matched(matches[i], j) ==> label(i) == label(j as int)
}

/// No entry leads back or out of `group`.
spec fn forward(group: Seq<usize>) -> bool {
    forall|x: int| 0 <= x < group.len() ==> x <= #[trigger] group[x] < group.len()
}

/// Where the entries lead from `x` on.
spec fn root(group: Seq<usize>, x: int) -> int
    decreases group.len() - x,
{
    if 0 <= x < group[x] < group.len() { root(group, group[x] as int) } else { x }
}

proof fn lemma_root(group: Seq<usize>, x: int)
    requires forward(group), 0 <= x < group.len(),
    ensures x <= root(group, x) < group.len(), group[root(group, x)] == root(group, x),
    decreases group.len() - x,
{
    if x < group[x] {
        lemma_root(group, group[x] as int);
    }
}

/// All that led to `r` leads to `to`, the last entry, once `r` does.
proof fn lemma_joined(old: Seq<usize>, new: Seq<usize>, r: int, to: int, x: int)
    requires
        forward(old),
        old.len() == new.len(),
        to == old.len() - 1,
        0 <= x <= to,
        new[r] == to && 0 <= r <= to,
        forall|y: int| 0 <= y < old.len() ==> #[trigger] new[y] == old[y] || new[y] == to && root(old, y) == r,
    ensures root(new, x) == if root(old, x) == r { to } else { root(old, x) },
    decreases old.len() - x,
{
    reveal_with_fuel(root, 2);
    if x < to {
        if new[x] != to && x < old[x] {
            lemma_joined(old, new, r, to, old[x] as int);
        } else if new[x] == to {
            lemma_root(old, x);
        }
    }
}

/// Leads what `from` leads to, and all on the way there, to the last entry.
fn join(group: &mut Vec<usize>, from: usize, to: usize)
    requires
        forward(old(group)@),
        from <= to,
        to + 1 == old(group)@.len(),
    ensures
        final(group)@.len() == old(group)@.len(),
        forward(final(group)@),
        forall|x: int| 0 <= x < old(group)@.len() ==> #[trigger] root(final(group)@, x) == (
            if root(old(group)@, x) == root(old(group)@, from as int) { to as int } else { root(old(group)@, x) }),
{
    let ghost before = group@;
    let ghost r = root(before, from as int);
    let mut at = from;
    loop
        invariant_except_break
            forall|y: int| at <= y < before.len() ==> #[trigger] group@[y] == before[y],
        invariant
            before == old(group)@,
            forward(before),
            forward(group@),
            group@.len() == before.len(),
            to + 1 == before.len(),
            at <= to,
            r == root(before, at as int),
            forall|y: int| 0 <= y < before.len() ==> #[trigger] group@[y] == before[y] || group@[y] == to && root(before, y) == r,
        ensures
            forward(group@),
            group@.len() == before.len(),
            0 <= r <= to,
            group@[r] == to,
            forall|y: int| 0 <= y < before.len() ==> #[trigger] group@[y] == before[y] || group@[y] == to && root(before, y) == r,
        decreases to - at,
    {
        let next = group[at];
        group.set(at, to);
        if next == at {
            break;
        }
        at = next;
    }
    assert forall|x: int| 0 <= x < before.len() implies #[trigger] root(group@, x) == (
        if root(before, x) == r { to as int } else { root(before, x) }) by {
        lemma_joined(before, group@, r, to as int, x);
    }
    assert(forward(group@));
}

/// The group of each entry, given as the last entry in it: two entries are
/// in one group exactly when a chain of matches connects them.
pub fn groups(matches: &[Matches]) -> (group: Vec<usize>)
    requires earlier(matches@),
    ensures
        group@.len() == matches@.len(),
        forall|i: int| 0 <= i < matches@.len() ==> i <= #[trigger] group@[i] < matches@.len() && group@[group@[i] as int] == group@[i],
        forall|i: int, j: usize| 0 <= i < matches@.len() && #[trigger] matched(matches@[i], j) ==> group@[i] == group@[j as int],
        // And nothing else is: what all matches agree on, a group agrees on.
        forall|label: spec_fn(int) -> int, i: int| #[trigger] respects(label, matches@) && 0 <= i < matches@.len()
            ==> label(#[trigger] group@[i] as int) == label(i),
{
    let mut group: Vec<usize> = Vec::with_capacity(matches.len());
    for entry in seen: matches
        invariant
            earlier(matches@),
            group@.len() == seen.index(),
            forward(group@),
            forall|x: int, j: usize| 0 <= x < seen.index() && #[trigger] matched(matches@[x], j) ==> root(group@, x) == root(group@, j as int),
            forall|label: spec_fn(int) -> int, x: int| #[trigger] respects(label, matches@) && 0 <= x < seen.index()
                ==> label(#[trigger] root(group@, x)) == label(x),
    {
        let i = group.len();
        let ghost old = group@;
        group.push(i);
        proof {
            assert forall|x: int| 0 <= x < i implies #[trigger] root(group@, x) == root(old, x) by {
                lemma_same_root(old, group@, x);
            }
        }
        let (by_identity, by_case) = *entry;
        assert(*entry == matches@[i as int]);
        if let Some(j) = by_identity {
            assert(matched(matches@[i as int], j));
            join(&mut group, j, i);
        }
        if let Some(j) = by_case {
            assert(matched(matches@[i as int], j));
            join(&mut group, j, i);
        }
    }
    let ghost links = group@;
    let mut i = group.len();
    while i > 0
        invariant
            i <= group@.len() == links.len(),
            forward(links),
            forall|x: int| 0 <= x < i ==> #[trigger] group@[x] == links[x],
            forall|x: int| i <= x < links.len() ==> #[trigger] group@[x] == root(links, x),
        decreases i,
    {
        i -= 1;
        assert(i <= links[i as int] < links.len());
        let last = group[group[i]];
        group.set(i, last);
    }
    proof {
        assert forall|x: int| 0 <= x < links.len() implies x <= #[trigger] group@[x] < links.len() && group@[group@[x] as int] == group@[x] by {
            lemma_root(links, x);
        }
    }
    group
}

/// A new last entry that nothing leads to changes no other.
proof fn lemma_same_root(old: Seq<usize>, new: Seq<usize>, x: int)
    requires
        forward(old),
        new.len() == old.len() + 1,
        forall|y: int| 0 <= y < old.len() ==> new[y] == old[y],
        0 <= x < old.len(),
    ensures root(new, x) == root(old, x),
    decreases old.len() - x,
{
    if x < old[x] {
        lemma_same_root(old, new, old[x] as int);
    }
}

} // verus!
