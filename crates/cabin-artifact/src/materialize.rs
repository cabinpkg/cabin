//! The one upstream-provenance materialization pipeline: verify the
//! pinned archive's SHA-256, safely extract it (`strip-prefix`
//! applied, symlinks skipped), apply the declared copy steps, create
//! the declared empty files, then apply the declared patches - in
//! exactly that order, which `docs/manifest.md` pins as normative.
//!
//! The registry verifier and the Cabin that builds a recipe both run
//! every declaration through this module, so the tree a build
//! compiles is the tree the verifier rebuilt.  The caller keeps only
//! where patch bytes come from and what happens to the assembled tree
//! afterwards.
//!
//! Error channel: defects ([`MaterializeDefect`]) are deterministic
//! consequences of the declared inputs - the pinned bytes, the
//! declaration, the patch contents - and callers may treat them as
//! terminal (the verifier maps each to a rejection reason).
//! [`MaterializeError::Io`] is environmental and must stay
//! retryable (the verifier leaves the version pending).

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use cabin_core::UpstreamProvenance;
use cabin_core::upstream::FillValue;
use camino::Utf8Path;

use crate::error::ArtifactError;
use crate::extract::{SafeExtractOptions, safe_extract_tar_gz, safe_extract_zip};
use crate::patch::{
    MAX_PATCH_TARGET_BYTES, PatchError, PatchInput, apply_unified_patches, create_would_conflict,
    path_is_case_exact,
};

/// A deterministic materialization defect: given the same archive
/// bytes, declaration, and patch contents, the same defect fires
/// again.  The `&'static str` details are stable vocabulary the
/// verifier surfaces verbatim in rejection reasons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaterializeDefect {
    /// The archive's SHA-256 differs from the declared pin.
    ChecksumMismatch,
    /// The archive cannot be interpreted as declared: hostile or
    /// malformed entries, bomb caps, truncation (`None`), an
    /// undecodable stream (`"stream"`), an entry name the filesystem
    /// cannot materialize (`"file name"`), a root directory that does
    /// not match the declared `strip-prefix` (`"strip prefix"`), or a
    /// file set the packaging walk refuses (`"file set"`, mapped by
    /// the verifier's collection - never produced here).
    ArchiveInvalid(Option<&'static str>),
    /// A declared copy step cannot apply: `"missing source"` when
    /// `from` names no regular file, `"destination"` when `to` (or an
    /// ancestor of it) is occupied incompatibly, `"too large"` when a
    /// filled template or its result exceeds the per-file cap.
    CopyInvalid(&'static str),
    /// A declared empty file names a path the tree already holds after
    /// the copy steps: a file or directory of that path under some
    /// spelling, or a regular file or differently spelled directory
    /// at one of its ancestors.
    EmptyFileInvalid,
    /// A copy step's `fill` table and its template disagree on `name`,
    /// as the template spells the placeholder or the table the key:
    /// `"unfilled placeholder"`, `"unused key"`, or `"value type"` (a
    /// boolean where a string is filled in, or the reverse).  The
    /// verifier reports the detail alone, as `upstream_copy_invalid`.
    FillInvalid { detail: &'static str, name: String },
    /// A declared patch cannot apply; the detail is the stable
    /// vocabulary shared with the registry verifier's
    /// `UpstreamPatchInvalid` reason (`"missing file"`, `"too
    /// large"`, `"malformed"`, `"binary"`, `"unsafe path"`,
    /// `"missing target"`, `"target conflict"`, `"context
    /// mismatch"`, `"target too large"`, `"work budget exceeded"`,
    /// `"too many file entries"`, `"shadows tree"`).
    PatchInvalid(&'static str),
}

/// A materialization failure: a deterministic [`MaterializeDefect`]
/// or an environmental I/O fault.
#[derive(Debug)]
pub enum MaterializeError {
    /// Deterministic, input-caused; terminal for the given inputs.
    Defect(MaterializeDefect),
    /// Environmental; retryable.
    Io {
        /// The path the failed operation touched.
        path: PathBuf,
        /// The underlying I/O failure.
        source: io::Error,
    },
}

impl std::fmt::Display for MaterializeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Defect(defect) => {
                let (step, detail) = match defect {
                    MaterializeDefect::ChecksumMismatch => ("checksum mismatch", None),
                    MaterializeDefect::ArchiveInvalid(detail) => ("invalid archive", *detail),
                    MaterializeDefect::CopyInvalid(detail) => ("invalid copy step", Some(*detail)),
                    MaterializeDefect::EmptyFileInvalid => ("invalid empty file", None),
                    MaterializeDefect::FillInvalid { detail, name } => {
                        return write!(f, "invalid copy step ({detail} `{name}`)");
                    }
                    MaterializeDefect::PatchInvalid(detail) => ("invalid patch", Some(*detail)),
                };
                match detail {
                    Some(detail) => write!(f, "{step} ({detail})"),
                    None => f.write_str(step),
                }
            }
            Self::Io { path, source } => write!(f, "I/O failure at {}: {source}", path.display()),
        }
    }
}

impl std::error::Error for MaterializeError {}

/// How a declared patch's bytes were resolved by the caller.
#[derive(Debug)]
pub enum PatchFetch {
    /// The declared file's bytes.
    Found(Vec<u8>),
    /// The declared file does not exist where this caller reads
    /// patches from.
    Missing,
}

/// Materialize `provenance` from the archive at `archive` into the
/// existing directory `dest`: verify the SHA-256 pin, extract with
/// the hardened extractor (`strip-prefix` applied, symlinks
/// skipped), apply the copy steps in declaration order, create the
/// declared empty files, then apply the declared patches in
/// declaration order with the bytes `fetch_patch` resolves.  After
/// application, every declared patch
/// path must still be placeable in the assembled tree - a patch path
/// that names (case/normalization-folded) a produced file is the
/// `"shadows tree"` defect, because the published archive could only
/// carry one file there.
///
/// # Errors
///
/// [`MaterializeError::Defect`] for deterministic input defects,
/// [`MaterializeError::Io`] for environmental failures.
pub fn materialize_upstream(
    provenance: &UpstreamProvenance,
    archive: &Path,
    dest: &Path,
    fetch_patch: &mut dyn FnMut(&Utf8Path) -> Result<PatchFetch, MaterializeError>,
) -> Result<(), MaterializeError> {
    let file = fs::File::open(archive).map_err(|source| MaterializeError::Io {
        path: archive.to_path_buf(),
        source,
    })?;
    let actual = cabin_core::hash::hash_reader(file).map_err(|source| MaterializeError::Io {
        path: archive.to_path_buf(),
        source,
    })?;
    if actual != provenance.checksum().hex() {
        return Err(MaterializeError::Defect(
            MaterializeDefect::ChecksumMismatch,
        ));
    }

    extract_archive(provenance, archive, dest)?;

    for step in provenance.copies() {
        let from = dest.join(step.from().as_std_path());
        let to = dest.join(step.to().as_std_path());
        // Paths are matched by their exact spelling, as a filesystem
        // that respects case matches them: one that ignores case would
        // read `from` out of, and write `to` over, a file spelled
        // differently, and the tree would depend on the host.
        let spelled = |path: &Utf8Path| {
            path_is_case_exact(dest, path.as_str()).map_err(|source| MaterializeError::Io {
                path: dest.join(path.as_std_path()),
                source,
            })
        };
        if !(spelled(step.from())? && from.is_file()) {
            return Err(MaterializeError::Defect(MaterializeDefect::CopyInvalid(
                "missing source",
            )));
        }
        // Pre-flight the destination so a copy plan that cannot apply
        // to this tree fails as the deterministic defect it is instead
        // of surfacing as an environmental error: `to` replaces a
        // regular file of that spelling, or is a new path - not a
        // directory, not below a regular file, and not a respelling of
        // an entry the tree holds.
        let replaces = spelled(step.to())? && to.is_file();
        if !replaces
            && create_would_conflict(dest, step.to().as_str()).map_err(|source| {
                MaterializeError::Io {
                    path: to.clone(),
                    source,
                }
            })?
        {
            return Err(MaterializeError::Defect(MaterializeDefect::CopyInvalid(
                "destination",
            )));
        }
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).map_err(|source| MaterializeError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        if step.fill().is_empty() {
            fs::copy(&from, &to).map_err(|source| MaterializeError::Io { path: to, source })?;
        } else {
            fill_copy(&from, to, step.fill())?;
        }
    }

    // An empty file is a new path, pre-flighted like a new copy
    // destination: it never truncates or replaces a file the tree
    // holds.
    for path in provenance.empty_files() {
        let file = dest.join(path.as_std_path());
        if create_would_conflict(dest, path.as_str()).map_err(|source| MaterializeError::Io {
            path: file.clone(),
            source,
        })? {
            return Err(MaterializeError::Defect(
                MaterializeDefect::EmptyFileInvalid,
            ));
        }
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent).map_err(|source| MaterializeError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        fs::File::create_new(&file)
            .map_err(|source| MaterializeError::Io { path: file, source })?;
    }

    apply_declared_patches(provenance, dest, fetch_patch)?;

    // A declared patch file is a publisher-authored input, never a
    // product of the upstream transformation: if its path names a
    // file the assembled tree produced (under the collision fold -
    // macOS resolves lookups case- and normalization-insensitively),
    // the archive could only carry one file there, so the produced
    // bytes would go unverified.  Checked for every declared path,
    // duplicates deduplicated (the declaration validator already
    // rejects fold-equal repeats).
    let mut checked: BTreeSet<&str> = BTreeSet::new();
    for patch in provenance.patches() {
        if !checked.insert(patch.as_str()) {
            continue;
        }
        let conflicts =
            create_would_conflict(dest, patch.as_str()).map_err(|source| MaterializeError::Io {
                path: dest.join(patch.as_std_path()),
                source,
            })?;
        if conflicts {
            return Err(MaterializeError::Defect(MaterializeDefect::PatchInvalid(
                "shadows tree",
            )));
        }
    }

    Ok(())
}

fn extract_archive(
    provenance: &UpstreamProvenance,
    archive: &Path,
    dest: &Path,
) -> Result<(), MaterializeError> {
    let extract = match provenance.format() {
        cabin_core::UpstreamFormat::TarGz => safe_extract_tar_gz,
        cabin_core::UpstreamFormat::Zip => safe_extract_zip,
    };
    let extracted = extract(
        archive,
        dest,
        SafeExtractOptions {
            strip_prefix: provenance.strip_prefix(),
            // Real upstream release archives carry convenience
            // symlinks; nothing is materialized for a skipped entry,
            // so a symlink can never satisfy a published file.
            skip_symlinks: true,
            // And paths that differ only in case or normalization
            // (libsass spells one test directory both ways): the tree
            // must not depend on whether this host tells them apart.
            skip_case_collisions: true,
        },
    );
    let Err(err) = extracted else { return Ok(()) };
    Err(match err {
        // `Io` covers real filesystem faults, a gzip/deflate stream
        // that would not decode (the extractor's copy loop maps a
        // mid-stream read failure to `Io` on the destination file),
        // and an entry name the filesystem cannot materialize (a
        // 256-byte component passes the extractor's 256-byte *path*
        // cap but exceeds `NAME_MAX`).  Split on the error kind: a
        // decode failure surfaces as `UnexpectedEof` / `InvalidData`
        // / `InvalidInput` and an unmaterializable name as
        // `InvalidFilename` - none of which a local read or write of
        // a well-named complete file can produce - and both are
        // deterministic given the pinned bytes (the digest already
        // matched), so they are defects rather than environmental
        // failures.
        ArtifactError::Io { path, source } => match source.kind() {
            io::ErrorKind::UnexpectedEof
            | io::ErrorKind::InvalidData
            | io::ErrorKind::InvalidInput => {
                MaterializeError::Defect(MaterializeDefect::ArchiveInvalid(Some("stream")))
            }
            io::ErrorKind::InvalidFilename => {
                MaterializeError::Defect(MaterializeDefect::ArchiveInvalid(Some("file name")))
            }
            _ => MaterializeError::Io { path, source },
        },
        ArtifactError::MissingStripPrefix { .. } => {
            MaterializeError::Defect(MaterializeDefect::ArchiveInvalid(Some("strip prefix")))
        }
        // Everything else the hardened extractor refuses is caused by
        // the archive bytes (hostile entries, bomb caps, truncation,
        // a corrupt stream): the pinned archive itself cannot be
        // interpreted as declared.
        _ => MaterializeError::Defect(MaterializeDefect::ArchiveInvalid(None)),
    })
}

fn apply_declared_patches(
    provenance: &UpstreamProvenance,
    dest: &Path,
    fetch_patch: &mut dyn FnMut(&Utf8Path) -> Result<PatchFetch, MaterializeError>,
) -> Result<(), MaterializeError> {
    if provenance.patches().is_empty() {
        return Ok(());
    }
    let mut resolved = Vec::with_capacity(provenance.patches().len());
    for path in provenance.patches() {
        let bytes = match fetch_patch(path)? {
            PatchFetch::Found(bytes) => bytes,
            PatchFetch::Missing => {
                return Err(MaterializeError::Defect(MaterializeDefect::PatchInvalid(
                    "missing file",
                )));
            }
        };
        if bytes.len() > cabin_core::MAX_PATCH_BYTES {
            return Err(MaterializeError::Defect(MaterializeDefect::PatchInvalid(
                "too large",
            )));
        }
        resolved.push((path.as_str().to_owned(), bytes));
    }
    let inputs: Vec<PatchInput<'_>> = resolved
        .iter()
        .map(|(name, bytes)| PatchInput { name, bytes })
        .collect();
    match apply_unified_patches(dest, &inputs) {
        Ok(()) => Ok(()),
        Err(PatchError::Io { path, source }) => Err(MaterializeError::Io { path, source }),
        Err(err) => Err(MaterializeError::Defect(MaterializeDefect::PatchInvalid(
            patch_error_detail(&err),
        ))),
    }
}

/// The stable detail vocabulary for engine failures, shared verbatim
/// with the registry verifier's `UpstreamPatchInvalid` reason.
fn patch_error_detail(err: &PatchError) -> &'static str {
    match err {
        PatchError::Io { .. } => unreachable!("Io is mapped before this"),
        PatchError::Malformed { .. } => "malformed",
        PatchError::Binary { .. } => "binary",
        PatchError::UnsafePath { .. } => "unsafe path",
        PatchError::MissingTarget { .. } => "missing target",
        PatchError::TargetConflict { .. } => "target conflict",
        PatchError::ContextMismatch { .. } => "context mismatch",
        PatchError::TargetTooLarge { .. } => "target too large",
        PatchError::WorkBudgetExceeded { .. } => "work budget exceeded",
        PatchError::TooManyFileEntries { .. } => "too many file entries",
    }
}

/// Write the template `from` to `to` with its placeholders filled.
fn fill_copy(
    from: &Path,
    to: PathBuf,
    fill: &BTreeMap<String, FillValue>,
) -> Result<(), MaterializeError> {
    let io = |source| MaterializeError::Io {
        path: from.to_path_buf(),
        source,
    };
    if from.metadata().map_err(io)?.len() > MAX_PATCH_TARGET_BYTES {
        return Err(MaterializeError::Defect(MaterializeDefect::CopyInvalid(
            "too large",
        )));
    }
    let filled =
        fill_template(&fs::read(from).map_err(io)?, fill).map_err(MaterializeError::Defect)?;
    fs::write(&to, filled).map_err(|source| MaterializeError::Io { path: to, source })
}

/// Fill a copy step's template as `CMake`'s `configure_file` fills
/// `#cmakedefine`, `#cmakedefine01`, `@NAME@` and `${NAME}`
/// (`cmMakefile::ConfigureString`): a directive is found anywhere on its
/// line; a defined one turns each `#<blanks>cmakedefine` into
/// `#<blanks>define` and keeps the rest of the line, an undefined one
/// becomes `/* #undef NAME */` alone; placeholders are filled after.
/// Unlike `CMake`, line terminators stay as they are, a string never
/// means undefined, and every placeholder must name a key of the
/// right type and every key be used.
fn fill_template(
    template: &[u8],
    fill: &BTreeMap<String, FillValue>,
) -> Result<Vec<u8>, MaterializeDefect> {
    let mut used = BTreeSet::new();
    let mut out = Vec::with_capacity(template.len());
    for line in template.split_inclusive(|&byte| byte == b'\n') {
        let end = line.len()
            - match line {
                [.., b'\r', b'\n'] => 2,
                // A `\r` ends only the last line, as CMake reads it.
                [.., b'\n' | b'\r'] => 1,
                _ => 0,
            };
        let content = fill_directive(&line[..end], fill, &mut used)?;
        fill_placeholders(&content, fill, &mut used, &mut out)?;
        out.extend_from_slice(&line[end..]);
    }
    if out.len() as u64 > MAX_PATCH_TARGET_BYTES {
        return Err(MaterializeDefect::CopyInvalid("too large"));
    }
    if let Some(key) = fill.keys().find(|key| !used.contains(key.as_str())) {
        return Err(MaterializeDefect::FillInvalid {
            detail: "unused key",
            name: key.clone(),
        });
    }
    Ok(out)
}

/// Apply the line's `#cmakedefine` (checked first, as `CMake` does) or
/// `#cmakedefine01` directive, if it has one.
fn fill_directive<'a, 'f>(
    line: &'a [u8],
    fill: &'f BTreeMap<String, FillValue>,
    used: &mut BTreeSet<&'f str>,
) -> Result<Cow<'a, [u8]>, MaterializeDefect> {
    for word in ["cmakedefine", "cmakedefine01"] {
        let Some((hash, name)) = find_directive(line, word.as_bytes()) else {
            continue;
        };
        let name = String::from_utf8_lossy(&line[name]);
        let value = fill_value(fill, used, &name, || format!("#{word} {name}"))?;
        let directive = [&line[hash.clone()], word.as_bytes()].concat();
        let define = [&line[hash], b"define".as_slice()].concat();
        return Ok(Cow::Owned(match (word, value) {
            ("cmakedefine", FillValue::Bool(false)) => format!("/* #undef {name} */").into_bytes(),
            ("cmakedefine", _) => replace_all(line, &directive, &define),
            (_, FillValue::Bool(on)) => {
                let mut line = replace_all(line, &directive, &define);
                line.extend_from_slice(if *on { b" 1" } else { b" 0" });
                line
            }
            (_, FillValue::String(_)) => {
                return Err(MaterializeDefect::FillInvalid {
                    detail: "value type",
                    name: format!("#{word} {name}"),
                });
            }
        }));
    }
    Ok(Cow::Borrowed(line))
}

/// The leftmost match of `CMake`'s `#([ \t]*)<word>[ \t]+([A-Za-z_0-9]*)`
/// on `line`: the range of `#` and its blanks, and the name's range.
fn find_directive(line: &[u8], word: &[u8]) -> Option<(Range<usize>, Range<usize>)> {
    let blanks = |from: usize| {
        from + line[from..]
            .iter()
            .take_while(|&&byte| byte == b' ' || byte == b'\t')
            .count()
    };
    (0..line.len())
        .filter(|&hash| line[hash] == b'#')
        .find_map(|hash| {
            let indent = blanks(hash + 1);
            if !line[indent..].starts_with(word) {
                return None;
            }
            let after = indent + word.len();
            let start = blanks(after);
            if start == after {
                return None;
            }
            let len = line[start..]
                .iter()
                .take_while(|&&byte| byte == b'_' || byte.is_ascii_alphanumeric())
                .count();
            Some((hash..indent, start..start + len))
        })
}

fn replace_all(line: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.windows(from.len()).position(|window| window == from) {
        out.extend_from_slice(&rest[..at]);
        out.extend_from_slice(to);
        rest = &rest[at + from.len()..];
    }
    out.extend_from_slice(rest);
    out
}

/// Replace the line's `@NAME@` and `${NAME}` placeholders, NAME spelled
/// in `CMake`'s variable-name bytes, appending the result to `out`.
fn fill_placeholders<'f>(
    line: &[u8],
    fill: &'f BTreeMap<String, FillValue>,
    used: &mut BTreeSet<&'f str>,
    out: &mut Vec<u8>,
) -> Result<(), MaterializeDefect> {
    let mut nested = None;
    let mut at = 0;
    while at < line.len() {
        let rest = &line[at..];
        let (name, spelled, len) = match rest {
            [b'@', tail @ ..] => match tail.iter().position(|&byte| byte == b'@') {
                Some(len) if len > 0 && tail[..len].iter().all(|&byte| cmake_name_byte(byte)) => {
                    let name = String::from_utf8_lossy(&tail[..len]);
                    (name.clone(), format!("@{name}@"), len + 2)
                }
                _ => {
                    out.push(b'@');
                    at += 1;
                    continue;
                }
            },
            [b'$', b'{', tail @ ..] => {
                let len = tail
                    .iter()
                    .take_while(|&&byte| cmake_name_byte(byte))
                    .count();
                if tail.get(len) != Some(&b'}') {
                    // A closed nested reference such as `${A${B}}`, whose
                    // name `CMake` would compute, is text through its `}`.
                    let text = if tail[len..].starts_with(b"${") {
                        let ends = nested.get_or_insert_with(|| nested_reference_ends(line));
                        ends.binary_search_by_key(&at, |&(start, _)| start)
                            .map_or(1, |index| ends[index].1 - at)
                    } else {
                        1
                    };
                    out.extend_from_slice(&rest[..text]);
                    at += text;
                    continue;
                }
                let name = String::from_utf8_lossy(&tail[..len]);
                (name.clone(), format!("${{{name}}}"), len + 3)
            }
            [byte, ..] => {
                out.push(*byte);
                at += 1;
                continue;
            }
            [] => break,
        };
        let FillValue::String(value) = fill_value(fill, used, &name, || spelled.clone())? else {
            return Err(MaterializeDefect::FillInvalid {
                detail: "value type",
                name: spelled,
            });
        };
        out.extend_from_slice(value.as_bytes());
        if out.len() as u64 > MAX_PATCH_TARGET_BYTES {
            return Err(MaterializeDefect::CopyInvalid("too large"));
        }
        at += len;
    }
    Ok(())
}

fn cmake_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"/_.+-".contains(&byte)
}

/// The start and end of each closed nested reference on `line`, sorted:
/// `${` and `}` around name bytes and closed references only, as `CMake`
/// reads one.  A single pass and a sort, so a hostile line cannot cost
/// quadratic time.
fn nested_reference_ends(line: &[u8]) -> Vec<(usize, usize)> {
    let mut open = Vec::new();
    let mut ends = Vec::new();
    let mut at = 0;
    while at < line.len() {
        match line[at] {
            b'$' if line.get(at + 1) == Some(&b'{') => {
                open.push(at);
                at += 1;
            }
            b'}' => {
                if let Some(start) = open.pop() {
                    let name = &line[start + 2..];
                    let len = name
                        .iter()
                        .take_while(|&&byte| cmake_name_byte(byte))
                        .count();
                    if name[len..].starts_with(b"${") {
                        ends.push((start, at + 1));
                    }
                }
            }
            byte if cmake_name_byte(byte) => {}
            _ => open.clear(),
        }
        at += 1;
    }
    ends.sort_unstable();
    ends
}

fn fill_value<'f>(
    fill: &'f BTreeMap<String, FillValue>,
    used: &mut BTreeSet<&'f str>,
    name: &str,
    spelled: impl FnOnce() -> String,
) -> Result<&'f FillValue, MaterializeDefect> {
    let (key, value) = fill
        .get_key_value(name)
        .ok_or_else(|| MaterializeDefect::FillInvalid {
            detail: "unfilled placeholder",
            name: spelled(),
        })?;
    used.insert(key);
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::assert_matches;
    use std::io::Write as _;

    /// A one-file tar.gz under `prefix/`, plus its SHA-256.
    fn tar_gz(dir: &Path, prefix: &str, name: &str, body: &str) -> (PathBuf, String) {
        let path = dir.join("upstream.tar.gz");
        let file = fs::File::create(&path).unwrap();
        let mut builder = tar::Builder::new(GzEncoder::new(file, Compression::default()));
        let bytes = body.as_bytes();
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_cksum();
        builder
            .append_data(
                &mut header,
                format!("{prefix}/{name}"),
                &mut std::io::Cursor::new(bytes),
            )
            .unwrap();
        builder
            .into_inner()
            .unwrap()
            .finish()
            .unwrap()
            .flush()
            .unwrap();
        let digest = cabin_core::hash::hash_reader(fs::File::open(&path).unwrap()).unwrap();
        (path, digest)
    }

    fn tar_gz_files(dir: &Path, prefix: &str, files: &[(&str, &[u8])]) -> (PathBuf, String) {
        let path = dir.join("upstream.tar.gz");
        let file = fs::File::create(&path).unwrap();
        let mut builder = tar::Builder::new(GzEncoder::new(file, Compression::default()));
        for (name, bytes) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_entry_type(tar::EntryType::Regular);
            header.set_cksum();
            builder
                .append_data(
                    &mut header,
                    format!("{prefix}/{name}"),
                    &mut std::io::Cursor::new(*bytes),
                )
                .unwrap();
        }
        builder
            .into_inner()
            .unwrap()
            .finish()
            .unwrap()
            .flush()
            .unwrap();
        let digest = cabin_core::hash::hash_reader(fs::File::open(&path).unwrap()).unwrap();
        (path, digest)
    }

    fn provenance(sha256: &str, patches: &[&str]) -> UpstreamProvenance {
        UpstreamProvenance::new(
            "https://upstream.invalid/lib-1.0.tar.gz",
            &format!("sha256:{sha256}"),
            "tar.gz",
            Some("lib-1.0".to_owned()),
            Vec::new(),
            patches.iter().map(|p| (*p).to_owned()).collect(),
        )
        .unwrap()
    }

    /// The tree is the same on a filesystem that ignores case as on
    /// one that respects it.  Of two archive entries that differ only
    /// in case the first is extracted, and a copy step matches paths
    /// by their spelling: it neither reads a source nor replaces a
    /// destination that only a filesystem ignoring case would find.
    #[test]
    fn the_tree_does_not_depend_on_the_filesystem_ignoring_case() {
        let dir = assert_fs::TempDir::new().unwrap();
        let (archive, digest) = tar_gz_files(
            dir.path(),
            "lib-1.0",
            &[
                ("src/lib.c", b"first\n"),
                ("src/LIB.c", b"second\n"),
                ("config.h.in", b"config\n"),
            ],
        );
        for (from, to, defect) in [
            ("config.h.in", "src/lib.c", None),
            ("config.h.in", "include/config.h", None),
            ("config.h.in", "src/Lib.c", Some("destination")),
            ("config.h.in", "SRC/config.h", Some("destination")),
            ("Config.h.in", "config.h", Some("missing source")),
        ] {
            let dest = dir.path().join("tree");
            let _ = fs::remove_dir_all(&dest);
            fs::create_dir_all(&dest).unwrap();
            let declared = UpstreamProvenance::new(
                "https://upstream.invalid/lib-1.0.tar.gz",
                &format!("sha256:{digest}"),
                "tar.gz",
                Some("lib-1.0".to_owned()),
                vec![cabin_core::UpstreamCopy::new(from.to_owned(), to.to_owned()).unwrap()],
                Vec::new(),
            )
            .unwrap();
            let mut fetch = |_: &Utf8Path| Ok(PatchFetch::Missing);
            let result = materialize_upstream(&declared, &archive, &dest, &mut fetch);
            if let Some(detail) = defect {
                assert_matches!(
                    &result,
                    Err(MaterializeError::Defect(MaterializeDefect::CopyInvalid(found)))
                        if *found == detail,
                    "{from} -> {to}: {result:?}"
                );
                continue;
            }
            result.unwrap();
            assert_eq!(fs::read(dest.join(to)).unwrap(), b"config\n");
            let mut sources: Vec<_> = fs::read_dir(dest.join("src"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            sources.sort();
            assert_eq!(sources, ["lib.c"], "{from} -> {to}");
        }
        // Without a copy over it, `src/lib.c` is the first entry's.
        let dest = dir.path().join("plain");
        fs::create_dir_all(&dest).unwrap();
        let mut fetch = |_: &Utf8Path| Ok(PatchFetch::Missing);
        materialize_upstream(&provenance(&digest, &[]), &archive, &dest, &mut fetch).unwrap();
        assert_eq!(fs::read(dest.join("src/lib.c")).unwrap(), b"first\n");
    }

    /// Each declared empty file is created with zero bytes, its
    /// parents with it, after the copy steps and before the patches,
    /// which may then edit it.
    #[test]
    fn empty_files_are_created_between_the_copies_and_the_patches() {
        let dir = assert_fs::TempDir::new().unwrap();
        let (archive, digest) = tar_gz(dir.path(), "lib-1.0", "config.h.in", "config\n");
        let dest = dir.path().join("tree");
        fs::create_dir_all(&dest).unwrap();
        let declared = UpstreamProvenance::new(
            "https://upstream.invalid/lib-1.0.tar.gz",
            &format!("sha256:{digest}"),
            "tar.gz",
            Some("lib-1.0".to_owned()),
            vec![
                cabin_core::UpstreamCopy::new("config.h.in".to_owned(), "gen/config.h".to_owned())
                    .unwrap(),
            ],
            vec!["patches/p.patch".to_owned()],
        )
        .unwrap()
        .with_empty_files(vec![
            "cabin/deep/config.h".to_owned(),
            "gen/export.h".to_owned(),
        ])
        .unwrap();
        let patch = br"--- a/gen/export.h
+++ b/gen/export.h
@@ -0,0 +1,1 @@
+#define LIB_EXPORT
"
        .to_vec();
        let mut fetch = |_: &Utf8Path| Ok(PatchFetch::Found(patch.clone()));
        materialize_upstream(&declared, &archive, &dest, &mut fetch).unwrap();
        assert_eq!(fs::read(dest.join("cabin/deep/config.h")).unwrap(), b"");
        assert_eq!(fs::read(dest.join("gen/config.h")).unwrap(), b"config\n");
        assert_eq!(
            fs::read(dest.join("gen/export.h")).unwrap(),
            b"#define LIB_EXPORT\n"
        );
    }

    /// An empty file names a path the tree holds under no spelling
    /// once the copy steps ran, below no regular file: it never
    /// truncates or replaces a file, and the tree does not depend on
    /// whether the filesystem ignores case.
    #[test]
    fn an_empty_file_the_tree_already_holds_is_a_defect() {
        let dir = assert_fs::TempDir::new().unwrap();
        let (archive, digest) = tar_gz_files(
            dir.path(),
            "lib-1.0",
            &[
                ("config.h", b"upstream\n"),
                ("inc/a.h", b"a\n"),
                ("data.txt", b"data\n"),
                ("src.in", b"src\n"),
            ],
        );
        for (path, defect) in [
            ("config.h", true),
            ("CONFIG.H", true),
            ("inc", true),
            ("data.txt/x.h", true),
            // `Gen/` is the copy step's.
            ("gen/x.h", true),
            ("inc/b.h", false),
            ("Gen/x.h", false),
        ] {
            let dest = dir.path().join("tree");
            let _ = fs::remove_dir_all(&dest);
            fs::create_dir_all(&dest).unwrap();
            let declared = UpstreamProvenance::new(
                "https://upstream.invalid/lib-1.0.tar.gz",
                &format!("sha256:{digest}"),
                "tar.gz",
                Some("lib-1.0".to_owned()),
                vec![
                    cabin_core::UpstreamCopy::new("src.in".to_owned(), "Gen/out.h".to_owned())
                        .unwrap(),
                ],
                Vec::new(),
            )
            .unwrap()
            .with_empty_files(vec![path.to_owned()])
            .unwrap();
            let mut fetch = |_: &Utf8Path| Ok(PatchFetch::Missing);
            let result = materialize_upstream(&declared, &archive, &dest, &mut fetch);
            if defect {
                assert_matches!(
                    &result,
                    Err(MaterializeError::Defect(
                        MaterializeDefect::EmptyFileInvalid
                    )),
                    "{path}: {result:?}"
                );
            } else {
                result.unwrap();
                assert_eq!(fs::read(dest.join(path)).unwrap(), b"", "{path}");
            }
            assert_eq!(fs::read(dest.join("config.h")).unwrap(), b"upstream\n");
        }
    }

    /// Drive a real patch failure end to end and report its defect.
    fn defect_for_patch(patch: &[u8]) -> MaterializeDefect {
        let dir = assert_fs::TempDir::new().unwrap();
        let (archive, digest) = tar_gz(dir.path(), "lib-1.0", "t.txt", "old\n");
        let dest = dir.path().join("tree");
        fs::create_dir_all(&dest).unwrap();
        let declared = provenance(&digest, &["patches/p.patch"]);
        let bytes = patch.to_vec();
        let mut fetch = |_: &Utf8Path| Ok(PatchFetch::Found(bytes.clone()));
        match materialize_upstream(&declared, &archive, &dest, &mut fetch) {
            Err(MaterializeError::Defect(defect)) => defect,
            other => panic!("expected a defect, got {other:?}"),
        }
    }

    /// Every engine failure must surface its documented stable
    /// detail: the registry verifier renders these strings verbatim
    /// as rejection reasons, so a mistyped arm would silently change
    /// a published verdict's wire text.  Driven through the real
    /// engine, not by constructing the defect.
    #[test]
    fn engine_failures_map_to_their_documented_details() {
        for (patch, expected) in [
            (&b"this is not a diff\n"[..], "malformed"),
            (&b"Binary files a/t.txt and b/t.txt differ\n"[..], "binary"),
            (
                &br"--- a/../escape.txt
+++ b/../escape.txt
@@ -1,1 +1,1 @@
-x
+y
"[..],
                "unsafe path",
            ),
            (
                &br"--- a/absent.txt
+++ b/absent.txt
@@ -1,1 +1,1 @@
-x
+y
"[..],
                "missing target",
            ),
            (
                &br"--- a/t.txt
+++ b/t.txt
@@ -1,1 +1,1 @@
-nope
+y
"[..],
                "context mismatch",
            ),
        ] {
            assert_eq!(
                defect_for_patch(patch),
                MaterializeDefect::PatchInvalid(expected),
                "patch: {}",
                String::from_utf8_lossy(patch)
            );
        }
    }

    /// A patch the caller's source does not hold is a deterministic
    /// defect, never an I/O error.
    #[test]
    fn an_absent_patch_source_is_a_deterministic_defect() {
        let dir = assert_fs::TempDir::new().unwrap();
        let (archive, digest) = tar_gz(dir.path(), "lib-1.0", "t.txt", "old\n");
        let declared = provenance(&digest, &["patches/p.patch"]);
        let dest = dir.path().join("tree");
        fs::create_dir_all(&dest).unwrap();
        let mut fetch = |_: &Utf8Path| Ok(PatchFetch::Missing);
        let err = materialize_upstream(&declared, &archive, &dest, &mut fetch).unwrap_err();
        assert_matches!(
            err,
            MaterializeError::Defect(MaterializeDefect::PatchInvalid("missing file"))
        );
    }

    /// A checksum that does not match the pin is a defect, and
    /// nothing is extracted.
    #[test]
    fn a_checksum_mismatch_refuses_before_extraction() {
        let dir = assert_fs::TempDir::new().unwrap();
        let (archive, _) = tar_gz(dir.path(), "lib-1.0", "t.txt", "old\n");
        let dest = dir.path().join("tree");
        fs::create_dir_all(&dest).unwrap();
        let declared = provenance(&"a".repeat(64), &[]);
        let mut fetch = |_: &Utf8Path| Ok(PatchFetch::Missing);
        let err = materialize_upstream(&declared, &archive, &dest, &mut fetch).unwrap_err();
        assert_matches!(
            err,
            MaterializeError::Defect(MaterializeDefect::ChecksumMismatch)
        );
        assert!(fs::read_dir(&dest).unwrap().next().is_none());
    }

    /// The remaining engine caps, each driven end to end: their
    /// details are rendered verbatim as rejection reasons too, and
    /// none of them may reclassify as an environment error.
    #[test]
    fn engine_caps_map_to_their_documented_details() {
        // Two entries in one patch whose targets collide under the
        // fold: "target conflict".
        let dir = assert_fs::TempDir::new().unwrap();
        let (archive, digest) = tar_gz_files(
            dir.path(),
            "lib-1.0",
            &[("t.txt", b"old\n"), ("u.txt", b"old\n")],
        );
        let dest = dir.path().join("tree");
        fs::create_dir_all(&dest).unwrap();
        let declared = provenance(&digest, &["patches/p.patch"]);
        let patch = br"--- /dev/null
+++ b/T.TXT
@@ -0,0 +1,1 @@
+new
"
        .to_vec();
        let mut fetch = |_: &Utf8Path| Ok(PatchFetch::Found(patch.clone()));
        let err = materialize_upstream(&declared, &archive, &dest, &mut fetch).unwrap_err();
        assert_matches!(
            err,
            MaterializeError::Defect(MaterializeDefect::PatchInvalid("target conflict"))
        );

        // A target one byte over the per-target cap: "target too
        // large".  16 MiB + 1 of newlines stays under the extractor's
        // 64 MiB ratio floor, so the ratio cap never engages.
        let dir = assert_fs::TempDir::new().unwrap();
        let big = vec![b'\n'; usize::try_from(crate::patch::MAX_PATCH_TARGET_BYTES + 1).unwrap()];
        let (archive, digest) = tar_gz_files(dir.path(), "lib-1.0", &[("big.txt", &big)]);
        let dest = dir.path().join("tree");
        fs::create_dir_all(&dest).unwrap();
        let declared = provenance(&digest, &["patches/p.patch"]);
        let patch = br"--- a/big.txt
+++ b/big.txt
@@ -1,1 +1,1 @@
-
+x
"
        .to_vec();
        let mut fetch = |_: &Utf8Path| Ok(PatchFetch::Found(patch.clone()));
        let err = materialize_upstream(&declared, &archive, &dest, &mut fetch).unwrap_err();
        assert_matches!(
            err,
            MaterializeError::Defect(MaterializeDefect::PatchInvalid("target too large"))
        );

        // The work-budget cap alone cannot be driven end to end
        // affordably (crossing it means charging over 128 MiB of
        // patch reads and writes per run); the engine's own tests
        // cover it firing, and the detail mapping it routes through is
        // pinned directly.
        assert_eq!(
            patch_error_detail(&PatchError::WorkBudgetExceeded { total: 2, limit: 1 }),
            "work budget exceeded"
        );

        // One over the declared-entry cap, all in one patch: "too
        // many file entries" (counted before anything applies).
        let dir = assert_fs::TempDir::new().unwrap();
        let (archive, digest) = tar_gz_files(dir.path(), "lib-1.0", &[("t.txt", b"old\n")]);
        let dest = dir.path().join("tree");
        fs::create_dir_all(&dest).unwrap();
        let declared = provenance(&digest, &["patches/p.patch"]);
        let mut many = String::new();
        for i in 0..=crate::patch::MAX_PATCH_FILE_ENTRIES {
            use std::fmt::Write as _;
            writeln!(
                many,
                r"--- /dev/null
+++ b/f{i}.txt
@@ -0,0 +1,1 @@
+x"
            )
            .unwrap();
        }
        let patch = many.into_bytes();
        let mut fetch = |_: &Utf8Path| Ok(PatchFetch::Found(patch.clone()));
        let err = materialize_upstream(&declared, &archive, &dest, &mut fetch).unwrap_err();
        assert_matches!(
            err,
            MaterializeError::Defect(MaterializeDefect::PatchInvalid("too many file entries"))
        );
    }

    /// `Found` bytes over the per-patch cap are a deterministic defect.
    #[test]
    fn oversized_fetched_patch_bytes_are_refused() {
        let dir = assert_fs::TempDir::new().unwrap();
        let (archive, digest) = tar_gz(dir.path(), "lib-1.0", "t.txt", "old\n");
        let dest = dir.path().join("tree");
        fs::create_dir_all(&dest).unwrap();
        let declared = provenance(&digest, &["patches/p.patch"]);
        let huge = vec![b' '; cabin_core::MAX_PATCH_BYTES + 1];
        let mut fetch = |_: &Utf8Path| Ok(PatchFetch::Found(huge.clone()));
        let err = materialize_upstream(&declared, &archive, &dest, &mut fetch).unwrap_err();
        assert_matches!(
            err,
            MaterializeError::Defect(MaterializeDefect::PatchInvalid("too large"))
        );
    }

    /// The shadow check runs under the collision fold - `README`
    /// shadows an upstream `Readme`, because macOS and Windows
    /// resolve the two to one file, so the published archive could
    /// not carry both and the upstream bytes would go unverified.
    #[test]
    fn a_fold_shadowing_patch_path_is_refused() {
        let dir = assert_fs::TempDir::new().unwrap();
        let (archive, digest) = tar_gz(dir.path(), "lib-1.0", "Readme", "upstream\n");
        let dest = dir.path().join("tree");
        fs::create_dir_all(&dest).unwrap();
        let declared = provenance(&digest, &["README"]);
        let patch = br"--- /dev/null
+++ b/other.txt
@@ -0,0 +1,1 @@
+x
"
        .to_vec();
        let mut fetch = |_: &Utf8Path| Ok(PatchFetch::Found(patch.clone()));
        let err = materialize_upstream(&declared, &archive, &dest, &mut fetch).unwrap_err();
        assert_matches!(
            err,
            MaterializeError::Defect(MaterializeDefect::PatchInvalid("shadows tree"))
        );
    }

    /// A declared patch path that names a file the assembled tree
    /// produces is the `shadows tree` defect: the patch file is
    /// placed at that path, and would replace the tree's file with
    /// bytes no diff accounts for.
    #[test]
    fn a_patch_path_shadowing_the_assembled_tree_is_refused() {
        let dir = assert_fs::TempDir::new().unwrap();
        let (archive, digest) = tar_gz(dir.path(), "lib-1.0", "shadow.txt", "upstream\n");
        let dest = dir.path().join("tree");
        fs::create_dir_all(&dest).unwrap();
        let declared = provenance(&digest, &["shadow.txt"]);
        let patch = br"--- a/shadow.txt
+++ b/shadow.txt
@@ -1,1 +1,1 @@
-upstream
+patched
"
        .to_vec();
        let mut fetch = |_: &Utf8Path| Ok(PatchFetch::Found(patch.clone()));
        let err = materialize_upstream(&declared, &archive, &dest, &mut fetch).unwrap_err();
        assert_matches!(
            err,
            MaterializeError::Defect(MaterializeDefect::PatchInvalid("shadows tree"))
        );
    }

    fn fill(entries: &[(&str, FillValue)]) -> BTreeMap<String, FillValue> {
        entries
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.clone()))
            .collect()
    }

    fn string(value: &str) -> FillValue {
        FillValue::String(value.to_owned())
    }

    fn filled(template: &str, entries: &[(&str, FillValue)]) -> String {
        String::from_utf8(fill_template(template.as_bytes(), &fill(entries)).unwrap()).unwrap()
    }

    fn unfit(template: &str, entries: &[(&str, FillValue)]) -> MaterializeDefect {
        fill_template(template.as_bytes(), &fill(entries)).unwrap_err()
    }

    /// Excerpts of real templates, expected bytes as the foundation
    /// ports' patches spell `CMake`'s output: imath 3.2.3
    /// `config/ImathConfig.h.in`, srt 1.5.7 `srtcore/version.h.in` (a
    /// false `#cmakedefine` drops the line's `@X@`), and uriparser 1.0.3
    /// `src/UriConfig.h.in` (an e-mail address stays as it is).
    #[test]
    fn fills_like_cmake_configure_file() {
        let imath = r#"#cmakedefine IMATH_HALF_USE_LOOKUP_TABLE
#cmakedefine IMATH_HAVE_LARGE_STACK
#define IMATH_INTERNAL_NAMESPACE @IMATH_INTERNAL_NAMESPACE@
#define IMATH_VERSION_STRING "@IMATH_VERSION@"
#define IMATH_VERSION_RELEASE_TYPE "@IMATH_VERSION_RELEASE_TYPE@"
#cmakedefine01 IMATH_USE_NOEXCEPT
"#;
        assert_eq!(
            filled(
                imath,
                &[
                    ("IMATH_HALF_USE_LOOKUP_TABLE", FillValue::Bool(true)),
                    ("IMATH_HAVE_LARGE_STACK", FillValue::Bool(false)),
                    ("IMATH_INTERNAL_NAMESPACE", string("Imath_3_2")),
                    ("IMATH_VERSION", string("3.2.3")),
                    ("IMATH_VERSION_RELEASE_TYPE", string("")),
                    ("IMATH_USE_NOEXCEPT", FillValue::Bool(true)),
                ],
            ),
            r#"#define IMATH_HALF_USE_LOOKUP_TABLE
/* #undef IMATH_HAVE_LARGE_STACK */
#define IMATH_INTERNAL_NAMESPACE Imath_3_2
#define IMATH_VERSION_STRING "3.2.3"
#define IMATH_VERSION_RELEASE_TYPE ""
#define IMATH_USE_NOEXCEPT 1
"#
        );

        let srt = r#"#define SRT_VERSION_PATCH @SRT_VERSION_PATCH@
#cmakedefine SRT_VERSION_BUILD @CI_BUILD_NUMBER_STRING@

#define SRT_VERSION_STRING "@SRT_VERSION@"
"#;
        assert_eq!(
            filled(
                srt,
                &[
                    ("SRT_VERSION_PATCH", string("7")),
                    ("SRT_VERSION_BUILD", FillValue::Bool(false)),
                    ("SRT_VERSION", string("1.5.7")),
                ],
            ),
            r#"#define SRT_VERSION_PATCH 7
/* #undef SRT_VERSION_BUILD */

#define SRT_VERSION_STRING "1.5.7"
"#
        );

        let uriparser = r#" * Copyright (C) 2018, Sebastian Pipping <sebastian@pipping.org>
#  define PACKAGE_VERSION "@PROJECT_VERSION@"
#cmakedefine HAVE_WPRINTF
#cmakedefine HAVE_REALLOCARRAY
"#;
        assert_eq!(
            filled(
                uriparser,
                &[
                    ("PROJECT_VERSION", string("1.0.3")),
                    ("HAVE_WPRINTF", FillValue::Bool(true)),
                    ("HAVE_REALLOCARRAY", FillValue::Bool(false)),
                ],
            ),
            r#" * Copyright (C) 2018, Sebastian Pipping <sebastian@pipping.org>
#  define PACKAGE_VERSION "1.0.3"
#define HAVE_WPRINTF
/* #undef HAVE_REALLOCARRAY */
"#
        );
    }

    /// `CMake`'s directive regexes are unanchored and keep the blanks
    /// after `#`: a defined line keeps everything around the word, an
    /// undefined one becomes the comment alone.
    #[test]
    fn directives_keep_their_line_as_cmake_does() {
        let on = || FillValue::Bool(true);
        for (template, entries, expected) in [
            ("#  cmakedefine A x", vec![("A", on())], "#  define A x"),
            ("#\tcmakedefine A", vec![("A", string("v"))], "#\tdefine A"),
            ("  #cmakedefine A", vec![("A", on())], "  #define A"),
            ("// #cmakedefine A", vec![("A", on())], "// #define A"),
            (
                "  #  cmakedefine A x",
                vec![("A", FillValue::Bool(false))],
                "/* #undef A */",
            ),
            (
                "#cmakedefine A \"@A@\" /* ${A} */",
                vec![("A", string("v"))],
                "#define A \"v\" /* v */",
            ),
            ("# cmakedefine01 B", vec![("B", on())], "# define B 1"),
            (
                "\t#cmakedefine01 B // b",
                vec![("B", FillValue::Bool(false))],
                "\t#define B // b 0",
            ),
        ] {
            assert_eq!(filled(template, &entries), expected, "{template:?}");
        }
    }

    #[test]
    fn line_terminators_are_kept() {
        let entries = [
            ("A", FillValue::Bool(true)),
            ("B", FillValue::Bool(false)),
            ("C", FillValue::Bool(true)),
            ("D", string("d")),
        ];
        assert_eq!(
            filled(
                "#cmakedefine A\r\n#cmakedefine B\r\n#cmakedefine01 C\r\n@D@\r\n\r\nend",
                &entries
            ),
            "#define A\r\n/* #undef B */\r\n#define C 1\r\nd\r\n\r\nend"
        );
        assert_eq!(filled("#cmakedefine01 C", &entries[2..3]), "#define C 1");
        assert_eq!(
            filled("#cmakedefine01 C\r", &entries[2..3]),
            "#define C 1\r"
        );
        assert_eq!(filled("x ${D}", &entries[3..]), "x d");
    }

    #[test]
    fn values_are_not_rescanned() {
        assert_eq!(
            filled("@A@ ${A}\n", &[("A", string("@A@ ${A} #cmakedefine A"))]),
            "@A@ ${A} #cmakedefine A @A@ ${A} #cmakedefine A\n"
        );
    }

    /// Text that does not form a placeholder is copied as it is.
    #[test]
    fn ordinary_at_and_dollar_text_is_untouched() {
        let text = "/** @brief see user@example.com, a@b c@d, @@, @{ @} */\n\
                    $ENV{HOME} $CACHE{X} ${A B} $<CONFIG> ${A${B${C}}.D} ${UNCLOSED $ @\n\
                    #if\n#define cmakedefine X\n#cmakedefineX Y\n#cmakedefine01X\n# cmakedefine\n#";
        let template = format!("{text}\n@USED@ ${{A ${{USED}}\n");
        assert_eq!(
            filled(&template, &[("USED", string("1"))]),
            format!("{text}\n1 ${{A 1\n")
        );
    }

    /// Unclosed nested references are scanned once per line, not once
    /// per `${`: this line would take minutes otherwise.
    #[test]
    fn unclosed_nesting_costs_linear_time() {
        let text = "${A".repeat(1 << 18);
        assert_eq!(
            filled(&format!("{text}@A@\n"), &[("A", string("1"))]),
            format!("{text}1\n")
        );
    }

    #[test]
    fn every_placeholder_must_name_a_key_of_its_type() {
        let unfilled = |name: &str| MaterializeDefect::FillInvalid {
            detail: "unfilled placeholder",
            name: name.to_owned(),
        };
        let a = [("A", string("1"))];
        for (template, name) in [
            ("@NOPE@ @A@", "@NOPE@"),
            ("${NOPE} @A@", "${NOPE}"),
            ("#cmakedefine NOPE\n@A@", "#cmakedefine NOPE"),
            ("#cmakedefine01 NOPE\n@A@", "#cmakedefine01 NOPE"),
            // CMake fills names that are no identifier, and `${}`.
            ("@lib.so@ @A@", "@lib.so@"),
            ("${a-b} @A@", "${a-b}"),
            ("${} @A@", "${}"),
            // A nested reference that does not close is no reference.
            ("@A@ /* ${B${NOPE} */ @MISSING@", "${NOPE}"),
            ("${B${NOPE} @A@ }", "${NOPE}"),
            ("#cmakedefine 1A\n@A@", "#cmakedefine 1A"),
        ] {
            assert_eq!(unfit(template, &a), unfilled(name), "{template:?}");
        }

        assert_eq!(
            unfit("@A@", &[("A", string("1")), ("B", FillValue::Bool(true))]),
            MaterializeDefect::FillInvalid {
                detail: "unused key",
                name: "B".to_owned()
            }
        );
        // A key used only on an undefined line is unused.
        assert_eq!(
            unfit(
                "#cmakedefine A @B@",
                &[("A", FillValue::Bool(false)), ("B", string("b"))]
            ),
            MaterializeDefect::FillInvalid {
                detail: "unused key",
                name: "B".to_owned()
            }
        );

        let on = [("A", FillValue::Bool(true))];
        for (template, entries, name) in [
            ("@A@", &on[..], "@A@"),
            ("${A}", &on[..], "${A}"),
            ("#cmakedefine A @A@", &on[..], "@A@"),
            ("#cmakedefine01 A", &a[..], "#cmakedefine01 A"),
        ] {
            assert_eq!(
                unfit(template, entries),
                MaterializeDefect::FillInvalid {
                    detail: "value type",
                    name: name.to_owned()
                },
                "{template:?}"
            );
        }
    }

    #[test]
    fn a_filled_result_over_the_per_file_cap_is_refused() {
        let value = "v".repeat(cabin_core::upstream::MAX_FILL_VALUE_BYTES);
        let count =
            usize::try_from(crate::patch::MAX_PATCH_TARGET_BYTES).unwrap() / value.len() + 1;
        assert_eq!(
            unfit(&"@A@".repeat(count), &[("A", string(&value))]),
            MaterializeDefect::CopyInvalid("too large")
        );
    }

    /// Through the pipeline: `from` stays, `to` holds the filled
    /// template, and an unfit table or an over-cap template is a
    /// deterministic defect.
    #[test]
    fn materialize_fills_a_copy_steps_template() {
        let dir = assert_fs::TempDir::new().unwrap();
        let big = vec![b'\n'; usize::try_from(crate::patch::MAX_PATCH_TARGET_BYTES + 1).unwrap()];
        let (archive, digest) = tar_gz_files(
            dir.path(),
            "lib-1.0",
            &[
                ("config.h.in", b"#define V \"@V@\"\n#cmakedefine01 ON\n"),
                ("big.h.in", &big),
            ],
        );
        let materialize = |from: &str, entries: &[(&str, FillValue)]| {
            let dest = dir.path().join("tree");
            let _ = fs::remove_dir_all(&dest);
            fs::create_dir_all(&dest).unwrap();
            let copy =
                cabin_core::UpstreamCopy::new(from.to_owned(), "include/config.h".to_owned())
                    .unwrap()
                    .with_fill(fill(entries))
                    .unwrap();
            let declared = UpstreamProvenance::new(
                "https://upstream.invalid/lib-1.0.tar.gz",
                &format!("sha256:{digest}"),
                "tar.gz",
                Some("lib-1.0".to_owned()),
                vec![copy],
                Vec::new(),
            )
            .unwrap();
            let mut fetch = |_: &Utf8Path| Ok(PatchFetch::Missing);
            materialize_upstream(&declared, &archive, &dest, &mut fetch).map(|()| dest)
        };

        let dest = materialize(
            "config.h.in",
            &[("V", string("1.0")), ("ON", FillValue::Bool(true))],
        )
        .unwrap();
        assert_eq!(
            fs::read(dest.join("include/config.h")).unwrap(),
            b"#define V \"1.0\"\n#define ON 1\n"
        );
        assert_eq!(
            fs::read(dest.join("config.h.in")).unwrap(),
            b"#define V \"@V@\"\n#cmakedefine01 ON\n"
        );

        let err = materialize("config.h.in", &[("ON", FillValue::Bool(true))]).unwrap_err();
        assert_matches!(
            err,
            MaterializeError::Defect(MaterializeDefect::FillInvalid { detail: "unfilled placeholder", ref name })
                if name == "@V@"
        );
        assert_eq!(
            err.to_string(),
            "invalid copy step (unfilled placeholder `@V@`)"
        );
        let err = materialize("big.h.in", &[("ON", FillValue::Bool(true))]).unwrap_err();
        assert_matches!(
            err,
            MaterializeError::Defect(MaterializeDefect::CopyInvalid("too large"))
        );
    }

    /// A filled copy step and declared empty files build one tree: the
    /// empty file comes after the filled header and a patch may edit it,
    /// but it never names the filled `to`, under any spelling.
    #[test]
    fn a_filled_copy_and_empty_files_build_one_tree() {
        let dir = assert_fs::TempDir::new().unwrap();
        let (archive, digest) = tar_gz(
            dir.path(),
            "lib-1.0",
            "config.h.in",
            "#cmakedefine HAVE_X\n#define V \"@V@\"\n",
        );
        let declared = |empty: &str| {
            let copy =
                cabin_core::UpstreamCopy::new("config.h.in".to_owned(), "gen/config.h".to_owned())
                    .unwrap()
                    .with_fill(fill(&[
                        ("HAVE_X", FillValue::Bool(false)),
                        ("V", string("1.0")),
                    ]))
                    .unwrap();
            UpstreamProvenance::new(
                "https://upstream.invalid/lib-1.0.tar.gz",
                &format!("sha256:{digest}"),
                "tar.gz",
                Some("lib-1.0".to_owned()),
                vec![copy],
                vec!["patches/p.patch".to_owned()],
            )
            .unwrap()
            .with_empty_files(vec![empty.to_owned()])
        };
        for empty in ["gen/config.h", "GEN/config.h"] {
            assert_matches!(
                declared(empty),
                Err(cabin_core::UpstreamError::ConflictingEmptyFilePath { .. }),
                "{empty}"
            );
        }

        let dest = dir.path().join("tree");
        fs::create_dir_all(&dest).unwrap();
        let patch = br#"--- a/gen/export.h
+++ b/gen/export.h
@@ -0,0 +1,1 @@
+#include "config.h"
"#
        .to_vec();
        let mut fetch = |_: &Utf8Path| Ok(PatchFetch::Found(patch.clone()));
        let declared = declared("gen/export.h").unwrap();
        materialize_upstream(&declared, &archive, &dest, &mut fetch).unwrap();
        assert_eq!(
            fs::read(dest.join("gen/config.h")).unwrap(),
            b"/* #undef HAVE_X */\n#define V \"1.0\"\n"
        );
        assert_eq!(
            fs::read(dest.join("gen/export.h")).unwrap(),
            b"#include \"config.h\"\n"
        );
    }
}
