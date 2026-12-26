//! Private serde structures that mirror `cabin.toml` shape.
//!
//! These types stay inside `cabin-manifest`.  The `parse` module turns them
//! into validated `cabin_core` values, so no other crate sees raw manifest
//! layout.

use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;

use camino::Utf8PathBuf;

use serde::Deserialize;
use serde::de::value::{MapAccessDeserializer, SeqAccessDeserializer};
use serde::de::{Deserializer, IntoDeserializer, MapAccess, SeqAccess, Visitor};
use toml::Spanned;
use vstd::prelude::verus_verify;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawManifest {
    #[serde(default)]
    pub(crate) package: Option<RawPackage>,
    /// `[target.<NAME>]` buildable targets and `[target.'cfg(...)']`
    /// conditional tables share this key space.  Kept as a
    /// `toml::Table` so the parser can choose the schema per key
    /// (`RawTarget` or the conditional-table schema) and reject
    /// dependency sub-tables under a buildable target name with a
    /// dedicated error.
    #[serde(default)]
    pub(crate) target: toml::Table,
    #[serde(default)]
    pub(crate) dependencies: BTreeMap<String, RawDependency>,
    /// `[dev-dependencies]` - Cabin package dependencies for
    /// `test` / `example` targets.  Declaration-only for
    /// ordinary commands; `cabin test` activates them for the
    /// selected primary packages.
    #[serde(default, rename = "dev-dependencies")]
    pub(crate) dev_dependencies: BTreeMap<String, RawDependency>,
    /// `[build-dependencies]` - Cabin packages built for the build
    /// machine (the build context) instead of linked into this one.
    #[serde(default, rename = "build-dependencies")]
    pub(crate) build_dependencies: BTreeMap<String, RawDependency>,
    #[serde(default)]
    pub(crate) workspace: Option<RawWorkspace>,
    /// `[features]`.  The `default` key, when present, is the
    /// list of features enabled when the user does not pass
    /// `--no-default-features`.  Other keys declare individual features
    /// and their implication arrows.
    #[serde(default)]
    pub(crate) features: BTreeMap<String, Vec<String>>,
    /// `[profile]` carries the unconditional per-package build
    /// flags (defines, include dirs, language-specific flag
    /// lists); each `[profile.<name>]` adds per-profile
    /// knobs (`opt-level`, `debug`, …) plus flag lists appended
    /// after the base and inherited layers.  The parser converts each
    /// `[profile.<name>]` to a `cabin_core::ProfileDefinition`.
    /// Only the workspace root manifest may declare
    /// `[profile.<name>]` tables; the workspace loader rejects them on
    /// member and path-dependency manifests so a single workspace key
    /// cannot mean different things in different members.
    #[serde(default)]
    pub(crate) profile: Option<RawProfileTable>,
    /// `[build]` - workspace-root compiler execution settings.
    #[serde(default)]
    pub(crate) build: Option<RawBuild>,
    /// `[toolchain]` - explicit C/C++ tool selection.  Honored
    /// only on the workspace root manifest; rejected on member
    /// manifests so a single build invocation cannot silently use
    /// different compilers in different packages.
    #[serde(default)]
    pub(crate) toolchain: Option<RawToolchain>,
    /// `[patch]` - local patch / override declarations.
    /// Workspace-root only - the workspace loader rejects
    /// patches on member manifests.  Patches are local
    /// development policy and never enter published metadata.
    #[serde(default)]
    pub(crate) patch: BTreeMap<String, RawPatch>,
    /// `[system-provided]`, which Cabin no longer reads.  Named so
    /// that a manifest still carrying it is refused with the error
    /// that says what replaced it, whatever the table holds.
    #[serde(default, rename = "system-provided")]
    pub(crate) system_provided: Option<serde::de::IgnoredAny>,
    /// `[standard-header-shadowing]` - read only from the workspace
    /// root manifest and ignored elsewhere, so only the consumer may
    /// let a registry package replace standard headers, never the
    /// package's own metadata.
    #[serde(default, rename = "standard-header-shadowing")]
    pub(crate) standard_header_shadowing: Option<RawStandardHeaderShadowing>,
}

/// `[standard-header-shadowing]` table.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawStandardHeaderShadowing {
    #[serde(default)]
    pub(crate) allow: Vec<cabin_core::PackageName>,
}

/// `[toolchain]` table.  Adding new fields here requires a matching
/// extension in `cabin_core::toolchain`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[verus_verify(external_derive(Deserialize))]
pub(crate) struct RawToolchain {
    #[serde(default)]
    pub(crate) cc: Option<String>,
    #[serde(default)]
    pub(crate) cxx: Option<String>,
    #[serde(default)]
    pub(crate) ar: Option<String>,
}

/// `[build]` table.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawBuild {
    /// Executable name or path used to prefix C and C++ compile commands.
    #[serde(default, rename = "compiler-wrapper")]
    pub(crate) compiler_wrapper: Option<String>,
}

/// `[profile]` parent table.  Holds the unconditional per-package
/// build-flag fields directly plus a flatten-captured map of named
/// variants (one per `[profile.<name>]` sub-table).
///
/// `#[serde(deny_unknown_fields)]` is not set here:
/// the flattened variants map captures any extra keys serde would
/// otherwise reject.  Unknown *fixed* fields surface as a type
/// mismatch when the captured value cannot be deserialised as a
/// `RawProfile`.
#[derive(Debug, Deserialize)]
pub(crate) struct RawProfileTable {
    #[serde(default)]
    pub(crate) defines: Vec<String>,
    #[serde(default, rename = "include-dirs")]
    pub(crate) include_dirs: Vec<Utf8PathBuf>,
    #[serde(default)]
    pub(crate) cflags: Vec<String>,
    #[serde(default)]
    pub(crate) cxxflags: Vec<String>,
    #[serde(default)]
    pub(crate) ldflags: Vec<String>,
    #[serde(default, rename = "link-libs")]
    pub(crate) link_libs: Vec<String>,
    #[serde(default)]
    pub(crate) frameworks: Vec<String>,
    #[serde(default, rename = "weak-frameworks")]
    pub(crate) weak_frameworks: Vec<String>,
    /// Named profile variants (`[profile.dev]`, `[profile.release]`,
    /// any custom name).  Captured as a map so the parser can
    /// validate inheritance chains and merge against the base
    /// flags above.
    #[serde(flatten)]
    pub(crate) variants: BTreeMap<String, RawProfile>,
}

/// Conditional general or named `[target.'cfg(...)'.profile...]`
/// flag-bag.  Same shape as the per-package base flags on `[profile]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
#[verus_verify(external_derive(Deserialize))]
pub(crate) struct RawProfileFlags {
    #[serde(default)]
    pub(crate) defines: Vec<String>,
    #[serde(default, rename = "include-dirs")]
    pub(crate) include_dirs: Vec<Utf8PathBuf>,
    #[serde(default)]
    pub(crate) cflags: Vec<String>,
    #[serde(default)]
    pub(crate) cxxflags: Vec<String>,
    #[serde(default)]
    pub(crate) ldflags: Vec<String>,
    #[serde(default, rename = "link-libs")]
    pub(crate) link_libs: Vec<String>,
    #[serde(default)]
    pub(crate) frameworks: Vec<String>,
    #[serde(default, rename = "weak-frameworks")]
    pub(crate) weak_frameworks: Vec<String>,
}

/// One row in the `[patch]` table.  The only supported source
/// kind is `path = "..."`; every other key is rejected by
/// `deny_unknown_fields` as an unknown field.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawPatch {
    #[serde(default)]
    pub(crate) path: Option<String>,
}

/// One `[profile.<name>]` table.
///
/// `opt-level` accepts either an integer (`0`-`3`) or a string
/// (`"s"` / `"z"`); `cabin_core::OptLevel`'s deserialiser handles
/// both shapes.
///
/// Flag fields (`cflags`, `cxxflags`, `ldflags`, `defines`,
/// `include-dirs`, `link-libs`, `frameworks`, `weak-frameworks`) are
/// `Option<Vec<...>>` so the parser can tell whether the table declares any of them;
/// with none, `ProfileDefinition::build` is `None`.  Declared lists
/// are appended after the inherited layers by
/// `cabin_core::resolve_build_flags`; an empty list adds nothing and
/// does not clear inherited values.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[verus_verify(external_derive(Deserialize))]
pub(crate) struct RawProfile {
    #[serde(default)]
    pub(crate) inherits: Option<String>,
    #[serde(default)]
    pub(crate) debug: Option<bool>,
    #[serde(default, rename = "opt-level")]
    pub(crate) opt_level: Option<cabin_core::OptLevel>,
    #[serde(default)]
    pub(crate) assertions: Option<bool>,
    #[serde(default)]
    pub(crate) defines: Option<Vec<String>>,
    #[serde(default, rename = "include-dirs")]
    pub(crate) include_dirs: Option<Vec<Utf8PathBuf>>,
    #[serde(default)]
    pub(crate) cflags: Option<Vec<String>>,
    #[serde(default)]
    pub(crate) cxxflags: Option<Vec<String>>,
    #[serde(default)]
    pub(crate) ldflags: Option<Vec<String>>,
    #[serde(default, rename = "link-libs")]
    pub(crate) link_libs: Option<Vec<String>>,
    #[serde(default)]
    pub(crate) frameworks: Option<Vec<String>>,
    #[serde(default, rename = "weak-frameworks")]
    pub(crate) weak_frameworks: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawPackage {
    pub(crate) name: String,
    pub(crate) version: RawInheritable,
    /// `[package]`-level language standard defaults, validated by the
    /// parser.  Each field accepts a literal standard string or the
    /// `{ workspace = true }` marker that opts into the matching
    /// `[workspace]` default.  The interface fields are defaults for
    /// library-like targets only and also accept `"none"` and a
    /// `{ min, max }` table.
    #[serde(default, rename = "c-standard")]
    pub(crate) c_standard: Option<RawStandardField>,
    #[serde(default, rename = "cxx-standard")]
    pub(crate) cxx_standard: Option<RawStandardField>,
    #[serde(default, rename = "interface-c-standard")]
    pub(crate) interface_c_standard: Option<RawStandardField>,
    #[serde(default, rename = "interface-cxx-standard")]
    pub(crate) interface_cxx_standard: Option<RawStandardField>,
    /// `[package]`-level default for the per-target `gnu-extensions`
    /// setting: `true`, `false`, or `"if-available"` - no
    /// `{ workspace = true }` marker form.
    #[serde(default, rename = "gnu-extensions")]
    pub(crate) gnu_extensions: Option<cabin_core::GnuExtensions>,
    /// `[package.upstream]` - optional machine-verifiable upstream
    /// provenance.  Validated into a typed
    /// `cabin_core::UpstreamProvenance` by the parser.
    #[serde(default, deserialize_with = "upstream_table")]
    pub(crate) upstream: Option<RawUpstream>,
    /// SPDX license expression, validated into a
    /// `cabin_core::LicenseExpression` by the parser.
    #[serde(default)]
    pub(crate) license: Option<RawInheritable>,
    /// Archive allowlist; each entry is checked with
    /// `cabin_core::upstream::is_safe_archive_path` by the parser.
    #[serde(default)]
    pub(crate) include: Vec<String>,
    #[serde(default)]
    pub(crate) description: Option<RawInheritable>,
    #[serde(default)]
    pub(crate) repository: Option<RawInheritable>,
    #[serde(default)]
    pub(crate) homepage: Option<RawInheritable>,
    #[serde(default)]
    pub(crate) documentation: Option<RawInheritable>,
    #[serde(default)]
    pub(crate) readme: Option<String>,
    #[serde(default, rename = "license-file")]
    pub(crate) license_file: Option<String>,
    #[serde(default)]
    pub(crate) keywords: Option<RawInheritable<Vec<String>>>,
}

/// `[package.upstream]` table.  Field values are validated by
/// `cabin_core::UpstreamProvenance::new`; unknown fields are
/// rejected here.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawUpstream {
    pub(crate) url: String,
    pub(crate) checksum: String,
    pub(crate) format: String,
    #[serde(default, rename = "strip-prefix")]
    pub(crate) strip_prefix: Option<String>,
    /// Declared unified-diff patch files, applied after the copy
    /// steps.
    #[serde(default)]
    pub(crate) patches: Vec<String>,
    /// Files the tree gains with zero bytes after the copy steps.
    #[serde(default, rename = "empty-files")]
    pub(crate) empty_files: Vec<String>,
    /// `[[package.upstream.copy]]` file placements.
    #[serde(default, deserialize_with = "copy_tables")]
    pub(crate) copy: Vec<RawUpstreamCopy>,
}

/// One `[[package.upstream.copy]]` step.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawUpstreamCopy {
    pub(crate) from: String,
    pub(crate) to: String,
    #[serde(default)]
    pub(crate) fill: Option<std::collections::BTreeMap<String, cabin_core::upstream::FillValue>>,
}

/// A value read from a table only.  A derived struct reader would also
/// take an array positionally, and a Cabin with other fields reads that
/// array differently (an older one ignores a `fill` or `copy` element
/// that this one reads), so the two would silently build other trees.
struct Table<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Table<T> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct TableVisitor<T>(std::marker::PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for TableVisitor<T> {
            type Value = T;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a table")
            }

            fn visit_map<M>(self, map: M) -> Result<Self::Value, M::Error>
            where
                M: MapAccess<'de>,
            {
                T::deserialize(MapAccessDeserializer::new(map))
            }
        }

        deserializer
            .deserialize_map(TableVisitor(std::marker::PhantomData))
            .map(Table)
    }
}

fn upstream_table<'de, D>(deserializer: D) -> Result<Option<RawUpstream>, D::Error>
where
    D: Deserializer<'de>,
{
    Table::deserialize(deserializer).map(|table| Some(table.0))
}

fn copy_tables<'de, D>(deserializer: D) -> Result<Vec<RawUpstreamCopy>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Vec::<Table<_>>::deserialize(deserializer)?
        .into_iter()
        .map(|table| table.0)
        .collect())
}

// Independent switches, each a field of the manifest.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawTarget {
    #[serde(rename = "type")]
    pub(crate) kind: String,
    #[serde(default)]
    pub(crate) sources: Vec<Utf8PathBuf>,
    #[serde(default, rename = "include-dirs")]
    pub(crate) include_dirs: Vec<Utf8PathBuf>,
    #[serde(default)]
    pub(crate) defines: Vec<String>,
    #[serde(default, rename = "interface-defines")]
    pub(crate) interface_defines: Vec<String>,
    /// Entries accept the string shorthand (a private edge) or the
    /// `{ name = "...", public = <bool> }` table form;
    /// `cabin_core::TargetDep`'s deserialiser handles both shapes.
    #[serde(default)]
    pub(crate) deps: Vec<cabin_core::TargetDep>,
    /// Package features that must be enabled for this target to be
    /// built or used.  Validated against the package's `[features]`
    /// table by `cabin_core::Package::with_config`.
    #[serde(default, rename = "required-features")]
    pub(crate) required_features: Vec<String>,
    /// Per-target language standard overrides.  Interface fields are
    /// rejected on executable-like kinds by the parser.
    #[serde(default, rename = "c-standard")]
    pub(crate) c_standard: Option<RawStandardField>,
    #[serde(default, rename = "cxx-standard")]
    pub(crate) cxx_standard: Option<RawStandardField>,
    #[serde(default, rename = "interface-c-standard")]
    pub(crate) interface_c_standard: Option<RawStandardField>,
    #[serde(default, rename = "interface-cxx-standard")]
    pub(crate) interface_cxx_standard: Option<RawStandardField>,
    /// Per-target `gnu-extensions` override (target ▶ package ▶
    /// `false`).
    #[serde(default, rename = "gnu-extensions")]
    pub(crate) gnu_extensions: Option<cabin_core::GnuExtensions>,
    /// Native-library identity claim; validated (grammar, kind,
    /// per-package uniqueness) by `cabin_core::Package`.
    #[serde(default)]
    pub(crate) links: Option<String>,
    /// Source path -> instruction sets that source's compile enables;
    /// `cabin_core::Package` checks each key names one of the target's
    /// declared C or C++ sources.
    #[serde(default, rename = "instruction-sets")]
    pub(crate) instruction_sets:
        std::collections::BTreeMap<Utf8PathBuf, Vec<cabin_core::InstructionSet>>,
    #[serde(default, rename = "fp-contract")]
    pub(crate) fp_contract: Option<cabin_core::FpContract>,
    #[serde(default, rename = "float-store")]
    pub(crate) float_store: bool,
    #[serde(rename = "strict-aliasing")]
    pub(crate) strict_aliasing: Option<bool>,
    #[serde(default)]
    pub(crate) wrapv: bool,
    #[serde(default, rename = "objc-arc")]
    pub(crate) objc_arc: bool,
    #[serde(default, rename = "header-units")]
    pub(crate) header_units: std::collections::BTreeMap<String, Vec<String>>,
    #[serde(default, rename = "c-pch")]
    pub(crate) c_pch: Option<Utf8PathBuf>,
    #[serde(default, rename = "cxx-pch")]
    pub(crate) cxx_pch: Option<Utf8PathBuf>,
    #[serde(default, rename = "pch-exclude")]
    pub(crate) pch_exclude: std::collections::BTreeSet<Utf8PathBuf>,
    #[serde(default, rename = "import-std")]
    pub(crate) import_std: bool,
}

/// One row of `[dependencies]`, `[dev-dependencies]`, or
/// `[build-dependencies]`, unconditional or under
/// `[target.'cfg(...)']`, or of `[workspace.dependencies]` with the
/// keys of [`RawWorkspaceDependencyTable`].  The value is either a
/// bare string (a version requirement) or a table.
#[derive(Debug, Clone)]
pub(crate) enum RawDependency<T = RawDependencyTable> {
    String(String),
    Table(T),
}

// Hand-rolled Deserialize so a table-shaped value reports the
// table's own typed error (including `deny_unknown_fields`
// "unknown field `<name>`" messages).  The default
// `#[serde(untagged)]` derive collapses every failure to
// "data did not match any variant", which hides the offending
// field name from the diagnostic.
impl<'de, T: Deserialize<'de>> Deserialize<'de> for RawDependency<T> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct RawDependencyVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for RawDependencyVisitor<T> {
            type Value = RawDependency<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a version requirement string or a dependency table")
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(RawDependency::String(v.to_owned()))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(RawDependency::String(v))
            }

            fn visit_map<M>(self, map: M) -> Result<Self::Value, M::Error>
            where
                M: MapAccess<'de>,
            {
                T::deserialize(MapAccessDeserializer::new(map)).map(RawDependency::Table)
            }
        }

        deserializer.deserialize_any(RawDependencyVisitor(PhantomData))
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawDependencyTable {
    #[serde(default)]
    pub(crate) path: Option<String>,
    #[serde(default)]
    pub(crate) version: Option<String>,
    /// `{ workspace = true }` opts the package into the
    /// workspace-level dependency declared under
    /// `[workspace.dependencies]`.
    #[serde(default)]
    pub(crate) workspace: Option<bool>,
    /// `system`, which Cabin no longer reads.  Named so that an
    /// entry still carrying it is refused with the error that says
    /// where a system library comes from now, whatever it is set to.
    #[serde(default)]
    pub(crate) system: Option<serde::de::IgnoredAny>,
    /// `optional = true` marks a normal or build dependency as
    /// inactive until a feature implication enables it.
    #[serde(default)]
    pub(crate) optional: Option<bool>,
    /// Explicit list of features to enable on the dependency.
    #[serde(default)]
    pub(crate) features: Option<Vec<String>>,
    /// `default-features = false` disables the dependency's
    /// declared default features.
    #[serde(default, rename = "default-features")]
    pub(crate) default_features: Option<bool>,
    /// `ignore-interface-standard = true` exempts exactly this
    /// dependency edge from the standard-compatibility check (the
    /// edge is reported as unchecked instead).
    #[serde(default, rename = "ignore-interface-standard")]
    pub(crate) ignore_interface_standard: Option<bool>,
    /// `targets = [...]` on a build dependency: the dependency's
    /// targets to build for the build machine instead of its default
    /// targets.
    #[serde(default)]
    pub(crate) targets: Option<Vec<String>>,
}

/// The table form of a `[workspace.dependencies]` entry: where the
/// dependency comes from, and the features every member asks for.
/// How a member uses it (`optional`, `targets`, ...) is the member's
/// to say.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawWorkspaceDependencyTable {
    #[serde(default)]
    pub(crate) path: Option<String>,
    #[serde(default)]
    pub(crate) version: Option<String>,
    #[serde(default)]
    pub(crate) features: Vec<String>,
    #[serde(default, rename = "default-features")]
    pub(crate) default_features: Option<bool>,
}

/// One language-standard field value in `[package]`,
/// `[target.<name>]`, or `[workspace]`: a literal standard string,
/// the `{ workspace = true }` opt-in marker that inherits the
/// matching `[workspace]` default (accepted in `[package]` only), or
/// a range table.
#[derive(Debug, Clone)]
pub(crate) enum RawStandardField {
    Value(String),
    Marker(RawStandardMarker),
    /// The `{ min = "...", max = "..." }` bounded-requirement table,
    /// valid on interface fields only (the parse layer rejects it on
    /// implementation fields).
    Range(RawStandardRange),
}

/// The `{ workspace = <bool> }` marker table.
#[derive(Debug, Clone)]
pub(crate) struct RawStandardMarker {
    pub(crate) workspace: bool,
}

/// The bounded-requirement table: `min` is required (validated at
/// the parse layer for a field-specific diagnostic), `max`
/// optional.
#[derive(Debug, Clone)]
pub(crate) struct RawStandardRange {
    pub(crate) min: Option<String>,
    pub(crate) max: Option<String>,
}

// Hand-rolled Deserialize so a table-shaped value reports the
// table's own typed error (the `#[serde(untagged)]` derive would
// collapse every failure to "data did not match any variant").
// One table shape carries all recognized keys: `workspace` selects
// the opt-in marker, `min` / `max` a bounded requirement, and
// mixing the two families is rejected here where the key names are
// still on hand.
impl<'de> Deserialize<'de> for RawStandardField {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct RawStandardFieldVisitor;

        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RawStandardTable {
            workspace: Option<bool>,
            min: Option<String>,
            max: Option<String>,
        }

        impl<'de> Visitor<'de> for RawStandardFieldVisitor {
            type Value = RawStandardField;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(
                    "a language standard string, `{ workspace = true }`, or `{ min = \"...\", max = \"...\" }`",
                )
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(RawStandardField::Value(v.to_owned()))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(RawStandardField::Value(v))
            }

            fn visit_map<M>(self, map: M) -> Result<Self::Value, M::Error>
            where
                M: MapAccess<'de>,
            {
                let table = RawStandardTable::deserialize(MapAccessDeserializer::new(map))?;
                match (table.workspace, &table.min, &table.max) {
                    (Some(_), None, None) => Ok(RawStandardField::Marker(RawStandardMarker {
                        workspace: table.workspace.unwrap_or(false),
                    })),
                    (None, _, _) => Ok(RawStandardField::Range(RawStandardRange {
                        min: table.min,
                        max: table.max,
                    })),
                    (Some(_), _, _) => Err(serde::de::Error::custom(
                        "`workspace = true` cannot be combined with `min` / `max`; opt into the workspace default or declare the bounds, not both",
                    )),
                }
            }
        }

        deserializer.deserialize_any(RawStandardFieldVisitor)
    }
}

/// The value of a `[package]` field, a string or a list of strings, or
/// `{ workspace = true }` to take the `[workspace.package]` value.
#[derive(Debug)]
#[verus_verify]
pub(crate) enum RawInheritable<T = String> {
    Value(T),
    Workspace,
}

impl<'de> Deserialize<'de> for RawInheritable {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        inheritable(deserializer, "a string or `{ workspace = true }`")
    }
}

impl<'de> Deserialize<'de> for RawInheritable<Vec<String>> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        inheritable(
            deserializer,
            "an array of strings or `{ workspace = true }`",
        )
    }
}

// Hand-rolled for the same reason as [`RawStandardField`].
fn inheritable<'de, T, D>(
    deserializer: D,
    expecting: &'static str,
) -> Result<RawInheritable<T>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    struct InheritableVisitor<T> {
        expecting: &'static str,
        value: PhantomData<T>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Marker {
        workspace: bool,
    }

    impl<'de, T: Deserialize<'de>> Visitor<'de> for InheritableVisitor<T> {
        type Value = RawInheritable<T>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.expecting)
        }

        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            T::deserialize(v.into_deserializer()).map(RawInheritable::Value)
        }

        fn visit_seq<S>(self, seq: S) -> Result<Self::Value, S::Error>
        where
            S: SeqAccess<'de>,
        {
            T::deserialize(SeqAccessDeserializer::new(seq)).map(RawInheritable::Value)
        }

        fn visit_map<M>(self, map: M) -> Result<Self::Value, M::Error>
        where
            M: MapAccess<'de>,
        {
            let marker = Marker::deserialize(MapAccessDeserializer::new(map))?;
            if marker.workspace {
                Ok(RawInheritable::Workspace)
            } else {
                Err(serde::de::Error::custom("`workspace` cannot be false"))
            }
        }
    }

    deserializer.deserialize_any(InheritableVisitor {
        expecting,
        value: PhantomData,
    })
}

/// The `[workspace.package]` table: values that `[package]` fields
/// take with `{ workspace = true }`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawWorkspacePackage {
    #[serde(default)]
    pub(crate) version: Option<Spanned<String>>,
    #[serde(default)]
    pub(crate) license: Option<Spanned<String>>,
    #[serde(default)]
    pub(crate) description: Option<Spanned<String>>,
    #[serde(default)]
    pub(crate) repository: Option<Spanned<String>>,
    #[serde(default)]
    pub(crate) homepage: Option<Spanned<String>>,
    #[serde(default)]
    pub(crate) documentation: Option<Spanned<String>>,
    #[serde(default)]
    pub(crate) keywords: Option<Spanned<Vec<String>>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawWorkspace {
    #[serde(default)]
    pub(crate) package: RawWorkspacePackage,
    #[serde(default)]
    pub(crate) members: Vec<String>,
    /// Paths or globs that are *not* workspace
    /// members even when matched by `members`.
    #[serde(default)]
    pub(crate) exclude: Vec<String>,
    /// Subset of `members` that are operated on by default
    /// when the user passes no package-selection flags at the
    /// workspace root.
    #[serde(default, rename = "default-members")]
    pub(crate) default_members: Vec<String>,
    /// Shared `[workspace.dependencies]`, for every dependency kind.
    #[serde(default)]
    pub(crate) dependencies: BTreeMap<String, RawDependency<RawWorkspaceDependencyTable>>,
    /// `[workspace]`-level language-standard defaults members opt
    /// into per field with `<field> = { workspace = true }`.  The
    /// marker form is not accepted here; the implementation fields
    /// are plain strings, and the interface fields take the same
    /// remaining shapes as their `[package]` counterparts (`"none"`,
    /// a minimum string, or a `{ min, max }` table).
    #[serde(default, rename = "c-standard")]
    pub(crate) c_standard: Option<String>,
    #[serde(default, rename = "cxx-standard")]
    pub(crate) cxx_standard: Option<String>,
    #[serde(default, rename = "interface-c-standard")]
    pub(crate) interface_c_standard: Option<RawStandardField>,
    #[serde(default, rename = "interface-cxx-standard")]
    pub(crate) interface_cxx_standard: Option<RawStandardField>,
}
