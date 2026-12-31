//! Typed C/C++ language standards.
//!
//! Owns the standard enums (ISO levels only; GNU extensions are the
//! orthogonal per-target `gnu-extensions` setting), the manifest
//! declaration shape shared by `[package]` and `[target.<name>]`,
//! effective-standard resolution (target ▶ package; there is no
//! built-in default - a target that compiles a language without a
//! declared standard is a manifest error), interface-requirement
//! relevance and fallback, the escape-hatch conflict detector, the
//! interface/implementation contradiction lint, and the per-package
//! summary that feeds `BuildConfiguration` fingerprinting and the
//! metadata view.  Pure data and logic only; no I/O.  See
//! `docs/language-standards.md` for the user-facing contract.

use std::collections::BTreeMap;
use std::marker::PhantomData;

use serde::de::{MapAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Serialize};
use thiserror::Error;
#[cfg(verus_only)]
use vstd::laws_cmp::{
    group_laws_cmp, obeys_cmp, obeys_cmp_ord, obeys_cmp_partial_ord,
    obeys_partial_cmp_spec_properties,
};
#[cfg(verus_only)]
use vstd::laws_eq::{group_laws_eq, obeys_eq_spec_properties};
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::cmp::{OrdSpecImpl, PartialEqSpecImpl, PartialOrdSpecImpl};

use crate::standard_compatibility::{dependency_attributes, offered};
use crate::{ResolvedProfileFlags, SourceLanguage, Target};

/// C language standards Cabin can request, oldest to newest.  `Ord`
/// follows declaration order, implementing the level
/// chain `Level_C` of D2: chronological enumeration order, not
/// numeric (`c89 < c11`), with no equivalence special case anywhere
/// in the chain.  The `c90` alias is normalized away by
/// [`Self::parse`] and is not an element of the chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(remote = "CStandard")]
#[verus_verify]
pub enum CStandard {
    #[serde(rename = "c89")]
    C89,
    #[serde(rename = "c99")]
    C99,
    #[serde(rename = "c11")]
    C11,
    #[serde(rename = "c17")]
    C17,
    #[serde(rename = "c23")]
    C23,
}

crate::impl_serde!(Serialize, Deserialize for CStandard);

impl CStandard {
    pub const ALL: [Self; 5] = [Self::C89, Self::C99, Self::C11, Self::C17, Self::C23];

    #[verus_spec(text => ensures text@ == iso_std_text(LanguageStandard::C(self)))]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::C89 => "c89",
            Self::C99 => "c99",
            Self::C11 => "c11",
            Self::C17 => "c17",
            Self::C23 => "c23",
        }
    }

    /// # Errors
    /// Returns [`LanguageStandardParseError`] when `value` is not a
    /// recognized C standard: a dedicated variant for range-like
    /// inputs and for the interface-only `none`, otherwise the
    /// invalid-value error listing the accepted identifiers.
    /// `c90` parses as an alias of `c89`, normalized immediately.
    pub fn parse(value: &str) -> Result<Self, LanguageStandardParseError> {
        reject_non_identifier(SourceLanguage::C, value)?;
        let normalized = if value == "c90" { "c89" } else { value };
        Self::ALL
            .into_iter()
            .find(|s| s.as_str() == normalized)
            .ok_or_else(|| LanguageStandardParseError::Unknown {
                language: SourceLanguage::C,
                value: value.to_owned(),
            })
    }
}

impl std::fmt::Display for CStandard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for CStandard {
    type Err = LanguageStandardParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// C++ language standards Cabin can request, oldest to newest, in
/// the plain chronological chain.  Implements the level chain
/// `Level_C++` of D2: chronological enumeration order, not numeric
/// (`c++98 < c++11`), with no equivalence special case anywhere in
/// the chain.  The `c++03` alias is normalized away by
/// [`Self::parse`] and is not an element of the chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(remote = "CxxStandard")]
#[verus_verify]
pub enum CxxStandard {
    #[serde(rename = "c++98")]
    Cxx98,
    #[serde(rename = "c++11")]
    Cxx11,
    #[serde(rename = "c++14")]
    Cxx14,
    #[serde(rename = "c++17")]
    Cxx17,
    #[serde(rename = "c++20")]
    Cxx20,
    #[serde(rename = "c++23")]
    Cxx23,
    #[serde(rename = "c++26")]
    Cxx26,
}

crate::impl_serde!(Serialize, Deserialize for CxxStandard);

// `Ord` on the two chains is written out, not derived: Verus proves a
// written `cmp` against its specification and can only assume a
// derived one, and the standards proofs need the order's laws.
verus! {

/// How two places in a chain compare.
pub open spec fn compare_places(a: nat, b: nat) -> core::cmp::Ordering {
    if a < b {
        core::cmp::Ordering::Less
    } else if a == b {
        core::cmp::Ordering::Equal
    } else {
        core::cmp::Ordering::Greater
    }
}

/// The place of a C level in its chain, oldest first.
pub open spec fn c_place(level: CStandard) -> nat {
    match level {
        CStandard::C89 => 0,
        CStandard::C99 => 1,
        CStandard::C11 => 2,
        CStandard::C17 => 3,
        CStandard::C23 => 4,
    }
}

/// The place of a C++ level in its chain, oldest first.
pub open spec fn cxx_place(level: CxxStandard) -> nat {
    match level {
        CxxStandard::Cxx98 => 0,
        CxxStandard::Cxx11 => 1,
        CxxStandard::Cxx14 => 2,
        CxxStandard::Cxx17 => 3,
        CxxStandard::Cxx20 => 4,
        CxxStandard::Cxx23 => 5,
        CxxStandard::Cxx26 => 6,
    }
}

impl CStandard {
    const fn place(self) -> (place: u8)
        ensures
            place == c_place(self),
    {
        match self {
            Self::C89 => 0,
            Self::C99 => 1,
            Self::C11 => 2,
            Self::C17 => 3,
            Self::C23 => 4,
        }
    }
}

impl CxxStandard {
    const fn place(self) -> (place: u8)
        ensures
            place == cxx_place(self),
    {
        match self {
            Self::Cxx98 => 0,
            Self::Cxx11 => 1,
            Self::Cxx14 => 2,
            Self::Cxx17 => 3,
            Self::Cxx20 => 4,
            Self::Cxx23 => 5,
            Self::Cxx26 => 6,
        }
    }
}

#[cfg(verus_only)]
impl PartialEqSpecImpl for CStandard {
    open spec fn obeys_eq_spec() -> bool {
        true
    }

    open spec fn eq_spec(&self, other: &Self) -> bool {
        *self == *other
    }
}

#[cfg(verus_only)]
impl PartialOrdSpecImpl for CStandard {
    open spec fn obeys_partial_cmp_spec() -> bool {
        true
    }

    open spec fn partial_cmp_spec(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(compare_places(c_place(*self), c_place(*other)))
    }
}

#[cfg(verus_only)]
impl OrdSpecImpl for CStandard {
    open spec fn obeys_cmp_spec() -> bool {
        true
    }

    open spec fn cmp_spec(&self, other: &Self) -> core::cmp::Ordering {
        compare_places(c_place(*self), c_place(*other))
    }
}

impl PartialOrd for CStandard {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for CStandard {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        self.place().cmp(&other.place())
    }
}

#[cfg(verus_only)]
impl PartialEqSpecImpl for CxxStandard {
    open spec fn obeys_eq_spec() -> bool {
        true
    }

    open spec fn eq_spec(&self, other: &Self) -> bool {
        *self == *other
    }
}

#[cfg(verus_only)]
impl PartialOrdSpecImpl for CxxStandard {
    open spec fn obeys_partial_cmp_spec() -> bool {
        true
    }

    open spec fn partial_cmp_spec(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(compare_places(cxx_place(*self), cxx_place(*other)))
    }
}

#[cfg(verus_only)]
impl OrdSpecImpl for CxxStandard {
    open spec fn obeys_cmp_spec() -> bool {
        true
    }

    open spec fn cmp_spec(&self, other: &Self) -> core::cmp::Ordering {
        compare_places(cxx_place(*self), cxx_place(*other))
    }
}

impl PartialOrd for CxxStandard {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for CxxStandard {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        self.place().cmp(&other.place())
    }
}

/// The C levels are a chain: their `Ord` obeys the laws of a total
/// order, which the standards contracts take as a hypothesis.
pub proof fn lemma_c_levels_are_a_chain()
    ensures
        obeys_cmp::<CStandard>(),
{
    broadcast use group_laws_eq;
    broadcast use group_laws_cmp;

    reveal(obeys_eq_spec_properties);
    reveal(obeys_partial_cmp_spec_properties);
    reveal(obeys_cmp_partial_ord);
    reveal(obeys_cmp_ord);
}

/// The C++ levels are a chain, as the C levels are.
pub proof fn lemma_cxx_levels_are_a_chain()
    ensures
        obeys_cmp::<CxxStandard>(),
{
    broadcast use group_laws_eq;
    broadcast use group_laws_cmp;

    reveal(obeys_eq_spec_properties);
    reveal(obeys_partial_cmp_spec_properties);
    reveal(obeys_cmp_partial_ord);
    reveal(obeys_cmp_ord);
}

} // verus!

impl CxxStandard {
    pub const ALL: [Self; 7] = [
        Self::Cxx98,
        Self::Cxx11,
        Self::Cxx14,
        Self::Cxx17,
        Self::Cxx20,
        Self::Cxx23,
        Self::Cxx26,
    ];

    #[verus_spec(text => ensures text@ == iso_std_text(LanguageStandard::Cxx(self)))]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cxx98 => "c++98",
            Self::Cxx11 => "c++11",
            Self::Cxx14 => "c++14",
            Self::Cxx17 => "c++17",
            Self::Cxx20 => "c++20",
            Self::Cxx23 => "c++23",
            Self::Cxx26 => "c++26",
        }
    }

    /// # Errors
    /// Returns [`LanguageStandardParseError`] when `value` is not a
    /// recognized C++ standard: a dedicated variant for range-like
    /// inputs and for the interface-only `none`, otherwise the
    /// invalid-value error listing the accepted identifiers.
    /// `c++03` parses as an alias of `c++98`, normalized
    /// immediately.
    pub fn parse(value: &str) -> Result<Self, LanguageStandardParseError> {
        reject_non_identifier(SourceLanguage::Cxx, value)?;
        let normalized = if value == "c++03" { "c++98" } else { value };
        Self::ALL
            .into_iter()
            .find(|s| s.as_str() == normalized)
            .ok_or_else(|| LanguageStandardParseError::Unknown {
                language: SourceLanguage::Cxx,
                value: value.to_owned(),
            })
    }
}

impl std::fmt::Display for CxxStandard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for CxxStandard {
    type Err = LanguageStandardParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// The shared pre-lookup checks: range-like inputs and the
/// interface-only `none` get dedicated diagnostics on every field
/// that parses a standard value.
fn reject_non_identifier(
    language: SourceLanguage,
    value: &str,
) -> Result<(), LanguageStandardParseError> {
    // `>=` / `<=` are covered by their first character; `..` covers
    // the display form of a bounded requirement pasted back in.
    if value.contains(['>', '<', ',']) || value.contains("..") {
        return Err(LanguageStandardParseError::RangeSyntax {
            language,
            value: value.to_owned(),
        });
    }
    if value == "none" {
        return Err(LanguageStandardParseError::NoneOnImplementation { language });
    }
    Ok(())
}

/// An invalid manifest standard value.  Range-like inputs, empty
/// ranges, and the misplaced interface-only `none` get dedicated
/// variants; anything else is the invalid-value error listing the
/// accepted identifiers.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum LanguageStandardParseError {
    #[error(
        "unknown {} standard `{value}`: expected one of {}",
        .language.human_label(),
        valid_standard_values(*.language)
    )]
    Unknown {
        language: SourceLanguage,
        value: String,
    },
    #[error(
        "`{value}` is not a {} standard identifier; a bounded interface requirement is declared as a `{{ min = \"...\", max = \"...\" }}` table",
        .language.human_label()
    )]
    RangeSyntax {
        language: SourceLanguage,
        value: String,
    },
    #[error(
        "empty {} interface requirement: min `{min}` is newer than max `{max}`; an inclusive range needs min <= max",
        .language.human_label()
    )]
    EmptyRange {
        language: SourceLanguage,
        min: String,
        max: String,
    },
    #[error(
        "`none` is only valid on `interface-c-standard` / `interface-cxx-standard`, where it marks the target's headers as not consumable from that language; compiled {} sources need a concrete standard",
        .language.human_label()
    )]
    NoneOnImplementation { language: SourceLanguage },
}

fn valid_standard_values(language: SourceLanguage) -> String {
    match language {
        SourceLanguage::C => CStandard::ALL.map(CStandard::as_str).join(", "),
        SourceLanguage::Cxx => CxxStandard::ALL.map(CxxStandard::as_str).join(", "),
    }
}

/// The implementation-standard field family for `language`
/// (`c-standard` / `cxx-standard`), for diagnostics.
const fn implementation_field(language: SourceLanguage) -> &'static str {
    match language {
        SourceLanguage::C => "c-standard",
        SourceLanguage::Cxx => "cxx-standard",
    }
}

/// One per-compile standard value, carried by the build IR.  Encodes
/// the source language, so the dialect lowering derives both the
/// rule kind and the standard flag from this single field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[verus_verify]
pub enum LanguageStandard {
    C(CStandard),
    Cxx(CxxStandard),
}

verus! {

/// The standard on a compile selects its source language and driver rule.
pub open spec fn language_of(standard: LanguageStandard) -> SourceLanguage {
    match standard {
        LanguageStandard::C(_) => SourceLanguage::C,
        LanguageStandard::Cxx(_) => SourceLanguage::Cxx,
    }
}

/// The canonical ISO identifier after alias normalization.
pub open spec fn iso_std_text(standard: LanguageStandard) -> Seq<char> {
    match standard {
        LanguageStandard::C(CStandard::C89) => "c89"@,
        LanguageStandard::C(CStandard::C99) => "c99"@,
        LanguageStandard::C(CStandard::C11) => "c11"@,
        LanguageStandard::C(CStandard::C17) => "c17"@,
        LanguageStandard::C(CStandard::C23) => "c23"@,
        LanguageStandard::Cxx(CxxStandard::Cxx98) => "c++98"@,
        LanguageStandard::Cxx(CxxStandard::Cxx11) => "c++11"@,
        LanguageStandard::Cxx(CxxStandard::Cxx14) => "c++14"@,
        LanguageStandard::Cxx(CxxStandard::Cxx17) => "c++17"@,
        LanguageStandard::Cxx(CxxStandard::Cxx20) => "c++20"@,
        LanguageStandard::Cxx(CxxStandard::Cxx23) => "c++23"@,
        LanguageStandard::Cxx(CxxStandard::Cxx26) => "c++26"@,
    }
}

pub proof fn lemma_iso_prefix(standard: LanguageStandard)
    ensures
        iso_std_text(standard).len() > 1,
        iso_std_text(standard)[0] == 'c',
{
    reveal_strlit("c89");
    reveal_strlit("c99");
    reveal_strlit("c11");
    reveal_strlit("c17");
    reveal_strlit("c23");
    reveal_strlit("c++98");
    reveal_strlit("c++11");
    reveal_strlit("c++14");
    reveal_strlit("c++17");
    reveal_strlit("c++20");
    reveal_strlit("c++23");
    reveal_strlit("c++26");
}

/// Cabin's fixed MSVC-dialect flags. An empty word denotes a level
/// with no flag and must never reach a command.
pub open spec fn msvc_std_text(standard: LanguageStandard) -> Seq<char> {
    match standard {
        LanguageStandard::C(CStandard::C11) => "/std:c11"@,
        LanguageStandard::C(CStandard::C17) => "/std:c17"@,
        LanguageStandard::Cxx(CxxStandard::Cxx14) => "/std:c++14"@,
        LanguageStandard::Cxx(CxxStandard::Cxx17) => "/std:c++17"@,
        LanguageStandard::Cxx(CxxStandard::Cxx20) => "/std:c++20"@,
        LanguageStandard::Cxx(CxxStandard::Cxx23) => "/std:c++23"@,
        _ => seq![],
    }
}

pub open spec fn msvc_has_std(standard: LanguageStandard) -> bool {
    match standard {
        LanguageStandard::C(s) => s is C11 || s is C17,
        LanguageStandard::Cxx(s) => s is Cxx14 || s is Cxx17 || s is Cxx20 || s is Cxx23,
    }
}

} // verus!

impl LanguageStandard {
    #[verus_spec(language => ensures language == language_of(self))]
    pub const fn language(self) -> SourceLanguage {
        match self {
            Self::C(_) => SourceLanguage::C,
            Self::Cxx(_) => SourceLanguage::Cxx,
        }
    }

    #[verus_spec(text => ensures text@ == iso_std_text(self))]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::C(s) => s.as_str(),
            Self::Cxx(s) => s.as_str(),
        }
    }

    /// The `/std:` value `cl.exe` accepts for this standard, when a
    /// stable one exists.  `None` marks the MSVC-dialect gaps
    /// (C89/C99/C23, C++98/11/26); the MSVC lowering refuses
    /// those, which the planner records as violations.
    #[verus_spec(spelling =>
        ensures
            spelling.is_some() == msvc_has_std(self),
            spelling matches Some(text) ==> text@ == msvc_std_text(self),
    )]
    pub const fn msvc_spelling(self) -> Option<&'static str> {
        match self {
            Self::C(CStandard::C11) => Some("/std:c11"),
            Self::C(CStandard::C17) => Some("/std:c17"),
            Self::Cxx(CxxStandard::Cxx14) => Some("/std:c++14"),
            Self::Cxx(CxxStandard::Cxx17) => Some("/std:c++17"),
            Self::Cxx(CxxStandard::Cxx20) => Some("/std:c++20"),
            Self::Cxx(CxxStandard::Cxx23) => Some("/std:c++23"),
            Self::C(CStandard::C89 | CStandard::C99 | CStandard::C23)
            | Self::Cxx(CxxStandard::Cxx98 | CxxStandard::Cxx11 | CxxStandard::Cxx26) => None,
        }
    }
}

impl std::fmt::Display for LanguageStandard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The two level chains, unified for generic code that needs the
/// language tag or the canonical spelling of a level.
pub trait StandardLevel: Copy + Ord + std::fmt::Debug + 'static {
    const LANGUAGE: SourceLanguage;
    fn level_str(self) -> &'static str;
    /// The full level chain `Level_L` of D2, oldest to newest.
    fn levels() -> &'static [Self];
}

impl StandardLevel for CStandard {
    const LANGUAGE: SourceLanguage = SourceLanguage::C;
    fn level_str(self) -> &'static str {
        self.as_str()
    }
    fn levels() -> &'static [Self] {
        &Self::ALL
    }
}

impl StandardLevel for CxxStandard {
    const LANGUAGE: SourceLanguage = SourceLanguage::Cxx;
    fn level_str(self) -> &'static str {
        self.as_str()
    }
    fn levels() -> &'static [Self] {
        &Self::ALL
    }
}

/// One interface standard requirement: the inclusive range of
/// consumer standards the target's public headers accept.  `min` is
/// always present; `max = None` leaves the range unbounded above
/// (the minimum-only form).  This is the `{ min, max }` interval of
/// D4: D9 row 2 maps a declaration to the compatibility requirement
/// [`crate::standard_compatibility::Requirement::Min`] /
/// [`crate::standard_compatibility::Requirement::Bounded`].
/// Keep both fields private. A declaration must come from
/// [`Self::at_least`] or [`Self::bounded`], including on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(remote = "StandardRequirement")]
#[verus_verify]
pub struct StandardRequirement<S> {
    min: S,
    #[serde(skip_serializing_if = "Option::is_none")]
    max: Option<S>,
}

impl<S: Serialize> Serialize for StandardRequirement<S> {
    fn serialize<Ser: serde::Serializer>(&self, serializer: Ser) -> Result<Ser::Ok, Ser::Error> {
        Self::serialize(self, serializer)
    }
}

verus! {

impl<S> StandardRequirement<S> {
    pub closed spec fn bounds(self) -> (S, Option<S>) {
        (self.min, self.max)
    }

    /// A minimum-only requirement: consumers at `min` or newer.
    pub fn at_least(min: S) -> (r: Self)
        ensures
            r.bounds() == (min, None),
    {
        Self { min, max: None }
    }
}

impl<S: Copy> StandardRequirement<S> {
    /// The inclusive lower bound of the accepted range.
    #[must_use]
    pub fn min(self) -> (level: S)
        ensures
            level == self.bounds().0,
    {
        self.min
    }

    /// The inclusive upper bound, absent for the minimum-only form.
    #[must_use]
    pub fn max(self) -> (level: Option<S>)
        ensures
            level == self.bounds().1,
    {
        self.max
    }
}

impl<S: Copy + Ord> StandardRequirement<S> {
    /// Valid declarations preserve their original bounds through conversion.
    proof fn lemma_declared_interval(
        min: S, max: Option<S>, declared: Self,
        requirement: crate::standard_compatibility::Requirement<S>,
    )
        requires
            obeys_cmp::<S>(),
            (max is None && call_ensures(Self::at_least, (min,), declared))
                || call_ensures(Self::checked, (min, max), Ok(declared)),
            call_ensures(crate::standard_compatibility::Requirement::from_declared,
                (declared,), requirement),
        ensures
            requirement.valid(),
            requirement.open_above() <==> max is None,
            forall|level: S| #[trigger] requirement.accepts(level)
                <==> crate::standard_compatibility::at_most(min, level)
                    && (max matches Some(hi) ==> crate::standard_compatibility::at_most(level, hi)),
    {
    }

    /// An empty interval returns its offending upper bound for the diagnostic.
    fn checked(min: S, max: Option<S>) -> (r: Result<Self, S>)
        ensures
            obeys_cmp::<S>() ==> (r is Ok <==> (max matches Some(hi) ==>
                crate::standard_compatibility::at_most(min, hi))),
            r matches Ok(value) ==> value.bounds() == (min, max),
            r matches Err(hi) ==> max == Some(hi),
    {
        proof {
            if obeys_cmp::<S>() {
                crate::standard_compatibility::lemma_chain::<S>();
            }
        }
        match max {
            Some(hi) if hi < min => Err(hi),
            _ => Ok(Self { min, max }),
        }
    }
}

} // verus!

impl<S: StandardLevel> StandardRequirement<S> {
    /// A validated requirement: inclusive `[min, max]` when `max` is
    /// given, minimum-only otherwise.
    ///
    /// # Errors
    /// Returns [`LanguageStandardParseError::EmptyRange`] when
    /// `max < min` (the range would accept no standard at all).
    pub fn bounded(min: S, max: Option<S>) -> Result<Self, LanguageStandardParseError> {
        Self::checked(min, max).map_err(|max| LanguageStandardParseError::EmptyRange {
            language: S::LANGUAGE,
            min: min.level_str().to_owned(),
            max: max.level_str().to_owned(),
        })
    }
}

// Hand-rolled so every wire format (manifest-independent JSON:
// canonical metadata, index entries, summaries) enforces the
// `min <= max` invariant on read.
impl<'de, S: Deserialize<'de> + StandardLevel> Deserialize<'de> for StandardRequirement<S> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw<S> {
            min: S,
            #[serde(default = "none")]
            max: Option<S>,
        }
        fn none<S>() -> Option<S> {
            None
        }
        let raw = Raw::<S>::deserialize(deserializer)?;
        StandardRequirement::bounded(raw.min, raw.max).map_err(serde::de::Error::custom)
    }
}

/// One declared interface-standard value: either a requirement or
/// the explicit `none`, meaning the target's headers are not
/// consumable from that language.  Implements the explicit
/// interface declaration `decl_L(t)` of D6; D6's `⊥` (no
/// declaration) is an absent `Option<InterfaceRequirement>` at the
/// use sites.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[verus_verify]
pub enum InterfaceRequirement<S> {
    /// The target's headers are not consumable from this language:
    /// the declared `"none"` of D6, which D9 row 1 maps to the
    /// unsatisfiable requirement
    /// ([`crate::standard_compatibility::Requirement::Forbidden`]).
    None,
    Requirement(StandardRequirement<S>),
}

impl<S> InterfaceRequirement<S> {
    /// The minimum standard, when this is a requirement.
    #[must_use]
    pub fn min(self) -> Option<S> {
        match self {
            Self::None => None,
            Self::Requirement(requirement) => Some(requirement.min),
        }
    }
}

/// Parse one `interface-c-standard` string value: `none` or a
/// single C standard (the minimum-only form).  Bounded ranges use
/// the `{ min, max }` table form, which the manifest layer routes
/// through [`StandardRequirement::bounded`] instead.
///
/// # Errors
/// Propagates [`CStandard::parse`] errors for anything but `none`.
pub fn parse_interface_c(
    value: &str,
) -> Result<InterfaceRequirement<CStandard>, LanguageStandardParseError> {
    if value == "none" {
        return Ok(InterfaceRequirement::None);
    }
    CStandard::parse(value)
        .map(|min| InterfaceRequirement::Requirement(StandardRequirement::at_least(min)))
}

/// Parse one `interface-cxx-standard` string value: `none` or a
/// single C++ standard (the minimum-only form).
///
/// # Errors
/// Propagates [`CxxStandard::parse`] errors for anything but `none`.
pub fn parse_interface_cxx(
    value: &str,
) -> Result<InterfaceRequirement<CxxStandard>, LanguageStandardParseError> {
    if value == "none" {
        return Ok(InterfaceRequirement::None);
    }
    CxxStandard::parse(value)
        .map(|min| InterfaceRequirement::Requirement(StandardRequirement::at_least(min)))
}

impl<S: std::fmt::Display> std::fmt::Display for InterfaceRequirement<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => f.write_str("none"),
            Self::Requirement(StandardRequirement { min, max: None }) => min.fmt(f),
            Self::Requirement(StandardRequirement {
                min,
                max: Some(max),
            }) => write!(f, "{min}..{max}"),
        }
    }
}

// `none` serializes as the bare string; a requirement serializes as
// its `{ min, max }` table, `max` omitted for the minimum-only
// form, so the canonical-metadata / index wire format carries
// exactly the declared bounds.
impl<S: Serialize> Serialize for InterfaceRequirement<S> {
    fn serialize<Ser>(&self, serializer: Ser) -> Result<Ser::Ok, Ser::Error>
    where
        Ser: serde::Serializer,
    {
        match self {
            Self::None => serializer.serialize_str("none"),
            Self::Requirement(requirement) => requirement.serialize(serializer),
        }
    }
}

impl<'de, S: Deserialize<'de> + StandardLevel> Deserialize<'de> for InterfaceRequirement<S> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct InterfaceRequirementVisitor<S>(PhantomData<S>);

        impl<'de, S: Deserialize<'de> + StandardLevel> Visitor<'de> for InterfaceRequirementVisitor<S> {
            type Value = InterfaceRequirement<S>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(
                    r#"`"none"` or a `{ "min": "<level>", "max": "<level>" }` requirement table"#,
                )
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                if v == "none" {
                    Ok(InterfaceRequirement::None)
                } else {
                    Err(E::invalid_value(
                        serde::de::Unexpected::Str(v),
                        &r#"the string "none" or a `{ "min": "<level>" }` table (a bare standard string is not a valid requirement cell)"#,
                    ))
                }
            }

            fn visit_map<M>(self, map: M) -> Result<Self::Value, M::Error>
            where
                M: MapAccess<'de>,
            {
                StandardRequirement::deserialize(MapAccessDeserializer::new(map))
                    .map(InterfaceRequirement::Requirement)
            }
        }

        deserializer.deserialize_any(InterfaceRequirementVisitor(PhantomData))
    }
}

/// One declared standard-field value as it travels from the
/// manifest to the resolved package model.  Mirrors the
/// `DependencySource::Workspace` contract: `cabin-manifest`
/// constructs `Declared` (literal) or `Workspace` (the
/// `{ workspace = true }` opt-in marker), `cabin-workspace`
/// rewrites every marker into `Inherited(value)` before any
/// consumer sees the `Package`, and a marker that survives past
/// the loader is a workspace invariant violation.  Marker
/// semantics deliberately split by consumer: `.is_some()`-based
/// relevance checks (`imposes_requirement`,
/// `find_standard_flag_conflicts`, `is_empty`) count an
/// unresolved marker as a declaration, while the `*_value()`
/// accessors treat it as absent - both cases are unreachable
/// post-loader under the rewrite invariant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[verus_verify]
pub enum StandardDeclaration<S> {
    /// Literal value written in this manifest → source `package`
    /// (or `target` for a target-level field).
    Declared(S),
    /// Unresolved `{ workspace = true }` opt-in marker.
    Workspace,
    /// Value resolved from the workspace root's `[workspace]`
    /// declaration → source `workspace`.
    Inherited(S),
}

impl<S> StandardDeclaration<S> {
    /// The resolved standard value.  `None` only for an unresolved
    /// marker, which must not reach consumers (debug-asserted).
    #[must_use]
    pub fn value(self) -> Option<S> {
        match self {
            Self::Declared(s) | Self::Inherited(s) => Some(s),
            Self::Workspace => {
                debug_assert!(
                    false,
                    "unresolved `{{ workspace = true }}` standard marker reached a consumer"
                );
                None
            }
        }
    }
}

// `Declared` and `Inherited` serialize as the bare value so the
// canonical-metadata / index wire format is identical to a literal
// declaration (publish bakes inherited values).  An unresolved
// marker must never reach a serialization boundary.
impl<S: Serialize> Serialize for StandardDeclaration<S> {
    fn serialize<Ser>(&self, serializer: Ser) -> Result<Ser::Ok, Ser::Error>
    where
        Ser: serde::Serializer,
    {
        match self {
            Self::Declared(s) | Self::Inherited(s) => s.serialize(serializer),
            Self::Workspace => Err(serde::ser::Error::custom(
                "unresolved `{ workspace = true }` standard marker cannot be serialized",
            )),
        }
    }
}

// A bare value deserializes as `Declared`: a consumer re-parsing
// published metadata sees a plain declaration.
impl<'de, S: Deserialize<'de>> Deserialize<'de> for StandardDeclaration<S> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        S::deserialize(deserializer).map(Self::Declared)
    }
}

/// The `gnu-extensions` value: whether a target compiles with the GNU
/// spelling of its standard (`-std=gnu17` for `c17`).  `On` (`true`)
/// requires it, so the MSVC dialect, which has no GNU mode, refuses
/// the target; `IfAvailable` (`"if-available"`) takes it on the GNU
/// dialect and the plain standard on the MSVC one.  `false` and `true`
/// keep their boolean wire form, so documents written before
/// `"if-available"` existed serialize unchanged, and a reader that
/// predates it fails on the string instead of reading it as `false`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[verus_verify]
pub enum GnuExtensions {
    #[default]
    Off,
    On,
    IfAvailable,
}

impl GnuExtensions {
    /// For `skip_serializing_if`: `false` is the omitted default.
    #[must_use]
    pub fn is_off(&self) -> bool {
        *self == Self::Off
    }
}

impl Serialize for GnuExtensions {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Off => serializer.serialize_bool(false),
            Self::On => serializer.serialize_bool(true),
            Self::IfAvailable => serializer.serialize_str("if-available"),
        }
    }
}

impl<'de> Deserialize<'de> for GnuExtensions {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct GnuExtensionsVisitor;

        impl Visitor<'_> for GnuExtensionsVisitor {
            type Value = GnuExtensions;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(r#"`true`, `false`, or `"if-available"`"#)
            }

            fn visit_bool<E: serde::de::Error>(self, value: bool) -> Result<Self::Value, E> {
                Ok(if value {
                    GnuExtensions::On
                } else {
                    GnuExtensions::Off
                })
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                if value == "if-available" {
                    Ok(GnuExtensions::IfAvailable)
                } else {
                    Err(E::invalid_value(serde::de::Unexpected::Str(value), &self))
                }
            }
        }

        deserializer.deserialize_any(GnuExtensionsVisitor)
    }
}

/// The language settings for a package or target. Both support
/// the four standard fields (`c-standard` / `cxx-standard` /
/// `interface-c-standard` / `interface-cxx-standard`) plus
/// `gnu-extensions`.  At `[package]` level each standard
/// field may also be the `{ workspace = true }` opt-in marker;
/// target-level fields are always `Declared` (the parser rejects
/// markers there).  `gnu-extensions` has no marker form: target
/// level overrides package level, defaulting to `false`.  It selects
/// GNU-extension compiler flag spellings only and never participates
/// in interface compatibility. Only targets can enable `import-std`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(remote = "LanguageStandardSettings")]
#[verus_verify]
pub struct LanguageStandardSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub c_standard: Option<StandardDeclaration<CStandard>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cxx_standard: Option<StandardDeclaration<CxxStandard>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface_c_standard: Option<StandardDeclaration<InterfaceRequirement<CStandard>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface_cxx_standard: Option<StandardDeclaration<InterfaceRequirement<CxxStandard>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gnu_extensions: Option<GnuExtensions>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub import_std: bool,
}

crate::impl_serde!(Serialize, Deserialize for LanguageStandardSettings);

impl LanguageStandardSettings {
    #[must_use]
    #[verus_spec(empty =>
        ensures empty == (self.c_standard is None && self.cxx_standard is None
            && self.interface_c_standard is None && self.interface_cxx_standard is None
            && self.gnu_extensions is None && !self.import_std),
    )]
    pub fn is_empty(&self) -> bool {
        self.c_standard.is_none()
            && self.cxx_standard.is_none()
            && self.interface_c_standard.is_none()
            && self.interface_cxx_standard.is_none()
            && self.gnu_extensions.is_none()
            && !self.import_std
    }

    /// Resolved C implementation standard, when declared or
    /// inherited.
    #[must_use]
    pub fn c_standard_value(&self) -> Option<CStandard> {
        self.c_standard.and_then(StandardDeclaration::value)
    }

    /// Resolved C++ implementation standard, when declared or
    /// inherited.
    #[must_use]
    pub fn cxx_standard_value(&self) -> Option<CxxStandard> {
        self.cxx_standard.and_then(StandardDeclaration::value)
    }

    /// Resolved C interface requirement, when declared or inherited.
    #[must_use]
    pub fn interface_c_standard_value(&self) -> Option<InterfaceRequirement<CStandard>> {
        self.interface_c_standard
            .and_then(StandardDeclaration::value)
    }

    /// Resolved C++ interface requirement, when declared or
    /// inherited.
    #[must_use]
    pub fn interface_cxx_standard_value(&self) -> Option<InterfaceRequirement<CxxStandard>> {
        self.interface_cxx_standard
            .and_then(StandardDeclaration::value)
    }
}

verus! {

pub open spec fn is_marker<S>(field: Option<StandardDeclaration<S>>) -> bool {
    field == Some(StandardDeclaration::<S>::Workspace)
}

impl LanguageStandardSettings {
    pub open spec fn has_marker(self) -> bool {
        ||| is_marker(self.c_standard)
        ||| is_marker(self.cxx_standard)
        ||| is_marker(self.interface_c_standard)
        ||| is_marker(self.interface_cxx_standard)
    }

    /// First field carrying the unresolved `{ workspace = true }`
    /// marker, for error reporting.
    #[must_use]
    pub fn workspace_marker_field(&self) -> (field: Option<&'static str>)
        ensures
            field is Some <==> self.has_marker(),
    {
        if matches!(self.c_standard, Some(StandardDeclaration::Workspace)) {
            Some("c-standard")
        } else if matches!(self.cxx_standard, Some(StandardDeclaration::Workspace)) {
            Some("cxx-standard")
        } else if matches!(self.interface_c_standard, Some(StandardDeclaration::Workspace)) {
            Some("interface-c-standard")
        } else if matches!(self.interface_cxx_standard, Some(StandardDeclaration::Workspace)) {
            Some("interface-cxx-standard")
        } else {
            None
        }
    }
}

} // verus!

verus! {

/// Effective `gnu-extensions` value for one target: target override
/// ▶ package ▶ `false`.
#[must_use]
pub fn effective_gnu_extensions(package: &LanguageStandardSettings, target: &Target) -> (value: GnuExtensions)
    ensures
        value == match (target.language.gnu_extensions, package.gnu_extensions) {
            (Some(value), _) | (None, Some(value)) => value,
            (None, None) => GnuExtensions::Off,
        },
{
    match (target.language.gnu_extensions, package.gnu_extensions) {
        (Some(value), _) | (None, Some(value)) => value,
        (None, None) => GnuExtensions::Off,
    }
}

} // verus!

/// Literal `[workspace]`-level standard default values that member
/// packages opt into per field with `<field> = { workspace = true }`
/// on `[package]`.  Plain values only - the opt-in marker is not
/// accepted on the `[workspace]` table itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(remote = "WorkspaceStandardDefaults")]
#[verus_verify]
pub struct WorkspaceStandardDefaults {
    #[serde(rename = "c-standard", skip_serializing_if = "Option::is_none")]
    pub c_standard: Option<CStandard>,
    #[serde(rename = "cxx-standard", skip_serializing_if = "Option::is_none")]
    pub cxx_standard: Option<CxxStandard>,
    #[serde(
        rename = "interface-c-standard",
        skip_serializing_if = "Option::is_none"
    )]
    pub interface_c_standard: Option<InterfaceRequirement<CStandard>>,
    #[serde(
        rename = "interface-cxx-standard",
        skip_serializing_if = "Option::is_none"
    )]
    pub interface_cxx_standard: Option<InterfaceRequirement<CxxStandard>>,
}

crate::impl_serde!(Serialize for WorkspaceStandardDefaults);

impl WorkspaceStandardDefaults {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.c_standard.is_none()
            && self.cxx_standard.is_none()
            && self.interface_c_standard.is_none()
            && self.interface_cxx_standard.is_none()
    }
}

/// Provenance of an effective implementation standard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(remote = "LanguageStandardSource", rename_all = "kebab-case")]
#[verus_verify]
pub enum LanguageStandardSource {
    Package,
    Target,
    Workspace,
}

crate::impl_serde!(Serialize for LanguageStandardSource);

impl LanguageStandardSource {
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Package => "package",
            Self::Target => "target",
            Self::Workspace => "workspace",
        }
    }
}

/// Provenance of an effective interface standard.
/// `CompileStandard` marks the documented default: no interface
/// field was declared, so the requirement equals the target's
/// effective implementation standard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(remote = "InterfaceStandardSource", rename_all = "kebab-case")]
#[verus_verify]
pub enum InterfaceStandardSource {
    Target,
    Package,
    CompileStandard,
    Workspace,
}

crate::impl_serde!(Serialize for InterfaceStandardSource);

impl InterfaceStandardSource {
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Target => "target",
            Self::Package => "package",
            Self::CompileStandard => "compile-standard",
            Self::Workspace => "workspace",
        }
    }
}

/// A resolved implementation standard plus where it came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(remote = "ResolvedStandard")]
#[verus_verify]
pub struct ResolvedStandard<S> {
    pub standard: S,
    pub source: LanguageStandardSource,
}

impl<S: Serialize> Serialize for ResolvedStandard<S> {
    fn serialize<Ser: serde::Serializer>(&self, serializer: Ser) -> Result<Ser::Ok, Ser::Error> {
        Self::serialize(self, serializer)
    }
}

/// A resolved interface requirement plus where it came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(remote = "InterfaceStandard")]
#[verus_verify]
pub struct InterfaceStandard<S> {
    pub requirement: InterfaceRequirement<S>,
    pub source: InterfaceStandardSource,
}

impl<S: Serialize> Serialize for InterfaceStandard<S> {
    fn serialize<Ser: serde::Serializer>(&self, serializer: Ser) -> Result<Ser::Ok, Ser::Error> {
        Self::serialize(self, serializer)
    }
}

/// Package-level effective implementation standards.  `None` means
/// no declaration anywhere - there is no built-in default, and a
/// target that compiles the language without an effective standard
/// is rejected at manifest load.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[verus_verify]
pub struct ResolvedLanguageStandards {
    pub c: Option<ResolvedStandard<CStandard>>,
    pub cxx: Option<ResolvedStandard<CxxStandard>>,
}

/// Map a package-level declaration to its resolved standard and
/// provenance: literal → `package`, workspace-inherited →
/// `workspace`, absent (or an unresolved marker, debug-asserted
/// here) → `None`.
fn package_resolution<S: Copy>(
    declaration: Option<StandardDeclaration<S>>,
) -> Option<ResolvedStandard<S>> {
    match declaration {
        Some(StandardDeclaration::Declared(standard)) => Some(ResolvedStandard {
            standard,
            source: LanguageStandardSource::Package,
        }),
        Some(StandardDeclaration::Inherited(standard)) => Some(ResolvedStandard {
            standard,
            source: LanguageStandardSource::Workspace,
        }),
        Some(StandardDeclaration::Workspace) => {
            debug_assert!(
                false,
                "unresolved `{{ workspace = true }}` standard marker reached resolution"
            );
            None
        }
        None => None,
    }
}

/// Resolve the package-level effective standards from the
/// `[package]` declarations (literal or workspace-inherited).
#[must_use]
pub fn resolve_language_standards(package: &LanguageStandardSettings) -> ResolvedLanguageStandards {
    ResolvedLanguageStandards {
        c: package_resolution(package.c_standard),
        cxx: package_resolution(package.cxx_standard),
    }
}

verus! {

/// The target's own declaration ▶ the package's standard.
pub open spec fn effective<S>(
    package: Option<ResolvedStandard<S>>, target: Option<StandardDeclaration<S>>,
) -> Option<ResolvedStandard<S>> {
    match target {
        Some(StandardDeclaration::Declared(standard) | StandardDeclaration::Inherited(standard)) => {
            Some(ResolvedStandard { standard, source: LanguageStandardSource::Target })
        },
        // Manifest loading accepts no marker on a target.
        Some(StandardDeclaration::Workspace) | None => package,
    }
}

fn effective_of<S: Copy>(
    package: Option<ResolvedStandard<S>>, target: Option<StandardDeclaration<S>>,
) -> (standard: Option<ResolvedStandard<S>>)
    ensures standard == effective(package, target),
{
    match target {
        Some(StandardDeclaration::Declared(standard) | StandardDeclaration::Inherited(standard)) => {
            Some(ResolvedStandard { standard, source: LanguageStandardSource::Target })
        },
        Some(StandardDeclaration::Workspace) | None => package,
    }
}

/// Effective C implementation standard for one target:
/// target override ▶ package (literal or workspace-inherited).
/// `None` when neither tier declares one.
#[must_use]
pub fn effective_c(package: &ResolvedLanguageStandards, target: &Target) -> (standard: Option<ResolvedStandard<CStandard>>)
    ensures standard == effective(package.c, target.language.c_standard),
{
    effective_of(package.c, target.language.c_standard)
}

/// Effective C++ implementation standard for one target.
#[must_use]
pub fn effective_cxx(package: &ResolvedLanguageStandards, target: &Target) -> (standard: Option<ResolvedStandard<CxxStandard>>)
    ensures standard == effective(package.cxx, target.language.cxx_standard),
{
    effective_of(package.cxx, target.language.cxx_standard)
}

/// The standard of `target`'s sources in `language`.
pub open spec fn standard_for(
    package: ResolvedLanguageStandards, target: Target, language: SourceLanguage,
) -> Option<LanguageStandard> {
    match language {
        SourceLanguage::C => match effective(package.c, target.language.c_standard) {
            Some(resolved) => Some(LanguageStandard::C(resolved.standard)),
            None => None,
        },
        SourceLanguage::Cxx => match effective(package.cxx, target.language.cxx_standard) {
            Some(resolved) => Some(LanguageStandard::Cxx(resolved.standard)),
            None => None,
        },
    }
}

} // verus!

/// Map a package-level *interface* declaration to its provenance:
/// literal → `package`, workspace-inherited → `workspace`.
fn interface_resolution<S: Copy>(
    declaration: Option<StandardDeclaration<InterfaceRequirement<S>>>,
) -> Option<InterfaceStandard<S>> {
    match declaration {
        Some(StandardDeclaration::Declared(requirement)) => Some(InterfaceStandard {
            requirement,
            source: InterfaceStandardSource::Package,
        }),
        Some(StandardDeclaration::Inherited(requirement)) => Some(InterfaceStandard {
            requirement,
            source: InterfaceStandardSource::Workspace,
        }),
        Some(StandardDeclaration::Workspace) => {
            debug_assert!(
                false,
                "unresolved `{{ workspace = true }}` standard marker reached resolution"
            );
            None
        }
        None => None,
    }
}

verus! {

/// The interface requirement of a library-like target: the target's own
/// declaration ▶ the package's ▶ the target's effective implementation
/// standard and newer.
fn interface_of<S: Copy>(
    target: Option<InterfaceRequirement<S>>, package: Option<InterfaceStandard<S>>,
    implementation: Option<ResolvedStandard<S>>,
) -> (interface: Option<InterfaceStandard<S>>)
    ensures
        target matches Some(requirement) ==> interface == Some(
            InterfaceStandard { requirement, source: InterfaceStandardSource::Target }),
        target is None && package is Some ==> interface == package,
        target is None && package is None ==> match implementation {
            Some(resolved) => {
                &&& interface matches Some(found)
                &&& found.source == InterfaceStandardSource::CompileStandard
                &&& found.requirement matches InterfaceRequirement::Requirement(range)
                &&& range.bounds() == (resolved.standard, None::<S>)
            },
            None => interface is None,
        },
{
    if let Some(requirement) = target {
        return Some(InterfaceStandard { requirement, source: InterfaceStandardSource::Target });
    }
    if package.is_some() {
        return package;
    }
    match implementation {
        Some(resolved) => Some(InterfaceStandard {
            requirement: InterfaceRequirement::Requirement(
                StandardRequirement::at_least(resolved.standard),
            ),
            source: InterfaceStandardSource::CompileStandard,
        }),
        None => None,
    }
}

} // verus!

/// Effective C interface requirement for a library-like target.
#[must_use]
pub fn interface_c(
    package: &ResolvedLanguageStandards,
    package_settings: &LanguageStandardSettings,
    target: &Target,
) -> Option<InterfaceStandard<CStandard>> {
    interface_of(
        target.language.interface_c_standard_value(),
        interface_resolution(package_settings.interface_c_standard),
        effective_c(package, target),
    )
}

/// Effective C++ interface requirement for a library-like target.
#[must_use]
pub fn interface_cxx(
    package: &ResolvedLanguageStandards,
    package_settings: &LanguageStandardSettings,
    target: &Target,
) -> Option<InterfaceStandard<CxxStandard>> {
    interface_of(
        target.language.interface_cxx_standard_value(),
        interface_resolution(package_settings.interface_cxx_standard),
        effective_cxx(package, target),
    )
}

/// Whether a dependency target imposes an interface requirement for
/// `language` on its consumers.  A language is relevant when the
/// target has sources of that language, declares a target-level
/// field for it (implementation or interface), or is library-like
/// while the package declares a package-level *interface* standard
/// for it - mirroring the D6 declaration mapping
/// (`dependency_attributes`), so the always-on build-time layer
/// covers every range the post-resolution pass would compose.
/// Package-level implementation defaults never create relevance by
/// themselves.
#[must_use]
pub fn imposes_requirement(
    target: &Target,
    package_settings: &LanguageStandardSettings,
    language: SourceLanguage,
) -> bool {
    let target_declares = match language {
        SourceLanguage::C => {
            target.language.c_standard.is_some() || target.language.interface_c_standard.is_some()
        }
        SourceLanguage::Cxx => {
            target.language.cxx_standard.is_some()
                || target.language.interface_cxx_standard.is_some()
        }
    };
    let library_package_interface = target.kind.is_library_like()
        && match language {
            SourceLanguage::C => package_settings.interface_c_standard.is_some(),
            SourceLanguage::Cxx => package_settings.interface_cxx_standard.is_some(),
        };
    target.has_sources_of(language) || target_declares || library_package_interface
}

/// A first-class standard declaration conflicting with an explicit
/// standard flag in the same package's manifest-derived flags.
#[derive(Debug, PartialEq, Eq)]
#[verus_verify]
pub struct StandardFlagConflict {
    pub package: String,
    pub language: SourceLanguage,
    /// The manifest field family that was declared (`c-standard` or
    /// `cxx-standard`, at package or target level).
    pub field: &'static str,
    /// The flag list carrying the conflicting token (`cflags` or
    /// `cxxflags`).
    pub flag_list: &'static str,
    pub flag: String,
    /// Scope of the conflicting declaration: `Some(target)` when a
    /// target-level field created it (the ambiguity exists only on
    /// that target's compiles), `None` when the package-level field
    /// did (every compile of the language is ambiguous).  The build
    /// planner uses the scope to surface a conflict only when a
    /// matching compile is planned.
    pub target: Option<String>,
}

// Written out, since Verus verifies what a derive adds to this type and cannot
// verify what thiserror generates.
impl std::fmt::Display for StandardFlagConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            package,
            language,
            field,
            flag_list,
            flag,
            target: _,
        } = self;
        write!(
            f,
            "package `{package}` declares a first-class {} standard (`{field}`) but its `{flag_list}` also select one via `{flag}`; remove the flag, or drop the `{field}` declaration and keep the raw flag",
            language.human_label()
        )
    }
}

impl std::error::Error for StandardFlagConflict {}

#[verus_verify]
impl Clone for StandardFlagConflict {
    #[verus_spec(cloned => ensures cloned == *self)]
    fn clone(&self) -> Self {
        Self {
            package: self.package.clone(),
            flag: self.flag.clone(),
            target: self.target.clone(),
            ..*self
        }
    }
}

verus! {

/// The three standard selectors in a manifest-derived flag list.
spec fn standard_token(flag: String) -> bool {
    let bytes = vstd::utf8::encode_utf8(flag@);
    ||| b"-std="@.is_prefix_of(bytes)
    ||| b"--std="@.is_prefix_of(bytes)
    ||| b"/std:"@.is_prefix_of(bytes)
}

fn first_standard_token(flags: &[String]) -> (found: Option<String>)
    ensures
        match found {
            Some(flag) => exists|i: int| {
                &&& 0 <= i < flags@.len()
                &&& flag == #[trigger] flags@[i]
                &&& standard_token(flag)
                &&& forall|j: int| 0 <= j < i ==> !standard_token(#[trigger] flags@[j])
            },
            None => forall|i: int| 0 <= i < flags@.len() ==> !standard_token(#[trigger] flags@[i]),
        },
{
    for flag in iter: flags
        invariant
            forall|i: int| 0 <= i < iter.index() ==> !standard_token(#[trigger] flags@[i]),
    {
        let bytes = flag.as_str().as_bytes();
        if bytes.starts_with(b"-std=") || bytes.starts_with(b"--std=") || bytes.starts_with(b"/std:") {
            return Some(flag.clone());
        }
    }
    None
}

} // verus!

/// Detect the documented conflict candidates: an explicit
/// first-class implementation standard declaration (package or
/// target level) for a language whose manifest-derived flag list
/// also pins a standard.  Runs on resolved flags *before* env
/// augmentation so `CFLAGS` / `CXXFLAGS` remain exempt.
///
/// These are *candidates*, scoped per declaration: the build
/// planner surfaces one only when a compile its scope covers is
/// planned, so an unbuilt sibling target's declaration
/// never gates a command that does not compile it.
#[must_use]
pub fn find_standard_flag_conflicts(
    package: &str,
    settings: &LanguageStandardSettings,
    targets: &[Target],
    flags: &ResolvedProfileFlags,
) -> Vec<StandardFlagConflict> {
    let mut out = Vec::new();
    let mut check = |language: SourceLanguage,
                     field: &'static str,
                     flag_list: &'static str,
                     list: &[String],
                     package_declares: bool,
                     target_declares: fn(&Target) -> bool| {
        let Some(flag) = first_standard_token(list) else {
            return;
        };
        let mut push = |flag: String, target: Option<String>| {
            out.push(StandardFlagConflict {
                package: package.to_owned(),
                language,
                field,
                flag_list,
                flag,
                target,
            });
        };
        if package_declares {
            push(flag, None);
        } else {
            for target in targets {
                if target_declares(target) {
                    push(flag.clone(), Some(target.name.as_str().to_owned()));
                }
            }
        }
    };
    check(
        SourceLanguage::C,
        "c-standard",
        "cflags",
        &flags.cflags,
        settings.c_standard.is_some(),
        |target| target.language.c_standard.is_some(),
    );
    check(
        SourceLanguage::Cxx,
        "cxx-standard",
        "cxxflags",
        &flags.cxxflags,
        settings.cxx_standard.is_some(),
        |target| target.language.cxx_standard.is_some(),
    );
    out
}

/// A target whose declared interface requirement its own sources
/// violate - a manifest contradiction, rejected at load.  The
/// target's own translation units include its own public headers,
/// so the effective implementation standard must lie inside the
/// declared consumable range.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum InterfaceStandardContradiction {
    /// The declared (or inferred) minimum is newer than the
    /// implementation standard.
    #[error(
        "target `{target}` in package `{package}` requires at least `{interface_min}` from consumers (`{field}`) but compiles its {} sources as `{implementation}`; the target's own translation units could not include its own public headers - raise `{}` or lower the interface minimum",
        .language.human_label(),
        implementation_field(*.language)
    )]
    MinAboveImplementation {
        package: String,
        target: String,
        language: SourceLanguage,
        /// The interface field family that was declared
        /// (`interface-c-standard` or `interface-cxx-standard`).
        field: &'static str,
        implementation: LanguageStandard,
        interface_min: LanguageStandard,
    },
    /// The declared maximum is older than the implementation
    /// standard.
    #[error(
        "target `{target}` in package `{package}` accepts consumers only up to `{interface_max}` (`{field}`) but compiles its {} sources as `{implementation}`; the target's own translation units already exceed the declared interface maximum - raise the max or lower `{}`",
        .language.human_label(),
        implementation_field(*.language)
    )]
    MaxBelowImplementation {
        package: String,
        target: String,
        language: SourceLanguage,
        /// The interface field family that was declared.
        field: &'static str,
        implementation: LanguageStandard,
        interface_max: LanguageStandard,
    },
}

/// Detect interface/implementation contradictions: for each
/// library-like target and language it compiles, the effective
/// implementation standard must lie inside the effective interface
/// range - not below its minimum, not above its maximum.
/// Runs on resolved declarations, after workspace-marker
/// resolution.  The compile-standard interface fallback equals the
/// implementation standard, so it can never contradict.
#[must_use]
pub fn find_interface_standard_contradictions(
    package: &crate::Package,
) -> Vec<InterfaceStandardContradiction> {
    fn check<S: StandardLevel>(
        package: &crate::Package,
        target: &Target,
        field: &'static str,
        implementation: Option<ResolvedStandard<S>>,
        interface: Option<InterfaceStandard<S>>,
        lift: impl Fn(S) -> LanguageStandard,
        out: &mut Vec<InterfaceStandardContradiction>,
    ) {
        let (Some(implementation), Some(interface)) = (implementation, interface) else {
            return;
        };
        let InterfaceRequirement::Requirement(requirement) = interface.requirement else {
            return;
        };
        if requirement.min > implementation.standard {
            out.push(InterfaceStandardContradiction::MinAboveImplementation {
                package: package.name.as_str().to_owned(),
                target: target.name.as_str().to_owned(),
                language: S::LANGUAGE,
                field,
                implementation: lift(implementation.standard),
                interface_min: lift(requirement.min),
            });
        }
        if let Some(max) = requirement.max
            && max < implementation.standard
        {
            out.push(InterfaceStandardContradiction::MaxBelowImplementation {
                package: package.name.as_str().to_owned(),
                target: target.name.as_str().to_owned(),
                language: S::LANGUAGE,
                field,
                implementation: lift(implementation.standard),
                interface_max: lift(max),
            });
        }
    }

    let resolved = resolve_language_standards(&package.language);
    let mut out = Vec::new();
    for target in &package.targets {
        let library_like = target.kind.is_library_like();
        if !library_like {
            continue;
        }
        if target.has_sources_of(SourceLanguage::C) {
            check(
                package,
                target,
                "interface-c-standard",
                effective_c(&resolved, target),
                interface_c(&resolved, &package.language, target),
                LanguageStandard::C,
                &mut out,
            );
        }
        if target.has_sources_of(SourceLanguage::Cxx) {
            check(
                package,
                target,
                "interface-cxx-standard",
                effective_cxx(&resolved, target),
                interface_cxx(&resolved, &package.language, target),
                LanguageStandard::Cxx,
                &mut out,
            );
        }
    }
    out
}

/// Per-package language-standard summary carried by
/// `BuildConfiguration`: package-level effective standards plus the
/// effective values for every target.  Values (not provenance) feed
/// the fingerprint; the whole struct feeds `cabin metadata` /
/// `cabin explain build-config`.  Absent entries mean the language
/// has no declared standard anywhere for that scope.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LanguageStandardsSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub c: Option<ResolvedStandard<CStandard>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cxx: Option<ResolvedStandard<CxxStandard>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub targets: BTreeMap<String, TargetStandardsSummary>,
}

/// Effective standards for one target.  Interface entries are
/// present only for library-like kinds.  A C++ library has a C one only if
/// it declares one: that can let C sources see it, so it must differ from
/// the default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TargetStandardsSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub c: Option<ResolvedStandard<CStandard>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cxx: Option<ResolvedStandard<CxxStandard>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interface_c: Option<InterfaceStandard<CStandard>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interface_cxx: Option<InterfaceStandard<CxxStandard>>,
    /// Effective `gnu-extensions` value (target ▶ package ▶
    /// `false`).  Omitted from the serialized form when `false`.
    #[serde(skip_serializing_if = "GnuExtensions::is_off")]
    pub gnu_extensions: GnuExtensions,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub import_std: bool,
}

verus! {

/// What the summary reports of an interface: all but the default for a
/// language that the library is not offered to.
fn reported_interface<S>(interface: Option<InterfaceStandard<S>>, offered: bool) -> (reported:
    Option<InterfaceStandard<S>>)
    ensures
        reported == match interface {
            Some(interface) if interface.source is CompileStandard && !offered => None,
            _ => interface,
        },
{
    match interface {
        Some(InterfaceStandard { source: InterfaceStandardSource::CompileStandard, .. }) if !offered => None,
        _ => interface,
    }
}

fn append_std_module(lines: &mut Vec<String>, enabled: bool)
    ensures
        if enabled {
            &&& final(lines)@.len() == old(lines)@.len() + 1
            &&& final(lines)@.drop_last() == old(lines)@
            &&& final(lines)@.last()@ == "import-std=true"@
        } else {
            final(lines)@ == old(lines)@
        },
{
    if enabled {
        lines.push("import-std=true".to_owned());
    }
}

} // verus!

impl LanguageStandardsSummary {
    /// Compute the summary from a package's declarations.
    #[must_use]
    pub fn from_package(package: &crate::Package) -> Self {
        let resolved = resolve_language_standards(&package.language);
        let targets = package
            .targets
            .iter()
            .map(|target| {
                let library_like = target.kind.is_library_like();
                let attributes = dependency_attributes(target, &resolved, &package.language);
                let offered = offered(&attributes);
                let summary = TargetStandardsSummary {
                    c: effective_c(&resolved, target),
                    cxx: effective_cxx(&resolved, target),
                    interface_c: library_like
                        .then(|| interface_c(&resolved, &package.language, target))
                        .and_then(|interface| reported_interface(interface, offered.c)),
                    interface_cxx: library_like
                        .then(|| interface_cxx(&resolved, &package.language, target))
                        .flatten(),
                    gnu_extensions: effective_gnu_extensions(&package.language, target),
                    import_std: target.language.import_std,
                };
                (target.name.as_str().to_owned(), summary)
            })
            .collect();
        Self {
            c: resolved.c,
            cxx: resolved.cxx,
            targets,
        }
    }

    /// Stable line serialization for the build-configuration
    /// fingerprint.  Values only - provenance must not move the
    /// fingerprint, and absent standards and disabled settings
    /// contribute no line.  `gnu-extensions = "if-available"`
    /// shares `true`'s line: the two lower identically on every
    /// dialect where `true` builds.
    #[must_use]
    pub fn fingerprint_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some(resolved) = &self.c {
            lines.push(format!("c={}", resolved.standard));
        }
        if let Some(resolved) = &self.cxx {
            lines.push(format!("cxx={}", resolved.standard));
        }
        for (name, target) in &self.targets {
            lines.push(format!("target={name}"));
            if let Some(resolved) = &target.c {
                lines.push(format!("c={}", resolved.standard));
            }
            if let Some(resolved) = &target.cxx {
                lines.push(format!("cxx={}", resolved.standard));
            }
            if let Some(interface) = &target.interface_c {
                lines.push(format!("interface-c={}", interface.requirement));
            }
            if let Some(interface) = &target.interface_cxx {
                lines.push(format!("interface-cxx={}", interface.requirement));
            }
            if !target.gnu_extensions.is_off() {
                lines.push("gnu-extensions=true".to_owned());
            }
            append_std_module(&mut lines, target.import_std);
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TargetKind, TargetName};
    use camino::Utf8PathBuf;
    use std::assert_matches;

    fn target(kind: TargetKind, sources: &[&str], language: LanguageStandardSettings) -> Target {
        Target {
            name: TargetName::new("t").unwrap(),
            kind,
            sources: sources.iter().map(Utf8PathBuf::from).collect(),
            include_dirs: Vec::new(),
            defines: Vec::new(),
            deps: Vec::new(),
            required_features: Vec::new(),
            language,
            links: None,
            interface_defines: Vec::new(),
            conditional_sources: Vec::new(),
            conditional_interface_defines: Vec::new(),
            instruction_sets: BTreeMap::new(),
            fp_contract: None,
            float_store: false,
            strict_aliasing: true,
            wrapv: false,
            objc_arc: false,
            header_units: BTreeMap::new(),
            pch: crate::PrecompiledHeaders::default(),
        }
    }

    fn requirement<S>(min: S) -> InterfaceRequirement<S> {
        InterfaceRequirement::Requirement(StandardRequirement { min, max: None })
    }

    #[test]
    fn every_accepted_identifier_parses_and_round_trips() {
        for s in CStandard::ALL {
            assert_eq!(CStandard::parse(s.as_str()).unwrap(), s);
        }
        for s in CxxStandard::ALL {
            assert_eq!(CxxStandard::parse(s.as_str()).unwrap(), s);
        }
    }

    #[test]
    fn aliases_normalize_immediately() {
        assert_eq!(CStandard::parse("c90").unwrap(), CStandard::C89);
        assert_eq!(CxxStandard::parse("c++03").unwrap(), CxxStandard::Cxx98);
        // The alias never survives as a spelling of its own.
        assert_eq!(CStandard::parse("c90").unwrap().as_str(), "c89");
        assert_eq!(CxxStandard::parse("c++03").unwrap().as_str(), "c++98");
    }

    #[test]
    fn unknown_values_list_the_accepted_identifiers() {
        let err = CStandard::parse("c++17").unwrap_err();
        assert_eq!(
            err.to_string(),
            "unknown C standard `c++17`: expected one of c89, c99, c11, c17, c23"
        );
        let err = CxxStandard::parse("c++29").unwrap_err();
        assert_eq!(
            err.to_string(),
            "unknown C++ standard `c++29`: expected one of c++98, c++11, c++14, c++17, c++20, c++23, c++26"
        );
    }

    #[test]
    fn gnu_spellings_are_ordinary_unknown_values() {
        for value in ["gnu89", "gnu99", "gnu11", "gnu17", "gnu23", "gnu90"] {
            let err = CStandard::parse(value).unwrap_err();
            assert_matches!(
                &err,
                LanguageStandardParseError::Unknown { value: v, .. } if v == value,
                "unexpected error for {value}: {err}"
            );
            // No special-cased hint: gnu spellings are unknown
            // values like any other.
            assert!(!err.to_string().contains("gnu-extensions"));
        }
        for value in [
            "gnu++98", "gnu++03", "gnu++11", "gnu++14", "gnu++17", "gnu++20", "gnu++23", "gnu++26",
        ] {
            let err = CxxStandard::parse(value).unwrap_err();
            assert_matches!(
                &err,
                LanguageStandardParseError::Unknown { value: v, .. } if v == value,
                "unexpected error for {value}: {err}"
            );
            assert!(!err.to_string().contains("gnu-extensions"));
        }
    }

    #[test]
    fn range_like_strings_point_at_the_table_syntax() {
        for value in [
            ">=c11", "<=c17", ">c99", "<c23", "c11,c17", "c11, c17", "c11..c17",
        ] {
            let err = CStandard::parse(value).unwrap_err();
            assert_matches!(
                err,
                LanguageStandardParseError::RangeSyntax { .. },
                "expected range-syntax error for {value}, got: {err}"
            );
            assert!(err.to_string().contains(r#"{ min = "...", max = "..." }"#));
        }
        for value in [
            ">=c++17",
            "<=c++20",
            ">c++11",
            "<c++23",
            "c++17,c++20",
            "c++17..c++20",
        ] {
            let err = CxxStandard::parse(value).unwrap_err();
            assert_matches!(
                err,
                LanguageStandardParseError::RangeSyntax { .. },
                "expected range-syntax error for {value}, got: {err}"
            );
        }
        // The interface parsers share the same rejection: the string
        // form stays minimum-only, and the diagnostic names the
        // table form that declares a bounded range.
        assert_matches!(
            parse_interface_c(">=c11").unwrap_err(),
            LanguageStandardParseError::RangeSyntax { .. }
        );
        assert_matches!(
            parse_interface_cxx("c++17..c++20").unwrap_err(),
            LanguageStandardParseError::RangeSyntax { .. }
        );
    }

    #[test]
    fn bounded_validates_the_range() {
        assert_eq!(
            StandardRequirement::bounded(CxxStandard::Cxx17, Some(CxxStandard::Cxx23)).unwrap(),
            StandardRequirement {
                min: CxxStandard::Cxx17,
                max: Some(CxxStandard::Cxx23),
            }
        );
        // A single-standard range is valid (min == max).
        assert!(StandardRequirement::bounded(CStandard::C17, Some(CStandard::C17)).is_ok());
        assert_eq!(
            StandardRequirement::bounded(CStandard::C17, None).unwrap(),
            StandardRequirement::at_least(CStandard::C17)
        );
        let err =
            StandardRequirement::bounded(CxxStandard::Cxx20, Some(CxxStandard::Cxx14)).unwrap_err();
        assert_matches!(
            err,
            LanguageStandardParseError::EmptyRange { .. },
            "expected empty-range error, got: {err}"
        );
        assert_eq!(
            err.to_string(),
            "empty C++ interface requirement: min `c++20` is newer than max `c++14`; an inclusive range needs min <= max"
        );
    }

    #[test]
    fn inverted_declarations_allow_no_consumer() {
        use crate::standard_compatibility::Requirement;

        let inverted = StandardRequirement {
            min: CStandard::C17,
            max: Some(CStandard::C99),
        };
        assert_eq!(Requirement::from_declared(inverted), Requirement::Forbidden);
    }

    #[test]
    fn none_is_interface_only() {
        assert_eq!(
            parse_interface_c("none").unwrap(),
            InterfaceRequirement::None
        );
        assert_eq!(
            parse_interface_cxx("none").unwrap(),
            InterfaceRequirement::None
        );
        let err = CStandard::parse("none").unwrap_err();
        assert_matches!(
            err,
            LanguageStandardParseError::NoneOnImplementation { .. },
            "expected misplaced-none error, got: {err}"
        );
        assert!(err.to_string().contains("interface-c-standard"));
        let err = CxxStandard::parse("none").unwrap_err();
        assert_matches!(err, LanguageStandardParseError::NoneOnImplementation { .. });
    }

    #[test]
    fn interface_parsers_accept_every_identifier_and_alias() {
        for s in CStandard::ALL {
            assert_eq!(parse_interface_c(s.as_str()).unwrap(), requirement(s));
        }
        for s in CxxStandard::ALL {
            assert_eq!(parse_interface_cxx(s.as_str()).unwrap(), requirement(s));
        }
        assert_eq!(
            parse_interface_c("c90").unwrap(),
            requirement(CStandard::C89)
        );
        assert_eq!(
            parse_interface_cxx("c++03").unwrap(),
            requirement(CxxStandard::Cxx98)
        );
    }

    #[test]
    fn standards_order_chronologically() {
        assert!(CStandard::C89 < CStandard::C99);
        assert!(CStandard::C99 < CStandard::C11);
        assert!(CStandard::C11 < CStandard::C17);
        assert!(CStandard::C17 < CStandard::C23);
        assert!(CxxStandard::Cxx98 < CxxStandard::Cxx11);
        assert!(CxxStandard::Cxx11 < CxxStandard::Cxx14);
        assert!(CxxStandard::Cxx14 < CxxStandard::Cxx17);
        assert!(CxxStandard::Cxx17 < CxxStandard::Cxx20);
        assert!(CxxStandard::Cxx20 < CxxStandard::Cxx23);
        assert!(CxxStandard::Cxx23 < CxxStandard::Cxx26);
    }

    #[test]
    fn msvc_spellings_cover_exactly_the_stable_flags() {
        assert_eq!(
            LanguageStandard::Cxx(CxxStandard::Cxx20).msvc_spelling(),
            Some("/std:c++20")
        );
        assert_eq!(
            LanguageStandard::C(CStandard::C17).msvc_spelling(),
            Some("/std:c17")
        );
        assert_eq!(LanguageStandard::C(CStandard::C99).msvc_spelling(), None);
        assert_eq!(
            LanguageStandard::Cxx(CxxStandard::Cxx23).msvc_spelling(),
            Some("/std:c++23")
        );
        assert_eq!(
            LanguageStandard::Cxx(CxxStandard::Cxx26).msvc_spelling(),
            None
        );
        assert_eq!(
            LanguageStandard::Cxx(CxxStandard::Cxx11).msvc_spelling(),
            None
        );
    }

    #[test]
    fn standard_requirement_serde_round_trips_bounds() {
        let min_only = StandardRequirement::at_least(CxxStandard::Cxx17);
        let json = serde_json::to_string(&min_only).unwrap();
        // An absent `max` is omitted: the wire form carries exactly
        // the declared bounds.
        assert_eq!(json, r#"{"min":"c++17"}"#);
        let parsed: StandardRequirement<CxxStandard> = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, min_only);
        // An explicit `max: null` also reads as unbounded.
        let parsed: StandardRequirement<CxxStandard> =
            serde_json::from_str(r#"{"min":"c++17","max":null}"#).unwrap();
        assert_eq!(parsed, min_only);

        let with_max = StandardRequirement {
            min: CStandard::C11,
            max: Some(CStandard::C17),
        };
        let json = serde_json::to_string(&with_max).unwrap();
        assert_eq!(json, r#"{"min":"c11","max":"c17"}"#);
        let parsed: StandardRequirement<CStandard> = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, with_max);

        // An empty range is rejected on read - every wire format
        // enforces the `min <= max` invariant.
        let err =
            serde_json::from_str::<StandardRequirement<CStandard>>(r#"{"min":"c17","max":"c99"}"#)
                .unwrap_err();
        assert!(
            err.to_string().contains("empty C interface requirement"),
            "unexpected error: {err}"
        );
        // Unknown fields fall through `deny_unknown_fields`.
        assert!(
            serde_json::from_str::<StandardRequirement<CStandard>>(
                r#"{"min":"c11","exact":"c17"}"#
            )
            .is_err()
        );
    }

    #[test]
    fn interface_requirement_serde_round_trips() {
        let none: InterfaceRequirement<CxxStandard> = InterfaceRequirement::None;
        let json = serde_json::to_string(&none).unwrap();
        assert_eq!(json, "\"none\"");
        let parsed: InterfaceRequirement<CxxStandard> = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, none);

        let req = requirement(CxxStandard::Cxx20);
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, r#"{"min":"c++20"}"#);
        let parsed: InterfaceRequirement<CxxStandard> = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, req);

        // A bare standard string is not a serialized requirement.
        assert!(serde_json::from_str::<InterfaceRequirement<CxxStandard>>("\"c++20\"").is_err());
    }

    #[test]
    fn interface_requirement_displays_min_max_and_none() {
        assert_eq!(
            InterfaceRequirement::<CxxStandard>::None.to_string(),
            "none"
        );
        assert_eq!(requirement(CxxStandard::Cxx17).to_string(), "c++17");
        assert_eq!(
            InterfaceRequirement::Requirement(StandardRequirement {
                min: CStandard::C11,
                max: Some(CStandard::C17),
            })
            .to_string(),
            "c11..c17"
        );
    }

    #[test]
    fn gnu_extensions_default_false_with_target_over_package() {
        let plain = target(
            TargetKind::Executable,
            &["a.cc"],
            LanguageStandardSettings::default(),
        );
        let none = LanguageStandardSettings::default();
        assert_eq!(effective_gnu_extensions(&none, &plain), GnuExtensions::Off);

        let package_on = LanguageStandardSettings {
            gnu_extensions: Some(GnuExtensions::On),
            ..Default::default()
        };
        assert_eq!(
            effective_gnu_extensions(&package_on, &plain),
            GnuExtensions::On
        );

        let target_off = target(
            TargetKind::Executable,
            &["a.cc"],
            LanguageStandardSettings {
                gnu_extensions: Some(GnuExtensions::Off),
                ..Default::default()
            },
        );
        assert_eq!(
            effective_gnu_extensions(&package_on, &target_off),
            GnuExtensions::Off
        );

        let target_on = target(
            TargetKind::Executable,
            &["a.cc"],
            LanguageStandardSettings {
                gnu_extensions: Some(GnuExtensions::On),
                ..Default::default()
            },
        );
        assert_eq!(
            effective_gnu_extensions(&none, &target_on),
            GnuExtensions::On
        );

        let target_if_available = target(
            TargetKind::Executable,
            &["a.cc"],
            LanguageStandardSettings {
                gnu_extensions: Some(GnuExtensions::IfAvailable),
                ..Default::default()
            },
        );
        assert_eq!(
            effective_gnu_extensions(&package_on, &target_if_available),
            GnuExtensions::IfAvailable
        );
        let package_if_available = LanguageStandardSettings {
            gnu_extensions: Some(GnuExtensions::IfAvailable),
            ..Default::default()
        };
        assert_eq!(
            effective_gnu_extensions(&package_if_available, &plain),
            GnuExtensions::IfAvailable
        );
        assert_eq!(
            effective_gnu_extensions(&package_if_available, &target_off),
            GnuExtensions::Off
        );
    }

    /// `false` and `true` keep their boolean wire form, so documents
    /// that predate `"if-available"` serialize byte-identically; any
    /// other string is rejected naming the accepted values.
    #[test]
    fn gnu_extensions_serde_keeps_booleans_and_adds_if_available() {
        for (value, json) in [
            (GnuExtensions::Off, "false"),
            (GnuExtensions::On, "true"),
            (GnuExtensions::IfAvailable, r#""if-available""#),
        ] {
            assert_eq!(serde_json::to_string(&value).unwrap(), json);
            assert_eq!(serde_json::from_str::<GnuExtensions>(json).unwrap(), value);
        }
        for bad in [r#""true""#, r#""yes""#, "1"] {
            let err = serde_json::from_str::<GnuExtensions>(bad).unwrap_err();
            assert!(
                err.to_string()
                    .contains(r#"`true`, `false`, or `"if-available"`"#),
                "unexpected error for {bad}: {err}"
            );
        }
        // The canonical package metadata serializes the package-level
        // settings with this impl.
        let settings = |value| LanguageStandardSettings {
            gnu_extensions: Some(value),
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_string(&settings(GnuExtensions::On)).unwrap(),
            r#"{"gnu_extensions":true}"#
        );
        assert_eq!(
            serde_json::to_string(&settings(GnuExtensions::Off)).unwrap(),
            r#"{"gnu_extensions":false}"#
        );
        assert_eq!(
            serde_json::to_string(&settings(GnuExtensions::IfAvailable)).unwrap(),
            r#"{"gnu_extensions":"if-available"}"#
        );
    }

    #[test]
    fn effective_standard_prefers_target_then_package_then_none() {
        let undeclared = resolve_language_standards(&LanguageStandardSettings::default());
        let plain = target(
            TargetKind::Executable,
            &["a.cc"],
            LanguageStandardSettings::default(),
        );
        assert_eq!(effective_cxx(&undeclared, &plain), None);
        assert_eq!(effective_c(&undeclared, &plain), None);

        let package = resolve_language_standards(&LanguageStandardSettings {
            cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx14)),
            ..Default::default()
        });
        let effective = effective_cxx(&package, &plain).unwrap();
        assert_eq!(effective.standard, CxxStandard::Cxx14);
        assert_eq!(effective.source, LanguageStandardSource::Package);
        // A declared C++ standard yields no effective C standard.
        assert_eq!(effective_c(&package, &plain), None);

        let overridden = target(
            TargetKind::Executable,
            &["a.cc"],
            LanguageStandardSettings {
                cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
                ..Default::default()
            },
        );
        let effective = effective_cxx(&package, &overridden).unwrap();
        assert_eq!(effective.standard, CxxStandard::Cxx20);
        assert_eq!(effective.source, LanguageStandardSource::Target);
    }

    #[test]
    fn interface_standard_falls_back_to_explicit_compile_standard_or_none() {
        let package_settings = LanguageStandardSettings {
            cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
            ..Default::default()
        };
        let resolved = resolve_language_standards(&package_settings);
        let lib = target(
            TargetKind::Library,
            &["a.cc"],
            LanguageStandardSettings::default(),
        );
        let interface = interface_cxx(&resolved, &package_settings, &lib).unwrap();
        assert_eq!(interface.requirement, requirement(CxxStandard::Cxx20));
        assert_eq!(interface.source, InterfaceStandardSource::CompileStandard);
        // No implementation or interface standard anywhere: no
        // interface value either (there is no built-in default).
        let undeclared = LanguageStandardSettings::default();
        let resolved_undeclared = resolve_language_standards(&undeclared);
        assert_eq!(interface_cxx(&resolved_undeclared, &undeclared, &lib), None);
        assert_eq!(interface_c(&resolved_undeclared, &undeclared, &lib), None);

        let package_interface = LanguageStandardSettings {
            cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
            interface_cxx_standard: Some(StandardDeclaration::Declared(requirement(
                CxxStandard::Cxx17,
            ))),
            ..Default::default()
        };
        let resolved = resolve_language_standards(&package_interface);
        let interface = interface_cxx(&resolved, &package_interface, &lib).unwrap();
        assert_eq!(interface.requirement, requirement(CxxStandard::Cxx17));
        assert_eq!(interface.source, InterfaceStandardSource::Package);

        let lib_override = target(
            TargetKind::Library,
            &["a.cc"],
            LanguageStandardSettings {
                interface_cxx_standard: Some(StandardDeclaration::Declared(requirement(
                    CxxStandard::Cxx14,
                ))),
                ..Default::default()
            },
        );
        let interface = interface_cxx(&resolved, &package_interface, &lib_override).unwrap();
        assert_eq!(interface.requirement, requirement(CxxStandard::Cxx14));
        assert_eq!(interface.source, InterfaceStandardSource::Target);
    }

    #[test]
    fn a_c_interface_comes_from_the_target_then_the_package_then_the_sources() {
        let mut settings = LanguageStandardSettings {
            c_standard: Some(StandardDeclaration::Declared(CStandard::C23)),
            // The other language's values never answer for C.
            cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
            interface_cxx_standard: Some(StandardDeclaration::Declared(requirement(
                CxxStandard::Cxx17,
            ))),
            ..Default::default()
        };
        let mut lib = target(
            TargetKind::Library,
            &["a.c"],
            LanguageStandardSettings::default(),
        );
        let interface = |settings: &LanguageStandardSettings, lib: &Target| {
            let resolved =
                interface_c(&resolve_language_standards(settings), settings, lib).unwrap();
            (resolved.requirement, resolved.source)
        };
        assert_eq!(
            interface(&settings, &lib),
            (
                requirement(CStandard::C23),
                InterfaceStandardSource::CompileStandard
            )
        );
        settings.interface_c_standard =
            Some(StandardDeclaration::Declared(requirement(CStandard::C11)));
        assert_eq!(
            interface(&settings, &lib),
            (
                requirement(CStandard::C11),
                InterfaceStandardSource::Package
            )
        );
        lib.language.interface_c_standard =
            Some(StandardDeclaration::Declared(requirement(CStandard::C99)));
        assert_eq!(
            interface(&settings, &lib),
            (requirement(CStandard::C99), InterfaceStandardSource::Target)
        );
    }

    #[test]
    fn declared_none_interface_survives_resolution() {
        let package_settings = LanguageStandardSettings {
            cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
            ..Default::default()
        };
        let resolved = resolve_language_standards(&package_settings);
        let lib = target(
            TargetKind::Library,
            &["a.cc"],
            LanguageStandardSettings {
                interface_cxx_standard: Some(StandardDeclaration::Declared(
                    InterfaceRequirement::None,
                )),
                ..Default::default()
            },
        );
        let interface = interface_cxx(&resolved, &package_settings, &lib).unwrap();
        assert_eq!(interface.requirement, InterfaceRequirement::None);
        assert_eq!(interface.source, InterfaceStandardSource::Target);
        assert_eq!(interface.requirement.min(), None);
    }

    #[test]
    fn imposes_requirement_relevance_rules() {
        let none = LanguageStandardSettings::default();
        // A pure-C library imposes no C++ requirement.
        let c_lib = target(
            TargetKind::Library,
            &["a.c"],
            LanguageStandardSettings::default(),
        );
        assert!(imposes_requirement(&c_lib, &none, SourceLanguage::C));
        assert!(!imposes_requirement(&c_lib, &none, SourceLanguage::Cxx));

        // A package-level *implementation* default alone creates no
        // relevance for a target without that language.
        let package_impl = LanguageStandardSettings {
            cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
            ..Default::default()
        };
        assert!(!imposes_requirement(
            &c_lib,
            &package_impl,
            SourceLanguage::Cxx
        ));

        // A target-level field (implementation or interface) does.
        let declared = target(
            TargetKind::Library,
            &["a.c"],
            LanguageStandardSettings {
                interface_cxx_standard: Some(StandardDeclaration::Declared(requirement(
                    CxxStandard::Cxx17,
                ))),
                ..Default::default()
            },
        );
        assert!(imposes_requirement(&declared, &none, SourceLanguage::Cxx));

        // Header-only + package-level *interface* standard does.
        let header_only = target(
            TargetKind::HeaderOnly,
            &[],
            LanguageStandardSettings::default(),
        );
        assert!(!imposes_requirement(
            &header_only,
            &none,
            SourceLanguage::Cxx
        ));
        let package_interface = LanguageStandardSettings {
            interface_cxx_standard: Some(StandardDeclaration::Declared(requirement(
                CxxStandard::Cxx20,
            ))),
            ..Default::default()
        };
        assert!(imposes_requirement(
            &header_only,
            &package_interface,
            SourceLanguage::Cxx
        ));
        // ... but not via a package-level implementation default.
        assert!(!imposes_requirement(
            &header_only,
            &package_impl,
            SourceLanguage::Cxx
        ));
    }

    #[test]
    fn standard_token_is_the_first_selector_at_a_flag_boundary() {
        let flags = ["-DMSG=-std=c99", "--std=c17", "/std:c11"].map(String::from);
        assert_eq!(first_standard_token(&flags).as_deref(), Some("--std=c17"));
    }

    #[test]
    fn conflict_fires_only_for_declared_language_and_matching_bucket() {
        let flags = ResolvedProfileFlags {
            cxxflags: vec!["-std=c++14".to_owned()],
            ..Default::default()
        };
        let declared_cxx = LanguageStandardSettings {
            cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx17)),
            ..Default::default()
        };

        // Nothing declared: never a conflict.
        assert!(
            find_standard_flag_conflicts("p", &LanguageStandardSettings::default(), &[], &flags)
                .is_empty()
        );

        // Declared C++ + `-std=` in cxxflags: a package-scoped
        // conflict candidate.
        let conflicts = find_standard_flag_conflicts("p", &declared_cxx, &[], &flags);
        let conflict = conflicts.first().unwrap();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflict.language, SourceLanguage::Cxx);
        assert_eq!(conflict.flag, "-std=c++14");
        assert_eq!(conflict.field, "cxx-standard");
        assert_eq!(conflict.target, None);
        assert!(conflict.to_string().contains("cxx-standard"));

        // Declared C++ + `-std=` in cflags only: no conflict.
        let c_only_flags = ResolvedProfileFlags {
            cflags: vec!["-std=c99".to_owned()],
            ..Default::default()
        };
        assert!(find_standard_flag_conflicts("p", &declared_cxx, &[], &c_only_flags).is_empty());

        // A target-level declaration counts as declared.
        let t = target(
            TargetKind::Executable,
            &["a.c"],
            LanguageStandardSettings {
                c_standard: Some(StandardDeclaration::Declared(CStandard::C17)),
                ..Default::default()
            },
        );
        let conflicts = find_standard_flag_conflicts(
            "p",
            &LanguageStandardSettings::default(),
            std::slice::from_ref(&t),
            &c_only_flags,
        );
        let conflict = conflicts.first().unwrap();
        assert_eq!(conflict.language, SourceLanguage::C);
        assert_eq!(conflict.flag_list, "cflags");
        // A target-level declaration scopes the candidate to that
        // target so the planner only surfaces it when the target's
        // compile is planned.
        assert_eq!(conflict.target.as_deref(), Some("t"));

        // The MSVC spelling also selects a standard.
        let msvc_flags = ResolvedProfileFlags {
            cxxflags: vec!["/std:c++latest".to_owned()],
            ..Default::default()
        };
        assert!(!find_standard_flag_conflicts("p", &declared_cxx, &[], &msvc_flags).is_empty());
    }

    fn package_with(targets: Vec<Target>, language: LanguageStandardSettings) -> crate::Package {
        use crate::{Package, PackageName};
        Package::new(
            PackageName::new("demo").unwrap(),
            semver::Version::parse("0.1.0").unwrap(),
            targets,
            Vec::new(),
        )
        .unwrap()
        .with_language(language)
    }

    #[test]
    fn contradiction_fires_when_interface_minimum_exceeds_implementation() {
        // Target-level interface newer than the package
        // implementation standard the target compiles with.
        let lib = target(
            TargetKind::Library,
            &["a.cc"],
            LanguageStandardSettings {
                interface_cxx_standard: Some(StandardDeclaration::Declared(requirement(
                    CxxStandard::Cxx20,
                ))),
                ..Default::default()
            },
        );
        let package = package_with(
            vec![lib],
            LanguageStandardSettings {
                cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx17)),
                ..Default::default()
            },
        );
        let contradictions = find_interface_standard_contradictions(&package);
        assert_eq!(contradictions.len(), 1);
        let contradiction = &contradictions[0];
        assert_eq!(
            *contradiction,
            InterfaceStandardContradiction::MinAboveImplementation {
                package: "demo".to_owned(),
                target: "t".to_owned(),
                language: SourceLanguage::Cxx,
                field: "interface-cxx-standard",
                implementation: LanguageStandard::Cxx(CxxStandard::Cxx17),
                interface_min: LanguageStandard::Cxx(CxxStandard::Cxx20),
            }
        );
        let message = contradiction.to_string();
        assert!(
            message.contains("could not include its own public headers"),
            "message must state the reason plainly: {message}"
        );

        // Same shape on the C side, via package-level interface.
        let c_lib = target(
            TargetKind::Library,
            &["a.c"],
            LanguageStandardSettings::default(),
        );
        let package = package_with(
            vec![c_lib],
            LanguageStandardSettings {
                c_standard: Some(StandardDeclaration::Declared(CStandard::C11)),
                interface_c_standard: Some(StandardDeclaration::Declared(requirement(
                    CStandard::C23,
                ))),
                ..Default::default()
            },
        );
        let contradictions = find_interface_standard_contradictions(&package);
        assert_eq!(contradictions.len(), 1);
        assert_matches!(
            contradictions[0],
            InterfaceStandardContradiction::MinAboveImplementation {
                field: "interface-c-standard",
                ..
            }
        );
    }

    #[test]
    fn contradiction_fires_when_implementation_exceeds_interface_maximum() {
        // The target compiles as c++26 but caps consumers at c++23:
        // its own translation units exceed the declared maximum.
        let lib = target(
            TargetKind::Library,
            &["a.cc"],
            LanguageStandardSettings {
                interface_cxx_standard: Some(StandardDeclaration::Declared(
                    InterfaceRequirement::Requirement(StandardRequirement {
                        min: CxxStandard::Cxx17,
                        max: Some(CxxStandard::Cxx23),
                    }),
                )),
                ..Default::default()
            },
        );
        let package = package_with(
            vec![lib],
            LanguageStandardSettings {
                cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx26)),
                ..Default::default()
            },
        );
        let contradictions = find_interface_standard_contradictions(&package);
        assert_eq!(contradictions.len(), 1);
        assert_eq!(
            contradictions[0],
            InterfaceStandardContradiction::MaxBelowImplementation {
                package: "demo".to_owned(),
                target: "t".to_owned(),
                language: SourceLanguage::Cxx,
                field: "interface-cxx-standard",
                implementation: LanguageStandard::Cxx(CxxStandard::Cxx26),
                interface_max: LanguageStandard::Cxx(CxxStandard::Cxx23),
            }
        );
        let message = contradictions[0].to_string();
        assert!(
            message.contains("exceed the declared interface maximum"),
            "message must state the reason plainly: {message}"
        );

        // An implementation inside the declared range is fine.
        let lib = target(
            TargetKind::Library,
            &["a.cc"],
            LanguageStandardSettings {
                interface_cxx_standard: Some(StandardDeclaration::Declared(
                    InterfaceRequirement::Requirement(StandardRequirement {
                        min: CxxStandard::Cxx17,
                        max: Some(CxxStandard::Cxx23),
                    }),
                )),
                ..Default::default()
            },
        );
        let package = package_with(
            vec![lib],
            LanguageStandardSettings {
                cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
                ..Default::default()
            },
        );
        assert!(find_interface_standard_contradictions(&package).is_empty());
    }

    #[test]
    fn contradiction_ignores_equal_older_none_and_non_compiling_targets() {
        // Interface at or below the implementation standard is fine.
        for interface in [CxxStandard::Cxx17, CxxStandard::Cxx14] {
            let lib = target(
                TargetKind::Library,
                &["a.cc"],
                LanguageStandardSettings {
                    interface_cxx_standard: Some(StandardDeclaration::Declared(requirement(
                        interface,
                    ))),
                    ..Default::default()
                },
            );
            let package = package_with(
                vec![lib],
                LanguageStandardSettings {
                    cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx17)),
                    ..Default::default()
                },
            );
            assert!(find_interface_standard_contradictions(&package).is_empty());
        }

        // `none` imposes no minimum, so it cannot contradict.
        let lib = target(
            TargetKind::Library,
            &["a.cc"],
            LanguageStandardSettings {
                interface_cxx_standard: Some(StandardDeclaration::Declared(
                    InterfaceRequirement::None,
                )),
                ..Default::default()
            },
        );
        let package = package_with(
            vec![lib],
            LanguageStandardSettings {
                cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx17)),
                ..Default::default()
            },
        );
        assert!(find_interface_standard_contradictions(&package).is_empty());

        // A header-only target has no translation units, so a newer
        // interface minimum is not a contradiction.
        let header_only = target(
            TargetKind::HeaderOnly,
            &[],
            LanguageStandardSettings::default(),
        );
        let package = package_with(
            vec![header_only],
            LanguageStandardSettings {
                cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx17)),
                interface_cxx_standard: Some(StandardDeclaration::Declared(requirement(
                    CxxStandard::Cxx20,
                ))),
                ..Default::default()
            },
        );
        assert!(find_interface_standard_contradictions(&package).is_empty());

        // A pure-C library with a newer C++ interface minimum has no
        // C++ translation units of its own.
        let c_lib = target(
            TargetKind::Library,
            &["a.c"],
            LanguageStandardSettings {
                interface_cxx_standard: Some(StandardDeclaration::Declared(requirement(
                    CxxStandard::Cxx26,
                ))),
                ..Default::default()
            },
        );
        let package = package_with(
            vec![c_lib],
            LanguageStandardSettings {
                c_standard: Some(StandardDeclaration::Declared(CStandard::C11)),
                cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx17)),
                ..Default::default()
            },
        );
        assert!(find_interface_standard_contradictions(&package).is_empty());

        // Executables never carry interface requirements.
        let exe = target(
            TargetKind::Executable,
            &["a.cc"],
            LanguageStandardSettings::default(),
        );
        let package = package_with(
            vec![exe],
            LanguageStandardSettings {
                cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx17)),
                interface_cxx_standard: Some(StandardDeclaration::Declared(requirement(
                    CxxStandard::Cxx20,
                ))),
                ..Default::default()
            },
        );
        assert!(find_interface_standard_contradictions(&package).is_empty());
    }

    #[test]
    fn summary_lists_every_target_with_interface_only_for_library_like() {
        use crate::{Package, PackageName};
        let package = Package::new(
            PackageName::new("demo").unwrap(),
            semver::Version::parse("0.1.0").unwrap(),
            vec![
                target(
                    TargetKind::Executable,
                    &["main.cc"],
                    LanguageStandardSettings::default(),
                ),
                Target {
                    name: TargetName::new("core").unwrap(),
                    ..target(
                        TargetKind::Library,
                        &["core.cc"],
                        LanguageStandardSettings {
                            cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
                            interface_cxx_standard: Some(StandardDeclaration::Declared(
                                requirement(CxxStandard::Cxx17),
                            )),
                            gnu_extensions: Some(GnuExtensions::IfAvailable),
                            ..Default::default()
                        },
                    )
                },
            ],
            Vec::new(),
        )
        .unwrap()
        .with_language(LanguageStandardSettings {
            cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx17)),
            ..Default::default()
        });
        let summary = LanguageStandardsSummary::from_package(&package);
        assert_eq!(summary.cxx.unwrap().standard, CxxStandard::Cxx17);
        assert_eq!(summary.c, None);
        assert_eq!(summary.targets.len(), 2);
        let exe = &summary.targets["t"];
        assert!(exe.interface_c.is_none() && exe.interface_cxx.is_none());
        assert_eq!(exe.gnu_extensions, GnuExtensions::Off);
        let core = &summary.targets["core"];
        assert_eq!(core.cxx.unwrap().standard, CxxStandard::Cxx20);
        assert_eq!(
            core.interface_cxx.unwrap().requirement,
            requirement(CxxStandard::Cxx17)
        );
        assert_eq!(core.gnu_extensions, GnuExtensions::IfAvailable);
        // `cabin metadata` reports the declared value, as written.
        assert_eq!(
            serde_json::to_value(core).unwrap()["gnu_extensions"],
            "if-available"
        );
        assert!(
            serde_json::to_value(exe)
                .unwrap()
                .get("gnu_extensions")
                .is_none()
        );
        // No C standard is declared anywhere, so the library gets
        // no C interface entry either.
        assert_eq!(core.interface_c, None);
    }

    /// Declaring the C interface of a C++ library lets the C sources of its
    /// dependents see it, which changes their commands.
    #[test]
    fn a_cxx_library_has_only_a_declared_c_interface() {
        use crate::{Package, PackageName};
        let interface = |source: &str, interface_c_standard| {
            let settings = LanguageStandardSettings {
                interface_c_standard,
                ..Default::default()
            };
            let package = Package::new(
                PackageName::new("demo").unwrap(),
                semver::Version::parse("0.1.0").unwrap(),
                vec![target(TargetKind::Library, &[source], settings)],
                Vec::new(),
            );
            let package = package.unwrap().with_language(LanguageStandardSettings {
                c_standard: Some(StandardDeclaration::Declared(CStandard::C11)),
                cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx17)),
                ..Default::default()
            });
            let summary = LanguageStandardsSummary::from_package(&package);
            let line = "interface-c=c11".to_owned();
            let interface_c = summary.targets["t"].interface_c;
            assert_eq!(
                summary.fingerprint_lines().contains(&line),
                interface_c.is_some()
            );
            interface_c.map(|interface| interface.source)
        };
        let declared = Some(StandardDeclaration::Declared(requirement(CStandard::C11)));
        assert_eq!(interface("a.cc", None), None);
        assert_eq!(
            interface("a.cc", declared),
            Some(InterfaceStandardSource::Target)
        );
        assert_eq!(
            interface("a.c", None),
            Some(InterfaceStandardSource::CompileStandard)
        );
    }

    #[test]
    fn package_level_interface_fields_are_inert_without_library_like_targets() {
        use crate::{Package, PackageName};
        // docs/language-standards.md: package-level interface fields
        // are "allowed, and inert, in packages without any"
        // library-like target - the summary must not attach them to
        // executables.
        let package = Package::new(
            PackageName::new("demo").unwrap(),
            semver::Version::parse("0.1.0").unwrap(),
            vec![target(
                TargetKind::Executable,
                &["main.cc"],
                LanguageStandardSettings::default(),
            )],
            Vec::new(),
        )
        .unwrap()
        .with_language(LanguageStandardSettings {
            interface_c_standard: Some(StandardDeclaration::Declared(requirement(CStandard::C17))),
            interface_cxx_standard: Some(StandardDeclaration::Declared(requirement(
                CxxStandard::Cxx20,
            ))),
            ..Default::default()
        });
        let summary = LanguageStandardsSummary::from_package(&package);
        let exe = &summary.targets["t"];
        assert!(
            exe.interface_c.is_none() && exe.interface_cxx.is_none(),
            "package-level interface fields must stay inert on executables"
        );
    }

    #[test]
    fn fingerprint_lines_are_values_only_and_deterministic() {
        let mut summary = LanguageStandardsSummary::default();
        // Nothing declared anywhere: nothing to fingerprint.
        assert!(summary.fingerprint_lines().is_empty());

        summary.c = Some(ResolvedStandard {
            standard: CStandard::C11,
            source: LanguageStandardSource::Package,
        });
        summary.cxx = Some(ResolvedStandard {
            standard: CxxStandard::Cxx17,
            source: LanguageStandardSource::Package,
        });
        let lines = summary.fingerprint_lines();
        assert_eq!(lines, vec!["c=c11".to_owned(), "cxx=c++17".to_owned()]);

        // Provenance must not appear in the lines.
        summary.cxx = Some(ResolvedStandard {
            standard: CxxStandard::Cxx17,
            source: LanguageStandardSource::Workspace,
        });
        assert_eq!(summary.fingerprint_lines(), lines);

        summary.targets.insert(
            "core".to_owned(),
            TargetStandardsSummary {
                c: summary.c,
                cxx: Some(ResolvedStandard {
                    standard: CxxStandard::Cxx20,
                    source: LanguageStandardSource::Target,
                }),
                interface_c: Some(InterfaceStandard {
                    requirement: InterfaceRequirement::None,
                    source: InterfaceStandardSource::Target,
                }),
                interface_cxx: Some(InterfaceStandard {
                    requirement: requirement(CxxStandard::Cxx17),
                    source: InterfaceStandardSource::Target,
                }),
                gnu_extensions: GnuExtensions::On,
                import_std: false,
            },
        );
        assert_eq!(
            summary.fingerprint_lines(),
            vec![
                "c=c11".to_owned(),
                "cxx=c++17".to_owned(),
                "target=core".to_owned(),
                "c=c11".to_owned(),
                "cxx=c++20".to_owned(),
                "interface-c=none".to_owned(),
                "interface-cxx=c++17".to_owned(),
                "gnu-extensions=true".to_owned(),
            ]
        );
    }

    #[test]
    fn import_std_only_changes_an_opted_in_targets_fingerprint() {
        let mut package = package_with(
            vec![target(
                TargetKind::Executable,
                &["main.cc"],
                LanguageStandardSettings::default(),
            )],
            LanguageStandardSettings {
                cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx23)),
                ..Default::default()
            },
        );
        let prior = LanguageStandardsSummary::from_package(&package);
        assert_eq!(
            prior.fingerprint_lines(),
            ["cxx=c++23", "target=t", "cxx=c++23"]
        );
        assert!(
            serde_json::to_value(&prior.targets["t"])
                .unwrap()
                .get("import_std")
                .is_none()
        );
        package.targets[0].language.import_std = true;
        let opted_in = LanguageStandardsSummary::from_package(&package);
        assert_eq!(
            opted_in.fingerprint_lines(),
            ["cxx=c++23", "target=t", "cxx=c++23", "import-std=true"]
        );
        assert_eq!(
            serde_json::to_value(&opted_in.targets["t"]).unwrap()["import_std"],
            true
        );
    }

    #[test]
    fn standard_declaration_serde_is_a_bare_value_and_rejects_markers() {
        let declared: StandardDeclaration<CxxStandard> =
            StandardDeclaration::Declared(CxxStandard::Cxx20);
        let inherited: StandardDeclaration<CxxStandard> =
            StandardDeclaration::Inherited(CxxStandard::Cxx20);
        assert_eq!(serde_json::to_string(&declared).unwrap(), "\"c++20\"");
        assert_eq!(serde_json::to_string(&inherited).unwrap(), "\"c++20\"");
        let marker: StandardDeclaration<CxxStandard> = StandardDeclaration::Workspace;
        assert!(serde_json::to_string(&marker).is_err());
        let parsed: StandardDeclaration<CxxStandard> = serde_json::from_str("\"c++20\"").unwrap();
        assert_eq!(parsed, StandardDeclaration::Declared(CxxStandard::Cxx20));

        // Interface declarations carry the `{ min, max }` shape (or
        // `none`) through the same bare-value contract.
        let declared_interface: StandardDeclaration<InterfaceRequirement<CxxStandard>> =
            StandardDeclaration::Declared(requirement(CxxStandard::Cxx20));
        let json = serde_json::to_string(&declared_interface).unwrap();
        assert_eq!(json, r#"{"min":"c++20"}"#);
        let parsed: StandardDeclaration<InterfaceRequirement<CxxStandard>> =
            serde_json::from_str(&json).unwrap();
        assert_eq!(
            parsed,
            StandardDeclaration::Declared(requirement(CxxStandard::Cxx20))
        );
        let parsed: StandardDeclaration<InterfaceRequirement<CxxStandard>> =
            serde_json::from_str("\"none\"").unwrap();
        assert_eq!(
            parsed,
            StandardDeclaration::Declared(InterfaceRequirement::None)
        );
    }

    #[test]
    fn inherited_standard_resolves_with_workspace_source() {
        let settings = LanguageStandardSettings {
            cxx_standard: Some(StandardDeclaration::Inherited(CxxStandard::Cxx20)),
            ..Default::default()
        };
        let resolved = resolve_language_standards(&settings);
        let cxx = resolved.cxx.unwrap();
        assert_eq!(cxx.standard, CxxStandard::Cxx20);
        assert_eq!(cxx.source, LanguageStandardSource::Workspace);
        assert_eq!(resolved.c, None);
    }

    #[test]
    fn inherited_interface_standard_resolves_with_workspace_source() {
        let settings = LanguageStandardSettings {
            cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
            interface_cxx_standard: Some(StandardDeclaration::Inherited(requirement(
                CxxStandard::Cxx17,
            ))),
            ..Default::default()
        };
        let resolved = resolve_language_standards(&settings);
        let lib = target(
            TargetKind::Library,
            &["a.cc"],
            LanguageStandardSettings::default(),
        );
        let interface = interface_cxx(&resolved, &settings, &lib).unwrap();
        assert_eq!(interface.requirement, requirement(CxxStandard::Cxx17));
        assert_eq!(interface.source, InterfaceStandardSource::Workspace);
    }

    #[test]
    fn inherited_values_behave_like_declarations_for_conflicts_and_relevance() {
        let flags = ResolvedProfileFlags {
            cxxflags: vec!["-std=c++20".to_owned()],
            ..Default::default()
        };
        let inherited = LanguageStandardSettings {
            cxx_standard: Some(StandardDeclaration::Inherited(CxxStandard::Cxx17)),
            ..Default::default()
        };
        assert_eq!(
            find_standard_flag_conflicts("p", &inherited, &[], &flags).len(),
            1
        );

        let header_only = target(
            TargetKind::HeaderOnly,
            &[],
            LanguageStandardSettings::default(),
        );
        let pkg = LanguageStandardSettings {
            interface_cxx_standard: Some(StandardDeclaration::Inherited(requirement(
                CxxStandard::Cxx20,
            ))),
            ..Default::default()
        };
        assert!(imposes_requirement(&header_only, &pkg, SourceLanguage::Cxx));
    }

    #[test]
    fn fingerprint_is_identical_for_declared_and_inherited_values() {
        use crate::{Package, PackageName};
        let make = |decl: StandardDeclaration<CxxStandard>| {
            let package = Package::new(
                PackageName::new("demo").unwrap(),
                semver::Version::parse("0.1.0").unwrap(),
                vec![target(
                    TargetKind::Executable,
                    &["main.cc"],
                    LanguageStandardSettings::default(),
                )],
                Vec::new(),
            )
            .unwrap()
            .with_language(LanguageStandardSettings {
                cxx_standard: Some(decl),
                ..Default::default()
            });
            LanguageStandardsSummary::from_package(&package).fingerprint_lines()
        };
        assert_eq!(
            make(StandardDeclaration::Declared(CxxStandard::Cxx20)),
            make(StandardDeclaration::Inherited(CxxStandard::Cxx20))
        );
    }

    #[test]
    fn workspace_marker_field_reports_the_first_marker() {
        assert_eq!(
            LanguageStandardSettings::default().workspace_marker_field(),
            None
        );
        let settings = LanguageStandardSettings {
            interface_c_standard: Some(StandardDeclaration::Workspace),
            ..Default::default()
        };
        assert_eq!(
            settings.workspace_marker_field(),
            Some("interface-c-standard")
        );
        let settings = LanguageStandardSettings {
            c_standard: Some(StandardDeclaration::Workspace),
            interface_c_standard: Some(StandardDeclaration::Workspace),
            ..Default::default()
        };
        assert_eq!(settings.workspace_marker_field(), Some("c-standard"));
    }
}
