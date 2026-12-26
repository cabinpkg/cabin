//! Lenient `SemVer` version-requirement parsing, and the versions that a
//! requirement's comparators allow.
//!
//! `semver::VersionReq` only accepts comma-separated comparator
//! lists.  Cabin manifests and index entries follow the
//! npm-flavored form where space and comma are both accepted.

use vstd::prelude::*;

#[verus_verify]
mod span;
pub use span::{Bound, Edge, Relation, Span};

/// Parse `raw` as a `SemVer` requirement, accepting either comma-
/// or space-separated comparator lists.  Bare operators (`>= 1.2`)
/// are rejoined with their version.  The error is the one for `raw`
/// itself, so callers' diagnostics keep pointing at the user's text.
///
/// # Errors
/// Returns the [`semver::Error`] from parsing `raw` when it parses neither
/// directly nor after normalization into a comma-separated comparator list.
pub fn parse_lenient(raw: &str) -> Result<semver::VersionReq, semver::Error> {
    if let Ok(req) = semver::VersionReq::parse(raw) {
        return Ok(req);
    }
    let normalized = normalize(raw);
    if normalized != raw
        && let Ok(req) = semver::VersionReq::parse(&normalized)
    {
        return Ok(req);
    }
    semver::VersionReq::parse(raw)
}

/// Convert a space-separated list of `SemVer` comparators into the
/// comma-separated form `semver::VersionReq::parse` accepts.
/// Operators detached from their version (`>= 1.2.3`) are
/// re-attached.
pub(crate) fn normalize(input: &str) -> String {
    let tokens: Vec<&str> = input.split_whitespace().collect();
    let mut comparators: Vec<String> = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i].trim_end_matches(',');
        if tok.is_empty() {
            i += 1;
            continue;
        }
        let bare_op = matches!(tok, ">=" | ">" | "<=" | "<" | "=" | "^" | "~");
        if bare_op && i + 1 < tokens.len() {
            let next = tokens[i + 1].trim_end_matches(',');
            comparators.push(format!("{tok}{next}"));
            i += 2;
            continue;
        }
        comparators.push(tok.to_owned());
        i += 1;
    }
    comparators.join(", ")
}

/// The versions `comparator` allows.  This is exact for releases only: the
/// span may hold pre-releases that `comparator` does not match.  `None`
/// when `semver`, whose operators may grow, adds one that Cabin does not
/// know.
#[must_use]
pub fn allowed(comparator: &semver::Comparator) -> Option<Span> {
    let op = operator(comparator.op)?;
    let (major, minor, patch) = (comparator.major, comparator.minor, comparator.patch);
    Some(span::span(op, major, minor, patch, tagged(comparator)))
}

/// [`allowed`] as a lower and an upper bound, for a program that compares
/// versions itself.  `None` also when no release is allowed.
#[must_use]
pub fn bounds(comparator: &semver::Comparator) -> Option<(Option<Bound>, Option<Bound>)> {
    let op = operator(comparator.op)?;
    let (major, minor, patch) = (comparator.major, comparator.minor, comparator.patch);
    span::bounds(op, major, minor, patch, tagged(comparator))
}

fn operator(op: semver::Op) -> Option<span::Operator> {
    Some(match op {
        semver::Op::Exact | semver::Op::Wildcard => span::Operator::Exact,
        semver::Op::Greater => span::Operator::Greater,
        semver::Op::GreaterEq => span::Operator::GreaterEq,
        semver::Op::Less => span::Operator::Less,
        semver::Op::LessEq => span::Operator::LessEq,
        semver::Op::Tilde => span::Operator::Tilde,
        semver::Op::Caret => span::Operator::Caret,
        _ => return None,
    })
}

/// The parser gives only a full version a pre-release tag, as [`span`] asks.
fn tagged(comparator: &semver::Comparator) -> bool {
    !comparator.pre.is_empty()
}

verus! {

/// The leftmost component that is not zero, raised by one, with zeros
/// behind it. One at its ceiling carries into the next.
pub open spec fn bumped(major: u64, minor: u64, patch: u64) -> Option<(u64, u64, u64)> {
    if major > 0 {
        if major < u64::MAX { Some(((major + 1) as u64, 0, 0)) } else { None }
    } else if minor > 0 {
        if minor < u64::MAX { Some((0, (minor + 1) as u64, 0)) } else { Some((1, 0, 0)) }
    } else if patch < u64::MAX {
        Some((0, 0, (patch + 1) as u64))
    } else {
        Some((0, 1, 0))
    }
}

/// The exclusive upper bound of a caret (`^`) requirement, given a
/// fully specified `(major, minor, patch)`: bump the leftmost
/// non-zero segment and zero out everything to its right, per the
/// Cargo/npm caret rule.
///
/// This is the single source of truth shared by the two crates that
/// turn caret requirements into a concrete bound in different output
/// forms - the resolver (`PubGrub` `Ranges`) and `cabin-system-deps`
/// (pkg-config `<` strings) - so the subtle zero-major / zero-minor
/// cases cannot drift apart.  Callers that allow *partial* comparators
/// (an absent minor or patch, e.g. `^0` or `^0.0`) must apply their
/// own widening policy before calling this, because those forms are
/// not expressible as a leftmost-non-zero bump of a single triple.
///
/// Returns `None` when the bump has no representable result.  The
/// major is the leftmost segment, so a major already at the `u64`
/// ceiling cannot be bumped (`^MAX.J.K`) and yields `None`; callers
/// map that onto an unbounded upper (drop the `<` / leave the range
/// open above).  A minor or patch at the ceiling instead carries into
/// the next-higher segment (`^0.MAX.K` ⇒ `Some((1, 0, 0))`,
/// `^0.0.MAX` ⇒ `Some((0, 1, 0))`), so the saturated major is the
/// only `None` case.
#[must_use]
pub fn caret_upper_bound(major: u64, minor: u64, patch: u64) -> (bound: Option<(u64, u64, u64)>)
    ensures bound == bumped(major, minor, patch),
{
    if major > 0 {
        let m = major.checked_add(1)?;
        Some((m, 0, 0))
    } else if minor > 0 {
        Some(match minor.checked_add(1) {
            Some(m) => (0, m, 0),
            None => (1, 0, 0),
        })
    } else {
        Some(match patch.checked_add(1) {
            Some(p) => (0, 0, p),
            None => (0, 1, 0),
        })
    }
}

} // verus!

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_comma_separated_form_unchanged() {
        let req = parse_lenient(">=1.2, <2").unwrap();
        assert!(req.matches(&semver::Version::new(1, 5, 0)));
        assert!(!req.matches(&semver::Version::new(2, 0, 0)));
    }

    #[test]
    fn parse_normalizes_space_separated_form() {
        let req = parse_lenient(">=1.2 <2").unwrap();
        assert!(req.matches(&semver::Version::new(1, 5, 0)));
        assert!(!req.matches(&semver::Version::new(2, 0, 0)));
    }

    #[test]
    fn parse_rejoins_bare_operator_and_version() {
        let req = parse_lenient(">= 1.2.3").unwrap();
        assert!(req.matches(&semver::Version::new(1, 2, 3)));
    }

    #[test]
    fn normalize_collapses_repeated_whitespace() {
        assert_eq!(normalize(">=1.2   <2"), ">=1.2, <2");
    }

    #[test]
    fn normalize_drops_trailing_comma_tokens() {
        assert_eq!(normalize(">=1.2, <2"), ">=1.2, <2");
    }

    #[test]
    fn caret_upper_bound_bumps_leftmost_nonzero_segment() {
        assert_eq!(caret_upper_bound(1, 2, 3), Some((2, 0, 0)));
        assert_eq!(caret_upper_bound(0, 2, 3), Some((0, 3, 0)));
        assert_eq!(caret_upper_bound(0, 0, 3), Some((0, 0, 4)));
        assert_eq!(caret_upper_bound(0, 0, 0), Some((0, 0, 1)));
    }

    #[test]
    fn caret_upper_bound_carries_or_drops_at_u64_ceiling() {
        let max = u64::MAX;
        assert_eq!(caret_upper_bound(0, 0, max), Some((0, 1, 0)));
        assert_eq!(caret_upper_bound(0, max, 7), Some((1, 0, 0)));
        assert_eq!(caret_upper_bound(max, 0, 0), None);
        assert_eq!(caret_upper_bound(max, 5, 7), None);
    }
}
