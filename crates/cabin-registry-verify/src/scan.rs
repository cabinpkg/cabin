//! The structure pass: a hand-rolled parser for the strict zip
//! profile (`docs/archive-format.md`), running the size
//! discipline and every container rule without extracting to disk.
//!
//! The container is read into memory once.  [`layout`] finds the files
//! in it, [`names`] has the rules for their names and types, and
//! [`contents`] those for what is in them.
//! A general library is deliberately not used: its conveniences -
//! last-wins deduplication, transparent zip64, hidden local/central
//! mismatch - are exactly the hostile shapes this profile forbids.
//!
//! Every entry is metered against a single archive-global budget -
//! the deflate path inside [`inflate`], the store path against the
//! slice itself - so the bomb caps hold regardless of
//! what the deflate layer does; the retained state is the
//! `cabin.toml` bytes and each entry's path, all bounded by the caps.
//! Following the verifier's enforce/client-only split
//! (see the archive-format spec's "Determinism"), only what changes
//! what an extractor materializes or how the container parses is
//! enforced here - producer cosmetics (timestamps, permission bits,
//! entry order) are pinned by the client and its own tests, not by
//! this pass.

#[vstd::prelude::verus_verify]
mod budget;
#[cfg(verus_only)]
mod client;
#[vstd::prelude::verus_verify]
mod contents;
#[vstd::prelude::verus_verify]
mod layout;
#[vstd::prelude::verus_verify]
mod names;

use flate2::{Decompress, FlushDecompress, Status};
#[cfg(verus_only)]
use vstd::laws_cmp::obeys_cmp;
use vstd::prelude::*;

use contents::Decoded;
#[cfg(verus_only)]
use contents::filled;
use layout::Entry;
#[cfg(verus_only)]
use layout::{File, archive, known, unread};
pub(crate) use names::Contents;
#[cfg(verus_only)]
use names::{Names, folds_to, named_as, parted, reads};

use crate::{Limits, Reason};

/// What the structure pass concluded.
pub(crate) enum ScanOutcome {
    /// Structure is sound; the embedded manifest bytes plus the
    /// entry paths (so the consistency pass can
    /// check the manifest's declared sources are present and the
    /// upstream pass can hold a recipe to its own files).
    Manifest {
        bytes: Vec<u8>,
        files: Contents,
    },
    Reject(Reason),
}

/// Inspect the archive `bytes`.  Every parse failure is a verdict, not
/// an error: a container that will not parse in the strict profile is
/// a hostile or corrupt archive.  What `parse` is given depends on its
/// arguments alone, as `steady` asks.
pub(crate) fn scan_archive(bytes: &[u8], limits: &Limits) -> ScanOutcome {
    let text = |name: &[u8]| std::str::from_utf8(name).ok().map(str::to_owned);
    match parse(
        bytes,
        limits,
        text,
        cabin_core::upstream::collision_fold,
        decode_entry,
    ) {
        Ok((bytes, files)) => ScanOutcome::Manifest { bytes, files },
        Err(reason) => ScanOutcome::Reject(reason),
    }
}

verus! {

/// Each of these functions has one answer to a question.  The contracts know
/// an answer only by what its function promises, so a promise that fits two
/// answers would let them describe a scan that never ran.
#[verifier::prophetic]
spec fn steady<Text, Fold, Decode>(text: Text, fold: Fold, decode: Decode) -> bool
    where
        Text: Fn(&[u8]) -> Option<String>,
        Fold: Fn(&str) -> String,
        Decode: Fn(&Entry<'_>, u64, bool) -> Result<Decoded, Reason>,
{
    &&& forall|bytes: Seq<u8>, a: Option<Seq<char>>, b: Option<Seq<char>>|
        #[trigger] reads(text, bytes, a) && #[trigger] reads(text, bytes, b) ==> a == b
    &&& forall|name: Seq<char>, a: Seq<char>, b: Seq<char>|
        #[trigger] folds_to(fold, name, a) && #[trigger] folds_to(fold, name, b) ==> a == b
    &&& contents::steady(decode)
}

/// No part finds a fault in `files`, whose names are `names`.  `found` has
/// the content of the root manifest, and the names.
#[verifier::prophetic]
spec fn passes<Text, Fold, Decode>(
    files: Seq<File>, compressed: nat, limits: Limits, text: Text, fold: Fold, decode: Decode, names: Names, found: (Vec<u8>, Contents),
) -> bool
    where
        Text: Fn(&[u8]) -> Option<String>,
        Fold: Fn(&str) -> String,
        Decode: Fn(&Entry<'_>, u64, bool) -> Result<Decoded, Reason>,
{
    &&& named_as(files, limits.max_path_len, text, fold, Ok(names))
    &&& parted(names, limits.max_entries, fold, Ok(()))
    &&& filled(files, budget::cap(compressed, limits) as u64, names.manifest, decode, Ok(found.0))
    &&& found.1 == names.files
}

/// `result` is what a scan of `bytes` comes to.  Its parts run in this
/// order, and the first one that finds a fault decides.
#[verifier::prophetic]
spec fn scanned<Text, Fold, Decode>(
    bytes: Seq<u8>, limits: Limits, text: Text, fold: Fold, decode: Decode, result: Result<(Vec<u8>, Contents), Reason>,
) -> bool
    where
        Text: Fn(&[u8]) -> Option<String>,
        Fold: Fn(&str) -> String,
        Decode: Fn(&Entry<'_>, u64, bool) -> Result<Decoded, Reason>,
{
    ||| result matches Err(reason) && unread(bytes, limits.max_entries as int, reason)
        && forall|files: Seq<File>| #[trigger] archive(bytes, files) ==> files.len() > limits.max_entries
    ||| exists|files: Seq<File>| #[trigger] archive(bytes, files) && files.len() <= limits.max_entries && {
        let (longest, most, cap) = (limits.max_path_len, limits.max_entries, budget::cap(bytes.len(), limits) as u64);
        match result {
            Ok(found) => exists|names: Names| #[trigger] passes(files, bytes.len(), limits, text, fold, decode, names, found),
            Err(reason) => {
                ||| named_as(files, longest, text, fold, Err(reason))
                ||| exists|names: Names| #[trigger] named_as(files, longest, text, fold, Ok(names)) && {
                    ||| parted(names, most, fold, Err(reason))
                    ||| parted(names, most, fold, Ok(())) && filled(files, cap, names.manifest, decode, Err(reason))
                }
            },
        }
    }
}

/// Parse the strict-profile container.  `Ok((manifest, files))` on
/// success; `Err(reason)` is a rejection verdict.
fn parse<Text, Fold, Decode>(bytes: &[u8], limits: &Limits, text: Text, fold: Fold, decode: Decode)
    -> (result: Result<(Vec<u8>, Contents), Reason>)
    where
        Text: Fn(&[u8]) -> Option<String>,
        Fold: Fn(&str) -> String + Copy,
        Decode: Fn(&Entry<'_>, u64, bool) -> Result<Decoded, Reason>,
    requires
        obeys_cmp::<String>(),
        steady(text, fold, decode),
        forall|name: &[u8]| text.requires((name,)),
        forall|name: &str| fold.requires((name,)),
        forall|entry: &Entry<'_>, budget: u64, keep: bool| known(entry.method) ==> decode.requires((entry, budget, keep)),
    ensures
        scanned(bytes@, *limits, text, fold, decode, result),
{
    hide(archive);
    hide(unread);
    hide(named_as);
    hide(parted);
    hide(filled);
    let cap = budget::decompressed_cap(bytes.len(), limits);
    let entries = layout::entries(bytes, limits.max_entries)?;
    let names = names::named(&entries, limits.max_path_len, text, fold)?;
    names::parents(&names, limits.max_entries, fold)?;
    let manifest = contents::checked(&entries, cap, names.manifest, decode)?;
    let ghost (all, sound) = (layout::files(entries@), names);
    let result = Ok((manifest, names.files));
    assert(archive(bytes@, all) && all.len() <= limits.max_entries);
    assert(passes(all, bytes@.len(), *limits, text, fold, decode, sound, result->Ok_0));
    assert(scanned(bytes@, *limits, text, fold, decode, result));
    result
}

} // verus!

/// Decompress one entry against the archive-global `budget`.
fn decode_entry(entry: &Entry<'_>, budget: u64, keep: bool) -> Result<Decoded, Reason> {
    match entry.method {
        // Store: the compressed and uncompressed bytes are identical
        // (`layout` admits no other sizes), so the slice itself is the
        // output.
        0 => {
            let len = entry.data.len() as u64;
            Ok(Decoded {
                crc: crc32fast::hash(entry.data),
                produced: len,
                consumed: len,
                kept: if keep {
                    entry.data.to_vec()
                } else {
                    Vec::new()
                },
            })
        }
        // Deflate: `flate2`'s reader maps an input EOF that arrives
        // mid-stream to a silent `Ok(0)`, so reading to EOF does not
        // prove the stream ended - a non-final block followed by EOF
        // could produce exactly the declared bytes and pass.  Hence
        // the raw inflater in `inflate`.
        8 => inflate(entry.data, budget, keep),
        _ => unreachable!("`layout` admits no method but store and deflate"),
    }
}

/// Inflate a raw-deflate span, requiring it to reach `Status::StreamEnd`
/// rather than merely exhaust its input.  The caller checks what comes out
/// against the declared sizes.
/// Output is metered against the archive-global `budget`, and any
/// stall short of the stream end is a rejection, so a truncated or
/// non-terminated stream cannot pass by producing the declared byte
/// count.
fn inflate(data: &[u8], budget: u64, keep: bool) -> Result<Decoded, Reason> {
    let mut dec = Decompress::new(false);
    let mut hasher = crc32fast::Hasher::new();
    let mut out = [0u8; 16 * 1024];
    let mut produced = 0u64;
    let mut kept = Vec::new();
    loop {
        let (in_before, out_before) = (dec.total_in(), dec.total_out());
        let input = &data[usize::try_from(in_before).map_err(|_| Reason::ArchiveInvalid)?..];
        let status = dec
            .decompress(input, &mut out, FlushDecompress::None)
            .map_err(|_| Reason::HeaderMismatch("deflate"))?;
        let written = usize::try_from(dec.total_out() - out_before).expect("output fits usize");
        if written > 0 {
            produced = contents::metered(produced, written, budget)?;
            hasher.update(&out[..written]);
            if keep {
                kept.extend_from_slice(&out[..written]);
            }
        }
        if status == Status::StreamEnd {
            return Ok(Decoded {
                crc: hasher.finalize(),
                produced,
                consumed: dec.total_in(),
                kept,
            });
        }
        // No forward progress and the stream has not ended: the input is
        // exhausted mid-stream (truncation) or wedged on garbage.
        if dec.total_in() == in_before && written == 0 {
            return Err(Reason::HeaderMismatch("deflate"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use names::{classify_path, is_regular};

    fn entry(method: u16, data: &[u8], size: u32) -> Entry<'_> {
        Entry {
            name: b"cabin.toml",
            method,
            crc: crc32fast::hash(b"hello"),
            size,
            attributes: 0,
            data,
        }
    }

    #[test]
    fn an_overflowing_ratio_is_clamped_to_the_absolute_limit() {
        let limits = Limits {
            ratio_cap: 1 << 63,
            abs_cap_bytes: u64::MAX - 1,
            ..Limits::default()
        };
        assert_eq!(budget::decompressed_cap(2, &limits), u64::MAX - 1);
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn an_overflowing_floor_is_clamped_to_the_absolute_limit() {
        for max_entries in [usize::MAX / 2048, usize::MAX / 2048 + 1] {
            let limits = Limits {
                max_entries,
                abs_cap_bytes: u64::MAX - 1,
                ..Limits::default()
            };
            assert_eq!(budget::decompressed_cap(1, &limits), u64::MAX - 1);
        }
    }

    #[test]
    fn a_stored_slice_over_the_budget_is_rejected() {
        // Understated, or the sum of the sizes would refuse it before.
        let entries = [entry(0, b"hello", 4)];
        let err = contents::checked(&entries, 4, Some(0), decode_entry).unwrap_err();
        assert_eq!(err, Reason::DecompressedTooLarge);
    }

    #[test]
    fn a_stored_slice_exactly_filling_the_budget_is_accepted() {
        let entries = [entry(0, b"hello", 5)];
        let kept = contents::checked(&entries, 5, Some(0), decode_entry);
        assert_eq!(kept.expect("exactly at the budget"), b"hello");
    }

    #[test]
    fn deflate_output_beyond_the_budget_is_rejected_mid_stream() {
        use flate2::{Compress, Compression, FlushCompress};
        let payload = vec![0u8; 64 * 1024];
        let mut compressor = Compress::new(Compression::default(), false);
        let mut compressed = Vec::with_capacity(payload.len());
        compressor
            .compress_vec(&payload, &mut compressed, FlushCompress::Finish)
            .expect("compress the fixture payload");
        let err = decode_entry(&entry(8, &compressed, 0), 1024, false);
        assert_eq!(err.err(), Some(Reason::DecompressedTooLarge));
    }

    #[test]
    fn classify_path_accepts_the_shapes_cabin_package_emits() {
        for path in ["cabin.toml", "src/main.cc", "include/a/b.h", "a b/c"] {
            assert_eq!(classify_path(path), None, "path: {path:?}");
        }
    }

    #[test]
    fn classify_path_rejects_structural_shapes() {
        for (path, reason) in [
            ("", Reason::InvalidPath(None)),
            ("/etc/passwd", Reason::AbsolutePath),
            ("c:/evil", Reason::AbsolutePath),
            ("C:\\evil", Reason::AbsolutePath),
            ("..", Reason::PathTraversal),
            ("../escape", Reason::PathTraversal),
            ("src/../../escape", Reason::PathTraversal),
            ("a\\b", Reason::InvalidPath(None)),
            ("a//b", Reason::InvalidPath(None)),
            ("./a", Reason::InvalidPath(None)),
            ("a/./b", Reason::InvalidPath(None)),
            ("src/", Reason::InvalidPath(None)),
        ] {
            assert_eq!(classify_path(path), Some(reason), "path: {path:?}");
        }
    }

    #[test]
    fn classify_path_reports_portability_violations_with_a_detail() {
        for (path, detail) in [
            ("src/a:b.h", "colon"),
            ("CON", "windows device name"),
            ("file.", "trailing dot"),
            ("file ", "trailing space"),
            ("a\u{7}b", "control character"),
        ] {
            assert_eq!(
                classify_path(path),
                Some(Reason::InvalidPath(Some(detail))),
                "path: {path:?}"
            );
        }
    }

    #[test]
    fn the_type_gate_accepts_regular_and_absent_modes() {
        assert!(is_regular(0));
        assert!(is_regular(0o100_644 << 16));
    }

    #[test]
    fn the_type_gate_rejects_non_regular_types_and_the_dos_dir_attr() {
        // S_IFLNK in the high bits, and the DOS directory attribute
        // in the low byte, are both forbidden.
        assert!(!is_regular(0o120_777 << 16));
        assert!(!is_regular(0x10));
    }
}
