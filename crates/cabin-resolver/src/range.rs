//! Conversion from `semver::VersionReq` to `PubGrub`'s
//! [`Ranges<semver::Version>`].
//!
//! `PubGrub` reasons about version sets via the
//! [`VersionSet`](pubgrub::VersionSet) trait, which on
//! [`Ranges`] expects mathematical intervals.  Cabin's manifest
//! and index syntax is `semver::VersionReq`, a conjunction of
//! `Comparator`s.  This module translates each comparator into
//! the equivalent interval on the totally-ordered
//! `semver::Version` space and intersects them.  The result agrees
//! with `VersionReq::matches` on releases. Pre-releases also need
//! the provider's per-requirement check below.
//!
//! ## Pre-release boundary
//!
//! `semver::VersionReq::matches` excludes pre-release versions
//! unless one of the comparators carries the same
//! `major.minor.patch` with a non-empty `pre` tag - a filter
//! that does not map cleanly onto the [`Ranges`] interval
//! algebra.  The ranges produced here describe the *numeric*
//! interval; the provider applies the pre-release rule, dropping
//! from each requirement's range the published pre-releases that
//! requirement rejects (`provider::without_rejected_prereleases`)
//! and filtering candidates (`provider::candidate_admits_prerelease`).
//!
//! ## Build-metadata boundary
//!
//! `matches` ignores build metadata, but `semver::Version`'s total
//! order does not: `1.2.3+meta` sorts strictly above `1.2.3`.  A
//! comparator boundary that falls exactly on a full version must
//! therefore extend past that version's build-metadata variants -
//! otherwise `=1.2.3` would exclude `1.2.3+meta` and `>1.2.3` would
//! include it, disagreeing with `matches`.  Boundary comparators use
//! the [`just_above_all_builds`] successor as their bound. A release's
//! successor carries a marker only when the requirement does not opt
//! into pre-releases at that successor. Otherwise the marker would
//! move the bound past the first pre-release and could hide the
//! explicit opt-in when the ranges intersect.

use cabin_core::version_req::{Edge, Span, allowed};
use pubgrub::Ranges;
use semver::{BuildMetadata, Comparator, Prerelease, Version, VersionReq};
use vstd::prelude::*;

/// Build a [`Version`] from its parts using the empty build-metadata tag.
fn version(major: u64, minor: u64, patch: u64, pre: Prerelease) -> Version {
    Version {
        major,
        minor,
        patch,
        pre,
        build: BuildMetadata::EMPTY,
    }
}

/// Build metadata carried by synthetic boundary versions produced by
/// [`just_above_all_builds`].  Comparator-derived bounds always have
/// empty build metadata (a [`Comparator`] has no build field), so a
/// non-empty tag unambiguously marks a bound as synthetic - the
/// pre-release candidate filter must ignore such bounds (see
/// `provider::range_admits_prerelease_of`).
pub(crate) const SYNTHETIC_BOUND_BUILD: &str = "0";

verus! {

type Release = (u64, u64, u64);

// The final field is semver's Prerelease::is_empty result. Preserve
// partial versions and untagged comparators until the verified lookup.
type ComparatorParts = (u64, Option<u64>, Option<u64>, bool);

/// A partial strict lower bound reaches the next series, and a
/// partial caret includes its first triple without comparing tags.
/// Only another comparator in this requirement can opt in there.
fn partial_prerelease(
    release: Release, lower: bool, greater: bool, caret: bool, parts: &[ComparatorParts],
) -> (include: bool)
    ensures
        include <==> lower && (greater || caret)
            && parts@.contains((release.0, Some(release.1), Some(release.2), false)),
{
    let tagged = (release.0, Some(release.1), Some(release.2), false);
    lower && (greater || caret) && parts.contains(&tagged)
}

/// Advance past every build of a release. Mark the boundary only if
/// no comparator in this requirement names a pre-release there.
fn release_successor(
    major: u64, minor: u64, patch: u64, parts: &[ComparatorParts],
) -> (bound: Option<(Release, bool)>)
    ensures
        bound.is_none() <==> major == u64::MAX && minor == u64::MAX && patch == u64::MAX,
        bound matches Some((next, mark)) ==> {
            &&& mark == !parts@.contains((next.0, Some(next.1), Some(next.2), false))
            &&& if patch < u64::MAX {
                next == (major, minor, (patch + 1) as u64)
            } else if minor < u64::MAX {
                next == (major, (minor + 1) as u64, 0)
            } else {
                next == ((major + 1) as u64, 0, 0)
            }
        },
{
    let next = match patch.checked_add(1) {
        Some(patch) => (major, minor, patch),
        None => match minor.checked_add(1) {
            Some(minor) => (major, minor, 0),
            None => (major.checked_add(1)?, 0, 0),
        },
    };
    let tagged = (next.0, Some(next.1), Some(next.2), false);
    Some((next, !parts.contains(&tagged)))
}

} // verus!

/// `semver::VersionReq::matches` ignores build metadata, so a
/// requirement boundary that falls exactly on a full version `V` must
/// treat `V+anything` like `V`.  The interval algebra cannot express
/// "V and its builds" with `V` itself as a bound (builds sort strictly
/// above the bare version), so boundary comparators use this
/// successor instead:
///
/// - for a pre-release `I.J.K-pre`, the successor is `I.J.K-pre.0` -
///   the smallest extension of the same tag.  It carries no marker:
///   it is itself a comparator-adjacent pre-release boundary, and the
///   pre-release candidate filter must keep honoring it;
/// - for a release `I.J.K`, the first pre-release of the next triple
///   is `I.J.(K+1)-0`, carrying at the `u64` ceiling. Add the
///   [`SYNTHETIC_BOUND_BUILD`] marker only when the requirement
///   rejects all pre-releases of that triple.
///
/// Returns `None` when no representable successor exists
/// (`MAX.MAX.MAX`): nothing but its own builds sorts above it.
fn just_above_all_builds(v: &Version, parts: &[ComparatorParts]) -> Option<Version> {
    if !v.pre.is_empty() {
        let pre = Prerelease::new(&format!("{}.0", v.pre))
            .expect("appending `.0` to a valid pre-release tag stays valid");
        return Some(Version {
            major: v.major,
            minor: v.minor,
            patch: v.patch,
            pre,
            build: BuildMetadata::EMPTY,
        });
    }
    let ((major, minor, patch), mark) = release_successor(v.major, v.minor, v.patch, parts)?;
    let build = if mark {
        BuildMetadata::new(SYNTHETIC_BOUND_BUILD)
            .expect("the synthetic bound tag is valid build metadata")
    } else {
        BuildMetadata::EMPTY
    };
    let zero = Prerelease::new("0").expect("`0` is a valid pre-release tag");
    Some(Version {
        major,
        minor,
        patch,
        pre: zero,
        build,
    })
}

/// Failure produced when a [`VersionReq`] uses a comparator
/// operator this build of `cabin-resolver` does not know how to
/// translate into a [`Ranges<Version>`].
///
/// The root path maps it onto
/// [`crate::error::ResolveError::UnsupportedVersionRequirement`]; on a
/// transitive edge it makes the parent version unavailable
/// (`provider::edge_range`).
#[derive(Debug)]
pub(crate) struct RangeConversionError {
    /// Textual form of the requirement that failed to convert,
    /// captured eagerly so the error message stays readable even
    /// after the source [`VersionReq`] is dropped.
    pub(crate) requirement: String,
}

/// Convert a [`VersionReq`] into the [`Ranges<Version>`] that
/// represents the same numeric interval (pre-release rule
/// excluded - see module docs).
///
/// A requirement without comparators (`*`, `VersionReq::default()`)
/// maps to [`Ranges::full`].  Returns [`RangeConversionError`] when any
/// comparator uses an operator this resolver build cannot
/// translate (see [`comparator_to_range`]).
pub(crate) fn req_to_range(req: &VersionReq) -> Result<Ranges<Version>, RangeConversionError> {
    if req.comparators.is_empty() {
        return Ok(Ranges::full());
    }
    // Verus has no specification for semver's Prerelease. Pass the
    // components and emptiness of each tag through unchanged. The range
    // tests compare this boundary with VersionReq::matches.
    let parts: Vec<_> = req
        .comparators
        .iter()
        .map(|c| (c.major, c.minor, c.patch, c.pre.is_empty()))
        .collect();
    let mut range = Ranges::full();
    for cmp in &req.comparators {
        let cmp_range = comparator_to_range(cmp, &parts).ok_or_else(|| RangeConversionError {
            requirement: req.to_string(),
        })?;
        range = range.intersection(&cmp_range);
    }
    Ok(range)
}

/// Convert one [`Comparator`] into its [`Ranges<Version>`] form.
///
/// The translations follow the [`semver::Op`] documentation -
/// the same source of truth as `semver::VersionReq::matches`.
/// Partial versions (e.g. `=I.J`) widen to the closed-open
/// interval `[I.J.0, I.(J+1).0)`, matching semver's documented
/// equivalences.
///
/// Returns `None` for an operator that [`allowed`] does not know.
/// Falling back to [`Ranges::full`] would silently widen the
/// constraint into an unconstrained dependency.  The caller
/// surfaces the `None` as a [`RangeConversionError`] instead.
fn comparator_to_range(cmp: &Comparator, parts: &[ComparatorParts]) -> Option<Ranges<Version>> {
    // `None` past the last version there can be.
    // allowed supplies Release as a lower edge only for a partial
    // comparator. Verus has no model of semver::Op or Prerelease.
    // Pass the operator tests directly and use SemVer's first tag
    // for an opted-in floor. The provider still checks every published
    // pre-release against the complete requirement.
    let bound = |edge, lower| match edge {
        Edge::Release(major, minor, patch) => {
            let pre = if partial_prerelease(
                (major, minor, patch),
                lower,
                cmp.op == semver::Op::Greater,
                cmp.op == semver::Op::Caret,
                parts,
            ) {
                Prerelease::new("0").expect("`0` is a valid pre-release tag")
            } else {
                Prerelease::EMPTY
            };
            Some(version(major, minor, patch, pre))
        }
        Edge::Named(major, minor, patch) => Some(version(major, minor, patch, cmp.pre.clone())),
        Edge::Past(major, minor, patch) => {
            just_above_all_builds(&version(major, minor, patch, cmp.pre.clone()), parts)
        }
    };
    let from = |low| bound(low, true).map_or_else(Ranges::empty, Ranges::higher_than);
    let below = |high| bound(high, false).map_or_else(Ranges::full, Ranges::strictly_lower_than);
    Some(match allowed(cmp)? {
        Span::All => Ranges::full(),
        Span::Nothing => Ranges::empty(),
        Span::From(low) => from(low),
        Span::Below(high) => below(high),
        Span::Between(low, high) => from(low).intersection(&below(high)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use semver::Op;

    fn req(s: &str) -> VersionReq {
        VersionReq::parse(s).unwrap()
    }

    fn ver(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    /// The translated range and `semver::VersionReq::matches`
    /// must agree on every version listed here, modulo the
    /// pre-release rule (which is enforced by the candidate
    /// filter, not the range).
    fn assert_matches(req_str: &str, samples: &[(&str, bool)]) {
        let parsed = req(req_str);
        let range = req_to_range(&parsed).expect("supported requirement converts");
        for (sample, expected) in samples {
            let v = ver(sample);
            assert_eq!(
                range.contains(&v),
                *expected,
                "range mismatch for `{req_str}` against `{sample}`: \
                 range={range}",
            );
        }
    }

    #[test]
    fn caret_full_version() {
        assert_matches(
            "^1.2.3",
            &[
                ("1.2.3", true),
                ("1.2.4", true),
                ("1.9.0", true),
                ("2.0.0", false),
                ("1.2.2", false),
                ("0.9.9", false),
            ],
        );
    }

    #[test]
    fn caret_zero_major() {
        assert_matches(
            "^0.1.3",
            &[
                ("0.1.3", true),
                ("0.1.9", true),
                ("0.2.0", false),
                ("0.1.2", false),
            ],
        );
    }

    #[test]
    fn caret_zero_major_and_minor() {
        assert_matches(
            "^0.0.3",
            &[("0.0.3", true), ("0.0.4", false), ("0.0.2", false)],
        );
    }

    #[test]
    fn caret_minor_at_u64_ceiling_carries_to_next_major() {
        // `^0.MAX.0` ≡ `>=0.MAX.0, <1.0.0`: the saturated minor
        // carries into the next major instead of collapsing the
        // interval to the empty range a bare bump would produce.
        let max = u64::MAX;
        assert_matches(
            &format!("^0.{max}.0"),
            &[
                (&format!("0.{max}.0"), true),
                (&format!("0.{max}.99"), true),
                ("1.0.0", false),
            ],
        );
    }

    #[test]
    fn caret_patch_at_u64_ceiling_carries_to_next_minor() {
        // `^0.0.MAX` ≡ `>=0.0.MAX, <0.1.0`.
        let max = u64::MAX;
        assert_matches(
            &format!("^0.0.{max}"),
            &[(&format!("0.0.{max}"), true), ("0.1.0", false)],
        );
    }

    #[test]
    fn caret_major_at_u64_ceiling_is_unbounded_above() {
        // `^MAX.J.K` has no representable upper bound, so the range
        // stays open above (every version `>= MAX.J.K`) rather than
        // collapsing to the empty interval saturation would give.
        let max = u64::MAX;
        assert_matches(
            &format!("^{max}.5.7"),
            &[
                (&format!("{max}.5.7"), true),
                (&format!("{max}.9.9"), true),
                (&format!("{max}.5.6"), false),
            ],
        );
    }

    #[test]
    fn exact_partial_at_u64_ceiling_is_unbounded_above() {
        // `=MAX` / `=MAX.MAX` have no representable upper bound, so
        // they stay open above rather than collapsing to empty.
        let max = u64::MAX;
        assert_matches(
            &format!("={max}"),
            &[
                (&format!("{max}.0.0"), true),
                (&format!("{max}.9.9"), true),
                ("1.0.0", false),
            ],
        );
        assert_matches(
            &format!("=1.{max}"),
            &[
                (&format!("1.{max}.0"), true),
                (&format!("1.{max}.{max}"), true),
                ("2.0.0", false),
            ],
        );
    }

    #[test]
    fn wildcard_at_u64_ceiling_is_unbounded_above() {
        // `MAX.*` matches the whole MAX major series, open above.
        let max = u64::MAX;
        assert_matches(
            &format!("{max}.*"),
            &[(&format!("{max}.0.0"), true), (&format!("{max}.9.9"), true)],
        );
    }

    #[test]
    fn greater_partial_at_u64_ceiling_carries_or_empties() {
        // `>1.MAX` carries to `>= 2.0.0`; `>MAX` matches nothing.
        let max = u64::MAX;
        assert_matches(
            &format!(">1.{max}"),
            &[("2.0.0", true), (&format!("1.{max}.{max}"), false)],
        );
        assert_matches(
            &format!(">{max}"),
            &[(&format!("{max}.{max}.{max}"), false), ("1.0.0", false)],
        );
    }

    #[test]
    fn less_eq_partial_at_u64_ceiling_carries_or_fulls() {
        // `<=1.MAX` carries to `< 2.0.0`; `<=MAX` admits everything.
        let max = u64::MAX;
        assert_matches(
            &format!("<=1.{max}"),
            &[(&format!("1.{max}.{max}"), true), ("2.0.0", false)],
        );
        assert_matches(
            &format!("<={max}"),
            &[("0.0.0", true), (&format!("{max}.{max}.{max}"), true)],
        );
    }

    #[test]
    fn tilde_minor_at_u64_ceiling_carries_to_next_major() {
        // `~1.MAX.3` carries to `< 2.0.0` instead of an empty range.
        let max = u64::MAX;
        assert_matches(
            &format!("~1.{max}.3"),
            &[
                (&format!("1.{max}.3"), true),
                (&format!("1.{max}.{max}"), true),
                ("2.0.0", false),
            ],
        );
    }

    #[test]
    fn caret_major_only_and_full_agree_at_u64_ceiling() {
        // `^MAX` ≡ `^MAX.0.0` per semver.  `^MAX` ends with its major
        // series, `^MAX.0.0` at `caret_upper_bound`; both must stay open
        // above.
        let max = u64::MAX;
        let major_only = req_to_range(&req(&format!("^{max}"))).unwrap();
        let full = req_to_range(&req(&format!("^{max}.0.0"))).unwrap();
        assert_eq!(major_only, full);
    }

    /// The translated range agrees with `semver::VersionReq::matches`
    /// on every release version of a grid, with and without build
    /// metadata, for every operator and every partial form.  Each
    /// component ranges over the values around zero and around the
    /// `u64` ceiling, so every carry and every series boundary occurs.
    #[test]
    fn ranges_agree_with_semver_matches_on_a_grid_of_releases() {
        let max = u64::MAX;
        let parts = [0, 1, 2, max - 1, max];
        let mut reqs = vec!["*".to_owned()];
        for major in parts {
            reqs.push(format!("{major}.*"));
            for minor in parts {
                reqs.push(format!("{major}.{minor}.*"));
            }
        }
        for op in ["=", ">", ">=", "<", "<=", "~", "^", ""] {
            for major in parts {
                reqs.push(format!("{op}{major}"));
                for minor in parts {
                    reqs.push(format!("{op}{major}.{minor}"));
                    for patch in parts {
                        reqs.push(format!("{op}{major}.{minor}.{patch}"));
                    }
                }
            }
        }
        // One past the largest small component, so that a version just
        // above each requirement's upper bound is on the grid.
        let parts = [0, 1, 2, 3, max - 1, max];
        for req_str in &reqs {
            let parsed = req(req_str);
            let range = req_to_range(&parsed).expect("supported requirement converts");
            for major in parts {
                for minor in parts {
                    for patch in parts {
                        for build in ["", "+build"] {
                            let v = ver(&format!("{major}.{minor}.{patch}{build}"));
                            assert_eq!(
                                range.contains(&v),
                                parsed.matches(&v),
                                "range/semver disagree for `{req_str}` at `{v}`: range={range}",
                            );
                        }
                    }
                }
            }
        }
    }

    /// Build metadata is invisible to `matches`, so every boundary
    /// comparator must treat `V+meta` exactly like `V`.
    #[test]
    fn build_metadata_is_ignored_at_full_version_boundaries() {
        assert_matches(
            "=1.2.3",
            &[
                ("1.2.3", true),
                ("1.2.3+cabin.1", true),
                ("1.2.3+zzz", true),
                ("1.2.4", false),
                ("1.2.2+cabin.9", false),
            ],
        );
        assert_matches(
            "<=1.2.3",
            &[
                ("1.2.3+cabin.1", true),
                ("1.2.4", false),
                ("1.2.4+a", false),
            ],
        );
        assert_matches(
            ">1.2.3",
            &[("1.2.3+cabin.1", false), ("1.2.4", true), ("1.2.4+a", true)],
        );
        assert_matches("<1.2.3", &[("1.2.3+cabin.1", false), ("1.2.2+a", true)]);
        assert_matches(">=1.2.3", &[("1.2.3+cabin.1", true), ("1.2.2+zzz", false)]);
        assert_matches(
            "^1.2.3",
            &[
                ("1.2.3+cabin.1", true),
                ("1.9.9+b", true),
                ("2.0.0+b", false),
            ],
        );
        assert_matches("~1.2.3", &[("1.2.99+cabin.2", true), ("1.3.0+b", false)]);
        assert_matches("^0.0.0", &[("0.0.0+cabin.1", true), ("0.0.1", false)]);
        // The exact pre-release form keeps admitting its own builds
        // and nothing else.
        assert_matches(
            "=1.0.0-alpha",
            &[
                ("1.0.0-alpha", true),
                ("1.0.0-alpha+b", true),
                ("1.0.0-alpha.0", false),
                ("1.0.0-beta", false),
                ("1.0.0", false),
            ],
        );
    }

    /// The synthetic successor bound must not read as a pre-release
    /// opt-in: a plain full-version boundary comparator admits no
    /// pre-release of the successor triple, while a user-authored
    /// pre-release comparator at that triple keeps admitting.
    #[test]
    fn synthetic_bounds_do_not_admit_prereleases() {
        use crate::provider::candidate_admits_prerelease;

        let plain = req_to_range(&req(">1.2.3")).unwrap();
        assert!(!candidate_admits_prerelease(&plain, &ver("1.2.4-0")));
        assert!(!candidate_admits_prerelease(&plain, &ver("1.2.4-alpha")));

        let untagged = req_to_range(&req(">1.2.3, <1.2.4")).unwrap();
        let alpha = ver("1.2.4-alpha");
        assert!(untagged.contains(&alpha));
        assert!(!candidate_admits_prerelease(&untagged, &alpha));

        let earlier = req_to_range(&req(">1.2.3, >=1.2.3-0")).unwrap();
        assert!(earlier.contains(&alpha));
        assert!(!candidate_admits_prerelease(&earlier, &alpha));

        let opted_in = req_to_range(&req(">=1.2.4-0")).unwrap();
        assert!(candidate_admits_prerelease(&opted_in, &ver("1.2.4-0")));
        assert!(candidate_admits_prerelease(&opted_in, &ver("1.2.4-alpha")));
    }

    #[test]
    fn partial_version_bounds_keep_only_the_requested_prereleases() {
        use crate::provider::candidate_admits_prerelease;

        let other_triple = req_to_range(&req(">1.2, >=1.2.0-0")).unwrap();
        assert!(!candidate_admits_prerelease(
            &other_triple,
            &ver("1.3.0-alpha")
        ));

        for (partial, floor) in [
            (">1", "2.0.0"),
            (">1.2", "1.3.0"),
            (">1.18446744073709551615", "2.0.0"),
            ("^1", "1.0.0"),
            ("^1.2", "1.2.0"),
            ("^0.2", "0.2.0"),
            ("^0.0", "0.0.0"),
            (">=1.2", "1.2.0"),
            ("~1.2", "1.2.0"),
            ("=1.2", "1.2.0"),
            ("1.2.*", "1.2.0"),
        ] {
            let plain = req_to_range(&req(partial)).unwrap();
            assert!(!candidate_admits_prerelease(
                &plain,
                &ver(&format!("{floor}-0"))
            ));
            let parsed = req(&format!("{partial}, >={floor}-0"));
            let range = req_to_range(&parsed).unwrap();
            for suffix in ["-0", "-0+build", "-alpha", "", "+build"] {
                let candidate = ver(&format!("{floor}{suffix}"));
                assert_eq!(
                    range.contains(&candidate) && candidate_admits_prerelease(&range, &candidate),
                    parsed.matches(&candidate),
                    "{parsed}: {candidate}"
                );
            }
        }
    }

    #[test]
    fn explicit_successor_bounds_agree_with_semver() {
        use crate::provider::candidate_admits_prerelease;

        for (release, next) in [
            ("1.2.3", "1.2.4"),
            ("1.2.18446744073709551615", "1.3.0"),
            ("1.18446744073709551615.18446744073709551615", "2.0.0"),
        ] {
            for op in [">", "<=", "="] {
                let parsed = req(&format!("{op}{release}, >={next}-0"));
                let range = req_to_range(&parsed).unwrap();
                for suffix in ["-0", "-0+build", "-0.0", "-alpha", ""] {
                    let candidate = ver(&format!("{next}{suffix}"));
                    let expected = parsed.matches(&candidate);
                    assert_eq!(
                        range.contains(&candidate),
                        expected,
                        "{parsed}: {candidate}"
                    );
                    if expected {
                        assert!(candidate_admits_prerelease(&range, &candidate), "{range}");
                    }
                }
            }
        }
    }

    /// The agreement guarantee extended to build-carrying samples:
    /// the translated range and `matches` agree everywhere `matches`
    /// ignores the build tag.
    #[test]
    fn ranges_agree_with_semver_matches_on_build_metadata() {
        let reqs = [
            "=1.2.3", "=1.2", "=1", ">1.2.3", ">=1.2.3", "<1.2.3", "<=1.2.3", "~1.2.3", "^1.2.3",
            "^0.0.3", "^0.0.0", "1.2.*", "*",
        ];
        let samples = [
            "1.2.2+m",
            "1.2.3+m",
            "1.2.3+cabin.10",
            "1.2.4+m",
            "1.3.0+m",
            "2.0.0+m",
            "0.0.0+m",
            "0.0.3+m",
        ];
        for req_str in reqs {
            let parsed = req(req_str);
            let range = req_to_range(&parsed).expect("supported requirement converts");
            for s in samples {
                let v = ver(s);
                assert_eq!(
                    range.contains(&v),
                    parsed.matches(&v),
                    "range/semver disagree for `{req_str}` at `{s}`: range={range}",
                );
            }
        }
    }

    #[test]
    fn caret_major_only() {
        // `^1` == `=1` == `>=1.0.0, <2.0.0`.
        assert_matches(
            "^1",
            &[
                ("1.0.0", true),
                ("1.99.99", true),
                ("2.0.0", false),
                ("0.99.99", false),
            ],
        );
    }

    #[test]
    fn wildcard_minor() {
        assert_matches(
            "1.*",
            &[
                ("1.0.0", true),
                ("1.99.0", true),
                ("2.0.0", false),
                ("0.99.0", false),
            ],
        );
    }

    #[test]
    fn wildcard_patch() {
        assert_matches(
            "1.2.*",
            &[
                ("1.2.0", true),
                ("1.2.99", true),
                ("1.3.0", false),
                ("1.1.99", false),
            ],
        );
    }

    #[test]
    fn comparison_inclusive_exclusive() {
        assert_matches(
            ">=1.2.3, <1.5.0",
            &[
                ("1.2.3", true),
                ("1.4.99", true),
                ("1.5.0", false),
                ("1.2.2", false),
            ],
        );
    }

    #[test]
    fn comparison_strict() {
        assert_matches(
            ">1.0.0, <=2.0.0",
            &[
                ("1.0.0", false),
                ("1.0.1", true),
                ("2.0.0", true),
                ("2.0.1", false),
            ],
        );
    }

    #[test]
    fn comma_intersection() {
        // The comma form `>=10, <11` is what the existing
        // resolver test corpus uses.
        assert_matches(
            ">=10, <11",
            &[
                ("10.0.0", true),
                ("10.2.1", true),
                ("11.0.0", false),
                ("9.9.9", false),
            ],
        );
    }

    #[test]
    fn exact_full_version() {
        assert_matches(
            "=1.2.3",
            &[("1.2.3", true), ("1.2.4", false), ("1.2.2", false)],
        );
    }

    #[test]
    fn exact_partial_version() {
        assert_matches(
            "=1.2",
            &[("1.2.0", true), ("1.2.99", true), ("1.3.0", false)],
        );
    }

    #[test]
    fn tilde_full_version() {
        assert_matches(
            "~1.2.3",
            &[
                ("1.2.3", true),
                ("1.2.99", true),
                ("1.3.0", false),
                ("1.2.2", false),
            ],
        );
    }

    #[test]
    fn wildcard_star_only() {
        assert_matches("*", &[("0.0.1", true), ("1.0.0", true), ("99.99.99", true)]);
    }

    /// Verify that the algebra round-trips: intersecting two
    /// ranges agrees with the conjunction of two requirements.
    #[test]
    fn intersection_matches_compound_requirement() {
        let r1 = req_to_range(&req(">=1.0.0")).unwrap();
        let r2 = req_to_range(&req("<2.0.0")).unwrap();
        let inter = r1.intersection(&r2);
        let compound = req_to_range(&req(">=1.0.0, <2.0.0")).unwrap();
        assert_eq!(inter, compound);
    }

    /// Pre-release versions sit numerically inside their
    /// surrounding range; the resolver excludes them at
    /// candidate-selection time.  The range itself reports them
    /// as contained because the underlying interval algebra is
    /// purely numeric.
    #[test]
    fn range_includes_prerelease_numerically() {
        let range = req_to_range(&req(">=1.0.0, <2.0.0")).unwrap();
        assert!(range.contains(&ver("1.5.0-alpha")));
        assert!(!req(">=1.0.0, <2.0.0").matches(&ver("1.5.0-alpha")));
    }

    /// The proof of `span` is about releases, so it does not notice when
    /// a bound loses its pre-release tag.
    #[test]
    fn bounds_keep_the_tag_they_name() {
        assert_matches(
            "<1.2.3-beta",
            &[
                ("1.2.2", true),
                ("1.2.3-alpha", true),
                ("1.2.3-beta", false),
                ("1.2.3-rc", false),
                ("1.2.3", false),
            ],
        );
        assert_matches(
            ">1.2.3-beta",
            &[
                ("1.2.3-alpha", false),
                ("1.2.3-beta", false),
                ("1.2.3-beta+build", false),
                ("1.2.3-rc", true),
                ("1.2.3", true),
            ],
        );
        assert_matches(
            "~1.2.3-beta",
            &[
                ("1.2.3-alpha", false),
                ("1.2.3-beta", true),
                ("1.2.3-rc", true),
                ("1.2.9", true),
                ("1.3.0", false),
            ],
        );
    }

    /// An exact requirement carrying a pre-release tag excludes the
    /// other pre-releases and the release of its triple.
    #[test]
    fn exact_prerelease_singleton_is_exact() {
        let range = req_to_range(&req("=1.0.0-alpha")).unwrap();
        assert!(range.contains(&ver("1.0.0-alpha")));
        assert!(!range.contains(&ver("1.0.0-beta")));
        assert!(!range.contains(&ver("1.0.0")));
    }

    /// Every known [`semver::Op`] variant takes a translated path in
    /// [`allowed`], not the fail-closed `None` arm.  That
    /// arm is unreachable from this build: `semver::Op` is
    /// `#[non_exhaustive]` and downstream code cannot construct an
    /// unknown variant.  A variant a newer semver adds reaches it
    /// until it is translated there and listed here.
    #[test]
    fn every_known_op_variant_converts() {
        let supported = [
            Op::Exact,
            Op::Wildcard,
            Op::Greater,
            Op::GreaterEq,
            Op::Less,
            Op::LessEq,
            Op::Tilde,
            Op::Caret,
        ];
        for op in supported {
            let cmp = Comparator {
                op,
                major: 1,
                minor: Some(0),
                patch: Some(0),
                pre: Prerelease::EMPTY,
            };
            assert!(
                comparator_to_range(&cmp, &[]).is_some(),
                "expected known op {op:?} to convert to a range",
            );
        }
    }
}
