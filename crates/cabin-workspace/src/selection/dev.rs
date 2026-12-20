//! Dev edges start at selected primary packages, never at their closure.

use super::ResolvedSelection;
use vstd::prelude::*;

verus! {

/// Return the primary indices for a dev-aware reload, or keep the ordinary graph.
pub fn dev_primaries(selection: &ResolvedSelection, include_dev: bool) -> (roots: Option<&[usize]>)
    ensures
        roots.is_some() == include_dev,
        roots matches Some(indices) ==> indices@ == selection.packages@,
{
    if include_dev {
        Some(selection.packages.as_slice())
    } else {
        None
    }
}

} // verus!
