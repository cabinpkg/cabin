//! Root-dependency checks Cabin runs before invoking `PubGrub`.
//!
//! Two things happen here, in this order:
//!
//! 1. [`effective_locked`] applies the [`ResolveMode`] visibility
//!    rules to the caller-supplied lockfile map.
//! 2. [`preflight_root_dependencies`] walks the root's direct
//!    dependencies and emits the targeted [`ResolveError`]
//!    variants whose messages are sharper than a generic
//!    `PubGrub` derivation tree:
//! * `UnknownPackage`
//! * `NoMatchingVersion`
//! * `AllMatchingVersionsYanked`
//! * `LockfileMissingPackage`
//! * every `Locked*` variant except `LockedVersionLacksFeature`
//!   (raised by the provider) for the root's direct dependencies
//!   (via [`validate_locked_root_dependency`])
//! * `UnknownFeature` for a root feature request no in-range
//!   version declares.

use std::collections::BTreeMap;

use cabin_core::{DEFAULT_FEATURE_KEY, PackageName};
use cabin_index::{IndexEntry, PackageIndex};
use semver::{Version, VersionReq};

use crate::error::{ResolveError, ResolverConstraint};
use crate::input::{LockedVersion, ResolveInput, ResolveMode};
use crate::locked::{selectable, validate_locked_metadata};
use crate::provider::lookup;

/// Apply the [`ResolveMode`] visibility rules to the
/// caller-supplied locked map.  `UpdateAll` clears it; an
/// `UpdatePackage(name)` request drops only `name`.  The returned
/// map is the one the resolver sees.
pub(crate) fn effective_locked(input: &ResolveInput) -> BTreeMap<PackageName, LockedVersion> {
    match &input.mode {
        ResolveMode::UpdateAll => BTreeMap::new(),
        ResolveMode::UpdatePackage(name) => {
            let mut map = input.locked.clone();
            map.remove(name);
            map
        }
        ResolveMode::PreferLocked | ResolveMode::Locked => input.locked.clone(),
    }
}

/// Validate root dependencies before invoking `PubGrub`.
pub(crate) fn preflight_root_dependencies(
    input: &ResolveInput,
    index: &PackageIndex,
    locked: &BTreeMap<PackageName, LockedVersion>,
) -> Result<(), ResolveError> {
    for (name, req) in &input.root_dependencies {
        // A lazily loaded index records a package the registry does
        // not have as an entry without versions.
        let entry = lookup(input, index, name)?
            .filter(|entry| !entry.versions.is_empty())
            .ok_or_else(|| ResolveError::UnknownPackage(name.as_str().to_owned()))?;

        // Local packages never come from the lockfile.
        if matches!(input.mode, ResolveMode::Locked) && !input.local_packages.contains_key(name) {
            let locked_entry = locked
                .get(name)
                .ok_or_else(|| ResolveError::LockfileMissingPackage(name.as_str().to_owned()))?;
            validate_locked_root_dependency(&input.root_name, name, locked_entry, entry, req)?;
            continue;
        }

        // A local package is never pinned by the lockfile.
        let pinned = locked
            .get(name)
            .filter(|_| !input.local_packages.contains_key(name));
        check_root_candidates(&input.root_name, name, entry, req, pinned)?;
    }

    for (name, features) in &input.root_features {
        // A name with no entry at all is the solver's to report.
        let Some(entry) = lookup(input, index, name)? else {
            continue;
        };
        let req = input.root_dependencies.get(name);
        for feature in features {
            let declared = feature == DEFAULT_FEATURE_KEY
                || entry.versions.iter().any(|(version, meta)| {
                    req.is_none_or(|req| req.matches(version))
                        && meta.features.features.contains_key(feature)
                });
            if !declared {
                return Err(ResolveError::UnknownFeature {
                    package: name.as_str().to_owned(),
                    feature: feature.clone(),
                });
            }
        }
    }

    Ok(())
}

/// Run every `Locked`-mode check for a single root dependency:
/// the shared metadata checks (missing / checksum) of
/// [`validate_locked_metadata`], then the constraint check against
/// the root's [`VersionReq`].  The provider checks every transitive
/// edge the same way before `PubGrub` sees its range.
fn validate_locked_root_dependency(
    root_name: &PackageName,
    name: &PackageName,
    locked: &LockedVersion,
    entry: &IndexEntry,
    req: &VersionReq,
) -> Result<(), ResolveError> {
    validate_locked_metadata(name, locked, entry)?;
    if !req.matches(&locked.version) {
        return Err(ResolveError::LockedVersionViolatesConstraint {
            name: name.as_str().to_owned(),
            version: locked.version.to_string(),
            constraints: vec![ResolverConstraint {
                origin: root_name.clone(),
                requirement: req.clone(),
            }],
        });
    }
    Ok(())
}

/// Confirm `req` matches at least one version of `entry` that is not
/// yanked or that `locked` pins.  Reports the precise variant the
/// user can act on: `NoMatchingVersion` if every version is out of
/// range, `AllMatchingVersionsYanked` if every matching version is
/// yanked and none is pinned.
fn check_root_candidates(
    root_name: &PackageName,
    name: &PackageName,
    entry: &IndexEntry,
    req: &VersionReq,
    locked: Option<&LockedVersion>,
) -> Result<(), ResolveError> {
    let matching: Vec<(&Version, bool)> = entry
        .versions
        .iter()
        .filter(|(v, _)| req.matches(v))
        .map(|(v, meta)| (v, meta.yanked))
        .collect();
    if matching.is_empty() {
        return Err(ResolveError::NoMatchingVersion {
            package: name.as_str().to_owned(),
            constraints: vec![ResolverConstraint {
                origin: root_name.clone(),
                requirement: req.clone(),
            }],
        });
    }
    if !matching
        .iter()
        .any(|(v, yanked)| selectable(*yanked, locked.is_some_and(|pin| pin.version == **v)))
    {
        return Err(ResolveError::AllMatchingVersionsYanked(
            name.as_str().to_owned(),
        ));
    }
    Ok(())
}
