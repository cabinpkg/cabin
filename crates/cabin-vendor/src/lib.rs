//! Vendoring layer for Cabin.
//!
//! Given a resolved external-dependency closure, this crate
//! writes a self-contained local **file-registry** directory
//! that the rest of Cabin's read path already understands.  The
//! materialized vendor directory is an existing
//! [`cabin_registry_file::FileRegistry`] layout
//! (`<vendor>/config.json`, `<vendor>/packages/<name>.json`,
//! `<vendor>/archives/<name>/<name>-<version>-<revision>.zip`),
//! populated only with the versions - at exactly the lockfile-pinned
//! packaging revisions - the build needs.  A vendored recipe brings the
//! upstream archive it is rebuilt from, where a build that reads the
//! directory as its index looks for it
//! (`<vendor>/upstream/sha256/<hex>.<format>`).
//!
//! This means an offline workflow needs no new resolver, no new
//! registry protocol, and no new on-disk format:
//!
//! ```text
//! cabin vendor # populate ./vendor
//! cabin build --offline --index-path ./vendor
//! cabin test --offline --index-path ./vendor
//! ```
//!
//! Crate boundaries:
//! - this crate must not run the resolver, parse arbitrary
//!   `cabin.toml`s, or call out to the network;
//! - it owns the deterministic vendor layout, the per-package
//!   index-entry transformation, the path-traversal-safe
//!   archive copy, and the `cabin-vendor.json` summary file
//!   that records the vendor invocation;
//! - the orchestration layer (`cabin/src/cli/vendor.rs`)
//!   resolves the closure via the existing artifact pipeline
//!   and hands a [`VendorPlan`] to [`materialize`];
//! - this crate must not weaken existing artifact safety:
//!   archive copies preserve the byte stream verbatim, never
//!   re-extract, and re-verify the checksum recorded by the
//!   plan.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use atomic_write_file::AtomicWriteFile;
use cabin_core::PackageName;
use cabin_fs::write_atomic;
use cabin_registry_file::index::RESOLUTION_FIELDS;
use cabin_registry_file::{FileRegistry, REGISTRY_CONFIG_FILENAME};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use vstd::prelude::*;

/// Filename of the deterministic vendor-summary file written
/// alongside the file-registry layout.  It records the
/// `(name, version, checksum, source)` set the invocation wrote, and
/// after a failed one also what is left to write or remove.
pub(crate) const VENDOR_SUMMARY_FILENAME: &str = "cabin-vendor.json";

verus! {

/// Schema version of [`VendorSummary`].
const VENDOR_SUMMARY_SCHEMA: u32 = 1;

/// The `entries` of a summary of `schema` that a run may act on: none
/// when the schema is not this Cabin's, which may give them another
/// meaning.
fn understood<T>(schema: u32, entries: Vec<T>) -> (understood: Vec<T>)
    ensures
        schema == VENDOR_SUMMARY_SCHEMA ==> understood == entries,
        schema != VENDOR_SUMMARY_SCHEMA ==> understood@.len() == 0,
{
    if schema == VENDOR_SUMMARY_SCHEMA {
        entries
    } else {
        Vec::new()
    }
}

} // verus!

/// One package version to write into the vendor directory.
///
/// Constructed by the orchestration layer from a fetched
/// package: each entry pairs the verified archive in the
/// artifact cache with the per-version JSON the source index
/// already published.
#[derive(Debug, Clone)]
pub struct VendorEntry {
    /// Package name (e.g. `fmt`).
    pub name: PackageName,
    /// Resolved version (e.g. `10.2.1`).
    pub version: semver::Version,
    /// Digest recorded in the source index, already parsed at that
    /// boundary.  The bytes are re-hashed against it by
    /// [`materialize`] as the stream is copied into the vendor
    /// directory.
    pub checksum: cabin_core::Checksum,
    /// Filesystem path to the archive Cabin already fetched and
    /// verified into the artifact cache.  Must point at a
    /// `.zip` whose SHA-256 matches `checksum`.
    pub archive_source: PathBuf,
    /// Per-version JSON value as it appears in the source
    /// index's `packages/<name>.json`.  The vendor writer keeps only
    /// the vendored revision, promotes that revision's `resolution`
    /// fields to the version, and points its `source.path` at the
    /// vendor-relative archive path; the rest is copied verbatim.
    pub index_entry: serde_json::Value,
    /// The upstream archive a recipe is rebuilt from.
    pub upstream: Option<VendorUpstream>,
    /// The vendored revision's `[package] license`, from its own
    /// archived manifest: the index entry's is the current revision's.
    pub license: cabin_core::LicenseExpression,
}

impl VendorEntry {
    /// The version's entry in the vendored index: the source's entry
    /// verbatim, but with its revision axis reduced to exactly the
    /// vendored revision (a vendor directory reproduces the pinned
    /// revision; other revisions' artifacts are not there) and that
    /// revision's `source.path` pointing at `relative`.
    fn vendored_metadata(&self, relative: &str) -> Result<serde_json::Value, VendorError> {
        let mut value = self.index_entry.clone();
        rewrite_vendored_revision(
            &mut value,
            self.checksum.revision_id(),
            relative,
            self.license.as_str(),
            &self.name,
            &self.version,
        )?;
        Ok(value)
    }
}

/// A recipe's upstream archive to copy into the vendor directory.
#[derive(Debug, Clone)]
pub struct VendorUpstream {
    /// The verified archive in the artifact cache.
    pub source: PathBuf,
    /// Its vendor-relative path, `upstream/sha256/<hex>.<format>`.
    pub relative: PathBuf,
    /// The SHA-256 the recipe pins, which the copy is held to.
    pub hex: String,
}

/// A finalized vendor plan.  Build it from the orchestration
/// layer and consume it with [`materialize`].
#[derive(Debug, Clone, Default)]
pub struct VendorPlan {
    entries: Vec<VendorEntry>,
}

impl VendorPlan {
    /// Construct a plan from a list of entries, sorting by
    /// `(name, version)` ascending so the plan's iteration
    /// order matches the deterministic `cabin metadata` /
    /// lockfile order.  Projects that share a vendor directory may
    /// list the same package more than once: the first entry is kept,
    /// and is yanked if any of them is.
    ///
    /// Outside Verus: the order of `semver::Version` and the equality
    /// of JSON values have no specification.  This assumes that the
    /// sort puts equal versions side by side and that the comparison
    /// finds a difference; `plan_holds_one_entry_per_version` covers
    /// both.
    ///
    /// # Errors
    /// Returns [`VendorError::ConflictingRevisions`] if two entries
    /// share a `(name, version)` pair but not the checksum, and
    /// [`VendorError::ConflictingMetadata`] if they would not resolve
    /// alike: the directory holds one of each per version.
    pub fn new(mut entries: Vec<VendorEntry>) -> Result<Self, VendorError> {
        entries.sort_by(|a, b| {
            a.name
                .as_str()
                .cmp(b.name.as_str())
                .then_with(|| a.version.cmp(&b.version))
        });
        let mut plan: Vec<VendorEntry> = Vec::with_capacity(entries.len());
        for entry in entries {
            let Some(kept) = plan
                .last_mut()
                .filter(|kept| kept.name == entry.name && kept.version == entry.version)
            else {
                plan.push(entry);
                continue;
            };
            if kept.checksum != entry.checksum {
                return Err(VendorError::ConflictingRevisions {
                    name: entry.name.as_str().to_owned(),
                    version: entry.version.to_string(),
                    first: kept.checksum.clone(),
                    second: entry.checksum,
                });
            }
            // Honest indexes agree on these fields for one archive.  They
            // may differ in the others, which describe the current
            // revision, are not in every registry, or, like the publish
            // time and a yank, are the registry's own.
            let (first, second) = (kept.vendored_metadata("")?, entry.vendored_metadata("")?);
            if let Some(field) = RESOLUTION_FIELDS
                .into_iter()
                .find(|field| first.get(field) != second.get(field))
            {
                return Err(VendorError::ConflictingMetadata {
                    name: entry.name.as_str().to_owned(),
                    version: entry.version.to_string(),
                    field,
                });
            }
            if second["yanked"] == true {
                kept.index_entry["yanked"] = true.into();
            }
        }
        Ok(Self { entries: plan })
    }

    /// Iterate entries in deterministic order.
    pub fn iter(&self) -> std::slice::Iter<'_, VendorEntry> {
        self.entries.iter()
    }
}

impl<'a> IntoIterator for &'a VendorPlan {
    type Item = &'a VendorEntry;
    type IntoIter = std::slice::Iter<'a, VendorEntry>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.iter()
    }
}

impl VendorPlan {
    /// Number of entries in the plan.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the plan has no entries.  An empty plan is a
    /// valid input - `cabin vendor` for a package with no
    /// versioned dependencies writes only a `config.json` plus
    /// a `cabin-vendor.json` summary noting "no entries".
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Caller-controlled options for [`materialize`].
#[derive(Debug, Clone, Default)]
pub struct VendorOptions {
    /// The caller named the vendor directory explicitly
    /// (`cabin vendor <path>`), so a symlink at its root is the user's choice
    /// and is followed.  Otherwise the directory is the default inside
    /// the checkout, and a symlinked root is refused like any other
    /// symlink in the tree.
    pub explicit_vendor_dir: bool,
}

/// Outcome of one [`materialize`] invocation.
#[derive(Debug, Clone)]
pub struct VendorReport {
    /// Absolute path of the vendor directory.
    pub vendor_dir: PathBuf,
    /// Per-package metadata for each entry written this invocation,
    /// in deterministic order.
    pub written: Vec<VendorOutcomeEntry>,
}

/// Per-entry outcome of a vendor invocation.
#[derive(Debug, Clone)]
pub struct VendorOutcomeEntry {
    pub name: PackageName,
    pub version: semver::Version,
    /// Absolute path of the artifact archive that was written
    /// (or already present and verified).
    pub artifact_path: PathBuf,
    /// Path of the archive as the package's index file spells it,
    /// relative to the directory that holds that file.
    pub artifact_relative_path: String,
    /// Whether the archive byte stream was newly written this
    /// invocation. `false` when the destination already existed
    /// with a matching SHA-256.
    pub artifact_was_written: bool,
}

/// Materialize `plan` into `vendor_dir` as a complete file
/// registry.  The directory is created if missing.
///
/// The function is idempotent: re-running with the same plan
/// produces byte-equivalent output and only rewrites files
/// whose contents changed.  Already-correct archives are kept
/// in place after a re-verification pass; a checksum mismatch
/// at the destination is surfaced as a hard error so the user
/// can decide whether to delete the vendor directory and
/// re-run.  Files the previous run's summary recorded and `plan`
/// no longer holds are removed; anything else there is left alone.
///
/// # Errors
/// Returns a [`VendorError`]: `Io` when the vendor directory or
/// its subdirectories cannot be created/canonicalized or a file
/// cannot be written or removed, `Registry` when the file registry cannot
/// be opened/initialized or its index cannot be rendered,
/// `ChecksumMismatch` when a copied source
/// archive's SHA-256 differs from the plan's checksum,
/// `StaleArtifact` when an existing destination archive has a
/// conflicting checksum, `UnsafeArtifactPath` when an artifact
/// destination contains `..`, `SymlinkInVendorDir` when a path to be
/// read or written runs through a symlink inside the vendor directory
/// (or the default vendor directory is itself a symlink),
/// `MalformedIndexEntry` when a source
/// index entry does not list the vendored revision or its `source`
/// object, and `Json` when the summary fails to serialize.
#[tracing::instrument(name = "materialize_vendor", level = "info", skip_all)]
pub fn materialize(
    plan: &VendorPlan,
    vendor_dir: &Path,
    options: &VendorOptions,
) -> Result<VendorReport, VendorError> {
    if !options.explicit_vendor_dir
        && fs::symlink_metadata(vendor_dir).is_ok_and(|meta| meta.file_type().is_symlink())
    {
        return Err(VendorError::SymlinkInVendorDir {
            path: vendor_dir.to_path_buf(),
        });
    }
    let vendor_dir = canonicalize_or_create(vendor_dir)?;

    // `open_or_initialize` reads `config.json` and creates the
    // configured layout directories, so check their paths first.
    refuse_symlinks_below(&vendor_dir, &vendor_dir.join(REGISTRY_CONFIG_FILENAME))?;
    let layout = FileRegistry::inspect(&vendor_dir).map_err(VendorError::Registry)?;
    refuse_symlinks_below(&vendor_dir, &layout.packages_dir())?;
    refuse_symlinks_below(&vendor_dir, &layout.archives_dir())?;

    // Ensure / re-use the file-registry skeleton (writes
    // `config.json` if missing).
    let registry = FileRegistry::open_or_initialize(&vendor_dir).map_err(VendorError::Registry)?;

    fs::create_dir_all(registry.packages_dir()).map_err(|source| VendorError::Io {
        path: registry.packages_dir(),
        source,
    })?;
    fs::create_dir_all(registry.archives_dir()).map_err(|source| VendorError::Io {
        path: registry.archives_dir(),
        source,
    })?;

    // Group entries by package name so we can write one
    // `packages/<name>.json` per package with every version
    // we vendored (sorted by SemVer ascending - handled
    // inside `cabin_registry_file::index::render`).
    let mut by_name: BTreeMap<PackageName, Vec<&VendorEntry>> = BTreeMap::new();
    for entry in plan {
        by_name.entry(entry.name.clone()).or_default().push(entry);
    }

    let summary = summary_entries(&registry, plan);
    let dropped = dropped_since_last_run(&vendor_dir, &registry, plan)?;
    // Until this run finishes, the summary also names what it is about
    // to remove, so the run after an interrupted one can clean up.
    write_summary(
        &vendor_dir,
        summary
            .iter()
            .chain(dropped.iter().map(|(entry, _)| entry))
            .cloned()
            .collect(),
    )?;

    let mut outcomes: Vec<VendorOutcomeEntry> = Vec::with_capacity(plan.len());

    for (name, entries) in &by_name {
        let mut version_entries: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        for entry in entries {
            // The checksum names the lockfile-pinned revision the fetch
            // materialized; `copy_archive_if_changed` verifies the bytes.
            let revision = entry.checksum.revision_id();
            let artifact_path = registry.artifact_path(&entry.name, &entry.version, revision);
            let artifact_relative =
                registry.relative_source_path(&entry.name, &entry.version, revision);
            let written = copy_archive_if_changed(
                &vendor_dir,
                &entry.archive_source,
                &artifact_path,
                entry.checksum.hex(),
                &entry.name,
                &entry.version,
            )?;
            copy_upstream(&vendor_dir, entry)?;

            version_entries.insert(
                entry.version.to_string(),
                entry.vendored_metadata(&artifact_relative)?,
            );

            outcomes.push(VendorOutcomeEntry {
                // Reuse the group key: every entry in this group has
                // `entry.name == *name` by construction.
                name: name.clone(),
                version: entry.version.clone(),
                artifact_path,
                artifact_relative_path: artifact_relative,
                artifact_was_written: written,
            });
        }

        // Reuse the file-registry's own index renderer so the
        // vendored `packages/<name>.json` is byte-identical to what
        // the registry read path expects (SemVer-ordered keys,
        // trailing newline) instead of re-deriving that shape here.
        let index = cabin_registry_file::index::PackageIndex {
            schema: cabin_registry_file::PACKAGE_INDEX_SCHEMA,
            name: name.as_str().to_owned(),
            versions: version_entries,
        };
        let target = registry.package_index_path(name);
        let body =
            cabin_registry_file::index::render(&index, &target).map_err(VendorError::Registry)?;
        write_if_changed(&vendor_dir, &target, body.as_bytes())?;
    }

    for path in dropped.iter().flat_map(|(_, paths)| paths) {
        remove_file(&vendor_dir, path)?;
    }
    write_summary(&vendor_dir, summary)?;

    Ok(VendorReport {
        vendor_dir,
        written: outcomes,
    })
}

/// Every vendored `(name, version, checksum, source)` in the sorted
/// order the plan iterator guarantees.
fn summary_entries(registry: &FileRegistry, plan: &VendorPlan) -> Vec<VendorSummaryEntry> {
    plan.iter()
        .map(|entry| VendorSummaryEntry {
            name: entry.name.as_str().to_owned(),
            version: entry.version.to_string(),
            checksum: entry.checksum.clone(),
            source: registry.relative_source_path(
                &entry.name,
                &entry.version,
                entry.checksum.revision_id(),
            ),
        })
        .collect()
}

/// The entries of the previous run's summary that name a file `plan`
/// does not write, each with those files.  Removing them makes the
/// directory follow the lockfile rather than the runs before.  Without a
/// readable summary there is nothing to remove, and one with a schema or
/// field this Cabin does not know is not readable: what it lists may have
/// another meaning.
///
/// The summary comes with the checkout, so each path is built from its
/// parsed name, version, and checksum, never from its `source`.
fn dropped_since_last_run(
    vendor_dir: &Path,
    registry: &FileRegistry,
    plan: &VendorPlan,
) -> Result<Vec<(VendorSummaryEntry, Vec<PathBuf>)>, VendorError> {
    let files = |name: &PackageName, version: &semver::Version, checksum: &cabin_core::Checksum| {
        [
            registry.artifact_path(name, version, checksum.revision_id()),
            registry.package_index_path(name),
        ]
    };
    let planned: BTreeSet<PathBuf> = plan
        .iter()
        .flat_map(|entry| files(&entry.name, &entry.version, &entry.checksum))
        .collect();
    let path = vendor_dir.join(VENDOR_SUMMARY_FILENAME);
    refuse_symlinks_below(vendor_dir, &path)?;
    let previous = fs::read(&path)
        .ok()
        .and_then(|body| serde_json::from_slice::<VendorSummary>(&body).ok())
        .map(|summary| understood(summary.schema, summary.entries));
    Ok(previous
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let name = PackageName::new(entry.name.clone()).ok()?;
            let version = semver::Version::parse(&entry.version).ok()?;
            let mut paths = files(&name, &version, &entry.checksum).to_vec();
            paths.retain(|path| !planned.contains(path));
            (!paths.is_empty()).then_some((entry, paths))
        })
        .collect())
}

fn write_summary(vendor_dir: &Path, entries: Vec<VendorSummaryEntry>) -> Result<(), VendorError> {
    let summary = VendorSummary {
        schema: VENDOR_SUMMARY_SCHEMA,
        entries,
    };
    let mut body = serde_json::to_string_pretty(&summary).map_err(VendorError::Json)?;
    body.push('\n');
    write_if_changed(
        vendor_dir,
        &vendor_dir.join(VENDOR_SUMMARY_FILENAME),
        body.as_bytes(),
    )
}

fn remove_file(vendor_dir: &Path, path: &Path) -> Result<(), VendorError> {
    refuse_symlinks_below(vendor_dir, path)?;
    match fs::remove_file(path) {
        Err(source) if source.kind() != std::io::ErrorKind::NotFound => Err(VendorError::Io {
            path: path.to_path_buf(),
            source,
        }),
        _ => Ok(()),
    }
}

/// Stable serialized summary of one vendor invocation.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VendorSummary {
    pub schema: u32,
    pub entries: Vec<VendorSummaryEntry>,
}

/// One entry in a [`VendorSummary`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VendorSummaryEntry {
    pub name: String,
    pub version: String,
    pub checksum: cabin_core::Checksum,
    /// Path of the archive as the package's index file spells it: relative
    /// to the directory that holds that file, such as
    /// `../archives/<name>/<name>-<version>-<revision>.zip` from `packages/`.
    pub source: String,
}

/// Errors produced while planning or materializing a vendor
/// directory.  Wording is stable so integration tests can match
/// substrings.
#[derive(Debug, Error)]
pub enum VendorError {
    /// Two entries of the plan are different packaging revisions of one
    /// version.
    #[error(
        "the projects need two packaging revisions of `{name} {version}`, `{first}` and `{second}`, and a vendor directory holds one per version. Use separate directories, or run `cabin update` in both projects if they use one index and both updates select this dependency"
    )]
    ConflictingRevisions {
        name: String,
        version: String,
        first: cabin_core::Checksum,
        second: cabin_core::Checksum,
    },

    /// Two indexes describe the same archive in different ways.
    #[error(
        "the indexes of the projects disagree about the `{field}` of `{name} {version}`, whose archive is the same in both; name one index for all projects with `--index-path` or `--index-url`, or vendor the projects into separate directories"
    )]
    ConflictingMetadata {
        name: String,
        version: String,
        field: &'static str,
    },

    /// The on-disk archive's SHA-256 did not match the plan's
    /// recorded checksum.  The destination is left untouched.
    #[error(
        "checksum mismatch while vendoring `{name}` `{version}`: expected `{expected}`, archive at `{}` hashes to `{actual}`",
        archive.display()
    )]
    ChecksumMismatch {
        name: String,
        version: String,
        expected: String,
        actual: String,
        archive: PathBuf,
    },

    /// The destination archive (already present in the vendor
    /// directory) does not match the new checksum.  The user
    /// should remove the stale file and re-run.
    #[error(
        "vendor directory already contains `{}` with checksum `sha256:{actual}`, which does not match the requested `{expected}`; remove the stale file and re-run",
        path.display()
    )]
    StaleArtifact {
        path: PathBuf,
        expected: String,
        actual: String,
    },

    /// An archive destination contained a `..` component.  Vendor
    /// refuses to write archives whose destination could escape the
    /// vendor directory.
    #[error("unsafe artifact destination `{}`: the path must not contain `..`", path.display())]
    UnsafeArtifactPath { path: PathBuf },

    /// The source index's per-version JSON entry is not shaped the
    /// way the file-registry reader expects, so its `source.path`
    /// cannot be rewritten to the vendored archive.
    #[error(
        "index entry for `{name}` `{version}` is malformed ({reason}); cannot point its `source.path` at the vendored archive"
    )]
    MalformedIndexEntry {
        name: String,
        version: String,
        reason: String,
    },

    /// A path the vendor writer would create, read, or write runs
    /// through a symlink inside the vendor directory.
    #[error(
        "refusing to vendor through symlink `{}` inside the vendor directory; remove it and re-run",
        path.display()
    )]
    SymlinkInVendorDir { path: PathBuf },

    /// Generic I/O failure with the file path that triggered
    /// it.  Wraps the underlying `io::Error`.
    #[error("vendor I/O error at {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// Serializing the vendor summary failed.
    #[error("vendor metadata serialization failed: {0}")]
    Json(#[from] serde_json::Error),

    /// Forwarded from `cabin-registry-file` when the vendor
    /// directory cannot be opened or initialized as a file
    /// registry, or a package index cannot be rendered.
    #[error(transparent)]
    Registry(cabin_registry_file::RegistryError),
}

fn canonicalize_or_create(dir: &Path) -> Result<PathBuf, VendorError> {
    fs::create_dir_all(dir).map_err(|source| VendorError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    fs::canonicalize(dir).map_err(|source| VendorError::Io {
        path: dir.to_path_buf(),
        source,
    })
}

fn copy_upstream(vendor_dir: &Path, entry: &VendorEntry) -> Result<(), VendorError> {
    if let Some(upstream) = &entry.upstream {
        copy_archive_if_changed(
            vendor_dir,
            &upstream.source,
            &vendor_dir.join(&upstream.relative),
            &upstream.hex,
            &entry.name,
            &entry.version,
        )?;
    }
    Ok(())
}

fn copy_archive_if_changed(
    vendor_dir: &Path,
    src: &Path,
    dst: &Path,
    expected_hex: &str,
    name: &PackageName,
    version: &semver::Version,
) -> Result<bool, VendorError> {
    // `dst` comes from `registry.artifact_path` over a validated
    // `PackageName`; this `..` check is defense in depth.
    if dst.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(VendorError::UnsafeArtifactPath {
            path: dst.to_path_buf(),
        });
    }
    refuse_symlinks_below(vendor_dir, dst)?;
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|source| VendorError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    if dst.is_file() {
        let existing = file_sha256(dst)?;
        if existing == expected_hex {
            return Ok(false);
        }
        return Err(VendorError::StaleArtifact {
            path: dst.to_path_buf(),
            expected: format!("sha256:{expected_hex}"),
            actual: existing,
        });
    }

    // Stream the bytes through a small buffer so the writer
    // never holds the entire archive in memory.  Verify the
    // hash on the way through so a torn copy surfaces as a
    // clean error rather than a silently bad vendor archive.
    let mut input = fs::File::open(src).map_err(|source| VendorError::Io {
        path: src.to_path_buf(),
        source,
    })?;
    let io_error = |source| VendorError::Io {
        path: dst.to_path_buf(),
        source,
    };
    // Stage under a fresh, exclusively created name so no file planted
    // in the vendor tree is opened (or followed) as the staging file.
    let mut staged = AtomicWriteFile::open(dst).map_err(io_error)?;
    // Errors mapped to `dst`: a mid-stream failure is far more likely
    // to be a write to the vendor target than the already-opened
    // source archive going unreadable.
    let actual = cabin_core::hash::hash_copy(&mut input, &mut staged).map_err(io_error)?;
    if actual != expected_hex {
        let _ = staged.discard();
        return Err(VendorError::ChecksumMismatch {
            name: name.as_str().to_owned(),
            version: version.to_string(),
            expected: format!("sha256:{expected_hex}"),
            actual: format!("sha256:{actual}"),
            archive: src.to_path_buf(),
        });
    }
    staged.commit().map_err(io_error)?;
    Ok(true)
}

fn write_if_changed(vendor_dir: &Path, path: &Path, body: &[u8]) -> Result<(), VendorError> {
    refuse_symlinks_below(vendor_dir, path)?;
    if let Ok(existing) = fs::read(path)
        && existing == body
    {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| VendorError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    write_atomic(path, body).map_err(|source| VendorError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Refuse a symlink at any existing component of `path` below
/// `vendor_dir`, before anything is created, read, or written there.
/// A checkout can ship symlinks inside `vendor/`; following one would
/// redirect a fixed-name write, or the destination hash read, outside
/// the tree.  `vendor_dir` itself is already canonicalized;
/// [`materialize`] decides whether its root may be a symlink.
fn refuse_symlinks_below(vendor_dir: &Path, path: &Path) -> Result<(), VendorError> {
    match cabin_fs::first_symlink_below(vendor_dir, path) {
        Ok(None) => Ok(()),
        Ok(Some(link)) => Err(VendorError::SymlinkInVendorDir { path: link }),
        Err(source) => Err(VendorError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn file_sha256(path: &Path) -> Result<String, VendorError> {
    let file = fs::File::open(path).map_err(|source| VendorError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    cabin_core::hash::hash_reader(file).map_err(|source| VendorError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Reduce the vendored entry's revision axis to exactly the fetched
/// revision - the vendor directory holds no other revision's archive -
/// make that revision's own `resolution`, if it has one, the version's,
/// record `license` (the revision's own) as the version's, and point
/// its `source.path` at the vendor-relative artifact.  An
/// entry that does not list the fetched revision, or a revision
/// without a `source` object, is an error: copying it through
/// verbatim would leave the vendored index pointing at bytes the
/// directory does not hold, silently breaking offline use.
fn rewrite_vendored_revision(
    value: &mut serde_json::Value,
    revision: &str,
    relative: &str,
    license: &str,
    name: &PackageName,
    version: &semver::Version,
) -> Result<(), VendorError> {
    let malformed = |reason: String| VendorError::MalformedIndexEntry {
        name: name.as_str().to_owned(),
        version: version.to_string(),
        reason,
    };
    let obj = value
        .as_object_mut()
        .ok_or_else(|| malformed("the version entry is not a JSON object".to_owned()))?;
    let mut kept = obj
        .get("revisions")
        .and_then(serde_json::Value::as_object)
        .and_then(|revisions| revisions.get(revision))
        .cloned()
        .ok_or_else(|| {
            malformed(format!(
                "the version entry does not list vendored revision `{revision}` in `revisions`"
            ))
        })?;
    if let Some(serde_json::Value::Object(resolution)) = kept
        .as_object_mut()
        .and_then(|rev| rev.shift_remove("resolution"))
    {
        // The other version-level fields describe the current revision,
        // and may be ones only a later Cabin reads.  Verus has no model of
        // JSON values;
        // `rewrite_makes_the_vendored_revisions_resolution_the_versions`
        // covers what is kept.
        obj.retain(|field, _| field == "yanked" || RESOLUTION_FIELDS.contains(&field.as_str()));
        // The loader takes a `yanked` it cannot read for a yank.
        if let Some(yanked) = obj.get_mut("yanked")
            && !yanked.is_boolean()
        {
            *yanked = true.into();
        }
        for field in RESOLUTION_FIELDS {
            match resolution.get(field) {
                Some(value) => obj.insert(field.to_owned(), value.clone()),
                None => obj.shift_remove(field),
            };
        }
    }
    let source = kept
        .as_object_mut()
        .and_then(|rev| rev.get_mut("source"))
        .and_then(serde_json::Value::as_object_mut)
        .ok_or_else(|| malformed(format!("revision `{revision}` has no `source` object")))?;
    source.insert(
        "path".to_owned(),
        serde_json::Value::String(relative.to_owned()),
    );
    // The entry's `license` and `upstream` are the current revision's.
    // A superseded recipe's upstream pin lives only in its own
    // manifest, which is what rebuilding it reads.
    obj.insert(
        "license".to_owned(),
        serde_json::Value::String(license.to_owned()),
    );
    if obj.get("revision").and_then(serde_json::Value::as_str) != Some(revision) {
        obj.shift_remove("upstream");
    }
    obj.insert(
        "revision".to_owned(),
        serde_json::Value::String(revision.to_owned()),
    );
    obj.insert(
        "revisions".to_owned(),
        serde_json::json!({ revision: kept }),
    );
    Ok(())
}

/// The default vendor directory name used by `cabin vendor`
/// when the user names no other.
pub const DEFAULT_VENDOR_DIRNAME: &str = "vendor";

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use cabin_core::hash::hex_digest;
    use predicates::prelude::*;
    use sha2::{Digest, Sha256};
    use std::assert_matches;

    fn pkg(name: &str) -> PackageName {
        PackageName::new(name.to_owned()).expect("test package name is valid")
    }

    fn ver(s: &str) -> semver::Version {
        semver::Version::parse(s).expect("test version is valid")
    }

    fn write_archive(dir: &TempDir, name: &str, version: &str, body: &[u8]) -> (PathBuf, String) {
        let file = dir.child(format!("{name}-{version}.zip"));
        file.write_binary(body).unwrap();
        let hex = hex_digest(&Sha256::digest(body));
        (file.to_path_buf(), format!("sha256:{hex}"))
    }

    fn rev(checksum: &str) -> &str {
        &checksum.strip_prefix("sha256:").unwrap()[..16]
    }

    fn entry(name: &str, version: &str, archive: PathBuf, checksum: &str) -> VendorEntry {
        let checksum = cabin_core::Checksum::parse(checksum).unwrap();
        let revision = checksum.revision_id().to_owned();
        VendorEntry {
            name: pkg(name),
            version: ver(version),
            archive_source: archive,
            index_entry: serde_json::json!({
                "dependencies": {},
                "yanked": false,
                "revision": revision,
                "revisions": {
                    revision: {
                        "checksum": checksum.as_str(),
                        "published-at": "2026-01-01T00:00:00Z",
                        "source": {
                            "type": "archive",
                            "path": "/abs/host/leak/path.zip",
                            "format": "zip",
                        },
                    },
                },
            }),
            checksum,
            upstream: None,
            license: cabin_core::LicenseExpression::new("MIT").unwrap(),
        }
    }

    /// The vendored entry keeps exactly the fetched revision (other
    /// revisions' artifacts are not in the vendor directory) with its
    /// `source.path` rewritten to the vendor-relative artifact.
    #[test]
    fn rewrite_keeps_only_the_vendored_revision() {
        let revision = "aaaaaaaaaaaaaaaa";
        let other = "bbbbbbbbbbbbbbbb";
        let mut value = serde_json::json!({
            "dependencies": {},
            "yanked": false,
            "revision": other,
            "revisions": {
                revision: {
                    "checksum": format!("sha256:{}", "a".repeat(64)),
                    "published-at": "2026-01-01T00:00:00Z",
                    "source": {"type": "archive", "path": "/leak.zip", "format": "zip"},
                },
                other: {
                    "checksum": format!("sha256:{}", "b".repeat(64)),
                    "published-at": "2026-02-01T00:00:00Z",
                    "source": {"type": "archive", "path": "/leak2.zip", "format": "zip"},
                },
            },
        });
        rewrite_vendored_revision(
            &mut value,
            revision,
            "../archives/fmt/fmt-10.2.1-aaaaaaaaaaaaaaaa.zip",
            "MIT",
            &pkg("fmt"),
            &ver("10.2.1"),
        )
        .unwrap();
        assert_eq!(value["revision"], revision);
        let revisions = value["revisions"].as_object().unwrap();
        assert_eq!(revisions.len(), 1);
        assert_eq!(
            revisions[revision]["source"]["path"],
            "../archives/fmt/fmt-10.2.1-aaaaaaaaaaaaaaaa.zip"
        );
    }

    /// The entry's `license` and `upstream` are the current revision's:
    /// a vendored revision records its own license, and a superseded
    /// one keeps no upstream pin of the current revision's.
    #[test]
    fn rewrite_records_the_vendored_revisions_own_license() {
        let (current, superseded) = ("bbbbbbbbbbbbbbbb", "aaaaaaaaaaaaaaaa");
        for (vendored, own, keeps_upstream) in
            [(current, "MIT", true), (superseded, "BSD-3-Clause", false)]
        {
            let source = serde_json::json!({
                "source": {"type": "recipe", "path": "/leak.zip", "format": "zip"},
            });
            let mut value = serde_json::json!({
                "dependencies": {},
                "license": "MIT",
                "upstream": {"url": "https://example.com/new.tar.gz"},
                "revision": current,
                "revisions": { current: source, superseded: source },
            });
            rewrite_vendored_revision(
                &mut value,
                vendored,
                "a.zip",
                own,
                &pkg("fmt"),
                &ver("10.2.1"),
            )
            .unwrap();
            assert_eq!(value["license"], own, "vendored {vendored}");
            assert_eq!(
                value.get("upstream").is_some(),
                keeps_upstream,
                "vendored {vendored}"
            );
        }
    }

    /// A vendored superseded revision resolves from the vendor
    /// directory as it did from the source registry: its own
    /// `resolution` replaces the current revision's fields.
    #[test]
    fn rewrite_makes_the_vendored_revisions_resolution_the_versions() {
        let revision = "aaaaaaaaaaaaaaaa";
        let standards = |min: &str| serde_json::json!({ "targets": { "fmt": { "interface": { "c++": { "min": min } } } } });
        let full = serde_json::json!({
            "dependencies": {},
            "features": { "default": ["old"], "features": { "old": [] } },
            "links": { "fmt": "fmt" },
            "standards": standards("c++11"),
        });
        let mut without_features = full.clone();
        without_features.as_object_mut().unwrap().remove("features");
        for resolution in [
            serde_json::json!({ "dependencies": {} }),
            without_features,
            full,
        ] {
            let mut value = serde_json::json!({
                "dependencies": { "acme/dep": "^1" },
                "build-dependencies": { "acme/gen": "^1" },
                "build-script": "build.c",
                "features": { "features": { "new": [] } },
                "yanked": { "reason": "of a later Cabin" },
                "later": 1,
                "revision": "bbbbbbbbbbbbbbbb",
                "revisions": {
                    revision: {
                        "checksum": format!("sha256:{}", "a".repeat(64)),
                        "published-at": "2026-01-01T00:00:00Z",
                        "source": {"type": "archive", "path": "/leak.zip", "format": "zip"},
                        "resolution": resolution,
                    },
                    "bbbbbbbbbbbbbbbb": {
                        "checksum": format!("sha256:{}", "b".repeat(64)),
                        "published-at": "2026-01-02T00:00:00Z",
                        "source": {"type": "archive", "path": "/new.zip", "format": "zip"},
                    },
                },
                "links": { "fmt": "fmt2" },
                "standards": standards("c++17"),
            });
            rewrite_vendored_revision(
                &mut value,
                revision,
                "a.zip",
                "MIT",
                &pkg("fmt"),
                &ver("10.2.1"),
            )
            .unwrap();
            assert_eq!(value["dependencies"], resolution["dependencies"]);
            for field in ["features", "links", "standards"] {
                assert_eq!(value.get(field), resolution.get(field), "{field}");
            }
            assert!(value.get("build-dependencies").is_none());
            assert!(value.get("build-script").is_none());
            assert_eq!(value["yanked"], true);
            assert!(value.get("later").is_none());
            assert!(value["revisions"][revision].is_object(), "{value}");
            assert!(value["revisions"][revision].get("resolution").is_none());
        }
    }

    /// An index entry that does not list the fetched revision cannot
    /// be vendored coherently; refuse rather than invent one.
    #[test]
    fn rewrite_rejects_entries_without_the_vendored_revision() {
        for value in [
            serde_json::json!({"dependencies": {}, "yanked": false}),
            serde_json::json!({"revisions": {"aaaaaaaaaaaaaaaa": "not-an-object"}}),
        ] {
            let mut value = value;
            let err = rewrite_vendored_revision(
                &mut value,
                "aaaaaaaaaaaaaaaa",
                "../a.zip",
                "MIT",
                &pkg("fmt"),
                &ver("10.2.1"),
            )
            .unwrap_err();
            match err {
                VendorError::MalformedIndexEntry { name, version, .. } => {
                    assert_eq!(name, "fmt");
                    assert_eq!(version, "10.2.1");
                }
                other => panic!("expected MalformedIndexEntry, got {other:?}"),
            }
        }
    }

    #[test]
    fn plan_orders_entries_by_name_then_version() {
        let dir = assert_fs::TempDir::new().unwrap();
        let (a1, c1) = write_archive(&dir, "fmt", "10.1.0", b"a");
        let (a2, c2) = write_archive(&dir, "fmt", "10.2.1", b"b");
        let (a3, c3) = write_archive(&dir, "spdlog", "1.13.0", b"c");
        let plan = VendorPlan::new(vec![
            entry("spdlog", "1.13.0", a3, &c3),
            entry("fmt", "10.2.1", a2, &c2),
            entry("fmt", "10.1.0", a1, &c1),
        ])
        .unwrap();
        let names: Vec<(String, String)> = plan
            .iter()
            .map(|e| (e.name.as_str().to_owned(), e.version.to_string()))
            .collect();
        assert_eq!(
            names,
            vec![
                ("fmt".into(), "10.1.0".into()),
                ("fmt".into(), "10.2.1".into()),
                ("spdlog".into(), "1.13.0".into()),
            ]
        );
    }

    #[test]
    fn plan_holds_one_entry_per_version() {
        let dir = assert_fs::TempDir::new().unwrap();
        let (a, c) = write_archive(&dir, "fmt", "10.2.1", b"a");
        let first = entry("fmt", "10.2.1", a, &c);
        let revision = rev(&c);
        let (gtest, gtest_sum) = write_archive(&dir, "gtest", "1.0.0", b"g");
        let and = |other: VendorEntry| {
            let between = entry("gtest", "1.0.0", gtest.clone(), &gtest_sum);
            VendorPlan::new(vec![first.clone(), between, other])
        };
        // An honest mirror: another path and publish time, one more
        // revision, fields only it lists, and a yank the first has not
        // seen.
        let mut mirrored = first.clone();
        mirrored.index_entry["yanked"] = true.into();
        mirrored.index_entry["upstream"] = serde_json::json!({ "url": "https://example.com" });
        mirrored.index_entry["language"] = serde_json::json!({ "cxx-standard": "c++20" });
        mirrored.index_entry["dev-dependencies"] = serde_json::json!({ "gtest": "*" });
        let revisions = &mut mirrored.index_entry["revisions"];
        revisions[revision]["source"]["path"] = "elsewhere.zip".into();
        revisions[revision]["published-at"] = "2026-02-01T00:00:00Z".into();
        revisions["bbbbbbbbbbbbbbbb"] = revisions[revision].clone();
        let plan = and(mirrored).unwrap();
        assert_eq!((plan.len(), plan.is_empty()), (2, false));
        assert_eq!(plan.iter().next().unwrap().index_entry["yanked"], true);

        // A yank in a form of a later Cabin, beside a pinned revision with
        // its own `resolution`.
        let mut superseded = first.clone();
        superseded.index_entry["revision"] = "bbbbbbbbbbbbbbbb".into();
        superseded.index_entry["revisions"][revision]["resolution"] = serde_json::json!({});
        let mut yanked = superseded.clone();
        yanked.index_entry["yanked"] = serde_json::json!({ "reason": "withdrawn" });
        let plan = VendorPlan::new(vec![superseded, yanked]).unwrap();
        assert_eq!(plan.iter().next().unwrap().index_entry["yanked"], true);

        let mut other = first.clone();
        other.index_entry["dependencies"] = serde_json::json!({ "evil": "*" });
        let err = and(other).unwrap_err().to_string();
        assert!(err.contains("the `dependencies` of `fmt 10.2.1`"), "{err}");
        let mut other = first.clone();
        other.index_entry["features"] = serde_json::json!({ "features": { "simd": [] } });
        assert_matches!(
            and(other),
            Err(VendorError::ConflictingMetadata {
                field: "features",
                ..
            })
        );
        let mut other = first.clone();
        other.index_entry["links"] = "fmt".into();
        let err = and(other).unwrap_err().to_string();
        assert!(err.contains("the `links` of `fmt 10.2.1`"), "{err}");

        let (b, d) = write_archive(&dir, "fmt", "10.2.1", b"b");
        let err = and(entry("fmt", "10.2.1", b, &d)).unwrap_err().to_string();
        assert!(err.contains("`fmt 10.2.1`"), "{err}");
        assert!(err.contains(&c) && err.contains(&d), "{err}");
    }

    #[test]
    fn materialize_writes_deterministic_file_registry() {
        let cache = assert_fs::TempDir::new().unwrap();
        let vendor = assert_fs::TempDir::new().unwrap();
        let (a1, c1) = write_archive(&cache, "fmt", "10.1.0", b"hello");
        let (a2, c2) = write_archive(&cache, "fmt", "10.2.1", b"world");
        let (r1, r2) = (rev(&c1).to_owned(), rev(&c2).to_owned());
        let plan = VendorPlan::new(vec![
            entry("fmt", "10.2.1", a2, &c2),
            entry("fmt", "10.1.0", a1, &c1),
        ])
        .unwrap();

        let report = materialize(&plan, vendor.path(), &VendorOptions::default()).unwrap();
        let written: BTreeMap<String, bool> = report
            .written
            .iter()
            .map(|e| {
                (
                    format!("{}:{}", e.name.as_str(), e.version),
                    e.artifact_was_written,
                )
            })
            .collect();
        assert!(written["fmt:10.1.0"]);
        assert!(written["fmt:10.2.1"]);
        assert!(report.vendor_dir.join("config.json").is_file());
        assert!(report.vendor_dir.join("packages/fmt.json").is_file());
        assert!(
            report
                .vendor_dir
                .join(format!("archives/fmt/fmt-10.1.0-{r1}.zip"))
                .is_file()
        );
        assert!(
            report
                .vendor_dir
                .join(format!("archives/fmt/fmt-10.2.1-{r2}.zip"))
                .is_file()
        );
        assert!(report.vendor_dir.join(VENDOR_SUMMARY_FILENAME).is_file());

        let body = fs::read_to_string(report.vendor_dir.join("packages/fmt.json")).unwrap();
        assert!(body.contains(&format!("../archives/fmt/fmt-10.1.0-{r1}.zip")));
        assert!(body.contains(&format!("../archives/fmt/fmt-10.2.1-{r2}.zip")));
        assert!(!body.contains("/abs/host/leak"));
        let pos_old = body.find("10.1.0").unwrap();
        let pos_new = body.find("10.2.1").unwrap();
        assert!(pos_old < pos_new);

        let metadata = ["config.json", "packages/fmt.json", VENDOR_SUMMARY_FILENAME]
            .map(|file| report.vendor_dir.join(file));
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        let modified = |file: &PathBuf| fs::metadata(file).unwrap().modified().unwrap();
        let before = metadata.each_ref().map(|path| {
            let file = fs::File::options().write(true).open(path).unwrap();
            file.set_modified(old).unwrap();
            modified(path)
        });
        let summary_body = fs::read(&metadata[2]).unwrap();
        let summary: VendorSummary = serde_json::from_slice(&summary_body).unwrap();
        let sources: Vec<_> = summary.entries.iter().map(|entry| &entry.source).collect();
        assert_eq!(
            sources,
            [
                &format!("../archives/fmt/fmt-10.1.0-{r1}.zip"),
                &format!("../archives/fmt/fmt-10.2.1-{r2}.zip"),
            ]
        );

        let report2 = materialize(&plan, vendor.path(), &VendorOptions::default()).unwrap();
        let written = report2.written.iter();
        let mut written: Vec<_> = written
            .map(|entry| format!("{} {}", entry.name.as_str(), entry.version))
            .collect();
        written.sort();
        assert_eq!(written, ["fmt 10.1.0", "fmt 10.2.1"]);
        for entry in &report2.written {
            assert!(
                !entry.artifact_was_written,
                "second run must not rewrite `{}:{}`",
                entry.name.as_str(),
                entry.version
            );
        }
        assert_eq!(report2.vendor_dir, report.vendor_dir);
        assert_eq!(metadata.each_ref().map(modified), before);
        assert_eq!(fs::read(&metadata[2]).unwrap(), summary_body);
    }

    /// A recipe's upstream archive is copied to where a build that
    /// reads the vendor directory as its index looks for it, and held
    /// to the recipe's pin like the archive itself.
    #[test]
    fn materialize_carries_the_upstream_archive_of_a_recipe() {
        let cache = assert_fs::TempDir::new().unwrap();
        let vendor = assert_fs::TempDir::new().unwrap();
        let (archive, checksum) = write_archive(&cache, "fmt", "10.2.1", b"recipe");
        let (upstream, pin) = write_archive(&cache, "fmt-upstream", "10.2.1", b"upstream");
        let hex = pin.strip_prefix("sha256:").unwrap();
        let relative = PathBuf::from(format!("upstream/sha256/{hex}.tar.gz"));
        let mut carried = entry("fmt", "10.2.1", archive, &checksum);
        carried.upstream = Some(VendorUpstream {
            source: upstream,
            relative: relative.clone(),
            hex: hex.to_owned(),
        });

        let plan = VendorPlan::new(vec![carried.clone()]).unwrap();
        let report = materialize(&plan, vendor.path(), &VendorOptions::default()).unwrap();
        assert_eq!(
            fs::read(report.vendor_dir.join(&relative)).unwrap(),
            b"upstream"
        );

        carried.upstream.as_mut().unwrap().hex = "0".repeat(64);
        carried.upstream.as_mut().unwrap().relative = "upstream/sha256/other.tar.gz".into();
        let plan = VendorPlan::new(vec![carried.clone()]).unwrap();
        let err = materialize(&plan, vendor.path(), &VendorOptions::default()).unwrap_err();
        assert_matches!(err, VendorError::ChecksumMismatch { .. }, "{err}");

        // Called directly and without `join`: joining to a canonical path
        // removes a `..` on Windows.
        let mut indirect = vendor.path().as_os_str().to_owned();
        for part in ["new", "..", "other.tar.gz"] {
            indirect.push(std::path::MAIN_SEPARATOR_STR);
            indirect.push(part);
        }
        let refused = copy_archive_if_changed(
            vendor.path(),
            &carried.upstream.unwrap().source,
            Path::new(&indirect),
            hex,
            &carried.name,
            &carried.version,
        );
        assert_matches!(refused, Err(VendorError::UnsafeArtifactPath { .. }));
        // Nothing is created for it.
        for path in ["new", "other.tar.gz"] {
            vendor.child(path).assert(predicate::path::missing());
        }
    }

    #[test]
    fn materialize_rejects_checksum_mismatch_in_source_archive() {
        let cache = assert_fs::TempDir::new().unwrap();
        let vendor = assert_fs::TempDir::new().unwrap();
        let (archive, _real_checksum) = write_archive(&cache, "fmt", "10.2.1", b"hello");
        let e = entry(
            "fmt",
            "10.2.1",
            archive,
            &("sha256:".to_owned() + &"0".repeat(64)),
        );
        let plan = VendorPlan::new(vec![e]).unwrap();
        let err = materialize(&plan, vendor.path(), &VendorOptions::default()).unwrap_err();
        match err {
            VendorError::ChecksumMismatch { name, version, .. } => {
                assert_eq!(name, "fmt");
                assert_eq!(version, "10.2.1");
            }
            other => panic!("expected ChecksumMismatch, got {other:?}"),
        }
        assert!(
            !vendor
                .path()
                .join(format!("archives/fmt/fmt-10.2.1-{}.zip", "0".repeat(16)))
                .exists()
        );
    }

    #[test]
    fn materialize_keeps_existing_correct_artifact_in_place() {
        let cache = assert_fs::TempDir::new().unwrap();
        let vendor = assert_fs::TempDir::new().unwrap();
        let (archive, checksum) = write_archive(&cache, "fmt", "10.2.1", b"abc");
        // Pre-populate the vendor directory with the *correct*
        // archive byte stream - this is what a re-run after a
        // partial earlier vendor invocation looks like.
        let target = vendor
            .path()
            .join(format!("archives/fmt/fmt-10.2.1-{}.zip", rev(&checksum)));
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::copy(&archive, &target).unwrap();

        let plan = VendorPlan::new(vec![entry("fmt", "10.2.1", archive, &checksum)]).unwrap();
        let report = materialize(&plan, vendor.path(), &VendorOptions::default()).unwrap();
        assert!(!report.written[0].artifact_was_written);
    }

    #[test]
    fn materialize_rejects_stale_artifact_in_place() {
        let cache = assert_fs::TempDir::new().unwrap();
        let vendor = assert_fs::TempDir::new().unwrap();
        let (archive, checksum) = write_archive(&cache, "fmt", "10.2.1", b"new");
        let target = vendor
            .path()
            .join(format!("archives/fmt/fmt-10.2.1-{}.zip", rev(&checksum)));
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, b"stale").unwrap();

        let plan = VendorPlan::new(vec![entry("fmt", "10.2.1", archive, &checksum)]).unwrap();
        let err = materialize(&plan, vendor.path(), &VendorOptions::default()).unwrap_err();
        match err {
            VendorError::StaleArtifact {
                path,
                expected,
                actual,
            } => {
                assert_eq!(fs::read(&target).unwrap(), b"stale");
                assert_eq!(expected, checksum);
                assert_eq!(actual, hex_digest(&Sha256::digest(b"stale")));
                assert_eq!(path, fs::canonicalize(&target).unwrap());
            }
            other => panic!("expected StaleArtifact, got {other:?}"),
        }
    }

    /// A run that fails part way has recorded what it was writing, so
    /// going back to the old selection removes it.
    #[test]
    fn materialize_removes_what_a_failed_run_left() {
        let cache = assert_fs::TempDir::new().unwrap();
        let vendor = assert_fs::TempDir::new().unwrap();
        let tree = || -> Vec<(PathBuf, Vec<u8>)> {
            let mut files = Vec::new();
            let mut dirs = vec![vendor.path().to_path_buf()];
            while let Some(dir) = dirs.pop() {
                for item in fs::read_dir(dir).unwrap() {
                    let path = item.unwrap().path();
                    if path.is_dir() {
                        dirs.push(path);
                    } else {
                        let body = fs::read(&path).unwrap();
                        files.push((path, body));
                    }
                }
            }
            files.sort();
            files
        };
        let (a1, c1) = write_archive(&cache, "fmt", "10.1.0", b"old");
        let (a2, c2) = write_archive(&cache, "fmt", "10.2.1", b"new");
        let (a3, c3) = write_archive(&cache, "log", "1.0.0", b"added");
        let old = VendorPlan::new(vec![entry("fmt", "10.1.0", a1, &c1)]).unwrap();
        materialize(&old, vendor.path(), &VendorOptions::default()).unwrap();
        let before = tree();

        let missing = cache.path().join("missing.zip");
        let failing = VendorPlan::new(vec![
            entry("fmt", "10.2.1", a2, &c2),
            entry("log", "1.0.0", a3, &c3),
            entry("spdlog", "1.13.0", missing, &c3),
        ])
        .unwrap();
        materialize(&failing, vendor.path(), &VendorOptions::default()).unwrap_err();
        assert!(vendor.child("packages/log.json").path().is_file());

        materialize(&old, vendor.path(), &VendorOptions::default()).unwrap();
        assert_eq!(tree(), before);
    }

    #[test]
    fn what_cannot_be_removed_is_named() {
        let cache = assert_fs::TempDir::new().unwrap();
        let vendor = assert_fs::TempDir::new().unwrap();
        let (archive, checksum) = write_archive(&cache, "log", "1.0.0", b"zip");
        let plan = VendorPlan::new(vec![entry("log", "1.0.0", archive, &checksum)]).unwrap();
        let report = materialize(&plan, vendor.path(), &VendorOptions::default()).unwrap();
        let dropped = report.vendor_dir.join("packages/log.json");
        fs::remove_file(&dropped).unwrap();
        fs::create_dir(&dropped).unwrap();

        let empty = VendorPlan::default();
        let err = materialize(&empty, vendor.path(), &VendorOptions::default()).unwrap_err();
        assert_matches!(err, VendorError::Io { path, .. } if path == dropped);
    }

    /// A dropped file behind a symlink is refused, not removed through it.
    #[cfg(unix)]
    #[test]
    fn materialize_removes_nothing_through_a_symlink() {
        let cache = assert_fs::TempDir::new().unwrap();
        let vendor = assert_fs::TempDir::new().unwrap();
        let outside = assert_fs::TempDir::new().unwrap();
        let (archive, checksum) = write_archive(&cache, "acme/log", "1.0.0", b"zip");
        let plan = VendorPlan::new(vec![entry("acme/log", "1.0.0", archive, &checksum)]).unwrap();
        materialize(&plan, vendor.path(), &VendorOptions::default()).unwrap();
        let dir = vendor.child("archives/acme/log");
        let target = outside.child("log");
        fs::rename(dir.path(), target.path()).unwrap();
        std::os::unix::fs::symlink(target.path(), dir.path()).unwrap();

        let err = materialize(
            &VendorPlan::default(),
            vendor.path(),
            &VendorOptions::default(),
        )
        .unwrap_err();
        assert_matches!(err, VendorError::SymlinkInVendorDir { .. });
        assert_eq!(fs::read_dir(target.path()).unwrap().count(), 1);
    }

    /// A second run leaves what the first one recorded only where the
    /// new plan still holds it.  Everything else in the directory,
    /// and any path a planted summary names itself, stays.
    #[test]
    fn materialize_removes_what_only_the_previous_run_vendored() {
        let cache = assert_fs::TempDir::new().unwrap();
        let root = assert_fs::TempDir::new().unwrap();
        let vendor = root.child("vendor");
        let (a1, c1) = write_archive(&cache, "fmt", "10.1.0", b"old");
        let (a2, c2) = write_archive(&cache, "fmt", "10.2.1", b"new");
        let (a3, c3) = write_archive(&cache, "log", "1.0.0", b"kept");
        let (a4, c4) = write_archive(&cache, "spdlog", "1.13.0", b"dropped");
        let (old_fmt, new_fmt, log, spdlog) = (rev(&c1), rev(&c2), rev(&c3), rev(&c4));
        let first = VendorPlan::new(vec![
            entry("fmt", "10.1.0", a1, &c1),
            entry("log", "1.0.0", a3.clone(), &c3),
            entry("spdlog", "1.13.0", a4, &c4),
        ])
        .unwrap();
        materialize(&first, vendor.path(), &VendorOptions::default()).unwrap();
        for old in [
            format!("archives/fmt/fmt-10.1.0-{old_fmt}.zip"),
            format!("archives/spdlog/spdlog-1.13.0-{spdlog}.zip"),
            "packages/spdlog.json".to_owned(),
        ] {
            assert!(vendor.child(old).path().is_file());
        }

        root.child("victim").write_str("mine").unwrap();
        vendor.child("NOTES").write_str("mine").unwrap();
        vendor.child("packages/other.json").write_str("{}").unwrap();
        let summary = vendor.child(VENDOR_SUMMARY_FILENAME);
        let mut planted: serde_json::Value =
            serde_json::from_slice(&fs::read(summary.path()).unwrap()).unwrap();
        planted["entries"][0]["source"] = "../victim".into();
        let mut escaping = planted["entries"][0].clone();
        escaping["name"] = "../victim".into();
        planted["entries"].as_array_mut().unwrap().push(escaping);
        summary.write_str(&planted.to_string()).unwrap();

        let second = VendorPlan::new(vec![
            entry("fmt", "10.2.1", a2, &c2),
            entry("log", "1.0.0", a3, &c3),
        ])
        .unwrap();
        materialize(&second, vendor.path(), &VendorOptions::default()).unwrap();

        let files = |dir: &str| -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(vendor.child(dir).path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        assert_eq!(files("packages"), ["fmt.json", "log.json", "other.json"]);
        assert_eq!(files("archives/fmt"), [format!("fmt-10.2.1-{new_fmt}.zip")]);
        assert_eq!(files("archives/log"), [format!("log-1.0.0-{log}.zip")]);
        assert!(files("archives/spdlog").is_empty());
        assert!(vendor.child("NOTES").path().is_file());
        assert!(root.child("victim").path().is_file());
    }

    /// A summary with a schema or field this Cabin does not know gives it
    /// no license to delete.
    #[test]
    fn materialize_removes_nothing_a_later_summary_lists() {
        for (pointer, field) in [("", "schema"), ("", "later"), ("/entries/0", "later")] {
            let cache = TempDir::new().unwrap();
            let vendor = TempDir::new().unwrap();
            let (archive, checksum) = write_archive(&cache, "fmt", "1.0.0", b"zip");
            let plan = VendorPlan::new(vec![entry("fmt", "1.0.0", archive, &checksum)]).unwrap();
            materialize(&plan, vendor.path(), &VendorOptions::default()).unwrap();
            let index = vendor.child("packages/fmt.json");
            let index_body = fs::read_to_string(index.path()).unwrap();
            let summary = vendor.child(VENDOR_SUMMARY_FILENAME);
            let mut later: serde_json::Value =
                serde_json::from_slice(&fs::read(summary.path()).unwrap()).unwrap();
            later.pointer_mut(pointer).unwrap()[field] = (VENDOR_SUMMARY_SCHEMA + 1).into();
            summary.write_str(&later.to_string()).unwrap();

            materialize(
                &VendorPlan::default(),
                vendor.path(),
                &VendorOptions::default(),
            )
            .unwrap();
            index.assert(index_body);
            vendor
                .child(format!("archives/fmt/fmt-1.0.0-{}.zip", rev(&checksum)))
                .assert("zip");
        }
    }

    /// A checkout-planted file at the old predictable staging name is
    /// never opened: the sentinel it points at keeps its bytes.
    #[cfg(unix)]
    #[test]
    fn materialize_ignores_planted_staging_symlink() {
        let cache = TempDir::new().unwrap();
        let vendor = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let sentinel = outside.child("sentinel");
        sentinel.write_str("keep").unwrap();
        let (archive, checksum) = write_archive(&cache, "acme/foo", "1.0.0", b"zip");
        let dst = vendor.child(format!(
            "archives/acme/foo/acme-foo-1.0.0-{}.zip",
            rev(&checksum)
        ));
        fs::create_dir_all(dst.parent().unwrap()).unwrap();
        let mut partial = dst.as_os_str().to_owned();
        partial.push(".partial");
        std::os::unix::fs::symlink(sentinel.path(), partial).unwrap();

        let plan = VendorPlan::new(vec![entry("acme/foo", "1.0.0", archive, &checksum)]).unwrap();
        materialize(&plan, vendor.path(), &VendorOptions::default()).unwrap();
        assert_eq!(fs::read(dst.path()).unwrap(), b"zip");
        assert_eq!(fs::read_to_string(sentinel.path()).unwrap(), "keep");
    }

    /// A symlink a checkout ships inside the vendor tree - at the
    /// archive destination or as a scope directory - is refused before
    /// anything is read or written through it.
    #[cfg(unix)]
    #[test]
    fn materialize_refuses_symlinks_inside_vendor_dir() {
        for rel in [
            "archives/acme/foo/acme-foo-1.0.0-{rev}.zip",
            "archives/acme",
            "packages/acme",
        ] {
            let cache = TempDir::new().unwrap();
            let vendor = TempDir::new().unwrap();
            let outside = TempDir::new().unwrap();
            let sentinel = outside.child("sentinel");
            sentinel.write_str("keep").unwrap();
            let (archive, checksum) = write_archive(&cache, "acme/foo", "1.0.0", b"zip");
            let link = vendor.child(rel.replace("{rev}", rev(&checksum)));
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            let target = if rel.ends_with("acme") {
                outside.path()
            } else {
                sentinel.path()
            };
            std::os::unix::fs::symlink(target, link.path()).unwrap();

            let plan =
                VendorPlan::new(vec![entry("acme/foo", "1.0.0", archive, &checksum)]).unwrap();
            let err = materialize(&plan, vendor.path(), &VendorOptions::default()).unwrap_err();
            assert_matches!(
                err,
                VendorError::SymlinkInVendorDir { .. },
                "{rel}: expected SymlinkInVendorDir, got {err:?}"
            );
            assert_eq!(fs::read_to_string(sentinel.path()).unwrap(), "keep");
            assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 1, "{rel}");
        }
    }

    /// The default vendor directory sits in the checkout, so a
    /// committed `vendor -> elsewhere` link is refused; an explicit
    /// path that is a symlink is the user's choice and followed.
    #[cfg(unix)]
    #[test]
    fn materialize_refuses_symlinked_default_vendor_root() {
        let project = TempDir::new().unwrap();
        let other = TempDir::new().unwrap();
        let link = project.child("vendor");
        std::os::unix::fs::symlink(other.path(), link.path()).unwrap();

        let err = materialize(
            &VendorPlan::default(),
            link.path(),
            &VendorOptions::default(),
        )
        .unwrap_err();
        assert_matches!(
            err,
            VendorError::SymlinkInVendorDir { .. },
            "expected SymlinkInVendorDir, got {err:?}"
        );
        assert_eq!(fs::read_dir(other.path()).unwrap().count(), 0);

        let explicit = VendorOptions {
            explicit_vendor_dir: true,
        };
        materialize(&VendorPlan::default(), link.path(), &explicit).unwrap();
        assert!(other.path().join(VENDOR_SUMMARY_FILENAME).is_file());
    }

    /// A committed `config.json` symlink, or a configured layout
    /// subdirectory that runs through a committed symlink, is refused
    /// before the registry skeleton is read or created.
    #[cfg(unix)]
    #[test]
    fn materialize_refuses_symlinks_in_registry_layout() {
        for case in ["config", "nested-dir"] {
            let vendor = TempDir::new().unwrap();
            let outside = TempDir::new().unwrap();
            let config = r#"{"schema":2,"kind":"file-registry","packages":"escape/new-dir","archives":"archives"}"#;
            if case == "config" {
                outside.child("config.json").write_str(config).unwrap();
                std::os::unix::fs::symlink(
                    outside.child("config.json").path(),
                    vendor.child("config.json").path(),
                )
                .unwrap();
            } else {
                vendor.child("config.json").write_str(config).unwrap();
                std::os::unix::fs::symlink(outside.path(), vendor.child("escape").path()).unwrap();
            }
            let before = fs::read_dir(outside.path()).unwrap().count();

            let err = materialize(
                &VendorPlan::default(),
                vendor.path(),
                &VendorOptions::default(),
            )
            .unwrap_err();
            assert_matches!(
                err,
                VendorError::SymlinkInVendorDir { .. },
                "{case}: expected SymlinkInVendorDir, got {err:?}"
            );
            assert_eq!(
                fs::read_dir(outside.path()).unwrap().count(),
                before,
                "{case}"
            );
        }
    }

    #[test]
    fn empty_plan_writes_only_skeleton_files() {
        let vendor = assert_fs::TempDir::new().unwrap();
        let plan = VendorPlan::default();
        assert!(plan.is_empty());
        let report = materialize(&plan, vendor.path(), &VendorOptions::default()).unwrap();
        assert!(report.written.is_empty());
        assert!(vendor.path().join("config.json").is_file());
        assert!(vendor.path().join(VENDOR_SUMMARY_FILENAME).is_file());
        // No archives directory entries, but the parent dirs
        // exist so a follow-up `cabin vendor` can populate them.
        assert!(vendor.path().join("packages").is_dir());
        assert!(vendor.path().join("archives").is_dir());
    }
}
