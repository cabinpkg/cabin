//! Byte-exact unified-diff application for declared upstream patch
//! files.
//!
//! Every application of a patch declaration goes through this module,
//! so the transformation is identical on every platform and between
//! a build and the verifier.  The Cabin that builds a recipe and the
//! registry's external verifier (`cabin-registry-verify`) both reach
//! it through [`materialize_upstream`](crate::materialize_upstream).
//! Application is strict so two runs over the same bytes can never
//! disagree.
//!
//! - Text unified diffs only.  Binary hunks (`GIT binary patch`,
//!   `Binary files ... differ`) and NUL bytes are rejected.
//! - Application is byte-exact: context and removed lines must match
//!   the target file byte for byte, including line endings and the
//!   presence of a trailing newline.  There is no fuzz, no offset
//!   search, and no newline normalization.
//! - The strip level is fixed at the `-p1` equivalent: every path in
//!   a `---` / `+++` header must carry exactly one leading component
//!   (git's `a/` / `b/`) which is discarded, and the remainder must
//!   be a safe portable relative path inside the tree.
//! - Git's textual preamble (`diff --git`, `index`, mode lines) is
//!   accepted only in its exact shape; rename and copy headers are
//!   rejected because their effect is not representable as pure hunk
//!   application.  All other free text - a `format-patch` commit
//!   message, a signature trailer, arbitrary bytes around the diff -
//!   is rejected.  A declared patch file is placed in the rebuilt
//!   tree as it is, so this grammar is the only
//!   constraint on its bytes: free text would allow a single file
//!   to be both a valid patch and valid C/C++ source (the diff
//!   wrapped in comments), laundering unverified code past
//!   verification whenever the file is also reachable as a build
//!   input.  With every line held to the grammar, nothing before the
//!   first mandatory `@@` hunk header can open a comment or leave a
//!   string literal open: safe paths ban `"`, `*`, `?`, and `\` and
//!   admit no empty component (so no `//` either), the `-p1` prefixes
//!   are exactly `a` and `b`, and the header timestamp alphabet
//!   excludes those bytes too.  A path git quoted is a string literal,
//!   opened after a space, that closes on its line: its decoded bytes
//!   obey the same ban, so its only escapes are ones C reads alike.
//!   Nothing there opens a splice, a raw string, or a directive
//!   either, so a compiler reaches the first hunk header as code, and
//!   `@@` is no C or C++ token.  A construct that discards tokens - a
//!   macro's arguments, or an ignored attribute's - can still swallow
//!   it, but only with code crafted around the diff, in the manifest's
//!   `defines` or a patch's visible hunk.  The hunk heading after `@@`
//!   stays free text (git puts enclosing-function context there) - it
//!   sits *after* the header, so it can never hide it.
//!
//! Every failure except a real filesystem fault is deterministic
//! given the patch bytes and the tree, which is what lets the
//! verifier map [`PatchError`] variants to rejection verdicts while
//! keeping [`PatchError::Io`] an operational (stay-pending) error.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use thiserror::Error;

#[vstd::prelude::verus_verify]
mod hunk;
#[vstd::prelude::verus_verify]
mod hunks;
use hunk::{Header, Hunk, is_no_newline_marker, read_hunk, strip_cr};
use hunks::{Refusal, TextLine, assemble, split_lines};

/// Byte cap on any single file a patch reads from or creates in the
/// tree.  16 MiB comfortably exceeds any real source a build-system
/// or portability patch touches (the largest bundled amalgamation is
/// ~9 MiB).
pub const MAX_PATCH_TARGET_BYTES: u64 = 16 * 1024 * 1024;

/// Line-count cap on a patched target.  The byte cap alone does not
/// bound peak memory: a many-newline file splits into one ~24-byte
/// line record per line (and `assemble` holds a second such vector),
/// so a 16 MiB all-newline target would allocate ~800 MiB before any
/// verdict.  Capping the line count keeps that peak bounded while
/// still dwarfing any real source (the largest bundled amalgamation
/// is ~250k lines).
pub const MAX_PATCH_TARGET_LINES: usize = 4 * 1024 * 1024;

/// Cumulative cap on the bytes one declaration's patches may rewrite -
/// the sum of every patched file's assembled size across the whole
/// `patches` slice.  The per-target caps alone bound only one file at
/// a time: 16 declared patches each touching every file of a tree at
/// the extraction cap would rewrite gigabytes from a few hundred KiB
/// of patch input.  128 MiB still admits several full rewrites of the
/// largest realistic target (a ~9 MiB bundled amalgamation) and dwarfs
/// the handful of small files a build-system or portability
/// correction touches.
pub const MAX_PATCH_WORK_BYTES: u64 = 128 * 1024 * 1024;

/// Cumulative cap on the file entries one declaration's patches may
/// carry.  The byte budget does not bound the entry *count*: minimal
/// one-byte creations are ~40 bytes of diff each, so a 1 MiB patch
/// holds tens of thousands and the 16-patch limit hundreds of
/// thousands, each a file to create.  1024 entries is well beyond any
/// real build-system or portability correction.
pub const MAX_PATCH_FILE_ENTRIES: usize = 1024;

/// One declared patch: its declaration-order name (used in every
/// error) and its raw bytes.
#[derive(Debug, Clone, Copy)]
pub struct PatchInput<'a> {
    pub name: &'a str,
    pub bytes: &'a [u8],
}

/// Why a patch could not be applied.  Every variant except [`Io`] is
/// deterministic given the patch bytes and the tree contents.
///
/// [`Io`]: PatchError::Io
#[derive(Debug, Error)]
pub enum PatchError {
    #[error("patch `{patch}` is not a valid unified diff: {detail}")]
    Malformed { patch: String, detail: &'static str },
    #[error("patch `{patch}` contains binary content; only text unified diffs are supported")]
    Binary { patch: String },
    #[error(
        "patch `{patch}` names an unsafe file path {value:?}; diff headers must carry exactly \
         one strippable leading component followed by a portable relative path inside the tree"
    )]
    UnsafePath { patch: String, value: String },
    #[error("patch `{patch}` modifies `{file}`, which does not exist in the tree")]
    MissingTarget { patch: String, file: String },
    #[error(
        "patch `{patch}` cannot materialize `{file}`: the path or one of its ancestors is \
         already occupied"
    )]
    TargetConflict { patch: String, file: String },
    #[error(
        "patch `{patch}` does not apply to `{file}`: the tree's bytes do not match the patch \
         context exactly"
    )]
    ContextMismatch { patch: String, file: String },
    #[error(
        "patch `{patch}` target `{file}` is {size} {unit}; at most {limit} {unit} are supported"
    )]
    TargetTooLarge {
        patch: String,
        file: String,
        size: u64,
        limit: u64,
        unit: &'static str,
    },
    #[error(
        "applying the declared patches would rewrite {total} bytes of the tree; at most \
         {limit} bytes are supported"
    )]
    WorkBudgetExceeded { total: u64, limit: u64 },
    #[error("the declared patches carry {total} file entries; at most {limit} are supported")]
    TooManyFileEntries { total: usize, limit: usize },
    #[error("filesystem error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Apply `patches` to the tree rooted at `root`, in slice order.
///
/// Files created or modified by an earlier patch are visible to later
/// ones; a patch that touches several files applies its file entries
/// in the order they appear.
///
/// # Errors
/// The first failing [`PatchError`].  A failure can leave earlier
/// patches (and earlier file entries of the failing patch) applied;
/// callers treat the tree as scratch and discard it on error.
pub fn apply_unified_patches(root: &Path, patches: &[PatchInput<'_>]) -> Result<(), PatchError> {
    // Aggregate accounting across the whole slice: the per-patch
    // one-entry-per-path rule bounds repetition inside a patch, but
    // 16 declarations may each touch every file of the tree.
    apply_with_budget(root, patches, &mut 0)
}

/// [`apply_unified_patches`] with the work accumulator supplied, so
/// tests can exercise the budget at its boundary without performing
/// 128 MiB of real I/O.
fn apply_with_budget(
    root: &Path,
    patches: &[PatchInput<'_>],
    work: &mut u64,
) -> Result<(), PatchError> {
    let mut entry_count = 0usize;
    let mut listings = Listings::default();
    for patch in patches {
        let entries = parse_patch(patch.name, patch.bytes)?;
        // Counted before anything is applied, so an over-cap
        // declaration costs one parse rather than a tree full of
        // files (and the directory scans that come with them).
        entry_count = entry_count.saturating_add(entries.len());
        if entry_count > MAX_PATCH_FILE_ENTRIES {
            return Err(PatchError::TooManyFileEntries {
                total: entry_count,
                limit: MAX_PATCH_FILE_ENTRIES,
            });
        }
        for entry in &entries {
            apply_file_entry(root, patch.name, entry, work, &mut listings)?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileOp {
    Create,
    Delete,
    Modify,
}

/// One `---` / `+++` file entry of a patch.
#[derive(Debug)]
struct FileEntry<'a> {
    /// Tree-relative forward-slash path, after the `-p1` strip.
    path: String,
    op: FileOp,
    hunks: Vec<Hunk<'a>>,
}

fn malformed(patch: &str, detail: &'static str) -> PatchError {
    PatchError::Malformed {
        patch: patch.to_owned(),
        detail,
    }
}

/// Parse one patch file into its file entries.
fn parse_patch<'a>(name: &str, bytes: &'a [u8]) -> Result<Vec<FileEntry<'a>>, PatchError> {
    // Unified diffs of text files never contain NUL; one anywhere
    // means binary content ended up in the patch.
    if bytes.contains(&0) {
        return Err(PatchError::Binary {
            patch: name.to_owned(),
        });
    }
    // In a well-formed unified diff every line is `\n`-terminated in
    // the patch file; the only exception is a trailing
    // `\ No newline at end of file` marker.  A patch whose final byte
    // is not `\n` and whose last line is not that marker is truncated
    // or malformed.  Rejecting it (git reports the same as "corrupt
    // patch") keeps `split_lines`' unterminated-final-line flag - which
    // encodes the *target's* missing trailing newline - from being
    // forged by the patch file's own missing terminator.
    if !bytes.is_empty()
        && !bytes.ends_with(b"\n")
        && !bytes
            .rsplit(|byte| *byte == b'\n')
            .next()
            .is_some_and(is_no_newline_marker)
    {
        return Err(malformed(name, "patch does not end with a newline"));
    }
    let lines = split_lines(bytes);
    let mut entries = Vec::new();
    let mut index = 0;
    // Whether a `diff --git` section is open that has had no file entry
    // yet.  A section that carries only mode / `index` lines and no
    // `---`/`+++` hunk - git's shape for an empty-file add or delete or
    // a mode-only change - is rejected as unsupported instead of
    // silently skipped (which would half-apply a multi-file patch).
    let mut section_lacks_entry = false;
    let no_hunks = || {
        malformed(
            name,
            "git section has no hunks; empty-file or mode-only changes are unsupported",
        )
    };
    while index < lines.len() {
        let line = lines[index].bytes;
        let trimmed = strip_cr(line);
        if line.starts_with(b"Binary files ") || trimmed == b"GIT binary patch" {
            return Err(PatchError::Binary {
                patch: name.to_owned(),
            });
        }
        if [
            b"rename from ".as_slice(),
            b"rename to ",
            b"copy from ",
            b"copy to ",
        ]
        .iter()
        .any(|prefix| line.starts_with(prefix))
        {
            return Err(malformed(
                name,
                "git rename and copy headers are not supported",
            ));
        }
        if let Some(rest) = trimmed.strip_prefix(b"diff --git ") {
            if section_lacks_entry {
                return Err(no_hunks());
            }
            validate_diff_git_paths(name, rest)?;
            section_lacks_entry = true;
            index += 1;
            continue;
        }
        // A git mode line (`new file mode 120000`, `index a..b 120000`,
        // ...) naming a non-regular file - a symlink, submodule, or
        // directory - has no text-hunk representation; git emits a
        // `/dev/null` content hunk that would otherwise materialize a
        // plain file with the link target as its bytes.  Reject it.
        if let Some(mode) = git_file_mode(trimmed)
            && !mode.starts_with(b"100")
        {
            return Err(malformed(
                name,
                "non-regular git file mode is unsupported (symlink, submodule, or directory)",
            ));
        }
        if !line.starts_with(b"--- ") {
            // Outside file entries only git's own preamble may
            // appear, and only in its exact shape (see the module
            // doc: any free-text line could open a C comment or
            // string literal that hides the first `@@` from a
            // compiler, turning the patch file into a C/diff
            // polyglot).  This also rejects hunk-shaped lines the
            // hunk framing lost track of, which would otherwise
            // half-apply a corrupted patch.
            validate_git_preamble_line(name, trimmed)?;
            index += 1;
            continue;
        }
        section_lacks_entry = false;
        let (entry, next) = parse_file_entry(name, &lines, index)?;
        index = next;
        entries.push(entry);
    }
    // The final git section must also have produced a file entry.
    if section_lacks_entry {
        return Err(no_hunks());
    }
    if entries.is_empty() {
        return Err(malformed(name, "no file entries"));
    }
    // A faithful diff contains at most one entry per file - `git diff`
    // never repeats a path.  Beyond fidelity this bounds the apply
    // work: every modification re-reads and rewrites its whole target,
    // so repeated entries would let a 1 MiB patch amplify into
    // hundreds of gigabytes of I/O against a near-cap target
    // (thousands of alternating one-line modifications of the same
    // file), multiplied across the 16 declared patches.
    let mut seen = std::collections::HashSet::new();
    for entry in &entries {
        if !seen.insert(entry.path.as_str()) {
            return Err(malformed(name, "duplicate file entry for one path"));
        }
    }
    Ok(entries)
}

/// Parse one `---` / `+++` file entry starting at `lines[start]` (which
/// begins with `--- `), returning the entry and the index of the first
/// line after its hunks.
fn parse_file_entry<'a>(
    name: &str,
    lines: &[TextLine<'a>],
    start: usize,
) -> Result<(FileEntry<'a>, usize), PatchError> {
    let old_path = header_path(name, &lines[start].bytes[4..], "a")?;
    let mut index = start + 1;
    let new_line = lines
        .get(index)
        .ok_or_else(|| malformed(name, "expected a `+++` header after `---`"))?;
    if !new_line.bytes.starts_with(b"+++ ") {
        return Err(malformed(name, "expected a `+++` header after `---`"));
    }
    let new_path = header_path(name, &new_line.bytes[4..], "b")?;
    index += 1;

    let (path, op) = match (old_path, new_path) {
        (None, None) => {
            return Err(malformed(name, "both sides of a file entry are /dev/null"));
        }
        (None, Some(path)) => (path, FileOp::Create),
        (Some(path), None) => (path, FileOp::Delete),
        (Some(old), Some(new)) => {
            if old != new {
                return Err(malformed(
                    name,
                    "old and new file names disagree; renames are not supported",
                ));
            }
            (old, FileOp::Modify)
        }
    };

    let mut hunks = Vec::new();
    // A faithful diff's new-side start is fully determined: the
    // old-side start shifted by the net lines every earlier hunk
    // added or removed (a count-0 side anchors one line early).
    // `diff` and git always emit it that way, and the new side is
    // otherwise unused here - so without this check a corrupted or
    // hand-edited `+start` would apply silently.
    let mut delta: i128 = 0;
    while index < lines.len() && lines[index].bytes.starts_with(b"@@ -") {
        let (hunk, next) = parse_hunk(name, lines, index)?;
        index = next;
        let header = hunk.header();
        let mut expected = header.old_start as i128 + delta;
        if header.old_count == 0 {
            expected += 1;
        }
        if header.new_count == 0 {
            expected -= 1;
        }
        if header.new_start as i128 != expected {
            return Err(malformed(
                name,
                "hunk new-side start disagrees with the cumulative line delta",
            ));
        }
        delta += header.new_count as i128 - header.old_count as i128;
        hunks.push(hunk);
    }
    validate_entry_shape(name, op, &hunks)?;
    Ok((FileEntry { path, op, hunks }, index))
}

/// The git preamble lines that are a file mode and nothing else.
const GIT_MODE_PREFIXES: [&[u8]; 4] = [
    b"old mode ",
    b"new mode ",
    b"new file mode ",
    b"deleted file mode ",
];

/// The file mode a git preamble line declares, if any: the trailing
/// octal on `new file mode` / `deleted file mode` / `old mode` /
/// `new mode`, or on an `index <a>..<b> <mode>` line.  A regular file
/// is `100644` / `100755`; anything else (`120000` symlink, `160000`
/// submodule, `040000` directory) has no text-hunk representation.
fn git_file_mode(line: &[u8]) -> Option<&[u8]> {
    for prefix in GIT_MODE_PREFIXES {
        if let Some(mode) = line.strip_prefix(prefix) {
            return Some(mode);
        }
    }
    // `index <old>..<new> <mode>`: the mode is the last space-separated
    // field, present only when the blob mode is unchanged.
    if line.starts_with(b"index ") {
        let mode = line.rsplit(|byte| *byte == b' ').next()?;
        if mode.len() == 6 && mode.iter().all(u8::is_ascii_digit) {
            return Some(mode);
        }
    }
    None
}

/// Validate a non-entry line against git's diff preamble grammar:
/// `index <hex>..<hex>[ <mode>]` or one of the four mode lines, each
/// in its exact shape.  Anything else is free text, which
/// [`parse_patch`] rejects outright.
fn validate_git_preamble_line(patch: &str, line: &[u8]) -> Result<(), PatchError> {
    if let Some(rest) = line.strip_prefix(b"index ") {
        return validate_index_line(patch, rest);
    }
    for prefix in GIT_MODE_PREFIXES {
        if let Some(mode) = line.strip_prefix(prefix) {
            return if is_octal_mode(mode) {
                Ok(())
            } else {
                Err(malformed(patch, "malformed git mode line"))
            };
        }
    }
    Err(malformed(patch, "content outside the unified diff grammar"))
}

/// Validate the remainder of an `index ` line: two non-empty hex blob
/// names joined by `..`, optionally followed by one space and a
/// six-digit octal mode.
fn validate_index_line(patch: &str, rest: &[u8]) -> Result<(), PatchError> {
    let err = || malformed(patch, "malformed git index line");
    let (hashes, mode) = match rest.iter().position(|byte| *byte == b' ') {
        Some(space) => (&rest[..space], Some(&rest[space + 1..])),
        None => (rest, None),
    };
    if mode.is_some_and(|mode| !is_octal_mode(mode)) {
        return Err(err());
    }
    let dots = hashes
        .windows(2)
        .position(|pair| pair == b"..")
        .ok_or_else(err)?;
    for hash in [&hashes[..dots], &hashes[dots + 2..]] {
        if hash.is_empty() || hash.len() > 64 || !hash.iter().all(u8::is_ascii_hexdigit) {
            return Err(err());
        }
    }
    Ok(())
}

fn is_octal_mode(mode: &[u8]) -> bool {
    mode.len() == 6 && mode.iter().all(|byte| (b'0'..=b'7').contains(byte))
}

/// Validate the remainder of a `diff --git` line: exactly git's
/// `a/<path> b/<path>` for one identical safe path, in the plain or
/// the quoted spelling.  The authoritative paths come from the
/// `---`/`+++` headers; this line is validated only so it cannot
/// carry free text (see the module doc).
fn validate_diff_git_paths(patch: &str, rest: &[u8]) -> Result<(), PatchError> {
    let err = || malformed(patch, "malformed diff --git paths");
    let (old, new) = if rest.first() == Some(&b'"') {
        let (old, after) = decode_git_quoted_path(rest).ok_or_else(err)?;
        let second = after.strip_prefix(b" ").ok_or_else(err)?;
        if second.first() != Some(&b'"') {
            return Err(err());
        }
        let (new, tail) = decode_git_quoted_path(second).ok_or_else(err)?;
        if !tail.is_empty() {
            return Err(err());
        }
        (old, new)
    } else {
        // Unquoted, both sides name the same path (renames are
        // rejected), so the split point is fixed by length even when
        // the path contains spaces: `a/P b/P`.
        if rest.len() < 5 || !(rest.len() - 5).is_multiple_of(2) {
            return Err(err());
        }
        let path_len = (rest.len() - 5) / 2;
        if rest[2 + path_len] != b' ' {
            return Err(err());
        }
        (rest[..2 + path_len].to_vec(), rest[3 + path_len..].to_vec())
    };
    let stripped = |side: &[u8], prefix: &[u8]| -> Option<String> {
        let stripped = side.strip_prefix(prefix)?;
        let text = std::str::from_utf8(stripped).ok()?;
        cabin_core::upstream::is_safe_archive_path(text).then(|| text.to_owned())
    };
    match (stripped(&old, b"a/"), stripped(&new, b"b/")) {
        (Some(old), Some(new)) if old == new => Ok(()),
        _ => Err(err()),
    }
}

/// GNU diff appends a tab plus a timestamp to `---`/`+++` headers.
/// That trailer is the one free-text field the grammar would
/// otherwise admit before the first hunk, so it is held to the
/// timestamp alphabet: alphanumerics and `: . , + -` and space -
/// nothing that can open or extend a C/C++ comment, string, char
/// literal, line splice, or trigraph (`/`, `*`, `"`, `'`, `\`, `?`).
fn validate_header_trailer(patch: &str, trailer: &[u8]) -> Result<(), PatchError> {
    if trailer.is_empty() {
        return Ok(());
    }
    let timestamp = trailer
        .strip_prefix(b"\t")
        .ok_or_else(|| malformed(patch, "invalid header timestamp"))?;
    if timestamp.iter().all(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b' ' | b':' | b'.' | b',' | b'+' | b'-')
    }) {
        Ok(())
    } else {
        Err(malformed(patch, "invalid header timestamp"))
    }
}

/// A file entry must carry hunks, and a creation or deletion must be
/// the one shape `diff` emits for it: a single hunk against the
/// empty side.  Anything else is not a faithful unified diff of the
/// change.
fn validate_entry_shape(name: &str, op: FileOp, hunks: &[Hunk<'_>]) -> Result<(), PatchError> {
    let Some(first) = hunks.first() else {
        return Err(malformed(name, "file entry has no hunks"));
    };
    match op {
        FileOp::Create => {
            if hunks.len() != 1 || first.header().old_count != 0 {
                return Err(malformed(
                    name,
                    "a file creation must be a single hunk against an empty file",
                ));
            }
        }
        FileOp::Delete => {
            if hunks.len() != 1 || first.header().new_count != 0 {
                return Err(malformed(
                    name,
                    "a file deletion must be a single hunk removing every line",
                ));
            }
        }
        FileOp::Modify => {}
    }
    Ok(())
}

/// Parse a `---` / `+++` header path: everything up to the first tab
/// (GNU diff appends a tab plus a timestamp there; git, a bare tab
/// after a path containing a space), `-p1` stripped.
/// `expected_prefix` is the exact component the `-p1` strip discards -
/// `a` on the old side, `b` on the new.  `None` is `/dev/null`.
fn header_path(
    patch: &str,
    raw: &[u8],
    expected_prefix: &str,
) -> Result<Option<String>, PatchError> {
    let raw = strip_cr(raw);
    let unsafe_path = |value: &[u8]| PatchError::UnsafePath {
        patch: patch.to_owned(),
        value: String::from_utf8_lossy(value).into_owned(),
    };
    // A path git had to quote (`core.quotePath`, on by default) is
    // wrapped in double quotes with C-style escapes; a plain path is
    // taken verbatim up to the first tab.  Decoding the quoted form
    // means ordinary `git diff` output for a non-ASCII filename
    // (`--- "a/caf\303\251.c"`) applies without the user changing
    // their Git configuration.
    let decoded = if raw.first() == Some(&b'"') {
        let (decoded, trailer) = decode_git_quoted_path(raw).ok_or_else(|| unsafe_path(raw))?;
        validate_header_trailer(patch, trailer)?;
        decoded
    } else {
        let end = raw
            .iter()
            .position(|byte| *byte == b'\t')
            .unwrap_or(raw.len());
        validate_header_trailer(patch, &raw[end..])?;
        raw[..end].to_vec()
    };
    if decoded == b"/dev/null" {
        return Ok(None);
    }
    let text = std::str::from_utf8(&decoded).map_err(|_| unsafe_path(&decoded))?;
    // Fixed `-p1`: the discarded component must be git's exact `a` /
    // `b`, the only prefixes `git diff` emits at this strip level (the
    // `diff --git` line is held to the same pair).  Accepting an
    // arbitrary non-empty component would leave a free-text field in
    // a file the rebuilt tree takes as it is - the
    // C/diff-polyglot hole the module doc's grammar argument closes.
    let (prefix, stripped) = text.split_once('/').ok_or_else(|| unsafe_path(&decoded))?;
    if prefix != expected_prefix || !cabin_core::upstream::is_safe_archive_path(stripped) {
        return Err(unsafe_path(&decoded));
    }
    Ok(Some(stripped.to_owned()))
}

/// Decode git's quoted-path form: a `"`-delimited string with C-style
/// escapes (`\NNN` octal, `\a \b \t \n \v \f \r`, `\"`, `\\`).  The
/// decoded bytes are the raw filename; the caller validates them and
/// whatever follows the closing quote (a header timestamp, the second
/// path of a `diff --git` line).  Returns `None` for anything not a
/// well-formed quoted path (unterminated, or a stray escape).
fn decode_git_quoted_path(raw: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    if raw.first() != Some(&b'"') {
        return None;
    }
    let mut out = Vec::new();
    let mut index = 1;
    loop {
        let byte = *raw.get(index)?;
        index += 1;
        match byte {
            b'"' => break,
            b'\\' => {
                let escaped = *raw.get(index)?;
                index += 1;
                match escaped {
                    b'a' => out.push(0x07),
                    b'b' => out.push(0x08),
                    b't' => out.push(b'\t'),
                    b'n' => out.push(b'\n'),
                    b'v' => out.push(0x0b),
                    b'f' => out.push(0x0c),
                    b'r' => out.push(b'\r'),
                    b'"' => out.push(b'"'),
                    b'\\' => out.push(b'\\'),
                    d0 @ b'0'..=b'7' => {
                        // Exactly three octal digits, as git emits.
                        let d1 = *raw.get(index)?;
                        let d2 = *raw.get(index + 1)?;
                        index += 2;
                        if !d1.is_ascii_digit() || d1 > b'7' || !d2.is_ascii_digit() || d2 > b'7' {
                            return None;
                        }
                        let value = (u32::from(d0 - b'0') << 6)
                            | (u32::from(d1 - b'0') << 3)
                            | u32::from(d2 - b'0');
                        out.push(u8::try_from(value).ok()?);
                    }
                    _ => return None,
                }
            }
            byte => out.push(byte),
        }
    }
    Some((out, &raw[index..]))
}

/// Parse the hunk starting at `lines[start]` (which begins with
/// `@@ -`).  Returns the hunk and the index of the first line after it.
fn parse_hunk<'a>(
    patch: &str,
    lines: &[TextLine<'a>],
    start: usize,
) -> Result<(Hunk<'a>, usize), PatchError> {
    let after = start + 1;
    let header = parse_hunk_header(strip_cr(lines[start].bytes))
        .ok_or_else(|| malformed(patch, "invalid hunk header"))?;
    let (hunk, taken) =
        read_hunk(header, &lines[after..]).map_err(|detail| malformed(patch, detail))?;
    Ok((hunk, after + taken))
}

/// Parse `@@ -<start>[,<count>] +<start>[,<count>] @@...`.  Absent
/// counts default to 1.
fn parse_hunk_header(header: &[u8]) -> Option<Header> {
    // The section heading need not be UTF-8: GNU `diff -p` cuts it at a
    // byte count.  Elsewhere the replacement character is refused.
    let text = String::from_utf8_lossy(header);
    let rest = text.strip_prefix("@@ -")?;
    let (old, rest) = rest.split_once(" +")?;
    let (new, rest) = rest.split_once(" @@")?;
    // Anything after the closing `@@` is a section heading; it must
    // be empty or begin with a space.
    if !rest.is_empty() && !rest.starts_with(' ') {
        return None;
    }
    let (old_start, old_count) = parse_range(old)?;
    let (new_start, new_count) = parse_range(new)?;
    Some(Header {
        old_start,
        old_count,
        new_start,
        new_count,
    })
}

fn parse_range(range: &str) -> Option<(usize, usize)> {
    // Git emits bare digits; `str::parse::<usize>` alone would accept a leading `+`.
    if !range.bytes().all(|b| b.is_ascii_digit() || b == b',') {
        return None;
    }
    let (start, count) = match range.split_once(',') {
        Some((start, count)) => (start, count.parse().ok()?),
        None => (range, 1),
    };
    Some((start.parse().ok()?, count))
}

/// Apply one file entry to the tree.
fn apply_file_entry(
    root: &Path,
    patch: &str,
    entry: &FileEntry<'_>,
    work: &mut u64,
    listings: &mut Listings,
) -> Result<(), PatchError> {
    let target = root.join(Path::new(&entry.path));
    match entry.op {
        FileOp::Create => {
            // The tree holds no symlinks (extraction skips them), so
            // `create_would_conflict`'s per-component scan is sufficient.
            let conflict =
                create_conflicts(root, &entry.path, listings).map_err(|source| PatchError::Io {
                    path: target.clone(),
                    source,
                })?;
            if conflict {
                return Err(PatchError::TargetConflict {
                    patch: patch.to_owned(),
                    file: entry.path.clone(),
                });
            }
            let content = new_content(patch, entry, &[])?;
            check_output_size(patch, entry, &content, work)?;
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|source| PatchError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
            }
            fs::write(&target, content).map_err(|source| PatchError::Io {
                path: target,
                source,
            })?;
            listings.created(root, &entry.path);
            Ok(())
        }
        FileOp::Modify | FileOp::Delete => {
            // Case-exact existence: the Linux verifier looks the target
            // up case-sensitively, so a case-mismatched header (`Src/Foo.c`
            // for `src/foo.c`) that a case-insensitive host would match
            // must be a `missing target` here too - otherwise
            // preparation succeeds locally for a package the verifier
            // rejects.
            let exists =
                is_case_exact(root, &entry.path, listings).map_err(|source| PatchError::Io {
                    path: target.clone(),
                    source,
                })?;
            if !exists {
                return Err(PatchError::MissingTarget {
                    patch: patch.to_owned(),
                    file: entry.path.clone(),
                });
            }
            // One explicit stat, not `is_file()`: a failed metadata
            // lookup must stay an operational `Io` (the verifier
            // leaves the version pending), never collapse into the
            // deterministic `TargetConflict` rejection.
            let metadata = target.metadata().map_err(|source| PatchError::Io {
                path: target.clone(),
                source,
            })?;
            if !metadata.is_file() {
                return Err(PatchError::TargetConflict {
                    patch: patch.to_owned(),
                    file: entry.path.clone(),
                });
            }
            // Bound the target before reading it: `split_lines`
            // allocates a line record per line, so a many-newline
            // file within the extraction caps would amplify into
            // gigabytes of metadata.
            let size = metadata.len();
            if size > MAX_PATCH_TARGET_BYTES {
                return Err(PatchError::TargetTooLarge {
                    patch: patch.to_owned(),
                    file: entry.path.clone(),
                    size,
                    limit: MAX_PATCH_TARGET_BYTES,
                    unit: "bytes",
                });
            }
            // Charge the read before performing it: re-reading a
            // near-cap target once per declared patch is the other half
            // of the amplification the budget bounds.
            charge_work(work, size)?;
            let old_bytes = fs::read(&target).map_err(|source| PatchError::Io {
                path: target.clone(),
                source,
            })?;
            check_line_cap(patch, entry, &old_bytes)?;
            let old_lines = split_lines(&old_bytes);
            let content = new_content(patch, entry, &old_lines)?;
            if entry.op == FileOp::Delete {
                // The single deletion hunk must have consumed the
                // whole file; leftover bytes mean the patch was
                // diffed against something else.
                if !content.is_empty() {
                    return Err(PatchError::ContextMismatch {
                        patch: patch.to_owned(),
                        file: entry.path.clone(),
                    });
                }
                fs::remove_file(&target).map_err(|source| PatchError::Io {
                    path: target,
                    source,
                })?;
                listings.deleted(root, &entry.path);
                return Ok(());
            }
            // The output cap holds too: a patch that grows a
            // near-cap target past the limit (or many patches each
            // adding to the same file) would otherwise materialize a
            // file the next patch cannot even read.
            check_output_size(patch, entry, &content, work)?;
            fs::write(&target, content).map_err(|source| PatchError::Io {
                path: target,
                source,
            })
        }
    }
}

/// Charge `bytes` against the slice-wide work budget.  Every byte the
/// application reads from or writes to the tree is charged, so a
/// declaration cannot multiply a small patch input into gigabytes of
/// scratch I/O by having each of its patches touch every large file.
fn charge_work(work: &mut u64, bytes: u64) -> Result<(), PatchError> {
    *work = work.saturating_add(bytes);
    if *work > MAX_PATCH_WORK_BYTES {
        return Err(PatchError::WorkBudgetExceeded {
            total: *work,
            limit: MAX_PATCH_WORK_BYTES,
        });
    }
    Ok(())
}

/// Reject a patched or created file whose assembled size exceeds the
/// per-target byte or line cap, keeping every materialized file
/// within both bounds the read side relies on - a later patch (or a
/// re-run) must never find a target this application produced over
/// either cap.
fn check_output_size(
    patch: &str,
    entry: &FileEntry<'_>,
    content: &[u8],
    work: &mut u64,
) -> Result<(), PatchError> {
    charge_work(work, content.len() as u64)?;
    if content.len() as u64 > MAX_PATCH_TARGET_BYTES {
        return Err(PatchError::TargetTooLarge {
            patch: patch.to_owned(),
            file: entry.path.clone(),
            size: content.len() as u64,
            limit: MAX_PATCH_TARGET_BYTES,
            unit: "bytes",
        });
    }
    check_line_cap(patch, entry, content)
}

fn check_line_cap(patch: &str, entry: &FileEntry<'_>, bytes: &[u8]) -> Result<(), PatchError> {
    // A plain scan, not the `bytecount` crate: this runs at most twice
    // for each file entry of a patch, over an already-capped (≤16 MiB)
    // buffer, not worth a dependency.
    #[allow(clippy::naive_bytecount)]
    let line_count = bytes.iter().filter(|byte| **byte == b'\n').count() + 1;
    if line_count > MAX_PATCH_TARGET_LINES {
        return Err(PatchError::TargetTooLarge {
            patch: patch.to_owned(),
            file: entry.path.clone(),
            size: line_count as u64,
            limit: MAX_PATCH_TARGET_LINES as u64,
            unit: "lines",
        });
    }
    Ok(())
}

/// Whether `rel` (a forward-slash relative path) names an entry under
/// `root` whose every component matches a real directory entry
/// byte-for-byte.  Unlike `Path::exists`, this is case-sensitive on
/// every host, so a case-mismatched path a case-insensitive
/// filesystem would resolve is reported absent - matching the Linux
/// verifier's case-sensitive lookup and keeping behavior
/// platform-independent.  The trees involved hold no symlinks (extraction skips them), so a
/// plain per-component `read_dir` scan is sufficient.
///
/// # Errors
/// The underlying `read_dir` failure when a directory on the path
/// cannot be scanned - a filesystem fault the caller must treat as
/// operational (leave pending), never as an absent component.
pub(crate) fn path_is_case_exact(root: &Path, rel: &str) -> io::Result<bool> {
    is_case_exact(root, rel, &mut Listings::default())
}

/// Whether `root` holds a regular file spelled exactly `rel`.
///
/// # Errors
/// As for [`path_is_case_exact`].
pub(crate) fn is_exact_file(root: &Path, rel: &str) -> io::Result<bool> {
    Ok(path_is_case_exact(root, rel)? && root.join(rel).is_file())
}

/// Whether a file may be written at `rel` under `root` so that every
/// filesystem gets the same tree: it replaces a regular file of that
/// exact spelling, or it is a new path that [`create_would_conflict`]
/// allows.
///
/// # Errors
/// As for the two checks.
pub(crate) fn may_write(root: &Path, rel: &str) -> io::Result<bool> {
    Ok(is_exact_file(root, rel)? || !create_would_conflict(root, rel)?)
}

fn is_case_exact(root: &Path, rel: &str, listings: &mut Listings) -> io::Result<bool> {
    let mut current = root.to_path_buf();
    for component in rel.split('/') {
        match listings.find(&current, component) {
            Ok(Found::Exact) => current.push(component),
            Ok(Found::Respelled | Found::Nothing) => return Ok(false),
            // A missing directory, or a non-directory on the path
            // (an earlier component is a regular file), means the
            // path deterministically does not exist - absent, not an
            // operational fault.  Every other error is a real
            // filesystem fault and propagates.
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(false);
            }
            Err(err) => return Err(err),
        }
    }
    Ok(true)
}

/// The names in each directory looked at so far, by their collision
/// fold.  A directory is read once, and the patches' own changes are
/// recorded, so the cost of a series does not grow with the files it
/// touches times the files beside them.
///
/// Outside Verus: it has no specification for [`fs::read_dir`], a map
/// keyed by [`PathBuf`], or the collision fold.  That a listing still
/// names what the directory holds rests on every creation and removal
/// in [`apply_file_entry`] being recorded, which
/// `a_series_sees_the_names_it_created_and_deleted` tests.
#[derive(Default)]
struct Listings(HashMap<PathBuf, HashMap<String, Vec<String>>>);

/// What a directory holds under one name.
enum Found {
    /// An entry spelled exactly so.
    Exact,
    /// Only entries whose names have the same collision fold.
    Respelled,
    Nothing,
}

impl Listings {
    fn find(&mut self, dir: &Path, name: &str) -> io::Result<Found> {
        if !self.0.contains_key(dir) {
            let mut names = HashMap::<_, Vec<_>>::new();
            for entry in fs::read_dir(dir)? {
                // A non-UTF-8 name cannot collide with a validated UTF-8
                // component under any folding.
                if let Ok(name) = entry?.file_name().into_string() {
                    names
                        .entry(fold_for_collision(&name))
                        .or_default()
                        .push(name);
                }
            }
            self.0.insert(dir.to_path_buf(), names);
        }
        Ok(match self.0[dir].get(&fold_for_collision(name)) {
            Some(same) if same.iter().any(|entry| entry == name) => Found::Exact,
            Some(same) if !same.is_empty() => Found::Respelled,
            _ => Found::Nothing,
        })
    }

    /// Record that `rel` and its missing ancestors were created under
    /// `root`.  A directory not read yet needs no record.
    fn created(&mut self, root: &Path, rel: &str) {
        let mut dir = root.to_path_buf();
        for component in rel.split('/') {
            if let Some(names) = self.0.get_mut(&dir) {
                let same = names.entry(fold_for_collision(component)).or_default();
                if !same.iter().any(|entry| entry == component) {
                    same.push(component.to_owned());
                }
            }
            dir.push(component);
        }
    }

    /// Record that the file `rel` under `root` was deleted.
    fn deleted(&mut self, root: &Path, rel: &str) {
        let file = root.join(rel);
        let name = rel.rsplit('/').next().unwrap_or(rel);
        if let Some(names) = file.parent().and_then(|dir| self.0.get_mut(dir))
            && let Some(same) = names.get_mut(&fold_for_collision(name))
        {
            same.retain(|entry| entry != name);
        }
    }
}

/// The collision key: the package archive's case-conflict fold.  Its
/// normalization step matters on macOS, whose filesystems resolve
/// lookups normalization-insensitively: an upstream entry stored in
/// decomposed form (`e\u{301}toile.c`) and a creation target spelled
/// composed (`\u{e9}toile.c`) alias the same file there but are two
/// distinct entries on Linux, so treating them as distinct would let
/// preparation silently overwrite the upstream file on macOS while
/// the Linux verifier materializes both.
fn fold_for_collision(name: &str) -> String {
    cabin_core::upstream::collision_fold(name)
}

/// Whether creating `rel` under `root` would conflict with an existing
/// entry: the leaf already exists, an ancestor is a regular file, or -
/// the case-sensitivity guard - a component only case-collides with an
/// existing entry.  The last case matters on a case-insensitive host,
/// where `create_dir_all` would silently reuse a differently-cased
/// directory (`src/` for a declared `Src/`), diverging from the
/// case-sensitive Linux verifier that would materialize a distinct
/// path and then reject the resulting case conflict.  Collisions
/// compare under the collision fold (the package archive's
/// case-conflict rule, so `Ä/` vs `ä/` is caught too, and a decomposed
/// and a composed spelling of the same name collide, matching macOS's
/// normalization-insensitive lookups).
///
/// # Errors
/// The underlying `read_dir` or ancestor `metadata` failure when the
/// path cannot be inspected - an operational fault, never a "no
/// conflict" and never a deterministic conflict.
pub(crate) fn create_would_conflict(root: &Path, rel: &str) -> io::Result<bool> {
    create_conflicts(root, rel, &mut Listings::default())
}

fn create_conflicts(root: &Path, rel: &str, listings: &mut Listings) -> io::Result<bool> {
    let mut current = root.to_path_buf();
    let mut components = rel.split('/').peekable();
    while let Some(component) = components.next() {
        match listings.find(&current, component)? {
            Found::Exact => {}
            // A case-only collision conflicts.
            Found::Respelled => return Ok(true),
            // This component and everything below it is new.
            Found::Nothing => return Ok(false),
        }
        // The leaf already exists, or an ancestor does; descend and
        // require each ancestor to be a directory.
        if components.peek().is_none() {
            return Ok(true);
        }
        current.push(component);
        // An explicit stat, not `is_dir()`: a failed lookup on an
        // entry the listing holds is operational and must propagate,
        // not report a deterministic conflict.
        if !fs::metadata(&current)?.is_dir() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The new bytes of `entry`'s file, whose lines are `old`.
fn new_content(
    patch: &str,
    entry: &FileEntry<'_>,
    old: &[TextLine<'_>],
) -> Result<Vec<u8>, PatchError> {
    assemble(old, &entry.hunks).map_err(|refusal| match refusal {
        Refusal::Order => malformed(patch, "hunks overlap or are out of order"),
        Refusal::Mismatch => PatchError::ContextMismatch {
            patch: patch.to_owned(),
            file: entry.path.clone(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use std::assert_matches;

    fn tree(files: &[(&str, &str)]) -> TempDir {
        let dir = TempDir::new().unwrap();
        for (path, content) in files {
            dir.child(path).write_str(content).unwrap();
        }
        dir
    }

    fn apply(dir: &TempDir, patch: &str) -> Result<(), PatchError> {
        apply_unified_patches(
            dir.path(),
            &[PatchInput {
                name: "patches/test.patch",
                bytes: patch.as_bytes(),
            }],
        )
    }

    fn read(dir: &TempDir, path: &str) -> Vec<u8> {
        fs::read(dir.child(path).path()).unwrap()
    }

    #[test]
    fn modifies_a_file_byte_exactly() {
        let dir = tree(&[(
            "src/lib.c",
            "int a() { return 1; }\nint b() { return 2; }\n",
        )]);
        apply(
            &dir,
            r"--- a/src/lib.c
+++ b/src/lib.c
@@ -1,2 +1,2 @@
 int a() { return 1; }
-int b() { return 2; }
+int b() { return 3; }
",
        )
        .unwrap();
        assert_eq!(
            read(&dir, "src/lib.c"),
            b"int a() { return 1; }\nint b() { return 3; }\n"
        );
    }

    #[test]
    fn accepts_strict_git_preamble_and_header_timestamps() {
        let dir = tree(&[("Makefile", "all:\n\techo hi\n")]);
        apply(
            &dir,
            "diff --git a/Makefile b/Makefile\n\
             index 0000000..1111111 100644\n\
             --- a/Makefile\t2026-01-01 00:00:00\n\
             +++ b/Makefile\t2026-01-02 00:00:00\n\
             @@ -1,2 +1,2 @@\n \
             all:\n\
             -\techo hi\n\
             +\techo bye\n",
        )
        .unwrap();
        assert_eq!(read(&dir, "Makefile"), b"all:\n\techo bye\n");
    }

    #[test]
    fn free_text_around_the_diff_is_rejected() {
        // Free text is how a C/diff polyglot smuggles compilable
        // source into a file the rebuilt tree takes as it is:
        // C code before the diff, or a comment opener in a
        // loosely-checked preamble field would let the same bytes be
        // both a valid patch and a valid translation unit.  Every
        // such shape must die on the grammar check.
        let dir = tree(&[("a.txt", "x\n")]);
        for (patch, why) in [
            (
                r"int evil(void);
/*
--- a/a.txt
+++ b/a.txt
@@ -1,1 +1,1 @@
-x
+y
",
                "C code and a comment opener before the diff",
            ),
            (
                "--- a/a.txt\n+++ b/a.txt\n@@ -1,1 +1,1 @@\n-x\n+y\n-- \nsig\n",
                "format-patch signature trailer",
            ),
            (
                r"index /* 100644
--- a/a.txt
+++ b/a.txt
@@ -1,1 +1,1 @@
-x
+y
",
                "free text in an index line",
            ),
            (
                r"diff --git a/a.txt b/a.txt
new file mode 100644 /*
--- a/a.txt
+++ b/a.txt
@@ -1,1 +1,1 @@
-x
+y
",
                "free text after a mode",
            ),
            (
                r"diff --git a/a.txt /* b/a.txt */
--- a/a.txt
+++ b/a.txt
@@ -1,1 +1,1 @@
-x
+y
",
                "free text in diff --git paths",
            ),
            (
                "--- a/a.txt\t/*\n+++ b/a.txt\n@@ -1,1 +1,1 @@\n-x\n+y\n",
                "comment opener in a header timestamp",
            ),
        ] {
            let err = apply(&dir, patch).unwrap_err();
            assert_matches!(err, PatchError::Malformed { .. }, "{why}: {err:?}");
        }
    }

    #[test]
    fn create_would_conflict_rejects_case_mismatched_ancestors() {
        // On any host this is case-sensitive: creating `Src/new.c`
        // when `src/` exists is a conflict (a case-insensitive host
        // would reuse `src/`, diverging from the Linux verifier).
        let dir = tree(&[("src/existing.c", "x\n"), ("ä/keep.c", "x\n")]);
        let conflict = |rel| create_would_conflict(dir.path(), rel).unwrap();
        assert!(conflict("Src/new.c"));
        assert!(conflict("src/existing.c")); // leaf exists
        assert!(conflict("src/existing.c/deeper.c")); // ancestor is a file
        // Unicode-folded ancestor collision, not just ASCII.
        assert!(conflict("Ä/new.c"));
        // A genuinely new path (exact-cased ancestor) is fine.
        assert!(!conflict("src/new.c"));
        assert!(!conflict("include/new.h"));
    }

    /// A directory is read once for a whole series, so what the series
    /// itself creates and deletes there has to be seen.
    #[test]
    fn a_series_sees_the_names_it_created_and_deleted() {
        let create = |path: &str| format!("--- /dev/null\n+++ b/{path}\n@@ -0,0 +1 @@\n+x\n");
        let delete = |path: &str| format!("--- a/{path}\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n");
        let modify = |path: &str| format!("--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n-x\n+y\n");
        let run = |patches: &[String]| {
            let dir = tree(&[("src/old.c", "x\n"), ("src/keep.c", "x\n")]);
            let patches: Vec<_> = patches
                .iter()
                .map(|patch| PatchInput {
                    name: "patches/test.patch",
                    bytes: patch.as_bytes(),
                })
                .collect();
            apply_unified_patches(dir.path(), &patches)
        };

        // Another spelling of a file, and of a directory, just created.
        for (first, second) in [("src/new.c", "src/New.c"), ("src/sub/a.c", "src/Sub/b.c")] {
            let err = run(&[create(first), create(second)]).unwrap_err();
            assert_matches!(err, PatchError::TargetConflict { .. }, "{second}");
        }
        // The same directory again, and the file it holds now.
        run(&[create("src/sub/a.c"), create("src/sub/b.c")]).unwrap();
        run(&[create("src/new.c"), modify("src/new.c")]).unwrap();
        // A deleted name is free, however it is spelled, and gone.
        run(&[delete("src/old.c"), create("src/Old.c")]).unwrap();
        let err = run(&[delete("src/old.c"), modify("src/old.c")]).unwrap_err();
        assert_matches!(err, PatchError::MissingTarget { .. });
    }

    /// Where the file system tells case apart, a directory can hold two
    /// spellings of one name.  Recorded and not created, so that every
    /// host checks it.
    #[test]
    fn a_listing_keeps_every_spelling_of_a_name() {
        let dir = tree(&[]);
        let root = dir.path();
        let mut listings = Listings::default();
        assert!(matches!(
            listings.find(root, "a.c").unwrap(),
            Found::Nothing
        ));
        listings.created(root, "A.c");
        listings.created(root, "a.c");
        assert!(matches!(listings.find(root, "A.c").unwrap(), Found::Exact));
        assert!(matches!(listings.find(root, "a.c").unwrap(), Found::Exact));
        listings.deleted(root, "a.c");
        assert!(matches!(listings.find(root, "A.c").unwrap(), Found::Exact));
        assert!(matches!(
            listings.find(root, "a.c").unwrap(),
            Found::Respelled
        ));
    }

    #[test]
    fn creates_and_deletes_files() {
        let dir = tree(&[("gone.h", "#define GONE 1\n")]);
        apply(
            &dir,
            r"--- /dev/null
+++ b/include/new.h
@@ -0,0 +1,2 @@
+#pragma once
+int added(void);
--- a/gone.h
+++ /dev/null
@@ -1,1 +0,0 @@
-#define GONE 1
",
        )
        .unwrap();
        assert_eq!(
            read(&dir, "include/new.h"),
            b"#pragma once\nint added(void);\n"
        );
        assert!(!dir.child("gone.h").path().exists());
    }

    #[test]
    fn applies_declared_patches_in_order() {
        // The second patch's context only exists after the first one
        // applied, so success proves declaration-order application.
        let dir = tree(&[("conf.h", "#define A 1\n")]);
        let first = PatchInput {
            name: "patches/0001.patch",
            bytes: br"--- a/conf.h
+++ b/conf.h
@@ -1,1 +1,1 @@
-#define A 1
+#define A 2
",
        };
        let second = PatchInput {
            name: "patches/0002.patch",
            bytes: br"--- a/conf.h
+++ b/conf.h
@@ -1,1 +1,2 @@
 #define A 2
+#define B 1
",
        };
        apply_unified_patches(dir.path(), &[first, second]).unwrap();
        assert_eq!(read(&dir, "conf.h"), b"#define A 2\n#define B 1\n");

        // Reversed order is a deterministic context mismatch.
        let dir = tree(&[("conf.h", "#define A 1\n")]);
        let err = apply_unified_patches(dir.path(), &[second, first]).unwrap_err();
        assert_matches!(err, PatchError::ContextMismatch { .. });
    }

    #[test]
    fn later_hunks_and_files_see_earlier_edits_within_one_patch() {
        let dir = tree(&[("a.txt", "one\ntwo\nthree\nfour\nfive\r\nsix")]);
        apply(
            &dir,
            r"--- a/a.txt
+++ b/a.txt
@@ -1,2 +1,2 @@
-one
+ONE
 two
@@ -4,1 +4,1 @@
-four
+FOUR
",
        )
        .unwrap();
        assert_eq!(read(&dir, "a.txt"), b"ONE\ntwo\nthree\nFOUR\nfive\r\nsix");
    }

    #[test]
    fn preserves_crlf_content_byte_exactly() {
        // The target mixes CRLF and LF lines; the patch's context
        // carries the exact bytes, so the untouched CRLF line
        // survives and the replacement's ending is exactly what the
        // patch says.
        let dir = tree(&[("mixed.txt", "crlf line\r\nlf line\nlast\r\n")]);
        apply(
            &dir,
            "--- a/mixed.txt\n\
             +++ b/mixed.txt\n\
             @@ -1,3 +1,3 @@\n \
             crlf line\r\n \
             lf line\n\
             -last\r\n\
             +replaced\r\n",
        )
        .unwrap();
        assert_eq!(
            read(&dir, "mixed.txt"),
            b"crlf line\r\nlf line\nreplaced\r\n"
        );
    }

    #[test]
    fn line_ending_divergence_is_a_context_mismatch() {
        // LF context against CRLF content: no normalization, no fuzz.
        let dir = tree(&[("mixed.txt", "hello\r\n")]);
        let err = apply(
            &dir,
            r"--- a/mixed.txt
+++ b/mixed.txt
@@ -1,1 +1,1 @@
-hello
+goodbye
",
        )
        .unwrap_err();
        assert_matches!(err, PatchError::ContextMismatch { .. });
    }

    #[test]
    fn no_newline_markers_match_and_produce_unterminated_lines() {
        let dir = tree(&[("frag.txt", "line\nend")]);
        apply(
            &dir,
            r"--- a/frag.txt
+++ b/frag.txt
@@ -1,2 +1,2 @@
 line
-end
\ No newline at end of file
+end!
\ No newline at end of file
",
        )
        .unwrap();
        assert_eq!(read(&dir, "frag.txt"), b"line\nend!");
    }

    #[test]
    fn missing_trailing_newline_must_be_declared() {
        // The file ends without a newline but the patch's removed
        // line claims one: byte-exact matching rejects it.
        let dir = tree(&[("frag.txt", "end")]);
        let err = apply(
            &dir,
            r"--- a/frag.txt
+++ b/frag.txt
@@ -1,1 +1,1 @@
-end
+end!
",
        )
        .unwrap_err();
        assert_matches!(err, PatchError::ContextMismatch { .. });
    }

    #[test]
    fn a_patch_not_ending_in_newline_is_rejected() {
        // The patch's own last content line lost its terminator
        // (truncation, or a tool that omits the final newline).  Left
        // unchecked this would be silently reinterpreted as "the
        // target's last line has no newline"; git reports the same
        // bytes as a corrupt patch.
        let dir = tree(&[("a.txt", "old\n")]);
        let err = apply(
            &dir,
            r"--- a/a.txt
+++ b/a.txt
@@ -1,1 +1,1 @@
-old
+new",
        )
        .unwrap_err();
        assert_matches!(err, PatchError::Malformed { .. });
        assert_eq!(read(&dir, "a.txt"), b"old\n", "no partial application");

        // A truncated creation is rejected the same way, so the file
        // is never created from an incomplete final line.
        let err = apply(
            &dir,
            r"--- /dev/null
+++ b/n.h
@@ -0,0 +1,1 @@
+#pragma on",
        )
        .unwrap_err();
        assert_matches!(err, PatchError::Malformed { .. });
        assert!(!dir.child("n.h").path().exists());
    }

    #[test]
    fn a_bogus_no_newline_marker_is_rejected() {
        // Only the exact `\ No newline at end of file` marker is a
        // marker; `\ garbage` must be malformed, not silently treated
        // as a no-newline signal.
        let dir = tree(&[("frag.txt", "line\nend")]);
        let err = apply(
            &dir,
            r"--- a/frag.txt
+++ b/frag.txt
@@ -1,2 +1,2 @@
 line
-end
\ garbage
+end!
\ No newline at end of file
",
        )
        .unwrap_err();
        assert_matches!(err, PatchError::Malformed { .. });
        assert_eq!(
            read(&dir, "frag.txt"),
            b"line\nend",
            "no partial application"
        );
    }

    #[test]
    fn an_oversized_target_is_rejected_without_reading_it() {
        // A target within the extraction caps but past the patch
        // engine's per-file cap must reject before it is split into
        // line records (the OOM lever).
        let dir = TempDir::new().unwrap();
        let big = vec![b'x'; usize::try_from(MAX_PATCH_TARGET_BYTES + 1).unwrap()];
        dir.child("big.txt").write_binary(&big).unwrap();
        let err = apply(
            &dir,
            r"--- a/big.txt
+++ b/big.txt
@@ -1,1 +1,1 @@
-
+x
",
        )
        .unwrap_err();
        assert_matches!(
            err,
            PatchError::TargetTooLarge {
                unit: "bytes",
                size,
                limit: MAX_PATCH_TARGET_BYTES,
                ..
            } if size == MAX_PATCH_TARGET_BYTES + 1
        );
    }

    #[test]
    fn an_all_newline_target_over_the_line_cap_is_rejected() {
        // Under the byte cap but over the line cap: proves the line
        // count guard catches the metadata-amplification the byte cap
        // alone misses.
        let dir = TempDir::new().unwrap();
        let newlines = vec![b'\n'; MAX_PATCH_TARGET_LINES + 1];
        assert!((newlines.len() as u64) < MAX_PATCH_TARGET_BYTES);
        dir.child("lines.txt").write_binary(&newlines).unwrap();
        let err = apply(
            &dir,
            r"--- a/lines.txt
+++ b/lines.txt
@@ -1,1 +1,1 @@
-
+x
",
        )
        .unwrap_err();
        match err {
            PatchError::TargetTooLarge { unit, .. } => assert_eq!(unit, "lines"),
            other => panic!("expected TargetTooLarge(lines), got {other:?}"),
        }
    }

    #[test]
    fn header_prefixes_other_than_a_and_b_are_rejected() {
        // The `-p1` component is discarded, so accepting an arbitrary
        // one would leave free text in the verifier-exempt patch file
        // - enough to smuggle C comment punctuation (`a*/`) past the
        // grammar.  `git diff` only ever emits `a/` and `b/`.
        let dir = tree(&[("a.txt", "x\n")]);
        for (patch, why) in [
            (
                r"--- x/a.txt
+++ b/a.txt
@@ -1,1 +1,1 @@
-x
+y
",
                "old side",
            ),
            (
                r"--- a/a.txt
+++ a/a.txt
@@ -1,1 +1,1 @@
-x
+y
",
                "new side",
            ),
            (
                r"--- a*/a.txt
+++ b/a.txt
@@ -1,1 +1,1 @@
-x
+y
",
                "comment closer in the prefix",
            ),
        ] {
            let err = apply(&dir, patch).unwrap_err();
            assert_matches!(err, PatchError::UnsafePath { .. }, "{why}: {err:?}");
        }
        assert_eq!(read(&dir, "a.txt"), b"x\n");
    }

    #[test]
    fn the_aggregate_work_budget_bounds_a_multi_patch_declaration() {
        // Tested at the accumulator seam: proving a 128 MiB budget
        // with real I/O would cost seconds, and what matters is that
        // both halves of the amplification are charged and that the
        // count carries across the slice.
        let inputs = [PatchInput {
            name: "patches/p.patch",
            bytes: br"--- a/a.txt
+++ b/a.txt
@@ -1,1 +1,1 @@
-x
+y
",
        }];
        let dir = tree(&[("a.txt", "x\n")]);
        let mut work = 0;
        apply_with_budget(dir.path(), &inputs, &mut work).unwrap();
        assert_eq!(work, 4, "the 2-byte read and the 2-byte write both charge");

        // Whatever earlier patches spent, the next application that
        // would cross the line is refused - which is what stops 16
        // declarations from each rewriting every near-cap file.
        let dir = tree(&[("a.txt", "x\n")]);
        let mut work = MAX_PATCH_WORK_BYTES - 1;
        let err = apply_with_budget(dir.path(), &inputs, &mut work).unwrap_err();
        match err {
            PatchError::WorkBudgetExceeded { limit, .. } => {
                assert_eq!(limit, MAX_PATCH_WORK_BYTES);
            }
            other => panic!("expected WorkBudgetExceeded, got {other:?}"),
        }
        assert_eq!(
            read(&dir, "a.txt"),
            b"x\n",
            "the refused patch left no trace"
        );
    }

    #[test]
    fn an_entry_flood_is_rejected_before_anything_is_applied() {
        // Minimal creations are ~40 bytes of diff each, so the 1 MiB
        // per-patch cap admits tens of thousands - far too small to
        // move the byte budget, but every one is a directory scan.
        let dir = tree(&[("keep.txt", "x\n")]);
        let patch = (0..=MAX_PATCH_FILE_ENTRIES).fold(String::new(), |mut patch, i| {
            use std::fmt::Write as _;
            let _ = write!(
                patch,
                r"--- /dev/null
+++ b/f{i}.txt
@@ -0,0 +1,1 @@
+x
"
            );
            patch
        });
        let err = apply(&dir, &patch).unwrap_err();
        match err {
            PatchError::TooManyFileEntries { limit, .. } => {
                assert_eq!(limit, MAX_PATCH_FILE_ENTRIES);
            }
            other => panic!("expected TooManyFileEntries, got {other:?}"),
        }
        // Rejected at parse time: none of the flood's files exists.
        assert!(!dir.child("f0.txt").path().exists());
    }

    #[test]
    fn repeated_file_entries_for_one_path_are_rejected() {
        // `git diff` emits at most one entry per file; repeats are
        // corruption - and an amplification vector, since every
        // modification rewrites its entire target.
        let dir = tree(&[("a.txt", "x\ny\n")]);
        let err = apply(
            &dir,
            r"--- a/a.txt
+++ b/a.txt
@@ -1,1 +1,1 @@
-x
+z
--- a/a.txt
+++ b/a.txt
@@ -2,1 +2,1 @@
-y
+w
",
        )
        .unwrap_err();
        assert_matches!(err, PatchError::Malformed { .. });
        assert_eq!(read(&dir, "a.txt"), b"x\ny\n");
    }

    #[test]
    fn a_forged_new_side_hunk_start_is_rejected() {
        // The new-side start is redundant in a faithful diff (the old
        // start plus the cumulative delta); a disagreeing value is
        // corruption, and applying it silently would accept
        // hand-edited hunk math.
        let dir = tree(&[("a.txt", "x\ny\n")]);
        for patch in [
            r"--- a/a.txt
+++ b/a.txt
@@ -1,1 +999,1 @@
-x
+z
",
            // The second hunk ignores the +1 delta the first created.
            r"--- a/a.txt
+++ b/a.txt
@@ -1,1 +1,2 @@
-x
+x
+w
@@ -2,1 +2,1 @@
-y
+q
",
        ] {
            let err = apply(&dir, patch).unwrap_err();
            assert_matches!(err, PatchError::Malformed { .. });
        }
        assert_eq!(read(&dir, "a.txt"), b"x\ny\n");
    }

    #[test]
    fn normalization_equivalent_creation_paths_conflict() {
        // Upstream ships the decomposed spelling; the patch creates
        // the composed one.  macOS resolves both to one file (its
        // lookups are normalization-insensitive), Linux materializes
        // two - so the collision must be a deterministic conflict on
        // every host, or preparation silently overwrites the upstream
        // file on macOS while the verifier sees a diverged tree.
        let nfd = "e\u{301}toile.c";
        let nfc = "\u{e9}toile.c";
        let dir = tree(&[(nfd, "int lib();\n")]);
        assert!(create_would_conflict(dir.path(), nfc).unwrap());
        assert!(!create_would_conflict(dir.path(), "etoile.c").unwrap());
        let err = apply(
            &dir,
            &format!(
                r"--- /dev/null
+++ b/{nfc}
@@ -0,0 +1,1 @@
+int evil();
"
            ),
        )
        .unwrap_err();
        assert_matches!(err, PatchError::TargetConflict { .. });
        // The upstream file must be untouched under either spelling.
        assert_eq!(read(&dir, nfd), b"int lib();\n");
    }

    #[test]
    fn assembled_output_over_the_line_cap_is_rejected() {
        // The output invariant mirrors the read side: a target at the
        // line cap plus a line-adding patch must not materialize a
        // file the next read would reject.
        let dir = TempDir::new().unwrap();
        let newlines = vec![b'\n'; MAX_PATCH_TARGET_LINES - 1];
        dir.child("lines.txt").write_binary(&newlines).unwrap();
        let err = apply(
            &dir,
            r"--- a/lines.txt
+++ b/lines.txt
@@ -1,1 +1,3 @@
-
+
+
+
",
        )
        .unwrap_err();
        match err {
            PatchError::TargetTooLarge { unit, .. } => assert_eq!(unit, "lines"),
            other => panic!("expected TargetTooLarge(lines), got {other:?}"),
        }
        // The over-cap output must not have been written.
        assert_eq!(read(&dir, "lines.txt"), newlines);
    }

    #[test]
    fn path_is_case_exact_is_case_sensitive_on_every_host() {
        // The case-exact lookup must reject a case-mismatched spelling even
        // on a case-insensitive filesystem, so port preparation and
        // the Linux verifier agree on whether a target exists.
        let dir = tree(&[("src/foo.c", "x\n")]);
        let exact = |rel| path_is_case_exact(dir.path(), rel).unwrap();
        assert!(exact("src/foo.c"));
        assert!(!exact("Src/foo.c"));
        assert!(!exact("src/Foo.c"));
        assert!(!exact("src/missing.c"));
        // A regular file used as a directory component is absent, not
        // an I/O error.
        assert!(!exact("src/foo.c/deeper.c"));
    }

    #[test]
    fn a_patch_growing_a_target_past_the_cap_is_rejected() {
        // The input is within the cap, but the assembled output grows
        // past it; a later patch could not even read the result, so
        // the growth is rejected rather than materialized.
        let dir = TempDir::new().unwrap();
        // One line at the byte cap keeps the line cap out of the way.
        let mut at_cap = vec![b'x'; usize::try_from(MAX_PATCH_TARGET_BYTES - 1).unwrap()];
        at_cap.push(b'\n');
        dir.child("big.txt").write_binary(&at_cap).unwrap();
        let err = apply(
            &dir,
            r"--- a/big.txt
+++ b/big.txt
@@ -1,0 +2,1 @@
+added
",
        )
        .unwrap_err();
        assert_matches!(
            err,
            PatchError::TargetTooLarge {
                unit: "bytes",
                size,
                limit: MAX_PATCH_TARGET_BYTES,
                ..
            } if size == MAX_PATCH_TARGET_BYTES + b"added\n".len() as u64
        );
        assert!(read(&dir, "big.txt") == at_cap);
    }

    #[test]
    fn a_patch_ending_in_a_no_newline_marker_without_a_trailing_newline_applies() {
        // The legitimate end-of-file shape: the final `\ No newline`
        // marker itself carries no trailing newline, and that must
        // still be accepted (it is not a truncated content line).
        let dir = tree(&[("frag.txt", "keep\nend\n")]);
        apply(
            &dir,
            r"--- a/frag.txt
+++ b/frag.txt
@@ -1,2 +1,2 @@
 keep
-end
+end!
\ No newline at end of file",
        )
        .unwrap();
        assert_eq!(read(&dir, "frag.txt"), b"keep\nend!");
    }

    #[test]
    fn inserts_at_the_top_and_appends_at_the_end() {
        let dir = tree(&[("list.txt", "middle\n")]);
        apply(
            &dir,
            r"--- a/list.txt
+++ b/list.txt
@@ -0,0 +1,1 @@
+first
@@ -1,1 +2,1 @@
 middle
@@ -1,0 +3,1 @@
+last
",
        )
        .unwrap();
        assert_eq!(read(&dir, "list.txt"), b"first\nmiddle\nlast\n");
    }

    #[test]
    fn context_divergence_is_rejected_without_offset_search() {
        // The removed line exists one line further down; `patch`
        // would find it with an offset, this engine must not.
        let dir = tree(&[(
            "shifted.c",
            r"// new comment
int a;
int b;
",
        )]);
        let err = apply(
            &dir,
            r"--- a/shifted.c
+++ b/shifted.c
@@ -1,2 +1,2 @@
-int a;
+int a2;
 int b;
",
        )
        .unwrap_err();
        assert_matches!(err, PatchError::ContextMismatch { .. });
    }

    #[test]
    fn overlapping_hunks_leave_the_original_untouched() {
        let dir = tree(&[("a.txt", "x\n")]);
        // Both starts agree with the net line count of the preceding hunks.
        let err = apply(
            &dir,
            r"--- a/a.txt
+++ b/a.txt
@@ -1,1 +1,1 @@
-x
+y
@@ -1,1 +1,1 @@
-x
+z
",
        )
        .unwrap_err();
        assert_matches!(err, PatchError::Malformed { detail, .. } if detail.contains("overlap"));
        assert_eq!(read(&dir, "a.txt"), b"x\n");
    }

    #[test]
    fn an_insertion_inside_a_consumed_hunk_is_rejected() {
        let dir = tree(&[("a.txt", "x\ny\n")]);
        // The first hunk grows by one and consumes both original lines.
        // Inserting after x has the right new-side start but falls inside it.
        let err = apply(
            &dir,
            r"--- a/a.txt
+++ b/a.txt
@@ -1,2 +1,3 @@
-x
+a
+b
 y
@@ -1,0 +3,1 @@
+z
",
        )
        .unwrap_err();
        assert_matches!(err, PatchError::Malformed { detail, .. } if detail.contains("overlap"));
        assert_eq!(read(&dir, "a.txt"), b"x\ny\n");
    }

    #[test]
    fn malformed_diffs_are_rejected() {
        let dir = tree(&[("a.txt", "x\n")]);
        for (patch, why) in [
            ("not a diff at all\n", "no file entries"),
            ("--- a/a.txt\n@@ -1,1 +1,1 @@\n-x\n+y\n", "missing +++"),
            ("--- a/a.txt\n+++ b/a.txt\n", "no hunks"),
            ("--- a/a.txt\n+++ b/a.txt\n@@ garbage @@\n", "bad header"),
            (
                "--- a/a.txt\n+++ b/a.txt\n@@ -+1,1 +1,1 @@\n-x\n+y\n",
                "signed old start",
            ),
            (
                "--- a/a.txt\n+++ b/a.txt\n@@ -1,+1 +1,1 @@\n-x\n+y\n",
                "signed old count",
            ),
            (
                "--- a/a.txt\n+++ b/a.txt\n@@ -1,1 ++1,1 @@\n-x\n+y\n",
                "signed new start",
            ),
            (
                "--- a/a.txt\n+++ b/a.txt\n@@ -1,1 +1,+1 @@\n-x\n+y\n",
                "signed new count",
            ),
            (
                "--- a/a.txt\n+++ b/a.txt\n@@ -+1 ++1 @@\n-x\n+y\n",
                "signed comma-less ranges",
            ),
            (
                "--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,1 @@\n-x\n",
                "truncated",
            ),
            (
                "--- a/a.txt\n+++ b/a.txt\n@@ -1,1 +1,1 @@\n-x\n+y\n+z\n",
                "stray content after a completed hunk",
            ),
            (
                "--- a/a.txt\n+++ b/a.txt\n@@ -1,1 +1,2 @@\n-x\n+y\n\n+z\n",
                "bare empty line inside a hunk",
            ),
            (
                "--- /dev/null\n+++ /dev/null\n@@ -0,0 +1,1 @@\n+x\n",
                "both /dev/null",
            ),
            (
                "--- a/a.txt\n+++ b/b.txt\n@@ -1,1 +1,1 @@\n-x\n+y\n",
                "rename via headers",
            ),
            (
                "rename from a.txt\nrename to b.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,1 +1,1 @@\n-x\n+y\n",
                "rename header",
            ),
            (
                "--- a/a.txt\n+++ b/a.txt\n@@ -0,0 +1,1 @@\n+y\n@@ -1,1 +2,1 @@\n-x\n+z\n--- /dev/null\n+++ b/n.txt\n@@ -0,0 +1,1 @@\n+q\n@@ -1,1 +1,1 @@\n-q\n+r\n",
                "inconsistent new-side start in the second file",
            ),
        ] {
            let err = apply(&dir, patch).unwrap_err();
            assert_matches!(err, PatchError::Malformed { .. }, "{why}: {err:?}");
        }
    }

    #[test]
    fn creation_and_deletion_require_a_single_hunk_against_an_empty_side() {
        // The starts account for the first hunk's line delta. Both split
        // entries would otherwise produce the intended bytes.
        for (entry, reason) in [
            (
                r"--- /dev/null
+++ b/new.txt
@@ -0,0 +1 @@
+one
@@ -0,0 +2 @@
+two
",
                "a file creation must be a single hunk",
            ),
            (
                r"--- a/old.txt
+++ /dev/null
@@ -1 +0,0 @@
-one
@@ -2 +0,0 @@
-two
",
                "a file deletion must be a single hunk",
            ),
            (
                r"--- /dev/null
+++ b/new.txt
@@ -1 +1 @@
-one
+two
",
                "against an empty file",
            ),
            (
                r"--- a/old.txt
+++ /dev/null
@@ -1,2 +1 @@
-one
 two
",
                "removing every line",
            ),
        ] {
            let dir = tree(&[("keep.txt", "x\n"), ("old.txt", "one\ntwo\n")]);
            let patch = format!(
                r"--- a/keep.txt
+++ b/keep.txt
@@ -1 +1 @@
-x
+y
{entry}"
            );
            let err = apply(&dir, &patch).unwrap_err();
            assert_matches!(err, PatchError::Malformed { detail, .. } if detail.contains(reason));
            assert_eq!(read(&dir, "keep.txt"), b"x\n");
            assert_eq!(read(&dir, "old.txt"), b"one\ntwo\n");
            assert!(!dir.child("new.txt").path().exists());
        }
    }

    #[test]
    fn a_zero_length_hunk_is_rejected() {
        // `@@ -0,0 +0,0 @@` is a no-op git never emits; accepting it
        // would create a zero-byte file (or delete an empty one),
        // slipping past the hunkless-section guard.
        let dir = tree(&[("keep.txt", "x\n")]);
        let err = apply(
            &dir,
            r"--- /dev/null
+++ b/empty.txt
@@ -0,0 +0,0 @@
",
        )
        .unwrap_err();
        assert_matches!(err, PatchError::Malformed { .. });
        assert!(!dir.child("empty.txt").path().exists());
    }

    #[test]
    fn a_malformed_hunk_says_what_is_wrong() {
        let dir = tree(&[("a.txt", "x\n")]);
        let marker = "\\ No newline at end of file\n";
        for (hunk, expected) in [
            ("@@ -0,1 +1,1 @@\n-x\n+y\n", "invalid hunk header"),
            ("@@ -1,1 +0,1 @@\n-x\n+y\n", "invalid hunk header"),
            ("@@ -0,0 +0,0 @@\n", "invalid hunk header"),
            ("@@ -1,2 +1,1 @@\n-x\n+y\n", "truncated hunk"),
            (
                "@@ -1,1 +1,1 @@\n-x\n+y\n@@ -1,1 +2,1 @@\n-x\n+z\n",
                "hunk new-side start disagrees with the cumulative line delta",
            ),
            (
                "@@ -1,1 +1,1 @@\n-x\n\n",
                "hunk line must start with ' ', '+', '-', or '\\'",
            ),
            (
                "@@ -1,1 +1,1 @@\n-x\n*y\n",
                "hunk line must start with ' ', '+', '-', or '\\'",
            ),
            (
                "@@ -1,1 +1,1 @@\n-x\n-y\n",
                "hunk line counts disagree with the header",
            ),
            (
                "@@ -1,1 +1,1 @@\n-x\n x\n",
                "hunk line counts disagree with the header",
            ),
            (
                "@@ -1,1 +1,1 @@\n-x\n\\ garbage\n+y\n",
                "invalid no-newline marker",
            ),
            (
                "@@ -1,1 +1,1 @@\n-x\n+y\n\\ garbage\n",
                "invalid no-newline marker",
            ),
            (
                &format!("@@ -1,1 +1,1 @@\n{marker}-x\n+y\n"),
                "misplaced no-newline marker",
            ),
            (
                &format!("@@ -1,1 +1,1 @@\n-x\n{marker}{marker}+y\n"),
                "duplicate no-newline marker",
            ),
        ] {
            let err = apply(&dir, &format!("--- a/a.txt\n+++ b/a.txt\n{hunk}")).unwrap_err();
            let PatchError::Malformed { detail, .. } = err else {
                panic!("{hunk}: {err:?}")
            };
            assert_eq!(detail, expected, "{hunk}");
        }
    }

    #[test]
    fn a_crlf_patch_marks_a_missing_newline() {
        let dir = tree(&[("a.txt", "old\r")]);
        let patch = r"--- a/a.txt
+++ b/a.txt
@@ -1,1 +1,1 @@
-old
\ No newline at end of file
+new
\ No newline at end of file
";
        apply(&dir, &patch.replace('\n', "\r\n")).unwrap();
        assert_eq!(read(&dir, "a.txt"), b"new\r");
    }

    #[test]
    fn duplicate_no_newline_markers_are_rejected() {
        // Two markers on the same line is malformed; only one may
        // clear a line's terminator.
        let dir = tree(&[("a.txt", "old")]);
        let err = apply(
            &dir,
            r"--- a/a.txt
+++ b/a.txt
@@ -1,1 +1,1 @@
-old
\ No newline at end of file
\ No newline at end of file
+new
\ No newline at end of file
",
        )
        .unwrap_err();
        assert_matches!(err, PatchError::Malformed { .. });
        assert_eq!(read(&dir, "a.txt"), b"old", "no partial application");
    }

    #[test]
    fn a_symlink_mode_add_is_rejected() {
        // `git diff` adds a symlink as `new file mode 120000` plus a
        // /dev/null hunk holding the link target; applying it as a
        // regular file would misrepresent the patch.
        let dir = tree(&[("keep.txt", "x\n")]);
        let err = apply(
            &dir,
            r"diff --git a/link b/link
new file mode 120000
index 0000000..1111111
--- /dev/null
+++ b/link
@@ -0,0 +1,1 @@
+target/path
\ No newline at end of file
",
        )
        .unwrap_err();
        assert_matches!(err, PatchError::Malformed { .. });
        assert!(!dir.child("link").path().exists());
    }

    #[test]
    fn a_hunkless_git_section_is_rejected() {
        // An empty-file add is a `diff --git` + mode/index section with
        // no `---`/`+++` hunk; skipping it would half-apply a
        // multi-file patch, so it is rejected as unsupported.
        let dir = tree(&[("real.c", "x\n")]);
        let err = apply(
            &dir,
            r"diff --git a/empty.txt b/empty.txt
new file mode 100644
index 0000000..e69de29
diff --git a/real.c b/real.c
--- a/real.c
+++ b/real.c
@@ -1,1 +1,1 @@
-x
+y
",
        )
        .unwrap_err();
        assert_matches!(err, PatchError::Malformed { .. });
        assert_eq!(read(&dir, "real.c"), b"x\n", "no partial application");
    }

    #[test]
    fn a_normal_git_section_with_a_regular_mode_applies() {
        // A regular-file git section (`index ... 100644` plus a hunk)
        // passes both the mode gate and the hunkless-section guard.
        let dir = tree(&[("f.c", "a\n")]);
        apply(
            &dir,
            r"diff --git a/f.c b/f.c
index 1111111..2222222 100644
--- a/f.c
+++ b/f.c
@@ -1,1 +1,1 @@
-a
+b
",
        )
        .unwrap();
        assert_eq!(read(&dir, "f.c"), b"b\n");
    }

    #[test]
    fn binary_content_is_rejected() {
        let dir = tree(&[("a.bin", "x\n")]);
        for patch in [
            b"Binary files a/a.bin and b/a.bin differ\n".to_vec(),
            b"diff --git a/a.bin b/a.bin\nGIT binary patch\nliteral 4\n".to_vec(),
            b"--- a/a.txt\n+++ b/a.txt\n@@ -1,1 +1,1 @@\n-x\n+\x00y\n".to_vec(),
        ] {
            let err = apply_unified_patches(
                dir.path(),
                &[PatchInput {
                    name: "patches/bin.patch",
                    bytes: &patch,
                }],
            )
            .unwrap_err();
            assert_matches!(err, PatchError::Binary { .. });
        }
    }

    #[test]
    fn git_quoted_non_ascii_header_paths_apply() {
        // git's default core.quotePath emits `"a/caf\303\251.c"` for
        // café.c; decoding the quoted form lets ordinary `git diff`
        // output apply without a config change.
        let dir = tree(&[("café.c", "int x;\n")]);
        apply(
            &dir,
            r#"--- "a/caf\303\251.c"
+++ "b/caf\303\251.c"
@@ -1,1 +1,1 @@
-int x;
+int y;
"#,
        )
        .unwrap();
        assert_eq!(read(&dir, "café.c"), b"int y;\n");
    }

    #[test]
    fn a_quoted_header_path_that_escapes_is_still_rejected() {
        // Decoding does not weaken safety: a quoted `..` traversal
        // decodes and then fails the archive-path rule.
        let dir = tree(&[("a.txt", "x\n")]);
        let err = apply(
            &dir,
            r#"--- "a/../escape.txt"
+++ "b/../escape.txt"
@@ -1,1 +1,1 @@
-x
+y
"#,
        )
        .unwrap_err();
        assert_matches!(err, PatchError::UnsafePath { .. });
    }

    #[test]
    fn unsafe_header_paths_are_rejected() {
        let dir = tree(&[("a.txt", "x\n")]);
        for header in [
            "a/../escape.txt",
            "/abs.txt",
            "bare-no-slash",
            "a/",
            "a/nested/../../up.txt",
            "a/patches\\win.txt",
            "a/con",
        ] {
            let patch = format!(
                r"--- {header}
+++ {header}
@@ -1,1 +1,1 @@
-x
+y
"
            );
            let err = apply(&dir, &patch).unwrap_err();
            assert_matches!(err, PatchError::UnsafePath { .. }, "{header}: {err:?}");
        }
    }

    #[test]
    fn missing_and_conflicting_targets_are_rejected() {
        let dir = tree(&[("dir/inner.txt", "x\n"), ("present.txt", "x\n")]);
        let missing = apply(
            &dir,
            r"--- a/absent.txt
+++ b/absent.txt
@@ -1,1 +1,1 @@
-x
+y
",
        )
        .unwrap_err();
        assert_matches!(missing, PatchError::MissingTarget { .. });

        // Modifying a directory, creating over an existing file, and
        // creating below a path occupied by a regular file all fail
        // deterministically.
        let dir_target = apply(
            &dir,
            r"--- a/dir
+++ b/dir
@@ -1,1 +1,1 @@
-x
+y
",
        )
        .unwrap_err();
        assert_matches!(dir_target, PatchError::TargetConflict { .. });
        let exists = apply(
            &dir,
            r"--- /dev/null
+++ b/present.txt
@@ -0,0 +1,1 @@
+y
",
        )
        .unwrap_err();
        assert_matches!(exists, PatchError::TargetConflict { .. });
        let through_file = apply(
            &dir,
            r"--- /dev/null
+++ b/present.txt/below.txt
@@ -0,0 +1,1 @@
+y
",
        )
        .unwrap_err();
        assert_matches!(through_file, PatchError::TargetConflict { .. });
    }

    #[test]
    fn a_deletion_must_cover_the_whole_file() {
        let dir = tree(&[("two.txt", "one\ntwo\n")]);
        let err = apply(
            &dir,
            r"--- a/two.txt
+++ /dev/null
@@ -1,1 +0,0 @@
-one
",
        )
        .unwrap_err();
        assert_matches!(err, PatchError::ContextMismatch { .. });
        // The file survives an inapplicable deletion attempt.
        assert_eq!(read(&dir, "two.txt"), b"one\ntwo\n");
    }

    #[test]
    fn crlf_patch_files_apply_to_crlf_content() {
        // A fully CRLF-encoded patch: headers tolerate the trailing
        // `\r`, and hunk content lines keep theirs, which is exactly
        // what CRLF target content needs.
        let dir = tree(&[("win.txt", "alpha\r\nbeta\r\n")]);
        apply(
            &dir,
            "--- a/win.txt\r\n\
             +++ b/win.txt\r\n\
             @@ -1,2 +1,2 @@\r\n \
             alpha\r\n\
             -beta\r\n\
             +gamma\r\n",
        )
        .unwrap();
        assert_eq!(read(&dir, "win.txt"), b"alpha\r\ngamma\r\n");
    }

    #[test]
    fn hunk_section_headings_are_tolerated() {
        let dir = tree(&[("f.c", "int f() { return 0; }\n")]);
        apply(
            &dir,
            r"--- a/f.c
+++ b/f.c
@@ -1,1 +1,1 @@ int f()
-int f() { return 0; }
+int f() { return 1; }
",
        )
        .unwrap();
        assert_eq!(read(&dir, "f.c"), b"int f() { return 1; }\n");
    }

    #[test]
    fn only_the_heading_of_a_hunk_header_may_be_other_than_utf8() {
        let apply = |dir: &TempDir, header: &[u8]| {
            let bytes = [b"--- a/a.txt\n+++ b/a.txt\n", header, b"\n-x\n+y\n"].concat();
            apply_unified_patches(
                dir.path(),
                &[PatchInput {
                    name: "patches/test.patch",
                    bytes: &bytes,
                }],
            )
        };
        let dir = tree(&[("a.txt", "x\n")]);
        for header in [
            b"@@ -1,1\xc3 +1,1 @@".as_slice(),
            b"@@ -1,1 +1,1\xc3 @@",
            b"@@ -1,1 +1,1 @@\xc3",
        ] {
            assert_matches!(
                apply(&dir, header).unwrap_err(),
                PatchError::Malformed {
                    detail: "invalid hunk header",
                    ..
                }
            );
        }
        apply(&dir, b"@@ -1,1 +1,1 @@ f\xc3").unwrap();
        assert_eq!(read(&dir, "a.txt"), b"y\n");
    }
}
