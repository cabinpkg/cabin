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

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use cabin_core::UpstreamProvenance;
use camino::Utf8Path;

use crate::error::ArtifactError;
use crate::extract::{SafeExtractOptions, safe_extract_tar_gz, safe_extract_zip};
use crate::patch::{
    PatchError, PatchInput, apply_unified_patches, create_would_conflict, path_is_case_exact,
};

/// A deterministic materialization defect: given the same archive
/// bytes, declaration, and patch contents, the same defect fires
/// again.  The `&'static str` details are stable vocabulary the
/// verifier surfaces verbatim in rejection reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    /// ancestor of it) is occupied incompatibly.
    CopyInvalid(&'static str),
    /// A declared empty file names a path the tree already holds after
    /// the copy steps: a file or directory of that path under some
    /// spelling, or a regular file or differently spelled directory
    /// at one of its ancestors.
    EmptyFileInvalid,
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
        fs::copy(&from, &to).map_err(|source| MaterializeError::Io { path: to, source })?;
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
}
