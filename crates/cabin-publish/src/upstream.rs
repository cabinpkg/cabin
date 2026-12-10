//! Staging a committed package that declares `[package.upstream]` into
//! a file registry a build can read without the network: publish its
//! recipe, and put the upstream archive the recipe pins where a build
//! that reads the registry looks for it
//! (`upstream/sha256/<hex>.<format>` under the registry root).
//!
//! Cabin's own `cabin-ports/*` registry fixtures and benchmarks stage
//! through this module.  Port discovery, publication order, and
//! preflight probes belong to the caller, not here.
//!
//! Only the archive download uses the network, through
//! [`cabin_index_http::upstream::fetch`]; its integrity comes from the
//! declared SHA-256, never from the transport.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use cabin_core::{PackageName, UpstreamFormat, UpstreamProvenance};
use thiserror::Error;

use crate::{PublishError, RegistryPublishReport, RegistryPublishWorkflow};

/// A package and the upstream archive its manifest pins.
#[derive(Debug, Clone, Copy)]
pub struct UpstreamPackage<'a> {
    pub name: &'a PackageName,
    pub version: &'a semver::Version,
    pub upstream: &'a UpstreamProvenance,
}

/// Where [`resolve_archive`] may get a package's pinned archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFetch {
    /// Reuse a cached archive, downloading on a miss.
    CacheOrDownload,
    /// Reuse a cached archive only, failing on a miss.  Hermetic test
    /// fixtures pre-seed the cache and rely on this so a checksum or
    /// cache-layout regression surfaces as an error instead of a
    /// network attempt against the (unreachable) upstream pin.
    CacheOnly,
}

/// A staging failure.
#[derive(Debug, Error)]
pub enum UpstreamStageError {
    #[error("{action} {}: {source}", path.display())]
    Io {
        action: &'static str,
        path: PathBuf,
        source: io::Error,
    },

    #[error(
        "no cached archive for {package} at {} and downloads are disabled; seed the port cache \
         before staging",
        path.display()
    )]
    CacheMiss { package: String, path: PathBuf },

    #[error(transparent)]
    Download(#[from] cabin_index_http::upstream::UpstreamFetchError),

    #[error("downloaded archive for {label} hashes to {actual}, expected {expected}")]
    ChecksumMismatch {
        label: String,
        actual: String,
        expected: String,
    },

    #[error("{}: {message}", path.display())]
    Manifest { path: PathBuf, message: String },

    #[error("publishing {package} into the file registry: {source}")]
    Publish {
        package: String,
        source: PublishError,
    },
}

impl UpstreamPackage<'_> {
    fn label(&self) -> String {
        format!("{} {}", self.name.as_str(), self.version)
    }
}

/// The pinned archive for `package`, cache-first: a cached archive
/// whose bytes hash to the declared SHA-256 is reused, otherwise it
/// downloads into the shared content-addressed slot under
/// `archive_cache` (`archives/sha256/<hex>.<format>`).
///
/// # Errors
/// A cache miss under [`ArchiveFetch::CacheOnly`], a failed download
/// or a downloaded archive that does not hash to the pin, and cache
/// I/O failures.
pub fn resolve_archive(
    package: &UpstreamPackage<'_>,
    archive_cache: &Path,
    fetch: ArchiveFetch,
) -> Result<PathBuf, UpstreamStageError> {
    let upstream = package.upstream;
    let expected_hex = upstream.checksum().hex();
    let cached = cached_archive_path(archive_cache, expected_hex, upstream.format());
    if archive_matches(&cached, expected_hex)? {
        return Ok(cached);
    }
    if fetch == ArchiveFetch::CacheOnly {
        return Err(UpstreamStageError::CacheMiss {
            package: package.label(),
            path: cached,
        });
    }
    if let Some(parent) = cached.parent() {
        fs::create_dir_all(parent).map_err(|source| io_error("creating", parent, source))?;
    }
    // Downloaded beside the content-addressed slot, to a file of this
    // process alone, and renamed into the slot once it hashes to the
    // pin, so a concurrent reader never sees a partial archive there.
    // A checksum-invalid entry may still occupy the slot (that is why
    // this is a miss); the rename replaces it, so cache corruption
    // self-heals.
    let staging = cached.with_extension(format!("part.{}", std::process::id()));
    let staged = download_pinned(package, &staging, expected_hex).and_then(|()| {
        fs::rename(&staging, &cached).map_err(|source| io_error("moving into", &cached, source))
    });
    if staged.is_err() {
        let _ = fs::remove_file(&staging);
    }
    staged.map(|()| cached)
}

/// Download `package`'s archive to `staging` and require it to hash to
/// the pin.
fn download_pinned(
    package: &UpstreamPackage<'_>,
    staging: &Path,
    expected_hex: &str,
) -> Result<(), UpstreamStageError> {
    let url = package.upstream.url().as_str();
    cabin_index_http::upstream::fetch(
        url,
        staging,
        Instant::now() + cabin_index_http::upstream::TRANSFER_CAP,
        &mut |notice| eprintln!("warning: {notice}"),
    )?;
    let actual = fs::File::open(staging)
        .and_then(cabin_core::hash::hash_reader)
        .map_err(|source| io_error("hashing the download at", staging, source))?;
    if actual != expected_hex {
        return Err(UpstreamStageError::ChecksumMismatch {
            label: format!("{}-{}", package.name.base_name(), package.version),
            actual,
            expected: expected_hex.to_owned(),
        });
    }
    eprintln!("fetched {url}");
    Ok(())
}

/// Stage the committed package at `committed_dir` into the file
/// registry at `registry_dir`: publish its recipe, and copy the
/// upstream archive [`resolve_archive`] finds under `archive_cache` to
/// the registry's `upstream/sha256/<hex>.<format>`.
///
/// # Errors
/// An unreadable or unparsable manifest, one without a `[package]`
/// table or `[package.upstream]` provenance, and every error of the
/// steps it runs.
pub fn stage_committed_package(
    committed_dir: &Path,
    archive_cache: &Path,
    registry_dir: &Path,
    fetch: ArchiveFetch,
) -> Result<RegistryPublishReport, UpstreamStageError> {
    let manifest_path = committed_dir.join("cabin.toml");
    let manifest = fs::read_to_string(&manifest_path)
        .map_err(|source| io_error("reading", &manifest_path, source))?;
    let invalid = |message: String| UpstreamStageError::Manifest {
        path: manifest_path.clone(),
        message,
    };
    let parsed =
        cabin_manifest::parse_manifest_str(&manifest).map_err(|err| invalid(err.to_string()))?;
    let declared = parsed
        .package
        .ok_or_else(|| invalid("no [package] table".to_owned()))?;
    let upstream = declared
        .upstream
        .as_ref()
        .ok_or_else(|| invalid("no [package.upstream] provenance".to_owned()))?;
    let package = UpstreamPackage {
        name: &declared.name,
        version: &declared.version,
        upstream,
    };
    let archive = resolve_archive(&package, archive_cache, fetch)?;
    let report = crate::publish_to_file_registry(RegistryPublishWorkflow {
        manifest_path: &manifest_path,
        registry_dir,
        resolved_project: None,
        workspace_dep_requirements: cabin_core::WorkspaceDepRequirements::default(),
        // Every caller stages into a fresh registry, so every publish
        // is a first revision.
        new_revision: false,
    })
    .map_err(|source| UpstreamStageError::Publish {
        package: package.label(),
        source,
    })?;
    let carried = registry_dir.join(cabin_artifact::cache::upstream_archive_path(upstream));
    if let Some(parent) = carried.parent() {
        fs::create_dir_all(parent).map_err(|source| io_error("creating", parent, source))?;
    }
    fs::copy(&archive, &carried).map_err(|source| io_error("copying to", &carried, source))?;
    Ok(report)
}

fn io_error(action: &'static str, path: &Path, source: io::Error) -> UpstreamStageError {
    UpstreamStageError::Io {
        action,
        path: path.to_path_buf(),
        source,
    }
}

/// Content-addressed slot for a pinned upstream archive, keyed by the
/// declared SHA-256 and the declared format's manifest spelling.
/// This layout is distinct from `cabin-artifact`'s cache, where a
/// build keeps the upstream archive of a recipe under
/// `upstream/sha256/`.  Keeping it stable lets repeat runs - and the
/// hermetic test fixtures that pre-seed it - reuse a download.
fn cached_archive_path(archive_cache: &Path, hex: &str, format: UpstreamFormat) -> PathBuf {
    archive_cache
        .join("archives")
        .join("sha256")
        .join(format!("{hex}.{}", format.as_str()))
}

/// `Ok(true)` when a cached archive exists and hashes to
/// `expected_hex`; a missing file is a clean miss, any other read
/// failure surfaces.
fn archive_matches(path: &Path, expected_hex: &str) -> Result<bool, UpstreamStageError> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(source) => return Err(io_error("opening cached archive", path, source)),
    };
    let actual = cabin_core::hash::hash_reader(file)
        .map_err(|source| io_error("hashing cached archive at", path, source))?;
    Ok(actual == expected_hex)
}

#[cfg(test)]
mod tests {
    use assert_fs::prelude::*;

    use super::*;

    const MANIFEST: &str = r#"[package]
name = "cabin-ports/zlib"
version = "1.3.1"
license = "Zlib"
c-standard = "c11"

[package.upstream]
url = "https://ports.invalid/zlib-1.3.1.tar.gz"
checksum = "sha256:9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23"
format = "tar.gz"

[target.zlib]
type = "library"
sources = ["zlib.c"]
"#;
    const PIN: &str = "9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23";

    /// A cache miss under `CacheOnly` must fail before any network
    /// machinery runs: the fixture pins an RFC 2606 `.invalid` host,
    /// so an attempted download could only surface as a slow
    /// resolution error, never as this message.
    #[test]
    fn cache_only_staging_fails_on_a_cache_miss_without_downloading() {
        let dir = assert_fs::TempDir::new().unwrap();
        dir.child("port/cabin.toml").write_str(MANIFEST).unwrap();
        let err = stage_committed_package(
            &dir.path().join("port"),
            &dir.path().join("cache/ports"),
            &dir.path().join("registry"),
            ArchiveFetch::CacheOnly,
        )
        .unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("no cached archive for cabin-ports/zlib 1.3.1"),
            "{message}"
        );
        assert!(message.contains("downloads are disabled"), "{message}");
    }

    /// A staged registry is all a build needs: the recipe, and the
    /// upstream archive where a build that reads the registry looks.
    #[test]
    fn staging_publishes_the_recipe_and_carries_its_upstream_archive() {
        let dir = assert_fs::TempDir::new().unwrap();
        // The pin is never checked against these bytes' contents
        // here, only against their hash.
        let archive = b"upstream bytes";
        let hex = cabin_core::Checksum::of_bytes(archive).hex().to_owned();
        dir.child("port/cabin.toml")
            .write_str(&MANIFEST.replace(PIN, &hex))
            .unwrap();
        dir.child(format!("cache/archives/sha256/{hex}.tar.gz"))
            .write_binary(archive)
            .unwrap();
        let registry = dir.path().join("registry");
        let report = stage_committed_package(
            &dir.path().join("port"),
            &dir.path().join("cache"),
            &registry,
            ArchiveFetch::CacheOnly,
        )
        .unwrap();
        assert_eq!(report.name.as_str(), "cabin-ports/zlib");
        assert_eq!(
            fs::read(registry.join(format!("upstream/sha256/{hex}.tar.gz"))).unwrap(),
            archive
        );
        let index = fs::read_to_string(registry.join("packages/cabin-ports/zlib.json")).unwrap();
        assert!(index.contains(r#""type": "recipe""#), "{index}");
    }
}
