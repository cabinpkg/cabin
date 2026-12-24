use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek as _};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use cabin_core::PackageName;
use cabin_fs::path::is_safe_relative_path;
use cabin_package::archive::{MAX_ENTRIES, MAX_PATH_BYTES};

use crate::error::ArtifactError;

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
const FRAMING_BYTES_PER_ENTRY: u64 = 4096;

/// The extraction caps.  `Default` is the production values above,
/// with the package format's own entry-count and path-length limits
/// ([`cabin_package::archive`]); tests inject smaller ones to exercise
/// each cap cheaply.
#[derive(Debug, Clone, Copy)]
struct ExtractLimits {
    max_entry_bytes: u64,
    max_total_bytes: u64,
    max_entries: usize,
    max_path_bytes: usize,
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
            ratio: MAX_DECOMPRESSION_RATIO,
            ratio_floor_bytes: RATIO_FLOOR_BYTES,
        }
    }
}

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
/// byte, and zip metadata is read from bytes the archive really
/// contains (names are `u16`-bounded, the count is bounded by the
/// end-of-central-directory pre-check), so it cannot be amplified
/// the way a gzip-compressed tar metadata record can.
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
/// archive file itself exceeds the aggregate cap and
/// [`ArtifactError::ArchiveDuplicateNames`] when two central-directory
/// records share a name.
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
    // Cap the archive file itself.  `zip::ZipArchive::new` parses the
    // whole central directory into memory before any per-entry check
    // below can reject it, and each record can carry ~64 KiB of name,
    // extra, and comment fields; that memory is bounded by the file
    // size (the central directory cannot exceed the file), so bounding
    // the file bounds the metadata.  Unlike a decompression bomb this
    // is not amplified - the archive is already downloaded and its
    // SHA-256 verified before extraction - so the aggregate ceiling is
    // a generous bound rather than a tight one.
    if compressed_size > limits.max_total_bytes {
        return Err(ArtifactError::ArchiveFileTooLarge {
            size: compressed_size,
            limit: limits.max_total_bytes,
        });
    }
    // Refuse an over-cap entry count from the end-of-central-directory
    // record *before* the parser materializes per-entry metadata, so a
    // crafted zip with an enormous entry count is rejected without
    // paying memory or CPU proportional to that count.  Best-effort:
    // when no EOCD is found the full parser below surfaces the
    // canonical error for the malformed archive.
    let declared_entries = zip_eocd_entry_count(&mut f);
    if let Some(count) = declared_entries
        && count > limits.max_entries as u64
    {
        return Err(ArtifactError::ArchiveTooManyEntries {
            limit: limits.max_entries,
        });
    }
    f.seek(io::SeekFrom::Start(0))
        .map_err(|source| ArtifactError::Io {
            path: archive.to_path_buf(),
            source,
        })?;
    let extract_err = |source: zip::result::ZipError| ArtifactError::Extract {
        path: archive.to_path_buf(),
        detail: source.to_string(),
    };
    let mut zip = zip::ZipArchive::new(f).map_err(extract_err)?;

    // Authoritative re-check on the parsed directory: the EOCD scan
    // above is a fast-fail heuristic and a hostile archive could
    // understate its count there.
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
    tree.claim(&target, dest, is_dir, &display)?;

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

/// Best-effort read of the entry count recorded in a zip's
/// end-of-central-directory record, without materializing any
/// central-directory metadata.  The EOCD lives within `22 + 65535`
/// bytes of EOF (fixed record plus maximum comment); scan that tail
/// backwards for the signature and read the 16-bit total-entry field.
/// A `0xFFFF` count is the ZIP64 marker, which means the archive holds
/// at least 65535 entries - report it as `u64::MAX` so any real cap
/// rejects it without needing ZIP64 parsing.  Returns `None` when no
/// EOCD is found; the caller falls through to the full parser, which
/// surfaces the canonical error for a malformed archive.
fn zip_eocd_entry_count(f: &mut File) -> Option<u64> {
    const EOCD_SIG: [u8; 4] = [0x50, 0x4b, 0x05, 0x06];
    const EOCD_LEN: u64 = 22;
    const MAX_COMMENT: u64 = 65_535;
    let len = f.metadata().ok()?.len();
    if len < EOCD_LEN {
        return None;
    }
    let tail_len = len.min(EOCD_LEN + MAX_COMMENT);
    f.seek(io::SeekFrom::Start(len - tail_len)).ok()?;
    let mut tail = vec![0u8; usize::try_from(tail_len).ok()?];
    f.read_exact(&mut tail).ok()?;
    // Scan candidates from EOF backwards, but only trust one whose
    // declared comment length reaches exactly EOF: the archive
    // comment *follows* the real record, so a stray signature inside
    // the comment sits nearer EOF than the real EOCD and would
    // otherwise supply arbitrary comment bytes as the entry count.
    let mut search_end = tail.len();
    while let Some(pos) = tail[..search_end].windows(4).rposition(|w| w == EOCD_SIG) {
        if let Some(cl) = tail.get(pos + 20..pos + 22) {
            let comment_len = usize::from(u16::from_le_bytes([cl[0], cl[1]]));
            if pos + 22 + comment_len == tail.len() {
                let total = &tail[pos + 10..pos + 12];
                let count = u64::from(u16::from_le_bytes([total[0], total[1]]));
                return Some(if count == 0xFFFF { u64::MAX } else { count });
            }
        }
        if pos == 0 {
            break;
        }
        search_end = pos;
    }
    None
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
/// - accept only `Regular` files and `Directory` entries - every other
///   tar entry type (symlinks, hard links, char/block devices, fifos,
///   sparse, etc.) is rejected;
/// - cap per-entry decompressed bytes, aggregate decompressed
///   bytes, and total entry count so a decompression-bomb archive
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
        // Skip GNU/PAX metadata records *before* path validation.  The
        // `tar` reader folds a GNU long-name/long-link or PAX local
        // record into the entry it decorates (yielding it only from a
        // header in neither GNU nor ustar format), but always yields a
        // PAX global header such as the `pax_global_header` that
        // `git archive` emits.  Such a record names no file, and its
        // literal path fails the prefix check, so deferring this skip
        // to `write_entry` would let `MissingStripPrefix` reject
        // otherwise-valid tarballs.
        if matches!(
            entry_kind,
            tar::EntryType::GNULongName
                | tar::EntryType::GNULongLink
                | tar::EntryType::XHeader
                | tar::EntryType::XGlobalHeader
        ) {
            continue;
        }
        // Cap the raw wire path before anything copies it: the
        // decorated path an entry reports can come from a GNU
        // long-name record, and a hostile one is only bounded by the
        // metadata budget.  Nothing over the cap is ever turned into
        // a `PathBuf` or an error string.
        let raw_path = entry.path_bytes();
        if raw_path.len() > limits.max_path_bytes {
            return Err(ArtifactError::ArchiveEntryPathTooLong {
                path: truncate_for_display(&raw_path),
                limit: limits.max_path_bytes,
            });
        }
        drop(raw_path);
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
            // A file that is left out has a body: read past it as the
            // file bytes it is, not as tar metadata.  Any other type is
            // left to the reader, which skips the bytes the archive
            // holds; reading a sparse entry would produce its declared
            // size.
            if entry_kind == tar::EntryType::Regular {
                skip_body(&mut entry, archive, budget)?;
            }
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
            return Ok(());
        }
        if self.dirs.contains(target) {
            return Err(conflict(target));
        }
        if !self.files.insert(target.to_path_buf()) {
            return Err(ArtifactError::DuplicateArchiveEntry(display.to_owned()));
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
    let parsed = cabin_manifest::load_manifest(&manifest_path).map_err(|source| {
        ArtifactError::Manifest {
            path: manifest_path.clone(),
            source: Box::new(source),
        }
    })?;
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

    /// A left-out sparse entry is skipped by the tar reader, under the
    /// metadata budget, and not read out to its declared size.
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
        assert_matches!(result, Err(ArtifactError::ArchiveMetadataTooLarge { .. }));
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
    fn zip_comment_containing_fake_eocd_does_not_defeat_extraction() {
        // A valid archive whose *comment* embeds an EOCD signature
        // claiming an enormous entry count: the pre-parse scan must
        // reject that candidate (its zero comment-length field does
        // not reach EOF) and find the real record, so the archive
        // extracts normally instead of being falsely refused.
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
        safe_extract_zip(archive.path(), dest.path(), SafeExtractOptions::default()).unwrap();
        dest.child("ok.txt").assert(predicate::path::is_file());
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
        let cd_size = out.len() - cd_start;
        u32le(&mut out, 0x0605_4b50); // EOCD signature
        u16le(&mut out, 0); // disk number
        u16le(&mut out, 0); // disk with CD
        u16le(&mut out, entries.len()); // entries this disk
        u16le(&mut out, entries.len()); // total entries
        u32len(&mut out, cd_size);
        u32len(&mut out, cd_start);
        u16le(&mut out, 0); // comment length
        out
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
        assert_matches!(err, ArtifactError::ArchiveTooLarge { .. });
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
