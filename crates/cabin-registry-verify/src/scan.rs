//! The structure pass: a hand-rolled parser for the strict zip
//! profile (`docs/archive-format.md`), running the size
//! discipline and every container rule without extracting to disk.
//!
//! The container is read into memory once.  [`layout`] finds the files
//! in it; the rules for their names, types and contents are here.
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
mod layout;

use std::collections::{BTreeSet, HashSet};

use flate2::{Decompress, FlushDecompress, Status};

use crate::{Limits, Reason};

/// The archive root entry the consistency pass parses; the one
/// layout invariant `cabin-artifact` extraction relies on.
const ROOT_MANIFEST: &str = "cabin.toml";

/// The ratio cap only engages above a floor of this base plus
/// [`FLOOR_BYTES_PER_ENTRY`] per permitted entry (by default
/// 4 MiB + 10000 x 2 KiB, about 23.5 MiB, far below anything that
/// could distress the runner).  Legitimate sources can compress far past
/// the ratio cap: at the packager's deflate level, 1 MiB of a
/// repeated generated-table line shrinks to about 2.5 KiB, a ratio
/// near 400, so without the floor such a small archive would be
/// rejected.  Zip framing plays no part: headers are stored
/// uncompressed and never counted in the decompressed total.
const RATIO_FLOOR_BASE_BYTES: u64 = 4 * 1024 * 1024;

/// Floor growth per permitted entry (see [`RATIO_FLOOR_BASE_BYTES`]).
/// Nothing per entry is counted against the floor, so this term only
/// scales the floor with the entry cap.
const FLOOR_BYTES_PER_ENTRY: u64 = 2048;

// Unix `st_mode` type field, read from the high 16 bits of the
// external attributes independently of the version-made-by system
// byte (see the archive-format spec's "Entry types").
const S_IFMT: u32 = 0o170_000;
const S_IFREG: u32 = 0o100_000;
/// DOS directory attribute, in the low byte of the external
/// attributes.
const DOS_DIRECTORY: u32 = 0x10;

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

/// The paths of the regular-file entries the scan saw.
pub(crate) type Contents = BTreeSet<String>;

/// Inspect the archive `bytes`.  Every parse failure is a verdict, not
/// an error: a container that will not parse in the strict profile is
/// a hostile or corrupt archive.
pub(crate) fn scan_archive(bytes: &[u8], limits: &Limits) -> ScanOutcome {
    let compressed_size = bytes.len() as u64;
    let floor = RATIO_FLOOR_BASE_BYTES
        .saturating_add((limits.max_entries as u64).saturating_mul(FLOOR_BYTES_PER_ENTRY));
    let cap = limits
        .ratio_cap
        .saturating_mul(compressed_size)
        .max(floor)
        .min(limits.abs_cap_bytes);
    match parse(bytes, cap, limits) {
        Ok((bytes, files)) => ScanOutcome::Manifest { bytes, files },
        Err(reason) => ScanOutcome::Reject(reason),
    }
}

/// Parse the strict-profile container.  `Ok((manifest, files))` on
/// success; `Err(reason)` is a rejection verdict.
fn parse(bytes: &[u8], cap: u64, limits: &Limits) -> Result<(Vec<u8>, Contents), Reason> {
    let entries = layout::entries(bytes, limits.max_entries)?;

    let mut files: Contents = BTreeSet::new();
    let mut folded: HashSet<String> = HashSet::new();
    for entry in &entries {
        // Name rules (raw-byte length cap, UTF-8, portability).
        if entry.name.len() > limits.max_path_len {
            return Err(Reason::PathTooLong);
        }
        let Ok(name) = std::str::from_utf8(entry.name) else {
            return Err(Reason::InvalidPath(None));
        };
        if let Some(reason) = classify_path(name) {
            return Err(reason);
        }
        // Type gate: regular files only.
        if let Some(reason) = entry_type_gate(entry.attributes) {
            return Err(reason);
        }

        if !files.insert(name.to_owned()) {
            return Err(Reason::DuplicatePath);
        }
        if !folded.insert(cabin_core::upstream::collision_fold(name)) {
            return Err(Reason::CaseConflict);
        }
    }

    // A regular file used as another entry's parent directory has no
    // consistent extraction.  Exact-name form is `path_conflict`;
    // case-folded form (`a` vs `A/b`) is `case_conflict`, checked
    // second so the more specific exact form wins.
    // The same pass counts the directories extraction would make,
    // which the entry limit caps too.
    let mut directories: HashSet<&str> = HashSet::new();
    for path in &files {
        let mut boundary = 0;
        while let Some(slash) = path[boundary..].find('/') {
            boundary += slash;
            let prefix = &path[..boundary];
            if !directories.insert(prefix) {
                boundary += 1;
                continue;
            }
            if directories.len() > limits.max_entries {
                return Err(Reason::TooManyEntries);
            }
            if files.contains(prefix) {
                return Err(Reason::PathConflict);
            }
            if folded.contains(&cabin_core::upstream::collision_fold(prefix)) {
                return Err(Reason::CaseConflict);
            }
            boundary += 1;
        }
    }

    // A cheap pre-check on the sum of declared uncompressed sizes,
    // before inflating anything.
    let declared: u64 = entries
        .iter()
        .map(|entry| u64::from(entry.size))
        .fold(0, u64::saturating_add);
    if declared > cap {
        return Err(Reason::DecompressedTooLarge);
    }

    // Decompress each entry against the archive-global budget and
    // verify its sizes and CRC.
    let mut budget = cap;
    let mut manifest: Option<Vec<u8>> = None;
    for entry in &entries {
        // The root manifest is retained: the consistency pass parses
        // it.
        let mut collector = (entry.name == ROOT_MANIFEST.as_bytes()).then(Vec::new);
        let (crc, produced, consumed) =
            decode_entry(entry.method, entry.data, budget, collector.as_mut())?;
        if entry.method == 8
            && (consumed != entry.data.len() as u64 || produced != u64::from(entry.size))
        {
            return Err(Reason::HeaderMismatch("deflate"));
        }
        if crc != entry.crc {
            return Err(Reason::HeaderMismatch("crc"));
        }
        budget -= produced;
        if collector.is_some() {
            manifest = collector;
        }
    }

    // The archive root manifest must be present.
    manifest
        .map(|bytes| (bytes, files))
        .ok_or(Reason::ManifestMissing)
}

/// Read the external attributes' type bits independently of the
/// version-made-by system byte and reject any present non-regular
/// type or the DOS directory attribute.  An absent or zero mode is a
/// regular file; permission bits are ignored.
fn entry_type_gate(external_attrs: u32) -> Option<Reason> {
    let fmt = (external_attrs >> 16) & S_IFMT;
    if (fmt != 0 && fmt != S_IFREG) || external_attrs & DOS_DIRECTORY != 0 {
        return Some(Reason::ForbiddenEntryType);
    }
    None
}

/// Decompress one entry against the archive-global `budget`,
/// returning `(crc, produced, consumed)` where `consumed` is
/// the compressed input the deflate layer read (equal to `produced`
/// for a stored entry).  The manifest's bytes are collected into
/// `collect`.
fn decode_entry(
    method: u16,
    data: &[u8],
    budget: u64,
    collect: Option<&mut Vec<u8>>,
) -> Result<(u32, u64, u64), Reason> {
    match method {
        // Store: the compressed and uncompressed bytes are identical
        // (`layout` admits no other sizes), so the slice itself is the
        // output.  The budget check is unreachable while
        // the declared-sum pre-check bounds the total, but it is what
        // keeps the archive-global cap honest if that pre-check is
        // ever loosened.
        0 => {
            if data.len() as u64 > budget {
                return Err(Reason::DecompressedTooLarge);
            }
            let mut hasher = crc32fast::Hasher::new();
            hasher.update(data);
            if let Some(sink) = collect {
                sink.extend_from_slice(data);
            }
            Ok((hasher.finalize(), data.len() as u64, data.len() as u64))
        }
        // Deflate: `flate2`'s reader maps an input EOF that arrives
        // mid-stream to a silent `Ok(0)`, so reading to EOF does not
        // prove the stream ended - a non-final block followed by EOF
        // could produce exactly the declared bytes and pass.  Hence
        // the raw inflater in `inflate`.
        8 => inflate(data, budget, collect),
        _ => unreachable!("`layout` admits no method but store and deflate"),
    }
}

/// Inflate a raw-deflate span, requiring it to reach `Status::StreamEnd`
/// rather than merely exhaust its input. Returns `(crc, produced,
/// consumed)`; the caller checks those against the declared sizes.
/// Output is metered against the archive-global `budget`, and any
/// stall short of the stream end is a rejection, so a truncated or
/// non-terminated stream cannot pass by producing the declared byte
/// count.
fn inflate(
    data: &[u8],
    budget: u64,
    mut collect: Option<&mut Vec<u8>>,
) -> Result<(u32, u64, u64), Reason> {
    let mut dec = Decompress::new(false);
    let mut hasher = crc32fast::Hasher::new();
    let mut out = [0u8; 16 * 1024];
    let mut produced = 0u64;
    loop {
        let (in_before, out_before) = (dec.total_in(), dec.total_out());
        let input = &data[usize::try_from(in_before).map_err(|_| Reason::ArchiveInvalid)?..];
        let status = dec
            .decompress(input, &mut out, FlushDecompress::None)
            .map_err(|_| Reason::HeaderMismatch("deflate"))?;
        let written = usize::try_from(dec.total_out() - out_before).expect("output fits usize");
        if written > 0 {
            produced += written as u64;
            if produced > budget {
                return Err(Reason::DecompressedTooLarge);
            }
            hasher.update(&out[..written]);
            if let Some(sink) = collect.as_deref_mut() {
                sink.extend_from_slice(&out[..written]);
            }
        }
        if status == Status::StreamEnd {
            return Ok((hasher.finalize(), produced, dec.total_in()));
        }
        // No forward progress and the stream has not ended: the input is
        // exhausted mid-stream (truncation) or wedged on garbage.
        if dec.total_in() == in_before && written == 0 {
            return Err(Reason::HeaderMismatch("deflate"));
        }
    }
}

/// Classify an entry name against the safe-relative-path rules and
/// the shared portability set.  `cabin package` emits forward-slash
/// relative paths with `Normal` components only, so anything else is
/// rejected: absolute paths (POSIX or Windows-drive form), `..`
/// traversal, structural hazards (`\`, empty or `.` components, a
/// trailing directory marker), and - via the shared `cabin-fs`
/// predicate that pack time enforces too - the Windows-hostile
/// component shapes, whose violated rule becomes the parenthesized
/// detail.
fn classify_path(path: &str) -> Option<Reason> {
    if path.is_empty() {
        return Some(Reason::InvalidPath(None));
    }
    if path.starts_with('/') {
        return Some(Reason::AbsolutePath);
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Some(Reason::AbsolutePath);
    }
    if path.contains('\\') {
        return Some(Reason::InvalidPath(None));
    }
    for component in path.split('/') {
        match component {
            ".." => return Some(Reason::PathTraversal),
            // Covers empty (`a//b`), a `.` component, and the empty
            // last component a trailing `/` directory marker leaves.
            "" | "." => return Some(Reason::InvalidPath(None)),
            _ => {}
        }
    }
    cabin_fs::path::relative_path_portability(path)
        .map(|violation| Reason::InvalidPath(Some(violation.detail())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stored_slice_over_the_budget_is_rejected() {
        let err = decode_entry(0, b"hello", 4, None).unwrap_err();
        assert_eq!(err, Reason::DecompressedTooLarge);
    }

    #[test]
    fn a_stored_slice_exactly_filling_the_budget_is_accepted() {
        let (_, produced, consumed) =
            decode_entry(0, b"hello", 5, None).expect("exactly at the budget");
        assert_eq!((produced, consumed), (5, 5));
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
        let err = decode_entry(8, &compressed, 1024, None).unwrap_err();
        assert_eq!(err, Reason::DecompressedTooLarge);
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
    fn entry_type_gate_accepts_regular_and_absent_modes() {
        assert_eq!(entry_type_gate(0), None);
        assert_eq!(entry_type_gate((S_IFREG | 0o644) << 16), None);
    }

    #[test]
    fn entry_type_gate_rejects_non_regular_types_and_the_dos_dir_attr() {
        // S_IFLNK in the high bits, and the DOS directory attribute
        // in the low byte, are both forbidden.
        assert_eq!(
            entry_type_gate(0o120_777 << 16),
            Some(Reason::ForbiddenEntryType)
        );
        assert_eq!(
            entry_type_gate(DOS_DIRECTORY),
            Some(Reason::ForbiddenEntryType)
        );
    }
}
