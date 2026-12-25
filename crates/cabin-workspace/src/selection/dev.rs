//! Dev edges start at selected primary packages, never at their closure.

use super::ResolvedSelection;
use vstd::prelude::*;

verus! {

/// Only tests and examples link dev-dependencies, so a command needs
/// them when it names one, or selects every one or every target.
pub fn needs_dev(
    all_targets: bool, all_tests: bool, all_examples: bool, tests: &[String], examples: &[String],
) -> (needed: bool)
    ensures
        needed == (all_targets || all_tests || all_examples || tests@.len() > 0
            || examples@.len() > 0),
{
    all_targets || all_tests || all_examples || !tests.is_empty() || !examples.is_empty()
}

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
