use std::collections::BTreeSet;

use cabin_core::PackageName;
use miette::Diagnostic;
use thiserror::Error;

/// Errors produced by [`crate::resolve`].
///
/// Each variant carries the actionable user context (package
/// name, locked version, observed constraints, …) the
/// `cabin-diagnostics` layer renders through `miette`.  The
/// stable diagnostic code is
/// `cabin_diagnostics::code::RESOLVER_ERROR`;
/// per-variant `help` text complements the message body.
#[non_exhaustive]
#[derive(Debug, Error, Diagnostic)]
pub enum ResolveError {
    #[error("package {0:?} was not found in index")]
    #[diagnostic(
        code(cabin::resolver::error),
        help(
            "check the package name, and verify that the registry in use has it: the one `--index-path` or `--index-url` names where the command takes them, else `[registry]` in the config, else the default registry"
        )
    )]
    UnknownPackage(String),

    #[error(
        "the cached manifest of `{name}` {version} and the selected index entry disagree on {section}"
    )]
    #[diagnostic(
        code(cabin::resolver::error),
        help(
            "try `cabin build --locked` with the same packages, features and index in an empty `--cache-dir`, then inspect that cache. If they still disagree, the index or package needs correction"
        )
    )]
    RegistryManifestMismatch {
        name: PackageName,
        version: semver::Version,
        section: &'static str,
    },

    #[error(
        "no version of {package:?} satisfies the following constraints: {}",
        format_constraints(.constraints)
    )]
    #[diagnostic(
        code(cabin::resolver::error),
        help(
            "relax the version requirement, publish a version that satisfies it, or update other dependencies whose constraints are tighter than necessary"
        )
    )]
    NoMatchingVersion {
        package: String,
        constraints: Vec<ResolverConstraint>,
    },

    #[error(
        "no version of {package:?} that satisfies the dependency requirement declares feature {feature:?}"
    )]
    #[diagnostic(
        code(cabin::resolver::error),
        help(
            "check the feature name against the package's `[features]` table, or relax the version requirement so a version declaring it is in range"
        )
    )]
    UnknownFeature { package: String, feature: String },

    #[error(
        "a dependency names {0:?}, the name Cabin reserves for a pure workspace's resolution root"
    )]
    #[diagnostic(
        code(cabin::resolver::error),
        help("a package by this name cannot be resolved inside a pure workspace")
    )]
    ReservedRootName(String),

    /// The resolver needs these packages' index metadata, which a
    /// lazily loaded index ([`crate::ResolveInput::lazy_index`]) has
    /// not fetched yet: every such package the solve reached.  The
    /// caller fetches them and resolves again; it never reaches users.
    #[error("index metadata for packages {0:?} has not been loaded")]
    #[diagnostic(code(cabin::resolver::error))]
    MetadataNeeded(BTreeSet<PackageName>),

    #[error(
        "resolving {package:?} needs more than {limit} separate version intervals: published pre-releases that a requirement rejects split its range, and every requirer and requested feature keeps a copy"
    )]
    #[diagnostic(
        code(cabin::resolver::error),
        help(
            "request fewer features of the package, or name a pre-release range that the published pre-releases fall in"
        )
    )]
    TooManySplitRanges { package: String, limit: usize },

    #[error("all matching versions of {0:?} are yanked")]
    #[diagnostic(
        code(cabin::resolver::error),
        help(
            "loosen the version requirement so a non-yanked release is in range, or contact the package maintainer to republish"
        )
    )]
    AllMatchingVersionsYanked(String),

    #[error("dependency resolution failed for {package:?}:\n{detail}")]
    #[diagnostic(
        code(cabin::resolver::error),
        help(
            "review the listed version requirements; loosening or aligning them usually resolves the conflict"
        )
    )]
    Conflict { package: String, detail: String },

    #[error("cabin.lock has no entry for required package {0:?}")]
    #[diagnostic(
        code(cabin::resolver::error),
        help(
            "refresh the lockfile without `--locked` or `--frozen` using a command that selects this package, such as `cabin resolve` or `cabin test`"
        )
    )]
    LockfileMissingPackage(String),

    #[error("locked package {name:?} {version} is not present in the index")]
    #[diagnostic(
        code(cabin::resolver::error),
        help(
            "run `cabin update` to refresh the lockfile, or restore the missing version in the index"
        )
    )]
    LockedVersionMissing { name: String, version: String },

    #[error(
        "locked version of {name:?} ({version}) does not satisfy the current constraint(s): {}",
        format_constraints(.constraints)
    )]
    #[diagnostic(
        code(cabin::resolver::error),
        help(
            "run `cabin update` to refresh the lockfile, or loosen the constraint so the locked version still applies"
        )
    )]
    LockedVersionViolatesConstraint {
        name: String,
        version: String,
        constraints: Vec<ResolverConstraint>,
    },

    #[error("locked package {name:?} {version} does not declare the requested feature {feature:?}")]
    #[diagnostic(
        code(cabin::resolver::error),
        help(
            "run `cabin update` so resolution can pick a version that declares the feature, or stop requesting it"
        )
    )]
    LockedVersionLacksFeature {
        name: String,
        version: String,
        feature: String,
    },

    #[error(
        "checksum mismatch for locked package {name:?} {version}: the lockfile pins {expected:?} but no packaging revision of that version in the index carries it (the current revision is {actual:?})"
    )]
    #[diagnostic(
        code(cabin::resolver::error),
        help(
            "investigate the source-archive change before continuing; run `cabin update` only after confirming the index entry is the intended one"
        )
    )]
    LockedChecksumMismatch {
        name: String,
        version: String,
        expected: String,
        actual: String,
    },

    #[error(
        "locked package {name:?} {version} has no checksum, so it pins no packaging revision of the version in the index"
    )]
    #[diagnostic(
        code(cabin::resolver::error),
        help("run `cabin resolve` to re-lock the package with its revision checksum")
    )]
    LockedChecksumMissing { name: String, version: String },

    #[error("unsupported version requirement for package {package:?}: {requirement}")]
    #[diagnostic(
        code(cabin::resolver::error),
        help("update Cabin or use a version requirement syntax supported by this release")
    )]
    UnsupportedVersionRequirement {
        package: String,
        requirement: String,
    },

    #[error(
        "native library {links:?} is claimed by multiple packages in the dependency graph: {}",
        format_claimants(.claimants)
    )]
    #[diagnostic(
        code(cabin::resolver::error),
        help(
            "keep one claimant per context (program or build tools) for each `links` identity. Even private dependencies can cause duplicate symbols at link time. Drop or replace conflicting dependencies. If they are optional, enable only one at a time"
        )
    )]
    LinksCollision {
        links: String,
        /// Every claimant of `links`, sorted by package, version,
        /// then target, so the rendered list is deterministic.
        claimants: Vec<crate::input::LinksClaim>,
    },
}
/// One constraint observed by the resolver, carrying the requirement and
/// the package that imposed it.  Surfaced inside
/// [`ResolveError::NoMatchingVersion`] and
/// [`ResolveError::LockedVersionViolatesConstraint`] so the user can see
/// *why* nothing matched.
#[derive(Debug, Clone)]
pub struct ResolverConstraint {
    pub origin: PackageName,
    pub requirement: semver::VersionReq,
}

fn format_constraints(constraints: &[ResolverConstraint]) -> String {
    let mut parts: Vec<String> = constraints
        .iter()
        .map(|c| format!("{} requires {}", c.origin.as_str(), c.requirement))
        .collect();
    parts.sort();
    parts.join("; ")
}

/// `miniz v3.1.2 (target `miniz`); zlib v1.3.1 (target `z`)` - the
/// claimant list of [`ResolveError::LinksCollision`].  The variant
/// stores claimants pre-sorted; rendering preserves that order.
fn format_claimants(claimants: &[crate::input::LinksClaim]) -> String {
    claimants
        .iter()
        .map(|c| {
            format!(
                "{} v{} (target `{}`)",
                c.package.as_str(),
                c.version,
                c.target
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}
