//! The span of versions a comparator allows.
//!
//! `means` gives the meaning of each operator for release versions, by
//! component, and Verus proves that [`span`] agrees with it on every one.
//! What a span holds of pre-releases and builds is for its users: the
//! resolver's ranges and the bounds given to pkg-config.

use super::caret_upper_bound;
use vstd::prelude::*;

verus! {

/// A comparator's operator.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Operator {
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
pub enum Edge {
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
pub enum Span {
    All,
    Nothing,
    From(Edge),
    Below(Edge),
    Between(Edge, Edge),
}

/// How the versions that a [`Bound`] admits compare with its version.
#[derive(Debug, Clone, Copy)]
pub enum Relation {
    Equal,
    Above,
    AtLeast,
    Below,
    AtMost,
}

/// A side of a [`Span`], for a program that compares versions itself.
#[derive(Debug, Clone, Copy)]
pub struct Bound {
    pub relation: Relation,
    /// By major, minor and patch. If the comparator names this version, its
    /// pre-release tag belongs to the bound.
    pub version: (u64, u64, u64),
}

/// A release version: major, minor and patch.
#[cfg(verus_only)]
pub(crate) type Release = (u64, u64, u64);

pub(crate) open spec fn before(a: Release, b: Release) -> bool {
    a.0 < b.0 || a.0 == b.0 && (a.1 < b.1 || a.1 == b.1 && a.2 < b.2)
}

/// `release` is at or above `edge`, in the order of versions, where a
/// release is above its own pre-releases. `tagged`: the comparator names a
/// pre-release.
pub(crate) open spec fn reaches(edge: Edge, tagged: bool, release: Release) -> bool {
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

pub(crate) open spec fn holds(span: Span, tagged: bool, release: Release) -> bool {
    match span {
        Span::All => true,
        Span::Nothing => false,
        Span::From(low) => reaches(low, tagged, release),
        Span::Below(high) => !reaches(high, tagged, release),
        Span::Between(low, high) => reaches(low, tagged, release) && !reaches(high, tagged, release),
    }
}

/// `bound` admits `release`. `tagged`: the release of which the comparator
/// names a pre-release, which it is above.
pub(crate) open spec fn admits(bound: Bound, tagged: Option<Release>, release: Release) -> bool {
    let above = before(bound.version, release) || tagged == Some(release) && release == bound.version;
    match bound.relation {
        Relation::Equal => release == bound.version && !above,
        Relation::Above => above,
        Relation::AtLeast => !before(release, bound.version),
        Relation::Below => before(release, bound.version),
        Relation::AtMost => !above,
    }
}

/// `release` has the components given: `1.2` means every `1.2.*`.
pub(crate) open spec fn has(major: u64, minor: Option<u64>, patch: Option<u64>, release: Release) -> bool {
    &&& release.0 == major
    &&& minor matches Some(minor) ==> release.1 == minor
    &&& minor is Some && patch is Some ==> release.2 == patch->Some_0
}

/// `release` is above every version with the components given.
pub(crate) open spec fn above(major: u64, minor: Option<u64>, patch: Option<u64>, release: Release) -> bool {
    ||| release.0 > major
    ||| release.0 == major && (minor matches Some(minor) && (release.1 > minor
        || release.1 == minor && (patch matches Some(patch) && release.2 > patch)))
}

/// What the documentation of `semver::Op` says a comparator means, for
/// releases. `tagged`: it names a pre-release of its version, which that
/// release is above.
pub(crate) open spec fn means(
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
pub(crate) open spec fn past(edge: Option<Edge>, release: Release) -> bool {
    edge matches Some(edge) && reaches(edge, false, release)
}

/// The start of the minor series after this one, if there is a later
/// version at all.
fn next_minor_series(major: u64, minor: u64) -> (edge: Option<Edge>)
    ensures
        forall|release: Release| #[trigger] past(edge, release)
            <==> above(major, Some(minor), None, release),
        edge matches Some(edge) ==> edge is Release,
        edge is None ==> major == u64::MAX,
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
        edge is None ==> major == u64::MAX,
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
pub(crate) fn span(op: Operator, major: u64, minor: Option<u64>, patch: Option<u64>, tagged: bool) -> (span: Span)
    requires tagged ==> minor is Some && patch is Some,
    ensures
        forall|release: Release| #[trigger] holds(span, tagged, release) == means(op, major, minor, patch, tagged, release),
        span is Nothing ==> op is Greater && major == u64::MAX,
        match span {
            Span::From(edge) | Span::Below(edge) => past_named(edge, major, minor, patch),
            Span::Between(low, high) => past_named(low, major, minor, patch) && past_named(high, major, minor, patch),
            _ => true,
        },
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

/// `Past` is only for the version the comparator names.
pub(crate) open spec fn past_named(edge: Edge, major: u64, minor: Option<u64>, patch: Option<u64>) -> bool {
    edge matches Edge::Past(a, b, c) ==> (a, Some(b), Some(c)) == (major, minor, patch)
}

fn lower(edge: Edge) -> (bound: Bound)
    ensures
        forall|tagged: Option<Release>, release: Release|
            (edge matches Edge::Past(a, b, c) ==> tagged is None || tagged == Some((a, b, c)))
            ==> #[trigger] admits(bound, tagged, release) == reaches(edge, tagged is Some, release),
{
    let (relation, version) = match edge {
        Edge::Release(major, minor, patch) | Edge::Named(major, minor, patch) => (Relation::AtLeast, (major, minor, patch)),
        Edge::Past(major, minor, patch) => (Relation::Above, (major, minor, patch)),
    };
    Bound { relation, version }
}

fn upper(edge: Edge) -> (bound: Bound)
    ensures
        forall|tagged: Option<Release>, release: Release|
            (edge matches Edge::Past(a, b, c) ==> tagged is None || tagged == Some((a, b, c)))
            ==> #[trigger] admits(bound, tagged, release) == !reaches(edge, tagged is Some, release),
{
    let (relation, version) = match edge {
        Edge::Release(major, minor, patch) | Edge::Named(major, minor, patch) => (Relation::Below, (major, minor, patch)),
        Edge::Past(major, minor, patch) => (Relation::AtMost, (major, minor, patch)),
    };
    Bound { relation, version }
}

/// [`span`] as the bounds that a version has to pass, a lower and an upper
/// one. `None` when it would have to be above the last major.
pub(crate) fn bounds(op: Operator, major: u64, minor: Option<u64>, patch: Option<u64>, tagged: bool)
    -> (bounds: Option<(Option<Bound>, Option<Bound>)>)
    requires tagged ==> minor is Some && patch is Some,
    ensures
        forall|release: Release| #[trigger] means(op, major, minor, patch, tagged, release) <==> {
            let tagged = if tagged { Some((major, minor->Some_0, patch->Some_0)) } else { None };
            &&& bounds matches Some((low, high))
            &&& low matches Some(low) ==> admits(low, tagged, release)
            &&& high matches Some(high) ==> admits(high, tagged, release)
        },
        bounds is None ==> op is Greater && major == u64::MAX,
{
    // Not `>=` and `<=`: a program that compares text can have others between
    // two spellings of a version, as pkg-config has `1.2rc1` between `1.2`
    // and `1.2.0`.
    if let (Operator::Exact, Some(minor), Some(patch)) = (op, minor, patch) {
        return Some((Some(Bound { relation: Relation::Equal, version: (major, minor, patch) }), None));
    }
    // Not `<= 0.0.0`: text such as `0.0.0-dev` is behind that one and still in
    // the series.
    if let (Operator::Caret, 0, Some(0), Some(0), false) = (op, major, minor, patch, tagged) {
        return Some((Some(lower(Edge::Named(0, 0, 0))), Some(upper(Edge::Release(0, 0, 1)))));
    }
    let span = span(op, major, minor, patch, tagged);
    assert(forall|release: Release| #[trigger] means(op, major, minor, patch, tagged, release) == holds(span, tagged, release));
    match span {
        Span::All => Some((None, None)),
        Span::Nothing => None,
        Span::From(low) => Some((Some(lower(low)), None)),
        Span::Below(high) => Some((None, Some(upper(high)))),
        Span::Between(low, high) => Some((Some(lower(low)), Some(upper(high)))),
    }
}

} // verus!
