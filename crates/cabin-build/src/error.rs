use std::path::PathBuf;

use camino::Utf8PathBuf;
use thiserror::Error;
use vstd::prelude::*;

/// Errors produced while planning a build graph.
#[derive(Debug, Error)]
pub enum BuildError {
    #[error("target dependency cycle detected: {}", format_cycle(.0))]
    DependencyCycle(Vec<String>),

    #[error("no target named {0:?} is defined in the package graph")]
    UnknownTargetReference(String),

    #[error("target {:?} is ambiguous; use `package:target` (candidates: {})", .0, format_candidates(.1))]
    AmbiguousTarget(String, Vec<String>),

    #[error("unknown package {package:?} in target selector {selector:?}")]
    UnknownPackageInTargetSelector { package: String, selector: String },

    #[error("package {package:?} has no target {target:?}")]
    UnknownTargetInPackage { package: String, target: String },

    /// A target's `deps` entry names a package dependency by its
    /// bare name, but the dependency declares more than one library
    /// or header-only target.  A bare name resolves to the
    /// dependency's *sole* library-like target, or to the sole one
    /// without `required-features`; otherwise there is no principled
    /// pick, so the entry must be qualified.
    #[error(
        "`deps` entry {package:?} is ambiguous: package {package:?} declares more than one library or header-only target; pick one with an explicit `package:target`, e.g. `{}`",
        .candidates.join("` or `")
    )]
    AmbiguousLibraryTargetInDependency {
        package: String,
        /// Qualified `package:target` spellings of the dependency
        /// package's library and header-only targets, in the
        /// package's target order (name-sorted for parsed
        /// manifests).
        candidates: Vec<String>,
    },

    /// A target's `deps` entry names a package dependency by its
    /// bare name, but the dependency declares no library or
    /// header-only target at all - there is nothing a bare name
    /// could link.  A non-library target (e.g. an executable) can
    /// still be referenced with an explicit `package:target`.
    #[error(
        "`deps` entry {package:?} matches package dependency {package:?}, but that package declares no library or header-only target to link; reference a non-library target explicitly with `package:target`, or add a library target to {package:?}"
    )]
    NoLibraryTargetInDependency { package: String },

    /// One package's bare name equals another package's scope, so
    /// both would claim `packages/<name>` in the build tree (the
    /// bare package's target files vs the scoped package's nested
    /// directory).  The layout cannot host both; rename the local
    /// bare package.
    #[error(
        "package {package:?} collides with the scope of package {scoped:?} in the build layout (both claim `packages/{package}`); rename the bare package"
    )]
    PackageNameCollidesWithScope { package: String, scoped: String },

    /// Two build steps' outputs would land on one path, or one step's
    /// file where another's output needs a directory
    /// ([`crate::validate_output_paths`]).
    #[error(
        "build outputs `{first}` and `{second}` collide: {reason}; rename a target, source, or package, or list a source only once, so their outputs differ"
    )]
    OutputPathConflict {
        first: Utf8PathBuf,
        second: Utf8PathBuf,
        reason: &'static str,
    },

    /// A target's `deps` entry names a package that the owning
    /// manifest only declares under `[dev-dependencies]`, but no
    /// active dev edge backs it: either the referencing target is
    /// not a dev-only kind (`test` / `example`), or the invocation
    /// did not activate it.  A command that builds tests or examples
    /// activates the dev-deps of the selected packages only, and
    /// `cabin tidy` those that need no registry.
    #[error(
        "dependency {dep:?} is declared under `[dev-dependencies]` of package {package:?} but is not active here; dev dependencies link only into `test` / `example` targets of the selected packages, and `cabin tidy` supports none from a registry"
    )]
    DevDependencyNotActive { dep: String, package: String },

    /// A target's `deps` entry names an `optional = true` dependency
    /// of its own package that nothing enables in the context being
    /// planned.  A `deps` entry never enables a dependency, and
    /// dropping the link would hide the request.
    #[error(
        "target `{consumer}` lists `{reference}` in `deps`, but `{}` is an optional dependency of package {package:?} that no enabled feature turns on; {fix}",
        .reference.split_once(':').map_or(.reference.as_str(), |(dep, _)| dep)
    )]
    OptionalDependencyNotEnabled {
        consumer: String,
        /// The `deps` entry as written: the dependency's name, or
        /// `<dependency>:<target>`.
        reference: String,
        package: String,
        /// What the manifest or the command line can change.
        fix: String,
    },

    /// An explicitly selected target's `required-features` are not
    /// all enabled.  Default enumeration silently skips such
    /// targets; naming one (`cabin test --test`, `cabin run
    /// --bin`, a manifest-target selector) is a hard error.
    #[error(
        "target `{target}` requires the features [{}] of package {package:?}, which are not enabled; enable them with `--features {}` or add them to `[features].default` of package {package:?}",
        format_feature_list(.missing), .missing.join(",")
    )]
    TargetRequiresFeatures {
        target: String,
        package: String,
        missing: Vec<String>,
    },

    /// A `[build-dependencies]` entry's `targets` names no target of
    /// the dependency.  `candidates` are the dependency's
    /// default-buildable targets.
    #[error(
        "build dependency `{dependency}` of `{dependent}` has no target `{target}` named in `targets`; its targets are `{}`",
        .candidates.join("`, `")
    )]
    UnknownBuildDependencyTarget {
        dependency: String,
        dependent: String,
        target: String,
        candidates: Vec<String>,
    },

    /// A `[build-dependencies]` entry without `targets` reaches a
    /// dependency that builds several libraries, of which the
    /// dependent's build script links at most one unasked.
    #[error(
        "build dependency `{dependency}` of `{dependent}` builds more than one library (`{}`), so the build script of `{dependent}` cannot tell which to link; name the targets it uses in `targets` on the build-dependency entry",
        .candidates.join("`, `")
    )]
    AmbiguousBuildDependencyLibrary {
        dependency: String,
        dependent: String,
        candidates: Vec<String>,
    },

    /// A `[build-dependencies]` entry's `targets` names a test or
    /// example target, which the build machine never builds.
    #[error(
        "build dependency `{dependency}` of `{dependent}` names the {kind} target `{target}` in `targets`; only library, header-only, and executable targets are built for the build machine"
    )]
    BuildDependencyTargetKind {
        dependency: String,
        dependent: String,
        target: String,
        kind: String,
    },

    /// A `[build-dependencies]` entry's `targets` names a target whose
    /// `required-features` the build context leaves off.
    #[error(
        "build dependency `{dependency}` of `{dependent}` names `{target}` in `targets`, which requires the features [{}]; add them to `features` on the build-dependency entry",
        .missing.join(", ")
    )]
    BuildDependencyTargetRequiresFeatures {
        dependency: String,
        dependent: String,
        target: String,
        missing: Vec<String>,
    },

    /// A `deps` entry resolves to a target whose
    /// `required-features` are not all enabled on the providing
    /// package.  The attached [`FeatureGateFix`] names the place
    /// that can actually enable them.
    #[error(
        "target `{consumer}` depends on `{dep_target}`, which requires the features [{}] of package {dep_package:?}; {}",
        format_feature_list(.missing),
        format_dep_feature_help(.dep_package, .missing, *.fix)
    )]
    TargetDepRequiresFeatures {
        consumer: String,
        dep_target: String,
        dep_package: String,
        missing: Vec<String>,
        /// Where the missing features can be enabled.
        fix: FeatureGateFix,
    },

    /// Every default-buildable target in the selection was skipped
    /// because its `required-features` are not enabled.  Plain
    /// [`BuildError::EmptySelectedPackages`] would hide the fix, so
    /// the gated targets and their missing features are spelled
    /// out.
    #[error(
        "every default-buildable target in the selected packages requires features that are not enabled ({}). {}",
        format_gated_targets(.gated),
        if *.build_context {
            "Request the features with `features` on the corresponding `[build-dependencies]` entries"
        } else {
            "Add the features to `[features].default` or build with `--features <name>`. In a workspace, select the package with `-p <package>`"
        }
    )]
    AllDefaultTargetsRequireFeatures {
        /// `(package:target, missing features)` pairs, in selection
        /// order.
        gated: Vec<(String, Vec<String>)>,
        /// The selected packages are tools for the build machine.
        build_context: bool,
    },

    #[error(
        "every {kind} target in the selected packages requires features that are not enabled ({}). Enable them with `--features <name>`. In a workspace, select the package with `-p <package>`",
        format_gated_targets(.gated)
    )]
    AllTargetsOfKindRequireFeatures {
        kind: cabin_core::TargetKind,
        gated: Vec<(String, Vec<String>)>,
    },

    #[error(
        "every selected target requires features that are not enabled ({}). Enable them with `--features <name>`. In a workspace, select the package with `-p <package>`",
        format_gated_targets(.gated)
    )]
    AllTargetsRequireFeatures { gated: Vec<(String, Vec<String>)> },

    #[error(
        "every C/C++ target in the selected packages requires features that are not enabled ({}). `cabin tidy` analyzes the default feature set. Add the features to `[features].default` to include those targets",
        format_gated_targets(.gated)
    )]
    AllTidyTargetsRequireFeatures { gated: Vec<(String, Vec<String>)> },

    /// A registry dependency's include dir holds a file that a
    /// standard header include would open instead of the standard
    /// header.
    #[error(
        "registry package `{package}` places `{path}` directly in include dir `{include_dir}` of target `{target}`, so `#include <{header}>` in every compile that depends on it would open that file{} instead of the standard header; if the package is meant to replace standard headers, allow it in the workspace root manifest with `[standard-header-shadowing] allow = [\"{package}\"]`",
        if *.case_folded { " on a case-insensitive file system" } else { "" }
    )]
    StandardHeaderShadowing {
        package: String,
        target: String,
        include_dir: Utf8PathBuf,
        path: Utf8PathBuf,
        header: &'static str,
        /// The file's name differs from `header` in letter case.
        case_folded: bool,
    },

    /// GNU tools on Windows can read another name than a registry package
    /// has.
    #[error(
        "target {target:?} of a registry package has a file name, directory or define that is not ASCII, which tools of a GCC-style toolchain can misread on Windows; build for an MSVC target with cl or clang-cl instead"
    )]
    NonAsciiNamesForGnuTools { target: String },

    #[error("target {0:?} has no source files; nothing to build")]
    EmptyTargetSources(String),

    /// A program finds a shared library or a plugin by its file name,
    /// which is made of the target's name.
    #[error(
        "`{target}` would load two files of one name, `{first}` and `{second}`; a process loads a shared library or a plugin by its file name, so rename one of the two targets"
    )]
    SharedLibraryNameCollision {
        target: String,
        first: String,
        second: String,
    },

    #[error(
        "`{target}` is a shared library or a plugin, which a build script and the tools it runs cannot load yet; link a `library` target into what the build machine runs"
    )]
    SharedLibraryOnBuildMachine { target: String },

    #[error(
        "the build directory holds a shared library in {dir}, and a run path cannot name a directory with `:` or `$` in it: programs would not find the library; choose a `--build-dir` without them"
    )]
    RunPathDirectory { dir: Utf8PathBuf },

    #[error(
        "`{target}` cannot be installed: a build script supplies `{supplied}` instead of building it, and what it supplies is not the build's to copy"
    )]
    ExportOfSuppliedLibrary { target: String, supplied: String },

    #[error("source path {path} for target {target:?} is not supported: {reason}")]
    InvalidSourcePath {
        target: String,
        path: Utf8PathBuf,
        reason: String,
    },

    #[error("path {} is not valid UTF-8 and cannot be used in build commands", .0.display())]
    NonUtf8Path(PathBuf),

    /// The selected packages yield no C/C++ target, and none was skipped
    /// for its `required-features`.  The planner reports this only when
    /// the request holds no build script either.
    #[error(
        "selected workspace packages declare no C/C++ targets to build; pick a package with at least one library or executable"
    )]
    EmptySelectedPackages,

    /// The detected toolchain cannot run the commands the backend
    /// emits.  The wrapped error carries the specific missing
    /// capability or unsupported compiler or archiver family.
    #[error(transparent)]
    UnsupportedToolchain(#[from] cabin_core::ToolDetectionError),

    /// The selected tools individually run, but belong to
    /// different command-line dialects (MSVC `cl.exe` / `lib.exe`
    /// vs. GCC/Clang).  Cabin emits one dialect per build, so a
    /// mixed toolchain cannot be driven coherently.
    #[error(
        "selected toolchain mixes MSVC and GCC/Clang tools, which Cabin cannot drive together: {detail}"
    )]
    MixedToolchainDialects { detail: String },

    /// A target carries a source whose extension does not match
    /// any of Cabin's recognized C/C++ extensions.
    #[error(
        "target {target:?} has source `{path}` with an unrecognized extension; supported extensions are .c (C), .m (Objective-C), .cc / .cpp / .cxx / .c++ / .C (C++), .mm (Objective-C++), .cppm / .ccm / .cxxm / .c++m / .ixx (C++ module), .S (GNU assembly), and .asm (MASM)"
    )]
    UnrecognizedSourceExtension { target: String, path: Utf8PathBuf },

    #[error(
        "target {target:?} sets `wrapv`, which covers C and Objective-C sources only, but compiles `{path}`; move the C sources that need it into a target of their own"
    )]
    WrapvOnCxx { target: String, path: Utf8PathBuf },

    #[error("`{target}` uses C++ modules, which this build does not support: {reason}")]
    ModulesUnsupported { target: String, reason: String },

    #[error("`{path}` of `{target}` imports C++ header units. {reason}")]
    HeaderUnitsUnsupported {
        target: String,
        path: Utf8PathBuf,
        reason: &'static str,
    },

    #[error("{compiler} cannot load a header unit through `{path}` because {reason}")]
    HeaderUnitPath {
        path: Utf8PathBuf,
        compiler: &'static str,
        reason: &'static str,
    },

    #[error(
        "cannot find the header `{header}` of a header unit of `{target}` in its include directories or those in `INCLUDE`"
    )]
    HeaderUnitMissing { header: String, target: String },

    #[error("header unit dependency cycle for `{source_path}` ({}). Check `header-units`.", format_cycle(.cycle))]
    HeaderUnitCycle {
        source_path: Utf8PathBuf,
        cycle: Vec<String>,
    },

    #[error(
        "targets sharing the header unit `{path}` with the same compiler settings disagree on its imports. List the same direct imports for this header in each target's `header-units`."
    )]
    HeaderUnitConflict { path: Utf8PathBuf },

    #[error(
        "`{path}` of `{target}` is a C++ module source, which needs C++20 or later; the target compiles as {standard}"
    )]
    ModuleNeedsCxx20 {
        target: String,
        path: Utf8PathBuf,
        standard: &'static str,
    },

    #[error(
        "GCC cannot build C++ modules with the module map {path}; use a build directory and source names without a `?` and, for module interfaces, with ASCII characters only"
    )]
    ModuleMapPath { path: Utf8PathBuf },

    #[error(
        "`{target}` declares a precompiled header, which Cabin forces ahead of each source itself, and its compiles pass `{flag}`, from its own flags or what a dependency supplies; remove that flag (include its header from the precompiled one instead), or the `c-pch`/`cxx-pch` key"
    )]
    PchFlagConflict { target: String, flag: String },

    #[error(
        "with `{flag}`, the compiler loses the macros that the precompiled header `{header}` defines, so the program can be wrong; remove that flag (it can come from the environment, a profile, a dependency or a response file), or pass `--no-pch` to a command that has it"
    )]
    PchLosesMacros { header: Utf8PathBuf, flag: String },

    #[error(
        "the compiler gets `{flag}`, and so another header beside the precompiled header `{header}`, which can make the program wrong; remove that flag (it can come from a response or configuration file) and include its header from the precompiled one instead, or pass `--no-pch` to a command that has it"
    )]
    PchBesideInclude { header: Utf8PathBuf, flag: String },

    /// Cabin takes the flag out of the command of a header unit, but not
    /// out of a file that the command names
    /// ([`crate::saved_temps::validate_header_units`]).
    #[error(
        "Clang reads `-save-temps` from a file that a compiler flag names, and would then compile the header unit `{header}` from a text without its `#pragma once`, so the program can be wrong; remove that flag from the file (Cabin handles one that is not in a file)"
    )]
    HeaderUnitSavesTemps { header: Utf8PathBuf },

    /// Clang would keep the text of two module interfaces under one name,
    /// by which a source that imports both tells them apart
    /// ([`crate::validate_output_paths`]).
    #[error(
        "with `{flag}`, Clang keeps the preprocessed text of two compiles, of `{first}` and `{second}`, in one file, so what imports them can read the wrong one; give the two names that differ before the extension, or remove that flag (it can come from the environment, a profile or a dependency)"
    )]
    SharedInterfaceTemps {
        first: Utf8PathBuf,
        second: Utf8PathBuf,
        flag: String,
    },

    /// A target carries `.c` source(s) but no C compiler is
    /// available.
    #[error(
        "target {target:?} has C source `{path}` but no C compiler is available; set the `CC` environment variable, pass `--cc <path>`, or add `cc = ...` under [toolchain]"
    )]
    MissingCCompiler { target: String, path: Utf8PathBuf },

    /// A target carries a C++ source but no C++ compiler is
    /// available.
    #[error(
        "target {target:?} has C++ source `{path}` but no C++ compiler is available; set the `CXX` environment variable, pass `--cxx <path>`, or add `cxx = ...` under [toolchain]"
    )]
    MissingCxxCompiler { target: String, path: Utf8PathBuf },

    /// A planned compile has no effective language standard: the
    /// target compiles sources of a language neither its
    /// `[target.<name>]` table nor its `[package]` declares a
    /// standard for.  Manifest loading rejects this for the sources a
    /// manifest lists, so this fires for a source a build script
    /// generated, and for packages constructed outside the manifest
    /// parser.
    #[error(
        "target `{target}` compiles {language} sources but no {language} standard is declared; add `{field} = \"<standard>\"` to its `[package]` or `[target.<name>]` table, or opt into a workspace default with `{field} = {{ workspace = true }}`"
    )]
    MissingLanguageStandard {
        target: String,
        language: &'static str,
        field: &'static str,
    },

    /// A planned compile violates a standards rule; see
    /// [`PlannedStandardError`].
    #[error(transparent)]
    PlannedStandard(#[from] PlannedStandardError),
}

verus! {

// Shows Verus the variants of `BuildError`. The type itself is not opted in, because
// Verus cannot verify what thiserror generates for it.
#[cfg(verus_only)]
#[verifier::external_type_specification]
pub struct ExBuildError(BuildError);

} // verus!

/// A problem the planner finds.  Where the `cabin check` rewrite may drop
/// it, the graph records it ([`crate::StandardViolation`]) instead of the
/// plan failing at once.  `validate_planned_standards` surfaces the first
/// survivor as [`BuildError::PlannedStandard`].
#[derive(Debug, PartialEq, Eq)]
#[verus_verify]
pub enum PlannedStandardError {
    /// Two dependencies a target compiles against define one macro
    /// with different values through their `interface-defines`.
    /// `first` and `second` each read `` `NAME=value` from a -> b ``.
    ConflictingInterfaceDefines {
        target: String,
        name: String,
        first: String,
        second: String,
    },

    ObjectiveCUnsupported {
        target: String,
        path: Utf8PathBuf,
    },

    /// An assembly source whose syntax the active toolchain cannot
    /// assemble: GNU `.S` needs GCC/Clang, MASM `.asm` needs `cl.exe`,
    /// which `ml64.exe` comes with.
    AssemblyNeedsToolchain {
        target: String,
        path: Utf8PathBuf,
        syntax: &'static str,
        needs: &'static str,
    },

    /// Only a link combines objects and chooses the C++ runtime.
    StdModuleLink {
        target: String,
        reason: &'static str,
    },

    /// A consuming target's effective implementation standard falls
    /// outside a reachable library-like dependency's interface
    /// requirement for the same language - below its minimum or
    /// above its maximum.  Recorded against the *consumer's* compile,
    /// so a dependency-internal incompatibility never gates a
    /// `cabin check` that only compiles the selected packages' own
    /// translation units.  Boxed: the payload dwarfs the other
    /// variants (`clippy::result_large_err`).
    IncompatibleLanguageStandard(Box<IncompatibleLanguageStandardError>),

    /// An MSVC-dialect compile requests a standard the compiler has no
    /// stable `/std:` flag for.
    StandardUnsupportedOnMsvcDialect {
        target: String,
        language: &'static str,
        standard: &'static str,
    },

    /// An MSVC-dialect compile belongs to a target with
    /// `gnu-extensions = true`.
    /// `cl.exe` has no GNU dialect mode, so the flag cannot be
    /// honored and is never silently ignored.
    GnuExtensionsUnsupportedOnMsvcDialect {
        target: String,
    },

    /// A planned compile carries both a first-class standard
    /// declaration and an explicit `-std=` / `/std:` token in its
    /// manifest-derived flag list.  Boxed to keep the enum small;
    /// `source` keeps the typed conflict reachable on the error
    /// chain so the diagnostic registry can attach its stable code.
    StandardFlagConflict(Box<cabin_core::StandardFlagConflict>),
}

// Written out, since Verus verifies what a derive adds to this type and cannot
// verify what thiserror generates.
impl std::fmt::Display for PlannedStandardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConflictingInterfaceDefines {
                target,
                name,
                first,
                second,
            } => write!(
                f,
                "target {target:?} receives conflicting definitions of `{name}`: {first} and {second}"
            ),
            Self::ObjectiveCUnsupported { target, path } => write!(
                f,
                "target {target:?} has the Objective-C or Objective-C++ source `{path}`, which needs a GCC or Clang driver that supports the language"
            ),
            Self::AssemblyNeedsToolchain {
                target,
                path,
                syntax,
                needs,
            } => write!(
                f,
                "target {target:?} has {syntax} assembly source `{path}`, which needs {needs}; list it in a `[target.'cfg(...)'.sources]` table for the platforms whose toolchain assembles it"
            ),
            Self::StdModuleLink { target, reason } => {
                write!(f, "cannot link target {target:?}: {reason}")
            }
            Self::IncompatibleLanguageStandard(error) => std::fmt::Display::fmt(error, f),
            Self::StandardUnsupportedOnMsvcDialect {
                target,
                language,
                standard,
            } => write!(
                f,
                "target `{target}` requests {language} standard `{standard}`, for which this compiler has no stable MSVC `/std:` flag; use c11, c17, c++14, c++17, c++20 or, with cl 19.52 or later, c++23, or build with a GCC/Clang toolchain"
            ),
            Self::GnuExtensionsUnsupportedOnMsvcDialect { target } => write!(
                f,
                "target `{target}` enables `gnu-extensions`, but this compiler has no GNU dialect mode; remove `gnu-extensions`, set it to `\"if-available\"` if the sources also build without GNU extensions, or build with a GCC/Clang toolchain"
            ),
            Self::StandardFlagConflict(_) => {
                f.write_str("the manifest declares conflicting standard selections")
            }
        }
    }
}

impl std::error::Error for PlannedStandardError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::IncompatibleLanguageStandard(error) => error.source(),
            Self::StandardFlagConflict(conflict) => Some(conflict),
            _ => None,
        }
    }
}

#[verus_verify]
impl Clone for PlannedStandardError {
    #[verus_spec(cloned => ensures cloned == *self)]
    fn clone(&self) -> Self {
        match self {
            Self::ConflictingInterfaceDefines {
                target,
                name,
                first,
                second,
            } => Self::ConflictingInterfaceDefines {
                target: target.clone(),
                name: name.clone(),
                first: first.clone(),
                second: second.clone(),
            },
            Self::ObjectiveCUnsupported { target, path } => Self::ObjectiveCUnsupported {
                target: target.clone(),
                path: path.clone(),
            },
            Self::AssemblyNeedsToolchain {
                target,
                path,
                syntax,
                needs,
            } => Self::AssemblyNeedsToolchain {
                target: target.clone(),
                path: path.clone(),
                syntax,
                needs,
            },
            Self::StdModuleLink { target, reason } => Self::StdModuleLink {
                target: target.clone(),
                reason,
            },
            Self::IncompatibleLanguageStandard(error) => {
                Self::IncompatibleLanguageStandard(error.clone())
            }
            Self::StandardUnsupportedOnMsvcDialect {
                target,
                language,
                standard,
            } => Self::StandardUnsupportedOnMsvcDialect {
                target: target.clone(),
                language,
                standard,
            },
            Self::GnuExtensionsUnsupportedOnMsvcDialect { target } => {
                Self::GnuExtensionsUnsupportedOnMsvcDialect {
                    target: target.clone(),
                }
            }
            Self::StandardFlagConflict(error) => Self::StandardFlagConflict(error.clone()),
        }
    }
}

fn format_cycle(cycle: &[String]) -> String {
    cycle.join(" -> ")
}

fn format_candidates(candidates: &[String]) -> String {
    candidates.join(", ")
}

fn format_feature_list(features: &[String]) -> String {
    features
        .iter()
        .map(|f| format!("{f:?}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Where a gated target's missing `required-features` can be
/// enabled, driving [`BuildError::TargetDepRequiresFeatures`]'s
/// help text.  CLI feature selection only applies to selected root
/// packages, so the actionable fix depends on how the gated
/// package entered the graph - not on which target referenced it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[verus_verify]
pub enum FeatureGateFix {
    /// The gated package is a selected root: `--features` /
    /// `[features].default` apply to it directly.
    RootSelection,
    /// The gated package is reached through the consumer's normal
    /// `[dependencies]` edge: request the features there.
    DependencyEdge,
    /// The gated package is reached through the consumer's
    /// activated `[dev-dependencies]` edge: request the features
    /// there, never by promoting the dep to `[dependencies]`.
    DevDependencyEdge,
    /// The gate sits inside a dependency package (an ungated dep
    /// target pulls a gated sibling): the enabling edge belongs to
    /// whichever package depends on it, upstream of the reported
    /// consumer.
    UpstreamEdge,
}

fn format_dep_feature_help(dep_package: &str, missing: &[String], fix: FeatureGateFix) -> String {
    let features = missing
        .iter()
        .map(|f| format!("{f:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    match fix {
        FeatureGateFix::RootSelection => format!(
            "enable them with `--features {}` or add them to `[features].default`",
            missing.join(",")
        ),
        FeatureGateFix::DependencyEdge => format!(
            "request them on the dependency edge, e.g. `{dep_package} = {{ version = \"...\", features = [{features}] }}` under `[dependencies]`"
        ),
        FeatureGateFix::DevDependencyEdge => format!(
            "request them on the dependency edge, e.g. `{dep_package} = {{ version = \"...\", features = [{features}] }}` under `[dev-dependencies]`"
        ),
        FeatureGateFix::UpstreamEdge => format!(
            "request them on the dependency edge that makes {dep_package:?} available, e.g. `{dep_package} = {{ version = \"...\", features = [{features}] }}` in the depending package's manifest"
        ),
    }
}

/// The fix for [`BuildError::OptionalDependencyNotEnabled`].  `feature`
/// is a feature of `package` that enables `dep`, and `flags` whether
/// the command line's feature flags select it.
pub(crate) fn optional_dep_fix(
    dep: &str,
    package: &str,
    feature: Option<&str>,
    flags: bool,
) -> String {
    let Some(feature) = feature else {
        return format!(
            "no feature of {package:?} enables it: declare one that lists `dep:{dep}` and name it in the target's `required-features`, or, if the target always needs `{dep}`, remove `optional = true` from the dependency"
        );
    };
    let enable = if flags {
        format!(
            "enable it with `--features {feature}` where the command takes feature flags, or list `{feature}` in `[features] default`"
        )
    } else {
        format!(
            "list `{feature}` in the `[features] default` of {package:?}, or request it on a dependency entry that reaches {package:?}, e.g. `features = [{feature:?}]`"
        )
    };
    format!(
        "{enable}, or add `{feature}` to the target's `required-features` so it is built only with that feature; if the target always needs `{dep}`, remove `optional = true` from the dependency (a `dep:{dep}` feature entry needs an optional `{dep}`)"
    )
}

fn format_gated_targets(gated: &[(String, Vec<String>)]) -> String {
    gated
        .iter()
        .map(|(target, missing)| format!("`{target}` requires [{}]", format_feature_list(missing)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Payload of [`PlannedStandardError::IncompatibleLanguageStandard`].
#[derive(Debug, PartialEq, Eq)]
#[verus_verify]
pub struct IncompatibleLanguageStandardError {
    pub consumer: String,
    pub dependency: String,
    pub language: &'static str,
    pub consumer_standard: &'static str,
    /// Rendered accepted range (`c++17 or newer`, `c++11..c++20`).
    pub required: String,
    pub kind: crate::InterfaceViolationKind,
    pub requirement_source: &'static str,
}

// Written out, since Verus verifies what a derive adds to this type and cannot
// verify what thiserror generates.
impl std::fmt::Display for IncompatibleLanguageStandardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            consumer,
            dependency,
            language,
            consumer_standard,
            required,
            kind,
            requirement_source,
        } = self;
        write!(
            f,
            "target `{consumer}` compiles {language} as `{consumer_standard}`, but its dependency `{dependency}` accepts {language} consumers at `{required}` for its public interface (from {requirement_source}); {}",
            interface_remedy(consumer, language, *kind)
        )
    }
}

impl std::error::Error for IncompatibleLanguageStandardError {}

#[verus_verify]
impl Clone for IncompatibleLanguageStandardError {
    #[verus_spec(cloned => ensures cloned == *self)]
    fn clone(&self) -> Self {
        Self {
            consumer: self.consumer.clone(),
            dependency: self.dependency.clone(),
            required: self.required.clone(),
            ..*self
        }
    }
}

fn interface_remedy(consumer: &str, language: &str, kind: crate::InterfaceViolationKind) -> String {
    match kind {
        crate::InterfaceViolationKind::BelowMinimum { min } => format!(
            "raise `{consumer}`'s {language} standard to at least `{min}`, or lower the dependency's interface minimum if its public headers permit"
        ),
        crate::InterfaceViolationKind::AboveMaximum { max } => format!(
            "lower `{consumer}`'s {language} standard to at most `{max}`, or raise the dependency's interface maximum once its public headers support newer standards"
        ),
    }
}
