use thiserror::Error;

use crate::config::InvalidFeatureEntryKind;
use crate::model::DependencyKind;

/// Errors produced when validating values that compose the internal package
/// model.  Independent of manifest-parsing and CLI errors, so the manifest,
/// config, and lockfile layers share one validation surface.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ValidationError {
    #[error("package name must not be empty")]
    EmptyPackageName,

    #[error("package name must not contain whitespace: {0:?}")]
    PackageNameContainsWhitespace(String),

    #[error(
        "package name {0:?} is not valid; a package name is `<name>` or `<scope>/<name>`, where `<name>` matches `[a-z0-9][a-z0-9_-]*` (lowercase ASCII letters, ASCII digits, `_`, and `-`, starting with a letter or digit){hint}",
        hint = lowercase_hint(.0)
    )]
    InvalidPackageName(String),

    #[error(
        "package name {0:?} is not valid; a scoped package name is `<scope>/<name>` with exactly one `/`"
    )]
    PackageNameTooManySlashes(String),

    #[error(
        "package scope {scope:?} in {name:?} is not valid; scopes must consist only of ASCII lowercase letters, ASCII digits, and `-`, must not start or end with `-`, and must be at most 39 characters{hint}",
        hint = lowercase_hint(name)
    )]
    InvalidPackageScope { name: String, scope: String },

    #[error(
        "package name {name:?} is not valid; `{device}` is a Windows device name (`con`, `prn`, `aux`, `nul`, `com1`-`com9`, or `lpt1`-`lpt9`), which Windows cannot use as the package's build directory"
    )]
    WindowsDevicePackageName { name: String, device: String },

    #[error("target name must not be empty")]
    EmptyTargetName,

    #[error("target name must not contain whitespace: {0:?}")]
    TargetNameContainsWhitespace(String),

    #[error(
        "target name {0:?} is not valid; target names must consist only of ASCII letters, ASCII digits, `_`, `-`, and `.`, must be non-empty, must not start with `.` or `-`, and must not be `.` or `..`"
    )]
    UnsafeTargetName(String),

    #[error("target name {name:?} is not valid; {reason}")]
    NonPortableTargetName { name: String, reason: &'static str },

    #[error("duplicate target name: {0:?}")]
    DuplicateTargetName(String),

    #[error(
        "target names {0:?} and {1:?} differ only in letter case, so on a case-insensitive filesystem, such as macOS's or Windows' default, their outputs would be the same files; rename one of them"
    )]
    TargetNamesDifferOnlyInCase(String, String),

    #[error(
        "invalid `links` value {0:?}; a native-library identity must be non-empty and consist only of ASCII letters, ASCII digits, `.`, `_`, `+`, and `-`"
    )]
    InvalidLinksValue(String),

    #[error(
        "target {target:?} ({kind}) cannot claim `links` {links:?}; only `library` and `shared-library` targets produce a linkable artifact that can embody a native-library identity"
    )]
    LinksOnNonLibraryTarget {
        target: String,
        kind: String,
        links: String,
    },

    #[error(
        "targets {first:?} and {second:?} both claim the native-library identity {links:?}; a package may claim each `links` value at most once"
    )]
    DuplicateTargetLinks {
        links: String,
        first: String,
        second: String,
    },

    #[error(
        "target {target:?} lists instruction sets for {path:?}, which is not one of its C or C++ sources; each key must be a path from the target's `sources` or a `[target.'cfg(...)'.sources]` list"
    )]
    InstructionSetsForUnknownSource {
        target: String,
        path: camino::Utf8PathBuf,
    },

    #[error(
        "target {target:?} lists {path:?} in `header-units`. Use a portable relative path in the package, under `@out/`, or under `@system/`. System header names cannot begin with `-` or `@`"
    )]
    InvalidHeaderUnitPath { target: String, path: String },

    #[error(
        "target {target:?} lists header imports for {path:?}. Each key in `header-units` must name a C++ source of this target or a header it imports"
    )]
    UnknownHeaderUnitImporter { target: String, path: String },

    #[error(
        "target {target:?} lists header imports for the C++ module interface {path:?}. Not every compiler can load two compiled forms of one header, and an interface passes its own to every importer. Use `#include` in the interface's global module fragment"
    )]
    HeaderUnitsInModuleInterface { target: String, path: String },

    #[error(
        "target {target:?} lists header imports for {path:?}, which compiles after `cxx-pch`. Not every compiler can import a header whose text the precompiled header already includes. Add the source to `pch-exclude`"
    )]
    HeaderUnitsAfterPrecompiledHeader { target: String, path: String },

    #[error(
        "target {target:?} declares the precompiled header {path:?}, which is not a relative path inside the package"
    )]
    PchOutsidePackage {
        target: String,
        path: camino::Utf8PathBuf,
    },

    #[error(
        "target {target:?} lists {path:?} in `pch-exclude`, which is not one of its C or C++ sources; each entry must be a path from the target's `sources` or a `[target.'cfg(...)'.sources]` list"
    )]
    PchExcludeOfUnknownSource {
        target: String,
        path: camino::Utf8PathBuf,
    },

    #[error(
        "target {target:?} include directory {path:?} must be relative to the manifest directory; absolute paths are not allowed"
    )]
    TargetIncludeDirIsAbsolute { target: String, path: String },

    #[error(
        "target {target:?} include directory {path:?} must not contain `..`; include search paths cannot escape the package root"
    )]
    TargetIncludeDirHasParent { target: String, path: String },

    #[error("target {target:?} `{key}` entry {value:?} contains a control character")]
    TargetControlCharacter {
        target: String,
        key: &'static str,
        value: String,
    },

    #[error("duplicate dependency {name:?} in {section}", section = kind.manifest_section())]
    DuplicateDependency { name: String, kind: DependencyKind },

    // ---- Features ----------------------------------------------
    #[error("{0} name must not be empty")]
    EmptyConfigName(&'static str),

    #[error("invalid {kind} name {value:?}")]
    InvalidConfigName { kind: &'static str, value: String },

    #[error("the feature name {0:?} is reserved")]
    ReservedFeatureName(String),

    #[error("feature {referrer:?} references unknown feature {referenced:?}")]
    UnknownFeatureReference {
        referrer: String,
        referenced: String,
    },

    #[error("feature definitions contain a cycle: {}", .0.join(" -> "))]
    FeatureCycle(Vec<String>),

    #[error(
        "invalid entry {entry:?} in feature {referrer:?}: {}",
        reason.message()
    )]
    InvalidFeatureEntry {
        referrer: String,
        entry: String,
        reason: InvalidFeatureEntryKind,
    },

    #[error("unknown feature {feature:?} for package {package:?}")]
    UnknownFeature { package: String, feature: String },

    #[error(
        "target {target:?} requires unknown feature {feature:?}; `required-features` entries must name features declared in this package's `[features]` table"
    )]
    UnknownRequiredFeature { target: String, feature: String },
}

/// `; did you mean "boa"?` when lowercasing alone makes `name` a valid
/// package name.  Only a suggestion: package names are never folded.
fn lowercase_hint(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    if lower != name && crate::PackageName::new(lower.as_str()).is_ok() {
        format!("; did you mean {lower:?}?")
    } else {
        String::new()
    }
}
