use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::error::ArtifactError;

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
///   index/<key>/
/// ```
///
/// No per-package or per-version directories appear at the top level,
/// which keeps reuse trivial: the same hash always maps to the same
/// archive and the same extracted source tree.  An archive that is a
/// recipe has its source tree under `recipes/`, rebuilt from the
/// upstream archive its manifest pins, which `upstream/` holds under
/// that archive's own digest.  `index/` belongs to `cabin-index-http`,
/// which saves the documents of an HTTP index there.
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

    /// The directory the cache is rooted at.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Refuse a symlink at any existing component, below the root, of
    /// `entry` or of the marker and lock files beside it: no entry is
    /// created, read, or written through one.  The root may be one.
    pub(crate) fn check_links(&self, entry: &Path) -> Result<(), ArtifactError> {
        for path in [
            entry.to_path_buf(),
            extraction_marker_path(entry),
            lock_path(entry),
        ] {
            match cabin_fs::first_symlink_below(&self.root, &path) {
                Ok(None) => {}
                Ok(Some(link)) => return Err(ArtifactError::LinkInCache { path: link }),
                Err(source) => return Err(ArtifactError::Io { path, source }),
            }
        }
        Ok(())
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

/// Sibling `<source_dir>.ok` extraction-complete marker.  Kept as a
/// sibling of the source tree (not a file inside it) so an extracted
/// archive cannot forge the marker, and so `remove_dir_all` on the
/// source tree does not delete it - the caller removes it explicitly
/// before re-extracting.
pub fn extraction_marker_path(source_dir: &Path) -> PathBuf {
    beside(source_dir, ".ok")
}

/// The file whose lock one process holds while it fills `entry`.
pub(crate) fn lock_path(entry: &Path) -> PathBuf {
    beside(entry, ".lock")
}

/// The sibling of `entry` whose name has `suffix` appended.  `entry` must
/// not end in a path separator.
pub(crate) fn beside(entry: &Path, suffix: &str) -> PathBuf {
    let mut path: OsString = entry.as_os_str().to_owned();
    path.push(suffix);
    PathBuf::from(path)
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
