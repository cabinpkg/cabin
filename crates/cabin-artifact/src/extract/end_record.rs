//! Which end record of a zip counts, and what it says.
//!
//! [`read`] says so exactly, and Verus proves that [`end_record`] gives
//! that answer.  The zip parser must not settle on another record: it tries
//! the signatures from the last one back, passes over one with fewer than
//! 22 bytes from it to the end of the file, and looks no further back than
//! the bytes that the caller hands to [`end_record`].

#[cfg(verus_only)]
use vstd::bytes::{spec_u16_from_le_bytes, spec_u32_from_le_bytes};
use vstd::prelude::*;

verus! {

/// Why an end record is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EndRecordError {
    Missing,
    CutShort,
    Zip64,
    SeveralDisks,
    TooManyEntries,
    /// The directory does not end at the record.
    Misplaced,
}

/// The length of an end record without its comment.
const FIXED: usize = 22;

/// `PK\x05\x06`, which begins an end record.
pub(super) const END_SIG: u32 = 0x0605_4b50;

/// `PK\x06\x07`, which begins a zip64 locator.
pub(super) const LOCATOR_SIG: u32 = 0x0706_4b50;

/// `PK\x01\x02`, which begins the entry of a file in the directory.
pub(super) const LISTING_SIG: u32 = 0x0201_4b50;

pub(super) open spec fn le16(bytes: Seq<u8>, at: int) -> u16 {
    spec_u16_from_le_bytes(bytes.subrange(at, at + 2))
}

pub(super) open spec fn le32(bytes: Seq<u8>, at: int) -> u32 {
    spec_u32_from_le_bytes(bytes.subrange(at, at + 4))
}

/// The kind of record that `signature` begins is at `at`.
pub(super) open spec fn signed(bytes: Seq<u8>, at: int, signature: u32) -> bool {
    0 <= at && at + 4 <= bytes.len() && le32(bytes, at) == signature
}

/// The last end-record signature that starts before `end`, or -1.
pub(super) open spec fn last_signed(tail: Seq<u8>, end: int) -> int
    decreases end,
{
    if end <= 0 {
        -1
    } else if signed(tail, end - 1, END_SIG) {
        end - 1
    } else {
        last_signed(tail, end - 1)
    }
}

/// `tail` ends in a whole record without a comment.
pub(super) open spec fn closed(tail: Seq<u8>) -> bool {
    signed(tail, tail.len() - 22, END_SIG) && le16(tail, tail.len() - 2) == 0
}

/// Where the record that counts is.  If the file ends in a record without a
/// comment, a later signature lies in the fields of that record, with too
/// few bytes after it for another one.
pub(super) open spec fn counted(tail: Seq<u8>) -> int {
    if closed(tail) { tail.len() - 22 } else { last_signed(tail, tail.len() as int) }
}

/// The number of entries and where the directory starts, for a file that
/// ends in `tail`, whose first byte is at `from`.
pub(super) open spec fn read(tail: Seq<u8>, from: int, most: int) -> Result<(u16, u64), EndRecordError> {
    let at = counted(tail);
    let (count, size, offset) = (le16(tail, at + 10), le32(tail, at + 12), le32(tail, at + 16));
    if at < 0 {
        Err(EndRecordError::Missing)
    } else if tail.len() < at + 22 || tail.len() < at + 22 + le16(tail, at + 20) {
        Err(EndRecordError::CutShort)
    } else if signed(tail, at - 20, LOCATOR_SIG) {
        Err(EndRecordError::Zip64)
    } else if le16(tail, at + 4) != 0 || le16(tail, at + 6) != 0 || le16(tail, at + 8) != count {
        Err(EndRecordError::SeveralDisks)
    } else if count > most {
        Err(EndRecordError::TooManyEntries)
    } else if from + at - size < offset {
        Err(EndRecordError::Misplaced)
    } else {
        Ok((count, (from + at - size) as u64))
    }
}

fn u16_at(bytes: &[u8], at: usize) -> (value: u16)
    requires at + 2 <= bytes@.len(),
    ensures value == le16(bytes@, at as int),
{
    let pair = [bytes[at], bytes[at + 1]];
    assert(pair@ =~= bytes@.subrange(at as int, at + 2));
    u16::from_le_bytes(pair)
}

fn u32_at(bytes: &[u8], at: usize) -> (value: u32)
    requires at + 4 <= bytes@.len(),
    ensures value == le32(bytes@, at as int),
{
    let four = [bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]];
    assert(four@ =~= bytes@.subrange(at as int, at + 4));
    u32::from_le_bytes(four)
}

fn is_signed(bytes: &[u8], at: usize, signature: u32) -> (found: bool)
    ensures found == signed(bytes@, at as int, signature),
{
    bytes.len() >= 4 && at <= bytes.len() - 4 && u32_at(bytes, at) == signature
}

fn find(tail: &[u8]) -> (found: Option<usize>)
    ensures
        match found {
            Some(at) => at == counted(tail@) && at < tail@.len(),
            None => counted(tail@) < 0,
        },
{
    let len = tail.len();
    if len >= FIXED && is_signed(tail, len - FIXED, END_SIG) && u16_at(tail, len - 2) == 0 {
        return Some(len - FIXED);
    }
    let mut end = len;
    while end > 0
        invariant
            end <= len == tail@.len(),
            !closed(tail@),
            last_signed(tail@, len as int) == last_signed(tail@, end as int),
        decreases end,
    {
        end -= 1;
        if is_signed(tail, end, END_SIG) {
            return Some(end);
        }
    }
    None
}

/// Reads the end record of a file from its last bytes, `tail`, of which
/// the first is at `from` in the file.  `most` limits the entries.
pub(super) fn end_record(tail: &[u8], from: u64, most: usize) -> (result: Result<(u16, u64), EndRecordError>)
    ensures from + tail@.len() <= u64::MAX ==> result == read(tail@, from as int, most as int),
{
    let Some(at) = find(tail) else {
        return Err(EndRecordError::Missing);
    };
    let len = tail.len();
    if len - at < FIXED || len - at - FIXED < usize::from(u16_at(tail, at + 20)) {
        return Err(EndRecordError::CutShort);
    }
    if at >= 20 && is_signed(tail, at - 20, LOCATOR_SIG) {
        return Err(EndRecordError::Zip64);
    }
    let count = u16_at(tail, at + 10);
    if u16_at(tail, at + 4) != 0 || u16_at(tail, at + 6) != 0 || u16_at(tail, at + 8) != count {
        return Err(EndRecordError::SeveralDisks);
    }
    if usize::from(count) > most {
        return Err(EndRecordError::TooManyEntries);
    }
    let end = from.saturating_add(at as u64);
    let size = u64::from(u32_at(tail, at + 12));
    let offset = u64::from(u32_at(tail, at + 16));
    if end < size || end - size < offset {
        return Err(EndRecordError::Misplaced);
    }
    Ok((count, end - size))
}

} // verus!
