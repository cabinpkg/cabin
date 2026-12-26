//! Source-archive packaging and single-package scaffolding for Cabin.
//!
//! Two related responsibilities live behind this crate:
//!
//! - `cabin package` (and the `cabin publish` dry-run flow):
//!   a single-package manifest is validated, the source tree is
//!   enumerated under the fixed exclusions and the manifest's optional
//!   `include` list, and a deterministic `.zip` plus a canonical
//!   per-version metadata document are written to an output directory.
//!   A package that declares `[package.upstream]` is archived as a
//!   recipe instead: its manifest, its declared patches and its root
//!   build script, and none of its source tree.
//! - `cabin init` and `cabin new` share the [`scaffold`] entry point to
//!   generate identical manifests and sources for a C or C++ binary or
//!   library.
//!
//! Crate boundaries:
//! - this crate must not mutate any registry, run the resolver,
//!   fetch artifacts, or invoke C/C++ compilers;
//! - it must not implement networking, server-side functionality, or
//!   publishing - `cabin-publish` orchestrates the dry-run and
//!   registry-publish flows on top of this crate;
//! - the archive format is a strict `zip` profile, regular files only
//!   (directories implied), deterministic byte-for-byte for the same
//!   logical input.

pub mod archive;
pub mod error;
pub mod metadata;
pub mod scaffold;
pub mod validate;

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use cabin_core::PackageName;
use cabin_fs::write_atomic;

pub use error::PackageError;
pub use metadata::{PackageMetadata, SourceMetadata};

/// Inputs to [`package_with_project`].
#[derive(Debug, Clone, Copy)]
pub struct PackageRequest<'a> {
    /// Path to the package's `cabin.toml`.  Must point at a single
    /// package; pure-workspace roots are rejected.
    pub manifest_path: &'a Path,
    /// Directory where the archive (`<name>-<version>.zip`) and the
    /// metadata document (`<name>-<version>.json`) are written.
    pub output_dir: &'a Path,
}

/// What [`package_with_project`] produced.
#[derive(Debug, Clone)]
pub struct PackagedArtifact {
    pub name: PackageName,
    pub version: semver::Version,
    pub archive_path: PathBuf,
    pub metadata_path: PathBuf,
    /// Digest of the archive bytes.
    pub checksum: cabin_core::Checksum,
}

/// In-memory representation of a packaged source tree.
/// [`stage_with_project`] produces this;
/// [`package_with_project`] writes it to disk and
/// `cabin-publish` hands it to `cabin-registry-file` on the
/// registry-publish path.
///
/// The pieces (`archive_bytes`, `checksum`, `metadata`) are
/// byte-deterministic for the same logical input - see
/// [`archive::build_zip`].
#[derive(Debug, Clone)]
pub struct StagedPackage {
    pub name: PackageName,
    pub version: semver::Version,
    /// Bytes of the deterministic `.zip` source archive.
    pub archive_bytes: Vec<u8>,
    /// Digest of `archive_bytes`.
    pub checksum: cabin_core::Checksum,
    /// Canonical per-version metadata document, ready to serialize.
    pub metadata: PackageMetadata,
    /// The resolved `Package` this staging produced its archive and
    /// metadata from (precedence, inheritance, and workspace-marker
    /// resolution already applied).  Carried so publish-time consumers,
    /// namely the standard-compatibility lints of `cabin-publish`, can
    /// read the resolved D6 manifest attributes without re-loading the
    /// manifest.
    pub package: cabin_core::Package,
}

/// Validate the package, walk the source tree under the fixed
/// exclusions and the manifest's `include` list, build the
/// deterministic `.zip`, hash it, and generate canonical per-version
/// metadata - all in memory.  No files are written.
///
/// `cabin-publish` calls this when handing a package to a downstream
/// writer (e.g. `cabin-registry-file`); [`package_with_project`] is
/// the `cabin-package`-level convenience that combines this with a
/// disk write into `output_dir`.
///
/// A package that declares `[package.upstream]` is staged as a recipe
/// ([`archive::collect_recipe_files`]): its sources are in the
/// upstream archive, so what each target declares is checked where the
/// tree is rebuilt, not here.
///
/// The `project_override` argument lets the CLI hand in a
/// pre-resolved `Package` from inside a workspace so member
/// manifests with `dep = { workspace = true }` can be resolved
/// against `[workspace.dependencies]` *before* their package
/// metadata is generated.  Standalone callers pass `None`; a
/// `{ workspace = true }` marker then fails validation instead of
/// emitting incomplete metadata.
///
/// `output_dir`, when set, names the directory the caller will
/// later write the staged archive into.  The staging walker omits
/// it from the archive so a previous run's artifacts living in an
/// in-tree output directory cannot leak back in.  Passing `None`
/// disables the exclusion (used by `cabin-publish`'s registry path,
/// which writes the archive into the registry, not the source tree).
///
/// `workspace_dependencies` carries the workspace root's
/// `[workspace.dependencies]` so dependency
/// `{ workspace = true }` markers in the on-disk manifest can be
/// rewritten to the author's original requirement spelling.
/// Standalone callers pass the empty default.
///
/// # Errors
/// Returns [`PackageError::OutputDirIsPackageRoot`] when `output_dir`
/// resolves to the package root, and propagates every
/// [`PackageError`] from validation
/// ([`validate::load_and_validate_with_project`]), source-tree
/// enumeration ([`archive::collect_package_files`],
/// [`archive::ensure_manifest_included`],
/// [`archive::ensure_include_matched`]), and archive construction
/// ([`archive::build_zip`]), and returns
/// [`PackageError::SourceMissing`] for a target source a source
/// archive would not contain or [`PackageError::MissingDisplayFile`]
/// for an absent README or license file. When the on-disk manifest carries
/// `{ workspace = true }` markers - `[package]` fields or dependency
/// entries - rewriting them into the resolved literals yields
/// [`PackageError::Io`] if the manifest cannot be re-read,
/// [`PackageError::ManifestNormalization`] if the rewrite fails
/// (including a dependency marker with no matching entry in
/// `workspace_dependencies`), and
/// [`PackageError::ManifestNormalizationIncomplete`] if the rewrite
/// finds nothing to substitute.
#[tracing::instrument(name = "stage_package", level = "info", skip_all)]
pub fn stage_with_project(
    manifest_path: &Path,
    project_override: Option<cabin_core::Package>,
    output_dir: Option<&Path>,
    workspace_dependencies: &cabin_core::WorkspaceDependencies,
) -> Result<StagedPackage, PackageError> {
    let validated = validate::load_and_validate_with_project(manifest_path, project_override)?;
    let staging_exclude = match output_dir {
        Some(dir) => {
            let normalized = resolve_for_walker_comparison(dir);
            if normalized == validated.package_root {
                return Err(PackageError::OutputDirIsPackageRoot { path: normalized });
            }
            Some(normalized)
        }
        None => None,
    };
    let files = match &validated.package.upstream {
        Some(upstream) => {
            // The tree rebuilt from the recipe is cut to `include`,
            // which then has to keep the patches.
            let include = &validated.package.include;
            let listed = archive::IncludeSet::new(include);
            if let Some(patch) = upstream.patches().iter().find(|patch| {
                !include.is_empty() && !archive::included(patch.as_str(), false, &listed)
            }) {
                return Err(PackageError::UpstreamPatchMissing {
                    path: patch.as_str().to_owned(),
                });
            }
            let files = archive::collect_recipe_files(&validated.package_root, upstream.patches())?;
            archive::ensure_manifest_included(&files)?;
            ensure_declared_patches_included(&validated.package, &files)?;
            files
        }
        None => package_files(
            &validated.package,
            &validated.package_root,
            staging_exclude.as_deref(),
        )?,
    };

    validated
        .package
        .display
        .check_files(|path| files.iter().any(|file| &file.rel_path == path))
        .map_err(|(field, path)| PackageError::MissingDisplayFile {
            field,
            path: path.clone(),
        })?;
    let manifest_substitute = resolve_manifest_substitute(&validated, workspace_dependencies)?;

    let archive_bytes = archive::build_zip(&files, manifest_substitute.as_deref())?;
    let checksum = cabin_core::Checksum::of_bytes(&archive_bytes);

    let build_script = archive::build_script(files.iter().map(|file| file.rel_path.as_str()))?;
    let metadata = metadata::canonical_metadata(&validated.package, &checksum, build_script);

    Ok(StagedPackage {
        name: validated.package.name.clone(),
        version: validated.package.version.clone(),
        archive_bytes,
        checksum,
        metadata,
        package: validated.package,
    })
}

/// The files of `package`'s source tree, collected from the package
/// tree at `root` and held to what every source tree must contain: the
/// root manifest, a file for each `include` entry, each target's
/// declared sources and each declared patch.  This is the archive of a
/// package without `[package.upstream]`, and what a recipe's rebuilt
/// tree is cut down to.
///
/// # Errors
/// Every error of [`archive::collect_package_files`],
/// [`archive::ensure_manifest_included`] and
/// [`archive::ensure_include_matched`], [`PackageError::SourceMissing`]
/// for a declared source the walk did not collect, and
/// [`PackageError::UpstreamPatchMissing`] or
/// [`PackageError::UpstreamPatchTooLarge`] for a declared patch.
pub fn package_files(
    package: &cabin_core::Package,
    root: &Path,
    exclude_dir: Option<&Path>,
) -> Result<Vec<archive::PackageFile>, PackageError> {
    let files = archive::collect_package_files(root, exclude_dir, &package.include)?;
    archive::ensure_manifest_included(&files)?;
    archive::ensure_include_matched(&files, &package.include)?;
    ensure_declared_sources_included(package, &files)?;
    ensure_declared_patches_included(package, &files)?;
    Ok(files)
}

/// A target's declared source the walk did not collect - absent, or
/// under a directory packaging skips, such as `build/`, where it still
/// builds from the source tree - could only ever reach the registry's
/// verifier as a `missing_source` rejection, so it fails here instead.
fn ensure_declared_sources_included(
    package: &cabin_core::Package,
    files: &[archive::PackageFile],
) -> Result<(), PackageError> {
    let collected: HashSet<&str> = files.iter().map(|file| file.rel_path.as_str()).collect();
    for target in &package.targets {
        for source in target.declared_inputs() {
            let entry = archive::source_entry(source);
            if !entry
                .as_deref()
                .is_some_and(|entry| collected.contains(entry))
            {
                return Err(PackageError::SourceMissing {
                    target: target.name.to_string(),
                    path: source.to_string(),
                });
            }
        }
    }
    Ok(())
}

/// A `[package.upstream]` `patches` entry names a file inside the
/// package tree, so unlike copy paths (which reference the upstream
/// archive and are unknowable locally) its presence is checkable at
/// staging time.  A declared patch the walk did not collect could
/// only ever reach the registry's verifier as a rejection, so it
/// fails here instead.  The parse layer proved the path safe; this
/// only checks membership.
fn ensure_declared_patches_included(
    package: &cabin_core::Package,
    files: &[archive::PackageFile],
) -> Result<(), PackageError> {
    let Some(upstream) = &package.upstream else {
        return Ok(());
    };
    for patch in upstream.patches() {
        let Some(file) = files.iter().find(|file| file.rel_path == patch.as_str()) else {
            return Err(PackageError::UpstreamPatchMissing {
                path: patch.as_str().to_owned(),
            });
        };
        // The verifier applies the same cap; checking it here fails
        // an oversized patch before it is published.
        let size = std::fs::metadata(&file.abs_path)
            .map_err(|source| PackageError::Io {
                path: file.abs_path.clone(),
                source,
            })?
            .len();
        if size > cabin_core::MAX_PATCH_BYTES as u64 {
            return Err(PackageError::UpstreamPatchTooLarge {
                path: patch.as_str().to_owned(),
                size,
                limit: cabin_core::MAX_PATCH_BYTES,
            });
        }
    }
    Ok(())
}

/// Normalize `{ workspace = true }` markers - `[package]` fields and
/// dependency entries - into the resolved literals so the archived
/// manifest is self-contained (the registry build honors the
/// extracted manifest).  Returns `None` when the manifest carries no
/// workspace markers and thus needs no substitution.
fn resolve_manifest_substitute(
    validated: &validate::ValidatedPackage,
    reqs: &cabin_core::WorkspaceDependencies,
) -> Result<Option<Vec<u8>>, PackageError> {
    if !validated.manifest_has_workspace_markers {
        return Ok(None);
    }
    let text =
        std::fs::read_to_string(&validated.manifest_path).map_err(|source| PackageError::Io {
            path: validated.manifest_path.clone(),
            source,
        })?;
    let rewritten =
        cabin_manifest::edit::normalize_workspace_markers(&text, &validated.package, reqs)
            .map_err(|source| PackageError::ManifestNormalization {
                path: validated.manifest_path.clone(),
                source: Box::new(source),
            })?;
    // Validation has already proven the effective package
    // marker-free, so a rewrite that found nothing means the
    // substituter missed a marker spelling the parser accepted;
    // fail loudly rather than archive a live marker.
    let Some(rewritten) = rewritten else {
        return Err(PackageError::ManifestNormalizationIncomplete {
            path: validated.manifest_path.clone(),
        });
    };
    // The rewrite can lengthen the manifest the registry will parse.
    cabin_manifest::check_manifest_size(rewritten.len()).map_err(|source| {
        PackageError::Manifest {
            path: validated.manifest_path.clone(),
            source: Box::new(source),
        }
    })?;
    Ok(Some(rewritten.into_bytes()))
}

/// Produce a `PathBuf` that compares equal to anything the staging
/// walker emits under the canonicalized package root.
///
/// The walker descends from a canonicalized `package_root` and
/// produces entries via `Path::join`, so a comparable path needs
/// the same canonical form. `output_dir` may not exist yet (it is
/// created by `package_with_project` after staging completes), so
/// `Path::canonicalize` would fail outright.  Walk up to the
/// closest existing ancestor, canonicalize that, then reattach the
/// unresolved tail - the walker can never enter that tail anyway,
/// so leaving it lexical is fine.
fn resolve_for_walker_comparison(path: &Path) -> PathBuf {
    let normalized = lexically_normalize(path);
    if let Ok(canonical) = normalized.canonicalize() {
        return canonical;
    }
    let mut head = normalized.clone();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !head.exists() {
        match (head.parent(), head.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_os_string());
                head = parent.to_path_buf();
            }
            _ => return normalized,
        }
    }
    let mut out = head.canonicalize().unwrap_or(head);
    for piece in tail.into_iter().rev() {
        out.push(piece);
    }
    out
}

/// Collapse `.` and `..` components from `path` without touching
/// the filesystem.  The CLI absolutises `--output-dir` against the
/// process cwd, which can leave `.` segments or `..` traversals
/// that would otherwise compare unequal to the walker's emitted
/// paths.
fn lexically_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Prefix(_) | std::path::Component::RootDir => {
                out.push(component.as_os_str());
            }
            std::path::Component::Normal(name) => out.push(name),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
        }
    }
    out
}

/// Validate the package, build a deterministic source archive, hash
/// it, and write the archive plus its canonical metadata into
/// `request.output_dir`.
///
/// The archive is byte-deterministic for the same logical input; the
/// zip normalization is described on [`archive::build_zip`].
///
/// Rules around overwriting existing files in `output_dir`:
/// - if the archive at the target path is byte-identical, the run
///   succeeds without rewriting it;
/// - the same goes for the metadata file;
/// - if either file already exists with different bytes,
///   [`PackageError::OutputAlreadyExists`] is returned.
///
/// `project_override` lets the CLI hand in a pre-resolved `Package`
/// when packaging a workspace member so any `{ workspace = true }`
/// deps the member declared are resolved against
/// `[workspace.dependencies]` before metadata is written.
/// `workspace_dependencies` carries the workspace root's shared
/// entries for the archived-manifest rewrite - see
/// [`stage_with_project`].  Standalone callers pass the empty
/// default.
///
/// # Errors
/// Propagates every [`PackageError`] from [`stage_with_project`]
/// (including [`PackageError::ManifestNormalization`] when a
/// dependency marker has no matching entry in
/// `workspace_dependencies`) and metadata rendering
/// ([`metadata::render_canonical_json`], which yields
/// [`PackageError::Metadata`]).  Returns [`PackageError::Io`]
/// when `output_dir` cannot be created or written, and
/// [`PackageError::OutputAlreadyExists`] when the target archive or
/// metadata file already exists with different bytes.
pub fn package_with_project(
    request: PackageRequest<'_>,
    project_override: Option<cabin_core::Package>,
    workspace_dependencies: &cabin_core::WorkspaceDependencies,
) -> Result<PackagedArtifact, PackageError> {
    let staged = stage_with_project(
        request.manifest_path,
        project_override,
        Some(request.output_dir),
        workspace_dependencies,
    )?;
    write_staged(&staged, request.output_dir)
}

/// Write an already-staged package's archive and canonical metadata
/// document into `output_dir`, returning the resulting artifact paths.
///
/// Split out of [`package_with_project`] so `cabin-publish` can run its
/// publish-time lints against the staged package *before* committing
/// any bytes to disk, then reuse the identical write.  The write is
/// idempotent: an existing file with the same bytes is left untouched.
///
/// # Errors
/// Returns [`PackageError::Metadata`] when the canonical metadata
/// cannot be rendered, and [`PackageError::Io`] /
/// [`PackageError::OutputAlreadyExists`] when `output_dir` cannot be
/// created or a target file already exists with different bytes.
#[tracing::instrument(level = "debug", skip_all)]
pub fn write_staged(
    staged: &StagedPackage,
    output_dir: &Path,
) -> Result<PackagedArtifact, PackageError> {
    let archive_path = output_dir.join(archive_filename(&staged.name, &staged.version));
    let metadata_path = output_dir.join(metadata_filename(&staged.name, &staged.version));

    let metadata_bytes = metadata::render_canonical_json(&staged.metadata)?;

    std::fs::create_dir_all(output_dir).map_err(|source| PackageError::Io {
        path: output_dir.to_path_buf(),
        source,
    })?;

    write_idempotent(&archive_path, &staged.archive_bytes)?;
    write_idempotent(&metadata_path, metadata_bytes.as_bytes())?;

    Ok(PackagedArtifact {
        name: staged.name.clone(),
        version: staged.version.clone(),
        archive_path,
        metadata_path,
        checksum: staged.checksum.clone(),
    })
}

/// Conventional `<stem>-<version>.zip` archive filename, where a
/// scoped name flattens to `<scope>-<name>` so the file stays
/// self-identifying outside any registry directory tree.  Distinct
/// packages can flatten to the same stem (`a-b/c`, `a/b-c`, and bare
/// `a-b-c`), so an output directory holds the staging products of
/// one package only; `write_idempotent` fails closed on a byte
/// mismatch rather than clobbering another package's files.
pub(crate) fn archive_filename(name: &PackageName, version: &semver::Version) -> String {
    format!("{}-{version}.zip", name.artifact_stem())
}

/// Conventional `<stem>-<version>.json` metadata filename; see
/// [`archive_filename`] for the stem rule.
pub(crate) fn metadata_filename(name: &PackageName, version: &semver::Version) -> String {
    format!("{}-{version}.json", name.artifact_stem())
}

/// Write `body` to `path`, succeeding silently when the file already
/// holds the same bytes.  Mismatched existing content is reported as
/// [`PackageError::OutputAlreadyExists`] so a stale `dist/` is not
/// quietly clobbered.
///
/// The write is atomic, so an interrupted run leaves no partial file
/// that the next run would reject as mismatched output.
fn write_idempotent(path: &Path, body: &[u8]) -> Result<(), PackageError> {
    if path.exists() {
        let existing = std::fs::read(path).map_err(|source| PackageError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if existing == body {
            return Ok(());
        }
        return Err(PackageError::OutputAlreadyExists {
            path: path.to_path_buf(),
        });
    }
    write_atomic(path, body).map_err(|source| PackageError::Io {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use std::assert_matches;

    const VALID_MANIFEST: &str = r#"[package]
name = "demo"
version = "0.1.0"
cxx-standard = "c++17"

[target.demo]
type = "library"
sources = ["src/lib.cc"]
"#;

    fn write_package(dir: &TempDir) {
        dir.child("cabin.toml").write_str(VALID_MANIFEST).unwrap();
        dir.child("src/lib.cc")
            .write_str("int demo() { return 0; }\n")
            .unwrap();
    }

    fn archived_manifest_text(staged: &StagedPackage) -> String {
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(&staged.archive_bytes)).unwrap();
        let mut manifest_text = String::new();
        if let Ok(mut entry) = zip.by_name("cabin.toml") {
            use std::io::Read;
            entry.read_to_string(&mut manifest_text).unwrap();
        }
        manifest_text
    }

    /// Dep-marker fixture: a manifest whose `fmt` dependency carries
    /// a `{ workspace = true }` marker.
    fn write_dep_marker_package(dir: &TempDir) {
        dir.child("cabin.toml")
            .write_str(
                r#"[package]
name = "demo"
version = "0.1.0"
cxx-standard = "c++17"

[target.demo]
type = "executable"
sources = ["src/main.cc"]

[dependencies]
fmt = { workspace = true, features = ["color"] }
"#,
            )
            .unwrap();
        dir.child("src/main.cc")
            .write_str("int main() { return 0; }\n")
            .unwrap();
    }

    /// The loader-shaped override for [`write_dep_marker_package`]:
    /// the marker resolved to a Version source.
    fn dep_marker_override(dir: &TempDir) -> cabin_core::Package {
        let parsed = cabin_manifest::load_manifest(dir.path().join("cabin.toml")).unwrap();
        let mut package = parsed.package.unwrap();
        package.dependencies[0].source =
            cabin_core::DependencySource::Version(semver::VersionReq::parse(">=10, <11").unwrap());
        package
    }

    /// A manifest declaring upstream patch files, with the archive
    /// tree carrying (or missing) the declared file.
    fn write_patched_upstream_package(dir: &TempDir, with_patch_file: bool) {
        let manifest = format!(
            r#"{VALID_MANIFEST}
[package.upstream]
url = "https://upstream.invalid/demo-0.1.0.tar.gz"
checksum = "sha256:9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23"
format = "tar.gz"
patches = ["patches/0001-fix.patch"]
"#
        );
        dir.child("cabin.toml").write_str(&manifest).unwrap();
        dir.child("src/lib.cc")
            .write_str("int demo() { return 0; }\n")
            .unwrap();
        if with_patch_file {
            dir.child("patches/0001-fix.patch")
                .write_str(
                    r"--- a/src/lib.cc
+++ b/src/lib.cc
@@ -1,1 +1,1 @@
-x
+y
",
                )
                .unwrap();
        }
    }

    #[test]
    fn package_display_references_must_name_selected_files() {
        let dir = TempDir::new().unwrap();
        for (path, text) in [
            ("src/lib.c", "int demo(void) { return 0; }\n"),
            ("LICENSES/vendor.txt", "Vendor terms\n"),
            ("README", "Demo\n"),
            ("excluded", "Unselected\n"),
        ] {
            dir.child(path).write_str(text).unwrap();
        }
        let stage = |readme: &str, license: &str| {
            dir.child("cabin.toml")
                .write_str(&format!(
                    r#"[package]
name = "demo"
version = "0.1.0"
c-standard = "c17"
license-file = "{license}"
readme = "{readme}"
keywords = []
include = ["src", "README", "LICENSES"]

[target.demo]
type = "library"
sources = ["src/lib.c"]
"#
                ))
                .unwrap();
            stage_with_project(
                &dir.path().join("cabin.toml"),
                None,
                None,
                &cabin_core::WorkspaceDependencies::new(),
            )
        };
        let vendor = "LICENSES/vendor.txt";
        let staged = stage("README", vendor).unwrap();
        let metadata = serde_json::to_value(&staged.metadata).unwrap();
        assert!(metadata.get("keywords").is_none());
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(staged.archive_bytes)).unwrap();
        assert_eq!(
            std::io::read_to_string(zip.by_name(vendor).unwrap()).unwrap(),
            "Vendor terms\n"
        );
        assert!(zip.by_name("excluded").is_err());
        for path in ["excluded", "absent", "LICENSES", "LICENSES/Vendor.txt"] {
            assert_matches!(
                stage("README", path),
                Err(PackageError::MissingDisplayFile {
                    field: "license-file",
                    ..
                })
            );
            assert_matches!(
                stage(path, vendor),
                Err(PackageError::MissingDisplayFile {
                    field: "readme",
                    ..
                })
            );
        }
    }

    #[test]
    fn staging_requires_declared_sources_in_the_archive() {
        // `build/` exists on disk, so its source builds locally, but the
        // walk skips it; a `./` spelling names the archived file.
        for (standard, ext) in [
            ("c-standard = \"c17\"", "c"),
            ("cxx-standard = \"c++17\"", "cc"),
        ] {
            let dir = TempDir::new().unwrap();
            for source in [format!("build/gen.{ext}"), format!("src/lib.{ext}")] {
                dir.child(source)
                    .write_str("int demo(void) { return 0; }\n")
                    .unwrap();
            }
            let stage = |source: &str| {
                dir.child("cabin.toml")
                    .write_str(&format!(
                        r#"[package]
name = "demo"
version = "0.1.0"
{standard}

[target.demo]
type = "library"
sources = ["{source}"]
"#
                    ))
                    .unwrap();
                stage_with_project(
                    &dir.path().join("cabin.toml"),
                    None,
                    None,
                    &cabin_core::WorkspaceDependencies::new(),
                )
            };
            stage(&format!("./src/lib.{ext}")).expect("an archived source stages");
            match stage(&format!("build/gen.{ext}")) {
                Err(PackageError::SourceMissing { target, path }) => {
                    assert_eq!(target, "demo");
                    assert_eq!(path, format!("build/gen.{ext}"));
                }
                other => panic!("expected SourceMissing, got {other:?}"),
            }
        }
    }

    /// Generated and system headers come from outside the archive.
    #[test]
    fn staging_requires_precompiled_and_imported_headers() {
        let dir = TempDir::new().unwrap();
        dir.child("src/lib.c")
            .write_str("int demo(void) { return 0; }\n")
            .unwrap();
        dir.child("src/unit.cc")
            .write_str("import \"pch.h\";\n")
            .unwrap();
        for header in ["src/pch.h", "build/pch.h"] {
            dir.child(header).write_str("#pragma once\n").unwrap();
        }
        let stage = |header: &str, unit: &str| {
            dir.child("cabin.toml")
                .write_str(&format!(
                    r#"[package]
name = "demo"
version = "0.1.0"
c-standard = "c17"
cxx-standard = "c++20"

[target.demo]
type = "library"
sources = ["src/lib.c", "src/unit.cc"]
c-pch = "{header}"

[target.demo.header-units]
"src/unit.cc" = ["{unit}", "@out/generated.h", "@system/vector"]
"#
                ))
                .unwrap();
            stage_with_project(
                &dir.path().join("cabin.toml"),
                None,
                None,
                &cabin_core::WorkspaceDependencies::new(),
            )
        };
        stage("src/pch.h", "src/pch.h").expect("an archived header stages");
        for missing in [
            stage("build/pch.h", "src/pch.h"),
            stage("src/pch.h", "build/pch.h"),
        ] {
            match missing {
                Err(PackageError::SourceMissing { target, path }) => {
                    assert_eq!(target, "demo");
                    assert_eq!(path, "build/pch.h");
                }
                other => panic!("expected SourceMissing, got {other:?}"),
            }
        }
    }

    /// A source only another platform compiles must still ship: the
    /// archive is staged once and built on every host.
    #[test]
    fn staging_requires_every_platform_conditional_source() {
        let dir = TempDir::new().unwrap();
        dir.child("src/lib.c")
            .write_str("int demo(void) { return 0; }\n")
            .unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[package]
name = "demo"
version = "0.1.0"
c-standard = "c17"

[target.demo]
type = "library"
sources = ["src/lib.c"]

[target.'cfg(os = "windows")'.sources]
demo = ["src/win32.c"]
"#,
            )
            .unwrap();
        match stage_with_project(
            &dir.path().join("cabin.toml"),
            None,
            None,
            &cabin_core::WorkspaceDependencies::new(),
        ) {
            Err(PackageError::SourceMissing { target, path }) => {
                assert_eq!(target, "demo");
                assert_eq!(path, "src/win32.c");
            }
            other => panic!("expected SourceMissing, got {other:?}"),
        }
    }

    /// A package that declares `[package.upstream]` is archived as its
    /// recipe.  The files beside it stay out, and one of them that a
    /// source archive refuses does not refuse the recipe.
    #[test]
    fn a_package_with_an_upstream_is_staged_as_its_recipe() {
        let dir = TempDir::new().unwrap();
        write_patched_upstream_package(&dir, true);
        dir.child("build.c")
            .write_str("int main(void) {}\n")
            .unwrap();
        dir.child("tests/main.c")
            .write_str("int main(void) {}\n")
            .unwrap();
        dir.child("patches/unused.patch").write_str("").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("src", dir.path().join("link")).unwrap();
        let staged = stage_with_project(
            &dir.path().join("cabin.toml"),
            None,
            None,
            &cabin_core::WorkspaceDependencies::new(),
        )
        .unwrap();
        let zip = zip::ZipArchive::new(std::io::Cursor::new(&staged.archive_bytes)).unwrap();
        let names: Vec<_> = zip.file_names().map(Result::unwrap).collect();
        assert_eq!(names, ["build.c", "cabin.toml", "patches/0001-fix.patch"]);
        assert_eq!(staged.metadata.source.kind, "recipe");
        assert_eq!(staged.metadata.build_script, Some("build.c"));
    }

    /// A recipe carries the bytes of the committed files themselves,
    /// never what a link points at.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_patch_refuses_the_recipe() {
        let dir = TempDir::new().unwrap();
        write_patched_upstream_package(&dir, false);
        dir.child("outside.patch").write_str("").unwrap();
        dir.child("patches").create_dir_all().unwrap();
        std::os::unix::fs::symlink(
            dir.path().join("outside.patch"),
            dir.path().join("patches/0001-fix.patch"),
        )
        .unwrap();
        let err = stage_with_project(
            &dir.path().join("cabin.toml"),
            None,
            None,
            &cabin_core::WorkspaceDependencies::new(),
        )
        .unwrap_err();
        assert_matches!(
            &err,
            PackageError::SymlinkNotSupported(path) if path == "patches/0001-fix.patch",
            "{err}"
        );
    }

    #[test]
    fn staging_requires_declared_upstream_patches_in_the_archive() {
        let dir = TempDir::new().unwrap();
        write_patched_upstream_package(&dir, true);
        let staged = stage_with_project(
            &dir.path().join("cabin.toml"),
            None,
            None,
            &cabin_core::WorkspaceDependencies::new(),
        )
        .unwrap();
        let upstream = staged.metadata.upstream.as_ref().expect("upstream carried");
        assert_eq!(
            upstream.patches(),
            [camino::Utf8PathBuf::from("patches/0001-fix.patch")]
        );

        let dir = TempDir::new().unwrap();
        write_patched_upstream_package(&dir, false);
        let err = stage_with_project(
            &dir.path().join("cabin.toml"),
            None,
            None,
            &cabin_core::WorkspaceDependencies::new(),
        )
        .expect_err("a declared patch missing from the tree must fail staging");
        match err {
            PackageError::UpstreamPatchMissing { path } => {
                assert_eq!(path, "patches/0001-fix.patch");
            }
            other => panic!("expected UpstreamPatchMissing, got {other:?}"),
        }
    }

    /// The tree rebuilt from a recipe is cut to `include`, so a patch
    /// it leaves out would be missing where the package is built.
    #[test]
    fn a_recipe_checks_both_patch_selection_and_shipped_files() {
        let dir = TempDir::new().unwrap();
        write_patched_upstream_package(&dir, true);
        let manifest = std::fs::read_to_string(dir.path().join("cabin.toml")).unwrap();
        let stage = |fields: &str| {
            dir.child("cabin.toml")
                .write_str(&manifest.replacen("[package]", &format!("[package]\n{fields}"), 1))
                .unwrap();
            stage_with_project(
                &dir.path().join("cabin.toml"),
                None,
                None,
                &cabin_core::WorkspaceDependencies::new(),
            )
        };
        assert!(stage(r#"include = ["src", "patches"]"#).is_ok());
        let err = stage(r#"include = ["src"]"#).unwrap_err();
        assert_matches!(
            &err,
            PackageError::UpstreamPatchMissing { path } if path == "patches/0001-fix.patch",
            "{err}"
        );
        dir.child("README").write_str("Overview").unwrap();
        assert_matches!(
            stage(
                r#"include = ["src", "patches", "README"]
readme = "README""#
            ),
            Err(PackageError::MissingDisplayFile {
                field: "readme",
                ..
            })
        );
    }

    #[test]
    fn staging_enforces_the_per_patch_byte_cap() {
        let dir = TempDir::new().unwrap();
        write_patched_upstream_package(&dir, true);
        dir.child("patches/0001-fix.patch")
            .write_str(&"x".repeat(cabin_core::MAX_PATCH_BYTES + 1))
            .unwrap();
        let err = stage_with_project(
            &dir.path().join("cabin.toml"),
            None,
            None,
            &cabin_core::WorkspaceDependencies::new(),
        )
        .expect_err("an over-cap patch must fail staging");
        match err {
            PackageError::UpstreamPatchTooLarge { path, limit, .. } => {
                assert_eq!(path, "patches/0001-fix.patch");
                assert_eq!(limit, cabin_core::MAX_PATCH_BYTES);
            }
            other => panic!("expected UpstreamPatchTooLarge, got {other:?}"),
        }
    }

    #[test]
    fn staged_filenames_flatten_the_scope() {
        let name = PackageName::new("fmtlib/fmt").unwrap();
        let version = semver::Version::parse("1.0.0").unwrap();
        assert_eq!(archive_filename(&name, &version), "fmtlib-fmt-1.0.0.zip");
        assert_eq!(metadata_filename(&name, &version), "fmtlib-fmt-1.0.0.json");
    }

    #[test]
    fn stage_with_project_rejects_output_dir_equal_to_package_root() {
        let dir = TempDir::new().unwrap();
        write_package(&dir);
        let err = stage_with_project(
            &dir.path().join("cabin.toml"),
            None,
            Some(dir.path()),
            &cabin_core::WorkspaceDependencies::new(),
        )
        .expect_err("output_dir == package_root must be rejected");
        match err {
            PackageError::OutputDirIsPackageRoot { .. } => {}
            other => panic!("expected OutputDirIsPackageRoot, got {other:?}"),
        }
    }

    #[test]
    fn stage_with_project_excludes_in_tree_output_dir_even_when_intermediate_missing() {
        let dir = TempDir::new().unwrap();
        write_package(&dir);
        dir.child("note.md").write_str("keep").unwrap();
        let output_dir = dir.child("missing-parent/output");
        assert!(!output_dir.path().exists());
        let staged = stage_with_project(
            &dir.path().join("cabin.toml"),
            None,
            Some(output_dir.path()),
            &cabin_core::WorkspaceDependencies::new(),
        )
        .unwrap();
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(staged.archive_bytes)).unwrap();
        let seen: Vec<String> = (0..zip.len())
            .map(|i| zip.by_index(i).unwrap().name().unwrap().into_owned())
            .collect();
        assert!(seen.contains(&"cabin.toml".to_owned()));
        assert!(seen.contains(&"src/lib.cc".to_owned()));
        assert!(
            !seen.iter().any(|p| p.starts_with("missing-parent")),
            "missing-parent leaked: {seen:?}"
        );
    }

    #[test]
    fn standalone_package_with_standard_marker_is_rejected() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[package]
name = "demo"
version = "0.1.0"
cxx-standard = { workspace = true }

[target.demo]
type = "executable"
sources = ["src/main.cc"]
"#,
            )
            .unwrap();
        dir.child("src/main.cc")
            .write_str("int main() { return 0; }\n")
            .unwrap();
        let err = stage_with_project(
            &dir.path().join("cabin.toml"),
            None,
            None,
            &cabin_core::WorkspaceDependencies::new(),
        )
        .unwrap_err();
        assert_matches!(
            err,
            PackageError::UnresolvedWorkspaceField {
                field: "cxx-standard"
            }
        );
    }

    #[test]
    fn staged_archive_manifest_is_normalized_when_markers_are_resolved() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[package]
name = "demo"
version = "0.1.0"
cxx-standard = { workspace = true }

[target.demo]
type = "executable"
sources = ["src/main.cc"]
"#,
            )
            .unwrap();
        dir.child("src/main.cc")
            .write_str("int main() { return 0; }\n")
            .unwrap();
        // Simulate what `cabin-workspace` hands the CLI: the same
        // package with the marker resolved to an inherited value.
        let parsed = cabin_manifest::load_manifest(dir.path().join("cabin.toml")).unwrap();
        let mut package = parsed.package.unwrap();
        package.language.cxx_standard = Some(cabin_core::StandardDeclaration::Inherited(
            cabin_core::CxxStandard::Cxx20,
        ));
        let staged = stage_with_project(
            &dir.path().join("cabin.toml"),
            Some(package),
            None,
            &cabin_core::WorkspaceDependencies::new(),
        )
        .unwrap();

        let manifest_text = archived_manifest_text(&staged);
        assert!(
            manifest_text.contains("cxx-standard = \"c++20\""),
            "got: {manifest_text}"
        );
        assert!(
            !manifest_text.contains("workspace = true"),
            "got: {manifest_text}"
        );
        assert_eq!(
            staged.metadata.language.cxx_standard,
            Some(cabin_core::StandardDeclaration::Inherited(
                cabin_core::CxxStandard::Cxx20
            ))
        );
    }

    #[test]
    fn stage_limits_the_normalized_manifest_size() {
        let dir = TempDir::new().unwrap();
        let mut text = String::from(
            r#"[package]
name = "demo"
version = "0.1.0"

[dependencies]
dep = { workspace = true }
# "#,
        );
        text.push_str(&"a".repeat(cabin_manifest::MAX_MANIFEST_BYTES - text.len()));
        dir.child("cabin.toml").write_str(&text).unwrap();
        let path = dir.path().join("cabin.toml");
        let mut package = cabin_manifest::load_manifest(&path)
            .unwrap()
            .package
            .unwrap();
        // A requirement spelled longer than the marker it replaces.
        let requirement = ">=1.0.0-alpha.1, <2.0.0";
        package.dependencies[0].source =
            cabin_core::DependencySource::Version(semver::VersionReq::parse(requirement).unwrap());
        let shared = cabin_manifest::parse_manifest_str(&format!(
            "[workspace]\nmembers = []\n[workspace.dependencies]\ndep = \"{requirement}\"\n"
        ))
        .unwrap()
        .workspace
        .unwrap()
        .dependencies;
        let err = stage_with_project(&path, Some(package), None, &shared).unwrap_err();
        assert_matches!(
            err,
            PackageError::Manifest { source, .. }
                if matches!(*source, cabin_manifest::ManifestError::TooLarge { .. })
        );

        dir.child("cabin.toml")
            .write_str(&format!("{text}a"))
            .unwrap();
        assert_matches!(
            cabin_manifest::load_manifest(&path),
            Err(cabin_manifest::ManifestError::Invalid { error, .. })
                if matches!(*error, cabin_manifest::ManifestError::TooLarge { .. })
        );
    }

    #[test]
    fn stage_fails_when_override_omits_a_marked_standard() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[package]
name = "demo"
version = "0.1.0"
c-standard = { workspace = true }
cxx-standard = "c++17"

[target.demo]
type = "executable"
sources = ["src/main.cc"]
"#,
            )
            .unwrap();
        dir.child("src/main.cc")
            .write_str("int main() { return 0; }\n")
            .unwrap();
        // The override passes validation (it carries no marker), but
        // resolves nothing for the marked on-disk field, so the
        // manifest rewrite cannot substitute a literal.
        let parsed = cabin_manifest::load_manifest(dir.path().join("cabin.toml")).unwrap();
        let mut package = parsed.package.unwrap();
        package.language.c_standard = None;
        let err = stage_with_project(
            &dir.path().join("cabin.toml"),
            Some(package),
            None,
            &cabin_core::WorkspaceDependencies::new(),
        )
        .unwrap_err();
        assert_matches!(err, PackageError::ManifestNormalization { .. });
    }

    #[test]
    fn staged_archive_normalizes_every_marker_and_restages_byte_identically() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[package]
name = "demo"
version = "0.1.0"
cxx-standard = { workspace = true }
interface-cxx-standard = { workspace = true }
description = "A workspace executable"
readme = "overview.txt"

[target.demo]
type = "executable"
sources = ["src/main.cc"]
"#,
            )
            .unwrap();
        dir.child("overview.txt").write_str("Overview").unwrap();
        dir.child("src/main.cc")
            .write_str("int main() { return 0; }\n")
            .unwrap();
        // Simulate what `cabin-workspace` hands the CLI: the same
        // package with both markers resolved to inherited values.
        let resolved_override = || {
            let parsed = cabin_manifest::load_manifest(dir.path().join("cabin.toml")).unwrap();
            let mut package = parsed.package.unwrap();
            package.language.cxx_standard = Some(cabin_core::StandardDeclaration::Inherited(
                cabin_core::CxxStandard::Cxx20,
            ));
            package.language.interface_cxx_standard =
                Some(cabin_core::StandardDeclaration::Inherited(
                    cabin_core::InterfaceRequirement::Requirement(
                        cabin_core::StandardRequirement::at_least(cabin_core::CxxStandard::Cxx17),
                    ),
                ));
            package
        };
        let staged = stage_with_project(
            &dir.path().join("cabin.toml"),
            Some(resolved_override()),
            None,
            &cabin_core::WorkspaceDependencies::new(),
        )
        .unwrap();

        let manifest_text = archived_manifest_text(&staged);
        let archived = cabin_manifest::parse_manifest_str(&manifest_text)
            .unwrap()
            .package
            .unwrap();
        assert_eq!(archived.display.readme.as_deref(), Some("overview.txt"));
        assert_eq!(archived.display, staged.metadata.display);
        assert!(
            manifest_text.contains("cxx-standard = \"c++20\""),
            "got: {manifest_text}"
        );
        assert!(
            manifest_text.contains("interface-cxx-standard = \"c++17\""),
            "got: {manifest_text}"
        );
        assert!(
            !manifest_text.contains("workspace = true"),
            "got: {manifest_text}"
        );
        let restaged = stage_with_project(
            &dir.path().join("cabin.toml"),
            Some(resolved_override()),
            None,
            &cabin_core::WorkspaceDependencies::new(),
        )
        .unwrap();
        assert_eq!(staged.archive_bytes, restaged.archive_bytes);
    }

    #[test]
    fn staged_archive_normalizes_workspace_dep_markers() {
        let dir = TempDir::new().unwrap();
        write_dep_marker_package(&dir);
        let shared = cabin_manifest::parse_manifest_str(
            "[workspace]\nmembers = []\n[workspace.dependencies]\nfmt = \">=10 <11\"\n",
        )
        .unwrap()
        .workspace
        .unwrap()
        .dependencies;
        let staged = stage_with_project(
            &dir.path().join("cabin.toml"),
            Some(dep_marker_override(&dir)),
            None,
            &shared,
        )
        .unwrap();
        let manifest_text = archived_manifest_text(&staged);
        assert!(
            manifest_text.contains("fmt = { version = \">=10 <11\", features = [\"color\"] }"),
            "got: {manifest_text}"
        );
        assert!(!manifest_text.contains("workspace"), "got: {manifest_text}");

        let restaged = stage_with_project(
            &dir.path().join("cabin.toml"),
            Some(dep_marker_override(&dir)),
            None,
            &shared,
        )
        .unwrap();
        assert_eq!(staged.archive_bytes, restaged.archive_bytes);
    }

    #[test]
    fn staging_dep_marker_without_requirements_errors() {
        // With no workspace requirement for `fmt`, the normalizer has
        // nothing to rewrite the on-disk marker to.
        let dir = TempDir::new().unwrap();
        write_dep_marker_package(&dir);
        let err = stage_with_project(
            &dir.path().join("cabin.toml"),
            Some(dep_marker_override(&dir)),
            None,
            &cabin_core::WorkspaceDependencies::new(),
        )
        .unwrap_err();
        match err {
            PackageError::ManifestNormalization { source, .. } => {
                assert_matches!(
                    *source,
                    cabin_manifest::edit::EditError::MissingWorkspaceDependency { ref name }
                        if name == "fmt"
                );
            }
            other => panic!("expected ManifestNormalization, got {other:?}"),
        }
    }

    #[test]
    fn stage_with_project_excludes_supplied_output_dir() {
        let dir = TempDir::new().unwrap();
        write_package(&dir);
        let out = dir.child("custom-out");
        out.child("stale.tar.gz").write_binary(b"old").unwrap();
        let staged = stage_with_project(
            &dir.path().join("cabin.toml"),
            None,
            Some(out.path()),
            &cabin_core::WorkspaceDependencies::new(),
        )
        .unwrap();
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(staged.archive_bytes)).unwrap();
        for i in 0..zip.len() {
            let path = zip.by_index(i).unwrap().name().unwrap().into_owned();
            assert!(
                !path.starts_with("custom-out"),
                "stale output leaked: {path}"
            );
        }
    }
}
