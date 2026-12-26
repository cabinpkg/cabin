//! Which lockfile entries outlive a run that did not select them.

use vstd::prelude::*;

verus! {

/// Where a run takes the package of a name from.
#[derive(Debug, Clone, Copy)]
pub enum Supply {
    /// The registry, in a version that this run selected.
    Registry,
    /// A workspace member, a path dependency or a patch.
    Local,
    /// Nowhere: the run does not need it.
    Unused,
}

/// What a run knows about one entry of the lockfile it found.
#[derive(Debug, Clone, Copy)]
pub struct LockedEntry {
    pub supply: Supply,
    /// A manifest it read declares the name.
    pub declared: bool,
}

pub open spec fn is_left_out(entry: LockedEntry) -> bool {
    entry.supply is Unused && entry.declared
}

/// Whether some run takes a declared dependency in: the dev dependencies
/// of a package other than a workspace member or the root never apply.
pub fn dependency_applies(dev: bool, by_primary: bool) -> (applies: bool)
    ensures applies == (dev ==> by_primary),
{
    !dev || by_primary
}

/// Whether the run did not read the manifest of a path dependency that
/// applies, as a build does with a dev one.  `loaded` says of each
/// whether it did.
fn leaves_manifest_unread(loaded: &[bool]) -> (unread: bool)
    ensures unread == exists|i: int| 0 <= i < loaded@.len() && !#[trigger] loaded@[i],
{
    let mut i = 0;
    while i < loaded.len()
        invariant
            i <= loaded@.len(),
            forall|j: int| 0 <= j < i ==> #[trigger] loaded@[j],
        decreases loaded.len() - i,
    {
        if !loaded[i] {
            assert(!loaded@[i as int]);
            return true;
        }
        i += 1;
    }
    false
}

/// Whether the run left a locked dependency out, as a build does with dev
/// and disabled optional dependencies.
fn leaves_one_out(entries: &[LockedEntry]) -> (found: bool)
    ensures
        found == exists|i: int| 0 <= i < entries@.len() && is_left_out(#[trigger] entries@[i]),
{
    let mut i = 0;
    while i < entries.len()
        invariant
            i <= entries@.len(),
            forall|j: int| 0 <= j < i ==> !is_left_out(#[trigger] entries@[j]),
        decreases entries.len() - i,
    {
        if matches!(entries[i].supply, Supply::Unused) && entries[i].declared {
            assert(is_left_out(entries@[i as int]));
            return true;
        }
        i += 1;
    }
    false
}

/// Whether a run keeps all entries that it did not select, or drops them all.
///
/// A run over the whole workspace drops them when it chooses all versions
/// again (`update_all`), and when nothing can need them.  It cannot rule
/// that out with the manifest of a path dependency not `loaded`, or with
/// a locked dependency left out: what that one needs in turn is unknown.
pub fn keeps_unselected_entries(
    partial: bool, update_all: bool, loaded: &[bool], entries: &[LockedEntry],
) -> (keep: bool)
    ensures
        keep == (partial || (!update_all && (
            (exists|i: int| 0 <= i < loaded@.len() && !#[trigger] loaded@[i])
            || (exists|i: int| 0 <= i < entries@.len() && is_left_out(#[trigger] entries@[i]))
        ))),
{
    partial || (!update_all && (leaves_manifest_unread(loaded) || leaves_one_out(entries)))
}

/// Whether the old entry of a name goes into the new lockfile as it is.
/// One for a name that a local package supplies does too: a run with
/// `--no-patches` takes a patched name from the registry.
pub fn entry_stays(keep: bool, supply: Supply) -> (stays: bool)
    ensures stays == (keep && !(supply is Registry)),
{
    keep && !matches!(supply, Supply::Registry)
}

/// Whether the entry of a selected package lists a dependency it declares:
/// when the run selects that too, or keeps its old entry (`stays`) and
/// the package's old entry `listed` it.  So a run neither takes back
/// what another one listed nor makes the lockfile stale for it.
pub fn lists_dependency(supply: Supply, stays: bool, listed: bool) -> (lists: bool)
    ensures lists == (supply is Registry || (supply is Unused && stays && listed)),
{
    match supply {
        Supply::Registry => true,
        Supply::Local => false,
        Supply::Unused => stays && listed,
    }
}

} // verus!
