use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Layout of an artifact cache rooted at a directory on disk.
///
/// The cache is checksum-addressed:
///
/// ```text
/// <root>/
///   archives/sha256/<hex>.zip
///   sources/sha256/<hex>/cabin.toml
///                       /...
///   upstream/sha256/<hex>.<format>
///   recipes/sha256/<hex>/cabin.toml
///                       /...
/// ```
///
/// No per-package or per-version directories appear at the top level,
/// which keeps reuse trivial: the same hash always maps to the same
/// archive and the same extracted source tree.  An archive that is a
/// recipe has its source tree under `recipes/`, rebuilt from the
/// upstream archive its manifest pins, which `upstream/` holds under
/// that archive's own digest.
#[derive(Debug, Clone)]
pub struct ArtifactCache {
    root: PathBuf,
}

impl ArtifactCache {
    /// Create a cache rooted at `root`.  The directory is not created on
    /// construction; the fetch path creates the leaf directories on
    /// demand.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Filesystem path for an archive identified by its `sha256` hex
    /// digest.
    pub fn archive_path(&self, hex: &str) -> PathBuf {
        self.root
            .join("archives")
            .join("sha256")
            .join(format!("{hex}.zip"))
    }

    /// Filesystem path for the extracted source tree of an archive
    /// identified by its `sha256` hex digest.
    pub fn source_dir(&self, hex: &str) -> PathBuf {
        self.root.join("sources").join("sha256").join(hex)
    }

    /// Filesystem path for the source tree rebuilt from the recipe
    /// archive with the `sha256` hex digest `hex`.
    pub fn recipe_dir(&self, hex: &str) -> PathBuf {
        self.root.join("recipes").join("sha256").join(hex)
    }

    /// Filesystem path for the upstream archive `upstream` pins.
    pub fn upstream_path(&self, upstream: &cabin_core::UpstreamProvenance) -> PathBuf {
        self.root.join(upstream_archive_path(upstream))
    }
}

/// Where an upstream archive lives below a cache root or a file
/// registry's root: `upstream/sha256/<hex>.<format>`.
#[must_use]
pub fn upstream_archive_path(upstream: &cabin_core::UpstreamProvenance) -> PathBuf {
    Path::new("upstream").join("sha256").join(format!(
        "{}.{}",
        upstream.checksum().hex(),
        upstream.format().as_str()
    ))
}

/// Sibling `<dir>.partial.<pid>.<n>` scratch directory used while
/// extracting a source tree before the atomic rename into place.
///
/// Unique to the call, so two builds of one cache entry that do not
/// take turns - on a file system without file locks - never write
/// into each other's half-built tree: each builds its own, and the
/// rename decides the winner.  The loser surfaces the rename failure
/// rather than silently adopting a tree it did not build.  A crashed
/// process leaves its scratch directory behind; a later one that comes
/// to the same name removes it before extracting.
pub fn partial_dir_sibling(dir: &Path) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let mut s: OsString = dir.as_os_str().to_owned();
    s.push(format!(
        ".partial.{}.{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    PathBuf::from(s)
}

/// Sibling `<source_dir>.ok` extraction-complete marker.  Kept as a
/// sibling of the source tree (not a file inside it) so an extracted
/// archive cannot forge the marker, and so `remove_dir_all` on the
/// source tree does not delete it - the caller removes it explicitly
/// before re-extracting.
pub fn extraction_marker_path(source_dir: &Path) -> PathBuf {
    let mut s: OsString = source_dir.as_os_str().to_owned();
    s.push(".ok");
    PathBuf::from(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_checksum_addressed() {
        let cache = ArtifactCache::new("/abs/cache");
        let hex = "deadbeef".to_string() + &"a".repeat(56);
        assert_eq!(
            cache.archive_path(&hex),
            PathBuf::from(format!("/abs/cache/archives/sha256/{hex}.zip"))
        );
        assert_eq!(
            cache.source_dir(&hex),
            PathBuf::from(format!("/abs/cache/sources/sha256/{hex}"))
        );
    }
}
