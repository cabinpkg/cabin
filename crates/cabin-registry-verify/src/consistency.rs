//! The consistency pass: the embedded manifest, parsed with the
//! workspace's real manifest parser, must reproduce the canonical
//! metadata the registry stored, and the archive bytes must hash to
//! the recorded checksum.
//!
//! Client-side publish derived the stored document via
//! `cabin_package::metadata::canonical_metadata` from this same
//! manifest; the verifier re-derives the document through that exact
//! seam and requires field-by-field JSON value equality (see
//! `check`), so a publisher cannot ship metadata (dependencies,
//! standards, build settings, ...) that the archive's manifest does
//! not back.  The manifest must also pass `cabin-package`'s
//! publishability rules - the real client cannot produce an archive
//! that violates them, and several of them (escaping source paths,
//! `[patch]` tables) never surface in the metadata document at all.
//!
//! The registry dependency-key grammar (canonical `<scope>/<name>`
//! keys in each dependency table) needs no
//! independent check here: the stored document already passed the
//! hosted publish path's key validation (`api/src/publish.rs`),
//! and the equality below forces the manifest-derived maps to match
//! it, so an archive whose manifest carries a bare dependency key can
//! only ever reject as `dependency_mismatch`.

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
    if cabin_package::validate::validate_publishable(&package).is_err()
        || package
            .display
            .check_files(|path| files.contains(path))
            .is_err()
    {
        return Ok(Err(Reason::ManifestInvalid));
    }

    // Every source a target explicitly declares must be present in
    // the archive as a regular file.  `cabin package` archives the
    // real source tree, so a declared source that is absent means the
    // package would extract but fail to build (the planner emits a
    // compile action for a file that is not there) - a verified
    // version consumers cannot build.  Header-only targets declare no
    // sources (the parser enforces it), so they check nothing.  A
    // recipe's sources are in the upstream archive: the upstream pass
    // holds the rebuilt tree to the same rule.
    if package.upstream.is_none() {
        for target in &package.targets {
            for source in target.declared_inputs() {
                match cabin_package::archive::source_entry(source) {
                    Some(path) if files.contains(&path) => {}
                    // A source path that does not reduce to a plain
                    // relative path cannot name an archive entry;
                    // `validate_publishable` already rejected escaping or
                    // absolute ones, so this is the archive missing it.
                    _ => return Ok(Err(Reason::MissingSource)),
                }
            }
        }
    }

    // Name, version, and archive bytes must agree with the listing
    // row the verdict will bind to.
    let row = [
        Reason::NameMismatch,
        Reason::VersionMismatch,
        Reason::ChecksumMismatch,
    ];
    let same = |reason| match reason {
        Reason::NameMismatch => package.name.as_str() == pending.name,
        Reason::VersionMismatch => package.version.to_string() == pending.version,
        _ => pending.checksum == *archive,
    };
    if let Some(reason) = first_difference(&row, same) {
        return Ok(Err(reason));
    }

    // Re-derive the entire canonical document through the exact seam
    // publish used and require field-level agreement (JSON value
    // equality).  Both sides serialize the same types with the same
    // omit-when-empty rules, so absence must match absence; a
    // different value, a missing field, or an extra field is a
    // rejection.  Textual canonicalization (key order, whitespace)
    // is not required - JSON object equality is key-based.  The
    // document's `source.path` embeds the packaging revision, which
    // `canonical_metadata` derives from the checksum it is handed; the
    // equality gate above pins that checksum to the archive bytes, so
    // an honest document compares equal without the listing's
    // `revision` being threaded in separately.
    // An archive holding both build scripts derives none: declaring
    // either is then a mismatch, and neither runs undeclared.
    let build_script = cabin_package::archive::build_script(files.iter().map(String::as_str))
        .ok()
        .flatten();
    let expected = serde_json::to_value(canonical_metadata(&package, archive, build_script))
        .expect("manifest-derived metadata always serializes");
    let expected = expected
        .as_object()
        .expect("canonical metadata serializes as an object");
    let mut keys: Vec<&str> = CHECK_ORDER.to_vec();
    for key in expected.keys().chain(stored.keys()).map(String::as_str) {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    if let Some(key) = first_difference(&keys, |key| expected.get(key) == stored.get(key)) {
        return Ok(Err(field_reason(key)));
    }

    Ok(Ok(package))
}

/// Fields with specific reason codes are compared first, in this
/// order, so a document that is wrong in several ways reports the
/// most specific code deterministically.
const CHECK_ORDER: &[&str] = &[
    "name",
    "version",
    "dependencies",
    "build-dependencies",
    "dev-dependencies",
    "language",
    "standards",
    "upstream",
    "checksum",
];

fn field_reason(key: &str) -> Reason {
    match key {
        "name" => Reason::NameMismatch,
        "version" => Reason::VersionMismatch,
        "dependencies" | "build-dependencies" | "dev-dependencies" => Reason::DependencyMismatch,
        "language" | "standards" => Reason::LanguageStandardMismatch,
        "upstream" => Reason::UpstreamMismatch,
        "checksum" => Reason::ChecksumMismatch,
        _ => Reason::MetadataMismatch,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specific_fields_map_to_their_reason_codes() {
        assert_eq!(field_reason("name"), Reason::NameMismatch);
        assert_eq!(field_reason("version"), Reason::VersionMismatch);
        for key in ["dependencies", "build-dependencies", "dev-dependencies"] {
            assert_eq!(field_reason(key), Reason::DependencyMismatch);
        }
        for key in ["language", "standards"] {
            assert_eq!(field_reason(key), Reason::LanguageStandardMismatch);
        }
        assert_eq!(field_reason("upstream"), Reason::UpstreamMismatch);
        assert_eq!(field_reason("checksum"), Reason::ChecksumMismatch);
        for key in [
            "schema",
            "features",
            "profiles",
            "toolchain",
            "build",
            "yanked",
            "source",
            "links",
        ] {
            assert_eq!(field_reason(key), Reason::MetadataMismatch, "key: {key}");
        }
    }
}
