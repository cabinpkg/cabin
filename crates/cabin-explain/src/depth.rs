//! How far a tree with a depth limit lists what is below a package.

use vstd::prelude::*;

verus! {

/// Whether a listing with `levels` levels left below its package, `None`
/// without a limit, gets to `level`.
pub open spec fn within(levels: Option<usize>, level: nat) -> bool {
    levels matches Some(levels) ==> level <= levels
}

/// Whether the limit allows the next level of the tree.
pub(crate) fn shows_children(levels: Option<usize>) -> (show: bool)
    ensures
        show <==> within(levels, 1),
{
    !matches!(levels, Some(0))
}

/// Whether a package listed before with `listed` levels below it needs no
/// second listing with `left`: the first one got to every level that this
/// one would.
pub(crate) fn covers(listed: Option<usize>, left: Option<usize>) -> (covers: bool)
    ensures
        covers <==> forall|level: nat| #[trigger] within(left, level) ==> within(listed, level),
{
    match (listed, left) {
        (None, _) => true,
        (Some(_), None) => {
            assert(within(left, listed->0 as nat + 1) && !within(listed, listed->0 as nat + 1));
            false
        },
        (Some(listed), Some(left)) => {
            assert(within(Some(left), left as nat));
            left <= listed
        },
    }
}

/// What to record as listed below a package that was given `left` levels:
/// `None`, as without a limit, when the limit cut nothing off.  `below`
/// is what is recorded for each package directly below it, with
/// `Some(0)` for one that was not listed.
pub(crate) fn recorded(left: Option<usize>, below: &[Option<usize>]) -> (recorded: Option<usize>)
    ensures
        recorded is Some <==> left is Some && exists|i: int|
            0 <= i < below@.len() && #[trigger] below@[i] is Some,
        recorded is Some ==> recorded == left,
{
    for each in iter: below
        invariant
            forall|i: int| 0 <= i < iter.index() ==> #[trigger] below@[i] is None,
    {
        if each.is_some() {
            return left;
        }
    }
    None
}

} // verus!
