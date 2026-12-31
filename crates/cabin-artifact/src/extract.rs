use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek as _};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use cabin_core::PackageName;
use cabin_fs::path::is_safe_relative_path;
use cabin_package::archive::{MAX_ENTRIES, MAX_PATH_BYTES};
use vstd::prelude::*;

use crate::error::ArtifactError;

#[verus_verify]
mod end_record;
use end_record::{EndRecordError, end_record};

/// Maximum decompressed bytes Cabin will write for a single archive
/// entry.  Single source files larger than 256 MiB do not occur in
/// any C/C++ package this tool is expected to ingest; the cap
/// refuses an entry whose tiny compressed payload expands to a huge
/// size (a "decompression bomb").
const MAX_ENTRY_BYTES: u64 = 256 * 1024 * 1024;

// POSIX `st_mode` file-type bits (see `<sys/stat.h>`), used to
// classify zip entries whose type travels in the Unix mode field.
const S_IFMT: u32 = 0o170_000; // type field mask
const S_IFLNK: u32 = 0o120_000; // symbolic link
const S_IFREG: u32 = 0o100_000; // regular file
const S_IFDIR: u32 = 0o040_000; // directory

/// Maximum aggregate decompressed bytes Cabin will write across
/// every entry in one archive.  Even with the per-entry cap, an
/// attacker could ship thousands of max-size entries to fill the
/// user's disk; the aggregate cap bounds total damage to ~1 GiB.
const MAX_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;

/// Maximum bytes the zip parser may read to locate and parse a
/// central directory.  It builds a value per extra field, so it holds
/// many times those bytes in memory.  A record at the path cap with
/// its usual extra fields is under 512 bytes, about 5 MiB over the
/// whole entry cap.
const MAX_ZIP_DIRECTORY_BYTES: u64 = 10 * 1024 * 1024;

/// Maximum decompressed bytes the whole gzip stream may produce per
/// compressed byte (see [`ExtractLimits::stream_cap`]).  Source
/// archives gzip at single-digit ratios; 32x leaves wide margin for
/// unusually compressible trees while still refusing a small
/// download that inflates toward the absolute cap.  Deliberately
/// looser than the hosted-registry verifier's 10x: the client cap
/// must never reject an archive the verifier accepted.
const MAX_DECOMPRESSION_RATIO: u64 = 32;

/// The ratio cap only engages above this floor, because small
/// legitimate archives can exceed it.  In either format, sources can
/// compress far past the ratio: deflate at level 6 shrinks 1 MiB of a
/// repeated generated-table line to about 2.5 KiB, a ratio near 400.
/// A tar.gz also counts its framing (headers, padding, the EOF
/// marker) in the decompressed stream, and that framing is mostly
/// zeros, so a small tar.gz of tiny files can exceed the ratio on
/// framing alone; zip framing is stored uncompressed and only adds to
/// the compressed size.  The floor keeps such archives clear of the
/// ratio cap while still bounding what a small hostile download can
/// write.  Covers the verifier's floor (4 MiB + 2 KiB per permitted
/// entry, about 23.5 MiB by default) with room to spare.
const RATIO_FLOOR_BYTES: u64 = 64 * 1024 * 1024;

/// Decompressed bytes of tar framing and metadata allowed per
/// permitted entry.  Worst case for a *legitimate* entry is 2047
/// bytes: a GNU long-name record (512-byte header plus one 512-byte
/// padded payload block, which is what a path up to
/// [`MAX_PATH_BYTES`] needs, since the plain header's name field
/// holds only 100) followed by the entry's own 512-byte header and
/// up to 511 bytes of content padding.  A 2 KiB allowance would
/// therefore clear the worst honest archive by under 10 KiB across
/// the whole entry cap; doubling it buys real headroom while
/// keeping the metadata budget - and so the peak allocation - small.
/// `the_worst_legitimate_framing_still_fits_the_metadata_budget`
/// pins this.
#[verus_verify]
const FRAMING_BYTES_PER_ENTRY: u64 = 4096;

/// The extraction caps.  `Default` is the production values above,
/// with the package format's own entry-count and path-length limits
/// ([`cabin_package::archive`]); tests inject smaller ones to exercise
/// each cap cheaply.
#[derive(Debug, Clone, Copy)]
#[verus_verify]
struct ExtractLimits {
    max_entry_bytes: u64,
    max_total_bytes: u64,
    max_entries: usize,
    max_path_bytes: usize,
    max_zip_directory_bytes: u64,
    ratio: u64,
    ratio_floor_bytes: u64,
}

impl Default for ExtractLimits {
    fn default() -> Self {
        ExtractLimits {
            max_entry_bytes: MAX_ENTRY_BYTES,
            max_total_bytes: MAX_TOTAL_BYTES,
            max_entries: MAX_ENTRIES,
            max_path_bytes: MAX_PATH_BYTES,
            max_zip_directory_bytes: MAX_ZIP_DIRECTORY_BYTES,
            ratio: MAX_DECOMPRESSION_RATIO,
            ratio_floor_bytes: RATIO_FLOOR_BYTES,
        }
    }
}

#[verus_verify]
impl ExtractLimits {
    /// Decompressed bytes of tar framing and metadata records the
    /// whole archive may spend: [`FRAMING_BYTES_PER_ENTRY`] for each
    /// permitted entry.
    ///
    /// This is the memory bound.  The tar reader buffers a GNU
    /// long-name or PAX record fully in memory before the entry it
    /// decorates - and therefore before any entry-type or path check
    /// can reject it - so without a metadata-specific budget a
    /// hostile record could grow a `Vec` all the way to the
    /// whole-stream cap.  Charging framing separately keeps the peak
    /// allocation at this budget instead.
    #[verus_spec(cap => ensures cap as int == vstd::math::min(
        self.max_entries * FRAMING_BYTES_PER_ENTRY,
        u64::MAX as int,
    ))]
    fn metadata_cap(&self) -> u64 {
        (self.max_entries as u64).saturating_mul(FRAMING_BYTES_PER_ENTRY)
    }

    /// Decompressed-stream cap for an archive of `compressed_size`
    /// bytes: `min(max(ratio x compressed, floor), absolute)`, where
    /// the absolute ceiling is `max_total_bytes` plus the framing
    /// allowance.  The allowance keeps the cap layers separable: an
    /// archive whose *contents* run over still gets the per-entry or
    /// aggregate error naming the entry, and the stream cap fires
    /// only for ratio violations.
    #[verus_spec(cap => ensures cap as int == vstd::math::min(
        vstd::math::max(self.ratio * compressed_size, self.ratio_floor_bytes as int),
        vstd::math::min(
            self.max_total_bytes + self.max_entries * FRAMING_BYTES_PER_ENTRY,
            u64::MAX as int,
        ),
    ))]
    fn stream_cap(&self, compressed_size: u64) -> u64 {
        self.ratio
            .saturating_mul(compressed_size)
            .max(self.ratio_floor_bytes)
            .min(self.max_total_bytes.saturating_add(self.metadata_cap()))
    }
}

/// Which budget a [`CappedReader`] ran out of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CapExceeded {
    Stream,
    Metadata,
}

/// Two budgets the decompressed byte stream is drawn against, shared
/// between the reader (buried inside `tar::Archive`) and the
/// extraction loop that knows which phase the reader is in.
///
/// Every decompressed byte is charged to `stream_remaining`.  Bytes
/// read while `in_body` is false - tar headers, padding, and the
/// metadata records the tar reader buffers - are additionally
/// charged to `metadata_remaining`.  The extraction loop marks the
/// body phase only while it is copying a regular file's contents to
/// disk, which is the one place tar bytes flow straight through
/// instead of into memory.
#[derive(Debug)]
struct StreamBudget {
    stream_remaining: Cell<u64>,
    metadata_remaining: Cell<u64>,
    in_body: Cell<bool>,
    exceeded: Cell<Option<CapExceeded>>,
}

impl StreamBudget {
    fn new(stream_cap: u64, metadata_cap: u64) -> Rc<Self> {
        Rc::new(StreamBudget {
            stream_remaining: Cell::new(stream_cap),
            metadata_remaining: Cell::new(metadata_cap),
            in_body: Cell::new(false),
            exceeded: Cell::new(None),
        })
    }

    /// Run `body`, charging the bytes it reads to the stream budget
    /// only.  Restores the metadata phase afterwards, including on
    /// the error path.
    fn in_body<T>(&self, body: impl FnOnce() -> T) -> T {
        self.in_body.set(true);
        let out = body();
        self.in_body.set(false);
        out
    }
}

/// A reader that refuses to produce more bytes than its
/// [`StreamBudget`] allows.  Unlike [`io::Take`], crossing a budget
/// is an error (recorded on the budget so the caller can tell a bomb
/// from a corrupt stream), not a silent EOF - a truncated tar must
/// never pass as a complete one.
struct CappedReader<R> {
    inner: R,
    budget: Rc<StreamBudget>,
}

impl<R: Read> Read for CappedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let in_body = self.budget.in_body.get();
        let stream = self.budget.stream_remaining.get();
        let metadata = self.budget.metadata_remaining.get();
        let allowance = if in_body {
            stream
        } else {
            stream.min(metadata)
        };
        if allowance == 0 {
            // At a cap: only a clean EOF may follow.  Probe one byte
            // to tell the two apart.
            let mut probe = [0u8; 1];
            if self.inner.read(&mut probe)? == 0 {
                return Ok(0);
            }
            let kind = if in_body || stream == 0 {
                CapExceeded::Stream
            } else {
                CapExceeded::Metadata
            };
            self.budget.exceeded.set(Some(kind));
            return Err(io::Error::other("decompressed size cap exceeded"));
        }
        let allowed = usize::try_from(allowance.min(buf.len() as u64)).unwrap_or(buf.len());
        let read = self.inner.read(&mut buf[..allowed])?;
        self.budget.stream_remaining.set(stream - read as u64);
        if !in_body {
            self.budget.metadata_remaining.set(metadata - read as u64);
        }
        Ok(read)
    }
}

/// The archive as the zip parser reads it: at most `remaining` bytes,
/// which the extractor lifts once the central directory is parsed.
struct DirectoryReader {
    inner: File,
    remaining: Rc<Cell<u64>>,
    exceeded: Rc<Cell<bool>>,
}

impl Read for DirectoryReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.remaining.get();
        if remaining == 0 && !buf.is_empty() {
            self.exceeded.set(true);
            return Err(io::Error::other("zip central directory cap exceeded"));
        }
        let allowed = usize::try_from(remaining.min(buf.len() as u64)).unwrap_or(buf.len());
        let read = self.inner.read(&mut buf[..allowed])?;
        self.remaining.set(remaining - read as u64);
        Ok(read)
    }
}

impl io::Seek for DirectoryReader {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

/// Options accepted by [`safe_extract_tar_gz`] and
/// [`safe_extract_zip`].
///
/// `Default` strips no prefix and rejects symlink entries.
#[derive(Debug, Clone, Copy, Default)]
pub struct SafeExtractOptions<'a> {
    /// If `Some`, every archive entry must start with this single
    /// directory component; the component is stripped before the
    /// path is joined into `dest`.  The post-strip path is then
    /// re-checked by the same path-safety rules as a top-level
    /// entry, so a malicious archive that ships
    /// `<prefix>/../escape` is rejected after the strip.
    ///
    /// An entry that does not begin with `strip_prefix`, or an
    /// archive with no entry that does, produces
    /// [`ArtifactError::MissingStripPrefix`].
    pub strip_prefix: Option<&'a str>,
    /// If `true`, symlink entries are silently skipped instead of
    /// failing the extraction.  Nothing is ever materialized on
    /// disk for a skipped entry, so the traversal-safety posture
    /// is unchanged; the option only decides between "refuse the
    /// whole archive" (default, right for Cabin-produced package
    /// archives, which never contain symlinks) and "extract
    /// everything else" (used for foundation-port upstream
    /// archives, where a stray convenience symlink like uthash's
    /// `include -> src` is common and never referenced by the
    /// overlay).  Every other special entry type (hard links,
    /// devices, fifos, ...) is still rejected.
    pub skip_symlinks: bool,
    /// If `true`, an entry is skipped when its path, or a directory
    /// above it, differs from an earlier entry's only in letter case
    /// or Unicode normalization: the first spelling is the one
    /// extracted.  A filesystem that ignores case writes such an entry
    /// over the earlier one, and one that respects case writes it
    /// beside it, so the default extracts a different tree on each.
    /// Used for upstream archives, whose tree a registry verifies on
    /// one host and users rebuild on others.
    ///
    /// Paths are compared under [`cabin_core::upstream::collision_fold`].
    /// A filesystem that equates more than that fold does still
    /// overwrites where another keeps both.
    pub skip_case_collisions: bool,
    /// If `true`, an entry at or below a Git directory or precompiled
    /// header name ([`cabin_fs::path`]) is left out instead of failing
    /// the extraction.  Used for upstream archives, which may hold a
    /// submodule's `.git` file or a stray build product.
    pub skip_excluded_names: bool,
}

/// Safely extract a `.zip` archive into `dest`, with caller-
/// supplied options.
///
/// The same fail-closed rules as [`safe_extract_tar_gz`] apply:
/// unsafe entry paths are rejected before and after the optional
/// prefix strip (including over-long paths and duplicate
/// destinations), only regular files and directories are accepted
/// (a zip entry whose recorded Unix mode is a symlink - or any
/// other non-file, non-directory type - is refused), and the same
/// per-entry / aggregate / entry-count decompression-bomb caps are
/// enforced against the *actual* decompressed bytes, not the sizes
/// the zip headers claim.  The aggregate cap is additionally scaled
/// down to the same compressed-size-derived value the tar side uses,
/// so a small hostile zip cannot write toward the absolute ceiling
/// either.
///
/// There is no separate whole-stream cap: zip decompresses per
/// entry, so those per-entry caps already bound every decompressed
/// byte.  No two entries may share file data, which bounds the
/// compressed input read by the archive's size, and the bytes read to
/// parse the central directory have their own cap.
///
/// # Errors
/// Mirrors [`safe_extract_tar_gz`]: [`ArtifactError::Io`] when
/// `archive` cannot be opened, [`ArtifactError::Extract`] when the
/// zip structure cannot be read, and the same
/// `UnsafeArchiveEntry` / `ArchiveEntryPathTooLong` /
/// `DuplicateArchiveEntry` / `ConflictingArchiveEntry` /
/// `UnsupportedArchiveEntry` / `ArchiveEntryTruncated` /
/// `ArchiveEntryTooLarge` / `ArchiveTooLarge` /
/// `ArchiveTooManyEntries` / `MissingStripPrefix` rejections;
/// additionally [`ArtifactError::ArchiveFileTooLarge`] when the
/// archive file itself exceeds the aggregate cap,
/// [`ArtifactError::ArchiveDirectoryTooLarge`] when the central
/// directory is over its cap, [`ArtifactError::ArchiveZip64`] for a
/// ZIP64 end record,
/// [`ArtifactError::ArchiveDuplicateNames`] when two central-directory
/// records share a name, and
/// [`ArtifactError::ArchiveOverlappingEntries`] when two share file
/// data.
pub fn safe_extract_zip(
    archive: &Path,
    dest: &Path,
    options: SafeExtractOptions<'_>,
) -> Result<(), ArtifactError> {
    safe_extract_zip_with_limits(archive, dest, ExtractLimits::default(), options)
}

fn safe_extract_zip_with_limits(
    archive: &Path,
    dest: &Path,
    limits: ExtractLimits,
    options: SafeExtractOptions<'_>,
) -> Result<(), ArtifactError> {
    let mut f = File::open(archive).map_err(|source| ArtifactError::Io {
        path: archive.to_path_buf(),
        source,
    })?;
    let compressed_size = f
        .metadata()
        .map_err(|source| ArtifactError::Io {
            path: archive.to_path_buf(),
            source,
        })?
        .len();
    let max_total_bytes = limits
        .stream_cap(compressed_size)
        .min(limits.max_total_bytes);
    // Cap the archive file itself: it is already downloaded and its
    // SHA-256 verified, so the aggregate ceiling is a generous bound.
    // It does not bound the parser's memory; `DirectoryReader` does.
    if compressed_size > limits.max_total_bytes {
        return Err(ArtifactError::ArchiveFileTooLarge {
            size: compressed_size,
            limit: limits.max_total_bytes,
        });
    }
    check_zip_end_record(&mut f, archive, limits.max_entries)?;
    f.seek(io::SeekFrom::Start(0))
        .map_err(|source| ArtifactError::Io {
            path: archive.to_path_buf(),
            source,
        })?;
    let extract_err = |source: zip::result::ZipError| ArtifactError::Extract {
        path: archive.to_path_buf(),
        detail: source.to_string(),
    };
    let remaining = Rc::new(Cell::new(limits.max_zip_directory_bytes));
    let exceeded = Rc::new(Cell::new(false));
    let parsed = zip::ZipArchive::new(DirectoryReader {
        inner: f,
        remaining: Rc::clone(&remaining),
        exceeded: Rc::clone(&exceeded),
    });
    // Checked even when parsing succeeded: the parser may step past a
    // failed read and settle on another reading of the archive.
    if exceeded.get() {
        return Err(ArtifactError::ArchiveDirectoryTooLarge {
            limit: limits.max_zip_directory_bytes,
        });
    }
    let mut zip = parsed.map_err(extract_err)?;
    remaining.set(u64::MAX);

    // Authoritative re-check on the parsed directory.
    if zip.len() > limits.max_entries {
        return Err(ArtifactError::ArchiveTooManyEntries {
            limit: limits.max_entries,
        });
    }

    // The `zip` crate keys entries by raw name, collapsing duplicate
    // records "last wins" before `TargetTree` below could see them - the
    // zip alias that lets one set of bytes be inspected while another is
    // extracted.  Published registry package archives extract here.
    if zip.has_duplicate_names() {
        return Err(ArtifactError::ArchiveDuplicateNames);
    }
    // Every entry inflates its own range of the file, so records that
    // share one repeat its work without crossing a byte cap.  Sorts
    // the ranges, after the entry cap above.
    if zip.has_overlapping_files().map_err(extract_err)? {
        return Err(ArtifactError::ArchiveOverlappingEntries);
    }
    let mut total_bytes: u64 = 0;
    let mut saw_prefix = false;
    let mut tree = TargetTree::default();

    for index in 0..zip.len() {
        let entry = zip.by_index(index).map_err(extract_err)?;
        let display = entry.name().map_err(extract_err)?.into_owned();
        write_zip_entry(
            entry,
            display,
            dest,
            limits,
            max_total_bytes,
            options,
            &mut tree,
            &mut saw_prefix,
            &mut total_bytes,
        )?;
    }
    if let Some(prefix) = options.strip_prefix
        && !saw_prefix
    {
        return Err(ArtifactError::MissingStripPrefix {
            strip_prefix: prefix.to_owned(),
        });
    }
    Ok(())
}

/// Validate and materialize one zip entry.  Mirrors the tar per-entry
/// path: entry-type gate, path safety, target-tree conflict check,
/// byte caps, and the header-size truncation check.
#[allow(clippy::too_many_arguments)]
fn write_zip_entry<R: Read>(
    mut entry: zip::read::ZipFile<'_, R>,
    display: String,
    dest: &Path,
    limits: ExtractLimits,
    max_total_bytes: u64,
    options: SafeExtractOptions<'_>,
    tree: &mut TargetTree,
    saw_prefix: &mut bool,
    total_bytes: &mut u64,
) -> Result<(), ArtifactError> {
    if display.len() > limits.max_path_bytes {
        return Err(ArtifactError::ArchiveEntryPathTooLong {
            path: truncate_for_display(display.as_bytes()),
            limit: limits.max_path_bytes,
        });
    }

    // Zip has no first-class entry-type field; the Unix mode bits
    // travel in the external attributes when the archive was produced
    // on a Unix host.  Reject anything that is recorded as neither a
    // regular file nor a directory (symlinks foremost), mirroring the
    // tar entry-type policy; symlinks alone may instead be skipped
    // when the caller opted in (nothing is materialized either way).
    let file_type = entry.unix_mode().map(|mode| mode & S_IFMT);
    let skip_symlink = file_type == Some(S_IFLNK) && options.skip_symlinks;
    if let Some(file_type) = file_type
        && !skip_symlink
        && file_type != 0
        && file_type != S_IFREG
        && file_type != S_IFDIR
    {
        return Err(ArtifactError::UnsupportedArchiveEntry(display));
    }

    // Path-safety and prefix checks run for skipped symlinks too,
    // exactly like the tar path: skipping avoids materializing the
    // entry, not validating the archive.
    let entry_path = PathBuf::from(&display);
    let Some(target) = resolve_safe_target(
        &entry_path,
        dest,
        limits.max_path_bytes,
        options,
        saw_prefix,
    )?
    else {
        return Ok(());
    };
    if skip_symlink || (options.skip_case_collisions && tree.respelled(&target, dest)) {
        return Ok(());
    }
    let is_dir = entry.is_dir();
    tree.claim(&target, dest, is_dir, &display, limits.max_entries)?;

    if is_dir {
        fs::create_dir_all(&target).map_err(|source| ArtifactError::Io {
            path: target.clone(),
            source,
        })?;
        return Ok(());
    }
    let expected = entry.size();
    let written = write_file_capped(
        &mut entry,
        &target,
        &display,
        limits.max_entry_bytes,
        max_total_bytes,
        total_bytes,
    )?;
    // A stored entry whose local header overstates its uncompressed
    // size hands the reader a short body; the tar side refuses the
    // same mismatch, so mirror it here rather than materialize a
    // silently truncated source file.
    if written != expected {
        let _ = fs::remove_file(&target);
        return Err(ArtifactError::ArchiveEntryTruncated {
            path: display,
            expected,
            actual: written,
        });
    }
    Ok(())
}

/// Refuse, before the parser runs, a zip whose end record is not one
/// it settles on at once.  The parser tries the last whole record
/// first, and returns with it, whether or not the directory parses,
/// when the directory ends at the record; otherwise it searches for
/// other readings, in time and memory the caps do not bound.  A ZIP64
/// record would declare a 64-bit entry count that the parser reserves
/// room for, and nothing within the caps needs one.
fn check_zip_end_record(
    f: &mut File,
    archive: &Path,
    max_entries: usize,
) -> Result<(), ArtifactError> {
    // Wider than the parser's search, so both see the same last record.
    const WINDOW: u64 = 128 * 1024;
    let io_error = |source| ArtifactError::Io {
        path: archive.to_path_buf(),
        source,
    };
    let refused = |detail: &str| ArtifactError::Extract {
        path: archive.to_path_buf(),
        detail: detail.to_owned(),
    };
    let len = f.seek(io::SeekFrom::End(0)).map_err(io_error)?;
    let tail_start = len.saturating_sub(WINDOW);
    f.seek(io::SeekFrom::Start(tail_start)).map_err(io_error)?;
    let mut tail = Vec::new();
    f.by_ref()
        .take(WINDOW)
        .read_to_end(&mut tail)
        .map_err(io_error)?;
    let misplaced = || refused("its central directory does not end at its end record");
    let (count, start) =
        end_record(&tail, tail_start, max_entries).map_err(|error| match error {
            EndRecordError::Missing => refused("it has no end record"),
            EndRecordError::CutShort => refused("its end record is cut short"),
            EndRecordError::Zip64 => ArtifactError::ArchiveZip64,
            EndRecordError::SeveralDisks => refused("it spans several disks"),
            EndRecordError::TooManyEntries => {
                ArtifactError::ArchiveTooManyEntries { limit: max_entries }
            }
            EndRecordError::Misplaced => misplaced(),
        })?;
    if count > 0 {
        let mut signature = [0; 4];
        f.seek(io::SeekFrom::Start(start)).map_err(io_error)?;
        f.read_exact(&mut signature).map_err(io_error)?;
        if signature != *b"PK\x01\x02" {
            return Err(misplaced());
        }
    }
    Ok(())
}

/// The names of the file entries of a zip this module has extracted,
/// as the archive spells them.
pub(crate) fn zip_file_names(archive: &Path) -> Result<Vec<String>, ArtifactError> {
    let extract_err = |source: zip::result::ZipError| ArtifactError::Extract {
        path: archive.to_path_buf(),
        detail: source.to_string(),
    };
    let file = File::open(archive).map_err(|source| ArtifactError::Io {
        path: archive.to_path_buf(),
        source,
    })?;
    let mut zip = zip::ZipArchive::new(file).map_err(extract_err)?;
    let mut names = Vec::new();
    for index in 0..zip.len() {
        let entry = zip.by_index(index).map_err(extract_err)?;
        if !entry.is_dir() {
            names.push(entry.name().map_err(extract_err)?.into_owned());
        }
    }
    Ok(names)
}

/// Safely extract a `.zip` archive into `dest` with the default
/// production caps and no prefix stripping.  The crate-internal entry
/// point used by the source-archive fetcher: published registry
/// package archives are zip (see `docs/remote-registry.md`).
#[tracing::instrument(level = "debug", skip_all)]
pub(crate) fn extract_zip(archive: &Path, dest: &Path) -> Result<(), ArtifactError> {
    safe_extract_zip_with_limits(
        archive,
        dest,
        ExtractLimits::default(),
        SafeExtractOptions::default(),
    )
}

/// Safely extract a `.tar.gz` archive into `dest`, with caller-
/// supplied options.
///
/// Fail-closed rules:
/// - reject entries with absolute paths or `..` components;
/// - reject entries whose joined destination escapes `dest`;
/// - reject entry paths longer than a fixed byte cap (which also
///   bounds nesting depth) and any two entries that resolve to the
///   same destination (a duplicate would silently "last-win");
/// - reject long-name and PAX records that have more than one
///   reading, and a size on anything but a file;
/// - accept only `Regular` files and `Directory` entries - every other
///   tar entry type (symlinks, hard links, char/block devices, fifos,
///   sparse, etc.) is rejected;
/// - cap per-entry decompressed bytes, aggregate decompressed
///   bytes, total entry count, and the directories the entry paths
///   make so a decompression-bomb archive
///   (small compressed payload, huge decompressed output) cannot
///   fill the user's disk;
/// - cap the decompressed byte stream as a whole at a multiple of
///   the compressed size (with a floor and an absolute ceiling), and
///   cap the tar framing and metadata records separately, bounding
///   the memory the tar reader can spend buffering them as well as
///   the total disk written;
/// - when [`SafeExtractOptions::strip_prefix`] is set, require
///   every entry to begin with that single directory component
///   and re-run path-safety checks on the post-strip path.  An
///   archive whose entries never match the declared prefix
///   surfaces [`ArtifactError::MissingStripPrefix`].
///
/// The rules are lexical by design: no destination ever needs
/// `fs::canonicalize`, because nothing that could redirect a path
/// (a symlink, a hard link) is ever materialized, so a validated
/// destination under `dest` cannot be re-pointed elsewhere.
/// Callers are expected to extract into a directory they created
/// empty, and the fetch path does so (a sibling temp dir renamed
/// into place on success).
///
/// # Errors
/// Returns [`ArtifactError::Io`] if `archive` cannot be opened and
/// [`ArtifactError::Extract`] if the gzip/tar stream cannot be read.
/// Returns [`ArtifactError::UnsafeArchiveEntry`] for entries that are
/// absolute, contain `..`, or escape `dest`;
/// [`ArtifactError::ArchiveEntryPathTooLong`] for an over-long entry
/// path; [`ArtifactError::DuplicateArchiveEntry`] for a repeated
/// destination; [`ArtifactError::ConflictingArchiveEntry`] for a
/// regular file used as another entry's parent directory;
/// [`ArtifactError::UnsupportedArchiveEntry`] for any
/// entry that is not a regular file or directory;
/// [`ArtifactError::ArchiveEntryTruncated`] for a regular file shorter
/// than its header's size;
/// [`ArtifactError::ArchiveEntryTooLarge`],
/// [`ArtifactError::ArchiveTooLarge`], or
/// [`ArtifactError::ArchiveTooManyEntries`] when the per-entry, aggregate,
/// or entry-count cap is exceeded;
/// [`ArtifactError::ArchiveStreamTooLarge`] when the whole
/// decompressed stream crosses the compressed-size-derived cap;
/// [`ArtifactError::ArchiveMetadataTooLarge`] when tar framing and
/// metadata records exceed their budget; and
/// [`ArtifactError::MissingStripPrefix`] when `options.strip_prefix` is set
/// and an entry does not begin with that component, or no entry does.
pub fn safe_extract_tar_gz(
    archive: &Path,
    dest: &Path,
    options: SafeExtractOptions<'_>,
) -> Result<(), ArtifactError> {
    safe_extract_tar_gz_with_limits(archive, dest, ExtractLimits::default(), options)
}

fn safe_extract_tar_gz_with_limits(
    archive: &Path,
    dest: &Path,
    limits: ExtractLimits,
    options: SafeExtractOptions<'_>,
) -> Result<(), ArtifactError> {
    let io_error = |source: io::Error| ArtifactError::Io {
        path: archive.to_path_buf(),
        source,
    };
    let compressed_size = fs::metadata(archive).map_err(io_error)?.len();
    let cap = limits.stream_cap(compressed_size);
    let metadata_cap = limits.metadata_cap();
    let budget = StreamBudget::new(cap, metadata_cap);
    let f = File::open(archive).map_err(io_error)?;
    let dec = flate2::read::GzDecoder::new(f);
    let mut tar = tar::Archive::new(CappedReader {
        inner: dec,
        budget: Rc::clone(&budget),
    });

    let result = extract_tar_entries(&mut tar, archive, dest, limits, options, &budget);
    // A crossed budget surfaces through the gzip/tar layers as an
    // opaque I/O failure, so the recorded kind - not the error that
    // came back - is what distinguishes a decompression bomb from a
    // corrupt stream.  It takes priority over `result` for exactly
    // that reason.
    match budget.exceeded.get() {
        Some(CapExceeded::Stream) => Err(ArtifactError::ArchiveStreamTooLarge { cap }),
        Some(CapExceeded::Metadata) => Err(ArtifactError::ArchiveMetadataTooLarge {
            limit: metadata_cap,
        }),
        None => result,
    }
}

fn extract_tar_entries<R: Read>(
    tar: &mut tar::Archive<R>,
    archive: &Path,
    dest: &Path,
    limits: ExtractLimits,
    options: SafeExtractOptions<'_>,
    budget: &StreamBudget,
) -> Result<(), ArtifactError> {
    let entries = tar.entries().map_err(|source| ArtifactError::Extract {
        path: archive.to_path_buf(),
        detail: source.to_string(),
    })?;

    let mut total_bytes: u64 = 0;
    let mut entry_count: usize = 0;
    let mut saw_prefix = false;
    let mut tree = TargetTree::default();
    // Where the next entry's own header starts if no long-name or PAX
    // record precedes it.
    let mut undecorated_at = 0;

    for entry_result in entries {
        entry_count += 1;
        if entry_count > limits.max_entries {
            return Err(ArtifactError::ArchiveTooManyEntries {
                limit: limits.max_entries,
            });
        }

        let mut entry = entry_result.map_err(|source| ArtifactError::Extract {
            path: archive.to_path_buf(),
            detail: source.to_string(),
        })?;
        let entry_kind = entry.header().entry_type();
        let decorated = entry.raw_header_position() != undecorated_at;
        undecorated_at = entry
            .raw_file_position()
            .saturating_add(entry.size().saturating_add(511) & !511);
        if !check_headers(&mut entry, decorated, limits.max_path_bytes, archive)? {
            continue;
        }
        let entry_path: PathBuf = entry
            .path()
            .map_err(|source| ArtifactError::Extract {
                path: archive.to_path_buf(),
                detail: source.to_string(),
            })?
            .into_owned();
        let display = entry_path.to_string_lossy().into_owned();

        let Some(target) = resolve_safe_target(
            &entry_path,
            dest,
            limits.max_path_bytes,
            options,
            &mut saw_prefix,
        )?
        else {
            // Only a file has a body, by `check_headers`: read past it as
            // the file bytes it is, not as tar metadata.
            skip_body(&mut entry, archive, budget)?;
            continue;
        };

        // A skipped symlink materializes nothing; every other
        // special type still fails inside `write_entry`.  It claims
        // no target either, so it is exempt from the tree checks.
        if entry_kind == tar::EntryType::Symlink && options.skip_symlinks {
            continue;
        }
        // Only what would be written is skipped for its spelling:
        // every other entry type still fails in `write_entry`.
        if options.skip_case_collisions
            && matches!(
                entry_kind,
                tar::EntryType::Regular | tar::EntryType::Directory
            )
            && tree.respelled(&target, dest)
        {
            skip_body(&mut entry, &target, budget)?;
            continue;
        }
        tree.claim(
            &target,
            dest,
            entry_kind == tar::EntryType::Directory,
            &display,
            limits.max_entries,
        )?;
        write_entry(
            &mut entry,
            entry_kind,
            &target,
            &display,
            limits,
            &mut total_bytes,
            budget,
        )?;
    }
    if let Some(prefix) = options.strip_prefix
        && !saw_prefix
    {
        return Err(ArtifactError::MissingStripPrefix {
            strip_prefix: prefix.to_owned(),
        });
    }
    Ok(())
}

/// Read past the body of an entry that is not written, as the file
/// bytes it is: left to the tar reader, it would be charged as metadata.
fn skip_body<R: Read>(
    entry: &mut tar::Entry<'_, R>,
    path: &Path,
    budget: &StreamBudget,
) -> Result<(), ArtifactError> {
    budget
        .in_body(|| io::copy(entry, &mut io::sink()))
        .map_err(|source| ArtifactError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    Ok(())
}

fn ambiguous<R: Read>(entry: &tar::Entry<'_, R>, reason: &'static str) -> ArtifactError {
    ArtifactError::AmbiguousArchiveEntry {
        path: truncate_for_display(&entry.path_bytes()),
        reason,
    }
}

/// Check the headers of `entry` before its path is used.  `decorated`
/// says whether long-name or PAX records precede its own header.
/// Returns `false` for a PAX global header, which names no file.
fn check_headers<R: Read>(
    entry: &mut tar::Entry<'_, R>,
    decorated: bool,
    max_path_bytes: usize,
    archive: &Path,
) -> Result<bool, ArtifactError> {
    // The reader joins a ustar prefix (byte 345 on) only for version `00`.
    if entry.header().as_bytes()[257..263] == *b"ustar\0"
        && entry.header().as_bytes()[263..265] != *b"00"
        && entry.header().as_bytes()[345] != 0
    {
        return Err(ambiguous(entry, "a ustar header has an unknown version"));
    }
    let entry_kind = entry.header().entry_type();
    // A PAX global header, such as the `pax_global_header` that
    // `git archive` emits, is skipped *before* path validation: its
    // literal path fails the prefix check.
    if entry_kind == tar::EntryType::XGlobalHeader {
        if decorated {
            return Err(ambiguous(
                entry,
                "a PAX global header separates a record from its file",
            ));
        }
        check_pax_records(entry, archive)?;
        return Ok(false);
    }
    // The reader folds a long-name or PAX local record into the
    // entry it decorates, and yields one only when its header is in
    // neither GNU nor ustar format.
    if matches!(
        entry_kind,
        tar::EntryType::GNULongName | tar::EntryType::GNULongLink | tar::EntryType::XHeader
    ) {
        return Err(ambiguous(
            entry,
            "a long-name or PAX record is in neither GNU nor ustar format",
        ));
    }
    // Cap the raw wire path before anything copies it: the decorated
    // path an entry reports can come from a GNU long-name record, and
    // a hostile one is only bounded by the metadata budget.  Nothing
    // over the cap is ever turned into a `PathBuf` or an error string.
    let raw_path = entry.path_bytes();
    if raw_path.len() > max_path_bytes {
        return Err(ArtifactError::ArchiveEntryPathTooLong {
            path: truncate_for_display(&raw_path),
            limit: max_path_bytes,
        });
    }
    drop(raw_path);
    check_pax_records(entry, archive)?;
    // Only a file has data, checked before anything is left out.
    if entry.size() != 0
        && (entry_kind != tar::EntryType::Regular || entry.path_bytes().ends_with(b"/"))
    {
        return Err(ambiguous(
            entry,
            "it declares a size but holds no file data",
        ));
    }
    Ok(true)
}

/// Require the PAX records of `entry`, a file or a global header, to
/// have one reading: every `path` or `size` is the value the reader
/// used (a global header may give neither), no key starts with a
/// blank, and none describes a sparse file.  The reader keeps the first
/// of a repeated record where POSIX keeps the last, ignores a `size` it
/// cannot parse and lets a GNU long name win over `path`.  It also
/// splits records at newlines, so a value holding one, as a binary
/// extended attribute may, leaves fragments that do not parse: those
/// pass, but a `path`, `size` or sparse record after one is refused,
/// since it may be part of that value.  Only records the reader
/// yields are checked.
fn check_pax_records<R: Read>(
    entry: &mut tar::Entry<'_, R>,
    archive: &Path,
) -> Result<(), ArtifactError> {
    let used = (entry.header().entry_type() != tar::EntryType::XGlobalHeader)
        .then(|| (entry.path_bytes().into_owned(), entry.size().to_string()));
    let records = entry
        .pax_extensions()
        .map_err(|source| ArtifactError::Extract {
            path: archive.to_path_buf(),
            detail: source.to_string(),
        })?;
    let mut unparsed = false;
    let reason = records.into_iter().flatten().find_map(|record| {
        let Ok(record) = record else {
            unparsed = true;
            return None;
        };
        let (key, value) = (record.key_bytes(), record.value_bytes());
        if key.starts_with(b" ") || key.starts_with(b"\t") {
            return Some("a PAX key starts with a blank");
        }
        if unparsed && (matches!(key, b"path" | b"size") || key.starts_with(b"GNU.sparse.")) {
            return Some("a PAX record that decides the file follows one that does not parse");
        }
        let differs = match key {
            b"path" => used.as_ref().is_none_or(|(path, _)| value != path),
            b"size" => used
                .as_ref()
                .is_none_or(|(_, size)| value != size.as_bytes()),
            _ if key.starts_with(b"GNU.sparse.") => return Some("sparse files are not supported"),
            _ => false,
        };
        differs.then_some("a PAX `path` or `size` record is global or not the one read")
    });
    match reason {
        Some(reason) => Err(ambiguous(entry, reason)),
        None => Ok(()),
    }
}

/// Render at most the first 64 bytes of a raw entry path for a
/// diagnostic, so an error message never copies a hostile path whose
/// length is bounded only by the metadata budget.
fn truncate_for_display(raw: &[u8]) -> String {
    const MAX_DISPLAY_BYTES: usize = 64;
    if raw.len() <= MAX_DISPLAY_BYTES {
        return String::from_utf8_lossy(raw).into_owned();
    }
    let head = String::from_utf8_lossy(&raw[..MAX_DISPLAY_BYTES]);
    format!("{head}...")
}

/// The destinations claimed so far, used to reject two archive
/// shapes that have no consistent extraction and that `cabin
/// package` never produces:
///
/// - a regular file written twice ("last wins" confusion), and
/// - a regular file used as another entry's parent directory (`foo`
///   plus `foo/bar`, in either order).
///
/// Both would otherwise surface as a bare filesystem error, or - for
/// the duplicate - as a silent overwrite.  `dirs` holds implied
/// parent directories as well as explicit directory entries, since
/// the extractor creates them with `create_dir_all`.  Directory
/// entries themselves may repeat: `create_dir_all` is idempotent and
/// some archivers list a directory more than once.
#[derive(Debug, Default)]
struct TargetTree {
    files: HashSet<PathBuf>,
    dirs: HashSet<PathBuf>,
    /// The first spelling seen of each path, keyed by its collision
    /// fold.  Filled by [`Self::respelled`] alone.
    spellings: HashMap<String, PathBuf>,
}

impl TargetTree {
    /// Whether `target`, or a directory above it, collides under the
    /// collision fold with a path an earlier call saw spelled
    /// differently.  Otherwise records the spelling of `target` and of
    /// each directory above it.
    fn respelled(&mut self, target: &Path, dest: &Path) -> bool {
        let mut spelled = dest.to_path_buf();
        let mut folded = String::new();
        for component in target.strip_prefix(dest).unwrap_or(target).components() {
            let name = component.as_os_str();
            spelled.push(name);
            folded.push('/');
            folded.push_str(&cabin_core::upstream::collision_fold(
                &name.to_string_lossy(),
            ));
            // A component seen for the first time has nothing below
            // it yet, so nothing is recorded ahead of a collision.
            if *self
                .spellings
                .entry(folded.clone())
                .or_insert_with(|| spelled.clone())
                != spelled
            {
                return true;
            }
        }
        false
    }

    fn claim(
        &mut self,
        target: &Path,
        dest: &Path,
        is_dir: bool,
        display: &str,
        max_dirs: usize,
    ) -> Result<(), ArtifactError> {
        let conflict = |at: &Path| ArtifactError::ConflictingArchiveEntry {
            path: display.to_owned(),
            conflict: at
                .strip_prefix(dest)
                .unwrap_or(at)
                .to_string_lossy()
                .into_owned(),
        };
        // Every ancestor below `dest` becomes a directory; a regular
        // file already claiming one of them cannot also be a parent.
        for parent in target.ancestors().skip(1) {
            if parent == dest || !parent.starts_with(dest) {
                break;
            }
            if self.files.contains(parent) {
                return Err(conflict(parent));
            }
            self.dirs.insert(parent.to_path_buf());
        }
        if is_dir {
            if self.files.contains(target) {
                return Err(conflict(target));
            }
            self.dirs.insert(target.to_path_buf());
        } else if self.dirs.contains(target) {
            return Err(conflict(target));
        } else if !self.files.insert(target.to_path_buf()) {
            return Err(ArtifactError::DuplicateArchiveEntry(display.to_owned()));
        }
        // Checked before the entry is written, so no directory past the
        // cap is created.
        if self.dirs.len() > max_dirs {
            return Err(ArtifactError::ArchiveTooManyDirectories { limit: max_dirs });
        }
        Ok(())
    }
}

/// The names [`SafeExtractOptions::skip_excluded_names`] leaves out.
fn is_excluded_name(name: &str) -> bool {
    cabin_fs::path::is_git_dir_name(name) || cabin_fs::path::is_precompiled_header_name(name)
}

/// Returns true when every component of `path` names the same file on
/// a Windows filesystem as it does lexically here.
///
/// Thin adapter over [`cabin_fs::path::component_portability`], which
/// owns the per-component rules (Win32-forbidden characters,
/// leading/trailing space, trailing dot, reserved DOS device names)
/// so this crate and the hosted-registry verifier enforce one shared
/// definition.  A non-UTF-8 component - never something `cabin
/// package` emits - is refused rather than reasoned about.
fn is_portable_relative_path(path: &Path, skip_excluded_names: bool) -> bool {
    path.components().all(|component| match component {
        Component::Normal(name) => name.to_str().is_some_and(|name| {
            (skip_excluded_names && is_excluded_name(name))
                || cabin_fs::path::component_portability(name).is_none()
        }),
        // `CurDir` is harmless; every other component kind was
        // already refused by `is_safe_relative_path`.
        _ => true,
    })
}

/// Apply path-safety + optional `strip_prefix` to `entry_path`
/// and return the absolute target under `dest`.
///
/// Returns `Ok(None)` when there is nothing to extract: the entry was
/// the prefix directory itself, or
/// [`SafeExtractOptions::skip_excluded_names`] leaves it out.  Returns
/// [`ArtifactError::MissingStripPrefix`] when an entry's first
/// component does not match the declared prefix; this surfaces
/// the actionable diagnostic the user can fix by correcting the
/// declared `[package.upstream].strip-prefix`.
fn resolve_safe_target(
    entry_path: &Path,
    dest: &Path,
    max_path_bytes: usize,
    options: SafeExtractOptions<'_>,
    saw_prefix: &mut bool,
) -> Result<Option<PathBuf>, ArtifactError> {
    let display = || entry_path.to_string_lossy().into_owned();

    // Cap the raw (pre-strip) path length.  Bounds what one entry
    // can make the extractor allocate and, transitively, how deep a
    // nested tree can get; checked before any other validation so
    // an over-long hostile path is refused without being processed.
    if entry_path.as_os_str().len() > max_path_bytes {
        return Err(ArtifactError::ArchiveEntryPathTooLong {
            path: truncate_for_display(display().as_bytes()),
            limit: max_path_bytes,
        });
    }

    // First pass: the raw entry path must be a safe relative
    // path even before stripping.  Catches `../escape` and
    // absolute paths in the literal entry header.
    if !is_safe_relative_path(entry_path) {
        return Err(ArtifactError::UnsafeArchiveEntry(display()));
    }
    // Reject shapes that stay lexically inside the target but that a
    // Windows filesystem would alias to a *different* destination
    // (so two archive entries could collide) or route to a device
    // instead of a file.  Enforced on every platform so behavior is
    // deterministic and a Linux-built archive that would misbehave on
    // Windows is refused everywhere, mirroring the hosted verifier's
    // cross-platform `\` rejection.  `cabin package` never emits any
    // of these from a real C/C++ source tree.
    if !is_portable_relative_path(entry_path, options.skip_excluded_names) {
        return Err(ArtifactError::UnsafeArchiveEntry(display()));
    }

    let stripped: PathBuf = match options.strip_prefix {
        None => entry_path.to_path_buf(),
        Some(prefix) => {
            let mut components = entry_path.components();
            // Skip leading `./` segments.  GNU tar (and several
            // common archiving tools) emit `./<prefix>/...`
            // entries; treating them as missing the prefix would
            // reject otherwise-valid tarballs.
            let mut first = components.next();
            while matches!(first, Some(Component::CurDir)) {
                first = components.next();
            }
            match first {
                // Bare `./` (or any pure `./././…` chain): this is
                // a harmless root marker `tar` emits for archives
                // built from `.`.  Skip the entry rather than
                // failing the whole extraction - the prefix gets
                // observed on subsequent real entries.
                None => return Ok(None),
                Some(Component::Normal(name)) if name == std::ffi::OsStr::new(prefix) => {
                    *saw_prefix = true;
                    components.as_path().to_path_buf()
                }
                _ => {
                    return Err(ArtifactError::MissingStripPrefix {
                        strip_prefix: prefix.to_owned(),
                    });
                }
            }
        }
    };

    if stripped.is_empty() {
        return Ok(None);
    }

    // Re-validate after stripping in case the post-strip path
    // picked up unsafe components.
    if !is_safe_relative_path(&stripped) {
        return Err(ArtifactError::UnsafeArchiveEntry(display()));
    }
    if options.skip_excluded_names
        && stripped
            .components()
            .any(|part| part.as_os_str().to_str().is_some_and(is_excluded_name))
    {
        return Ok(None);
    }
    let target = dest.join(&stripped);
    if !target.starts_with(dest) {
        return Err(ArtifactError::UnsafeArchiveEntry(display()));
    }
    Ok(Some(target))
}

/// Write one tar entry to `target`.  Enforces the byte caps and
/// removes any partial file when a cap is exceeded.
fn write_entry<R: Read>(
    entry: &mut tar::Entry<'_, R>,
    entry_kind: tar::EntryType,
    target: &Path,
    display: &str,
    limits: ExtractLimits,
    total_bytes: &mut u64,
    budget: &StreamBudget,
) -> Result<(), ArtifactError> {
    match entry_kind {
        tar::EntryType::Directory => {
            fs::create_dir_all(target).map_err(|source| ArtifactError::Io {
                path: target.to_path_buf(),
                source,
            })?;
            Ok(())
        }
        tar::EntryType::Regular => {
            // `Entry::size` is the *effective* size: it honors a PAX
            // `size` record, which `header().size()` does not.  Using
            // the raw header field here would reject as truncated any
            // entry whose PAX `size` disagrees with that field.
            let expected = entry.size();
            // Only the file's own bytes stream straight to disk;
            // everything else the tar reader pulls is metadata it
            // buffers in memory, and is charged accordingly.
            let written = budget.in_body(|| {
                write_file_capped(
                    entry,
                    target,
                    display,
                    limits.max_entry_bytes,
                    limits.max_total_bytes,
                    total_bytes,
                )
            })?;
            // A header whose `size` overstates the bytes the archive
            // actually holds truncates the file silently: tar hands
            // back a short read at the end of the stream.  Refuse the
            // archive instead of materializing a partial source file.
            if written != expected {
                let _ = fs::remove_file(target);
                return Err(ArtifactError::ArchiveEntryTruncated {
                    path: display.to_owned(),
                    expected,
                    actual: written,
                });
            }
            Ok(())
        }
        // `extract_tar_entries` skips metadata records before calling
        // `write_entry`.
        tar::EntryType::GNULongName
        | tar::EntryType::GNULongLink
        | tar::EntryType::XHeader
        | tar::EntryType::XGlobalHeader => Ok(()),
        // Reject every other entry type by design (symlinks,
        // hard links, char/block devices, fifos, sparse, etc.).
        // Cabin source archives only need regular files and
        // directories.
        _ => Err(ArtifactError::UnsupportedArchiveEntry(display.to_owned())),
    }
}

/// Write one regular-file archive entry's bytes to `target`,
/// enforcing the per-entry and aggregate decompression caps against
/// the actual decompressed byte count, and returning that count.
/// Shared by the tar and zip extractors; removes any partial file
/// when a cap is exceeded or the copy fails.
fn write_file_capped<R: Read>(
    reader: &mut R,
    target: &Path,
    display: &str,
    max_entry_bytes: u64,
    max_total_bytes: u64,
    total_bytes: &mut u64,
) -> Result<u64, ArtifactError> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|source| ArtifactError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let mut out = File::create(target).map_err(|source| ArtifactError::Io {
        path: target.to_path_buf(),
        source,
    })?;
    // Cap the read at one byte over the per-entry
    // limit so a successful copy of exactly the limit
    // is distinguishable from an overflow.
    let mut limited = reader.take(max_entry_bytes + 1);
    let written = match io::copy(&mut limited, &mut out) {
        Ok(written) => written,
        // A mid-copy failure (truncated stream, stream cap crossed,
        // disk error) must not leave a half-written file behind.
        Err(source) => {
            drop(out);
            let _ = fs::remove_file(target);
            return Err(ArtifactError::Io {
                path: target.to_path_buf(),
                source,
            });
        }
    };
    if written > max_entry_bytes {
        drop(out);
        let _ = fs::remove_file(target);
        return Err(ArtifactError::ArchiveEntryTooLarge {
            path: display.to_owned(),
            limit: max_entry_bytes,
        });
    }
    *total_bytes = total_bytes.saturating_add(written);
    if *total_bytes > max_total_bytes {
        drop(out);
        let _ = fs::remove_file(target);
        return Err(ArtifactError::ArchiveTooLarge {
            limit: max_total_bytes,
        });
    }
    Ok(written)
}

/// Validate that an extracted source tree at `source_dir` matches the
/// resolved package's `name` and `version`, and return its package.
pub(crate) fn validate_extracted(
    source_dir: &Path,
    name: &PackageName,
    version: &semver::Version,
) -> Result<cabin_core::Package, ArtifactError> {
    let manifest_path = source_dir.join("cabin.toml");
    if !manifest_path.is_file() {
        return Err(ArtifactError::MissingArchiveManifest {
            name: name.as_str().to_owned(),
            version: version.to_string(),
        });
    }
    let parsed = cabin_manifest::load_manifest(&manifest_path)
        .map_err(|source| ArtifactError::manifest(name, version, source))?;
    let package = parsed
        .package
        .ok_or_else(|| ArtifactError::MissingArchiveManifest {
            name: name.as_str().to_owned(),
            version: version.to_string(),
        })?;
    // An inherited version is a placeholder, so this comes before the
    // comparison.
    if let Some(field) = package.workspace_marker_field() {
        return Err(ArtifactError::ManifestInheritsField {
            name: name.as_str().to_owned(),
            version: version.to_string(),
            field,
        });
    }
    if package.name != *name || package.version != *version {
        return Err(ArtifactError::ManifestMismatch {
            name: name.as_str().to_owned(),
            version: version.to_string(),
            actual_name: package.name.as_str().to_owned(),
            actual_version: package.version.to_string(),
        });
    }
    Ok(package)
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use predicates::prelude::*;
    use std::assert_matches;
    use std::io::Write;

    fn pkg(name: &str) -> PackageName {
        PackageName::new(name).unwrap()
    }

    /// Production-shaped limits with the byte / count caps shrunk so
    /// tests trip them cheaply.  The path-length and stream-ratio
    /// caps keep their production values; tests that exercise those
    /// override the fields explicitly.
    fn small_limits(
        max_entry_bytes: u64,
        max_total_bytes: u64,
        max_entries: usize,
    ) -> ExtractLimits {
        ExtractLimits {
            max_entry_bytes,
            max_total_bytes,
            max_entries,
            ..ExtractLimits::default()
        }
    }

    #[test]
    fn stream_limit_applies_the_floor_then_the_framing_ceiling() {
        let limits = ExtractLimits {
            ratio: 10,
            ratio_floor_bytes: 1000,
            ..small_limits(100, 100, 2)
        };
        assert_eq!(limits.metadata_cap(), 8192);
        assert_eq!(limits.stream_cap(99), 1000);
        assert_eq!(limits.stream_cap(100), 1000);
        assert_eq!(limits.stream_cap(101), 1010);
        assert_eq!(limits.stream_cap(829), 8290);
        assert_eq!(limits.stream_cap(830), 8292);
    }

    #[test]
    fn stream_limit_saturates_both_product_and_sum() {
        let limits = ExtractLimits {
            ratio: 2,
            ratio_floor_bytes: 0,
            ..small_limits(1, u64::MAX, 1)
        };
        assert_eq!(limits.stream_cap(u64::MAX / 2), u64::MAX - 1);
        assert_eq!(limits.stream_cap(u64::MAX / 2 + 1), u64::MAX);

        #[cfg(target_pointer_width = "64")]
        assert_eq!(small_limits(1, 1, usize::MAX).metadata_cap(), u64::MAX);
    }

    fn ver(s: &str) -> semver::Version {
        semver::Version::parse(s).unwrap()
    }

    /// Build a `.tar.gz` containing the given `(path, body)` file entries.
    fn make_archive(archive_path: &Path, entries: &[(&str, &str)]) {
        if let Some(parent) = archive_path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let f = File::create(archive_path).unwrap();
        let enc = GzEncoder::new(f, Compression::default());
        let mut builder = tar::Builder::new(enc);
        for (rel_path, body) in entries {
            let bytes = body.as_bytes();
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_entry_type(tar::EntryType::Regular);
            header.set_cksum();
            builder
                .append_data(&mut header, rel_path, &mut std::io::Cursor::new(bytes))
                .unwrap();
        }
        let enc = builder.into_inner().unwrap();
        enc.finish().unwrap().flush().unwrap();
    }

    /// Build a `.tar.gz` whose first entry has its `name` field written
    /// directly.  This bypasses `Header::set_path`'s validation, which
    /// would reject `..` and absolute paths.
    fn make_archive_with_raw_name(
        archive_path: &Path,
        raw_name: &str,
        entry_type: tar::EntryType,
        link_name: Option<&str>,
        body: &[u8],
    ) {
        if let Some(parent) = archive_path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let f = File::create(archive_path).unwrap();
        let enc = GzEncoder::new(f, Compression::default());
        let mut builder = tar::Builder::new(enc);

        let mut header = tar::Header::new_old();
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        header.set_entry_type(entry_type);
        if let Some(target) = link_name {
            // `set_link_name` validates and rejects `..` / absolutes,
            // so write the bytes directly into the OldHeader's
            // `linkname` field.
            let bytes = target.as_bytes();
            let old = header.as_old_mut();
            for b in &mut old.linkname[..] {
                *b = 0;
            }
            let n = bytes.len().min(old.linkname.len());
            old.linkname[..n].copy_from_slice(&bytes[..n]);
        }
        {
            // Same trick for the entry name.
            let bytes = raw_name.as_bytes();
            let old = header.as_old_mut();
            for b in &mut old.name[..] {
                *b = 0;
            }
            let n = bytes.len().min(old.name.len());
            old.name[..n].copy_from_slice(&bytes[..n]);
        }
        header.set_cksum();
        builder.append(&header, body).unwrap();
        let enc = builder.into_inner().unwrap();
        enc.finish().unwrap().flush().unwrap();
    }

    #[test]
    fn extracts_simple_archive() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("ok.tar.gz");
        make_archive(
            archive.path(),
            &[
                (
                    "cabin.toml",
                    r#"[package]
name = "fmt"
version = "10.2.1"
"#,
                ),
                ("src/main.cc", "int main() { return 0; }\n"),
            ],
        );

        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        safe_extract_tar_gz(archive.path(), dest.path(), SafeExtractOptions::default()).unwrap();
        dest.child("cabin.toml").assert(predicate::path::is_file());
        dest.child("src/main.cc").assert(predicate::path::is_file());
    }

    #[test]
    fn rejects_parent_dir_entry() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("bad.tar.gz");
        make_archive_with_raw_name(
            archive.path(),
            "../escape.txt",
            tar::EntryType::Regular,
            None,
            b"evil",
        );
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_tar_gz(archive.path(), dest.path(), SafeExtractOptions::default())
            .unwrap_err();
        match err {
            ArtifactError::UnsafeArchiveEntry(p) => assert!(p.contains("..")),
            other => panic!("expected UnsafeArchiveEntry, got {other:?}"),
        }
        dir.child("escape.txt").assert(predicate::path::missing());
    }

    #[test]
    fn rejects_absolute_path_entry() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("bad.tar.gz");
        make_archive_with_raw_name(
            archive.path(),
            "/etc/passwd",
            tar::EntryType::Regular,
            None,
            b"evil",
        );
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_tar_gz(archive.path(), dest.path(), SafeExtractOptions::default())
            .unwrap_err();
        assert_matches!(err, ArtifactError::UnsafeArchiveEntry(_));
    }

    #[test]
    fn rejects_symlink_entry() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("bad.tar.gz");
        make_archive_with_raw_name(
            archive.path(),
            "evil",
            tar::EntryType::Symlink,
            Some("/etc/passwd"),
            b"",
        );
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_tar_gz(archive.path(), dest.path(), SafeExtractOptions::default())
            .unwrap_err();
        assert_matches!(err, ArtifactError::UnsupportedArchiveEntry(_));
    }

    #[test]
    fn rejects_hard_link_entry() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("bad.tar.gz");
        make_archive_with_raw_name(
            archive.path(),
            "alias",
            tar::EntryType::Link,
            Some("cabin.toml"),
            b"",
        );
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_tar_gz(archive.path(), dest.path(), SafeExtractOptions::default())
            .unwrap_err();
        assert_matches!(err, ArtifactError::UnsupportedArchiveEntry(_));
    }

    #[test]
    fn skip_symlinks_extracts_rest_of_tarball() {
        // An upstream tarball with a convenience symlink (uthash's
        // `include -> src` shape): with `skip_symlinks` the symlink
        // entry is skipped without materializing anything and every
        // regular entry still extracts.
        let dir = TempDir::new().unwrap();
        let archive = dir.child("upstream.tar.gz");
        let f = File::create(archive.path()).unwrap();
        let enc = GzEncoder::new(f, Compression::default());
        let mut builder = tar::Builder::new(enc);
        {
            let body = b"#define UT_OK 1\n";
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            header.set_entry_type(tar::EntryType::Regular);
            header.set_cksum();
            builder
                .append_data(
                    &mut header,
                    "uthash-2.4.0/src/uthash.h",
                    &mut std::io::Cursor::new(&body[..]),
                )
                .unwrap();
        }
        {
            let mut header = tar::Header::new_gnu();
            header.set_size(0);
            header.set_mode(0o777);
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_link_name("src").unwrap();
            header.set_cksum();
            builder
                .append_data(
                    &mut header,
                    "uthash-2.4.0/include",
                    &mut std::io::Cursor::new(b""),
                )
                .unwrap();
        }
        let enc = builder.into_inner().unwrap();
        enc.finish().unwrap().flush().unwrap();

        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        // Default policy still refuses the archive outright.
        let err = safe_extract_tar_gz(
            archive.path(),
            dest.path(),
            SafeExtractOptions {
                strip_prefix: Some("uthash-2.4.0"),
                ..SafeExtractOptions::default()
            },
        )
        .unwrap_err();
        assert_matches!(err, ArtifactError::UnsupportedArchiveEntry(_));
        // Opting in skips the symlink and extracts the rest.
        safe_extract_tar_gz(
            archive.path(),
            dest.path(),
            SafeExtractOptions {
                strip_prefix: Some("uthash-2.4.0"),
                skip_symlinks: true,
                ..SafeExtractOptions::default()
            },
        )
        .unwrap();
        dest.child("src/uthash.h")
            .assert(predicate::path::is_file());
        dest.child("include").assert(predicate::path::missing());
    }

    /// With `skip_case_collisions` the first spelling of a path is the
    /// one extracted, whatever the filesystem makes of the others: a
    /// respelled file, a file below a respelled directory and a name
    /// in the other Unicode normalization are all left out.
    #[test]
    fn skip_case_collisions_extracts_the_first_spelling_alone() {
        let entries = [
            ("src/lib.c", "first"),
            ("src/LIB.c", "second"),
            ("SRC/other.c", "third"),
            ("e\u{301}.h", "decomposed"),
            ("\u{e9}.h", "composed"),
            ("src/kept.c", "kept"),
        ];
        let options = SafeExtractOptions {
            skip_case_collisions: true,
            ..SafeExtractOptions::default()
        };
        let dir = TempDir::new().unwrap();
        let names = |dir: &Path| {
            let mut names: Vec<String> = fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        let check = |dest: &Path| {
            assert_eq!(names(dest), ["e\u{301}.h", "src"]);
            assert_eq!(names(&dest.join("src")), ["kept.c", "lib.c"]);
            assert_eq!(fs::read_to_string(dest.join("src/lib.c")).unwrap(), "first");
        };

        let tar_gz = dir.child("a.tar.gz");
        make_archive(tar_gz.path(), &entries);
        let dest = dir.child("from-tar-gz");
        dest.create_dir_all().unwrap();
        safe_extract_tar_gz(tar_gz.path(), dest.path(), options).unwrap();
        check(dest.path());

        let zip = dir.child("a.zip");
        make_zip(zip.path(), &entries);
        let dest = dir.child("from-zip");
        dest.create_dir_all().unwrap();
        safe_extract_zip(zip.path(), dest.path(), options).unwrap();
        check(dest.path());
    }

    /// A sparse entry is refused before it could be left out: reading
    /// past it would produce its declared size.
    #[test]
    fn a_left_out_sparse_entry_is_not_read_as_a_file() {
        fn octal(field: &mut [u8; 12], value: u64) {
            field.copy_from_slice(format!("{value:011o}\0").as_bytes());
        }
        let data = vec![b'x'; 16 * 1024];
        let real_size = 1024 * 1024;
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::GNUSparse);
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        let gnu = header.as_gnu_mut().unwrap();
        octal(&mut gnu.sparse[0].offset, 0);
        octal(&mut gnu.sparse[0].numbytes, data.len() as u64);
        octal(&mut gnu.sparse[1].offset, real_size);
        octal(&mut gnu.sparse[1].numbytes, 0);
        octal(&mut gnu.realsize, real_size);

        let dir = TempDir::new().unwrap();
        let archive = dir.child("a.tar.gz");
        let gz = flate2::write::GzEncoder::new(
            File::create(archive.path()).unwrap(),
            flate2::Compression::default(),
        );
        let mut builder = tar::Builder::new(gz);
        builder
            .append_data(&mut header, "a.gch", data.as_slice())
            .unwrap();
        builder.into_inner().unwrap().finish().unwrap();
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();

        let result = safe_extract_tar_gz_with_limits(
            archive.path(),
            dest.path(),
            small_limits(64 * 1024, 64 * 1024, 2),
            SafeExtractOptions {
                skip_excluded_names: true,
                ..SafeExtractOptions::default()
            },
        );
        assert_matches!(result, Err(ArtifactError::AmbiguousArchiveEntry { .. }));
    }

    #[test]
    fn skip_excluded_names_leaves_them_out_in_both_formats() {
        // Larger than the tar metadata budget below, so a skipped body
        // charged as metadata would fail the extraction.
        let big = "x".repeat(32 * 1024);
        let entries = [
            ("pkg/.git", "gitdir: elsewhere"),
            ("pkg/vendor/.GIT/objects/pack", big.as_str()),
            ("pkg/include/a.h.gch", "x"),
            ("pkg/include/a.h", "a"),
            ("pkg/.gitignore", "b"),
        ];
        let limits = small_limits(64 * 1024, 64 * 1024, entries.len());
        let options = SafeExtractOptions {
            strip_prefix: Some("pkg"),
            skip_excluded_names: true,
            ..SafeExtractOptions::default()
        };
        let dir = TempDir::new().unwrap();
        let tar = dir.child("a.tar.gz");
        make_archive(tar.path(), &entries);
        let zip = dir.child("a.zip");
        make_zip(zip.path(), &entries);
        for (archive, out) in [(tar.path(), "tar"), (zip.path(), "zip")] {
            let dest = dir.child(out);
            dest.create_dir_all().unwrap();
            if out == "tar" {
                safe_extract_tar_gz_with_limits(archive, dest.path(), limits, options).unwrap();
            } else {
                safe_extract_zip_with_limits(archive, dest.path(), limits, options).unwrap();
            }
            dest.child("include/a.h").assert("a");
            dest.child(".gitignore").assert("b");
            for absent in [".git", "vendor", "include/a.h.gch"] {
                dest.child(absent).assert(predicate::path::missing());
            }
        }
    }

    /// Only a file or a directory is skipped for its spelling: a
    /// respelled entry of another type still fails the extraction.
    #[test]
    fn skip_case_collisions_still_rejects_a_respelled_hard_link() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("bad.tar.gz");
        let enc = GzEncoder::new(
            File::create(archive.path()).unwrap(),
            Compression::default(),
        );
        let mut builder = tar::Builder::new(enc);
        for (name, kind) in [
            ("a.c", tar::EntryType::Regular),
            ("A.c", tar::EntryType::Link),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(0);
            header.set_mode(0o644);
            header.set_entry_type(kind);
            header.set_link_name("a.c").unwrap();
            builder.append_data(&mut header, name, io::empty()).unwrap();
        }
        builder
            .into_inner()
            .unwrap()
            .finish()
            .unwrap()
            .flush()
            .unwrap();
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_tar_gz(
            archive.path(),
            dest.path(),
            SafeExtractOptions {
                skip_case_collisions: true,
                ..SafeExtractOptions::default()
            },
        )
        .unwrap_err();
        assert_matches!(err, ArtifactError::UnsupportedArchiveEntry(_));
    }

    /// A skipped entry's body is larger here than everything the tar
    /// reader may spend on its own records.
    #[test]
    fn a_skipped_entry_body_is_not_charged_as_tar_metadata() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("a.tar.gz");
        let limits = small_limits(1 << 20, 1 << 20, 4);
        let body = "x".repeat(usize::try_from(limits.metadata_cap()).unwrap() * 2);
        make_archive(archive.path(), &[("a.c", "first"), ("A.c", &body)]);
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        safe_extract_tar_gz_with_limits(
            archive.path(),
            dest.path(),
            limits,
            SafeExtractOptions {
                skip_case_collisions: true,
                ..SafeExtractOptions::default()
            },
        )
        .unwrap();
        dest.child("a.c").assert("first");
    }

    #[test]
    fn skip_symlinks_still_rejects_hard_links() {
        // The opt-in is symlink-specific: every other special entry
        // type keeps failing the extraction.
        let dir = TempDir::new().unwrap();
        let archive = dir.child("bad.tar.gz");
        make_archive_with_raw_name(
            archive.path(),
            "alias",
            tar::EntryType::Link,
            Some("cabin.toml"),
            b"",
        );
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_tar_gz(
            archive.path(),
            dest.path(),
            SafeExtractOptions {
                skip_symlinks: true,
                ..SafeExtractOptions::default()
            },
        )
        .unwrap_err();
        assert_matches!(err, ArtifactError::UnsupportedArchiveEntry(_));
    }

    #[test]
    fn zip_skip_symlinks_extracts_rest_of_archive() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("upstream.zip");
        let f = File::create(archive.path()).unwrap();
        let mut writer = zip::ZipWriter::new(f);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        writer.start_file("src/ok.h", options).unwrap();
        writer.write_all(b"#define OK 1\n").unwrap();
        writer.add_symlink("include", "src", options).unwrap();
        writer.finish().unwrap().flush().unwrap();

        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        safe_extract_zip(
            archive.path(),
            dest.path(),
            SafeExtractOptions {
                skip_symlinks: true,
                ..SafeExtractOptions::default()
            },
        )
        .unwrap();
        dest.child("src/ok.h").assert(predicate::path::is_file());
        dest.child("include").assert(predicate::path::missing());
    }

    #[test]
    fn zip_skip_symlinks_still_validates_symlink_paths() {
        // Skipping is not a validation bypass: a symlink entry whose
        // *name* is unsafe fails the whole extraction exactly like
        // the tar path, even though nothing would be materialized.
        let dir = TempDir::new().unwrap();
        let archive = dir.child("bad.zip");
        let f = File::create(archive.path()).unwrap();
        let mut writer = zip::ZipWriter::new(f);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        writer.start_file("pkg-1.0/ok.h", options).unwrap();
        writer.write_all(b"#define OK 1\n").unwrap();
        writer
            .add_symlink("../escape", "/etc/passwd", options)
            .unwrap();
        writer.finish().unwrap().flush().unwrap();

        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_zip(
            archive.path(),
            dest.path(),
            SafeExtractOptions {
                strip_prefix: Some("pkg-1.0"),
                skip_symlinks: true,
                ..SafeExtractOptions::default()
            },
        )
        .unwrap_err();
        assert_matches!(err, ArtifactError::UnsafeArchiveEntry(_));
        dir.child("escape").assert(predicate::path::missing());
    }

    #[test]
    fn validate_extracted_accepts_matching_manifest() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[package]
name = "fmt"
version = "10.2.1"
"#,
            )
            .unwrap();
        validate_extracted(dir.path(), &pkg("fmt"), &ver("10.2.1")).unwrap();
    }

    #[test]
    fn validate_extracted_rejects_missing_manifest() {
        let dir = TempDir::new().unwrap();
        let err = validate_extracted(dir.path(), &pkg("fmt"), &ver("10.2.1")).unwrap_err();
        assert_matches!(err, ArtifactError::MissingArchiveManifest { .. });
    }

    #[test]
    fn validate_extracted_rejects_name_mismatch() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[package]
name = "other"
version = "10.2.1"
"#,
            )
            .unwrap();
        let err = validate_extracted(dir.path(), &pkg("fmt"), &ver("10.2.1")).unwrap_err();
        match err {
            ArtifactError::ManifestMismatch {
                actual_name,
                actual_version,
                ..
            } => {
                assert_eq!(actual_name, "other");
                assert_eq!(actual_version, "10.2.1");
            }
            other => panic!("expected ManifestMismatch, got {other:?}"),
        }
    }

    #[test]
    fn rejects_archive_entry_exceeding_per_entry_limit() {
        // A single entry whose decompressed body exceeds the
        // per-entry cap is refused once the cap is crossed, and the
        // partially written file is removed.
        let dir = TempDir::new().unwrap();
        let archive = dir.child("bomb.tar.gz");
        let body = "x".repeat(2048);
        make_archive(archive.path(), &[("cabin.toml", body.as_str())]);
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_tar_gz_with_limits(
            archive.path(),
            dest.path(),
            small_limits(1024, 1_000_000, 1000),
            SafeExtractOptions::default(),
        )
        .unwrap_err();
        match err {
            ArtifactError::ArchiveEntryTooLarge { path, limit } => {
                assert_eq!(path, "cabin.toml");
                assert_eq!(limit, 1024);
            }
            other => panic!("expected ArchiveEntryTooLarge, got {other:?}"),
        }
        dest.child("cabin.toml").assert(predicate::path::missing());
    }

    #[test]
    fn rejects_archive_exceeding_aggregate_size_limit() {
        // Each entry fits under the per-entry cap, but the sum
        // exceeds the aggregate cap.  Refused on the entry whose
        // write pushes the running total over.
        let dir = TempDir::new().unwrap();
        let archive = dir.child("aggregate-bomb.tar.gz");
        let body = "x".repeat(700);
        make_archive(
            archive.path(),
            &[("a.txt", body.as_str()), ("b.txt", body.as_str())],
        );
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_tar_gz_with_limits(
            archive.path(),
            dest.path(),
            small_limits(1024, 1000, 1000),
            SafeExtractOptions::default(),
        )
        .unwrap_err();
        match err {
            ArtifactError::ArchiveTooLarge { limit } => assert_eq!(limit, 1000),
            other => panic!("expected ArchiveTooLarge, got {other:?}"),
        }
        dest.child("b.txt").assert(predicate::path::missing());
    }

    #[test]
    fn rejects_archive_with_too_many_entries() {
        // Headers can be cheap to ship and expensive to
        // materialize as inodes; the entry-count cap fires
        // independently of byte caps.
        let dir = TempDir::new().unwrap();
        let archive = dir.child("many.tar.gz");
        make_archive(
            archive.path(),
            &[
                ("a.txt", "x"),
                ("b.txt", "x"),
                ("c.txt", "x"),
                ("d.txt", "x"),
            ],
        );
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_tar_gz_with_limits(
            archive.path(),
            dest.path(),
            small_limits(1024, 1_000_000, 3),
            SafeExtractOptions::default(),
        )
        .unwrap_err();
        match err {
            ArtifactError::ArchiveTooManyEntries { limit } => assert_eq!(limit, 3),
            other => panic!("expected ArchiveTooManyEntries, got {other:?}"),
        }
    }

    #[test]
    fn accepts_archive_just_under_limits() {
        // Positive control: the bomb caps must not regress the
        // happy path for archives that sit under every limit.
        let dir = TempDir::new().unwrap();
        let archive = dir.child("ok.tar.gz");
        make_archive(
            archive.path(),
            &[
                (
                    "cabin.toml",
                    r#"[package]
name = "fmt"
version = "10.2.1"
"#,
                ),
                ("src/main.cc", "int main() { return 0; }\n"),
            ],
        );
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        safe_extract_tar_gz_with_limits(
            archive.path(),
            dest.path(),
            small_limits(4096, 1_000_000, 1000),
            SafeExtractOptions::default(),
        )
        .unwrap();
        dest.child("cabin.toml").assert(predicate::path::is_file());
        dest.child("src/main.cc").assert(predicate::path::is_file());
    }

    #[test]
    fn strip_prefix_removes_leading_dir() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("zlib.tar.gz");
        make_archive(
            archive.path(),
            &[
                ("zlib-1.3.1/zlib.h", "#define ZLIB_VERSION \"1.3.1\"\n"),
                (
                    "zlib-1.3.1/src/adler32.c",
                    "int adler32(void) { return 0; }\n",
                ),
            ],
        );
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        safe_extract_tar_gz(
            archive.path(),
            dest.path(),
            SafeExtractOptions {
                strip_prefix: Some("zlib-1.3.1"),
                ..SafeExtractOptions::default()
            },
        )
        .unwrap();
        dest.child("zlib.h").assert(predicate::path::is_file());
        dest.child("src/adler32.c")
            .assert(predicate::path::is_file());
        // The prefix directory must not have been re-created
        // inside the destination.
        dest.child("zlib-1.3.1").assert(predicate::path::missing());
    }

    /// GNU tar emits a leading `./` segment on every entry of an
    /// archive built from `.`.  The strip-prefix matcher must skip
    /// those before comparing to the declared prefix.
    #[test]
    fn strip_prefix_accepts_leading_dot_slash_segments() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("zlib.tar.gz");
        make_archive(
            archive.path(),
            &[
                ("./zlib-1.3.1/zlib.h", "#define ZLIB_VERSION \"1.3.1\"\n"),
                (
                    "./zlib-1.3.1/src/adler32.c",
                    "int adler32(void) { return 0; }\n",
                ),
            ],
        );
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        safe_extract_tar_gz(
            archive.path(),
            dest.path(),
            SafeExtractOptions {
                strip_prefix: Some("zlib-1.3.1"),
                ..SafeExtractOptions::default()
            },
        )
        .unwrap();
        dest.child("zlib.h").assert(predicate::path::is_file());
        dest.child("src/adler32.c")
            .assert(predicate::path::is_file());
        dest.child("zlib-1.3.1").assert(predicate::path::missing());
    }

    #[test]
    fn strip_prefix_skips_the_prefix_directory_entry_itself() {
        // Archives commonly include a directory entry for the
        // prefix dir; stripping that entry must not produce an
        // empty target path or escape the destination.
        let dir = TempDir::new().unwrap();
        let archive = dir.child("zlib.tar.gz");
        let f = File::create(archive.path()).unwrap();
        let enc = GzEncoder::new(f, Compression::default());
        let mut builder = tar::Builder::new(enc);
        {
            let mut header = tar::Header::new_gnu();
            header.set_size(0);
            header.set_mode(0o755);
            header.set_entry_type(tar::EntryType::Directory);
            header.set_cksum();
            builder
                .append_data(&mut header, "zlib-1.3.1/", &mut std::io::Cursor::new(b""))
                .unwrap();
        }
        let body = b"ok\n";
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_cksum();
        builder
            .append_data(
                &mut header,
                "zlib-1.3.1/zlib.h",
                &mut std::io::Cursor::new(&body[..]),
            )
            .unwrap();
        let enc = builder.into_inner().unwrap();
        enc.finish().unwrap().flush().unwrap();

        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        safe_extract_tar_gz(
            archive.path(),
            dest.path(),
            SafeExtractOptions {
                strip_prefix: Some("zlib-1.3.1"),
                ..SafeExtractOptions::default()
            },
        )
        .unwrap();
        dest.child("zlib.h").assert(predicate::path::is_file());
    }

    #[test]
    fn strip_prefix_skips_bare_curdir_root_marker() {
        // GNU `tar` archives built from `.` typically begin with a
        // bare `./` directory entry.  The strip-prefix matcher must
        // treat that entry as a harmless root marker and skip it
        // before processing the real entries under the declared
        // prefix.
        let dir = TempDir::new().unwrap();
        let archive = dir.child("zlib.tar.gz");
        let f = File::create(archive.path()).unwrap();
        let enc = GzEncoder::new(f, Compression::default());
        let mut builder = tar::Builder::new(enc);
        {
            let mut header = tar::Header::new_gnu();
            header.set_size(0);
            header.set_mode(0o755);
            header.set_entry_type(tar::EntryType::Directory);
            header.set_cksum();
            builder
                .append_data(&mut header, "./", &mut std::io::Cursor::new(b""))
                .unwrap();
        }
        let body = b"ok\n";
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_cksum();
        builder
            .append_data(
                &mut header,
                "zlib-1.3.1/zlib.h",
                &mut std::io::Cursor::new(&body[..]),
            )
            .unwrap();
        let enc = builder.into_inner().unwrap();
        enc.finish().unwrap().flush().unwrap();

        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        safe_extract_tar_gz(
            archive.path(),
            dest.path(),
            SafeExtractOptions {
                strip_prefix: Some("zlib-1.3.1"),
                ..SafeExtractOptions::default()
            },
        )
        .unwrap();
        dest.child("zlib.h").assert(predicate::path::is_file());
    }

    #[test]
    fn strip_prefix_rejects_archive_without_matching_root() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("other.tar.gz");
        make_archive(archive.path(), &[("not-zlib/zlib.h", "// nope\n")]);
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_tar_gz(
            archive.path(),
            dest.path(),
            SafeExtractOptions {
                strip_prefix: Some("zlib-1.3.1"),
                ..SafeExtractOptions::default()
            },
        )
        .unwrap_err();
        assert_matches!(
            err,
            ArtifactError::MissingStripPrefix { ref strip_prefix } if strip_prefix == "zlib-1.3.1"
        );
    }

    #[test]
    fn strip_prefix_reports_missing_prefix_on_empty_archive() {
        // An archive holding only the tar end-of-archive marker has
        // no entry under the declared prefix.
        let dir = TempDir::new().unwrap();
        let archive = dir.child("empty.tar.gz");
        let f = File::create(archive.path()).unwrap();
        let enc = GzEncoder::new(f, Compression::default());
        let builder = tar::Builder::new(enc);
        let enc = builder.into_inner().unwrap();
        enc.finish().unwrap().flush().unwrap();

        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_tar_gz(
            archive.path(),
            dest.path(),
            SafeExtractOptions {
                strip_prefix: Some("zlib-1.3.1"),
                ..SafeExtractOptions::default()
            },
        )
        .unwrap_err();
        assert_matches!(
            err,
            ArtifactError::MissingStripPrefix { ref strip_prefix } if strip_prefix == "zlib-1.3.1"
        );
    }

    #[test]
    fn strip_prefix_keeps_path_safety_after_strip() {
        // `<prefix>/../escape.txt` must not escape `dest` when the
        // prefix is stripped.
        let dir = TempDir::new().unwrap();
        let archive = dir.child("bad.tar.gz");
        make_archive_with_raw_name(
            archive.path(),
            "zlib-1.3.1/../escape.txt",
            tar::EntryType::Regular,
            None,
            b"evil",
        );
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_tar_gz(
            archive.path(),
            dest.path(),
            SafeExtractOptions {
                strip_prefix: Some("zlib-1.3.1"),
                ..SafeExtractOptions::default()
            },
        )
        .unwrap_err();
        // The pre-strip path-safety check fires first because
        // the literal entry contains `..`.
        assert_matches!(err, ArtifactError::UnsafeArchiveEntry(_));
        dir.child("escape.txt").assert(predicate::path::missing());
    }

    /// Build a `.zip` containing the given `(path, body)` file
    /// entries.  Entries ending in `/` become directory records.
    fn make_zip(archive_path: &Path, entries: &[(&str, &str)]) {
        if let Some(parent) = archive_path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let f = File::create(archive_path).unwrap();
        let mut writer = zip::ZipWriter::new(f);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (rel_path, body) in entries {
            if rel_path.ends_with('/') {
                writer.add_directory(*rel_path, options).unwrap();
            } else {
                writer.start_file(*rel_path, options).unwrap();
                writer.write_all(body.as_bytes()).unwrap();
            }
        }
        writer.finish().unwrap().flush().unwrap();
    }

    #[test]
    fn zip_extracts_simple_archive() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("ok.zip");
        make_zip(
            archive.path(),
            &[
                ("miniz.h", "#define MZ_VERSION \"11.3.2\"\n"),
                ("examples/", ""),
                ("examples/example1.c", "int main(void) { return 0; }\n"),
            ],
        );
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        safe_extract_zip(archive.path(), dest.path(), SafeExtractOptions::default()).unwrap();
        dest.child("miniz.h").assert(predicate::path::is_file());
        dest.child("examples/example1.c")
            .assert(predicate::path::is_file());
    }

    #[test]
    fn zip_rejects_parent_dir_entry() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("bad.zip");
        make_zip(archive.path(), &[("../escape.txt", "evil")]);
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_zip(archive.path(), dest.path(), SafeExtractOptions::default())
            .unwrap_err();
        assert_matches!(err, ArtifactError::UnsafeArchiveEntry(_));
        dir.child("escape.txt").assert(predicate::path::missing());
    }

    #[test]
    fn zip_rejects_absolute_path_entry() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("bad.zip");
        make_zip(archive.path(), &[("/etc/passwd", "evil")]);
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_zip(archive.path(), dest.path(), SafeExtractOptions::default())
            .unwrap_err();
        assert_matches!(err, ArtifactError::UnsafeArchiveEntry(_));
    }

    #[test]
    fn zip_rejects_symlink_entry() {
        // A zip entry whose recorded Unix mode says "symlink" must be
        // refused like the tar equivalent, not written as a file.
        let dir = TempDir::new().unwrap();
        let archive = dir.child("bad.zip");
        let f = File::create(archive.path()).unwrap();
        let mut writer = zip::ZipWriter::new(f);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        writer.add_symlink("evil", "/etc/passwd", options).unwrap();
        writer.finish().unwrap().flush().unwrap();

        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_zip(archive.path(), dest.path(), SafeExtractOptions::default())
            .unwrap_err();
        assert_matches!(err, ArtifactError::UnsupportedArchiveEntry(_));
        dest.child("evil").assert(predicate::path::missing());
    }

    #[test]
    fn zip_rejects_entry_exceeding_per_entry_limit() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("bomb.zip");
        let body = "x".repeat(2048);
        make_zip(archive.path(), &[("cabin.toml", body.as_str())]);
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_zip_with_limits(
            archive.path(),
            dest.path(),
            small_limits(1024, 1_000_000, 1000),
            SafeExtractOptions::default(),
        )
        .unwrap_err();
        assert_matches!(err, ArtifactError::ArchiveEntryTooLarge { limit: 1024, .. });
        dest.child("cabin.toml").assert(predicate::path::missing());
    }

    #[test]
    fn zip_rejects_archive_exceeding_aggregate_size_limit() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("aggregate-bomb.zip");
        let body = "x".repeat(700);
        make_zip(
            archive.path(),
            &[("a.txt", body.as_str()), ("b.txt", body.as_str())],
        );
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_zip_with_limits(
            archive.path(),
            dest.path(),
            small_limits(1024, 1000, 1000),
            SafeExtractOptions::default(),
        )
        .unwrap_err();
        assert_matches!(err, ArtifactError::ArchiveTooLarge { limit: 1000 });
        dest.child("b.txt").assert(predicate::path::missing());
    }

    #[test]
    fn zip_rejects_archive_with_too_many_entries() {
        // The zip central directory states the count up front, so
        // the cap fires before any entry is materialized.
        let dir = TempDir::new().unwrap();
        let archive = dir.child("many.zip");
        make_zip(
            archive.path(),
            &[
                ("a.txt", "x"),
                ("b.txt", "x"),
                ("c.txt", "x"),
                ("d.txt", "x"),
            ],
        );
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_zip_with_limits(
            archive.path(),
            dest.path(),
            small_limits(1024, 1_000_000, 3),
            SafeExtractOptions::default(),
        )
        .unwrap_err();
        assert_matches!(err, ArtifactError::ArchiveTooManyEntries { limit: 3 });
        dest.child("a.txt").assert(predicate::path::missing());
    }

    #[test]
    fn zip_entry_count_cap_fires_before_central_directory_parse() {
        // A file with a valid EOCD record claiming an enormous entry
        // count but a garbage central directory: the pre-parse EOCD
        // scan must reject it as ArchiveTooManyEntries, proving the
        // cap fires before per-entry metadata is materialized (a
        // fall-through to the full parser would surface Extract for
        // the unreadable directory instead).
        let dir = TempDir::new().unwrap();
        let archive = dir.child("bomb.zip");
        let mut bytes = vec![0u8; 64];
        bytes.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06]); // EOCD signature
        bytes.extend_from_slice(&[0; 4]); // disk numbers
        bytes.extend_from_slice(&50_000u16.to_le_bytes()); // entries on this disk
        bytes.extend_from_slice(&50_000u16.to_le_bytes()); // total entries
        bytes.extend_from_slice(&[0; 10]); // cd size + cd offset + comment len
        fs::write(archive.path(), &bytes).unwrap();
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_zip(archive.path(), dest.path(), SafeExtractOptions::default())
            .unwrap_err();
        assert_matches!(err, ArtifactError::ArchiveTooManyEntries { .. });
    }

    #[test]
    fn zip_rejects_a_comment_holding_an_end_record_signature() {
        // The last end-record signature counts, one in the comment
        // included: here it declares more entries than the cap.
        let dir = TempDir::new().unwrap();
        let archive = dir.child("commented.zip");
        let f = File::create(archive.path()).unwrap();
        let mut writer = zip::ZipWriter::new(f);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        writer.start_file("ok.txt", options).unwrap();
        writer.write_all(b"fine\n").unwrap();
        let mut comment = vec![0x50, 0x4b, 0x05, 0x06];
        comment.extend_from_slice(&[0; 4]);
        comment.extend_from_slice(&50_000u16.to_le_bytes());
        comment.extend_from_slice(&50_000u16.to_le_bytes());
        comment.extend_from_slice(&[0; 10]);
        comment.extend_from_slice(b"trailing bytes");
        writer.set_raw_comment(comment.into()).unwrap();
        writer.finish().unwrap().flush().unwrap();

        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let result = safe_extract_zip(archive.path(), dest.path(), SafeExtractOptions::default());
        assert_matches!(result, Err(ArtifactError::ArchiveTooManyEntries { .. }));
    }

    /// CRC-32 (IEEE) of `data`, so hand-built zip entries pass the
    /// reader's checksum check without pulling in a crc dependency.
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    /// One stored (uncompressed) zip entry, described enough to
    /// hand-build a raw archive: the `uncompressed` field can lie
    /// about `data` to model a truncated entry.
    struct RawEntry<'a> {
        name: &'a str,
        data: &'a [u8],
        uncompressed: u32,
    }

    fn u16le(out: &mut Vec<u8>, v: usize) {
        out.extend_from_slice(&u16::try_from(v).unwrap().to_le_bytes());
    }
    fn u32le(out: &mut Vec<u8>, v: u32) {
        out.extend_from_slice(&v.to_le_bytes());
    }
    fn u32len(out: &mut Vec<u8>, v: usize) {
        u32le(out, u32::try_from(v).unwrap());
    }

    fn push_local_header(out: &mut Vec<u8>, entry: &RawEntry<'_>) -> usize {
        let offset = out.len();
        u32le(out, 0x0403_4b50); // local file header signature
        u16le(out, 20); // version needed
        u16le(out, 0); // flags
        u16le(out, 0); // stored
        u16le(out, 0); // mod time
        u16le(out, 0); // mod date
        u32le(out, crc32(entry.data));
        u32len(out, entry.data.len()); // compressed size
        u32le(out, entry.uncompressed); // uncompressed size (may lie)
        u16le(out, entry.name.len());
        u16le(out, 0); // extra length
        out.extend_from_slice(entry.name.as_bytes());
        out.extend_from_slice(entry.data);
        offset
    }

    fn push_central_header(out: &mut Vec<u8>, entry: &RawEntry<'_>, offset: usize) {
        u32le(out, 0x0201_4b50); // central directory signature
        u16le(out, 20); // version made by
        u16le(out, 20); // version needed
        u16le(out, 0); // flags
        u16le(out, 0); // stored
        u16le(out, 0); // mod time
        u16le(out, 0); // mod date
        u32le(out, crc32(entry.data));
        u32len(out, entry.data.len());
        u32le(out, entry.uncompressed);
        u16le(out, entry.name.len());
        u16le(out, 0); // extra
        u16le(out, 0); // comment
        u16le(out, 0); // disk number start
        u16le(out, 0); // internal attrs
        u32le(out, 0); // external attrs
        u32len(out, offset);
        out.extend_from_slice(entry.name.as_bytes());
    }

    /// Hand-build a raw stored `.zip`.  Lets tests construct archives
    /// the `zip` writer refuses to emit: duplicate names, or an entry
    /// whose header size disagrees with its bytes.
    fn raw_zip(entries: &[RawEntry<'_>]) -> Vec<u8> {
        let mut out = Vec::new();
        let offsets: Vec<usize> = entries
            .iter()
            .map(|entry| push_local_header(&mut out, entry))
            .collect();
        let cd_start = out.len();
        for (entry, offset) in entries.iter().zip(&offsets) {
            push_central_header(&mut out, entry, *offset);
        }
        push_end_record(&mut out, entries.len(), cd_start);
        out
    }

    fn push_end_record(out: &mut Vec<u8>, entries: usize, cd_start: usize) {
        let cd_size = out.len() - cd_start;
        u32le(out, 0x0605_4b50); // EOCD signature
        u16le(out, 0); // disk number
        u16le(out, 0); // disk with CD
        u16le(out, entries); // entries this disk
        u16le(out, entries); // total entries
        u32len(out, cd_size);
        u32len(out, cd_start);
        u16le(out, 0); // comment length
    }

    #[test]
    fn directories_implied_by_paths_are_capped_in_both_formats() {
        // Three entries, five directories.
        let entries = [("a/b/f", "x"), ("a/c/f", "x"), ("d/e/f", "x")];
        let dir = TempDir::new().unwrap();
        let tar = dir.child("deep.tar.gz");
        make_archive(tar.path(), &entries);
        let zip = dir.child("deep.zip");
        make_zip(zip.path(), &entries);
        for max in [5, 4] {
            let limits = small_limits(1024, 1024, max);
            let options = SafeExtractOptions::default();
            let tar_dest = dir.child(format!("tar{max}"));
            let zip_dest = dir.child(format!("zip{max}"));
            tar_dest.create_dir_all().unwrap();
            zip_dest.create_dir_all().unwrap();
            let results = [
                safe_extract_tar_gz_with_limits(tar.path(), tar_dest.path(), limits, options),
                safe_extract_zip_with_limits(zip.path(), zip_dest.path(), limits, options),
            ];
            for (result, dest) in results.into_iter().zip([tar_dest, zip_dest]) {
                if max == 5 {
                    result.unwrap();
                } else {
                    assert_matches!(
                        result,
                        Err(ArtifactError::ArchiveTooManyDirectories { limit: 4 })
                    );
                    dest.child("d").assert(predicate::path::missing());
                }
            }
        }
    }

    #[test]
    fn zip_rejects_records_that_share_file_data() {
        let entry = |name| RawEntry {
            name,
            data: b"shared",
            uncompressed: 6,
        };
        let entries = [entry("a.c"), entry("b.c")];
        // One local record, two central records naming it.
        let mut bytes = Vec::new();
        let offset = push_local_header(&mut bytes, &entries[0]);
        let cd_start = bytes.len();
        for entry in &entries {
            push_central_header(&mut bytes, entry, offset);
        }
        push_end_record(&mut bytes, entries.len(), cd_start);

        let dir = TempDir::new().unwrap();
        let archive = dir.child("shared.zip");
        fs::write(archive.path(), bytes).unwrap();
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_zip(archive.path(), dest.path(), SafeExtractOptions::default())
            .unwrap_err();
        assert_matches!(err, ArtifactError::ArchiveOverlappingEntries);
    }

    #[test]
    fn zip_central_directory_reads_are_capped_but_file_bodies_are_not() {
        let dir = TempDir::new().unwrap();
        let limits = ExtractLimits {
            max_zip_directory_bytes: 4096,
            ..ExtractLimits::default()
        };
        let extract = |archive: &Path, out: &str| {
            let dest = dir.child(out);
            dest.create_dir_all().unwrap();
            safe_extract_zip_with_limits(
                archive,
                dest.path(),
                limits,
                SafeExtractOptions::default(),
            )
        };

        // A short directory behind a body many times the cap.
        let body = vec![b'x'; 64 * 1024];
        let large = dir.child("large.zip");
        let entry = RawEntry {
            name: "a.c",
            data: &body,
            uncompressed: 64 * 1024,
        };
        fs::write(large.path(), raw_zip(&[entry])).unwrap();
        extract(large.path(), "large").unwrap();

        let names: Vec<String> = (0..100).map(|i| format!("{i}.c")).collect();
        let entries: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "")).collect();
        let many = dir.child("many.zip");
        make_zip(many.path(), &entries);
        assert_matches!(
            extract(many.path(), "many"),
            Err(ArtifactError::ArchiveDirectoryTooLarge { limit: 4096 })
        );
    }

    #[test]
    fn zip_rejects_an_end_record_its_directory_does_not_end_at() {
        let mut bytes = raw_zip(&[RawEntry {
            name: "a.c",
            data: b"x",
            uncompressed: 1,
        }]);
        // The same record again, so the directory ends one record
        // before the last one.
        let record = bytes[bytes.len() - 22..].to_vec();
        bytes.extend_from_slice(&record);

        let dir = TempDir::new().unwrap();
        let archive = dir.child("two.zip");
        fs::write(archive.path(), bytes).unwrap();
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let result = safe_extract_zip(archive.path(), dest.path(), SafeExtractOptions::default());
        assert_matches!(
            result,
            Err(ArtifactError::Extract { detail, .. }) if detail.contains("does not end")
        );
    }

    #[test]
    fn zip_extracts_when_the_end_record_holds_its_own_signature() {
        let entry = RawEntry {
            name: "a.c",
            data: b"x",
            uncompressed: 1,
        };
        let ending = |cd_start: usize| {
            let mut out = Vec::new();
            push_central_header(&mut out, &entry, 0);
            push_end_record(&mut out, 1, 0);
            let offset = out.len() - 6;
            out.truncate(offset);
            u32len(&mut out, cd_start);
            u16le(&mut out, 0);
            out
        };
        // The directory offset that reads `PK\x05\x06`.
        let at = 0x0605_4b50;
        for start in [at - 1, at, at + 1] {
            let read = end_record(&ending(start), start as u64, 1);
            assert_eq!(read, Ok((1, start as u64)));
        }

        // Zeros between the file and the directory stand for more files.
        let mut local = Vec::new();
        push_local_header(&mut local, &entry);
        let dir = TempDir::new().unwrap();
        let archive = dir.child("offset.zip");
        let mut file = File::create(archive.path()).unwrap();
        file.write_all(&local).unwrap();
        file.seek(io::SeekFrom::Start(at as u64)).unwrap();
        file.write_all(&ending(at)).unwrap();
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        safe_extract_zip(archive.path(), dest.path(), SafeExtractOptions::default()).unwrap();
        dest.child("a.c").assert("x");
    }

    #[test]
    fn zip_extracts_with_a_comment_prepended_bytes_or_a_zip_inside() {
        let entry = |name, data| RawEntry {
            name,
            data,
            uncompressed: 1,
        };
        let plain = raw_zip(&[entry("a.c", b"x")]);
        let mut commented = plain.clone();
        commented.truncate(commented.len() - 2);
        u16le(&mut commented, 7);
        commented.extend_from_slice(b"comment");
        let prepended = [&b"#!/bin/sh\n"[..], &plain].concat();
        let nested = raw_zip(&[RawEntry {
            name: "inner.zip",
            data: &plain,
            uncompressed: u32::try_from(plain.len()).unwrap(),
        }]);

        let dir = TempDir::new().unwrap();
        for (case, bytes) in [commented, prepended, nested].into_iter().enumerate() {
            let archive = dir.child(format!("{case}.zip"));
            fs::write(archive.path(), bytes).unwrap();
            let dest = dir.child(format!("out{case}"));
            dest.create_dir_all().unwrap();
            safe_extract_zip(archive.path(), dest.path(), SafeExtractOptions::default()).unwrap();
        }
    }

    #[test]
    fn zip_rejects_a_zip64_end_record() {
        let body = vec![b'x'; 8 * 1024];
        let entry = RawEntry {
            name: "a.c",
            data: &body,
            uncompressed: 8 * 1024,
        };
        // The total covers the file with 65 550 bytes behind it.
        let limits = small_limits(64 * 1024, 128 * 1024, 4);
        let dir = TempDir::new().unwrap();
        // The count the archive holds, then one over the entry cap;
        // the 16-bit count stays 1.  The last cases have bytes behind
        // the end record.
        for (case, count, trailing) in [(0, 1_u64, 0), (1, 150, 0), (2, 1, 4), (3, 1, 65_550)] {
            let mut bytes = Vec::new();
            let offset = push_local_header(&mut bytes, &entry);
            let cd_start = bytes.len();
            push_central_header(&mut bytes, &entry, offset);
            let zip64_start = bytes.len();
            u32le(&mut bytes, 0x0606_4b50); // ZIP64 end record
            bytes.extend_from_slice(&44_u64.to_le_bytes()); // size of the rest
            u16le(&mut bytes, 45); // version made by
            u16le(&mut bytes, 45); // version needed
            u32le(&mut bytes, 0); // disk number
            u32le(&mut bytes, 0); // disk with CD
            for value in [
                count,
                count,
                (zip64_start - cd_start) as u64,
                cd_start as u64,
            ] {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            u32le(&mut bytes, 0x0706_4b50); // ZIP64 locator
            u32le(&mut bytes, 0); // disk with the record
            bytes.extend_from_slice(&(zip64_start as u64).to_le_bytes());
            u32le(&mut bytes, 1); // total disks
            u32le(&mut bytes, 0x0605_4b50); // EOCD signature
            u16le(&mut bytes, 0); // disk number
            u16le(&mut bytes, 0); // disk with CD
            u16le(&mut bytes, 1); // entries this disk
            u16le(&mut bytes, 1); // total entries
            u32len(&mut bytes, zip64_start - cd_start);
            u32le(&mut bytes, u32::MAX); // offset: see the ZIP64 record
            u16le(&mut bytes, 0); // comment length
            bytes.resize(bytes.len() + trailing, 0);

            let archive = dir.child(format!("{case}.zip"));
            fs::write(archive.path(), bytes).unwrap();
            let dest = dir.child(format!("out{case}"));
            dest.create_dir_all().unwrap();
            let result = safe_extract_zip_with_limits(
                archive.path(),
                dest.path(),
                limits,
                SafeExtractOptions::default(),
            );
            assert_matches!(result, Err(ArtifactError::ArchiveZip64), "case {case}");
        }
    }

    #[test]
    fn zip_rejects_duplicate_named_records() {
        // The `zip` writer refuses to emit two records with one name,
        // so hand-build the archive.  The parser deduplicates them into
        // a single `IndexMap` entry ("last wins"); its duplicate-name
        // flag still reports the second record it dropped.
        let dir = TempDir::new().unwrap();
        let archive = dir.child("dup.zip");
        let bytes = raw_zip(&[
            RawEntry {
                name: "cabin.toml",
                data: b"honest",
                uncompressed: 6,
            },
            RawEntry {
                name: "cabin.toml",
                data: b"evil!!",
                uncompressed: 6,
            },
        ]);
        fs::write(archive.path(), &bytes).unwrap();
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_zip(archive.path(), dest.path(), SafeExtractOptions::default())
            .unwrap_err();
        assert_matches!(err, ArtifactError::ArchiveDuplicateNames);
        dest.child("cabin.toml").assert(predicate::path::missing());

        // The classic bypass: bytes appended after the EOCD defeat a
        // naive "comment reaches EOF" tail scan, yet the `zip` crate
        // still finds the record and opens the archive.  The check reads
        // the crate's own parse of the directory it extracts, so the
        // duplicate is still caught for any tail the crate tolerates
        // (zip 9 refuses an EOCD more than 64 KiB from EOF outright).
        let mut appended = bytes.clone();
        appended.extend(std::iter::repeat_n(0u8, 60_000));
        let archive2 = dir.child("appended.zip");
        fs::write(archive2.path(), &appended).unwrap();
        let dest2 = dir.child("out2");
        dest2.create_dir_all().unwrap();
        let err = safe_extract_zip(archive2.path(), dest2.path(), SafeExtractOptions::default())
            .unwrap_err();
        assert_matches!(
            err,
            ArtifactError::ArchiveDuplicateNames,
            "appended-byte duplicate slipped through: {err:?}"
        );
        dest2.child("cabin.toml").assert(predicate::path::missing());
    }

    #[test]
    fn zip_rejects_an_entry_whose_header_size_overstates_its_bytes() {
        // A stored entry whose header claims more bytes than it holds:
        // the tar side refuses this, and so must the zip side, rather
        // than write a silently truncated file.
        let dir = TempDir::new().unwrap();
        let archive = dir.child("short.zip");
        let bytes = raw_zip(&[RawEntry {
            name: "cabin.toml",
            data: b"short",
            uncompressed: 4096,
        }]);
        fs::write(archive.path(), &bytes).unwrap();
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_zip(archive.path(), dest.path(), SafeExtractOptions::default())
            .unwrap_err();
        assert_matches!(
            err,
            ArtifactError::ArchiveEntryTruncated { expected: 4096, .. }
        );
        dest.child("cabin.toml").assert(predicate::path::missing());
    }

    #[test]
    fn zip_rejects_an_over_large_archive_file() {
        // The archive-file cap bounds the central-directory memory
        // the parser allocates before any per-entry check runs.
        let dir = TempDir::new().unwrap();
        let archive = dir.child("big.zip");
        make_zip(archive.path(), &[("cabin.toml", "x")]);
        let limits = ExtractLimits {
            max_total_bytes: 8,
            ..ExtractLimits::default()
        };
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_zip_with_limits(
            archive.path(),
            dest.path(),
            limits,
            SafeExtractOptions::default(),
        )
        .unwrap_err();
        assert_matches!(err, ArtifactError::ArchiveFileTooLarge { limit: 8, .. });
    }

    #[test]
    fn zip_garbage_bytes_surface_extract_error() {
        // No EOCD anywhere: the pre-check finds nothing and the full
        // parser reports the malformed archive.
        let dir = TempDir::new().unwrap();
        let archive = dir.child("garbage.zip");
        fs::write(archive.path(), b"not a zip at all").unwrap();
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_zip(archive.path(), dest.path(), SafeExtractOptions::default())
            .unwrap_err();
        assert_matches!(err, ArtifactError::Extract { .. });
    }

    #[test]
    fn zip_strip_prefix_removes_leading_dir() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("miniz.zip");
        make_zip(
            archive.path(),
            &[
                ("miniz-3.1.2/miniz.h", "#define MZ_VERSION\n"),
                ("miniz-3.1.2/miniz.c", "int mz(void) { return 0; }\n"),
            ],
        );
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        safe_extract_zip(
            archive.path(),
            dest.path(),
            SafeExtractOptions {
                strip_prefix: Some("miniz-3.1.2"),
                ..SafeExtractOptions::default()
            },
        )
        .unwrap();
        dest.child("miniz.h").assert(predicate::path::is_file());
        dest.child("miniz.c").assert(predicate::path::is_file());
        dest.child("miniz-3.1.2").assert(predicate::path::missing());
    }

    /// The file-vs-parent-directory conflict, exercised through the
    /// same `TargetTree::claim` call the tar path uses.  (Two records
    /// with an *identical* name are caught earlier, by the
    /// duplicate-name check - see `zip_rejects_duplicate_named_records`.)
    #[test]
    fn zip_rejects_a_file_used_as_a_parent_directory() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("conflict.zip");
        make_zip(archive.path(), &[("src", "x"), ("src/main.cc", "y")]);
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_zip(archive.path(), dest.path(), SafeExtractOptions::default())
            .unwrap_err();
        assert_matches!(
            err,
            ArtifactError::ConflictingArchiveEntry { ref conflict, .. } if conflict == "src"
        );
    }

    #[test]
    fn zip_rejects_over_long_entry_paths() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("long.zip");
        let long = format!("{}.h", "a".repeat(400));
        make_zip(archive.path(), &[(long.as_str(), "x")]);
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_zip(archive.path(), dest.path(), SafeExtractOptions::default())
            .unwrap_err();
        match err {
            ArtifactError::ArchiveEntryPathTooLong { path, limit } => {
                assert_eq!(limit, MAX_PATH_BYTES);
                assert!(path.len() <= 70, "diagnostic path not truncated: {path}");
            }
            other => panic!("expected ArchiveEntryPathTooLong, got {other:?}"),
        }
    }

    #[test]
    fn tar_stream_cap_includes_the_header_and_cleans_up_a_partial_file() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("pkg.tar.gz");
        let body = "x".repeat(1024);
        make_archive(archive.path(), &[("a.c", &body)]);
        let limits = ExtractLimits {
            ratio: 1,
            ratio_floor_bytes: 1024,
            ..small_limits(1024, 1024, 1)
        };
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_tar_gz_with_limits(
            archive.path(),
            dest.path(),
            limits,
            SafeExtractOptions::default(),
        )
        .unwrap_err();
        assert_matches!(err, ArtifactError::ArchiveStreamTooLarge { cap: 1024 });
        dest.child("a.c").assert(predicate::path::missing());
    }

    /// The tar reader needs no end-of-archive blocks.
    #[test]
    fn a_tarball_may_end_at_the_stream_cap() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("pkg.tar.gz");
        let mut tar = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(1024);
        tar.append_data(&mut header, "a.c", &[b'x'; 1024][..])
            .unwrap();
        let bytes = tar.into_inner().unwrap();
        let mut gz = GzEncoder::new(File::create(&archive).unwrap(), Compression::default());
        gz.write_all(&bytes[..1536]).unwrap();
        gz.finish().unwrap();
        let extract = |cap| {
            let limits = ExtractLimits {
                ratio: 1,
                ratio_floor_bytes: cap,
                ..small_limits(1024, 1024, 1)
            };
            let dest = dir.child(cap.to_string());
            dest.create_dir_all().unwrap();
            let options = SafeExtractOptions::default();
            safe_extract_tar_gz_with_limits(archive.path(), dest.path(), limits, options)
        };
        extract(1536).unwrap();
        assert_matches!(
            extract(1535),
            Err(ArtifactError::ArchiveStreamTooLarge { cap: 1535 })
        );
    }

    #[test]
    fn metadata_after_a_file_is_capped() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("a.tar.gz");
        let limits = small_limits(1 << 20, 1 << 20, 2);
        let long = "n".repeat(usize::try_from(limits.metadata_cap()).unwrap());
        make_archive(archive.path(), &[("a.c", "x"), (&long, "x")]);
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_tar_gz_with_limits(
            archive.path(),
            dest.path(),
            limits,
            SafeExtractOptions::default(),
        )
        .unwrap_err();
        assert_matches!(err, ArtifactError::ArchiveMetadataTooLarge { limit: 8192 });
    }

    #[test]
    fn zip_aggregate_cap_scales_down_with_the_compressed_size() {
        // The zip side has no whole-stream cap, so the aggregate cap
        // is scaled to the same compressed-size-derived value the tar
        // side uses.  With a 1x ratio and no floor, a highly
        // compressible zip cannot write far more than it shipped.
        let dir = TempDir::new().unwrap();
        let archive = dir.child("bomb.zip");
        let body = "x".repeat(100_000);
        make_zip(archive.path(), &[("bomb.bin", body.as_str())]);
        let limits = ExtractLimits {
            ratio: 1,
            ratio_floor_bytes: 0,
            ..ExtractLimits::default()
        };
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_zip_with_limits(
            archive.path(),
            dest.path(),
            limits,
            SafeExtractOptions::default(),
        )
        .unwrap_err();
        let compressed = fs::metadata(archive.path()).unwrap().len();
        assert_matches!(err, ArtifactError::ArchiveTooLarge { limit } if limit == compressed);
        dest.child("bomb.bin").assert(predicate::path::missing());
    }

    #[test]
    fn zip_strip_prefix_rejects_archive_without_matching_root() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("other.zip");
        make_zip(archive.path(), &[("not-miniz/miniz.h", "// nope\n")]);
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let err = safe_extract_zip(
            archive.path(),
            dest.path(),
            SafeExtractOptions {
                strip_prefix: Some("miniz-3.1.2"),
                ..SafeExtractOptions::default()
            },
        )
        .unwrap_err();
        assert_matches!(
            err,
            ArtifactError::MissingStripPrefix { ref strip_prefix } if strip_prefix == "miniz-3.1.2"
        );
    }

    #[test]
    fn validate_extracted_rejects_version_mismatch() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[package]
name = "fmt"
version = "10.1.0"
"#,
            )
            .unwrap();
        let err = validate_extracted(dir.path(), &pkg("fmt"), &ver("10.2.1")).unwrap_err();
        assert_matches!(err, ArtifactError::ManifestMismatch { .. });
    }

    #[test]
    fn validate_extracted_rejects_an_inherited_field() {
        let dir = TempDir::new().unwrap();
        for (fields, inherited) in [
            ("version.workspace = true", "version"),
            ("version = \"10.2.1\"\nlicense.workspace = true", "license"),
            (
                "version = \"10.2.1\"\nrepository.workspace = true",
                "repository",
            ),
        ] {
            dir.child("cabin.toml")
                .write_str(&format!("[package]\nname = \"fmt\"\n{fields}\n"))
                .unwrap();
            let err = validate_extracted(dir.path(), &pkg("fmt"), &ver("10.2.1")).unwrap_err();
            assert_matches!(
                err,
                ArtifactError::ManifestInheritsField { field, .. } if field == inherited
            );
        }
    }
}
