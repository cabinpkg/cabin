//! Typed model for `cfg(...)` target-condition expressions.
//!
//! Cabin manifests can declare *target-specific* dependency
//! tables, e.g.
//!
//! ```toml
//! [target.'cfg(os = "linux")'.dependencies]
//! epoll = "^1"
//! ```
//!
//! The condition string between the parentheses is parsed into a
//! [`Condition`] AST and evaluated against the [`TargetPlatform`]
//! being built for (the build machine, or a `--target` triple).
//! Parsing and evaluation are pure, deterministic, and
//! side-effect-free.
//!
//! The platform keys - `os`, `arch`, `family`, `env`, `abi`,
//! `endian`, `target` - are listed by the [`ConditionKey`] enum.
//! `feature = "..."` evaluates against the owning package's
//! enabled-feature set, and the compiler keys - `cc`, `cxx`,
//! `cc_version`, `cxx_version` - evaluate against the *detected*
//! toolchain; both are accepted on profile flag tables only (the
//! manifest layer rejects them elsewhere).  Any other key is
//! rejected at parse time.
//!
//! Public syntax is preserved as the canonical inner-expression
//! string when round-tripped (see the `Display` impl on
//! [`Condition`]); the manifest layer wraps it in `cfg(...)` and
//! the metadata layer emits the bare inner form so JSON /
//! on-disk shapes stay compact.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;
#[cfg(verus_only)]
use vstd::laws_cmp::obeys_cmp;
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::btree::btree_set_inv;
#[cfg(verus_only)]
use vstd::string::StringSliceAdditionalSpecFns;

use crate::config::DEFAULT_FEATURE_KEY;

/// Typed AST for a `cfg(...)` target condition.
///
/// The wire format matches the manifest text: a key/value
/// (`key = "value"`) leaf, or one of the `all` / `any` / `not`
/// combinators.  Equality is structural, so
/// identical expressions always compare equal regardless of
/// whitespace or quote style in the original source.
#[derive(Eq)]
#[verus_verify]
pub enum Condition {
    /// `key = "value"`.  The key is restricted to the
    /// [`ConditionKey`] set; the value is a free-form ASCII
    /// string interpreted by [`evaluate`](Self::evaluate).
    KeyValue { key: ConditionKey, value: String },
    /// `feature = "name"`.  Evaluates against the *enabled-feature
    /// set of the package the condition belongs to*, not the
    /// platform.  Feature conditions are only meaningful - and only
    /// accepted - in flag tables (`[target.'cfg(...)'.profile]`);
    /// the manifest layer rejects a feature-referencing `cfg` that
    /// gates a dependency table, because feature resolution itself
    /// runs over the dependency graph and a feature→dependency edge
    /// would be circular.
    Feature(String),
    /// `cc = "<family>"` / `cxx = "<family>"`.  Matches when the
    /// detected compiler in that slot is the named family
    /// ([`crate::compiler::CompilerKind`] ids).  When detection has
    /// not run (fail-soft commands) or the slot is unresolved, the
    /// detected family counts as `unknown`, which is matchable.
    /// Compiler conditions are accepted on profile flag tables
    /// only; the manifest layer rejects them on dependency,
    /// toolchain, and sources tables, which evaluate platform-only.
    CompilerFamily {
        slot: CompilerSlot,
        family: crate::compiler::CompilerKind,
    },
    /// `cc_version = "<req>"` / `cxx_version = "<req>"`.  The value
    /// is a `SemVer` requirement (the same grammar as dependency
    /// versions, parsed leniently) matched against the detected
    /// version zero-padded to `major.minor.patch`.  No detected
    /// version ⇒ `false`.  The raw requirement string is preserved
    /// verbatim so `Display` round-trips byte-identically.
    CompilerVersionReq { slot: CompilerSlot, req: String },
    /// `all(<conditions>)`.  Empty `all()` is rejected at parse
    /// time.
    All(Vec<Condition>),
    /// `any(<conditions>)`.  Empty `any()` is rejected at parse
    /// time.
    Any(Vec<Condition>),
    /// `not(<single condition>)`.
    Not(Box<Condition>),
}

verus! {

/// Structural equality of independent trees, including child order
/// and multiplicity. Vec allocations need not be identical.
pub open spec fn same_condition(a: Condition, b: Condition) -> bool
    decreases a,
{
    match (a, b) {
        (Condition::KeyValue { key, value }, Condition::KeyValue { key: k, value: v }) =>
            key == k && value@ == v@,
        (Condition::Feature(x), Condition::Feature(y)) => x@ == y@,
        (Condition::CompilerFamily { slot, family }, Condition::CompilerFamily { slot: s, family: f }) =>
            slot == s && family == f,
        (Condition::CompilerVersionReq { slot, req }, Condition::CompilerVersionReq { slot: s, req: r }) =>
            slot == s && req@ == r@,
        (Condition::Not(x), Condition::Not(y)) => same_condition(*x, *y),
        (Condition::All(xs), Condition::All(ys)) =>
            xs@.len() == ys@.len() && forall|i: int| 0 <= i < xs@.len() ==>
                same_condition(#[trigger] xs@[i], ys@[i]),
        (Condition::Any(xs), Condition::Any(ys)) =>
            xs@.len() == ys@.len() && forall|i: int| 0 <= i < xs@.len() ==>
                same_condition(#[trigger] xs@[i], ys@[i]),
        _ => false,
    }
}

#[cfg(verus_only)]
impl vstd::std_specs::cmp::PartialEqSpecImpl for ConditionKey {
    open spec fn obeys_eq_spec() -> bool {
        true
    }

    open spec fn eq_spec(&self, other: &Self) -> bool {
        *self == *other
    }
}

#[cfg(verus_only)]
impl vstd::std_specs::cmp::PartialEqSpecImpl for CompilerSlot {
    open spec fn obeys_eq_spec() -> bool {
        true
    }

    open spec fn eq_spec(&self, other: &Self) -> bool {
        *self == *other
    }
}

#[cfg(verus_only)]
impl vstd::std_specs::cmp::PartialEqSpecImpl for Condition {
    open spec fn obeys_eq_spec() -> bool {
        true
    }

    open spec fn eq_spec(&self, other: &Self) -> bool {
        same_condition(*self, *other)
    }
}

// Verus cannot show that what a derive writes for a recursive type ends, so
// this and `Debug` are written out.
impl PartialEq for Condition {
    #[verifier::loop_isolation(false)]
    fn eq(&self, other: &Self) -> (same: bool)
        decreases self,
    {
        match (self, other) {
            (Self::KeyValue { key, value }, Self::KeyValue { key: k, value: v }) =>
                key == k && value == v,
            (Self::Feature(name), Self::Feature(n)) => name == n,
            (Self::CompilerFamily { slot, family }, Self::CompilerFamily { slot: s, family: f }) =>
                slot == s && family == f,
            (Self::CompilerVersionReq { slot, req }, Self::CompilerVersionReq { slot: s, req: r }) =>
                slot == s && req == r,
            (Self::Not(inner), Self::Not(i)) => (**inner).eq(&**i),
            (Self::All(items), Self::All(others)) | (Self::Any(items), Self::Any(others)) => {
                if items.len() != others.len() {
                    return false;
                }
                for at in 0..items.len()
                    invariant
                        forall|i: int| 0 <= i < at ==> same_condition(#[trigger] items@[i], others@[i]),
                {
                    if !items[at].eq(&others[at]) {
                        return false;
                    }
                }
                true
            },
            _ => false,
        }
    }
}

// A conditional table can feed several targets. Each receives a copy
// of the parsed predicate, including all its nested clauses.
impl Clone for Condition {
    #[verifier::loop_isolation(false)]
    fn clone(&self) -> (copy: Self)
        ensures
            same_condition(*self, copy),
        decreases self,
    {
        match self {
            Self::KeyValue { key, value } => Self::KeyValue { key: *key, value: value.clone() },
            Self::Feature(name) => Self::Feature(name.clone()),
            Self::CompilerFamily { slot, family } =>
                Self::CompilerFamily { slot: *slot, family: *family },
            Self::CompilerVersionReq { slot, req } =>
                Self::CompilerVersionReq { slot: *slot, req: req.clone() },
            Self::Not(inner) => Self::Not(Box::new((**inner).clone())),
            Self::All(items) | Self::Any(items) => {
                let mut copies = Vec::with_capacity(items.len());
                for child in iter: items
                    invariant
                        copies@.len() == iter.index(),
                        forall|i: int| 0 <= i < iter.index() ==>
                            same_condition(items@[i], #[trigger] copies@[i]),
                {
                    copies.push(child.clone());
                }
                if matches!(self, Self::All(_)) { Self::All(copies) } else { Self::Any(copies) }
            },
        }
    }
}

/// A copied condition gates the same platform sources and passes
/// exactly the same checks for forbidden leaves.
pub proof fn lemma_same_platform(a: Condition, b: Condition, p: TargetPlatform)
    requires
        same_condition(a, b),
    ensures
        mentions(a, true) == mentions(b, true),
        mentions(a, false) == mentions(b, false),
        platform_only(a) ==> applies(a, p) == applies(b, p),
    decreases a,
{
    match (a, b) {
        (Condition::Not(x), Condition::Not(y)) => lemma_same_platform(*x, *y, p),
        (Condition::All(xs), Condition::All(ys)) | (Condition::Any(xs), Condition::Any(ys)) => {
            assert forall|i: int| #![trigger xs@[i]] #![trigger ys@[i]] 0 <= i < xs@.len() implies {
                &&& mentions(xs@[i], true) == mentions(ys@[i], true)
                &&& mentions(xs@[i], false) == mentions(ys@[i], false)
                &&& platform_only(xs@[i]) ==> applies(xs@[i], p) == applies(ys@[i], p)
            } by {
                lemma_same_platform(xs@[i], ys@[i], p);
            }
        },
        _ => {},
    }
}

/// The platform-only tables reject a reference even when it is
/// negated or an earlier child decides the whole expression.
pub open spec fn mentions(condition: Condition, feature: bool) -> bool
    decreases condition,
{
    match condition {
        Condition::Feature(_) => feature,
        Condition::CompilerFamily { .. } | Condition::CompilerVersionReq { .. } => !feature,
        Condition::KeyValue { .. } => false,
        Condition::Not(inner) => mentions(*inner, feature),
        Condition::All(items) => exists|i: int|
            0 <= i < items@.len() && mentions(#[trigger] items@[i], feature),
        Condition::Any(items) => exists|i: int|
            0 <= i < items@.len() && mentions(#[trigger] items@[i], feature),
    }
}

/// Whether `condition` tests `key` for `value`, however deep.
pub open spec fn tests_platform(condition: Condition, key: ConditionKey, value: Seq<char>) -> bool
    decreases condition,
{
    match condition {
        Condition::KeyValue { key: tested, value: wanted } => tested == key && wanted@ == value,
        Condition::Not(inner) => tests_platform(*inner, key, value),
        Condition::All(items) => exists|i: int|
            0 <= i < items@.len() && tests_platform(#[trigger] items@[i], key, value),
        Condition::Any(items) => exists|i: int|
            0 <= i < items@.len() && tests_platform(#[trigger] items@[i], key, value),
        _ => false,
    }
}

pub open spec fn lists(tests: Seq<(ConditionKey, &str)>, key: ConditionKey, value: Seq<char>) -> bool {
    exists|i: int| 0 <= i < tests.len() && (#[trigger] tests[i]).0 == key && tests[i].1@ == value
}

proof fn lists_in_either(
    first: Seq<(ConditionKey, &str)>, second: Seq<(ConditionKey, &str)>, key: ConditionKey, value: Seq<char>,
)
    ensures
        lists(first + second, key, value) == (lists(first, key, value) || lists(second, key, value)),
{
    let both = first + second;
    assert forall|i: int| 0 <= i < first.len() implies #[trigger] first[i] == both[i] by {}
    assert forall|i: int| 0 <= i < second.len() implies #[trigger] second[i] == both[first.len() + i] by {}
    if lists(both, key, value) {
        let i = choose|i: int| 0 <= i < both.len() && (#[trigger] both[i]).0 == key && both[i].1@ == value;
        assert(if i < first.len() { both[i] == first[i] } else { both[i] == second[i - first.len()] });
    }
}

/// `listed` accepts the name of every feature `condition` tests, apart
/// from `default`, which every package has.
#[verifier::prophetic]
pub open spec fn tests_declared<F: Fn(&str) -> bool>(condition: Condition, listed: F) -> bool
    decreases condition,
{
    match condition {
        Condition::Feature(name) => name@ == DEFAULT_FEATURE_KEY@ || exists|text: &str|
            text@ == name@ && #[trigger] listed.ensures((text,), true),
        Condition::Not(inner) => tests_declared(*inner, listed),
        Condition::All(items) => forall|i: int|
            0 <= i < items@.len() ==> tests_declared(#[trigger] items@[i], listed),
        Condition::Any(items) => forall|i: int|
            0 <= i < items@.len() ==> tests_declared(#[trigger] items@[i], listed),
        _ => true,
    }
}

/// `condition` tests the feature `name` somewhere.
pub open spec fn tests(condition: Condition, name: Seq<char>) -> bool
    decreases condition,
{
    match condition {
        Condition::Feature(feature) => feature@ == name,
        Condition::Not(inner) => tests(*inner, name),
        Condition::All(items) => exists|i: int|
            0 <= i < items@.len() && tests(#[trigger] items@[i], name),
        Condition::Any(items) => exists|i: int|
            0 <= i < items@.len() && tests(#[trigger] items@[i], name),
        _ => false,
    }
}

} // verus!

impl Condition {
    /// Parse a full `cfg(...)` expression.  The wrapping
    /// `cfg(...)` is required so the parser is symmetric with
    /// the manifest text users write; a manifest takes a key that does
    /// not start with `cfg(` for the name of a target.
    ///
    /// Verus has no model of the text functions that find the wrapping;
    /// `rejects_missing_cfg_prefix` covers it.
    ///
    /// # Errors
    /// Returns [`ConditionParseError::ExpectedCfgPrefix`] when the input is not
    /// wrapped in `cfg(`, [`ConditionParseError::UnbalancedParens`] when the
    /// trailing `)` is missing, and propagates any [`ConditionParseError`] from
    /// parsing the inner expression.
    pub fn parse_cfg(input: &str) -> Result<Self, ConditionParseError> {
        let trimmed = input.trim();
        let inner = trimmed
            .strip_prefix("cfg(")
            .ok_or_else(|| ConditionParseError::ExpectedCfgPrefix(trimmed.to_owned()))?;
        let inner = inner
            .strip_suffix(')')
            .ok_or_else(|| ConditionParseError::UnbalancedParens(trimmed.to_owned()))?;
        Self::parse_inner(inner)
    }

    /// Parse the inner expression of a `cfg(...)` form (no
    /// `cfg(` prefix or trailing `)`).  Useful for the metadata
    /// round-trip path, where we store the inner form.
    ///
    /// # Errors
    /// Returns a [`ConditionParseError`] when the expression is malformed -
    /// e.g. an unsupported key, a missing `=` or quoted value, an empty
    /// `all()`/`any()`, a `not()` of wrong arity, unbalanced parentheses, or
    /// trailing input after the expression.
    pub fn parse_inner(input: &str) -> Result<Self, ConditionParseError> {
        let mut parser = Parser::new(input);
        let cond = parser.parse_condition()?;
        parser.expect_eof()?;
        Ok(cond)
    }

    /// Evaluate this condition against the typed
    /// [`ConditionContext`] - the platform, the set of
    /// features enabled on the owning package, and the detected
    /// compiler identities.  The result is fully determined by
    /// those inputs and the condition's AST - no global state, no
    /// environment lookup, no I/O.
    ///
    /// Contexts that carry no feature information (every
    /// dependency-gating call) use
    /// [`ConditionContext::platform_only`]; this is
    /// correct-by-construction because a feature-referencing `cfg`
    /// is rejected on dependency tables at manifest-load time, so a
    /// `Feature` leaf can only be reached here through a flag table
    /// that threaded the real enabled-feature set in.
    pub fn evaluate(&self, ctx: &ConditionContext<'_>) -> bool {
        // The version test accepts any requirement text and any
        // numeric components. A parse error is a non-match.
        self.evaluate_with(ctx, &|req, major, minor, patch| {
            crate::version_req::parse_lenient(req)
                .is_ok_and(|parsed| parsed.matches(&semver::Version::new(major, minor, patch)))
        })
    }
}

verus! {

pub open spec fn platform_only(c: Condition) -> bool {
    !mentions(c, true) && !mentions(c, false)
}

pub open spec fn field(key: ConditionKey, p: TargetPlatform) -> Seq<char> {
    match key {
        ConditionKey::Os => p.os@,
        ConditionKey::Arch => p.arch@,
        ConditionKey::Family => p.family@,
        ConditionKey::Env => p.env@,
        ConditionKey::Abi => p.abi@,
        ConditionKey::Endian => p.endian@,
        ConditionKey::Target => p.target@,
    }
}

/// Truth of a platform-only `cfg` on the seven supplied values.
pub open spec fn applies(c: Condition, p: TargetPlatform) -> bool
    recommends
        platform_only(c),
    decreases c,
{
    match c {
        Condition::KeyValue { key, value } => field(key, p) == value@,
        Condition::All(items) => forall|i: int|
            0 <= i < items@.len() ==> applies(#[trigger] items@[i], p),
        Condition::Any(items) => exists|i: int|
            0 <= i < items@.len() && applies(#[trigger] items@[i], p),
        Condition::Not(inner) => !applies(*inner, p),
        _ => false,
    }
}

/// A possible result for the supplied platform, enabled features and
/// detected compilers. Version matching is delegated on the original
/// requirement and the zero-padded version of the requested slot.
#[verifier::prophetic]
pub open spec fn evaluates_to<F>(
    condition: Condition,
    ctx: ConditionContext,
    matches_version: F,
    yes: bool,
) -> bool where F: Fn(&str, u64, u64, u64) -> bool,
    decreases condition,
{
    match condition {
        Condition::KeyValue { key, value } => yes == (field(key, *ctx.platform) == value@),
        Condition::Feature(name) => yes == ctx.features.deep_view().contains(name@),
        Condition::CompilerFamily { slot, family } => {
            let id = match slot {
                CompilerSlot::Cc => ctx.cc,
                CompilerSlot::Cxx => ctx.cxx,
            };
            yes == match id {
                Some(id) => id.kind == family,
                None => family is Unknown,
            }
        },
        Condition::CompilerVersionReq { slot, req } => {
            let id = match slot {
                CompilerSlot::Cc => ctx.cc,
                CompilerSlot::Cxx => ctx.cxx,
            };
            match id {
                Some(id) => match id.version {
                    Some(v) => {
                        let minor = match v.minor { Some(n) => n as u64, None => 0 };
                        let patch = match v.patch { Some(n) => n as u64, None => 0 };
                        exists|s: &str| #[trigger] s@ == req@ && matches_version.ensures(
                            (s, v.major as u64, minor, patch), yes,
                        )
                    },
                    None => !yes,
                },
                None => !yes,
            }
        },
        Condition::All(items) => if yes {
            forall|i: int| 0 <= i < items@.len()
                ==> evaluates_to(#[trigger] items@[i], ctx, matches_version, true)
        } else {
            exists|i: int| 0 <= i < items@.len()
                && evaluates_to(#[trigger] items@[i], ctx, matches_version, false)
                && forall|j: int| 0 <= j < i
                    ==> evaluates_to(#[trigger] items@[j], ctx, matches_version, true)
        },
        Condition::Any(items) => if yes {
            exists|i: int| 0 <= i < items@.len()
                && evaluates_to(#[trigger] items@[i], ctx, matches_version, true)
                && forall|j: int| 0 <= j < i
                    ==> evaluates_to(#[trigger] items@[j], ctx, matches_version, false)
        } else {
            forall|i: int| 0 <= i < items@.len()
                ==> evaluates_to(#[trigger] items@[i], ctx, matches_version, false)
        },
        Condition::Not(inner) => evaluates_to(*inner, ctx, matches_version, !yes),
    }
}

/// A version callback need only handle tests reachable before the first
/// deciding operand. Consider every answer its contract permits.
#[verifier::prophetic]
pub open spec fn can_evaluate<F>(
    condition: Condition, ctx: ConditionContext, matches_version: F,
) -> bool where F: Fn(&str, u64, u64, u64) -> bool,
    decreases condition,
{
    match condition {
        Condition::CompilerVersionReq { slot, req } => {
            let id = match slot { CompilerSlot::Cc => ctx.cc, CompilerSlot::Cxx => ctx.cxx };
            id matches Some(id) && id.version matches Some(v) ==>
                forall|s: &str| #[trigger] s@ == req@ ==> matches_version.requires((
                    s, v.major as u64,
                    match v.minor { Some(n) => n as u64, None => 0 },
                    match v.patch { Some(n) => n as u64, None => 0 },
                ))
        },
        Condition::All(items) => {
            forall|i: int| 0 <= i < items@.len()
                && (forall|j: int| 0 <= j < i ==> evaluates_to(
                    #[trigger] items@[j], ctx, matches_version, true,
                )) ==> can_evaluate(#[trigger] items@[i], ctx, matches_version)
        },
        Condition::Any(items) => {
            forall|i: int| 0 <= i < items@.len()
                && (forall|j: int| 0 <= j < i ==> evaluates_to(
                    #[trigger] items@[j], ctx, matches_version, false,
                )) ==> can_evaluate(#[trigger] items@[i], ctx, matches_version)
        },
        Condition::Not(inner) => can_evaluate(*inner, ctx, matches_version),
        _ => true,
    }
}

impl Condition {
    /// For the tables that admit only platform keys the result is
    /// independent of feature selection and toolchain detection.
    /// Version matching can be total, as in the public `evaluate`,
    /// or limited to reachable tests when the result contract applies.
    /// Only conditions testing a feature depend on lawful string ordering
    /// and the set invariant.
    #[verifier::loop_isolation(false)]
    fn evaluate_with<F>(&self, ctx: &ConditionContext<'_>, matches_version: &F) -> (yes: bool)
        where F: Fn(&str, u64, u64, u64) -> bool,
        requires
            mentions(*self, false) ==> {
                ||| forall|r: &str, a: u64, b: u64, c: u64|
                    matches_version.requires((r, a, b, c))
                ||| (!mentions(*self, true) || obeys_cmp::<String>() && btree_set_inv(ctx.features))
                    && can_evaluate(*self, *ctx, *matches_version)
            },
        ensures
            platform_only(*self) ==> yes == applies(*self, *ctx.platform),
            (!mentions(*self, true) || obeys_cmp::<String>() && btree_set_inv(ctx.features))
                ==> evaluates_to(*self, *ctx, *matches_version, yes),
        decreases self,
    {
        broadcast use vstd::std_specs::btree::lemma_btree_set_contains_ensures_if_obeys_cmp_deep_eq;
        proof {
            reveal(vstd::laws_cmp::obeys_cmp_ord);
            reveal(vstd::laws_cmp::obeys_cmp_partial_ord);
            assert(obeys_cmp::<String>() ==> vstd::laws_cmp::obeys_cmp_deep_eq::<String>());
        }
        match self {
            Condition::KeyValue { key, value } => key.lookup(ctx.platform) == value.as_str(),
            Condition::Feature(name) => ctx.features.contains(name),
            Condition::CompilerFamily { slot, family } => {
                let detected = match ctx.identity(*slot) {
                    Some(id) => id.kind,
                    None => crate::compiler::CompilerKind::Unknown,
                };
                detected == *family
            }
            Condition::CompilerVersionReq { slot, req } => {
                let Some(id) = ctx.identity(*slot) else { return false };
                let Some(v) = &id.version else { return false };
                matches_version(
                    req.as_str(),
                    u64::from(v.major),
                    u64::from(v.minor.unwrap_or(0)),
                    u64::from(v.patch.unwrap_or(0)),
                )
            }
            Condition::All(items) => {
                for child in iter: items
                    invariant
                        platform_only(*self) ==> forall|i: int| 0 <= i < iter.index()
                            ==> applies(#[trigger] items@[i], *ctx.platform),
                        (!mentions(*self, true) || obeys_cmp::<String>() && btree_set_inv(ctx.features))
                            ==> forall|i: int| 0 <= i < iter.index()
                                ==> evaluates_to(#[trigger] items@[i], *ctx, *matches_version, true),
                {
                    if !child.evaluate_with(ctx, matches_version) {
                        return false;
                    }
                }
                true
            }
            Condition::Any(items) => {
                for child in iter: items
                    invariant
                        platform_only(*self) ==> forall|i: int| 0 <= i < iter.index()
                            ==> !applies(#[trigger] items@[i], *ctx.platform),
                        (!mentions(*self, true) || obeys_cmp::<String>() && btree_set_inv(ctx.features))
                            ==> forall|i: int| 0 <= i < iter.index()
                                ==> evaluates_to(#[trigger] items@[i], *ctx, *matches_version, false),
                {
                    if child.evaluate_with(ctx, matches_version) {
                        return true;
                    }
                }
                false
            }
            Condition::Not(inner) => !inner.evaluate_with(ctx, matches_version),
        }
    }

    /// Evaluate a condition from a table that rejects feature and
    /// compiler predicates, such as a dependency table. With no compiler
    /// identity the version callback is unreachable even for malformed input.
    pub fn on_platform(&self, platform: &TargetPlatform) -> (yes: bool)
        ensures
            platform_only(*self) ==> yes == applies(*self, *platform),
    {
        self.evaluate_with(&ConditionContext::platform_only(platform), &|_: &str, _, _, _| false)
    }

    /// Whether this condition references any `feature = "..."`
    /// leaf.  Used by the manifest layer to reject feature
    /// conditions on dependency tables (where they would be
    /// circular) while allowing them on flag tables.
    #[verifier::loop_isolation(false)]
    pub fn references_feature(&self) -> (found: bool)
        ensures
            found == mentions(*self, true),
        decreases self,
    {
        match self {
            Condition::Feature(_) => true,
            Condition::KeyValue { .. }
            | Condition::CompilerFamily { .. }
            | Condition::CompilerVersionReq { .. } => false,
            Condition::All(items) | Condition::Any(items) => {
                for item in iter: items
                    invariant
                        forall|j: int| 0 <= j < iter.index() ==> !mentions(#[trigger] items@[j], true),
                {
                    if item.references_feature() {
                        return true;
                    }
                }
                false
            }
            Condition::Not(inner) => inner.references_feature(),
        }
    }

    /// Every `<key> = "<value>"` test of this condition, however deep.
    #[verifier::loop_isolation(false)]
    pub fn platform_tests(&self) -> (tests: Vec<(ConditionKey, &str)>)
        ensures
            forall|key: ConditionKey, value: Seq<char>|
                #[trigger] lists(tests@, key, value) <==> tests_platform(*self, key, value),
        decreases self,
    {
        let mut tests = Vec::new();
        match self {
            Condition::KeyValue { key, value } => {
                tests.push((*key, value.as_str()));
                proof {
                    assert forall|k: ConditionKey, v: Seq<char>|
                        #[trigger] lists(tests@, k, v) <==> tests_platform(*self, k, v) by {
                        if k == *key && v == value@ {
                            assert(tests@[0].0 == k && tests@[0].1@ == v);
                        }
                    }
                };
            }
            Condition::Feature(_)
            | Condition::CompilerFamily { .. }
            | Condition::CompilerVersionReq { .. } => {}
            Condition::All(items) | Condition::Any(items) => {
                for item in iter: items
                    invariant
                        forall|key: ConditionKey, value: Seq<char>|
                            lists(tests@, key, value) <==> exists|j: int|
                                0 <= j < iter.index() && tests_platform(#[trigger] items@[j], key, value),
                {
                    let ghost before = tests@;
                    let mut more = item.platform_tests();
                    let ghost added = more@;
                    tests.append(&mut more);
                    proof {
                        assert forall|key: ConditionKey, value: Seq<char>|
                            lists(tests@, key, value) <==> exists|j: int|
                                0 <= j < iter.index() + 1 && tests_platform(#[trigger] items@[j], key, value) by {
                            lists_in_either(before, added, key, value);
                            assert(tests@ == before + added);
                            assert(lists(added, key, value) == tests_platform(items@[iter.index()], key, value));
                        }
                    };
                }
            }
            Condition::Not(inner) => tests = inner.platform_tests(),
        }
        tests
    }

    /// A feature this condition tests and the package does not declare,
    /// wherever it stands: negated or beside a test that decides alone
    /// it is as much a mistake.  `listed` says whether the `[features]`
    /// table has a name, and has to answer for every one.
    #[verifier::loop_isolation(false)]
    pub fn undeclared_feature<F: Fn(&str) -> bool>(&self, listed: &F) -> (found: Option<&str>)
        requires
            forall|name: &str| listed.requires((name,)),
        ensures
            match found {
                None => tests_declared(*self, *listed),
                Some(name) => {
                    &&& tests(*self, name@)
                    &&& name@ != DEFAULT_FEATURE_KEY@
                    &&& listed.ensures((name,), false)
                },
            },
        decreases self,
    {
        match self {
            Condition::Feature(name) => {
                let name = name.as_str();
                if name == DEFAULT_FEATURE_KEY || listed(name) { None } else { Some(name) }
            }
            Condition::KeyValue { .. }
            | Condition::CompilerFamily { .. }
            | Condition::CompilerVersionReq { .. } => None,
            Condition::All(items) | Condition::Any(items) => {
                for item in iter: items
                    invariant
                        forall|j: int| 0 <= j < iter.index() ==> tests_declared(#[trigger] items@[j], *listed),
                {
                    if let Some(name) = item.undeclared_feature(listed) {
                        return Some(name);
                    }
                }
                None
            }
            Condition::Not(inner) => inner.undeclared_feature(listed),
        }
    }

    /// Whether this condition references any compiler leaf
    /// (`cc` / `cxx` / `cc_version` / `cxx_version`).  Used to reject
    /// compiler conditions where no detected compiler is available:
    /// dependency tables and index entries, toolchain selection, and
    /// conditional sources.
    #[verifier::loop_isolation(false)]
    pub fn references_compiler(&self) -> (found: bool)
        ensures
            found == mentions(*self, false),
        decreases self,
    {
        match self {
            Condition::CompilerFamily { .. } | Condition::CompilerVersionReq { .. } => true,
            Condition::KeyValue { .. } | Condition::Feature(_) => false,
            Condition::All(items) | Condition::Any(items) => {
                for item in iter: items
                    invariant
                        forall|j: int| 0 <= j < iter.index() ==> !mentions(#[trigger] items@[j], false),
                {
                    if item.references_compiler() {
                        return true;
                    }
                }
                false
            }
            Condition::Not(inner) => inner.references_compiler(),
        }
    }
}

} // verus!

impl fmt::Debug for Condition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::KeyValue { key, value } => f
                .debug_struct("KeyValue")
                .field("key", key)
                .field("value", value)
                .finish(),
            Self::Feature(name) => f.debug_tuple("Feature").field(name).finish(),
            Self::CompilerFamily { slot, family } => f
                .debug_struct("CompilerFamily")
                .field("slot", slot)
                .field("family", family)
                .finish(),
            Self::CompilerVersionReq { slot, req } => f
                .debug_struct("CompilerVersionReq")
                .field("slot", slot)
                .field("req", req)
                .finish(),
            Self::All(items) => f.debug_tuple("All").field(items).finish(),
            Self::Any(items) => f.debug_tuple("Any").field(items).finish(),
            Self::Not(inner) => f.debug_tuple("Not").field(inner).finish(),
        }
    }
}

impl fmt::Display for Condition {
    /// Canonical string form.  Round-trips through
    /// [`Condition::parse_inner`].
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Condition::KeyValue { key, value } => write!(f, "{} = \"{}\"", key.as_str(), value),
            Condition::Feature(name) => write!(f, "feature = \"{name}\""),
            Condition::CompilerFamily { slot, family } => {
                write!(f, "{} = \"{}\"", slot.family_key(), family.as_key())
            }
            Condition::CompilerVersionReq { slot, req } => {
                write!(f, "{} = \"{}\"", slot.version_key(), req)
            }
            Condition::All(items) => {
                f.write_str("all(")?;
                write_list(f, items)?;
                f.write_str(")")
            }
            Condition::Any(items) => {
                f.write_str("any(")?;
                write_list(f, items)?;
                f.write_str(")")
            }
            Condition::Not(inner) => write!(f, "not({inner})"),
        }
    }
}

fn write_list(f: &mut fmt::Formatter<'_>, items: &[Condition]) -> fmt::Result {
    for (i, c) in items.iter().enumerate() {
        if i > 0 {
            f.write_str(", ")?;
        }
        write!(f, "{c}")?;
    }
    Ok(())
}

/// Compiler slot a compiler condition tests: the detected C
/// compiler (`cc` / `cc_version` keys) or the detected C++
/// compiler (`cxx` / `cxx_version`).  Deliberately not
/// [`crate::toolchain::ToolKind`], which includes the archiver -
/// conditions support compiler slots only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[verus_verify]
pub enum CompilerSlot {
    Cc,
    Cxx,
}

impl CompilerSlot {
    /// The family-condition cfg key (`cc` / `cxx`).
    pub const fn family_key(self) -> &'static str {
        match self {
            CompilerSlot::Cc => "cc",
            CompilerSlot::Cxx => "cxx",
        }
    }

    /// The version-condition cfg key (`cc_version` / `cxx_version`).
    pub const fn version_key(self) -> &'static str {
        match self {
            CompilerSlot::Cc => "cc_version",
            CompilerSlot::Cxx => "cxx_version",
        }
    }
}

/// Recognized target-condition keys.  Anything else is rejected
/// at parse time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[verus_verify]
pub enum ConditionKey {
    /// Operating system name (`linux`, `macos`, `windows`, …).
    Os,
    /// CPU architecture (`x86_64`, `aarch64`, …).
    Arch,
    /// OS family (`unix`, `windows`, …).
    Family,
    /// Toolchain environment (`gnu`, `musl`, `msvc`, …).
    Env,
    /// Application binary interface flavor (`eabi`, …).
    Abi,
    /// Byte order (`big`, `little`).
    Endian,
    /// The triple [`TargetPlatform::from_triple`] was given, or
    /// `<arch>-<family>-<os>` for [`TargetPlatform::current`].
    Target,
}

impl ConditionKey {
    pub const fn as_str(self) -> &'static str {
        match self {
            ConditionKey::Os => "os",
            ConditionKey::Arch => "arch",
            ConditionKey::Family => "family",
            ConditionKey::Env => "env",
            ConditionKey::Abi => "abi",
            ConditionKey::Endian => "endian",
            ConditionKey::Target => "target",
        }
    }

    #[verus_spec(text => ensures text@ == field(self, *platform))]
    fn lookup(self, platform: &TargetPlatform) -> &str {
        match self {
            ConditionKey::Os => platform.os.as_str(),
            ConditionKey::Arch => platform.arch.as_str(),
            ConditionKey::Family => platform.family.as_str(),
            ConditionKey::Env => platform.env.as_str(),
            ConditionKey::Abi => platform.abi.as_str(),
            ConditionKey::Endian => platform.endian.as_str(),
            ConditionKey::Target => platform.target.as_str(),
        }
    }
}

impl FromStr for ConditionKey {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "os" => Ok(ConditionKey::Os),
            "arch" => Ok(ConditionKey::Arch),
            "family" => Ok(ConditionKey::Family),
            "env" => Ok(ConditionKey::Env),
            "abi" => Ok(ConditionKey::Abi),
            "endian" => Ok(ConditionKey::Endian),
            "target" => Ok(ConditionKey::Target),
            _ => Err(()),
        }
    }
}

/// Normalized description of a host/target platform (os, arch,
/// family, env, abi, endian, target) - one input to
/// [`Condition::evaluate`], not the evaluation context itself
/// (see [`ConditionContext`]).  Each field is a stable,
/// normalized lowercase string; unknown values flow through as
/// the literal `unknown`, which is matchable in `cfg(...)`
/// expressions.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct TargetPlatform {
    pub os: String,
    pub arch: String,
    pub family: String,
    pub env: String,
    pub abi: String,
    pub endian: String,
    pub target: String,
}

impl TargetPlatform {
    /// Best-effort detection of the build machine - the platform
    /// commands like `cabin build` execute on and build for unless
    /// `--target` names another.
    pub fn current() -> Self {
        let os = normalize_os(std::env::consts::OS);
        let arch = normalize_arch(std::env::consts::ARCH);
        let family = normalize_family(std::env::consts::FAMILY, &os);
        let env = normalize_env(&os);
        let abi = "unknown".to_owned();
        let endian = if cfg!(target_endian = "big") {
            "big"
        } else {
            "little"
        }
        .to_owned();
        let target = format!("{arch}-{family}-{os}");
        Self {
            os,
            arch,
            family,
            env,
            abi,
            endian,
            target,
        }
    }
}

impl TargetPlatform {
    /// The platform a `--target` triple names.  `target` is the triple
    /// as given; the other keys are classified from its components the
    /// way compilers spell them (`x86_64-unknown-linux-gnu`,
    /// `aarch64-linux-gnu`, `arm64-apple-ios17.0-simulator`,
    /// `x86_64-w64-mingw32`, `x86_64-pc-windows-msvc`).  The compiler,
    /// not this classification, decides what the triple builds.
    ///
    /// # Errors
    /// Returns [`TargetTripleError`] for a triple with fewer than two
    /// components, an empty component, or no recognized operating
    /// system, and for one that cannot name its build-output directory
    /// on every platform.
    pub fn from_triple(triple: &str) -> Result<Self, TargetTripleError> {
        let parts: Vec<&str> = triple.split('-').collect();
        // The triple also names the build-output directory.
        if parts.len() < 2
            || parts.iter().any(|part| part.is_empty())
            || !triple
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(TargetTripleError::Malformed(triple.to_owned()));
        }
        if let Some(reason) = triple_directory_problem(triple) {
            return Err(TargetTripleError::NotPortable {
                triple: triple.to_owned(),
                reason,
            });
        }
        let named: Vec<(usize, &str)> = parts
            .iter()
            .enumerate()
            .skip(1)
            .filter_map(|(index, part)| triple_os(part).map(|os| (index, os)))
            .collect();
        // `none` is also a vendor (`aarch64-none-linux-gnu`), so it names
        // the OS only when nothing else does.
        let (os_index, mut os) = named
            .iter()
            .find(|(_, os)| *os != "none")
            .or(named.first())
            .copied()
            .ok_or_else(|| TargetTripleError::UnknownOs(triple.to_owned()))?;
        let rest = &parts[os_index + 1..];
        if os == "linux" && rest.iter().any(|part| part.starts_with("android")) {
            os = "android";
        }
        let arch = triple_arch(parts[0]);
        let env = if rest.iter().any(|part| part.starts_with("msvc")) {
            "msvc"
        } else if parts[os_index] == "mingw32" || rest.iter().any(|part| part.starts_with("gnu")) {
            "gnu"
        } else if rest.iter().any(|part| part.starts_with("musl")) {
            "musl"
        } else if matches!(os, "macos" | "ios") {
            "apple"
        } else if os == "linux" && rest.is_empty() {
            // GNU spells `linux-gnu` as `linux` (`x86_64-redhat-linux`).
            "gnu"
        } else {
            "unknown"
        };
        let abi = rest
            .iter()
            .find_map(|part| {
                if part.ends_with("eabihf") {
                    Some("eabihf")
                } else if part.ends_with("eabi") {
                    Some("eabi")
                } else if *part == "simulator" {
                    Some("sim")
                } else if *part == "macabi" {
                    Some("macabi")
                } else {
                    None
                }
            })
            .unwrap_or("unknown");
        let family = if arch.starts_with("wasm") {
            "wasm".to_owned()
        } else {
            normalize_family("", os)
        };
        Ok(Self {
            os: os.to_owned(),
            endian: triple_endian(triple, &arch).to_owned(),
            arch,
            family,
            env: env.to_owned(),
            abi: abi.to_owned(),
            target: triple.to_owned(),
        })
    }

    /// Whether `other` builds for the same machine: equal `arch` and
    /// `os`, and equal `env` unless either side does not know it.
    #[verus_spec(same => ensures same == (
        self.arch@ == other.arch@ && self.os@ == other.os@
            && (self.env@ != "unknown"@ && other.env@ != "unknown"@ ==> self.env@ == other.env@)
    ))]
    pub fn same_machine(&self, other: &Self) -> bool {
        self.arch == other.arch
            && self.os == other.os
            && (self.env == other.env
                || self.env.as_str() == "unknown"
                || other.env.as_str() == "unknown")
    }

    /// Whether the build machine runs this platform's binaries: the
    /// same `os` and `arch`, or x86 on Windows x64.  The build machine's
    /// `env` is a guess (`gnu` on every Linux), so it cannot tell a musl
    /// host from a glibc one.
    pub fn runs_on_build_machine(&self) -> bool {
        let build_machine = Self::current();
        self.os == build_machine.os
            && (self.arch == build_machine.arch
                || (self.os == "windows" && self.arch == "x86" && build_machine.arch == "x86_64"))
    }
}

verus! {

/// Byte order in the architecture component, before the first dash.
/// Only spellings normalized to a common arch need distinguishing.
pub open spec fn big_endian_spelling(triple: Seq<u8>, bare_b: bool) -> bool {
    let arch = match triple.index_of_first(b'-') {
        Some(i) => triple.take(i),
        None => triple,
    };
    ||| arch =~= b"powerpc64"@ || arch =~= b"ppc64"@
    ||| arch =~= b"mips"@ || arch =~= b"mips64"@
    ||| (b"armv"@.is_prefix_of(arch) || b"thumbv"@.is_prefix_of(arch))
        && (if bare_b { arch.last() == b'b' } else { b"eb"@.is_suffix_of(arch) })
    ||| b"riscv32be"@.is_prefix_of(arch) || b"riscv64be"@.is_prefix_of(arch)
}

/// Whether a triple spells the big-endian half of an architecture
/// whose two byte orders share one `arch`, which `same_machine`
/// therefore cannot tell apart: `powerpc64` is `ppc64` and `ppc64le`,
/// `mips` is `mips` and `mipsel`, `mips64` is `mips64` and `mips64el`,
/// `arm` is `armv7` and `armv7eb` or `armv7b`, `riscv64` is `riscv64`
/// and `riscv64be`.
pub fn big_endian(triple: &str, bare_b: bool) -> (big: bool)
    ensures big == big_endian_spelling(triple.spec_bytes(), bare_b),
{
    let bytes = triple.as_bytes();
    let dash = bytes.iter().position(|b: &u8| -> (yes: bool)
        ensures yes == (*b == b'-'),
    { *b == b'-' });
    proof {
        bytes@.index_of_first_ensures(b'-');
    }
    let arch = match dash {
        Some(i) => {
            assert(bytes@.contains(b'-'));
            bytes.split_at(i).0
        },
        None => bytes,
    };
    arch == b"powerpc64" || arch == b"ppc64" || arch == b"mips" || arch == b"mips64"
        || ((arch.starts_with(b"armv") || arch.starts_with(b"thumbv"))
            && if bare_b { arch.last() == Some(&b'b') } else { arch.ends_with(b"eb") })
        || arch.starts_with(b"riscv32be")
        || arch.starts_with(b"riscv64be")
}

/// Architectures with one byte order, big.
spec fn big_endian_arch(arch: Seq<char>) -> bool {
    ||| arch == "aarch64_be"@ || arch == "arceb"@ || arch == "armeb"@
    ||| arch == "armebv7"@ || arch == "armebv7r"@ || arch == "hppa"@
    ||| arch == "hppa1.1"@ || arch == "hppa2.0"@ || arch == "hppa64"@
    ||| arch == "m68k"@ || arch == "microblaze"@ || arch == "mips64eb"@
    ||| arch == "mips64octeon"@ || arch == "mips64r6"@ || arch == "mipseb"@
    ||| arch == "mipsisa32r2"@ || arch == "mipsisa32r6"@ || arch == "mipsisa64r2"@
    ||| arch == "mipsisa64r6"@ || arch == "mipsn32"@ || arch == "mipsn32r6"@
    ||| arch == "or1k"@ || arch == "powerpc"@ || arch == "ppc"@ || arch == "s390"@
    ||| arch == "s390x"@ || arch == "sh4eb"@ || arch == "sparc"@ || arch == "sparc64"@
    ||| arch == "sparcv9"@ || arch == "thumbeb"@
}

/// Architectures that are little-endian unless the triple spells the
/// big-endian half.
spec fn little_endian_arch(arch: Seq<char>) -> bool {
    ||| arch == "aarch64"@ || arch == "alpha"@ || arch == "arm"@ || arch == "arm64ec"@
    ||| arch == "avr"@ || arch == "csky"@ || arch == "hexagon"@ || arch == "i786"@
    ||| arch == "ia64"@ || arch == "loongarch32"@ || arch == "loongarch64"@
    ||| arch == "microblazeel"@ || arch == "mips"@ || arch == "mips64"@
    ||| arch == "mips64r6el"@ || arch == "mipsisa32r6el"@ || arch == "mipsisa64r6el"@
    ||| arch == "mipsn32el"@ || arch == "mipsn32r6el"@ || arch == "msp430"@
    ||| arch == "powerpc64"@ || arch == "powerpcle"@ || arch == "ppcle"@
    ||| arch == "riscv32"@ || arch == "riscv64"@ || arch == "sparcel"@
    ||| arch == "wasm32"@ || arch == "wasm64"@ || arch == "x86"@ || arch == "x86_64"@
    ||| arch == "x86_64h"@
}

/// The `endian` key for `triple`, whose `arch` key is `arch`.  It is
/// `unknown` for a name the compilers read differently - GCC builds
/// `armv7b` big-endian on Linux and FreeBSD, LLVM little-endian - and
/// for an architecture whose order the triple does not settle.
fn triple_endian(triple: &str, arch: &str) -> (endian: &'static str)
    ensures
        endian@ == if big_endian_spelling(triple.spec_bytes(), false) || big_endian_arch(arch@) {
            "big"@
        } else if little_endian_arch(arch@) && !big_endian_spelling(triple.spec_bytes(), true) {
            "little"@
        } else {
            "unknown"@
        },
{
    if big_endian(triple, false)
        || arch == "aarch64_be" || arch == "arceb" || arch == "armeb"
        || arch == "armebv7" || arch == "armebv7r" || arch == "hppa"
        || arch == "hppa1.1" || arch == "hppa2.0" || arch == "hppa64" || arch == "m68k"
        || arch == "microblaze" || arch == "mips64eb" || arch == "mips64octeon"
        || arch == "mips64r6" || arch == "mipseb" || arch == "mipsisa32r2"
        || arch == "mipsisa32r6" || arch == "mipsisa64r2" || arch == "mipsisa64r6"
        || arch == "mipsn32" || arch == "mipsn32r6" || arch == "or1k"
        || arch == "powerpc" || arch == "ppc" || arch == "s390" || arch == "s390x"
        || arch == "sh4eb" || arch == "sparc" || arch == "sparc64" || arch == "sparcv9"
        || arch == "thumbeb"
    {
        "big"
    } else if !big_endian(triple, true)
        && (arch == "aarch64" || arch == "alpha" || arch == "arm" || arch == "arm64ec"
            || arch == "avr" || arch == "csky" || arch == "hexagon" || arch == "i786"
            || arch == "ia64" || arch == "loongarch32" || arch == "loongarch64"
            || arch == "microblazeel" || arch == "mips" || arch == "mips64"
            || arch == "mips64r6el" || arch == "mipsisa32r6el" || arch == "mipsisa64r6el"
            || arch == "mipsn32el" || arch == "mipsn32r6el" || arch == "msp430"
            || arch == "powerpc64" || arch == "powerpcle" || arch == "ppcle"
            || arch == "riscv32" || arch == "riscv64" || arch == "sparcel"
            || arch == "wasm32" || arch == "wasm64" || arch == "x86" || arch == "x86_64"
            || arch == "x86_64h")
    {
        "little"
    } else {
        "unknown"
    }
}

} // verus!

/// Why Cabin rejects a target triple.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TargetTripleError {
    #[error("malformed target triple {0:?}; expected `<arch>-<vendor>-<os>[-<env>]`")]
    Malformed(String),
    #[error("target triple {0:?} names no operating system Cabin recognizes")]
    UnknownOs(String),
    #[error("target triple {triple:?} cannot name its build directory on every platform: {reason}")]
    NotPortable {
        triple: String,
        reason: &'static str,
    },
}

/// Why `triple`, already within the triple alphabet, would name a
/// build directory another triple or a device shares on some platform.
fn triple_directory_problem(triple: &str) -> Option<&'static str> {
    // Triples are lowercase; any other spelling would share its
    // directory with the lowercase one on case-insensitive filesystems.
    if triple.bytes().any(|b| b.is_ascii_uppercase()) {
        return Some(
            "it has an uppercase letter, and on a case-insensitive filesystem it would share \
             the lowercase spelling's directory; spell target triples in lowercase",
        );
    }
    match cabin_fs::path::component_portability(triple)? {
        cabin_fs::path::PortabilityViolation::TrailingDot => {
            Some("it ends with `.`, which Windows drops from directory names")
        }
        cabin_fs::path::PortabilityViolation::WindowsDeviceName => {
            Some("the part before its first `.` is a Windows device name")
        }
        // Of the rest, the character checks above leave the name rules.
        other => Some(other.detail()),
    }
}

/// The `os` key an operating-system component of a triple names.
fn triple_os(part: &str) -> Option<&'static str> {
    const PREFIXES: [(&str, &str); 12] = [
        ("linux", "linux"),
        ("darwin", "macos"),
        ("macos", "macos"),
        ("ios", "ios"),
        ("windows", "windows"),
        ("win32", "windows"),
        ("mingw32", "windows"),
        ("freebsd", "freebsd"),
        ("netbsd", "netbsd"),
        ("openbsd", "openbsd"),
        ("dragonfly", "dragonfly"),
        ("wasi", "wasi"),
    ];
    if matches!(part, "none" | "elf") {
        return Some("none");
    }
    PREFIXES
        .iter()
        .find(|(prefix, _)| part.starts_with(prefix))
        .map(|(_, os)| *os)
}

/// The `arch` key for a triple's first component, spelled as
/// `std::env::consts::ARCH` spells the build machine's.
fn triple_arch(part: &str) -> String {
    match part {
        "amd64" => "x86_64",
        "arm64" | "arm64e" => "aarch64",
        "i386" | "i486" | "i586" | "i686" => "x86",
        // `std::env::consts::ARCH` names one architecture per endianness pair.
        "powerpc64le" | "ppc64le" | "ppc64" => "powerpc64",
        "mipsel" => "mips",
        "mips64el" => "mips64",
        _ if part.starts_with("armv") || part.starts_with("thumbv") => "arm",
        _ if part.starts_with("riscv64") => "riscv64",
        _ if part.starts_with("riscv32") => "riscv32",
        other => other,
    }
    .to_owned()
}

fn normalize_os(raw: &str) -> String {
    match raw {
        "linux" | "macos" | "windows" | "freebsd" | "openbsd" | "netbsd" | "dragonfly"
        | "android" | "ios" => raw.to_owned(),
        // Map common aliases.
        "darwin" => "macos".to_owned(),
        "" => "unknown".to_owned(),
        other => other.to_owned(),
    }
}

fn normalize_arch(raw: &str) -> String {
    match raw {
        "x86_64" | "aarch64" | "arm" | "riscv64" | "wasm32" => raw.to_owned(),
        "" => "unknown".to_owned(),
        other => other.to_owned(),
    }
}

fn normalize_family(raw: &str, os: &str) -> String {
    match raw {
        "unix" | "windows" | "wasm" => raw.to_owned(),
        _ => match os {
            "linux" | "macos" | "freebsd" | "openbsd" | "netbsd" | "dragonfly" | "android"
            | "ios" => "unix".to_owned(),
            "windows" => "windows".to_owned(),
            _ => "unknown".to_owned(),
        },
    }
}

fn normalize_env(os: &str) -> String {
    // The host environment cannot be detected from the Rust
    // standard library alone.  We map the obvious cases so users
    // can write `cfg(env = "gnu")` etc., and fall back to
    // `unknown` everywhere else so unsupported queries are
    // explicit rather than silently false.
    match os {
        "linux" => "gnu".to_owned(),
        "macos" | "ios" => "apple".to_owned(),
        "windows" => "msvc".to_owned(),
        _ => "unknown".to_owned(),
    }
}

/// Evaluation context for [`Condition::evaluate`].  Bundles the
/// platform, the owning package's enabled-feature set, and
/// the detected compiler identities so each leaf kind reads the
/// input it is defined over.  Platform-only call sites (dependency
/// gating, toolchain selection, conditional sources) use
/// [`ConditionContext::platform_only`]; compiler identities are
/// attached only on the flag-resolution path, the only place
/// compiler-referencing leaves are reachable (the manifest layer
/// rejects them elsewhere).
#[derive(Debug, Clone, Copy)]
#[verus_verify]
pub struct ConditionContext<'a> {
    pub platform: &'a TargetPlatform,
    pub features: &'a BTreeSet<String>,
    /// Detected C compiler identity, when detection has run and
    /// resolved a C compiler.
    pub cc: Option<&'a crate::compiler::CompilerIdentity>,
    /// Detected C++ compiler identity, when detection has run.
    pub cxx: Option<&'a crate::compiler::CompilerIdentity>,
}

verus! {

exec static EMPTY_FEATURES: BTreeSet<String>
    ensures EMPTY_FEATURES@ == Set::<String>::empty(),
{
    BTreeSet::new()
}

impl<'a> ConditionContext<'a> {
    /// Evaluate without features or detected compilers. The manifest
    /// and index loaders reject both kinds of predicate on dependencies.
    /// Toolchain selection and conditional sources have the same restriction.
    pub fn platform_only(platform: &'a TargetPlatform) -> (ctx: Self)
        ensures
            ctx.platform == platform,
            ctx.features@ == Set::<String>::empty(),
            ctx.cc is None,
            ctx.cxx is None,
    {
        Self {
            platform,
            features: &EMPTY_FEATURES,
            cc: None,
            cxx: None,
        }
    }
}

} // verus!

impl<'a> ConditionContext<'a> {
    /// Platform + enabled-feature evaluation (no detected
    /// compilers attached yet).
    pub fn with_features(platform: &'a TargetPlatform, features: &'a BTreeSet<String>) -> Self {
        Self {
            platform,
            features,
            cc: None,
            cxx: None,
        }
    }

    /// Attach detected compiler identities (flag-resolution path).
    #[must_use]
    pub fn with_compilers(
        mut self,
        cc: Option<&'a crate::compiler::CompilerIdentity>,
        cxx: Option<&'a crate::compiler::CompilerIdentity>,
    ) -> Self {
        self.cc = cc;
        self.cxx = cxx;
        self
    }

    /// Detected identity for `slot`, when available.
    #[verus_spec(id => ensures id == match slot {
        CompilerSlot::Cc => self.cc,
        CompilerSlot::Cxx => self.cxx,
    })]
    pub fn identity(&self, slot: CompilerSlot) -> Option<&'a crate::compiler::CompilerIdentity> {
        match slot {
            CompilerSlot::Cc => self.cc,
            CompilerSlot::Cxx => self.cxx,
        }
    }
}

// ---------------------------------------------------------------
// Parser.
// ---------------------------------------------------------------

/// Errors produced while parsing a `cfg(...)` expression.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ConditionParseError {
    #[error("expected a `cfg(...)` expression but found {0:?}")]
    ExpectedCfgPrefix(String),

    #[error("`cfg(...)` expression has unbalanced parentheses: {0:?}")]
    UnbalancedParens(String),

    #[error(
        "unsupported target cfg key {key:?}; supported keys are os, arch, family, env, abi, endian, target, cc, cxx, cc_version, cxx_version, and feature"
    )]
    UnsupportedKey { key: String },

    #[error(
        "unknown compiler family {value:?} for cfg key {key:?}; supported families are clang, apple-clang, clang-cl, gcc, msvc, and unknown"
    )]
    UnknownCompilerFamily { key: String, value: String },

    #[error("invalid version requirement {value:?} for cfg key {key:?}: {message}")]
    InvalidCompilerVersionReq {
        key: String,
        value: String,
        message: String,
    },

    #[error("expected `=` after key {key:?} in cfg expression")]
    ExpectedEquals { key: String },

    #[error("expected a quoted string value for key {key:?} in cfg expression; got {found:?}")]
    ExpectedQuotedValue { key: String, found: String },

    #[error("unterminated string literal in cfg expression: {0:?}")]
    UnterminatedString(String),

    #[error("trailing input after cfg expression: {0:?}")]
    TrailingInput(String),

    #[error("`all()` requires at least one condition")]
    EmptyAll,

    #[error("`any()` requires at least one condition")]
    EmptyAny,

    #[error("`not()` takes exactly one condition; found {0}")]
    NotArity(usize),

    #[error("cfg expression nests more than {limit} levels deep")]
    NestingTooDeep { limit: usize },

    #[error("expected `(` after {0}")]
    ExpectedOpenParen(&'static str),

    #[error("expected `)` to close {0}")]
    ExpectedCloseParen(&'static str),

    #[error("unexpected token in cfg expression: {0:?}")]
    UnexpectedToken(String),

    #[error("empty cfg expression")]
    Empty,
}

/// Maximum nesting depth the cfg parser accepts, counting the innermost
/// predicate as one level: `os = "linux"` is depth 1, `not(os = "linux")`
/// is depth 2.
///
/// Parsing is recursive descent, so an expression's nesting depth is the
/// native stack depth it consumes - and the text is untrusted at every
/// entry point (a `[target.'cfg(...)']` manifest key, a registry index
/// entry's `target`, a downloaded package's `cabin-metadata.json`).
/// Uncapped, a few hundred KB of `not(` exhausts the stack and aborts the
/// process instead of reporting a parse error.  Real predicates nest two
/// or three levels, so this leaves wide margin.  It also bounds the
/// recursive walks over a parsed tree - `evaluate`, `Display`, the derived
/// traits, and the compiler's `Drop` glue - because the parser is the only
/// in-tree source of a combinator.  The recursive variants are public, so
/// that is a property of the callers, not of the type: a new constructor
/// that nests conditions has to bound its own depth.
const MAX_CONDITION_DEPTH: usize = 32;

struct Parser<'a> {
    src: &'a str,
    pos: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            depth: 0,
        }
    }

    fn skip_whitespace(&mut self) {
        while let Some(c) = self.peek_char() {
            if c.is_whitespace() {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
    }

    fn peek_char(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn expect_eof(&mut self) -> Result<(), ConditionParseError> {
        self.skip_whitespace();
        if self.pos < self.src.len() {
            Err(ConditionParseError::TrailingInput(
                self.src[self.pos..].to_owned(),
            ))
        } else {
            Ok(())
        }
    }

    /// Depth-guarded entry to `parse_condition_body`.  Every recursive
    /// descent into a nested expression goes through here; reaching the
    /// body directly would bypass the [`MAX_CONDITION_DEPTH`] guard.
    fn parse_condition(&mut self) -> Result<Condition, ConditionParseError> {
        // Checked before the increment so no error path leaves `depth`
        // raised: a parser that kept going after one would then reject
        // shallow siblings.
        if self.depth >= MAX_CONDITION_DEPTH {
            return Err(ConditionParseError::NestingTooDeep {
                limit: MAX_CONDITION_DEPTH,
            });
        }
        self.depth += 1;
        let parsed = self.parse_condition_body();
        self.depth -= 1;
        parsed
    }

    fn parse_condition_body(&mut self) -> Result<Condition, ConditionParseError> {
        self.skip_whitespace();
        if self.pos >= self.src.len() {
            return Err(ConditionParseError::Empty);
        }
        // Read an identifier.  It is either a combinator (`all`,
        // `any`, `not`) or a key in the recognized set.
        let ident = self.read_ident()?;
        self.skip_whitespace();
        match ident.as_str() {
            "all" => {
                self.expect_open_paren("all")?;
                let items = self.parse_condition_list()?;
                self.expect_close_paren("all")?;
                if items.is_empty() {
                    return Err(ConditionParseError::EmptyAll);
                }
                Ok(Condition::All(items))
            }
            "any" => {
                self.expect_open_paren("any")?;
                let items = self.parse_condition_list()?;
                self.expect_close_paren("any")?;
                if items.is_empty() {
                    return Err(ConditionParseError::EmptyAny);
                }
                Ok(Condition::Any(items))
            }
            "not" => {
                self.expect_open_paren("not")?;
                let items = self.parse_condition_list()?;
                self.expect_close_paren("not")?;
                if items.len() != 1 {
                    return Err(ConditionParseError::NotArity(items.len()));
                }
                let inner = items.into_iter().next().expect("len==1 above");
                Ok(Condition::Not(Box::new(inner)))
            }
            other => self.parse_leaf(other),
        }
    }

    /// Parse a leaf condition of the `key = "value"` shape.  This
    /// covers `feature`, the compiler-family (`cc`/`cxx`) and
    /// compiler-version (`cc_version`/`cxx_version`) keys, and the
    /// platform keys - everything that is not an `all`/`any`/`not`
    /// combinator.
    fn parse_leaf(&mut self, key: &str) -> Result<Condition, ConditionParseError> {
        self.skip_whitespace();
        if self.peek_char() != Some('=') {
            return Err(ConditionParseError::ExpectedEquals {
                key: key.to_owned(),
            });
        }
        self.pos += 1;
        self.skip_whitespace();
        let value = self.read_quoted_string(key)?;
        let family_slot = match key {
            "cc" => Some(CompilerSlot::Cc),
            "cxx" => Some(CompilerSlot::Cxx),
            _ => None,
        };
        if let Some(slot) = family_slot {
            let family = crate::compiler::CompilerKind::from_key(&value).ok_or_else(|| {
                ConditionParseError::UnknownCompilerFamily {
                    key: key.to_owned(),
                    value: value.clone(),
                }
            })?;
            return Ok(Condition::CompilerFamily { slot, family });
        }
        let version_slot = match key {
            "cc_version" => Some(CompilerSlot::Cc),
            "cxx_version" => Some(CompilerSlot::Cxx),
            _ => None,
        };
        if let Some(slot) = version_slot {
            if let Err(err) = crate::version_req::parse_lenient(&value) {
                return Err(ConditionParseError::InvalidCompilerVersionReq {
                    key: key.to_owned(),
                    value,
                    message: err.to_string(),
                });
            }
            return Ok(Condition::CompilerVersionReq { slot, req: value });
        }
        if key == "feature" {
            Ok(Condition::Feature(value))
        } else {
            let key =
                ConditionKey::from_str(key).map_err(|()| ConditionParseError::UnsupportedKey {
                    key: key.to_owned(),
                })?;
            Ok(Condition::KeyValue { key, value })
        }
    }

    fn parse_condition_list(&mut self) -> Result<Vec<Condition>, ConditionParseError> {
        let mut items = Vec::new();
        self.skip_whitespace();
        if self.peek_char() == Some(')') {
            return Ok(items);
        }
        loop {
            let cond = self.parse_condition()?;
            items.push(cond);
            self.skip_whitespace();
            match self.peek_char() {
                Some(',') => {
                    self.pos += 1;
                    self.skip_whitespace();
                }
                _ => break,
            }
        }
        Ok(items)
    }

    fn expect_open_paren(&mut self, what: &'static str) -> Result<(), ConditionParseError> {
        self.skip_whitespace();
        if self.peek_char() == Some('(') {
            self.pos += 1;
            Ok(())
        } else {
            Err(ConditionParseError::ExpectedOpenParen(what))
        }
    }

    fn expect_close_paren(&mut self, what: &'static str) -> Result<(), ConditionParseError> {
        self.skip_whitespace();
        if self.peek_char() == Some(')') {
            self.pos += 1;
            Ok(())
        } else {
            Err(ConditionParseError::ExpectedCloseParen(what))
        }
    }

    fn read_ident(&mut self) -> Result<String, ConditionParseError> {
        let start = self.pos;
        while let Some(c) = self.peek_char() {
            if c.is_ascii_alphanumeric() || c == '_' {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
        if start == self.pos {
            return Err(ConditionParseError::UnexpectedToken(
                self.src[self.pos..].to_owned(),
            ));
        }
        Ok(self.src[start..self.pos].to_owned())
    }

    fn read_quoted_string(&mut self, key: &str) -> Result<String, ConditionParseError> {
        if self.peek_char() != Some('"') {
            // Capture the offending token (rest of input up to a
            // delimiter) so the error message can show what we
            // saw.
            let rest_start = self.pos;
            while let Some(c) = self.peek_char() {
                if c == ',' || c == ')' || c.is_whitespace() {
                    break;
                }
                self.pos += c.len_utf8();
            }
            return Err(ConditionParseError::ExpectedQuotedValue {
                key: key.to_owned(),
                found: self.src[rest_start..self.pos].to_owned(),
            });
        }
        self.pos += 1;
        let start = self.pos;
        while let Some(c) = self.peek_char() {
            if c == '"' {
                let value = self.src[start..self.pos].to_owned();
                self.pos += 1;
                return Ok(value);
            }
            self.pos += c.len_utf8();
        }
        Err(ConditionParseError::UnterminatedString(
            self.src[start..].to_owned(),
        ))
    }
}

// ---------------------------------------------------------------
// Serde - Condition serializes as its canonical inner-expression
// string form so on-disk metadata stays compact and stable.
// ---------------------------------------------------------------

impl Serialize for Condition {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Condition {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Condition::parse_inner(&raw).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::{CompilerIdentity, CompilerKind, CompilerVersion};
    use std::assert_matches;

    fn identity(kind: CompilerKind, version: &str) -> CompilerIdentity {
        CompilerIdentity {
            kind,
            version: CompilerVersion::parse(version),
            target: None,
            raw_version_line: format!("{kind} {version}"),
        }
    }

    fn ctx_with_cxx<'a>(
        platform: &'a TargetPlatform,
        cxx: &'a CompilerIdentity,
    ) -> ConditionContext<'a> {
        ConditionContext::platform_only(platform).with_compilers(None, Some(cxx))
    }

    #[test]
    fn classifies_target_triples() {
        // Each triple's `arch os family env abi`.
        for (triple, expected) in [
            ("x86_64-unknown-linux-gnu", "x86_64 linux unix gnu unknown"),
            ("aarch64-linux-gnu", "aarch64 linux unix gnu unknown"),
            ("x86_64-alpine-linux-musl", "x86_64 linux unix musl unknown"),
            ("armv7-unknown-linux-gnueabihf", "arm linux unix gnu eabihf"),
            ("aarch64-none-linux-gnu", "aarch64 linux unix gnu unknown"),
            ("x86_64-redhat-linux", "x86_64 linux unix gnu unknown"),
            ("ppc64le-redhat-linux", "powerpc64 linux unix gnu unknown"),
            (
                "riscv64gc-unknown-linux-gnu",
                "riscv64 linux unix gnu unknown",
            ),
            (
                "aarch64-linux-android21",
                "aarch64 android unix unknown unknown",
            ),
            ("x86_64-apple-macos13", "x86_64 macos unix apple unknown"),
            (
                "arm64-apple-darwin25.0.0",
                "aarch64 macos unix apple unknown",
            ),
            (
                "arm64-apple-ios17.0-simulator",
                "aarch64 ios unix apple sim",
            ),
            (
                "x86_64-pc-windows-msvc",
                "x86_64 windows windows msvc unknown",
            ),
            ("x86_64-w64-mingw32", "x86_64 windows windows gnu unknown"),
            ("i686-w64-windows-gnu", "x86 windows windows gnu unknown"),
            ("wasm32-wasi", "wasm32 wasi wasm unknown unknown"),
            ("arm-none-eabi", "arm none unknown unknown eabi"),
        ] {
            let platform = TargetPlatform::from_triple(triple).unwrap();
            let actual = [
                &platform.arch,
                &platform.os,
                &platform.family,
                &platform.env,
                &platform.abi,
            ]
            .map(String::as_str)
            .join(" ");
            assert_eq!(actual, expected, "{triple}");
            assert_eq!(platform.target, triple);
        }
        for bad in [
            "",
            "x86_64",
            "x86_64--linux",
            "x86_64-unknown-plan10",
            "x86_64-unknown-linux/../gnu",
        ] {
            assert!(TargetPlatform::from_triple(bad).is_err(), "{bad}");
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)] // one row per triple
    fn a_triple_names_its_byte_order() {
        for (order, triples) in [
            (
                "big",
                &[
                    "s390x-unknown-linux-gnu",
                    "s390-ibm-linux-gnu",
                    "powerpc64-unknown-linux-gnu",
                    "ppc64-redhat-linux",
                    "powerpc-unknown-freebsd",
                    "ppc-linux-gnu",
                    "sparc-unknown-linux-gnu",
                    "sparc64-unknown-netbsd",
                    "sparcv9-unknown-linux-gnu",
                    "m68k-linux-gnu",
                    "hppa-linux-gnu",
                    "hppa2.0-unknown-linux-gnu",
                    "aarch64_be-unknown-linux-gnu",
                    "mips-linux-gnu",
                    "mips64-linux-gnuabi64",
                    "mips64r6-unknown-linux-gnu",
                    "mipsisa32r6-linux-gnu",
                    "mipsisa64r6-linux-gnuabi64",
                    "armeb-unknown-linux-gnueabi",
                    "armebv7r-none-eabi",
                    "armv7eb-unknown-linux-gnueabi",
                    "thumbv7eb-none-eabi",
                    "riscv32be-unknown-elf",
                    "riscv64be-unknown-linux-gnu",
                    "armebv7-none-eabi",
                    "thumbeb-none-eabi",
                    "mipseb-linux-gnu",
                    "mips64eb-linux-gnuabi64",
                    "mipsn32-linux-gnu",
                    "mipsn32r6-linux-gnu",
                    "mipsisa32r2-linux-gnu",
                    "mipsisa64r2-linux-gnuabi64",
                    "mips64octeon-linux-gnu",
                    "hppa1.1-linux-gnu",
                    "hppa64-linux-gnu",
                    "or1k-linux-musl",
                    "microblaze-linux-gnu",
                    "sh4eb-linux-gnu",
                    "arceb-linux-uclibc",
                ][..],
            ),
            (
                "little",
                &[
                    "x86_64-unknown-linux-gnu",
                    "i686-w64-mingw32",
                    "i786-pc-linux-gnu",
                    "x86_64h-apple-darwin",
                    "arm64-apple-ios17.0-simulator",
                    "arm64ec-pc-windows-msvc",
                    "aarch64-linux-android21",
                    "arm-none-eabi",
                    "armv7-unknown-linux-gnueabihf",
                    "thumbv7em-none-eabihf",
                    "powerpc64le-linux-gnu",
                    "ppc64le-redhat-linux",
                    "powerpcle-unknown-linux-gnu",
                    "mipsel-linux-gnu",
                    "mips64el-linux-gnuabi64",
                    "mips64r6el-unknown-linux-gnu",
                    "mipsisa32r6el-linux-gnu",
                    "mipsisa64r6el-linux-gnuabi64",
                    "riscv32-unknown-elf",
                    "riscv64gc-unknown-linux-gnu",
                    "loongarch32-unknown-linux-gnu",
                    "loongarch64-linux-gnu",
                    "alpha-linux-gnu",
                    "ia64-linux-gnu",
                    "hexagon-unknown-linux-musl",
                    "csky-unknown-linux-gnuabiv2",
                    "avr-none-elf",
                    "msp430-none-elf",
                    "wasm32-wasi",
                    "wasm64-wasi",
                    "microblazeel-linux-gnu",
                    "ppcle-linux-gnu",
                    "sparcel-none-elf",
                    "mipsn32el-linux-gnu",
                    "mipsn32r6el-linux-gnu",
                ][..],
            ),
            (
                "unknown",
                &[
                    // GCC on Linux and LLVM read `armv7b` differently.
                    "armv7b-unknown-linux-gnueabi",
                    "thumbv7b-unknown-linux-gnueabi",
                    "sh4-linux-gnu",
                    "xtensa-esp32-elf",
                ][..],
            ),
        ] {
            for triple in triples {
                let platform = TargetPlatform::from_triple(triple).unwrap();
                assert_eq!(platform.endian, order, "{triple}");
                let ctx = ConditionContext::platform_only(&platform);
                for value in ["big", "little", "unknown"] {
                    let cond = Condition::parse_cfg(&format!("cfg(endian = {value:?})")).unwrap();
                    assert_eq!(cond.evaluate(&ctx), value == order, "{triple} {value}");
                }
            }
        }
    }

    #[test]
    fn triples_windows_or_case_folding_would_alias_are_rejected() {
        for (bad, reason) in [
            ("X86_64-unknown-linux-gnu", "uppercase"),
            ("x86_64-Apple-darwin", "uppercase"),
            ("x86_64-unknown-linux-gnu.", "ends with `.`"),
            ("aarch64-linux.", "ends with `.`"),
            ("nul.x-linux", "device name"),
            ("com1.a-linux", "device name"),
            ("lpt9.a-linux-gnu", "device name"),
        ] {
            let err = TargetPlatform::from_triple(bad).unwrap_err();
            assert!(
                matches!(&err, TargetTripleError::NotPortable { .. })
                    && err.to_string().contains(reason),
                "{bad}: {err}"
            );
        }
        // Dots elsewhere and device-like text past the first `.` stay valid.
        for good in [
            "arm64-apple-ios17.0-simulator",
            "con-x-linux",
            "x86_64-nul.aux-linux",
        ] {
            TargetPlatform::from_triple(good).unwrap();
        }
    }

    #[test]
    fn build_machine_ignores_env() {
        let host = TargetPlatform::current();
        let musl = TargetPlatform {
            env: "musl".to_owned(),
            ..host.clone()
        };
        assert!(musl.runs_on_build_machine());
        let other_arch = TargetPlatform {
            arch: "riscv32".to_owned(),
            ..host
        };
        assert!(!other_arch.runs_on_build_machine());
    }

    #[test]
    fn same_machine_ignores_unknown_env() {
        let msvc = TargetPlatform::from_triple("x86_64-pc-windows-msvc").unwrap();
        let bare = TargetPlatform::from_triple("x86_64-pc-windows").unwrap();
        let gnu = TargetPlatform::from_triple("x86_64-pc-windows-gnu").unwrap();
        let arm = TargetPlatform::from_triple("aarch64-pc-windows-msvc").unwrap();
        assert!(msvc.same_machine(&bare));
        assert!(!msvc.same_machine(&gnu));
        assert!(!msvc.same_machine(&arm));
    }

    #[test]
    fn parses_compiler_family_keys() {
        let cond = Condition::parse_cfg(r#"cfg(cxx = "clang")"#).unwrap();
        assert_eq!(
            cond,
            Condition::CompilerFamily {
                slot: CompilerSlot::Cxx,
                family: CompilerKind::Clang
            }
        );
        let cond = Condition::parse_cfg(r#"cfg(cc = "gcc")"#).unwrap();
        assert_eq!(
            cond,
            Condition::CompilerFamily {
                slot: CompilerSlot::Cc,
                family: CompilerKind::Gcc
            }
        );
    }

    #[test]
    fn parses_compiler_version_keys() {
        let cond = Condition::parse_cfg(r#"cfg(cxx_version = ">=18")"#).unwrap();
        assert_eq!(
            cond,
            Condition::CompilerVersionReq {
                slot: CompilerSlot::Cxx,
                req: ">=18".to_owned()
            }
        );
        assert!(Condition::parse_cfg(r#"cfg(cc_version = ">=12, <15")"#).is_ok());
    }

    #[test]
    fn rejects_unknown_compiler_family_value() {
        for bad in ["clang++", "Clang", "g++", "icc", ""] {
            let raw = format!(r#"cfg(cxx = "{bad}")"#);
            match Condition::parse_cfg(&raw).unwrap_err() {
                ConditionParseError::UnknownCompilerFamily { key, value } => {
                    assert_eq!(key, "cxx");
                    assert_eq!(value, bad);
                }
                other => panic!("{raw}: unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn rejects_invalid_compiler_version_req() {
        match Condition::parse_cfg(r#"cfg(cxx_version = "not a req")"#).unwrap_err() {
            ConditionParseError::InvalidCompilerVersionReq { key, value, .. } => {
                assert_eq!(key, "cxx_version");
                assert_eq!(value, "not a req");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn evaluates_compiler_family_against_detected_identity() {
        let platform = linux_x86_64();
        let clang = identity(CompilerKind::Clang, "18.1.3");
        let ctx = ctx_with_cxx(&platform, &clang);
        assert!(
            Condition::parse_cfg(r#"cfg(cxx = "clang")"#)
                .unwrap()
                .evaluate(&ctx)
        );
        assert!(
            !Condition::parse_cfg(r#"cfg(cxx = "gcc")"#)
                .unwrap()
                .evaluate(&ctx)
        );
        // The cc slot is unresolved in this context: family "unknown"
        // matches.
        assert!(
            Condition::parse_cfg(r#"cfg(cc = "unknown")"#)
                .unwrap()
                .evaluate(&ctx)
        );
        assert!(
            !Condition::parse_cfg(r#"cfg(cc = "clang")"#)
                .unwrap()
                .evaluate(&ctx)
        );
    }

    #[test]
    fn evaluates_compiler_version_with_semver_partial_semantics() {
        let platform = linux_x86_64();
        let clang18 = identity(CompilerKind::Clang, "18.1.3");
        let ctx = ctx_with_cxx(&platform, &clang18);
        for (req, expect) in [
            (">=18", true),
            (">18", false), // semver partial: >18 means 19.0.0+
            ("18", true),   // bare = caret: any 18.x
            ("=18", true),
            (">=16, <19", true),
            (">=19", false),
            ("<18", false),
        ] {
            let raw = format!(r#"cfg(cxx_version = "{req}")"#);
            let cond = Condition::parse_cfg(&raw).unwrap();
            assert_eq!(cond.evaluate(&ctx), expect, "{req} vs 18.1.3");
        }
    }

    #[test]
    fn compiler_versions_use_the_requested_language() {
        let platform = linux_x86_64();
        let gcc = identity(CompilerKind::Gcc, "12.3");
        let clang = identity(CompilerKind::Clang, "18.1.3");
        let ctx =
            ConditionContext::platform_only(&platform).with_compilers(Some(&gcc), Some(&clang));
        let cond =
            Condition::parse_cfg(r#"cfg(all(cc_version = "=12.3.0", cxx_version = "=18.1.3"))"#)
                .unwrap();
        assert!(cond.evaluate(&ctx));
    }

    #[test]
    fn version_checks_stop_at_the_deciding_child() {
        let platform = linux_x86_64();
        let cc = identity(CompilerKind::Gcc, "12");
        let cxx = identity(CompilerKind::Clang, "18.1");
        let ctx = ConditionContext::platform_only(&platform).with_compilers(Some(&cc), Some(&cxx));
        let condition = Condition::parse_cfg(
            r#"cfg(any(all(cc_version = ">=13", cxx_version = "<17"), cxx_version = ">=18", cc_version = "<12"))"#,
        )
        .unwrap();
        let calls = std::cell::RefCell::new(Vec::new());
        assert!(condition.evaluate_with(&ctx, &|req, major, minor, patch| {
            calls
                .borrow_mut()
                .push((req.to_owned(), major, minor, patch));
            req == ">=18"
        }));
        assert_eq!(
            calls.into_inner(),
            [(">=13".to_owned(), 12, 0, 0), (">=18".to_owned(), 18, 1, 0)]
        );
    }

    #[test]
    fn compiler_version_zero_pads_missing_components() {
        let platform = linux_x86_64();
        let gcc14 = identity(CompilerKind::Gcc, "14.2");
        let ctx = ctx_with_cxx(&platform, &gcc14);
        let cond = Condition::parse_cfg(r#"cfg(cxx_version = ">=14.2")"#).unwrap();
        assert!(cond.evaluate(&ctx)); // 14.2 compares as 14.2.0
    }

    #[test]
    fn compiler_version_without_detected_version_is_false() {
        let platform = linux_x86_64();
        let unparsed = CompilerIdentity::unknown("mystery output");
        let ctx = ctx_with_cxx(&platform, &unparsed);
        assert!(
            !Condition::parse_cfg(r#"cfg(cxx_version = ">=0")"#)
                .unwrap()
                .evaluate(&ctx)
        );
        // ... and with no identity at all.
        let bare = ConditionContext::platform_only(&platform);
        assert!(
            !Condition::parse_cfg(r#"cfg(cxx_version = ">=0")"#)
                .unwrap()
                .evaluate(&bare)
        );
    }

    #[test]
    fn compiler_conditions_compose_with_platform_and_feature_leaves() {
        let platform = linux_x86_64();
        let clang = identity(CompilerKind::Clang, "18.1.3");
        let features: BTreeSet<String> = BTreeSet::from(["simd".to_owned()]);
        let ctx = ConditionContext::with_features(&platform, &features)
            .with_compilers(None, Some(&clang));
        let cond = Condition::parse_cfg(
            r#"cfg(all(os = "linux", feature = "simd", cxx = "clang", cxx_version = ">=18"))"#,
        )
        .unwrap();
        assert!(cond.evaluate(&ctx));
        let not = Condition::parse_cfg(r#"cfg(not(cxx = "clang"))"#).unwrap();
        assert!(!not.evaluate(&ctx));
    }

    #[test]
    fn references_compiler_walks_combinators() {
        for (raw, expect) in [
            (r#"cxx = "clang""#, true),
            (r#"cc_version = ">=12""#, true),
            (r#"all(os = "linux", cxx = "clang")"#, true),
            (r#"not(cc = "msvc")"#, true),
            (r#"all(os = "linux", feature = "simd")"#, false),
            (r#"os = "linux""#, false),
        ] {
            assert_eq!(
                Condition::parse_inner(raw).unwrap().references_compiler(),
                expect,
                "{raw}"
            );
        }
    }

    fn linux_x86_64() -> TargetPlatform {
        TargetPlatform {
            os: "linux".into(),
            arch: "x86_64".into(),
            family: "unix".into(),
            env: "gnu".into(),
            abi: "unknown".into(),
            endian: "little".into(),
            target: "x86_64-unix-linux".into(),
        }
    }

    fn macos_aarch64() -> TargetPlatform {
        TargetPlatform {
            os: "macos".into(),
            arch: "aarch64".into(),
            family: "unix".into(),
            env: "apple".into(),
            abi: "unknown".into(),
            endian: "little".into(),
            target: "aarch64-unix-macos".into(),
        }
    }

    #[test]
    fn parses_simple_key_value() {
        let cond = Condition::parse_cfg(r#"cfg(os = "linux")"#).unwrap();
        assert_eq!(
            cond,
            Condition::KeyValue {
                key: ConditionKey::Os,
                value: "linux".into()
            }
        );
    }

    #[test]
    fn parses_each_supported_key() {
        for (raw, key) in [
            (r#"cfg(os = "linux")"#, ConditionKey::Os),
            (r#"cfg(arch = "x86_64")"#, ConditionKey::Arch),
            (r#"cfg(family = "unix")"#, ConditionKey::Family),
            (r#"cfg(env = "gnu")"#, ConditionKey::Env),
            (r#"cfg(abi = "eabi")"#, ConditionKey::Abi),
            (r#"cfg(endian = "big")"#, ConditionKey::Endian),
            (
                r#"cfg(target = "x86_64-unknown-linux-gnu")"#,
                ConditionKey::Target,
            ),
        ] {
            let cond = Condition::parse_cfg(raw).unwrap();
            match cond {
                Condition::KeyValue { key: k, .. } => assert_eq!(k, key, "{raw}"),
                other => panic!("{raw}: expected key/value, got {other:?}"),
            }
        }
    }

    #[test]
    fn parses_all_any_not() {
        let all = Condition::parse_cfg(r#"cfg(all(os = "linux", arch = "x86_64"))"#).unwrap();
        let any = Condition::parse_cfg(r#"cfg(any(os = "macos", os = "linux"))"#).unwrap();
        let not = Condition::parse_cfg(r#"cfg(not(os = "windows"))"#).unwrap();
        assert_matches!(all, Condition::All(ref v) if v.len() == 2);
        assert_matches!(any, Condition::Any(ref v) if v.len() == 2);
        assert_matches!(not, Condition::Not(_));
    }

    #[test]
    fn rejects_unquoted_value() {
        let err = Condition::parse_cfg(r"cfg(os = linux)").unwrap_err();
        match err {
            ConditionParseError::ExpectedQuotedValue { key, .. } => assert_eq!(key, "os"),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn rejects_unsupported_key() {
        let err = Condition::parse_cfg(r#"cfg(compiler = "clang")"#).unwrap_err();
        match err {
            ConditionParseError::UnsupportedKey { key } => assert_eq!(key, "compiler"),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn parses_one_complete_condition_and_reports_the_offending_input() {
        use ConditionParseError::{
            ExpectedCloseParen, ExpectedEquals, ExpectedOpenParen, TrailingInput,
            UnterminatedString,
        };

        assert_eq!(
            Condition::parse_inner(r#"  feature = "simd"  "#).unwrap(),
            Condition::Feature("simd".to_owned())
        );
        for (input, expected) in [
            (
                r#"os = "linux"  arch = "arm""#,
                TrailingInput(r#"arch = "arm""#.to_owned()),
            ),
            (r#"not cc = "gcc""#, ExpectedOpenParen("not")),
            (r#"all(cxx = "clang""#, ExpectedCloseParen("all")),
            (
                r#"any(os = "macos", arch "arm")"#,
                ExpectedEquals {
                    key: "arch".to_owned(),
                },
            ),
            (r#"feature = "café"#, UnterminatedString("café".to_owned())),
        ] {
            assert_eq!(
                Condition::parse_inner(input).unwrap_err(),
                expected,
                "{input}"
            );
        }
    }

    #[test]
    fn rejects_empty_all_and_any() {
        assert_matches!(
            Condition::parse_cfg("cfg(all())").unwrap_err(),
            ConditionParseError::EmptyAll
        );
        assert_matches!(
            Condition::parse_cfg("cfg(any())").unwrap_err(),
            ConditionParseError::EmptyAny
        );
    }

    #[test]
    fn rejects_not_with_arity_other_than_one() {
        let err = Condition::parse_cfg(r#"cfg(not(os = "linux", arch = "x86_64"))"#).unwrap_err();
        assert_matches!(err, ConditionParseError::NotArity(2));
    }

    fn nested_not(levels: usize) -> String {
        format!(
            "{}{}{}",
            "not(".repeat(levels),
            r#"os = "linux""#,
            ")".repeat(levels)
        )
    }

    #[test]
    fn nesting_at_the_cap_parses_and_one_level_deeper_is_rejected() {
        // The innermost predicate is depth 1, so one fewer wrapper than
        // the cap sits exactly at it, and one more is past it.
        let at_cap = nested_not(MAX_CONDITION_DEPTH - 1);
        assert!(Condition::parse_cfg(&format!("cfg({at_cap})")).is_ok());
        let over_cap = nested_not(MAX_CONDITION_DEPTH);
        let err = Condition::parse_cfg(&format!("cfg({over_cap})")).unwrap_err();
        assert_matches!(
            err,
            ConditionParseError::NestingTooDeep { limit } if limit == MAX_CONDITION_DEPTH
        );
    }

    #[test]
    fn deserialize_rejects_over_cap_nesting() {
        // The `Deserialize` face is the one registry index entries and
        // downloaded package metadata reach; it must share the guard.
        let json = serde_json::to_string(&nested_not(MAX_CONDITION_DEPTH)).unwrap();
        let err = serde_json::from_str::<Condition>(&json)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("nests more than") && err.contains(&MAX_CONDITION_DEPTH.to_string()),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn a_wide_condition_list_is_not_counted_as_nesting() {
        // 41 `parse_condition` entries but only depth 3: the guard must
        // bound nesting, not the number of siblings.
        let wide = format!("cfg(all({}))", vec![r#"not(os = "linux")"#; 20].join(", "));
        assert!(Condition::parse_cfg(&wide).is_ok());
    }

    #[test]
    fn an_unclosed_nesting_flood_is_rejected_at_the_cap() {
        // Unbalanced on purpose: at 4 bytes per stack level this is the
        // cheapest form of the attack, and it proves the guard fires
        // before the parser walks the rest of the input.
        let err = Condition::parse_inner(&"not(".repeat(100_000)).unwrap_err();
        assert_matches!(err, ConditionParseError::NestingTooDeep { .. });
    }

    #[test]
    fn rejects_missing_cfg_prefix() {
        for input in [r#"os = "linux""#, r#"cfg (os = "linux")"#] {
            assert_matches!(
                Condition::parse_cfg(input).unwrap_err(),
                ConditionParseError::ExpectedCfgPrefix(_)
            );
        }
    }

    #[test]
    fn rejects_unbalanced_parens() {
        assert_matches!(
            Condition::parse_cfg("cfg(os = \"linux\"").unwrap_err(),
            ConditionParseError::UnbalancedParens(_)
        );
    }

    #[test]
    fn evaluates_simple_key_value() {
        let linux = linux_x86_64();
        let macos = macos_aarch64();
        let cond = Condition::parse_cfg(r#"cfg(os = "linux")"#).unwrap();
        assert!(cond.evaluate(&ConditionContext::platform_only(&linux)));
        assert!(!cond.evaluate(&ConditionContext::platform_only(&macos)));
    }

    #[test]
    fn evaluates_all_any_not() {
        let linux = linux_x86_64();
        let macos = macos_aarch64();
        let all = Condition::parse_cfg(r#"cfg(all(os = "linux", arch = "x86_64"))"#).unwrap();
        let any = Condition::parse_cfg(r#"cfg(any(os = "macos", os = "linux"))"#).unwrap();
        let not = Condition::parse_cfg(r#"cfg(not(os = "windows"))"#).unwrap();
        assert!(all.evaluate(&ConditionContext::platform_only(&linux)));
        assert!(!all.evaluate(&ConditionContext::platform_only(&macos)));
        assert!(any.evaluate(&ConditionContext::platform_only(&linux)));
        assert!(any.evaluate(&ConditionContext::platform_only(&macos)));
        assert!(not.evaluate(&ConditionContext::platform_only(&linux)));
        assert!(not.evaluate(&ConditionContext::platform_only(&macos)));
    }

    #[test]
    fn parses_and_evaluates_feature_leaf() {
        let linux = linux_x86_64();
        let cond = Condition::parse_cfg(r#"cfg(feature = "simd")"#).unwrap();
        assert_eq!(cond, Condition::Feature("simd".to_owned()));
        assert!(cond.references_feature());
        let enabled: BTreeSet<String> = BTreeSet::from(["simd".to_owned()]);
        assert!(cond.evaluate(&ConditionContext::with_features(&linux, &enabled)));
        assert!(!cond.evaluate(&ConditionContext::platform_only(&linux)));
    }

    #[test]
    fn evaluates_feature_combined_with_platform() {
        let linux = linux_x86_64();
        let macos = macos_aarch64();
        let cond = Condition::parse_cfg(r#"cfg(all(feature = "simd", arch = "x86_64"))"#).unwrap();
        assert!(cond.references_feature());
        let enabled: BTreeSet<String> = BTreeSet::from(["simd".to_owned()]);
        assert!(cond.evaluate(&ConditionContext::with_features(&linux, &enabled)));
        assert!(!cond.evaluate(&ConditionContext::with_features(&macos, &enabled))); // wrong arch
        assert!(!cond.evaluate(&ConditionContext::platform_only(&linux))); // feature off
    }

    #[test]
    fn short_circuiting_does_not_hide_flag_references() {
        let cond = Condition::parse_cfg(
            r#"cfg(any(os = "linux", all(not(feature = "simd"), cc_version = ">=12", cxx = "clang")))"#,
        )
        .unwrap();
        assert!(cond.evaluate(&ConditionContext::platform_only(&linux_x86_64())));
        assert!(cond.references_feature());
        assert!(cond.references_compiler());
    }

    #[test]
    fn references_feature_is_false_for_platform_only_conditions() {
        for raw in [
            r#"cfg(os = "linux")"#,
            r#"cfg(all(os = "linux", arch = "x86_64"))"#,
            r#"cfg(not(os = "windows"))"#,
        ] {
            assert!(!Condition::parse_cfg(raw).unwrap().references_feature());
        }
    }

    #[test]
    fn copied_conditions_round_trip_through_display_and_parse_inner() {
        for raw in [
            r#"os = "linux""#,
            r#"feature = "simd""#,
            r#"all(feature = "simd", arch = "x86_64")"#,
            r#"all(os = "linux", arch = "x86_64")"#,
            r#"any(os = "macos", os = "linux")"#,
            r#"not(endian = "little")"#,
            r#"all(any(os = "linux", os = "macos"), not(arch = "wasm32"))"#,
            r#"cxx = "clang""#,
            r#"cc = "gcc""#,
            r#"cxx_version = ">=18""#,
            r#"cc_version = ">=12, <15""#,
            r#"all(cxx = "clang", cxx_version = ">=18")"#,
            r#"not(cxx = "msvc")"#,
            r#"all(cxx = "apple-clang", os = "macos")"#,
            r#"any(cc = "clang", all(feature = "simd", not(cxx_version = ">=18")), cc = "clang")"#,
        ] {
            let cond = Condition::parse_inner(raw).unwrap();
            let copy = cond.clone();
            let rendered = copy.to_string();
            assert_eq!(rendered, raw, "round-trip should be byte-identical");
            let again = Condition::parse_inner(&rendered).unwrap();
            assert_eq!(cond, again);
        }
    }

    /// Manifests, published ones included, test these values, so a host
    /// must not get others from a later version.
    #[test]
    fn the_build_machine_has_its_documented_values() {
        use std::env::consts::{ARCH, OS};
        let (family, env) = match OS {
            "linux" => ("unix", "gnu"),
            "macos" => ("unix", "apple"),
            "windows" => ("windows", "msvc"),
            _ => return,
        };
        let endian = if u16::from_ne_bytes([1, 0]) == 1 {
            "little"
        } else {
            "big"
        };
        let documented = TargetPlatform {
            os: OS.to_owned(),
            arch: ARCH.to_owned(),
            family: family.to_owned(),
            env: env.to_owned(),
            abi: "unknown".to_owned(),
            endian: endian.to_owned(),
            target: format!("{ARCH}-{family}-{OS}"),
        };
        assert_eq!(TargetPlatform::current(), documented);
    }

    #[test]
    fn deterministic_serialization_for_metadata_round_trip() {
        let cond = Condition::parse_cfg(
            r#"cfg(all(os = "linux", any(arch = "x86_64", arch = "aarch64")))"#,
        )
        .unwrap();
        let json = serde_json::to_string(&cond).unwrap();
        let parsed: Condition = serde_json::from_str(&json).unwrap();
        assert_eq!(cond, parsed);
    }
}
