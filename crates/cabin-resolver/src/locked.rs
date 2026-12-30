//! Helpers shared by the root preflight and the transitive
//! `choose_version` path when validating a lockfile-pinned
//! candidate: [`validate_locked_metadata`], the missing / checksum
//! check both call sites need to run in the same order before the
//! constraint check, and [`check_locked_pin_listed`], its
//! missing / checksum part that every mode keeping pins runs over the
//! solution.

use cabin_core::PackageName;
use cabin_index::{IndexEntry, VersionMetadata};
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::utf8::encode_utf8;

use crate::error::ResolveError;
use crate::input::LockedVersion;

verus! {

/// Whether resolution may select a version.  A yank, or an index entry
/// this Cabin cannot read, stops new selections, never a lockfile that
/// already pins the version.  `pinned` must reflect the resolve mode: an
/// update drops the pin.
pub(crate) fn selectable(readable: bool, yanked: bool, pinned: bool) -> (selectable: bool)
    ensures
        pinned ==> selectable,
        !pinned ==> selectable == (readable && !yanked),
{
    pinned || (readable && !yanked)
}

/// Whether one of the revision `ids` is the start of an archive's
/// `digest`, and so names that archive.
fn lists(ids: &[String], digest: &str) -> (yes: bool)
    ensures
        yes == exists|i: int|
            0 <= i < ids.len() && encode_utf8(#[trigger] ids[i]@).is_prefix_of(encode_utf8(digest@)),
{
    for id in seen: ids
        invariant
            forall|j: int|
                0 <= j < seen.index() ==> !encode_utf8(#[trigger] ids[j]@).is_prefix_of(encode_utf8(digest@)),
    {
        let id: &str = id;
        if digest.as_bytes().starts_with(id.as_bytes()) {
            return true;
        }
    }
    false
}

} // verus!

/// Run the missing / checksum checks for a locked candidate, in that
/// order.  Being pinned, it is [`selectable`] whether yanked or not.
pub(crate) fn validate_locked_metadata(
    name: &PackageName,
    locked: &LockedVersion,
    entry: &IndexEntry,
) -> Result<(), ResolveError> {
    let meta = locked_metadata(name, locked, entry)?;
    check_locked_revision(name, locked, meta)?;
    // A checksum-free lockfile record cannot name a revision of a
    // version that has them: falling back to the current revision
    // would silently break the locked-reproduction guarantee, so
    // this path (only reachable via a hand-edited lockfile) is a
    // hard error in `Locked` mode - the only mode that runs this
    // validation.
    if locked.checksum.is_none() && meta.checksum.is_some() {
        return Err(ResolveError::LockedChecksumMissing {
            name: name.as_str().to_owned(),
            version: locked.version.to_string(),
        });
    }
    Ok(())
}

/// Refuse a pin the index no longer lists, the locked version or its
/// pinned packaging revision.  Published revisions are immutable and
/// stay listed, so such an index is not the one the lockfile was
/// resolved against, or it was tampered with; `PreferLocked` must not
/// quietly re-pin to whatever it now offers.
pub(crate) fn check_locked_pin_listed(
    name: &PackageName,
    locked: &LockedVersion,
    entry: &IndexEntry,
) -> Result<(), ResolveError> {
    check_locked_revision(name, locked, locked_metadata(name, locked, entry)?)
}

/// Whether this Cabin cannot read what `locked` pins, for no other
/// reason to distrust the index: it still lists what is pinned.
///
/// Verus has no model of the version-keyed maps this looks into;
/// `an_unreadable_pin_the_index_dropped_never_moves` covers it.
pub(crate) fn is_unreadable_but_listed(locked: &LockedVersion, entry: &IndexEntry) -> bool {
    let checksum = locked.checksum.as_ref();
    let unreadable = entry.unreadable.get(&locked.version);
    entry.unreadable_pin(&locked.version, checksum).is_some()
        && unreadable
            .zip(checksum)
            .is_none_or(|(version, checksum)| lists(&version.revisions, checksum.hex()))
}

fn locked_metadata<'a>(
    name: &PackageName,
    locked: &LockedVersion,
    entry: &'a IndexEntry,
) -> Result<&'a VersionMetadata, ResolveError> {
    if let Some(reason) = entry.unreadable_pin(&locked.version, locked.checksum.as_ref()) {
        return Err(ResolveError::UnreadableVersion {
            name: name.as_str().to_owned(),
            version: locked.version.to_string(),
            reason: reason.to_owned(),
        });
    }
    entry
        .versions
        .get(&locked.version)
        .ok_or_else(|| ResolveError::LockedVersionMissing {
            name: name.as_str().to_owned(),
            version: locked.version.to_string(),
        })
}

/// The lockfile checksum pins a packaging revision.  A superseded
/// revision still satisfies the pin while the index lists it.  Entries
/// for an index version without revisions (resolver-only fixtures)
/// skip the check - such a version cannot be fetched at all, so there
/// is no revision to pin.
fn check_locked_revision(
    name: &PackageName,
    locked: &LockedVersion,
    meta: &VersionMetadata,
) -> Result<(), ResolveError> {
    if let (Some(locked_ck), Some(current_ck)) = (&locked.checksum, &meta.checksum)
        && !meta
            .revisions
            .values()
            .any(|rev| &rev.checksum == locked_ck)
    {
        return Err(ResolveError::LockedChecksumMismatch {
            name: name.as_str().to_owned(),
            version: locked.version.to_string(),
            expected: locked_ck.as_str().to_owned(),
            actual: current_ck.as_str().to_owned(),
        });
    }
    Ok(())
}
