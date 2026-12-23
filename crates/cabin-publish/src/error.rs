use thiserror::Error;

use crate::lints::LintFinding;

/// Errors produced by the publish workflow.
///
/// `cabin publish` raises [`PublishError::DryRunRequired`] when it
/// has no destination: neither `--dry-run` (stage the package to a
/// directory without touching any registry) nor `--registry-dir`
/// (publish into a local file registry) is given and no HTTP index
/// is configured, or `--output-dir` is given without `--dry-run` or
/// `--registry-dir`.
#[derive(Debug, Error)]
pub enum PublishError {
    #[error(
        "`cabin publish` requires either `--registry-dir <DIR>` to publish to a local file registry, or `--dry-run` to stage without modifying any registry"
    )]
    DryRunRequired,

    /// The staged package carries a bare (unscoped) name.  Registry
    /// packages are always `<scope>/<name>`; bare names exist only in
    /// local manifests.  Raised before any lint, registry, or network
    /// work so the fix is the first thing the user sees.
    #[error(
        r#"registry packages must be named `<scope>/<name>`, but `{name}` is a bare name; in {manifest_path}, change
    name = "{name}"
to your claimed scope, e.g.
    name = "<scope>/{name}"
(local-only builds and path dependencies may keep bare names)"#
    )]
    BarePackageName { name: String, manifest_path: String },

    /// A `dependencies`, `dev-dependencies`, or `build-dependencies` key is not a scoped
    /// `<scope>/<name>` registry name (see
    /// [`crate::require_scoped_dependency_names`]).  Raised beside
    /// [`PublishError::BarePackageName`], before any registry or
    /// network work.
    #[error(
        "registry dependencies must use the canonical `<scope>/<name>` grammar (lowercase throughout), but `{name}` in [{table}] does not; in {manifest_path}, change the dependency key to the package's registry name (path dependencies may keep bare names)"
    )]
    InvalidDependencyName {
        table: &'static str,
        name: String,
        manifest_path: String,
    },

    /// The staged package declares no `[package] license`.  A local
    /// package may omit it; a published one may not (see
    /// [`crate::require_license`]).  Raised beside
    /// [`PublishError::BarePackageName`], before any registry or
    /// network work.
    #[error(
        r#"published packages must declare a license, but {manifest_path} declares none; add an SPDX license expression under `[package]`, e.g.
    license = "MIT OR Apache-2.0"
using identifiers exactly as listed at https://spdx.org/licenses/ (local-only builds and path dependencies may omit it)"#
    )]
    MissingLicense { manifest_path: String },

    /// A `cabin-ports` package declares no `[package.upstream]` (see
    /// [`crate::require_upstream_in_ports_scope`]).  Raised beside
    /// [`PublishError::BarePackageName`], before any registry or
    /// network work.
    #[error(
        "packages of the `cabin-ports` scope are foundation ports, published as the recipe for a pinned upstream archive, but `{name}` in {manifest_path} declares no `[package.upstream]`; declare the archive the port builds from, or publish the package under your own scope"
    )]
    PortWithoutUpstream { name: String, manifest_path: String },

    /// A package outside the `cabin-ports` scope declares
    /// `[package.upstream]` (see
    /// [`crate::require_upstream_in_ports_scope`]).  Raised beside
    /// [`PublishError::BarePackageName`], before any registry or
    /// network work.
    #[error(
        "only packages of the `cabin-ports` scope are published as the recipe for an upstream archive, but `{name}` in {manifest_path} declares `[package.upstream]`; remove the table and keep the sources in the package"
    )]
    UpstreamOutsidePorts { name: String, manifest_path: String },

    /// A dependency table has more entries than a registry accepts
    /// (see [`crate::require_metadata_limits`]).
    #[error(
        "[{table}] in {manifest_path} declares {count} registry dependencies; a published package may declare at most {max} per table",
        max = crate::MAX_DEPENDENCIES
    )]
    TooManyDependencies {
        table: &'static str,
        count: usize,
        manifest_path: String,
    },

    /// The canonical metadata document is larger than a registry
    /// accepts (see [`crate::require_metadata_limits`]).
    #[error(
        "the package metadata of {manifest_path} is {bytes} bytes; a registry accepts at most {max} (features, profiles, dependencies, and upstream copy tables are what it carries)",
        max = crate::MAX_METADATA_BYTES
    )]
    MetadataTooLarge { bytes: usize, manifest_path: String },

    /// A library of a port has an interface in `language`, but the
    /// consumer test that tests it from that language does not exist
    /// (see [`crate::generated_consumer`]).
    #[error(
        "`{port}` has no consumer test tests/{file}, which the {language} interface of {libraries} needs"
    )]
    MissingConsumerTest {
        port: String,
        file: &'static str,
        language: &'static str,
        libraries: String,
    },

    /// A port has a consumer test for a language none of its libraries
    /// has an interface in (see [`crate::generated_consumer`]).
    #[error(
        "tests/{file} is unused: no library `{port}` builds by default has a {language} interface"
    )]
    UnusedConsumerTest {
        port: String,
        file: &'static str,
        language: &'static str,
    },

    /// A verification record that cannot be read or written (see
    /// [`crate::VerificationRecord`]).
    #[error("verification record {path}")]
    RecordIo {
        path: String,
        #[source]
        source: std::io::Error,
    },

    /// A file that is not a verification record.  This and the errors
    /// below show no text of the record: code verification ran could
    /// have written it, and the log of an upload runs the workflow
    /// commands it prints.
    #[error("{path} is not a verification record (line {line}, column {column})")]
    RecordFormat {
        path: String,
        line: usize,
        column: usize,
    },

    /// `cabin publish --verified` given a record another version of
    /// Cabin wrote.
    #[error(
        "the record is not of this Cabin, {}; uploaded nothing",
        env!("CARGO_PKG_VERSION")
    )]
    RecordOfAnotherCabin,

    /// `cabin publish --verified` given the record of another run.
    #[error("the record is not of this {current}; uploaded nothing")]
    RecordOfAnotherRun { current: String },

    /// `cabin publish --verified` given a record that does not list a
    /// package it would upload.
    #[error("the record does not list `{package}`, so nothing verified it; uploaded nothing")]
    RecordLacks { package: String },

    /// `cabin publish --verified` given a record that verified other
    /// bytes, tests or dependencies than this process staged.
    #[error(
        "`{package}` has {what} {staged} here, not the one the record verified; uploaded nothing"
    )]
    RecordDiffers {
        package: String,
        what: &'static str,
        staged: String,
    },

    /// One or more rejecting standard-compatibility lints (PL1) failed
    /// the publish before any registry artifact or index write.
    #[error("{}", format_lint_errors(.0))]
    StandardCompatibility(Vec<LintFinding>),

    #[error(transparent)]
    Package(#[from] cabin_package::PackageError),

    #[error(transparent)]
    Registry(#[from] cabin_registry_file::RegistryError),
}

/// Render the rejecting lint findings as a single stderr message.
fn format_lint_errors(findings: &[LintFinding]) -> String {
    let mut message =
        String::from("standard-compatibility checks rejected this publish before any write:");
    for finding in findings {
        message.push_str("\n  - ");
        message.push_str(&finding.message);
    }
    message
}
