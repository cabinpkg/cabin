//! The consistency pass: the embedded manifest, parsed with the
//! workspace's real manifest parser, must reproduce the canonical
//! metadata the registry stored, and the archive bytes must hash to
//! the recorded checksum.
//!
//! Client-side publish derived the stored document via
//! `cabin_package::metadata::canonical_metadata` from this same
//! manifest; the verifier re-derives the document through that exact
//! seam and requires the same JSON value (see `CHECKS`), so a publisher
//! cannot ship metadata (dependencies, standards, build settings, ...)
//! that the archive's manifest does not back.  The manifest must also
//! pass `cabin-package`'s publishability rules - the real client cannot
//! produce an archive that violates them, and several of them (escaping
//! source paths, `[patch]` tables) never surface in the metadata
//! document at all.
//!
//! The registry dependency-key grammar (canonical `<scope>/<name>`
//! keys in each dependency table) needs no
//! independent check here: the stored document already passed the
//! hosted publish path's key validation (`api/src/publish.rs`),
//! and the equality below forces the manifest-derived maps to match
//! it, so an archive whose package depends on a bare key rejects as
//! `dependency_mismatch`, if no earlier check rejects it.

use std::cell::LazyCell;

use cabin_package::metadata::canonical_metadata;

use crate::scan::Contents;
use crate::verdict::first_difference;
use crate::{PendingVersion, Reason, VerifyError};

/// Check the embedded manifest and the archive hash against the
/// listing entry.  `Ok(Err(reason))` is a rejection; `Ok(Ok(package))`
/// means every check passed and carries the parsed manifest.
///
/// # Errors
///
/// [`VerifyError::MalformedMetadata`] when the listing's metadata is
/// not a JSON object (the registry validated the document shape at
/// publish, so this is an infrastructure fault) - the version stays
/// pending.
pub(crate) fn check(
    manifest: &[u8],
    files: &Contents,
    pending: &PendingVersion,
    archive: &cabin_core::Checksum,
) -> Result<Result<cabin_core::Package, Reason>, VerifyError> {
    let stored = pending
        .metadata
        .as_object()
        .ok_or(VerifyError::MalformedMetadata("metadata object"))?;

    // The embedded manifest must parse as a publishable single
    // package under the same rules `cabin package` enforces before
    // archiving.  Publish normalizes `{ workspace = true }` markers
    // into resolved literals before archiving, so the archived
    // manifest is self-contained and the plain parse is the whole
    // job.
    let Ok(text) = std::str::from_utf8(manifest) else {
        return Ok(Err(Reason::ManifestInvalid));
    };
    let Ok(parsed) = cabin_manifest::parse_manifest_str(text) else {
        return Ok(Err(Reason::ManifestInvalid));
    };
    let Some(package) = parsed.package else {
        return Ok(Err(Reason::ManifestInvalid));
    };

    // The whole canonical document, derived through the exact seam that
    // publish used.  Both sides serialize the same types with the same
    // omit-when-empty rules, so absence must match absence.  Its
    // `source.path` embeds the packaging revision, which
    // `canonical_metadata` derives from the checksum it is handed.
    let expected = LazyCell::new(|| {
        // An archive holding both build scripts derives none: declaring
        // either is then a mismatch, and neither runs undeclared.
        let build_script = cabin_package::archive::build_script(files.iter().map(String::as_str))
            .ok()
            .flatten();
        serde_json::to_value(canonical_metadata(&package, archive, build_script))
            .expect("manifest-derived metadata always serializes")
    });
    let agrees = |(check, _)| match check {
        Check::Publishable => {
            cabin_package::validate::validate_publishable(&package).is_ok()
                && package
                    .display
                    .check_files(|path| files.contains(path))
                    .is_ok()
        }
        Check::DeclaredInputs => {
            package.upstream.is_some()
                || package
                    .targets
                    .iter()
                    .flat_map(cabin_core::Target::declared_inputs)
                    .all(|source| {
                        cabin_package::archive::source_entry(source)
                            .is_some_and(|path| files.contains(&path))
                    })
        }
        Check::Name => package.name.as_str() == pending.name,
        Check::Version => package.version.to_string() == pending.version,
        Check::Checksum => pending.checksum == *archive,
        Check::Field(key) => expected.get(key) == stored.get(key),
        Check::Document => expected.as_object() == Some(stored),
    };
    Ok(match first_difference(CHECKS, agrees) {
        Some((_, reason)) => Err(reason),
        None => Ok(package),
    })
}

/// What an archive has to agree on with its manifest and its listing.
#[derive(Clone, Copy)]
enum Check {
    /// The package keeps the rules of `validate_publishable`, as it has to
    /// for `cabin package`, and the files that it names for display are there.
    Publishable,
    /// Every source, and every header of the package itself, that a target
    /// declares for its build is a file of the archive: a version without
    /// one would extract and then fail to build where it is used.  A
    /// recipe's are in the tree that the upstream pass rebuilds, and that
    /// pass holds the tree to the same rule.
    DeclaredInputs,
    /// The listing row that the verdict will bind to.
    Name,
    Version,
    Checksum,
    /// One member of the stored document, or its absence.
    Field(&'static str),
    /// The stored document as a whole, with the members that only one
    /// side has.  The order of its keys does not matter.
    Document,
}

/// Every check of a parsed manifest, with the reason for which it refuses a
/// version.  The first one that fails decides, so the fields with a reason of
/// their own come before the document as a whole.  No check runs unless all
/// before it agreed: to derive the document from a package that is not
/// publishable can panic, and a publishable one declares no source outside
/// of the package.
const CHECKS: &[(Check, Reason)] = &[
    (Check::Publishable, Reason::ManifestInvalid),
    (Check::DeclaredInputs, Reason::MissingSource),
    (Check::Name, Reason::NameMismatch),
    (Check::Version, Reason::VersionMismatch),
    (Check::Checksum, Reason::ChecksumMismatch),
    (Check::Field("name"), Reason::NameMismatch),
    (Check::Field("version"), Reason::VersionMismatch),
    (Check::Field("dependencies"), Reason::DependencyMismatch),
    (
        Check::Field("build-dependencies"),
        Reason::DependencyMismatch,
    ),
    (Check::Field("dev-dependencies"), Reason::DependencyMismatch),
    (Check::Field("language"), Reason::LanguageStandardMismatch),
    (Check::Field("standards"), Reason::LanguageStandardMismatch),
    (Check::Field("upstream"), Reason::UpstreamMismatch),
    (Check::Field("checksum"), Reason::ChecksumMismatch),
    (Check::Document, Reason::MetadataMismatch),
];
