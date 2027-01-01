use std::io;
use std::path::{Path, PathBuf};

use cabin_core::escape_control_chars as escape;
use thiserror::Error;

/// Errors produced by the artifact layer.
///
/// Messages are written to be useful as direct CLI output: they identify
/// the package by name + version where relevant, and the failure mode in
/// language a user can act on.
#[derive(Debug, Error)]
pub enum ArtifactError {
    #[error(
        "source archive for `{name} {version}` is not a file inside the registry root: {}",
        path.display()
    )]
    MissingArchive {
        name: String,
        version: String,
        path: PathBuf,
    },

    /// The digest the bytes do hash to is deliberately not reported: a
    /// local index chooses which file is hashed, and naming its digest
    /// would disclose it.
    #[error(
        "checksum mismatch for `{name} {version}`: the archive does not hash to sha256:{expected}"
    )]
    ChecksumMismatch {
        name: String,
        version: String,
        expected: String,
    },

    #[error("refusing to extract unsafe archive entry `{}`", escape(.0))]
    UnsafeArchiveEntry(String),

    #[error(
        "source archive does not contain the declared strip_prefix directory `{}`",
        escape(strip_prefix)
    )]
    MissingStripPrefix { strip_prefix: String },

    #[error("refusing to extract unsupported archive entry `{}`", escape(.0))]
    UnsupportedArchiveEntry(String),

    #[error(
        "refusing to extract archive entry `{}`: its path exceeds the {limit}-byte length limit",
        escape(path)
    )]
    ArchiveEntryPathTooLong { path: String, limit: usize },

    #[error("refusing to extract duplicate archive entry `{}`", escape(.0))]
    DuplicateArchiveEntry(String),

    #[error("refusing to extract archive entry `{}`: {reason}", escape(path))]
    AmbiguousArchiveEntry { path: String, reason: &'static str },

    #[error(
        "refusing to extract archive entry `{}`: `{}` cannot be both a regular file and a directory",
        escape(path),
        escape(conflict)
    )]
    ConflictingArchiveEntry { path: String, conflict: String },

    #[error(
        "refusing to extract archive entry `{}`: its header declares {expected} bytes but the archive holds {actual}",
        escape(path)
    )]
    ArchiveEntryTruncated {
        path: String,
        expected: u64,
        actual: u64,
    },

    #[error(
        "refusing to extract archive: decompressed stream exceeds the {cap}-byte cap derived from its compressed size (potential decompression bomb)"
    )]
    ArchiveStreamTooLarge { cap: u64 },

    #[error(
        "refusing to extract archive: tar headers and metadata records exceed the {limit}-byte limit"
    )]
    ArchiveMetadataTooLarge { limit: u64 },

    #[error(
        "refusing to extract archive: its {size}-byte size exceeds the {limit}-byte limit (its metadata would not fit in bounded memory)"
    )]
    ArchiveFileTooLarge { size: u64, limit: u64 },

    #[error(
        "refusing to extract archive: two central-directory entries share a name (a zip reader would keep only one, so which bytes land is ambiguous)"
    )]
    ArchiveDuplicateNames,

    #[error("refusing to extract archive: two central-directory entries share file data")]
    ArchiveOverlappingEntries,

    #[error("refusing to extract archive: it has a ZIP64 end record")]
    ArchiveZip64,

    #[error(
        "refusing to extract archive: reading its zip central directory takes more than {limit} bytes"
    )]
    ArchiveDirectoryTooLarge { limit: u64 },

    #[error(
        "refusing to extract archive entry `{}`: decompressed size exceeds the {limit}-byte per-entry limit (potential decompression bomb)",
        escape(path)
    )]
    ArchiveEntryTooLarge { path: String, limit: u64 },

    #[error(
        "refusing to extract archive: total decompressed size would exceed the {limit}-byte limit (potential decompression bomb)"
    )]
    ArchiveTooLarge { limit: u64 },

    #[error(
        "refusing to extract archive: entry count exceeds the {limit} limit (potential decompression bomb)"
    )]
    ArchiveTooManyEntries { limit: usize },

    #[error("refusing to extract archive: its entries make more than {limit} directories")]
    ArchiveTooManyDirectories { limit: usize },

    #[error("source archive for `{name} {version}` does not contain cabin.toml at its root")]
    MissingArchiveManifest { name: String, version: String },

    #[error(
        "source archive for `{name} {version}` contains package `{actual_name} {actual_version}`"
    )]
    ManifestMismatch {
        name: String,
        version: String,
        actual_name: String,
        actual_version: String,
    },

    #[error(
        "source archive for `{name} {version}` sets `{field} = {{ workspace = true }}`; a published manifest must declare its own values"
    )]
    ManifestInheritsField {
        name: String,
        version: String,
        field: &'static str,
    },

    #[error(
        "cannot fetch artifact for `{name} {version}` because --frozen was specified and the artifact is not cached"
    )]
    FrozenCacheMiss { name: String, version: String },

    /// The message leaves the cause to the CLI's error-chain rendering.
    #[error("failed to download source archive for `{name} {version}`")]
    Download {
        name: String,
        version: String,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },

    #[error(
        "the upstream archive of `{name} {version}` is neither cached nor in the registry directory, and this run may not download {}",
        escape(url)
    )]
    UpstreamUnavailable {
        name: String,
        version: String,
        url: String,
    },

    #[error("failed to download the upstream archive of `{name} {version}`")]
    UpstreamDownload {
        name: String,
        version: String,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },

    #[error(
        "the upstream archive of `{name} {version}` ({}) does not hash to sha256:{expected}, which its recipe pins",
        escape(url)
    )]
    UpstreamChecksumMismatch {
        name: String,
        version: String,
        url: String,
        expected: String,
    },

    #[error(
        "the index lists `{name} {version}` as a source archive, but its manifest declares `[package.upstream]`, which only a recipe does"
    )]
    RecipeAsArchive { name: String, version: String },

    #[error("failed to rebuild `{name} {version}` from its recipe")]
    Recipe {
        name: String,
        version: String,
        #[source]
        source: crate::recipe::RecipeError,
    },

    #[error(
        "refusing to use the cache through symlink `{}`; remove the link, or put the whole cache \
         elsewhere with `--cache-dir`, `CABIN_CACHE_DIR`, or `CABIN_CACHE_HOME`",
        escape(&path.display().to_string())
    )]
    LinkInCache { path: PathBuf },

    #[error("failed to read {}", escape(&path.display().to_string()))]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// The parser's message is kept as text rather than as a `#[source]`:
    /// tar and zip readers quote entry names in it, and a source would be
    /// re-appended verbatim by the CLI's error-chain rendering.
    #[error("failed to extract archive {}: {}", path.display(), escape(detail))]
    Extract { path: PathBuf, detail: String },

    /// `source` names the package in place of the file's path.
    #[error("failed to load a package's manifest: {source}")]
    Manifest {
        #[source]
        source: Box<cabin_manifest::ManifestError>,
    },
}

impl ArtifactError {
    /// The failure of a file operation on `path`, for `map_err`.
    pub(crate) fn io(path: &Path) -> impl Fn(io::Error) -> Self + Copy {
        move |source| Self::Io {
            path: path.to_path_buf(),
            source,
        }
    }

    /// [`ArtifactError::Manifest`] for the package or recipe `name
    /// version`.  The CLI shows the innermost error alone, and the file is
    /// in a directory that does not outlive the fetch.
    pub(crate) fn manifest(
        name: &cabin_core::PackageName,
        version: &semver::Version,
        source: cabin_manifest::ManifestError,
    ) -> Self {
        Self::Manifest {
            source: Box::new(source.located_at(format!("cabin.toml of {name} {version}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Archive authors control entry names; a name carrying terminal
    /// escapes or bidi controls must reach the terminal escaped.
    #[test]
    fn archive_entry_names_are_escaped_in_messages() {
        let hostile = "ok\u{1b}[31m\u{202e}evil";
        let errors = [
            ArtifactError::UnsafeArchiveEntry(hostile.into()),
            ArtifactError::MissingStripPrefix {
                strip_prefix: hostile.into(),
            },
            ArtifactError::UnsupportedArchiveEntry(hostile.into()),
            ArtifactError::ArchiveEntryPathTooLong {
                path: hostile.into(),
                limit: 1,
            },
            ArtifactError::DuplicateArchiveEntry(hostile.into()),
            ArtifactError::AmbiguousArchiveEntry {
                path: hostile.into(),
                reason: "it declares a size but holds no file data",
            },
            ArtifactError::ConflictingArchiveEntry {
                path: hostile.into(),
                conflict: hostile.into(),
            },
            ArtifactError::ArchiveEntryTruncated {
                path: hostile.into(),
                expected: 1,
                actual: 0,
            },
            ArtifactError::ArchiveEntryTooLarge {
                path: hostile.into(),
                limit: 1,
            },
            ArtifactError::Io {
                path: PathBuf::from(hostile),
                source: io::Error::other("disk"),
            },
            ArtifactError::Extract {
                path: PathBuf::from("pkg.zip"),
                detail: hostile.into(),
            },
        ];
        for err in errors {
            let message = err.to_string();
            assert!(
                !message.contains('\u{1b}') && !message.contains('\u{202e}'),
                "{message:?}"
            );
            assert!(
                message.contains("ok\\u{1b}[31m\\u{202e}evil"),
                "{message:?}"
            );
        }
    }
}
