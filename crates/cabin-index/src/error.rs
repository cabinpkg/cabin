use std::io;
use std::path::PathBuf;

use cabin_core::escape_control_chars;
use thiserror::Error;

/// Errors produced while loading a local JSON package index.
#[derive(Debug, Error)]
pub enum IndexError {
    #[error("failed to read index entry {path}", path = path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// serde quotes the offending key, so a registry chooses part of this
    /// text; it is escaped and deliberately not a `#[source]` - see
    /// [`escape_control_chars`].
    #[error(
        "failed to parse index entry {path}: {detail}",
        path = path.display(),
        detail = escape_control_chars(&error.to_string()),
    )]
    Json {
        path: PathBuf,
        error: serde_json::Error,
    },

    #[error(
        "index file {path} declares package {declared:?} but the filename stem is {expected:?}",
        path = path.display()
    )]
    NameMismatch {
        path: PathBuf,
        declared: String,
        /// The name the entry was expected to declare.  For the file
        /// loader this is the filename stem; for the HTTP fetcher it
        /// is the requested package name.  Kept transport-neutral so
        /// the HTTP caller does not carry file-loader vocabulary.
        expected: String,
    },

    #[error(
        "index entry {path} uses unsupported schema version {schema}; only schemas 1 and 2 are supported",
        path = path.display()
    )]
    UnsupportedSchema { path: PathBuf, schema: u32 },

    #[error("index path {path} is not a directory", path = path.display())]
    NotADirectory { path: PathBuf },

    #[error("invalid index entry for package {package:?}: version {value:?} is not valid SemVer")]
    InvalidVersion {
        package: String,
        value: String,
        #[source]
        source: semver::Error,
    },

    #[error(
        "invalid index entry for package {package:?}: version {value:?} carries build metadata; registry versions are plain upstream versions, and packaging corrections are published as revisions of the same version"
    )]
    VersionBuildMetadata { package: String, value: String },

    #[error("invalid index entry for package {package:?} version {version}: {message}")]
    InvalidRevision {
        package: String,
        version: String,
        message: String,
    },

    #[error(
        "invalid index entry for package {package:?} version {version}: dependency {dep:?} declares a compiler-conditioned `target` ({condition:?}); compiler identity is detected from the local toolchain, so index dependency gates must stay platform-only"
    )]
    CompilerConditionedDependency {
        package: String,
        version: String,
        dep: String,
        condition: String,
    },

    #[error(
        "invalid index entry for package {package:?} version {version}: dependency {dep:?} tests a feature in `target` ({condition:?}). Index dependency gates must stay platform-only"
    )]
    FeatureConditionedDependency {
        package: String,
        version: String,
        dep: String,
        condition: String,
    },

    #[error(
        "invalid index entry for package {package:?} version {version}: dependency {dep:?} has invalid requirement {requirement:?}"
    )]
    InvalidRequirement {
        package: String,
        version: String,
        dep: String,
        requirement: String,
        #[source]
        source: semver::Error,
    },

    #[error("invalid index entry for package {package:?}: {message}")]
    InvalidPackageName { package: String, message: String },

    #[error(
        "unsupported source type {value:?} for package {package:?} version {version}; this Cabin reads `archive` and `recipe` sources"
    )]
    UnsupportedSourceType {
        package: String,
        version: String,
        value: String,
    },

    #[error(
        "unsupported source format {value:?} for package {package:?} version {version}; only `zip` is currently supported"
    )]
    UnsupportedSourceFormat {
        package: String,
        version: String,
        value: String,
    },

    #[error(
        "`source.path` of package {package:?} version {version} names a network location or a device: {path:?}; a local index names local or relative paths"
    )]
    NetworkSourcePath {
        package: String,
        version: String,
        path: String,
    },

    #[error("missing `source.path` for package {package:?} version {version}")]
    MissingSourcePath { package: String, version: String },

    #[error("invalid `links` entry for package {package:?} version {version}: {message}")]
    InvalidLinks {
        package: String,
        version: String,
        message: String,
    },

    #[error("invalid `features` for package {package:?} version {version}: {message}")]
    InvalidFeatures {
        package: String,
        version: String,
        message: String,
    },

    #[error(
        "invalid file registry at {}: {message}", path.display()
    )]
    InvalidRegistryConfig { path: PathBuf, message: String },
}
