//! The upstream pass: rebuild the package a recipe describes from the
//! pinned upstream archive `cargo registry-verify` downloaded
//! (`docs/remote-registry.md`, "The verifier's checks").
//!
//! The consistency pass already proved the stored metadata is what
//! the archived manifest derives, so the archive is a recipe and its
//! manifest's `[package.upstream]` is the declaration.  This pass does
//! with the recipe what a user's Cabin does ([`cabin_artifact::recipe`]):
//! extract it, refuse an entry that is not the recipe's own, and
//! rebuild the source tree from the upstream archive.  A recipe that
//! passes is one a user's Cabin rebuilds, by the same code.
//!
//! The upstream archive is publisher-pinned but untrusted; the
//! error-channel split mirrors the crate doctrine.  Deterministic
//! defects - a digest mismatch, a hostile or malformed archive, a
//! missing copy source, a patch that does not apply, a build script
//! the recipe does not hold, a declared source the tree lacks - are
//! verdicts.  Filesystem failures are [`VerifyError`]s: the version
//! stays pending.  This pass extracts to disk, the recipe included -
//! the rebuild needs the exact extraction and collection semantics
//! clients use, the scan has already accepted the recipe, and the
//! hardened extractor bounds every dimension of the upstream archive.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use cabin_artifact::recipe::{Recipe, RecipeError};
use cabin_artifact::{
    ArtifactError, MaterializeDefect, MaterializeError, SafeExtractOptions, safe_extract_zip,
};
use cabin_core::UpstreamProvenance;
use cabin_package::PackageError;

use crate::scan::Contents;
use crate::{Reason, VerifyError};

/// Rebuild the recipe in `archive`, whose entries are `files`, from
/// the pinned upstream archive at `upstream_archive`.  `Ok(Some(reason))`
/// is a rejection; `Ok(None)` means the recipe holds only its own
/// files and its source tree rebuilds.
///
/// # Errors
///
/// [`VerifyError::Io`] for filesystem failures (reading the
/// downloaded archive, the scratch directory); the caller must leave
/// the version pending.
pub(crate) fn check(
    upstream_archive: &Path,
    declared: &UpstreamProvenance,
    archive: &[u8],
    files: &Contents,
) -> Result<Option<Reason>, VerifyError> {
    // Checksum before any scratch work, though the shared pipeline
    // verifies it again: a mismatching archive must classify as the
    // publisher-determined defect even when the scratch directory is
    // unusable, or that corner would flip from a terminal rejection
    // to an Io retry loop that leaves the version pending forever.
    let file = fs::File::open(upstream_archive).map_err(|source| VerifyError::Io {
        path: upstream_archive.to_path_buf(),
        source,
    })?;
    let actual = cabin_core::hash::hash_reader(file).map_err(|source| VerifyError::Io {
        path: upstream_archive.to_path_buf(),
        source,
    })?;
    if actual != declared.checksum().hex() {
        return Ok(Some(Reason::UpstreamChecksumMismatch));
    }

    let scratch = scratch_dir(upstream_archive);
    fresh_scratch(&scratch)?;
    let outcome = rebuild(upstream_archive, archive, files, &scratch);
    // Best-effort cleanup; the verdict (or error) already stands.
    let _ = fs::remove_dir_all(&scratch);
    outcome
}

fn rebuild(
    upstream_archive: &Path,
    archive: &[u8],
    files: &Contents,
    scratch: &Path,
) -> Result<Option<Reason>, VerifyError> {
    let zip = scratch.join("recipe.zip");
    let dir = scratch.join("recipe");
    fs::write(&zip, archive)
        .and_then(|()| fs::create_dir(&dir))
        .map_err(|source| VerifyError::Io {
            path: scratch.to_path_buf(),
            source,
        })?;
    let options = SafeExtractOptions {
        skip_case_collisions: true,
        ..SafeExtractOptions::default()
    };
    match safe_extract_zip(&zip, &dir, options) {
        Ok(()) => {}
        // The scan accepted these bytes, so nothing but the
        // filesystem should fail here; a decode failure is the
        // archive's all the same (`materialize_upstream` splits its
        // extraction errors the same way).
        Err(ArtifactError::Io { path, source })
            if !matches!(
                source.kind(),
                io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::InvalidData
                    | io::ErrorKind::InvalidInput
                    | io::ErrorKind::InvalidFilename
            ) =>
        {
            return Err(VerifyError::Io { path, source });
        }
        Err(_) => return Ok(Some(Reason::ArchiveInvalid)),
    }
    let rebuilt = Recipe::load(&dir).and_then(|recipe| {
        let names: Vec<String> = files.iter().cloned().collect();
        match recipe.foreign(&names) {
            Some(file) => Err(RecipeError::ForeignFile(file.to_owned())),
            None => recipe.rebuild(upstream_archive, &scratch.join("tree")),
        }
    });
    match rebuilt {
        Ok(()) => Ok(None),
        Err(err) => recipe_reason(err).map(Some),
    }
}

/// The rejection a recipe that does not rebuild earns, or the
/// filesystem failure that leaves its version pending.
fn recipe_reason(err: RecipeError) -> Result<Reason, VerifyError> {
    Ok(match err {
        RecipeError::Materialize(MaterializeError::Defect(defect)) => defect_reason(&defect),
        RecipeError::UpstreamBuildScript(_) => Reason::UpstreamBuildScript,
        RecipeError::ForeignFile(_) => Reason::UpstreamTreeMismatch("extra file"),
        RecipeError::Package(PackageError::SourceMissing { .. }) => Reason::MissingSource,
        RecipeError::Package(PackageError::IncludeMatchedNothing(_)) => {
            Reason::UpstreamTreeMismatch("missing file")
        }
        RecipeError::Materialize(MaterializeError::Io { path, source })
        | RecipeError::Package(PackageError::Io { path, source })
        | RecipeError::Io { path, source } => return Err(VerifyError::Io { path, source }),
        // The walk reads a tree this process just wrote, so every
        // other refusal (a non-UTF-8 name, a case conflict) is the
        // upstream archive's.
        RecipeError::Package(_) => Reason::UpstreamArchiveInvalid(Some("file set")),
        RecipeError::TooManyDirectories => Reason::UpstreamArchiveInvalid(None),
        // The consistency pass parsed this manifest from the same
        // bytes.
        RecipeError::Manifest { source, .. } => match *source {
            cabin_manifest::ManifestError::Io { path, source } => {
                return Err(VerifyError::Io { path, source });
            }
            _ => Reason::ManifestInvalid,
        },
        RecipeError::NoUpstream { .. } => Reason::ManifestInvalid,
    })
}

/// Scratch directory the upstream archive extracts into: a sibling
/// of the downloaded file, so the cleanup of `cargo registry-verify`'s
/// per-version work directory removes it even if this process dies
/// mid-pass.
fn scratch_dir(upstream_archive: &Path) -> PathBuf {
    let mut name = upstream_archive
        .file_name()
        .unwrap_or_default()
        .to_os_string();
    name.push(".tree");
    upstream_archive.with_file_name(name)
}

fn fresh_scratch(tree: &Path) -> Result<(), VerifyError> {
    let io = |source| VerifyError::Io {
        path: tree.to_path_buf(),
        source,
    };
    match fs::remove_dir_all(tree) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(io(err)),
        _ => {}
    }
    fs::create_dir_all(tree).map_err(io)
}

/// Map a deterministic materialization defect to its rejection
/// reason.  The detail strings ride through verbatim: the shared
/// pipeline's vocabulary is this verifier's stable reason vocabulary.
fn defect_reason(defect: &MaterializeDefect) -> Reason {
    match *defect {
        MaterializeDefect::ChecksumMismatch => Reason::UpstreamChecksumMismatch,
        MaterializeDefect::ArchiveInvalid(detail) => Reason::UpstreamArchiveInvalid(detail),
        MaterializeDefect::CopyInvalid(detail) | MaterializeDefect::FillInvalid { detail, .. } => {
            Reason::UpstreamCopyInvalid(detail)
        }
        MaterializeDefect::EmptyFileInvalid => Reason::UpstreamEmptyFileInvalid,
        MaterializeDefect::PatchInvalid(detail) => Reason::UpstreamPatchInvalid(detail),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The scratch here is a directory whose read-only subdirectory
    /// makes `remove_dir_all` fail, so any pre-checksum scratch work
    /// would surface as `Io` and fail this test.
    #[cfg(unix)]
    #[test]
    fn a_checksum_mismatch_outranks_an_unusable_scratch() {
        use std::assert_matches;
        use std::os::unix::fs::PermissionsExt as _;

        let dir = assert_fs::TempDir::new().unwrap();
        let archive = dir.path().join("upstream.tar.gz");
        std::fs::write(&archive, b"not the pinned bytes").unwrap();
        let scratch = scratch_dir(&archive);
        let locked = scratch.join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("f"), b"x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();

        let declared = UpstreamProvenance::new(
            "https://upstream.invalid/lib-1.0.tar.gz",
            "sha256:9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23",
            "tar.gz",
            None,
            Vec::new(),
            Vec::new(),
        )
        .unwrap();
        let outcome = check(&archive, &declared, &[], &Contents::new());
        // Restore before asserting so the TempDir can drop either way.
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_matches!(outcome, Ok(Some(Reason::UpstreamChecksumMismatch)));
    }

    /// Pin the `MaterializeDefect` → `Reason` mapping: every detail
    /// string the shared pipeline emits surfaces verbatim as the
    /// documented stable reason.  The pipeline's own tests prove
    /// each defect fires; the integration suite proves them
    /// end-to-end through real archives.
    #[test]
    fn materialize_defects_map_to_stable_reasons() {
        assert_eq!(
            defect_reason(&MaterializeDefect::ChecksumMismatch),
            Reason::UpstreamChecksumMismatch
        );
        assert_eq!(
            defect_reason(&MaterializeDefect::ArchiveInvalid(Some("strip prefix"))),
            Reason::UpstreamArchiveInvalid(Some("strip prefix"))
        );
        assert_eq!(
            defect_reason(&MaterializeDefect::CopyInvalid("missing source")),
            Reason::UpstreamCopyInvalid("missing source")
        );
        assert_eq!(
            defect_reason(&MaterializeDefect::EmptyFileInvalid).to_string(),
            "upstream_empty_file_invalid"
        );
        assert_eq!(
            defect_reason(&MaterializeDefect::FillInvalid {
                detail: "unused key",
                name: "HAVE_X".to_owned()
            }),
            Reason::UpstreamCopyInvalid("unused key")
        );
        for detail in [
            "missing file",
            "too large",
            "malformed",
            "binary",
            "unsafe path",
            "missing target",
            "target conflict",
            "context mismatch",
            "target too large",
            "work budget exceeded",
            "too many file entries",
            "shadows tree",
        ] {
            assert_eq!(
                defect_reason(&MaterializeDefect::PatchInvalid(detail)),
                Reason::UpstreamPatchInvalid(detail)
            );
        }
    }
}
