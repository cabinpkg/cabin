use std::cell::Cell;
use std::fs::{self, File};
use std::io::{self, Read, Seek as _};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use cabin_core::PackageName;
use cabin_core::upstream::collision_fold;
use cabin_package::archive::{MAX_ENTRIES, MAX_PATH_BYTES};
use vstd::prelude::*;

use crate::error::ArtifactError;

#[verus_verify]
mod budget;
#[verus_verify]
mod end_record;
#[verus_verify]
mod path;
#[cfg(verus_only)]
pub mod plain;
#[verus_verify]
mod plan;
#[verus_verify]
mod tree;
use budget::{Budget, CapExceeded, at_most, next_header};
use end_record::{EndRecordError, LISTING_SIG, end_record};
use path::PathError;
use plan::{Extraction, Kind, Refusal, zip_kind};
use tree::ClaimError;

/// Maximum decompressed bytes Cabin will write for a single archive
/// entry.  Single source files larger than 256 MiB do not occur in
/// any C/C++ package this tool is expected to ingest; the cap
/// refuses an entry whose tiny compressed payload expands to a huge
/// size (a "decompression bomb").
#[verus_verify]
pub const MAX_ENTRY_BYTES: u64 = 256 * 1024 * 1024;

/// Maximum aggregate decompressed bytes Cabin will write across
/// every entry in one archive.  Even with the per-entry cap, an
/// attacker could ship thousands of max-size entries to fill the
/// user's disk; the aggregate cap bounds total damage to ~1 GiB.
#[verus_verify]
pub const MAX_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;

/// Maximum bytes the zip parser may read to locate and parse a
/// central directory.  It builds a value per extra field, so it holds
/// many times those bytes in memory.  A record at the path cap with
/// its usual extra fields is under 512 bytes, about 5 MiB over the
/// whole entry cap.
#[verus_verify]
const MAX_ZIP_DIRECTORY_BYTES: u64 = 10 * 1024 * 1024;

/// Maximum decompressed bytes the whole gzip stream may produce per
/// compressed byte (see `ExtractLimits::stream_cap`).  Source
/// archives gzip at single-digit ratios; 32x leaves wide margin for
/// unusually compressible trees while still refusing a small
/// download that inflates toward the absolute cap.  It may not be
/// below the registry verifier's default ratio: the proof that the
/// client extracts what verifies (`scan/client.rs` in
/// `cabin-registry-verify`) needs that.
#[verus_verify]
pub const MAX_DECOMPRESSION_RATIO: u64 = 32;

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
/// write.  For the same proof as [`MAX_DECOMPRESSION_RATIO`], it may
/// not be below the verifier's default floor.
#[verus_verify]
pub const RATIO_FLOOR_BYTES: u64 = 64 * 1024 * 1024;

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

verus! {

impl ExtractLimits {
    /// The production values.
    pub closed spec fn shipped() -> Self {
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

} // verus!

#[verus_verify]
impl Default for ExtractLimits {
    #[verus_spec(limits => ensures limits == ExtractLimits::shipped())]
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

    /// The limits for a zip of `compressed_size` bytes, or `None` for one
    /// that is itself over the aggregate cap: it is already downloaded and
    /// its SHA-256 verified, so that ceiling is a generous bound.  It does
    /// not bound the parser's memory; [`DirectoryReader`] does.
    #[verus_spec(limits => ensures limits == plan::for_zip(self, compressed_size as int))]
    fn for_zip(self, compressed_size: u64) -> Option<Self> {
        if compressed_size > self.max_total_bytes {
            return None;
        }
        let max_total_bytes = self.stream_cap(compressed_size).min(self.max_total_bytes);
        Some(ExtractLimits {
            max_total_bytes,
            ..self
        })
    }
}

/// Runs `body`, which reads the contents of a file.  The metadata phase
/// is back afterwards, including on the error path.
fn in_body<T>(budget: &Cell<Budget>, body: impl FnOnce() -> T) -> T {
    let phase = |in_body| {
        budget.set(Budget {
            in_body,
            ..budget.get()
        });
    };
    phase(true);
    let out = body();
    phase(false);
    out
}

/// A reader that refuses to produce more bytes than its [`Budget`]
/// allows.  The budget is shared with the extraction loop, which knows
/// whether the tar reader is in a file body: the one place where tar
/// bytes flow straight to disk instead of into memory.  Unlike
/// [`io::Take`], crossing a cap is an error (recorded on the budget so
/// the caller can tell a bomb from a corrupt stream), not a silent
/// EOF - a truncated tar must never pass as a complete one.
struct CappedReader<R> {
    inner: R,
    budget: Rc<Cell<Budget>>,
}

impl<R: Read> Read for CappedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let budget = self.budget.get();
        let allowed = budget.allowance(buf.len());
        if allowed == 0 {
            // At a cap: only a clean EOF may follow.  Probe one byte
            // to tell the two apart.
            if self.inner.read(&mut [0])? == 0 {
                return Ok(0);
            }
            self.budget.set(budget.overrun());
            return Err(io::Error::other("decompressed size cap exceeded"));
        }
        let read = self.inner.read(&mut buf[..allowed])?;
        self.budget.set(budget.charge(read));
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
        let allowed = at_most(remaining, buf.len());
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
/// `Default` strips no prefix and sets none of the `skip_*` options.
#[derive(Debug, Clone, Copy, Default)]
#[verus_verify]
pub struct SafeExtractOptions<'a> {
    /// If `Some`, every archive entry must start with this single
    /// directory component; the component is stripped before the
    /// path is joined into `dest`.  The path-safety rules cover the
    /// path as the archive has it, so a malicious archive that ships
    /// `<prefix>/../escape` is rejected.
    ///
    /// An entry that does not begin with `strip_prefix`, or an
    /// archive with no entry that does, produces
    /// [`ArtifactError::MissingStripPrefix`].  An entry for the root of
    /// the archive itself (`./`) needs no prefix.
    pub strip_prefix: Option<&'a str>,
    /// If `true`, symlink entries are silently skipped instead of
    /// failing the extraction.  Nothing is ever materialized on
    /// disk for a skipped entry, so the traversal-safety posture
    /// is unchanged; the option only decides between "refuse the
    /// whole archive" (default, right for Cabin-produced package
    /// archives, which never contain symlinks) and "extract
    /// everything else" (used for upstream archives, which may hold
    /// a convenience symlink such as uthash's `include -> src`).
    /// Every other special entry type (hard links, devices, fifos,
    /// ...) is still rejected.
    pub skip_symlinks: bool,
    /// If `true`, an entry is skipped when its path, or a directory
    /// above it, differs from an earlier entry's only in letter case
    /// or Unicode normalization: the first spelling is the one
    /// extracted.  A filesystem that ignores case writes such an entry
    /// over the earlier one, and one that respects case writes it
    /// beside it, so the default extracts a different tree on each.
    /// For an archive whose tree has to come out the same on every
    /// host, as those of a recipe and of its upstream do: a registry
    /// verifies that tree on one host and users rebuild it on others.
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
/// an unsafe or over-long entry path is rejected before the optional
/// prefix strip, and a second file for one destination after it;
/// only regular files and directories are accepted
/// (a zip entry whose recorded Unix mode is a symlink is refused unless
/// [`SafeExtractOptions::skip_symlinks`] is set, and one of any other
/// non-file, non-directory type always is), and the same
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
/// Mirrors [`safe_extract_tar_gz`].  Returns [`ArtifactError::Io`] when
/// `archive` cannot be opened, Cabin's own check of it before the zip
/// library opens it cannot read it, a file or directory cannot be created,
/// or the contents of an entry cannot be read or written, and
/// [`ArtifactError::Extract`] when that check refuses the end record for a
/// reason without a variant of its own, the zip library cannot read or parse
/// the archive, or an entry is encrypted.  The same
/// `UnsafeArchiveEntry` / `ArchiveEntryPathTooLong` /
/// `DuplicateArchiveEntry` / `ConflictingArchiveEntry` /
/// `UnsupportedArchiveEntry` / `ArchiveEntryTruncated` /
/// `ArchiveEntryTooLarge` / `ArchiveTooLarge` /
/// `ArchiveTooManyEntries` / `ArchiveTooManyDirectories` /
/// `MissingStripPrefix` rejections apply;
/// additionally [`ArtifactError::ArchiveFileTooLarge`] when the
/// archive file itself exceeds the aggregate cap,
/// [`ArtifactError::ArchiveDirectoryTooLarge`] when the central
/// directory is over its cap, [`ArtifactError::ArchiveZip64`] for a
/// ZIP64 end record,
/// [`ArtifactError::ArchiveDuplicateNames`] when two central-directory
/// records share a name, and
/// [`ArtifactError::ArchiveOverlappingEntries`] when two share file
/// data or the file data of one reaches into the central directory.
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
    let Some(limits) = limits.for_zip(compressed_size) else {
        return Err(ArtifactError::ArchiveFileTooLarge {
            size: compressed_size,
            limit: limits.max_total_bytes,
        });
    };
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
    let refuse = |refusal, name: &str| refused(refusal, name, limits, options);
    let mut extraction = Extraction::new(options, limits);
    extraction
        .count(zip.len())
        .map_err(|refusal| refuse(refusal, ""))?;

    // The `zip` crate keys entries by raw name, collapsing duplicate
    // records "last wins" before the extraction below could see them - the
    // zip alias that lets one set of bytes be inspected while another is
    // extracted.
    if zip.has_duplicate_names() {
        return Err(ArtifactError::ArchiveDuplicateNames);
    }
    // Every entry inflates its own range of the file, so records that
    // share one repeat its work without crossing a byte cap.  Sorts
    // the ranges, after the entry cap above.
    if zip.has_overlapping_files().map_err(extract_err)? {
        return Err(ArtifactError::ArchiveOverlappingEntries);
    }
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).map_err(extract_err)?;
        let display = entry.name().map_err(extract_err)?.into_owned();
        // Zip has no first-class entry-type field; the Unix mode bits
        // travel in the external attributes when the archive was
        // produced on a Unix host.
        let kind = zip_kind(entry.unix_mode(), entry.is_dir());
        let path = extraction
            .enter(&display, kind, true, collision_fold)
            .map_err(|refusal| refuse(refusal, &display))?;
        if let Some(path) = path {
            let declared = entry.size();
            let target = dest.join(path);
            write_entry(
                &mut extraction,
                &mut entry,
                kind,
                declared,
                &target,
                |refusal| refuse(refusal, &display),
            )?;
        }
    }
    extraction.finish().map_err(|refusal| refuse(refusal, ""))
}

/// How many of the last bytes of a zip may hold its end record.  Wider than
/// the parser's search, so both see the same last record.
#[verus_verify]
const WINDOW: u64 = 128 * 1024;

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
        if u32::from_le_bytes(signature) != LISTING_SIG {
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

/// [`safe_extract_zip`] with the default options, for the archive of a
/// package with sources of its own (`docs/artifacts.md`, "Source archive
/// format").  A recipe's archive needs
/// [`SafeExtractOptions::skip_case_collisions`].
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
/// Fail-closed rules, stated for the default options; for what another
/// option changes, see [`SafeExtractOptions`]:
/// - reject entries with absolute paths, or with a component that is
///   not a portable name ([`cabin_fs::path`]), such as `..`.  Empty and
///   `.` components do not count, but without a prefix to strip a file's
///   name may not end in one.  An entry with an empty name is left out;
/// - reject entry paths longer than a fixed byte cap (which also
///   bounds nesting depth), any two entries that resolve to the same
///   destination, unless both are directories (a duplicate would
///   silently "last-win"), and a path that would be both a file and a
///   directory.  An entry that is left out has no destination;
/// - reject long-name and PAX records that have more than one
///   reading, and a size on anything but a file;
/// - accept only `Regular` files and `Directory` entries, and skip a PAX
///   global header, which names no file.  Every other tar entry type
///   (symlinks, hard links, char/block devices, fifos, sparse, etc.) is
///   rejected;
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
/// - when [`SafeExtractOptions::strip_prefix`] is set, require that
///   prefix, once the whole path is known to be safe.
///
/// The rules are lexical by design: no destination ever needs
/// `fs::canonicalize`, because nothing that could redirect a path
/// (a symlink, a hard link) is ever materialized, so a validated
/// destination under `dest` cannot be re-pointed elsewhere.
/// Callers are expected to extract into a directory they created
/// empty.
///
/// # Errors
/// Returns [`ArtifactError::Io`] if `archive` cannot be opened, a file or
/// directory cannot be created, or the contents of a regular file cannot be
/// read or written, and [`ArtifactError::Extract`] if the gzip/tar stream
/// cannot be read at another place before the tar terminator, as in a PAX
/// record.
/// Returns [`ArtifactError::UnsafeArchiveEntry`] for entries that are
/// absolute, contain `..`, or escape `dest`;
/// [`ArtifactError::AmbiguousArchiveEntry`] for a record or a size that
/// the rules above refuse, unless the tar reader refuses it first with an
/// [`ArtifactError::Extract`];
/// [`ArtifactError::ArchiveEntryPathTooLong`] for an over-long entry
/// path; [`ArtifactError::DuplicateArchiveEntry`] for a non-directory entry
/// at the destination of an earlier file;
/// [`ArtifactError::ConflictingArchiveEntry`] for a destination that is a
/// directory for one entry and not for another;
/// [`ArtifactError::UnsupportedArchiveEntry`] for an entry refused for
/// its type, which is neither a regular file's nor a directory's;
/// [`ArtifactError::ArchiveEntryTruncated`] for an extracted file shorter
/// than its declared size: that of the PAX `size` record read for it, or of
/// its header if there is none;
/// [`ArtifactError::ArchiveEntryTooLarge`],
/// [`ArtifactError::ArchiveTooLarge`],
/// [`ArtifactError::ArchiveTooManyEntries`], or
/// [`ArtifactError::ArchiveTooManyDirectories`] when the per-entry,
/// aggregate, entry-count, or directory-count cap is exceeded;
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
    let budget = Rc::new(Cell::new(Budget {
        stream: cap,
        metadata: metadata_cap,
        in_body: false,
        exceeded: None,
    }));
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
    match budget.get().exceeded {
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
    budget: &Cell<Budget>,
) -> Result<(), ArtifactError> {
    let entries = tar.entries().map_err(|source| ArtifactError::Extract {
        path: archive.to_path_buf(),
        detail: source.to_string(),
    })?;

    let refuse = |refusal, name: &str| refused(refusal, name, limits, options);
    let mut extraction = Extraction::new(options, limits);
    // Where the next entry's own header starts if no long-name or PAX
    // record precedes it.
    let mut undecorated_at = 0;

    for entry_result in entries {
        extraction.count(1).map_err(|refusal| refuse(refusal, ""))?;

        let mut entry = entry_result.map_err(|source| ArtifactError::Extract {
            path: archive.to_path_buf(),
            detail: source.to_string(),
        })?;
        let entry_kind = entry.header().entry_type();
        let decorated = entry.raw_header_position() != undecorated_at;
        undecorated_at = next_header(entry.raw_file_position(), entry.size());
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

        // No package can hold a name that is not UTF-8.
        let Some(name) = entry_path.to_str() else {
            return Err(ArtifactError::UnsafeArchiveEntry(display));
        };
        let kind = match entry_kind {
            tar::EntryType::Regular => Kind::File,
            tar::EntryType::Directory => Kind::Directory,
            tar::EntryType::Symlink => Kind::Symlink,
            _ => Kind::Other,
        };
        let path = extraction
            .enter(name, kind, false, collision_fold)
            .map_err(|refusal| refuse(refusal, &display))?;
        let Some(path) = path else {
            // Only a file has a body, by `check_headers`: read past it as
            // the file bytes it is, not as tar metadata.
            in_body(budget, || io::copy(&mut entry, &mut io::sink())).map_err(|source| {
                ArtifactError::Io {
                    path: archive.to_path_buf(),
                    source,
                }
            })?;
            continue;
        };
        // `Entry::size` is the *effective* size: it honors a PAX `size`
        // record, which `header().size()` does not.
        let declared = entry.size();
        let target = dest.join(path);
        // Only the file's own bytes stream straight to disk; everything
        // else the tar reader pulls is metadata it buffers in memory, and
        // is charged accordingly.
        in_body(budget, || {
            write_entry(
                &mut extraction,
                &mut entry,
                kind,
                declared,
                &target,
                |refusal| refuse(refusal, &display),
            )
        })?;
    }
    extraction.finish().map_err(|refusal| refuse(refusal, ""))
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

/// The error for the entry that the archive calls `name`.
fn refused(
    refusal: Refusal,
    name: &str,
    limits: ExtractLimits,
    options: SafeExtractOptions<'_>,
) -> ArtifactError {
    let path = name.to_owned();
    match refusal {
        Refusal::TooManyEntries => ArtifactError::ArchiveTooManyEntries {
            limit: limits.max_entries,
        },
        Refusal::PathTooLong => ArtifactError::ArchiveEntryPathTooLong {
            path: truncate_for_display(name.as_bytes()),
            limit: limits.max_path_bytes,
        },
        Refusal::Unsupported => ArtifactError::UnsupportedArchiveEntry(path),
        Refusal::Path(PathError::Unsafe) => ArtifactError::UnsafeArchiveEntry(path),
        Refusal::Path(PathError::MissingPrefix) => ArtifactError::MissingStripPrefix {
            strip_prefix: options.strip_prefix.unwrap_or_default().to_owned(),
        },
        Refusal::Claim(ClaimError::Conflict(conflict)) => {
            ArtifactError::ConflictingArchiveEntry { path, conflict }
        }
        Refusal::Claim(ClaimError::Duplicate) => ArtifactError::DuplicateArchiveEntry(path),
        Refusal::Claim(ClaimError::TooManyDirectories) => {
            ArtifactError::ArchiveTooManyDirectories {
                limit: limits.max_entries,
            }
        }
        Refusal::EntryTooLarge => ArtifactError::ArchiveEntryTooLarge {
            path,
            limit: limits.max_entry_bytes,
        },
        Refusal::ArchiveTooLarge => ArtifactError::ArchiveTooLarge {
            limit: limits.max_total_bytes,
        },
        Refusal::Truncated { declared, written } => ArtifactError::ArchiveEntryTruncated {
            path,
            expected: declared,
            actual: written,
        },
    }
}

/// Makes the directory `target`, or the file `target` from `reader`, whose
/// length the archive `declared`.  The limits hold for the bytes that are
/// actually read.  A file that fails is removed.
fn write_entry<R: Read>(
    extraction: &mut Extraction<'_>,
    reader: &mut R,
    kind: Kind,
    declared: u64,
    target: &Path,
    refuse: impl Fn(Refusal) -> ArtifactError,
) -> Result<(), ArtifactError> {
    let io_error = |path: &Path, source| ArtifactError::Io {
        path: path.to_path_buf(),
        source,
    };
    if kind == Kind::Directory {
        return fs::create_dir_all(target).map_err(|source| io_error(target, source));
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|source| io_error(parent, source))?;
    }
    let mut out = File::create(target).map_err(|source| io_error(target, source))?;
    let result = io::copy(&mut reader.take(extraction.read_limit()), &mut out)
        .map_err(|source| io_error(target, source))
        .and_then(|written| extraction.write(written, declared).map_err(refuse));
    if result.is_err() {
        drop(out);
        let _ = fs::remove_file(target);
    }
    result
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

    /// The numbers are those of `docs/package-format.md`.
    #[test]
    fn the_default_limits_are_the_documented_ones() {
        const MIB: u64 = 1024 * 1024;
        let limits = ExtractLimits::default();
        assert_eq!(limits.max_path_bytes, 256);
        assert_eq!(limits.max_entries, 10_000);
        assert_eq!(limits.max_entry_bytes, 256 * MIB);
        assert_eq!(limits.max_total_bytes, 1024 * MIB);
        assert_eq!(limits.max_zip_directory_bytes, 10 * MIB);
        let framing = 10_000 * 4096;
        assert_eq!(limits.metadata_cap(), framing);
        // The floor holds up to 2 MiB, and the ceiling from 34 834 432 bytes.
        let ceiling = 1024 * MIB + framing;
        for (compressed, cap) in [
            (0, 64 * MIB),
            (2 * MIB, 64 * MIB),
            (2 * MIB + 1, 64 * MIB + 32),
            (34_834_431, ceiling - 32),
            (34_834_432, ceiling),
            (34_834_433, ceiling),
        ] {
            assert_eq!(limits.stream_cap(compressed), cap, "{compressed}");
        }
    }

    /// A reader that always fails.
    struct Broken;

    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
    }

    #[test]
    fn a_capped_reader_charges_what_it_got_and_names_the_cap_it_crossed() {
        // The caps, whether a file is read, what five bytes leave of the
        // caps, and the one that is reported for a sixth byte: where it
        // crosses both, that of the stream.
        for (stream, metadata, in_body, left, crossed) in [
            (5, 9, false, (0, 4), CapExceeded::Stream),
            (9, 5, false, (4, 0), CapExceeded::Metadata),
            (5, 5, false, (0, 0), CapExceeded::Stream),
            (5, 2, true, (0, 2), CapExceeded::Stream),
        ] {
            let budget = Rc::new(Cell::new(Budget {
                stream,
                metadata,
                in_body,
                exceeded: None,
            }));
            let mut reader = CappedReader {
                inner: b"abc".as_slice().chain(b"def".as_slice()),
                budget: Rc::clone(&budget),
            };
            let mut buf = [0; 8];
            // Each time fewer bytes than the buffer has room for.
            let mut read = Vec::new();
            while read.len() < 5 {
                let count = reader.read(&mut buf).unwrap();
                assert_ne!(count, 0);
                read.extend_from_slice(&buf[..count]);
            }
            assert_eq!(read, b"abcde");
            assert_eq!((budget.get().stream, budget.get().metadata), left);

            assert_eq!(reader.read(&mut []).unwrap(), 0);
            assert_eq!(*reader.inner.get_ref().1, *b"f");
            assert_eq!(budget.get().exceeded, None);

            reader.read(&mut buf).unwrap_err();
            assert_eq!(budget.get().exceeded, Some(crossed));
        }
    }

    #[test]
    fn a_capped_reader_with_nothing_left_passes_on_the_end_and_a_failure() {
        let budget = Rc::new(Cell::new(Budget {
            stream: 0,
            metadata: 0,
            in_body: false,
            exceeded: None,
        }));
        let mut ended = CappedReader {
            inner: io::empty(),
            budget: Rc::clone(&budget),
        };
        assert_eq!(ended.read(&mut [0; 4]).unwrap(), 0);
        let mut broken = CappedReader {
            inner: Broken,
            budget: Rc::clone(&budget),
        };
        let error = broken.read(&mut [0; 4]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(budget.get().exceeded, None);
    }

    #[test]
    fn a_seek_leaves_the_rest_of_the_directory_cap_as_it_is() {
        use io::SeekFrom;
        let dir = TempDir::new().unwrap();
        let file = dir.child("file");
        file.write_str("0123456789").unwrap();
        let remaining = Rc::new(Cell::new(6));
        let exceeded = Rc::new(Cell::new(false));
        let mut reader = DirectoryReader {
            inner: File::open(file.path()).unwrap(),
            remaining: Rc::clone(&remaining),
            exceeded: Rc::clone(&exceeded),
        };
        // The file has one byte for a buffer of four.
        assert_eq!(reader.seek(SeekFrom::End(-1)).unwrap(), 9);
        assert_eq!(reader.read(&mut [0; 4]).unwrap(), 1);
        assert_eq!(remaining.get(), 5);

        assert_eq!(reader.seek(SeekFrom::Start(1)).unwrap(), 1);
        assert_eq!(reader.seek(SeekFrom::Current(2)).unwrap(), 3);
        reader.seek(SeekFrom::Current(-4)).unwrap_err();
        assert_eq!(remaining.get(), 5);
        assert!(!exceeded.get());
        // A failed seek does not say where it leaves the reader.
        reader.seek(SeekFrom::Start(3)).unwrap();

        let mut read = [0; 5];
        reader.read_exact(&mut read).unwrap();
        assert_eq!(&read, b"34567");
        assert!(!exceeded.get());
        reader.read_exact(&mut [0]).unwrap_err();
        assert!(exceeded.get());
    }

    #[test]
    fn a_long_name_is_shown_by_its_beginning() {
        let shown = truncate_for_display(b"a\xffc");
        assert!(shown.starts_with('a'), "{shown}");
        // The last byte is the first one behind 64.
        let long = [&b"a\xff"[..], &b"n".repeat(62), b"Z"].concat();
        let shown = truncate_for_display(&long);
        assert!(shown.starts_with('a'), "{shown}");
        assert!(!shown.contains('Z'), "{shown}");
        for unit in ["n", "\u{65e5}"] {
            for count in 1..=100 {
                let name = unit.repeat(count);
                let shown = truncate_for_display(name.as_bytes());
                let same = shown.chars().zip(name.chars());
                let same = same.take_while(|(shown, given)| shown == given);
                let bytes: usize = same.map(|(shown, _)| shown.len_utf8()).sum();
                assert!((1..=64).contains(&bytes), "{shown}");
            }
        }
    }

    fn ver(s: &str) -> semver::Version {
        semver::Version::parse(s).unwrap()
    }

    /// Build a `.tar.gz` containing the given `(path, body)` file
    /// entries.  Entries ending in `/` become directory records.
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
            header.set_entry_type(if rel_path.ends_with('/') {
                tar::EntryType::Directory
            } else {
                tar::EntryType::Regular
            });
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

    /// The names in `dir`, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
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
            // On Windows too, where the rest is a drive and a path.
            ("pkg/C:cache.gch", "x"),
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
            dest.child("include/a.h.gch")
                .assert(predicate::path::missing());
            let mut top: Vec<_> = fs::read_dir(dest.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            top.sort();
            assert_eq!(top, [".gitignore", "include"]);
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
        for (field, license) in [("", None), ("license = 'MIT'\n", Some("MIT"))] {
            let dir = TempDir::new().unwrap();
            let manifest = r#"[package]
name = "fmt"
version = "10.2.1"
"#;
            dir.child("cabin.toml")
                .write_str(&format!("{manifest}{field}"))
                .unwrap();
            let package = validate_extracted(dir.path(), &pkg("fmt"), &ver("10.2.1")).unwrap();
            assert_eq!(package.name, pkg("fmt"));
            assert_eq!(package.version, ver("10.2.1"));
            let found = package.license.as_ref();
            assert_eq!(found.map(cabin_core::LicenseExpression::as_str), license);
        }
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

        let archive = dir.child("empty.zip");
        make_zip(archive.path(), &[]);
        let options = SafeExtractOptions {
            strip_prefix: Some("zlib-1.3.1"),
            ..SafeExtractOptions::default()
        };
        let err = safe_extract_zip(archive.path(), dest.path(), options).unwrap_err();
        assert_matches!(err, ArtifactError::MissingStripPrefix { .. });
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

    /// Extracts a tar.gz and a zip that hold `entries`, each to a
    /// directory of its own.
    fn extract_both(
        entries: &[(&str, &str)],
        limits: ExtractLimits,
        options: SafeExtractOptions<'_>,
    ) -> [(TempDir, Result<(), ArtifactError>); 2] {
        let dir = TempDir::new().unwrap();
        let (tar, zip) = (dir.child("a.tar.gz"), dir.child("a.zip"));
        make_archive(tar.path(), entries);
        make_zip(zip.path(), entries);
        let (from_tar, from_zip) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let tar = safe_extract_tar_gz_with_limits(tar.path(), from_tar.path(), limits, options);
        let zip = safe_extract_zip_with_limits(zip.path(), from_zip.path(), limits, options);
        [(from_tar, tar), (from_zip, zip)]
    }

    #[test]
    fn an_entry_name_may_have_256_bytes_with_the_prefix_that_is_stripped() {
        let options = SafeExtractOptions {
            strip_prefix: Some("pkg"),
            ..SafeExtractOptions::default()
        };
        // The second has far fewer characters than bytes.
        for name in [
            format!("pkg/{}/{}", "d".repeat(125), "f".repeat(126)),
            format!("pkg/{}/{}", "\u{65e5}".repeat(42), "f".repeat(125)),
        ] {
            assert_eq!(name.len(), 256);
            for (dest, result) in extract_both(&[(&name, "x")], ExtractLimits::default(), options) {
                result.unwrap();
                dest.child(&name["pkg/".len()..]).assert("x");
            }
            let longer = format!("{name}f");
            for (dest, result) in extract_both(&[(&longer, "x")], ExtractLimits::default(), options)
            {
                assert_matches!(
                    result,
                    Err(ArtifactError::ArchiveEntryPathTooLong { path, limit: 256 })
                        if path.starts_with('p')
                );
                assert!(names(dest.path()).is_empty());
            }
        }
    }

    #[test]
    fn files_whose_names_differ_in_case_are_both_extracted() {
        let probe = TempDir::new().unwrap();
        probe.child("a").touch().unwrap();
        // Such a file system keeps one file, with the later contents.
        let ignores_case = probe.child("A").exists();
        for (dest, result) in extract_both(
            &[("a.c", "first"), ("A.C", "second")],
            ExtractLimits::default(),
            SafeExtractOptions::default(),
        ) {
            result.unwrap();
            dest.child("A.C").assert("second");
            dest.child("a.c")
                .assert(if ignores_case { "second" } else { "first" });
        }
    }

    #[test]
    fn a_directory_counts_once_when_its_files_come_first() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("a.tar.gz");
        make_archive(
            archive.path(),
            &[
                ("a/b/c/d/e/x.c", "x"),
                ("a/b/c/d/e/", ""),
                ("a/b/c/d/e/y.c", "y"),
                ("a/b/c/", ""),
                ("a/b/", ""),
            ],
        );
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        // As many directories as there are.
        safe_extract_tar_gz_with_limits(
            archive.path(),
            dest.path(),
            small_limits(1024, 1024, 5),
            SafeExtractOptions::default(),
        )
        .unwrap();
        dest.child("a/b/c/d/e/x.c").assert("x");
        dest.child("a/b/c/d/e/y.c").assert("y");
    }

    #[test]
    fn an_archive_that_cannot_be_opened_is_named_with_the_cause() {
        let dir = TempDir::new().unwrap();
        let options = SafeExtractOptions::default();
        let archive = dir.child("gone");
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        for result in [
            safe_extract_tar_gz(archive.path(), dest.path(), options),
            safe_extract_zip(archive.path(), dest.path(), options),
        ] {
            assert_matches!(
                result,
                Err(ArtifactError::Io { path, source })
                    if path == archive.path() && source.kind() == io::ErrorKind::NotFound
            );
        }

        // A file whose size can be read and its contents cannot.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let archive = dir.child("secret.tar.gz");
            make_archive(archive.path(), &[("a.c", "x")]);
            fs::set_permissions(archive.path(), fs::Permissions::from_mode(0o000)).unwrap();
            // Root can read it.
            if File::open(archive.path()).is_err() {
                assert_matches!(
                    safe_extract_tar_gz(archive.path(), dest.path(), options),
                    Err(ArtifactError::Io { path, source })
                        if path == archive.path()
                            && source.kind() == io::ErrorKind::PermissionDenied
                );
            }
        }
    }

    #[test]
    fn zip_file_names_leaves_directories_out() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("a.zip");
        make_zip(
            archive.path(),
            &[
                ("cabin.toml", ""),
                ("patches/", ""),
                ("patches/b.patch", ""),
                ("Src/A.c", ""),
            ],
        );
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        safe_extract_zip(archive.path(), dest.path(), SafeExtractOptions::default()).unwrap();
        let mut found = zip_file_names(archive.path()).unwrap();
        found.sort();
        assert_eq!(found, ["Src/A.c", "cabin.toml", "patches/b.patch"]);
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
    fn a_zip_entry_is_refused_for_its_type_first_and_a_tar_entry_for_its_path() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("bad.zip");
        let mut writer = zip::ZipWriter::new(File::create(archive.path()).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        writer.add_symlink("../escape", "x", options).unwrap();
        writer.finish().unwrap().flush().unwrap();
        let err = safe_extract_zip(archive.path(), dir.path(), SafeExtractOptions::default())
            .unwrap_err();
        assert_matches!(err, ArtifactError::UnsupportedArchiveEntry(_));

        let archive = dir.child("bad.tar.gz");
        let symlink = tar::EntryType::Symlink;
        make_archive_with_raw_name(archive.path(), "../escape", symlink, Some("x"), b"");
        let err = safe_extract_tar_gz(archive.path(), dir.path(), SafeExtractOptions::default())
            .unwrap_err();
        assert_matches!(err, ArtifactError::UnsafeArchiveEntry(_));
    }

    #[test]
    fn an_entry_is_read_one_byte_past_its_cap_at_most() {
        let dir = TempDir::new().unwrap();
        let target = dir.child("file");
        let mut extraction = Extraction::new(
            SafeExtractOptions::default(),
            small_limits(1024, 1_000_000, 1000),
        );
        let mut body: &[u8] = &[0; 4096];
        let refusal = Cell::new(None);
        write_entry(
            &mut extraction,
            &mut body,
            Kind::File,
            4096,
            &target,
            |why| {
                refusal.set(Some(why));
                ArtifactError::UnsafeArchiveEntry(String::new())
            },
        )
        .unwrap_err();
        assert_eq!(refusal.take(), Some(Refusal::EntryTooLarge));
        assert_eq!(body.len(), 4096 - 1025);
        target.assert(predicate::path::missing());
    }

    #[test]
    fn a_file_whose_contents_cannot_be_read_is_removed() {
        let dir = TempDir::new().unwrap();
        let target = dir.child("src/a.c");
        let mut extraction =
            Extraction::new(SafeExtractOptions::default(), ExtractLimits::default());
        let error = write_entry(
            &mut extraction,
            &mut b"part".as_slice().chain(Broken),
            Kind::File,
            8,
            target.path(),
            |refusal| panic!("refused: {refusal:?}"),
        )
        .unwrap_err();
        assert_matches!(
            error,
            ArtifactError::Io { source, .. } if source.kind() == io::ErrorKind::BrokenPipe
        );
        target.assert(predicate::path::missing());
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
    fn an_entry_may_be_as_large_as_the_limit() {
        let limits = small_limits(1024, 1_000_000, 1000);
        for size in [1024, 1025] {
            let body = "x".repeat(size);
            let entries = [("a.txt", body.as_str())];
            for (dest, result) in extract_both(&entries, limits, SafeExtractOptions::default()) {
                if size == 1024 {
                    result.unwrap();
                    dest.child("a.txt").assert(body.as_str());
                } else {
                    assert_matches!(
                        result,
                        Err(ArtifactError::ArchiveEntryTooLarge { path, limit: 1024 })
                            if path == "a.txt"
                    );
                    dest.child("a.txt").assert(predicate::path::missing());
                }
            }
        }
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
    fn each_byte_of_an_earlier_file_counts_toward_the_aggregate_limit() {
        let limits = small_limits(1024, 1000, 1000);
        let options = SafeExtractOptions::default();
        let extract = |first: usize, second: usize| {
            let (first, second) = ("x".repeat(first), "y".repeat(second));
            extract_both(&[("a.txt", &first), ("b.txt", &second)], limits, options)
        };
        for (dest, result) in extract(499, 501) {
            result.unwrap();
            dest.child("a.txt").assert("x".repeat(499));
            dest.child("b.txt").assert("y".repeat(501));
        }
        for (dest, result) in extract(500, 501) {
            assert_matches!(result, Err(ArtifactError::ArchiveTooLarge { limit: 1000 }));
            dest.child("b.txt").assert(predicate::path::missing());
        }
    }

    #[test]
    fn zip_rejects_archive_with_too_many_entries() {
        // The end record states the number of entries, so the cap
        // fires before any of them is extracted.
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

    /// Without a prefix to strip, `a/` and `a/.` name directories.
    #[test]
    fn a_file_named_like_a_directory_is_rejected_in_both_formats() {
        let dir = TempDir::new().unwrap();
        let tar = dir.child("a.tar.gz");
        let zip = dir.child("a.zip");
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let refused = |result: Result<(), ArtifactError>| {
            assert_matches!(result, Err(ArtifactError::UnsafeArchiveEntry(_)));
            dest.child("a").assert(predicate::path::missing());
        };
        let options = SafeExtractOptions::default();
        for name in ["a/", "a/."] {
            make_archive_with_raw_name(tar.path(), name, tar::EntryType::Regular, None, b"");
            refused(safe_extract_tar_gz(tar.path(), dest.path(), options));
        }
        zip.write_binary(&raw_zip(&[RawEntry {
            name: "a/.",
            data: b"x",
            uncompressed: 1,
        }]))
        .unwrap();
        refused(safe_extract_zip(zip.path(), dest.path(), options));
    }

    #[test]
    fn a_directory_name_may_end_in_a_dot_in_both_formats() {
        let dir = TempDir::new().unwrap();
        let tar = dir.child("a.tar.gz");
        make_archive_with_raw_name(tar.path(), "a/./", tar::EntryType::Directory, None, b"");
        let zip = dir.child("a.zip");
        zip.write_binary(&raw_zip(&[RawEntry {
            name: "a/./",
            data: b"",
            uncompressed: 0,
        }]))
        .unwrap();
        let options = SafeExtractOptions::default();
        let dest = dir.child("tar");
        dest.create_dir_all().unwrap();
        safe_extract_tar_gz(tar.path(), dest.path(), options).unwrap();
        dest.child("a").assert(predicate::path::is_dir());
        let dest = dir.child("zip");
        dest.create_dir_all().unwrap();
        safe_extract_zip(zip.path(), dest.path(), options).unwrap();
        dest.child("a").assert(predicate::path::is_dir());
    }

    #[test]
    fn directories_implied_by_paths_are_capped_in_both_formats() {
        let options = SafeExtractOptions::default();
        // Five directories, of which the cap of four leaves out the last one or
        // two.  In the second case one is listed after a file implied it, and
        // one is only listed.
        let implied = [("a/b/f", "x"), ("a/c/f", "x"), ("d/e/f", "x")];
        let listed = [("a/b/c/d/f", "x"), ("a/b/c/d/", ""), ("e/", "")];
        for (entries, last, left_out) in [(implied, "d/e", "d"), (listed, "e", "e")] {
            for (dest, result) in extract_both(&entries, small_limits(1024, 1024, 5), options) {
                result.unwrap();
                dest.child(entries[0].0).assert("x");
                dest.child(last).assert(predicate::path::is_dir());
            }
            for (dest, result) in extract_both(&entries, small_limits(1024, 1024, 4), options) {
                assert_matches!(
                    result,
                    Err(ArtifactError::ArchiveTooManyDirectories { limit: 4 })
                );
                dest.child(left_out).assert(predicate::path::missing());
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
        assert_eq!(fs::read(dir.child("large/a.c").path()).unwrap(), body);

        let names: Vec<String> = (0..100).map(|i| format!("{i}.c")).collect();
        let entries: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "")).collect();
        let many = dir.child("many.zip");
        make_zip(many.path(), &entries);
        assert_matches!(
            extract(many.path(), "many"),
            Err(ArtifactError::ArchiveDirectoryTooLarge { limit: 4096 })
        );
    }

    /// `plain::directory_cap` counts on it.
    #[test]
    fn zip_parser_reads_the_directory_once_and_at_most_a_window_besides() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("a.zip");
        let names: Vec<String> = (0..1000).map(|i| format!("{i:0>200}")).collect();
        let entries: Vec<RawEntry<'_>> = names
            .iter()
            .map(|name| RawEntry {
                name,
                data: b"",
                uncompressed: 0,
            })
            .collect();
        fs::write(archive.path(), raw_zip(&entries)).unwrap();
        // More than a window, so that a second reading shows.
        let directory = 1000 * (46 + 200);
        let exceeded = Rc::new(Cell::new(false));
        let parsed = zip::ZipArchive::new(DirectoryReader {
            inner: File::open(archive.path()).unwrap(),
            remaining: Rc::new(Cell::new(directory + WINDOW)),
            exceeded: Rc::clone(&exceeded),
        });
        assert_eq!(parsed.unwrap().len(), 1000);
        assert!(!exceeded.get());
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
        for (case, (bytes, name, contents)) in [
            (commented, "a.c", &b"x"[..]),
            (prepended, "a.c", &b"x"[..]),
            (nested, "inner.zip", &plain[..]),
        ]
        .into_iter()
        .enumerate()
        {
            let archive = dir.child(format!("{case}.zip"));
            fs::write(archive.path(), bytes).unwrap();
            let dest = dir.child(format!("out{case}"));
            dest.create_dir_all().unwrap();
            safe_extract_zip(archive.path(), dest.path(), SafeExtractOptions::default()).unwrap();
            assert_eq!(names(dest.path()), [name]);
            assert_eq!(fs::read(dest.child(name).path()).unwrap(), contents);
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
        let options = SafeExtractOptions::default();
        // Called after each extraction, before another one can overwrite what
        // it left.
        let refuse = |extracted: Result<(), ArtifactError>| {
            assert_matches!(
                extracted.unwrap_err(),
                ArtifactError::ArchiveEntryTruncated { path, expected: 4096, actual: 5 }
                    if path == "cabin.toml"
            );
            assert!(names(dest.path()).is_empty());
        };
        refuse(safe_extract_zip(archive.path(), dest.path(), options));
        // A cap counts the bytes that are there, not the declared ones.
        let limits = small_limits(1024, 2048, 1000);
        refuse(safe_extract_zip_with_limits(
            archive.path(),
            dest.path(),
            limits,
            options,
        ));
    }

    #[test]
    fn zip_rejects_an_over_large_archive_file() {
        // The archive file itself may not exceed the aggregate cap.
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
    fn a_zip_may_be_as_large_as_all_its_files_may_be() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("a.zip");
        make_zip(archive.path(), &[("cabin.toml", "x")]);
        let size = fs::metadata(archive.path()).unwrap().len();
        let extract = |name, max_total_bytes| {
            let limits = ExtractLimits {
                max_total_bytes,
                ..ExtractLimits::default()
            };
            let dest = dir.child(name);
            dest.create_dir_all().unwrap();
            let options = SafeExtractOptions::default();
            safe_extract_zip_with_limits(archive.path(), dest.path(), limits, options)
        };
        assert_matches!(
            extract("refused", size - 1),
            Err(ArtifactError::ArchiveFileTooLarge { size: told, limit })
                if (told, limit) == (size, size - 1)
        );
        assert!(names(&dir.path().join("refused")).is_empty());
        extract("out", size).unwrap();
        dir.child("out/cabin.toml").assert("x");
    }

    #[test]
    fn zip_garbage_bytes_surface_extract_error() {
        // There is no end record, so the archive is refused before
        // the zip parser reads it.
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

    /// The stream cap is the length of the first tar.
    #[test]
    fn the_tar_reader_stops_at_the_terminator_of_a_tarball() {
        let tar = |name| {
            let mut tar = tar::Builder::new(Vec::new());
            let mut header = tar::Header::new_gnu();
            header.set_size(1);
            tar.append_data(&mut header, name, &b"x"[..]).unwrap();
            tar.into_inner().unwrap()
        };
        let dir = TempDir::new().unwrap();
        let archive = dir.child("pkg.tar.gz");
        let mut gz = GzEncoder::new(File::create(&archive).unwrap(), Compression::default());
        let first = tar("a.c");
        gz.write_all(&first).unwrap();
        gz.write_all(&tar("b.c")).unwrap();
        gz.finish().unwrap();
        let dest = dir.child("out");
        dest.create_dir_all().unwrap();
        let limits = ExtractLimits {
            ratio: 1,
            ratio_floor_bytes: first.len().try_into().unwrap(),
            ..ExtractLimits::default()
        };
        let options = SafeExtractOptions::default();
        safe_extract_tar_gz_with_limits(archive.path(), dest.path(), limits, options).unwrap();
        assert_eq!(names(dest.path()), ["a.c"]);
        dest.child("a.c").assert("x");
    }

    /// The body that is left out is larger than the metadata cap and
    /// counts toward the stream; the records and the padding behind it
    /// count toward both.
    #[test]
    fn a_tarball_may_reach_the_metadata_and_the_stream_cap_together() {
        let dir = TempDir::new().unwrap();
        let extract = |size: usize, entries, cap| {
            let mut tar = tar::Builder::new(Vec::new());
            let mut header = tar::Header::new_ustar();
            header.set_size(16 * 1024);
            tar.append_data(&mut header, "a.gch", &[b'x'; 16 * 1024][..])
                .unwrap();
            // With the three headers, the 8192 bytes of two entries.
            let record = format!("6656 comment={}\n", "x".repeat(6642));
            header.set_entry_type(tar::EntryType::XHeader);
            header.set_size(6656);
            tar.append_data(&mut header, "pax", record.as_bytes())
                .unwrap();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(size as u64);
            tar.append_data(&mut header, "b.c", &vec![b'x'; size][..])
                .unwrap();
            let bytes = tar.into_inner().unwrap();
            let archive = dir.child("pkg.tar.gz");
            let mut gz = GzEncoder::new(File::create(&archive).unwrap(), Compression::default());
            // Without the end-of-archive blocks.
            gz.write_all(&bytes[..25_088]).unwrap();
            gz.finish().unwrap();
            let limits = ExtractLimits {
                ratio: 1,
                ratio_floor_bytes: cap,
                ..small_limits(16 * 1024, 1 << 20, entries)
            };
            let options = SafeExtractOptions {
                skip_excluded_names: true,
                ..SafeExtractOptions::default()
            };
            let dest = TempDir::new().unwrap();
            safe_extract_tar_gz_with_limits(archive.path(), dest.path(), limits, options).map(
                |()| {
                    (
                        names(dest.path()),
                        fs::read(dest.path().join("b.c")).unwrap(),
                    )
                },
            )
        };
        let (names, content) = extract(512, 2, 25_088).unwrap();
        assert_eq!(names, ["b.c"]);
        assert_eq!(content, [b'x'; 512]);
        // One byte of padding more.
        assert_matches!(
            extract(511, 2, 25_088),
            Err(ArtifactError::ArchiveMetadataTooLarge { limit: 8192 })
        );
        // The last byte is one of the body, and then one of the padding.
        for (size, entries) in [(512, 2), (511, 3)] {
            assert_matches!(
                extract(size, entries, 25_087),
                Err(ArtifactError::ArchiveStreamTooLarge { cap: 25_087 }),
                "{size}"
            );
        }
    }

    #[test]
    fn tar_stream_cap_scales_with_the_compressed_size() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("bomb.tar.gz");
        make_archive(archive.path(), &[("bomb.bin", &"x".repeat(100_000))]);
        let compressed = fs::metadata(archive.path()).unwrap().len();
        let extract = |ratio| {
            let limits = ExtractLimits {
                ratio,
                ratio_floor_bytes: 0,
                ..ExtractLimits::default()
            };
            let dest = TempDir::new().unwrap();
            let options = SafeExtractOptions::default();
            safe_extract_tar_gz_with_limits(archive.path(), dest.path(), limits, options)
        };
        assert_matches!(
            extract(1),
            Err(ArtifactError::ArchiveStreamTooLarge { cap }) if cap == compressed
        );
        // The header, the padded file and the end-of-archive blocks.
        extract(101_888_u64.div_ceil(compressed)).unwrap();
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

        // Each of the three terms decides once, one byte or one step of
        // the ratio below the file's size and then not below it.
        let enough = 100_000_u64.div_ceil(compressed);
        for (ratio, floor, total, cap) in [
            (enough - 1, 0, u64::MAX, (enough - 1) * compressed),
            (enough, 0, u64::MAX, enough * compressed),
            (1, 99_999, u64::MAX, 99_999),
            (1, 100_000, u64::MAX, 100_000),
            (1, 200_000, 99_999, 99_999),
            (1, 200_000, 100_000, 100_000),
        ] {
            let limits = ExtractLimits {
                max_total_bytes: total,
                ratio,
                ratio_floor_bytes: floor,
                ..ExtractLimits::default()
            };
            let options = SafeExtractOptions::default();
            let result = safe_extract_zip_with_limits(archive.path(), dest.path(), limits, options);
            if cap < 100_000 {
                assert_matches!(
                    result,
                    Err(ArtifactError::ArchiveTooLarge { limit }) if limit == cap
                );
                dest.child("bomb.bin").assert(predicate::path::missing());
            } else {
                result.unwrap();
                assert_eq!(
                    fs::read_to_string(dest.child("bomb.bin").path()).unwrap(),
                    body
                );
                fs::remove_file(dest.child("bomb.bin").path()).unwrap();
            }
        }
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
