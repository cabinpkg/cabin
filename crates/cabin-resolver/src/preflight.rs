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
    for (name, reqs) in &input.root_dependencies {
        // A lazily loaded index records a package the registry does
        // not have as an entry without versions.  Verus has no model of
        // the maps; `a_package_is_unknown_without_any_version` covers it.
        let entry = lookup(input, index, name)?
            .filter(|entry| !entry.versions.is_empty() || !entry.unreadable.is_empty())
            .ok_or_else(|| ResolveError::UnknownPackage(name.as_str().to_owned()))?;

        // Local packages never come from the lockfile.
        if matches!(input.mode, ResolveMode::Locked) && !input.local_packages.contains_key(name) {
            let locked_entry = locked
                .get(name)
                .ok_or_else(|| ResolveError::LockfileMissingPackage(name.as_str().to_owned()))?;
            validate_locked_root_dependency(&input.root_name, name, locked_entry, entry, reqs)?;
            continue;
        }

        // A local package is never pinned by the lockfile.
        let pinned = locked
            .get(name)
            .filter(|_| !input.local_packages.contains_key(name));
        check_root_candidates(&input.root_name, name, entry, reqs, pinned)?;
    }

    for (name, features) in &input.root_features {
        // A name with no entry at all is the solver's to report.
        let Some(entry) = lookup(input, index, name)? else {
            continue;
        };
        let reqs = input.root_dependencies.get(name).map(Vec::as_slice);
        for feature in features {
            let admits = |version: &Version| all_admit(reqs.unwrap_or_default(), version);
            let unreadable_pin = locked.get(name).is_some_and(|pin| {
                let reason = entry.unreadable_pin(&pin.version, pin.checksum.as_ref());
                admits(&pin.version) && reason.is_some()
            });
            // The solver reports a feature that only an unreadable version
            // or pinned revision may declare, along with that one.  Verus
            // has no model of `semver` requirements, which decide here;
            // `a_feature_of_an_unreadable_pinned_revision_is_not_unknown`
            // and `needing_an_unreadable_version_fails_with_the_reason`
            // cover those two, and
            // `an_unreadable_version_out_of_range_declares_no_feature`
            // the requirement.
            let declared = feature == DEFAULT_FEATURE_KEY
                || unreadable_pin
                || entry.unreadable.keys().any(admits)
                || entry.versions.iter().any(|(version, meta)| {
                    admits(version) && meta.features.features.contains_key(feature)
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

/// Whether each of `reqs` admits `version` by itself.  Joined into one
/// requirement, one of them could ask for a pre-release on behalf of the
/// others.
///
/// Verus has no model of `semver` requirements;
/// `prerelease_must_satisfy_every_requirement_in_either_order` covers it.
fn all_admit(reqs: &[VersionReq], version: &Version) -> bool {
    reqs.iter().all(|req| req.matches(version))
}

/// The requirements that `origin` places on one dependency, for a
/// diagnostic.
pub(crate) fn constraints_of<'r>(
    origin: &PackageName,
    reqs: impl IntoIterator<Item = &'r VersionReq>,
) -> Vec<ResolverConstraint> {
    reqs.into_iter()
        .map(|req| ResolverConstraint {
            origin: origin.clone(),
            requirement: req.clone(),
        })
        .collect()
}

/// Run every `Locked`-mode check for a single root dependency:
/// the shared metadata checks (missing / checksum) of
/// [`validate_locked_metadata`], then the constraint check against
/// each of the root's requirements.  The provider checks every
/// transitive edge the same way before `PubGrub` sees its range.
///
/// Verus has no model of `semver` requirements;
/// `a_pin_that_one_root_requirement_rejects_is_not_kept` covers it.
fn validate_locked_root_dependency(
    root_name: &PackageName,
    name: &PackageName,
    locked: &LockedVersion,
    entry: &IndexEntry,
    reqs: &[VersionReq],
) -> Result<(), ResolveError> {
    validate_locked_metadata(name, locked, entry)?;
    let violated = reqs.iter().filter(|req| !req.matches(&locked.version));
    let constraints = constraints_of(root_name, violated);
    if constraints.is_empty() {
        return Ok(());
    }
    Err(ResolveError::LockedVersionViolatesConstraint {
        name: name.as_str().to_owned(),
        version: locked.version.to_string(),
        constraints,
    })
}

/// Confirm `reqs` all admit at least one version of `entry` that is not
/// yanked or that `locked` pins.  Reports the precise variant the
/// user can act on: `UnreadableVersion` if only versions this Cabin
/// cannot read would do, `NoMatchingVersion` if every version is out of
/// range, `AllMatchingVersionsYanked` if every matching version is
/// yanked and none is pinned.
///
/// The contract of [`selectable`] holds what is decided of one version.
/// Which versions match is for `semver`, over maps keyed by its versions,
/// and Verus has no model of either;
/// `a_root_requirement_without_a_candidate_says_why` covers that and which
/// error comes first, and `a_yank_leaves_a_locked_version_in_place` the pin.
fn check_root_candidates(
    root_name: &PackageName,
    name: &PackageName,
    entry: &IndexEntry,
    reqs: &[VersionReq],
    locked: Option<&LockedVersion>,
) -> Result<(), ResolveError> {
    let mut matching = entry
        .published()
        .filter(|(version, _)| all_admit(reqs, version))
        .peekable();
    let out_of_range = matching.peek().is_none();
    if matching.any(|(version, yanked)| {
        let pinned = locked.is_some_and(|pin| pin.version == *version);
        selectable(entry.versions.contains_key(version), yanked, pinned)
    }) {
        return Ok(());
    }
    if let Some((version, unreadable)) = entry.latest_unreadable(|v| all_admit(reqs, v)) {
        return Err(ResolveError::UnreadableVersion {
            name: name.as_str().to_owned(),
            version: version.to_string(),
            reason: unreadable.reason.clone(),
        });
    }
    if out_of_range {
        return Err(ResolveError::NoMatchingVersion {
            package: name.as_str().to_owned(),
            constraints: constraints_of(root_name, reqs),
        });
    }
    Err(ResolveError::AllMatchingVersionsYanked(
        name.as_str().to_owned(),
    ))
}
