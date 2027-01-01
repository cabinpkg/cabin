//! The single budget shared by all entries of an archive.

use vstd::prelude::*;

use crate::Limits;

verus! {

/// The ratio cap only engages above a floor of this base plus
/// [`FLOOR_BYTES_PER_ENTRY`] per permitted entry (by default
/// 4 MiB + 10000 x 2 KiB, about 23.5 MiB, far below anything that
/// could distress the runner).  Legitimate sources can compress far past
/// the ratio cap: at the packager's deflate level, 1 MiB of a
/// repeated generated-table line shrinks to about 2.5 KiB, a ratio
/// near 400, so without the floor such a small archive would be
/// rejected.  Zip framing plays no part: headers are stored
/// uncompressed and never counted in the decompressed total.
pub(super) const RATIO_FLOOR_BASE_BYTES: u64 = 4 * 1024 * 1024;

/// Floor growth per permitted entry (see [`RATIO_FLOOR_BASE_BYTES`]).
/// Nothing per entry is counted against the floor, so this term only
/// scales the floor with the entry cap.
pub(super) const FLOOR_BYTES_PER_ENTRY: u64 = 2048;

pub(super) open spec fn cap(compressed_size: nat, limits: Limits) -> int {
    vstd::math::min(
        vstd::math::max(
            limits.ratio_cap * compressed_size,
            RATIO_FLOOR_BASE_BYTES + limits.max_entries * FLOOR_BYTES_PER_ENTRY,
        ),
        limits.abs_cap_bytes as int,
    )
}

/// `compressed_size` includes the entire zip container. Only decompressed
/// entry contents count toward the result.
pub(super) fn decompressed_cap(compressed_size: usize, limits: &Limits) -> (result: u64)
    ensures result == cap(compressed_size as nat, *limits),
{
    let floor = RATIO_FLOOR_BASE_BYTES
        .saturating_add((limits.max_entries as u64).saturating_mul(FLOOR_BYTES_PER_ENTRY));
    limits.ratio_cap
        .saturating_mul(compressed_size as u64)
        .max(floor)
        .min(limits.abs_cap_bytes)
}

} // verus!
