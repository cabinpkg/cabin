//! Published-index standard-compatibility metadata: the `standards`
//! table of a package-index version entry (`docs/package-index.md`).
//!
//! `cabin publish` derives the **declared** per-target requirement
//! table from the manifest and stores it in each version's index
//! entry, so index consumers - preference mode and publish lints - can
//! read a candidate version's per-target interface requirements without
//! downloading its source archive.  The stored cells are the declared
//! per-target `ReqOf` of D9 (header-only inference applied); the
//! transitive composition `R_L` (D10) depends on which dependency
//! version a resolution picks, so consumers compose - the publisher
//! stores declarations, not effective requirements.
//!
//! Absence encodes `unconstrained` at every granularity (whole table,
//! target row, or language key), so every pre-`standards` index entry
//! is a valid instance of this schema unchanged.  The field is additive
//! and the index document stays `schema = 1`; loaders must accept it
//! because the index rejects unknown fields.

use std::collections::BTreeMap;
use std::marker::PhantomData;

use serde::de::{self, MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::language_standard::{
    CStandard, CxxStandard, GnuExtensions, StandardLevel, effective_gnu_extensions,
    resolve_language_standards,
};
use crate::model::Package;
use crate::standard_compatibility::{
    EffectiveRequirements, Requirement, dependency_attributes, req_of_c, req_of_cxx,
};

/// The `standards` table for one package version: the declared
/// per-target interface requirement table plus the per-target flags
/// index consumers need.  Keyed by library-like target name in a
/// `BTreeMap` for deterministic, sorted output.  An empty table is
/// the same as absence: everything unconstrained.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StandardsMetadata {
    /// Per-target rows, keyed by target name.  `cabin publish` writes
    /// one entry per library-like target of the version (`library` and
    /// `header-only` kinds); executables, tests, and examples never
    /// constrain consumers and are omitted.
    pub targets: BTreeMap<String, TargetStandards>,
}

impl StandardsMetadata {
    /// Whether the table carries no rows.  An empty table is omitted
    /// from the serialized index entry (absence = unconstrained).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }

    /// The version-wide effective requirement: per language, the join
    /// (D4) over every published target row's declared interface
    /// requirement.  An absent or all-unconstrained table joins to
    /// `unconstrained`.
    ///
    /// This is the candidate-version requirement that preference mode
    /// checks a consumer against when it lacks per-edge target
    /// scoping.  It can only over-constrain (a stricter `extras` target
    /// the consumer never links still counts), which is a
    /// preference-only lossiness: a spurious hold-back or an older
    /// selection.
    #[must_use]
    pub fn version_wide_join(&self) -> EffectiveRequirements {
        EffectiveRequirements {
            c: Requirement::join_all(
                &self
                    .targets
                    .values()
                    .map(|row| row.interface_c)
                    .collect::<Vec<_>>(),
            ),
            cxx: Requirement::join_all(
                &self
                    .targets
                    .values()
                    .map(|row| row.interface_cxx)
                    .collect::<Vec<_>>(),
            ),
        }
    }

    /// Derive the declared per-target table from a resolved package.
    ///
    /// Every library-like target gets a row - even one whose
    /// requirements are all unconstrained and whose flags are false
    /// (the target existing and imposing nothing is itself
    /// information).  Each cell is the target's declared `ReqOf`
    /// (D9) for that language, computed through the shared
    /// [`dependency_attributes`] mapping so the stored table matches
    /// what the resolver-graph pass evaluates.
    #[must_use]
    pub fn from_package(package: &Package) -> Self {
        let resolved = resolve_language_standards(&package.language);
        let targets = package
            .targets
            .iter()
            .filter(|target| target.kind.is_library_like())
            .map(|target| {
                let attributes = dependency_attributes(target, &resolved, &package.language);
                let row = TargetStandards {
                    header_only: target.kind.is_header_only(),
                    gnu_extensions: effective_gnu_extensions(&package.language, target),
                    interface_c: req_of_c(&attributes),
                    interface_cxx: req_of_cxx(&attributes),
                };
                (target.name.as_str().to_owned(), row)
            })
            .collect();
        Self { targets }
    }
}

/// One target's row: the declared interface requirement for each
/// language (D9's `ReqOf`, header-only inference applied) plus
/// the two per-target flags.  A row whose requirements are all
/// unconstrained and whose flags are false serializes as `{}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetStandards {
    /// D6 `kind`: whether the target is header-only.  Never
    /// enters the satisfaction predicate (D11 consumes only the
    /// requirement); carried so index consumers know it without an
    /// archive download.
    pub header_only: bool,
    /// The target's lowering-time GNU-dialect setting.  Never
    /// participates in compatibility; carried so toolchain-aware
    /// tooling can surface per-target buildability.
    pub gnu_extensions: GnuExtensions,
    /// Declared C interface requirement `ReqOf(t, C)` (D9).
    /// `Unconstrained` is serialized as an omitted language key.
    pub interface_c: Requirement<CStandard>,
    /// Declared C++ interface requirement `ReqOf(t, C++)` (D9).
    pub interface_cxx: Requirement<CxxStandard>,
}

impl Default for TargetStandards {
    fn default() -> Self {
        Self {
            header_only: false,
            gnu_extensions: GnuExtensions::Off,
            interface_c: Requirement::Unconstrained,
            interface_cxx: Requirement::Unconstrained,
        }
    }
}

// ---------------------------------------------------------------------------
// Wire format.  A dedicated shape (rather than reusing the manifest's
// `InterfaceRequirement` serde) because absence of a cell means
// unconstrained, and because the cell enforces the `min <= max`
// range invariant on read like every other wire format.
// ---------------------------------------------------------------------------

impl Serialize for StandardsMetadata {
    fn serialize<Ser: Serializer>(&self, serializer: Ser) -> Result<Ser::Ok, Ser::Error> {
        let raw = RawStandards {
            targets: self
                .targets
                .iter()
                .map(|(name, row)| (name.clone(), RawTarget::from(*row)))
                .collect(),
        };
        raw.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for StandardsMetadata {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawStandards::deserialize(deserializer)?;
        Ok(Self {
            targets: raw
                .targets
                .into_iter()
                .map(|(name, row)| (name, TargetStandards::from(row)))
                .collect(),
        })
    }
}

#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawStandards {
    #[serde(default)]
    targets: BTreeMap<String, RawTarget>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawTarget {
    #[serde(
        rename = "header-only",
        default,
        skip_serializing_if = "std::ops::Not::not"
    )]
    header_only: bool,
    #[serde(
        rename = "gnu-extensions",
        default,
        skip_serializing_if = "GnuExtensions::is_off"
    )]
    gnu_extensions: GnuExtensions,
    #[serde(default, skip_serializing_if = "RawInterface::is_empty")]
    interface: RawInterface,
}

/// The `interface` sub-table: a language key (`"c"`, `"c++"`, in that
/// fixed order) maps to a cell.  A missing key is unconstrained.
#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawInterface {
    #[serde(rename = "c", default, skip_serializing_if = "Option::is_none")]
    c: Option<Cell<CStandard>>,
    #[serde(rename = "c++", default, skip_serializing_if = "Option::is_none")]
    cxx: Option<Cell<CxxStandard>>,
}

impl RawInterface {
    fn is_empty(&self) -> bool {
        self.c.is_none() && self.cxx.is_none()
    }
}

impl From<TargetStandards> for RawTarget {
    fn from(row: TargetStandards) -> Self {
        Self {
            header_only: row.header_only,
            gnu_extensions: row.gnu_extensions,
            interface: RawInterface {
                c: cell_of(row.interface_c),
                cxx: cell_of(row.interface_cxx),
            },
        }
    }
}

impl From<RawTarget> for TargetStandards {
    fn from(raw: RawTarget) -> Self {
        Self {
            header_only: raw.header_only,
            gnu_extensions: raw.gnu_extensions,
            interface_c: requirement_of(raw.interface.c),
            interface_cxx: requirement_of(raw.interface.cxx),
        }
    }
}

/// One serialized `(target, language)` cell: the literal string
/// `"none"` for `Requirement::Forbidden`, or a
/// `{ "min": "<level>" }` / `{ "min": "<level>", "max": "<level>" }`
/// table for the two range shapes.  `Requirement::Unconstrained` is
/// never a cell - the language key is omitted instead - so this type
/// only encodes the constrained shapes, which are deliberately
/// distinct wire forms (never the same requirement).
#[derive(Debug, Clone, Copy)]
enum Cell<S> {
    Forbidden,
    Range { min: S, max: Option<S> },
}

fn cell_of<S: Copy + Ord>(requirement: Requirement<S>) -> Option<Cell<S>> {
    match requirement {
        Requirement::Unconstrained => None,
        Requirement::Min(min) => Some(Cell::Range { min, max: None }),
        Requirement::Bounded(range) => Some(Cell::Range {
            min: range.min(),
            max: Some(range.max()),
        }),
        Requirement::Forbidden => Some(Cell::Forbidden),
    }
}

fn requirement_of<S: Copy + Ord>(cell: Option<Cell<S>>) -> Requirement<S> {
    match cell {
        None => Requirement::Unconstrained,
        Some(Cell::Range { min, max: None }) => Requirement::Min(min),
        Some(Cell::Range {
            min,
            max: Some(max),
        }) => Requirement::bounded(min, max)
            .expect("index cells validate `min <= max` when deserialized"),
        Some(Cell::Forbidden) => Requirement::Forbidden,
    }
}

impl<S: Serialize> Serialize for Cell<S> {
    fn serialize<Ser: Serializer>(&self, serializer: Ser) -> Result<Ser::Ok, Ser::Error> {
        match self {
            Cell::Forbidden => serializer.serialize_str("none"),
            // The table carries exactly the declared bounds: `max`
            // appears only when the requirement is bounded.
            Cell::Range { min, max } => {
                let mut map = serializer.serialize_map(Some(1 + usize::from(max.is_some())))?;
                map.serialize_entry("min", min)?;
                if let Some(max) = max {
                    map.serialize_entry("max", max)?;
                }
                map.end()
            }
        }
    }
}

impl<'de, S: Deserialize<'de> + StandardLevel> Deserialize<'de> for Cell<S> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct CellVisitor<S>(PhantomData<S>);

        impl<'de, S: Deserialize<'de> + StandardLevel> Visitor<'de> for CellVisitor<S> {
            type Value = Cell<S>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(
                    r#"`"none"` or a `{ "min": "<level>", "max": "<level>" }` requirement table"#,
                )
            }

            // A bare level string (`"c++17"`) is not a valid cell:
            // writers must use the object form for ranges.
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                if value == "none" {
                    Ok(Cell::Forbidden)
                } else {
                    Err(E::invalid_value(
                        de::Unexpected::Str(value),
                        &r#"the string "none" or a `{ "min": "<level>" }` table (a bare standard string is not a valid requirement cell)"#,
                    ))
                }
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut min: Option<S> = None;
                let mut max: Option<S> = None;
                // Tracked separately from the parsed value: an
                // explicit `"max": null` reads as unbounded but must
                // still trip the duplicate check.
                let mut saw_max = false;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "min" => {
                            if min.is_some() {
                                return Err(de::Error::duplicate_field("min"));
                            }
                            min = Some(map.next_value()?);
                        }
                        "max" => {
                            if saw_max {
                                return Err(de::Error::duplicate_field("max"));
                            }
                            saw_max = true;
                            max = map.next_value()?;
                        }
                        other => {
                            return Err(de::Error::unknown_field(other, &["min", "max"]));
                        }
                    }
                }
                let Some(min) = min else {
                    return Err(de::Error::missing_field("min"));
                };
                // The same `min <= max` invariant every wire format
                // enforces (`StandardRequirement::bounded`).
                let validated = crate::language_standard::StandardRequirement::bounded(min, max)
                    .map_err(de::Error::custom)?;
                Ok(Cell::Range {
                    min: validated.min(),
                    max: validated.max(),
                })
            }
        }

        deserializer.deserialize_any(CellVisitor(PhantomData))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::language_standard::{InterfaceRequirement, StandardLevel, StandardRequirement};
    use crate::model::{Package, PackageName, Target, TargetKind, TargetName};
    use crate::{GnuExtensions, LanguageStandardSettings, StandardDeclaration};
    use camino::Utf8PathBuf;

    fn interface_min<S>(min: S) -> InterfaceRequirement<S> {
        InterfaceRequirement::Requirement(StandardRequirement::at_least(min))
    }

    fn interface_range<S: StandardLevel>(min: S, max: S) -> InterfaceRequirement<S> {
        InterfaceRequirement::Requirement(StandardRequirement::bounded(min, Some(max)).unwrap())
    }

    fn target(
        name: &str,
        kind: TargetKind,
        sources: &[&str],
        language: LanguageStandardSettings,
    ) -> Target {
        Target {
            name: TargetName::new(name).unwrap(),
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

    fn package(targets: Vec<Target>, language: LanguageStandardSettings) -> Package {
        let mut package = Package::new(
            PackageName::new("demo").unwrap(),
            semver_ver(),
            targets,
            Vec::new(),
        )
        .unwrap();
        package.language = language;
        package
    }

    fn semver_ver() -> semver::Version {
        semver::Version::parse("1.0.0").unwrap()
    }

    fn to_json(metadata: &StandardsMetadata) -> serde_json::Value {
        serde_json::to_value(metadata).unwrap()
    }

    /// A compiled C++ library declaring `interface-cxx-standard =
    /// "c++17"` gets `c++` = min c++17 (D9 row 2) and `c` = `"none"`
    /// (D9 row 6, the strict C++-to-C default written explicitly);
    /// executables are omitted, and an undeclared library is `{}`.
    #[test]
    fn from_package_derives_declared_table() {
        let lib = target(
            "fmt",
            TargetKind::Library,
            &["src/fmt.cc"],
            LanguageStandardSettings {
                cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
                interface_cxx_standard: Some(StandardDeclaration::Declared(interface_min(
                    CxxStandard::Cxx17,
                ))),
                ..Default::default()
            },
        );
        let bin = target(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            LanguageStandardSettings {
                cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
                ..Default::default()
            },
        );
        let metadata = StandardsMetadata::from_package(&package(
            vec![lib, bin],
            LanguageStandardSettings::default(),
        ));

        // Only the library-like target appears.
        assert_eq!(metadata.targets.keys().collect::<Vec<_>>(), ["fmt"]);
        let row = &metadata.targets["fmt"];
        assert_eq!(row.interface_cxx, Requirement::Min(CxxStandard::Cxx17));
        // Row 6: no C implementation, no C interface -> forbidden.
        assert_eq!(row.interface_c, Requirement::Forbidden);
        assert!(!row.header_only);
        assert_eq!(row.gnu_extensions, GnuExtensions::Off);

        assert_eq!(
            to_json(&metadata),
            serde_json::json!({
                "targets": {
                    "fmt": { "interface": { "c": "none", "c++": { "min": "c++17" } } }
                }
            })
        );
    }

    /// Header-only inference (D9 row 3): a header-only C++ library
    /// with no interface declaration infers `c++` = min from its
    /// implementation standard, and records the `header-only` flag.
    #[test]
    fn header_only_target_infers_and_flags() {
        let header_only = target(
            "hdr",
            TargetKind::HeaderOnly,
            &[],
            LanguageStandardSettings {
                cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
                ..Default::default()
            },
        );
        let metadata = StandardsMetadata::from_package(&package(
            vec![header_only],
            LanguageStandardSettings::default(),
        ));
        let row = &metadata.targets["hdr"];
        assert!(row.header_only);
        assert_eq!(row.interface_cxx, Requirement::Min(CxxStandard::Cxx20));
        assert_eq!(
            to_json(&metadata),
            serde_json::json!({
                "targets": {
                    "hdr": {
                        "header-only": true,
                        "interface": { "c": "none", "c++": { "min": "c++20" } }
                    }
                }
            })
        );
    }

    /// A C library declaring `interface-c-standard` gets `c` = min
    /// (D9 row 2), `c++` = unconstrained (D9 row 5, the permissive
    /// C-to-C++ default, omitted), and its `gnu-extensions` flag is
    /// carried.
    #[test]
    fn c_library_with_gnu_extensions() {
        let lib = target(
            "clib",
            TargetKind::Library,
            &["src/clib.c"],
            LanguageStandardSettings {
                c_standard: Some(StandardDeclaration::Declared(CStandard::C11)),
                interface_c_standard: Some(StandardDeclaration::Declared(interface_min(
                    CStandard::C11,
                ))),
                gnu_extensions: Some(GnuExtensions::On),
                ..Default::default()
            },
        );
        let metadata = StandardsMetadata::from_package(&package(
            vec![lib],
            LanguageStandardSettings::default(),
        ));
        let row = &metadata.targets["clib"];
        assert_eq!(row.interface_c, Requirement::Min(CStandard::C11));
        // Permissive C-to-C++ default: unconstrained, so no `c++` key.
        assert_eq!(row.interface_cxx, Requirement::Unconstrained);
        assert_eq!(row.gnu_extensions, GnuExtensions::On);
        assert_eq!(
            to_json(&metadata),
            serde_json::json!({
                "targets": {
                    "clib": {
                        "gnu-extensions": true,
                        "interface": { "c": { "min": "c11" } }
                    }
                }
            })
        );
    }

    /// Each `gnu-extensions` value round-trips; `false` and `true`
    /// keep their pre-`"if-available"` bytes, and a reader rejects any
    /// other string instead of reading it as `false`.
    #[test]
    fn gnu_extensions_cells_round_trip() {
        for (value, json) in [
            (GnuExtensions::Off, r#"{"targets":{"lib":{}}}"#),
            (
                GnuExtensions::On,
                r#"{"targets":{"lib":{"gnu-extensions":true}}}"#,
            ),
            (
                GnuExtensions::IfAvailable,
                r#"{"targets":{"lib":{"gnu-extensions":"if-available"}}}"#,
            ),
        ] {
            let mut metadata = StandardsMetadata::default();
            metadata.targets.insert(
                "lib".to_owned(),
                TargetStandards {
                    gnu_extensions: value,
                    ..Default::default()
                },
            );
            assert_eq!(serde_json::to_string(&metadata).unwrap(), json);
            let parsed: StandardsMetadata = serde_json::from_str(json).unwrap();
            assert_eq!(parsed, metadata);
        }
        assert!(
            serde_json::from_str::<StandardsMetadata>(
                r#"{"targets":{"lib":{"gnu-extensions":"always"}}}"#
            )
            .is_err()
        );
    }

    #[test]
    fn unconstrained_row_serializes_as_empty_object() {
        let mut metadata = StandardsMetadata::default();
        metadata
            .targets
            .insert("lib".to_owned(), TargetStandards::default());
        assert_eq!(
            to_json(&metadata),
            serde_json::json!({ "targets": { "lib": {} } })
        );
        // And it round-trips back to an all-unconstrained row.
        let parsed: StandardsMetadata = serde_json::from_value(to_json(&metadata)).unwrap();
        assert_eq!(parsed, metadata);
    }

    /// `version_wide_join` folds every row's declared requirement per
    /// language (D4): the strictest `c++` minimum and the `"none"`
    /// forbidden C cell both surface; an all-unconstrained table joins
    /// to unconstrained.
    #[test]
    fn version_wide_join_takes_the_strictest_per_language() {
        assert_eq!(
            StandardsMetadata::default().version_wide_join(),
            EffectiveRequirements {
                c: Requirement::Unconstrained,
                cxx: Requirement::Unconstrained,
            }
        );
        let mut metadata = StandardsMetadata::default();
        metadata.targets.insert(
            "core".to_owned(),
            TargetStandards {
                interface_c: Requirement::Forbidden,
                interface_cxx: Requirement::Min(CxxStandard::Cxx17),
                ..Default::default()
            },
        );
        metadata.targets.insert(
            "extras".to_owned(),
            TargetStandards {
                interface_cxx: Requirement::Min(CxxStandard::Cxx20),
                ..Default::default()
            },
        );
        assert_eq!(
            metadata.version_wide_join(),
            EffectiveRequirements {
                c: Requirement::Forbidden,
                cxx: Requirement::Min(CxxStandard::Cxx20),
            }
        );
    }

    /// Absence of the whole table is the empty table.
    #[test]
    fn empty_table_round_trips() {
        let metadata = StandardsMetadata::default();
        assert!(metadata.is_empty());
        assert_eq!(to_json(&metadata), serde_json::json!({ "targets": {} }));
        let parsed: StandardsMetadata =
            serde_json::from_value(serde_json::json!({ "targets": {} })).unwrap();
        assert_eq!(parsed, metadata);
        // A `standards` object may omit `targets` entirely.
        let parsed: StandardsMetadata = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(parsed, metadata);
    }

    /// The `{min}` (minimum) and `"none"` (forbidden) cells round-trip
    /// through JSON.
    #[test]
    fn cells_round_trip() {
        let mut metadata = StandardsMetadata::default();
        metadata.targets.insert(
            "lib".to_owned(),
            TargetStandards {
                header_only: false,
                gnu_extensions: GnuExtensions::Off,
                interface_c: Requirement::Forbidden,
                interface_cxx: Requirement::Min(CxxStandard::Cxx20),
            },
        );
        let json = to_json(&metadata);
        assert_eq!(
            json,
            serde_json::json!({
                "targets": {
                    "lib": { "interface": { "c": "none", "c++": { "min": "c++20" } } }
                }
            })
        );
        let parsed: StandardsMetadata = serde_json::from_value(json).unwrap();
        assert_eq!(parsed, metadata);
    }

    /// A populated `max` round-trips as a bounded requirement; an
    /// explicit `max: null` reads as unbounded; an empty range is
    /// rejected on read.
    #[test]
    fn populated_max_round_trips_and_empty_ranges_are_rejected() {
        let parsed: StandardsMetadata = serde_json::from_value(serde_json::json!({
            "targets": { "lib": { "interface": { "c++": { "min": "c++17", "max": "c++20" } } } }
        }))
        .unwrap();
        assert_eq!(
            parsed.targets["lib"].interface_cxx,
            Requirement::bounded(CxxStandard::Cxx17, CxxStandard::Cxx20).unwrap()
        );
        assert_eq!(
            to_json(&parsed),
            serde_json::json!({
                "targets": {
                    "lib": { "interface": { "c++": { "min": "c++17", "max": "c++20" } } }
                }
            })
        );

        let parsed: StandardsMetadata = serde_json::from_value(serde_json::json!({
            "targets": { "lib": { "interface": { "c++": { "min": "c++17", "max": null } } } }
        }))
        .unwrap();
        assert_eq!(
            parsed.targets["lib"].interface_cxx,
            Requirement::Min(CxxStandard::Cxx17)
        );

        let err = serde_json::from_value::<StandardsMetadata>(serde_json::json!({
            "targets": { "lib": { "interface": { "c++": { "min": "c++20", "max": "c++11" } } } }
        }))
        .unwrap_err();
        assert!(
            err.to_string().contains("empty C++ interface requirement"),
            "unexpected error: {err}"
        );
    }

    /// A bounded declaration in the manifest lands in the derived
    /// table as a bounded cell, and the version-wide join intersects
    /// ranges across rows (an empty intersection is forbidden).
    #[test]
    fn bounded_declarations_derive_and_join_by_intersection() {
        let lib = target(
            "capped",
            TargetKind::Library,
            &["src/capped.cc"],
            LanguageStandardSettings {
                cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx14)),
                interface_cxx_standard: Some(StandardDeclaration::Declared(interface_range(
                    CxxStandard::Cxx11,
                    CxxStandard::Cxx17,
                ))),
                ..Default::default()
            },
        );
        let metadata = StandardsMetadata::from_package(&package(
            vec![lib],
            LanguageStandardSettings::default(),
        ));
        assert_eq!(
            metadata.targets["capped"].interface_cxx,
            Requirement::bounded(CxxStandard::Cxx11, CxxStandard::Cxx17).unwrap()
        );

        let mut disjoint = metadata.clone();
        disjoint.targets.insert(
            "modern".to_owned(),
            TargetStandards {
                interface_cxx: Requirement::Min(CxxStandard::Cxx20),
                ..Default::default()
            },
        );
        // c++11..c++17 ∩ [c++20, ∞) is empty: the version-wide join
        // is forbidden for C++.
        assert_eq!(disjoint.version_wide_join().cxx, Requirement::Forbidden);

        let mut narrowed = metadata;
        narrowed.targets.insert(
            "floor".to_owned(),
            TargetStandards {
                interface_cxx: Requirement::Min(CxxStandard::Cxx14),
                ..Default::default()
            },
        );
        assert_eq!(
            narrowed.version_wide_join().cxx,
            Requirement::bounded(CxxStandard::Cxx14, CxxStandard::Cxx17).unwrap()
        );
    }

    /// A bare standard string is not a valid cell (writers must use
    /// the object form for minima).
    #[test]
    fn bare_standard_string_is_rejected() {
        let err = serde_json::from_value::<StandardsMetadata>(serde_json::json!({
            "targets": { "lib": { "interface": { "c++": "c++17" } } }
        }))
        .unwrap_err();
        assert!(
            err.to_string().contains("bare standard string")
                || err.to_string().contains("invalid value"),
            "unexpected error: {err}"
        );
    }

    /// Unknown fields anywhere in the table are rejected.
    #[test]
    fn unknown_fields_are_rejected() {
        assert!(
            serde_json::from_value::<StandardsMetadata>(serde_json::json!({
                "targets": { "lib": { "surprise": true } }
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<StandardsMetadata>(serde_json::json!({
                "targets": { "lib": { "interface": { "rust": { "min": "c++17" } } } }
            }))
            .is_err()
        );
    }
}
