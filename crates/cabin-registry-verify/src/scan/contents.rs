//! The contents of the files of an archive.
//!
//! Verus proves that each file has the size and the checksum that its
//! headers declare, and that all of them together keep to one cap, going by
//! what the decoder says of each.  That this is the truth is up to the
//! decoder.

use vstd::prelude::*;

use super::layout::Entry;
#[cfg(verus_only)]
use super::layout::{File, file, files, known};
use crate::Reason;

verus! {

/// What a decoder says of the data of a file.
pub(super) struct Decoded {
    pub(super) crc: u32,
    /// The bytes that came out of the data.
    pub(super) produced: u64,
    /// The bytes of the data that it read.
    pub(super) consumed: u64,
    /// What came out, if it was to be kept.
    pub(super) kept: Vec<u8>,
}

/// The sum of the sizes that `files` declare.
pub(super) open spec fn declared(files: Seq<File>) -> int
    decreases files.len(),
{
    if files.len() == 0 { 0 } else { declared(files.drop_last()) + files.last().size }
}

fn total(entries: &[Entry<'_>]) -> (total: u64)
    ensures total == vstd::math::min(declared(files(entries@)), u64::MAX as int),
{
    let mut total = 0u64;
    for entry in seen: entries
        invariant total == vstd::math::min(declared(files(entries@).take(seen.index() as int)), u64::MAX as int),
    {
        assert(files(entries@).take(seen.index() + 1).drop_last() =~= files(entries@).take(seen.index() as int));
        total = total.saturating_add(u64::from(entry.size));
    }
    assert(files(entries@).take(entries@.len() as int) =~= files(entries@));
    total
}

/// Adds `more` bytes to those that a decoder made of a file, which may
/// make up to `most`.
pub(super) fn metered(produced: u64, more: usize, most: u64) -> (result: Result<u64, Reason>)
    ensures
        result == if produced + more > most { Err(Reason::DecompressedTooLarge) } else { Ok((produced + more) as u64) },
{
    if produced > most || more as u64 > most - produced {
        return Err(Reason::DecompressedTooLarge);
    }
    Ok(produced + more as u64)
}

/// What the files before file `n` leave of `cap`.
pub(super) open spec fn left(files: Seq<File>, n: int, cap: u64) -> int {
    cap - declared(files.take(n))
}

/// `answer` is one that `decode` gives for `of` with `budget` bytes left.
#[verifier::prophetic]
spec fn answers<D: Fn(&Entry<'_>, u64, bool) -> Result<Decoded, Reason>>(
    decode: D, of: File, budget: u64, keep: bool, answer: Result<Decoded, Reason>,
) -> bool {
    exists|entry: &Entry<'_>| file(*entry) == of && #[trigger] decode.ensures((entry, budget, keep), answer)
}

/// `decode` has one answer for the same data, budget and use.
#[verifier::prophetic]
pub(super) closed spec fn steady<D: Fn(&Entry<'_>, u64, bool) -> Result<Decoded, Reason>>(decode: D) -> bool {
    forall|of: File, budget: u64, keep: bool, a: Result<Decoded, Reason>, b: Result<Decoded, Reason>|
        #[trigger] answers(decode, of, budget, keep, a) && #[trigger] answers(decode, of, budget, keep, b) ==> match (a, b) {
            (Ok(a), Ok(b)) => a.crc == b.crc && a.produced == b.produced && a.consumed == b.consumed && a.kept@ == b.kept@,
            (Err(a), Err(b)) => a == b,
            _ => false,
        }
}

/// `answer` is one that `decode` gives for file `n`, to be kept if it is the
/// one at `manifest`.
#[verifier::prophetic]
pub(super) closed spec fn decodes<D: Fn(&Entry<'_>, u64, bool) -> Result<Decoded, Reason>>(
    decode: D, files: Seq<File>, n: int, cap: u64, manifest: Option<usize>, answer: Result<Decoded, Reason>,
) -> bool {
    answers(decode, files[n], left(files, n, cap) as u64, manifest == Some(n as usize), answer)
}

/// What a file is refused for whose data came out as `out`.
pub(super) open spec fn mismatch(file: File, budget: int, out: Decoded) -> Option<Reason> {
    if out.produced > budget {
        Some(Reason::DecompressedTooLarge)
    } else if out.consumed != file.data.len() || out.produced != file.size {
        Some(Reason::HeaderMismatch("deflate"))
    } else if out.crc != file.crc {
        Some(Reason::HeaderMismatch("crc"))
    } else {
        None
    }
}

/// The first `outs.len()` of `files` came out as `outs` and as declared.
#[verifier::prophetic]
pub(super) open spec fn sound<D: Fn(&Entry<'_>, u64, bool) -> Result<Decoded, Reason>>(
    files: Seq<File>, outs: Seq<Decoded>, cap: u64, manifest: Option<usize>, decode: D,
) -> bool {
    &&& outs.len() <= files.len()
    &&& forall|i: int| 0 <= i < outs.len() ==> {
        &&& mismatch(files[i], left(files, i, cap), #[trigger] outs[i]) is None
        &&& decodes(decode, files, i, cap, manifest, Ok(outs[i]))
    }
}

/// `result` is what the contents of `files` come to: those of the one at
/// `manifest`, or the first fault.
#[verifier::prophetic]
pub(super) open spec fn filled<D: Fn(&Entry<'_>, u64, bool) -> Result<Decoded, Reason>>(
    files: Seq<File>, cap: u64, manifest: Option<usize>, decode: D, result: Result<Vec<u8>, Reason>,
) -> bool {
    if vstd::math::min(declared(files), u64::MAX as int) > cap {
        result == Err::<Vec<u8>, _>(Reason::DecompressedTooLarge)
    } else {
        exists|outs: Seq<Decoded>| #[trigger] sound(files, outs, cap, manifest, decode) && match result {
            Ok(bytes) => {
                &&& outs.len() == files.len() && declared(files) <= cap
                &&& manifest is Some && manifest->0 < files.len() && bytes == outs[manifest->0 as int].kept
            },
            Err(reason) => if outs.len() == files.len() {
                reason is ManifestMissing && !(manifest is Some && manifest->0 < files.len())
            } else {
                spoiled(files, outs.len() as int, cap, manifest, decode, reason)
            },
        }
    }
}

/// `reason` is why file `n` is refused after those before it.
#[verifier::prophetic]
pub(super) open spec fn spoiled<D: Fn(&Entry<'_>, u64, bool) -> Result<Decoded, Reason>>(
    files: Seq<File>, n: int, cap: u64, manifest: Option<usize>, decode: D, reason: Reason,
) -> bool {
    exists|answer| #[trigger] decodes(decode, files, n, cap, manifest, answer) && match answer {
        Err(error) => reason == error,
        Ok(out) => mismatch(files[n], left(files, n, cap), out) == Some(reason),
    }
}

/// Checks the contents of all files against their headers, and keeps those
/// of the one at `manifest`.
pub(super) fn checked<D: Fn(&Entry<'_>, u64, bool) -> Result<Decoded, Reason>>(
    entries: &[Entry<'_>], cap: u64, manifest: Option<usize>, decode: D,
) -> (result: Result<Vec<u8>, Reason>)
    requires
        forall|entry: &Entry<'_>, budget: u64, keep: bool| known(entry.method) ==> decode.requires((entry, budget, keep)),
        forall|i: int| 0 <= i < entries@.len() ==> known((#[trigger] entries@[i]).method),
    ensures filled(files(entries@), cap, manifest, decode, result),
{
    // A cheap pre-check on the sum of declared uncompressed sizes,
    // before inflating anything.
    if total(entries) > cap {
        return Err(Reason::DecompressedTooLarge);
    }
    let ghost all = files(entries@);
    let ghost mut outs: Seq<Decoded> = seq![];
    let mut budget = cap;
    let mut kept: Option<Vec<u8>> = None;
    assert(all.take(0) =~= seq![]);
    for (at, entry) in seen: entries.iter().enumerate()
        invariant
            forall|entry: &Entry<'_>, budget: u64, keep: bool| known(entry.method) ==> decode.requires((entry, budget, keep)),
            forall|i: int| 0 <= i < entries@.len() ==> known((#[trigger] entries@[i]).method),
            all == files(entries@) && vstd::math::min(declared(all), u64::MAX as int) <= cap,
            outs.len() == seen.index(),
            budget == left(all, seen.index() as int, cap),
            sound(all, outs, cap, manifest, decode),
            match kept {
                Some(bytes) => manifest is Some && manifest->0 < seen.index() && bytes == outs[manifest->0 as int].kept,
                None => !(manifest is Some && manifest->0 < seen.index()),
            },
    {
        let ghost n = seen.index() as int;
        assert(all[n] == file(*entry));
        assert(all.take(n + 1).drop_last() =~= all.take(n));
        // The root manifest is retained: the consistency pass parses it.
        let keep = manifest == Some(at);
        let answer = decode(entry, budget, keep);
        assert(decodes(decode, all, n, cap, manifest, answer));
        let out = answer?;
        if out.produced > budget {
            return Err(Reason::DecompressedTooLarge);
        }
        if out.consumed != entry.data.len() as u64 || out.produced != u64::from(entry.size) {
            return Err(Reason::HeaderMismatch("deflate"));
        }
        if out.crc != entry.crc {
            return Err(Reason::HeaderMismatch("crc"));
        }
        budget -= out.produced;
        let ghost before = outs;
        proof {
            outs = outs.push(out);
            assert forall|i: int| 0 <= i < outs.len() implies {
                &&& mismatch(all[i], left(all, i, cap), #[trigger] outs[i]) is None
                &&& decodes(decode, all, i, cap, manifest, Ok(outs[i]))
            } by {
                if i < n { assert(outs[i] == before[i]); }
            }
        }
        if keep {
            kept = Some(out.kept);
        }
    }
    assert(all.take(all.len() as int) =~= all);
    kept.ok_or(Reason::ManifestMissing)
}

} // verus!
