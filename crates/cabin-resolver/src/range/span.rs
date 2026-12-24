//! The span of versions a comparator allows.
//!
//! `means` gives the meaning of each operator for release versions, by
//! component, and Verus proves that [`span`] agrees with it on every one.
//! What a span holds of pre-releases and builds, and the library's ranges,
//! are for [`super`].

use cabin_core::version_req::caret_upper_bound;
use vstd::prelude::*;

verus! {

/// A comparator's operator.
#[derive(Debug, Clone, Copy)]
pub(super) enum Operator {
    /// `=`, and `*` in a component's place.
    Exact,
    Greater,
    GreaterEq,
    Less,
    LessEq,
    Tilde,
    Caret,
}

/// A bound, by major, minor and patch.
#[derive(Debug, Clone, Copy)]
pub(super) enum Edge {
    /// This release.
    Release(u64, u64, u64),
    /// The version the comparator names, its pre-release tag included.
    Named(u64, u64, u64),
    /// Just above the version the comparator names and all its builds.
    Past(u64, u64, u64),
}

/// The versions from `Between`'s and `From`'s first edge on, up to but
/// without the second or `Below`'s.
#[derive(Debug, Clone, Copy)]
pub(super) enum Span {
    All,
    Nothing,
    From(Edge),
    Below(Edge),
    Between(Edge, Edge),
}

/// A release version: major, minor and patch.
#[cfg(verus_only)]
pub(super) type Release = (u64, u64, u64);

pub(super) open spec fn before(a: Release, b: Release) -> bool {
    a.0 < b.0 || a.0 == b.0 && (a.1 < b.1 || a.1 == b.1 && a.2 < b.2)
}

/// `release` is at or above `edge`, in the order of versions, where a
/// release is above its own pre-releases. `tagged`: the comparator names a
/// pre-release.
pub(super) open spec fn reaches(edge: Edge, tagged: bool, release: Release) -> bool {
    match edge {
        Edge::Release(major, minor, patch) => !before(release, (major, minor, patch)),
        Edge::Named(major, minor, patch) => !before(release, (major, minor, patch)),
        Edge::Past(major, minor, patch) => if tagged {
            !before(release, (major, minor, patch))
        } else {
            before((major, minor, patch), release)
        },
    }
}

pub(super) open spec fn holds(span: Span, tagged: bool, release: Release) -> bool {
    match span {
        Span::All => true,
        Span::Nothing => false,
        Span::From(low) => reaches(low, tagged, release),
        Span::Below(high) => !reaches(high, tagged, release),
        Span::Between(low, high) => reaches(low, tagged, release) && !reaches(high, tagged, release),
    }
}

/// `release` has the components given: `1.2` means every `1.2.*`.
pub(super) open spec fn has(major: u64, minor: Option<u64>, patch: Option<u64>, release: Release) -> bool {
    &&& release.0 == major
    &&& minor matches Some(minor) ==> release.1 == minor
    &&& minor is Some && patch is Some ==> release.2 == patch->Some_0
}

/// `release` is above every version with the components given.
pub(super) open spec fn above(major: u64, minor: Option<u64>, patch: Option<u64>, release: Release) -> bool {
    ||| release.0 > major
    ||| release.0 == major && (minor matches Some(minor) && (release.1 > minor
        || release.1 == minor && (patch matches Some(patch) && release.2 > patch)))
}

/// What the documentation of `semver::Op` says a comparator means, for
/// releases. `tagged`: it names a pre-release of its version, which that
/// release is above.
pub(super) open spec fn means(
    op: Operator, major: u64, minor: Option<u64>, patch: Option<u64>, tagged: bool, release: Release,
) -> bool {
    let equal = has(major, minor, patch, release) && !tagged;
    let greater = above(major, minor, patch, release) || has(major, minor, patch, release) && tagged;
    match op {
        Operator::Exact => equal,
        Operator::Greater => greater,
        Operator::GreaterEq => greater || equal,
        Operator::Less => !greater && !equal,
        Operator::LessEq => !greater,
        // The same minor series, or without a minor the same major one.
        Operator::Tilde => (greater || equal) && has(major, minor, None, release),
        // The components up to the first that is not zero stay.
        Operator::Caret => (greater || equal) && match (minor, patch) {
            (None, _) => release.0 == major,
            (Some(minor), None) => release.0 == major && (major == 0 ==> release.1 == minor),
            (Some(minor), Some(patch)) => release.0 == major && (major == 0 ==> release.1 == minor
                && (minor == 0 ==> release.2 == patch)),
        },
    }
}

/// `release` is at or above this edge, if there is one.
pub(super) open spec fn past(edge: Option<Edge>, release: Release) -> bool {
    edge matches Some(edge) && reaches(edge, false, release)
}

/// The start of the minor series after this one, if there is a later
/// version at all.
fn next_minor_series(major: u64, minor: u64) -> (edge: Option<Edge>)
    ensures
        forall|release: Release| #[trigger] past(edge, release)
            <==> above(major, Some(minor), None, release),
        edge matches Some(edge) ==> edge is Release,
{
    match minor.checked_add(1) {
        Some(minor) => Some(Edge::Release(major, minor, 0)),
        None => next_major_series(major),
    }
}

fn next_major_series(major: u64) -> (edge: Option<Edge>)
    ensures
        forall|release: Release| #[trigger] past(edge, release)
            <==> above(major, None, None, release),
        edge matches Some(edge) ==> edge is Release,
{
    let major = major.checked_add(1)?;
    Some(Edge::Release(major, 0, 0))
}

fn between(low: Edge, high: Option<Edge>) -> (span: Span)
    ensures span == match high { Some(high) => Span::Between(low, high), None => Span::From(low) },
{
    match high {
        Some(high) => Span::Between(low, high),
        // No version is above the series, so its end excludes nothing.
        None => Span::From(low),
    }
}

/// The span of a comparator, whose patch counts only behind a minor.
/// `tagged`: it names a pre-release, which only a full version can.
pub(super) fn span(op: Operator, major: u64, minor: Option<u64>, patch: Option<u64>, tagged: bool) -> (span: Span)
    requires tagged ==> minor is Some && patch is Some,
    ensures forall|release: Release| #[trigger] holds(span, tagged, release) == means(op, major, minor, patch, tagged, release),
{
    let (series, after) = match (minor, patch) {
        (Some(minor), Some(patch)) => (Edge::Named(major, minor, patch), Some(Edge::Past(major, minor, patch))),
        (Some(minor), None) => (Edge::Release(major, minor, 0), next_minor_series(major, minor)),
        (None, _) => (Edge::Release(major, 0, 0), next_major_series(major)),
    };
    let minor_after = match minor {
        Some(minor) => next_minor_series(major, minor),
        None => None,
    };
    let span = match op {
        Operator::Exact => between(series, after),
        Operator::Greater => match after {
            Some(after) => Span::From(after),
            None => Span::Nothing,
        },
        Operator::GreaterEq => Span::From(series),
        Operator::Less => Span::Below(series),
        Operator::LessEq => match after {
            Some(after) => Span::Below(after),
            None => Span::All,
        },
        Operator::Tilde => match minor {
            Some(_) => between(series, minor_after),
            None => between(series, after),
        },
        Operator::Caret => match (minor, patch) {
            (Some(minor), None) if major == 0 && minor == 0 => between(series, after),
            // Like `=0.0.0`: no pre-release of `0.0.1` is in it.
            (Some(minor), Some(patch)) if major == 0 && minor == 0 && patch == 0 && !tagged => between(series, after),
            (Some(minor), _) => {
                let patch = patch.unwrap_or(0);
                match caret_upper_bound(major, minor, patch) {
                    Some((major, minor, patch)) => Span::Between(series, Edge::Release(major, minor, patch)),
                    None => Span::From(series),
                }
            },
            (None, _) => between(series, after),
        },
    };
    assert forall|release: Release| #[trigger] holds(span, tagged, release) == means(op, major, minor, patch, tagged, release) by {
        match (minor, patch) {
            (Some(minor), Some(patch)) => {
                assert(past(minor_after, release) == above(major, Some(minor), None, release));
            },
            (Some(minor), None) => {
                assert(past(after, release) == above(major, Some(minor), None, release));
                assert(past(minor_after, release) == above(major, Some(minor), None, release));
            },
            (None, _) => {
                assert(past(after, release) == above(major, None, None, release));
            },
        }
    }
    span
}

} // verus!
