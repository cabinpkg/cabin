use std::fmt;
use std::io;
use std::ops::Range;
use std::path::PathBuf;

use cabin_core::TargetKind;
use cabin_core::ValidationError;
use cabin_core::hide_credentials;
use miette::Diagnostic;
use thiserror::Error;

/// Errors produced while loading or interpreting a `cabin.toml`.
#[derive(Debug, Error, Diagnostic)]
pub enum ManifestError {
    #[error("failed to read manifest from {path}: {source}", path = path.display())]
    #[diagnostic(code(cabin::manifest::unreadable))]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("cabin.toml is larger than the {limit}-byte (1 MiB) limit")]
    #[diagnostic(code(cabin::manifest::too_large))]
    TooLarge { limit: usize },

    #[error(
        "the `[target.'cfg(...)']` tables repeat more than {limit} bytes (1 MiB) of condition text: every entry under such a table counts its condition once"
    )]
    #[diagnostic(
        code(cabin::manifest::conditions_too_large),
        help("shorten the conditions or list fewer entries under them")
    )]
    RepeatedConditionsTooLarge { limit: usize },

    #[error("failed to parse cabin.toml: {0}")]
    #[diagnostic(code(cabin::manifest::parse_error))]
    Toml(TomlError),

    /// [`ManifestError::Toml`] as returned by `load_manifest`, which
    /// knows the on-disk path and original text.  Wraps a
    /// [`ManifestParseError`] that owns the source / span metadata
    /// the diagnostic renderer needs to draw a caret, under the same
    /// `parse_error` code.  Boxed because it carries the full source
    /// text.
    #[error(transparent)]
    #[diagnostic(transparent)]
    TomlAt(Box<ManifestParseError>),

    /// Any other error in a manifest, as returned by `load_manifest`.
    /// `error` is no `source`: whoever shows the innermost error of a
    /// chain would lose the path.
    #[error("{error} (in {path})", path = path.display())]
    #[diagnostic(forward(error))]
    Invalid {
        path: PathBuf,
        error: Box<ManifestError>,
    },

    #[error("manifest contains neither a [package] nor a [workspace] table")]
    EmptyManifest,

    #[error(
        "`{table}` flags compile this manifest's own package, but it has no [package]; put them in the member manifests that need them (`[profile.<name>]` flags here reach every package in the build, registry dependencies included)"
    )]
    ProfileFlagsWithoutPackage { table: String },

    #[error(
        "`{table}` applies to this manifest's own package, but it has no [package]; declare it in the member manifests that need it"
    )]
    PackageTableWithoutPackage { table: String },

    #[error("invalid version {value:?} in [{table}]: {source}")]
    Version {
        table: &'static str,
        value: String,
        #[source]
        source: semver::Error,
    },

    #[error(
        "invalid `[package] include` entry {value:?}: expected a forward-slash relative path with no `.` or `..` components"
    )]
    InvalidInclude { value: String },

    #[error("invalid `[package.upstream]`: {source}")]
    Upstream {
        #[source]
        source: cabin_core::UpstreamError,
    },

    #[error(
        "invalid `[{table}] license`: {source}; use identifiers exactly as listed at https://spdx.org/licenses/ joined by `AND`, `OR`, or `WITH` (for example \"MIT OR Apache-2.0\"), or `LicenseRef-<id>` for a license outside that list"
    )]
    License {
        table: &'static str,
        #[source]
        source: cabin_core::LicenseError,
    },

    #[error(transparent)]
    Display(#[from] cabin_core::display::DisplayError),

    #[error(
        "invalid `[workspace.package] {field}`: expected a value that `[package] {field}` accepts"
    )]
    WorkspaceDisplay { field: &'static str },

    #[error(
        "unknown target type {value:?} for target {target:?} (expected one of: {})",
        supported_target_types()
    )]
    UnknownTargetType { target: String, value: String },

    #[error("dependency {name:?} requires either a `path` or a `version` field")]
    DependencyMissingSource { name: String },

    #[error("dependency {name:?} cannot specify both `path` and `version`; pick one")]
    DependencyHasPathAndVersion { name: String },

    #[error(
        "dependency {name:?} sets `workspace = true`; remove `path` / `version` from the same table — pick one source"
    )]
    WorkspaceDependencyHasOtherSource { name: String },

    #[error(
        "dependency {name:?} sets `workspace = false`; remove the field, and give the dependency a `path` or `version` if it has neither"
    )]
    WorkspaceDependencyExplicitlyDisabled { name: String },

    /// Not a `#[source]`: the CLI renders the innermost diagnostic of
    /// a chain alone, which would drop the table's name.
    #[error("invalid [workspace.dependencies] entry: {0}")]
    InvalidWorkspaceDependency(Box<ManifestError>),

    #[error("invalid version requirement {requirement:?} for dependency {name:?}: {source}")]
    InvalidDependencyRequirement {
        name: String,
        requirement: String,
        #[source]
        source: semver::Error,
    },

    #[error(
        "header-only target {target:?} has no compiles of its own. Set `import-std = true` on the target that imports `std`"
    )]
    HeaderOnlyImportsStd { target: String },

    #[error(
        "target {target:?} declares `type = \"header-only\"` but lists `sources`; header-only libraries ship only `include-dirs`"
    )]
    HeaderOnlyDeclaresSources { target: String },

    #[error(
        "target {target:?} declares `type = \"header-only\"` but lists `defines`; a header-only library compiles nothing, so definitions its consumers need go in `interface-defines`"
    )]
    HeaderOnlyDeclaresDefines { target: String },

    #[error(
        "target {target:?} declares `type = \"header-only\"` but declares a precompiled header; a header-only library compiles nothing to precompile one for"
    )]
    HeaderOnlyDeclaresPch { target: String },

    #[error(
        "target {target:?} declares `type = \"header-only\"` but sets `fp-contract`; a header-only library compiles nothing, and its consumers' compiles keep their own setting"
    )]
    HeaderOnlyDeclaresFpContract { target: String },

    #[error(
        "target {target:?} declares `type = \"header-only\"` but sets `float-store = true`; a header-only library compiles nothing, and its consumers' compiles keep their own setting"
    )]
    HeaderOnlyDeclaresFloatStore { target: String },

    #[error(
        "target {target:?} declares `type = \"header-only\"` but sets `strict-aliasing = false`; a header-only library compiles nothing, and its consumers' compiles keep their own setting"
    )]
    HeaderOnlyDeclaresStrictAliasing { target: String },

    #[error(
        "target {target:?} declares `type = \"header-only\"` but sets `wrapv = true`; a header-only library compiles nothing, and its consumers' compiles keep their own setting"
    )]
    HeaderOnlyDeclaresWrapv { target: String },

    #[error(
        "target {target:?} declares `type = \"header-only\"` but sets `objc-arc = true`; a header-only library compiles nothing"
    )]
    HeaderOnlyDeclaresObjcArc { target: String },

    #[error(
        "target {target:?} has an invalid `interface-defines` entry {value:?}; expected `NAME` or `NAME=value` with a C identifier for NAME, no control or bidirectional-formatting characters, and each NAME defined once"
    )]
    InvalidInterfaceDefine { target: String, value: String },

    #[error(
        "`[target.{condition:?}.{table}]` names {target:?}, which is not a target of this package"
    )]
    ConditionalSourcesUnknownTarget {
        condition: String,
        table: &'static str,
        target: String,
    },

    #[error(
        "`[target.{condition:?}.{table}]` may only test the platform (`os`, `arch`, `family`, `env`, `abi`, `endian`, `target`); a target's {table} must not depend on features or the detected compiler"
    )]
    ConditionalSourcesNotPlatformOnly {
        condition: String,
        table: &'static str,
    },

    // -----------------------------------------------------------------
    // Dependency-kind errors.
    // -----------------------------------------------------------------
    /// The `system` key of a dependency entry, which had Cabin ask
    /// pkg-config for the library until a package could supply a
    /// system library from its build script.  Refused whatever it is
    /// set to: read past, the entry would name a registry package.
    #[error("dependency {name:?} in {table} sets `system`, which is no longer supported")]
    #[diagnostic(
        code(cabin::manifest::system_dependency_removed),
        help(
            "replace the entry with a dependency on a package that supplies the library, one whose build script reports it with `external` and `pkg-config` lines"
        )
    )]
    SystemDependencyRemoved { name: String, table: String },

    #[error("target-specific dependency table {section:?} is not supported")]
    TargetSpecificDependenciesNotSupported { section: String },

    #[error(
        "`cfg(feature = ...)` in `[target.{condition:?}]` may only gate a `.profile` table, not the `{table}` table; feature resolution runs over the dependency graph, so a feature-gated dependency or toolchain would be circular"
    )]
    FeatureConditionNotAllowedHere {
        condition: String,
        table: &'static str,
    },

    #[error(
        "`[target.'cfg({condition})']` tests the feature {feature:?}, which this package's `[features]` table does not declare"
    )]
    UndeclaredFeatureCondition { condition: String, feature: String },

    #[error(
        "compiler conditions (`cfg(cc = ...)`, `cfg(cxx = ...)`, and their `_version` forms) in `[target.{condition:?}]` may only gate a `.profile` flag table, not the `{table}` table; compiler identity is detected from the resolved toolchain, which is not available when dependencies or the toolchain itself are selected"
    )]
    CompilerConditionNotAllowedHere {
        condition: String,
        table: &'static str,
    },

    #[error(
        "optional dependencies are not supported in {section}; declared optional dependency: {name:?}",
        section = kind.manifest_section(),
    )]
    OptionalNotSupportedForKind {
        name: String,
        kind: cabin_core::DependencyKind,
    },

    #[error(
        "dependency {name:?} declares an empty feature name in `features`; feature names must be non-empty"
    )]
    EmptyDependencyFeatureName { name: String },

    #[error(
        "`targets` is only valid on build dependencies; {section} entry {name:?} declares it",
        section = kind.manifest_section(),
    )]
    TargetsNotSupportedForKind {
        name: String,
        kind: cabin_core::DependencyKind,
    },

    #[error(
        "build dependency {name:?} declares an empty `targets` list; omit `targets` to build its default targets"
    )]
    EmptyDependencyTargets { name: String },

    #[error("invalid target cfg expression in `[target.{raw}]`: {source}")]
    InvalidTargetCfg {
        raw: String,
        #[source]
        source: cabin_core::ConditionParseError,
    },

    #[error("invalid `[target.{raw}]` table: {source}")]
    InvalidConditionalTargetTable {
        raw: String,
        #[source]
        source: Box<TomlError>,
    },

    #[error(transparent)]
    Validation(#[from] ValidationError),

    // -----------------------------------------------------------------
    // Profile errors.
    // -----------------------------------------------------------------
    #[error(transparent)]
    InvalidProfileName(cabin_core::InvalidProfileName),

    #[error("profile {profile:?} has an invalid `inherits` value: {source}")]
    InvalidInheritedProfileName {
        profile: String,
        source: cabin_core::InvalidProfileName,
    },

    #[error(
        "`inherits` is not allowed in {table}; profile inheritance must be defined by `[profile.{profile}]`"
    )]
    NamedTargetProfileInherits { table: String, profile: String },

    #[error(
        "`{field}` is not allowed in {table}; target-specific named profile overlays may only contain array flag fields"
    )]
    NamedTargetProfileField { table: String, field: String },

    #[error(
        "unknown field `{field}` in {table}; supported fields are defines, include-dirs, cflags, cxxflags, ldflags, link-libs, frameworks, and weak-frameworks"
    )]
    UnknownNamedTargetProfileField { table: String, field: String },

    // -----------------------------------------------------------------
    // Toolchain / build-flag errors.
    // -----------------------------------------------------------------
    /// `[toolchain].cc` / `cxx` / `ar` was set to an empty or
    /// whitespace-only string.
    #[error("[toolchain] tool spec must be a non-empty string")]
    EmptyToolSpec,

    #[error(
        "`{0}` names a network location or a device; a path in a manifest must name a local file or be relative"
    )]
    #[diagnostic(code(cabin::manifest::network_path))]
    NetworkPath(String),

    /// A `[profile]` flag table's defines, include directories, link
    /// libraries, or frameworks failed validation.
    #[error("invalid [profile] table: {0}")]
    InvalidBuildFlags(#[source] cabin_core::BuildFlagsValidationError),

    /// A `c-standard` / `cxx-standard` / `interface-c-standard` /
    /// `interface-cxx-standard` value is not a recognized language
    /// standard.  The source error lists the valid spellings.
    #[error("{0}")]
    InvalidLanguageStandard(#[source] cabin_core::LanguageStandardParseError),

    /// A target-level interface field was declared on a target kind
    /// that has no public interface for consumers.
    #[error(
        "target {target:?} is `{kind}`; `{field}` describes a library's public interface and only applies to `library` / `shared-library` / `header-only` targets"
    )]
    InterfaceFieldOnNonLibrary {
        target: String,
        kind: String,
        field: &'static str,
    },

    /// A target compiles sources of a language with no effective
    /// implementation standard: neither the target nor `[package]`
    /// declares one.  Cabin has no built-in default; a
    /// `{ workspace = true }` opt-in counts as declaring.
    #[error(
        "target {target:?} compiles {language} sources but no {language} standard is declared; add `{field} = \"<standard>\"` to `[package]` or `[target.{target}]`, or opt into a workspace default with `{field} = {{ workspace = true }}` on `[package]`"
    )]
    MissingLanguageStandard {
        target: String,
        language: &'static str,
        field: &'static str,
    },

    /// A header-only target declares no interface standard at any
    /// level, so consumers cannot know what standard its public
    /// headers require.
    #[error(
        "header-only target {target:?} declares no interface language standard; add `interface-c-standard` or `interface-cxx-standard` to `[package]` or `[target.{target}]`, or opt into a workspace default with the field set to `{{ workspace = true }}` on `[package]`"
    )]
    HeaderOnlyMissingInterfaceStandard { target: String },

    /// A `[package]`-level standard field set `workspace = false`.
    #[error(
        "`{field}` sets `workspace = false`; either remove the field or declare a literal standard value"
    )]
    WorkspaceStandardExplicitlyDisabled { field: &'static str },

    /// A `{ min, max }` range table on an implementation-standard
    /// field.  Sources compile at exactly one standard; only the
    /// interface fields describe a range of acceptable consumers.
    #[error(
        "`{field}` selects the single standard the sources compile with; `min` / `max` range tables are only valid on `interface-c-standard` / `interface-cxx-standard`"
    )]
    RangeOnImplementationStandard { field: &'static str },

    /// An interface range table without the required `min` key.
    #[error(
        "`{field}` range table is missing `min`; declare the inclusive bounds as `{field} = {{ min = \"...\", max = \"...\" }}` (omit `max` for a minimum-only requirement)"
    )]
    RangeMissingMin { field: &'static str },

    /// `{ workspace = true }` on a `[workspace]`-level standard
    /// field, which declares the defaults members opt into.
    #[error(
        "`{field} = {{ workspace = true }}` is not valid on the `[workspace]` table; declare the literal default value members opt into"
    )]
    WorkspaceMarkerOnWorkspaceTable { field: &'static str },

    /// `{ workspace = true }` on a `[target.<name>]` standard
    /// field.  Workspace standard inheritance is a `[package]`-level
    /// feature.
    #[error(
        "target {target:?} sets `{field} = {{ workspace = true }}`; workspace standard inheritance only applies to [package]-level fields"
    )]
    WorkspaceStandardOnTarget { target: String, field: &'static str },

    /// A `[build] compiler-wrapper = "<value>"` declaration could
    /// not be turned into a typed
    /// [`cabin_core::CompilerWrapperRequest`].
    #[error("invalid [build].compiler-wrapper: {source}")]
    InvalidCompilerWrapper {
        #[source]
        source: cabin_core::CompilerWrapperParseError,
    },

    /// A `[patch]` table entry could not be turned into a typed
    /// [`cabin_core::PatchSource`].  The wrapping variant carries
    /// the offending package name so the user sees which row in
    /// the table needs attention.
    #[error("invalid `[patch]` entry for `{package}`: {source}")]
    InvalidPatch {
        package: String,
        #[source]
        source: cabin_core::PatchValidationError,
    },

    /// The `[system-provided]` table, which Cabin read until a package
    /// could offer the system's copy of its library itself.  Refused,
    /// not ignored: the build would otherwise fetch and compile what
    /// the manifest asks to take from the system.
    #[error("`[system-provided]` is no longer supported")]
    #[diagnostic(
        code(cabin::manifest::system_provided_removed),
        help(
            "remove the table: a package that can use the system's copy of its library offers that itself, behind a feature it documents"
        )
    )]
    SystemProvidedRemoved,
}

/// The TOML parser's error.  The parser quotes the manifest, so this holds its
/// words without the credentials that may stand there.
#[derive(Debug, Error)]
#[error("{shown}")]
pub struct TomlError {
    /// The error as the parser shows it, with the line it is on.
    shown: String,
    message: String,
    span: Option<Range<usize>>,
}

impl From<toml::de::Error> for TomlError {
    fn from(err: toml::de::Error) -> Self {
        Self {
            shown: hide_credentials(&err.to_string()),
            message: hide_credentials(err.message()),
            span: err.span(),
        }
    }
}

impl From<toml::de::Error> for ManifestError {
    fn from(err: toml::de::Error) -> Self {
        Self::Toml(err.into())
    }
}

/// Source-annotated form of a TOML parse failure.  Carries the
/// original file path, the source text and, when the parser
/// provides one, the byte span for the diagnostic snippet.
///
/// The struct is reachable from outside as
/// [`ManifestError::TomlAt`]; callers that already own the
/// path / source text construct it through [`ManifestParseError::from_toml`].
#[derive(Debug, Error)]
#[error("could not parse Cabin manifest at {path}", path = path.display())]
pub struct ManifestParseError {
    pub path: PathBuf,
    /// Snippet text without credentials, with a virtual line ending when the
    /// parser points at EOF.
    pub source_text: miette::NamedSource<String>,
    /// The parser's explanation, shown next to the caret or in the help.
    pub label_message: String,
    /// Only the span of `source` distinguishes a missing span from a real `0..0`.
    pub span: miette::SourceSpan,
    #[source]
    pub source: TomlError,
}

impl Diagnostic for ManifestParseError {
    fn code(&self) -> Option<Box<dyn fmt::Display + '_>> {
        Some(Box::new("cabin::manifest::parse_error"))
    }

    fn help(&self) -> Option<Box<dyn fmt::Display + '_>> {
        let help = "check that the manifest is valid TOML";
        Some(Box::new(if self.source.span.is_some() {
            format!("{help}; the caret above marks where the parser stopped")
        } else {
            format!("{help}: {}", self.label_message)
        }))
    }

    fn source_code(&self) -> Option<&dyn miette::SourceCode> {
        Some(&self.source_text)
    }

    fn labels(&self) -> Option<Box<dyn Iterator<Item = miette::LabeledSpan> + '_>> {
        self.source.span.as_ref()?;
        Some(Box::new(std::iter::once(
            miette::LabeledSpan::new_with_span(Some(self.label_message.clone()), self.span),
        )))
    }
}

impl ManifestError {
    /// This error of `load_manifest` with `place` instead of the file's
    /// path, for a file whose path says nothing to the user.
    ///
    /// Verus has no model of the parser's errors; the CLI's
    /// `fetch_names_the_package_whose_manifest_does_not_load` covers the
    /// three that `load_manifest` returns.
    #[must_use]
    pub fn located_at(self, place: String) -> Self {
        match self {
            Self::Io { source, .. } => Self::Io {
                path: place.into(),
                source,
            },
            Self::Invalid { error, .. } => Self::Invalid {
                path: place.into(),
                error,
            },
            Self::TomlAt(err) => Self::TomlAt(Box::new(ManifestParseError::from_toml(
                place.into(),
                err.source_text.inner(),
                err.source,
            ))),
            other => other,
        }
    }
}

impl ManifestParseError {
    /// Build a [`ManifestParseError`] from a [`TomlError`]
    /// plus the path and full text Cabin already has at parse
    /// time.  Falls back to a zero-width span at byte 0 when the
    /// underlying error has no span.
    pub fn from_toml(path: PathBuf, source_text: &str, source: TomlError) -> Self {
        let mut source_text = hide_credentials(source_text);
        let span = if let Some(range) = source.span.clone() {
            // miette only draws labels inside a line, including its terminator.
            if range.start == source_text.len() {
                source_text.push('\n');
            }
            range.into()
        } else {
            (0, 0).into()
        };
        let display_path = path.display().to_string();
        let label_message = source.message.clone();
        Self {
            path,
            source_text: miette::NamedSource::new(display_path, source_text),
            label_message,
            span,
            source,
        }
    }
}

fn supported_target_types() -> String {
    TargetKind::all()
        .iter()
        .map(|kind| format!("\"{}\"", kind.as_str()))
        .collect::<Vec<_>>()
        .join(", ")
}
