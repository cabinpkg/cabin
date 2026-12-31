//! Stable internal data model for Cabin.
//!
//! This crate defines the validated, format-agnostic types that the rest of
//! the workspace builds on.  Manifest parsing, the CLI, and the build
//! graph all consume the same `Package` value, so changes here ripple
//! everywhere - keep this surface small.
//!
//! Crate boundaries:
//! - this crate must not depend on `clap`, `toml`, or any raw manifest
//!   structs;
//! - manifest-shaped serde structs live in `cabin-manifest`;
//! - CLI dispatch lives in `cabin`.

pub mod build_flags;
pub mod build_jobs;
pub mod byte_size;
pub mod checksum;
pub mod compiler;
pub mod compiler_wrapper;
pub mod condition;
pub mod config;
pub mod config_source;
pub mod display;
pub mod error;
pub mod experimental;
pub mod hash;
pub mod index_standards;
pub mod language_standard;
pub mod license;
pub mod model;
pub mod patch;
pub mod process;
pub mod profile;
pub mod registry;
pub mod source_language;
pub mod source_replacement;
pub mod standard_compatibility;
pub mod table;
pub mod term_color;
pub mod term_text;
pub mod term_verbosity;
pub mod toolchain;
#[cfg(verus_only)]
#[verus::trusted]
mod trusted;
pub mod upstream;
pub mod userinfo;
pub mod version_req;

pub use build_flags::{
    BuildFlagsValidationError, ConditionalProfileFlags, ProfileFlags, ProfileSettings,
    ResolvedProfileFlags, macro_name, resolve_build_flags,
};
pub use build_jobs::{BuildJobs, BuildJobsParseError};
pub use byte_size::{ByteSizeParseError, parse_byte_size};
pub use checksum::{Checksum, ChecksumError};
pub use compiler::{
    ArchiverCapabilities, ArchiverIdentity, ArchiverKind, Capability, CapabilitySource,
    CompilerCapabilities, CompilerIdentity, CompilerKind, CompilerVersion, ToolDetection,
    ToolDetectionError, ToolchainDetectionReport, c_standard_capability, cxx_standard_capability,
    derive_ar_capabilities, derive_cxx_capabilities, parse_ar_version_output,
    parse_cxx_version_output, standard_support_detail, validate_ar_for_backend,
    validate_c_standards, validate_cc_for_backend, validate_cxx_for_backend,
    validate_cxx_standards, validate_fp_contract_off,
};
pub use compiler_wrapper::{
    CompilerWrapperIdentity, CompilerWrapperKind, CompilerWrapperParseError,
    CompilerWrapperRequest, CompilerWrapperSource, CompilerWrapperSummary, ResolvedCompilerWrapper,
};
pub use condition::{
    CompilerSlot, Condition, ConditionContext, ConditionKey, ConditionParseError, TargetPlatform,
    TargetTripleError,
};
pub use config::{
    BuildConfiguration, BuildConfigurationInput, DEFAULT_FEATURE_KEY, FeatureEntry, Features,
    InvalidFeatureEntryKind, SelectionRequest, ToolchainSummary,
};
pub use config_source::ConfigValueSource;
pub use display::PackageDisplay;
pub use error::ValidationError;
pub use experimental::{ExperimentalFeature, ExperimentalFeatures, UnknownExperimentalFeature};
pub use index_standards::{StandardsMetadata, TargetStandards};
pub use language_standard::{
    CStandard, CxxStandard, GnuExtensions, InterfaceRequirement, InterfaceStandard,
    InterfaceStandardContradiction, InterfaceStandardSource, LanguageStandard,
    LanguageStandardParseError, LanguageStandardSettings, LanguageStandardSource,
    LanguageStandardsSummary, ResolvedLanguageStandards, ResolvedStandard, StandardDeclaration,
    StandardFlagConflict, StandardLevel, StandardRequirement, TargetStandardsSummary,
    WorkspaceStandardDefaults, effective_c, effective_cxx, effective_gnu_extensions,
    find_interface_standard_contradictions, find_standard_flag_conflicts, imposes_requirement,
    interface_c, interface_cxx, parse_interface_c, parse_interface_cxx, resolve_language_standards,
};
pub use license::{LicenseError, LicenseExpression};
pub use model::{
    ConditionalInterfaceDefines, ConditionalSources, Dependency, DependencyKind, DependencySource,
    FpContract, InheritedPackageFields, InstructionSet, Package, PackageConfigInput, PackageName,
    PrecompiledHeaders, Target, TargetDep, TargetKind, TargetName, WorkspaceDependencies,
    WorkspaceDependency, WorkspacePackage, is_path_safe_name, is_valid_interface_define,
    is_valid_package_base_name, is_valid_package_scope, merge_names, validate_links_identity,
};
pub use patch::{
    PatchManifestSettings, PatchProvenance, PatchSource, PatchSourceKind, PatchValidationError,
};
pub use process::{ExitStatusKind, exit_status_kind};
pub use profile::{
    BuiltinProfile, InvalidProfileName, OptLevel, ProfileDefaults, ProfileDefinition, ProfileName,
    ProfileResolutionError, ProfileSelection, ProfileSource, ResolvedProfile,
    available_profile_names, resolve_profile,
};
pub use source_language::{
    AssemblySyntax, MODULE_EXTENSIONS, SourceLanguage, classify_assembly, classify_source,
    is_module_source, is_objective_cxx, link_driver_language,
};
pub use source_replacement::{
    SourceLocator, SourceReplacementEntry, SourceReplacementError, SourceReplacementResolution,
    SourceReplacementSettings,
};
pub use standard_compatibility::{
    BoundedRange, IncompatibleStandards, Requirement, UnknownIncompatibleStandards,
};
pub use term_color::{ColorChoice, ColorEnvError, InvalidColorChoice};
pub use term_text::{
    escape_control_chars, escape_control_chars_keeping_lines, escape_json_for_terminal,
};
pub use term_verbosity::{InvalidVerbosityCombination, Verbosity, VerbosityEnvError};
pub use toolchain::{
    ConditionalToolchainDecl, ResolvedTool, ResolvedToolchain, Sysroot, ToolKind, ToolSelection,
    ToolSource, ToolSpec, ToolchainDecl, ToolchainResolutionError, ToolchainSelection,
    ToolchainSettings,
};
pub use upstream::{
    MAX_COPY_STEPS, MAX_EMPTY_FILES, MAX_PATCH_BYTES, MAX_PATCH_FILES, MAX_URL_BYTES, UpstreamCopy,
    UpstreamError, UpstreamFormat, UpstreamProvenance,
};
pub use userinfo::{
    hide_credentials, hide_credentials_in_message, hide_credentials_in_value, redact_userinfo,
    url_contains_credentials,
};

/// Implements Serde's traits for a type through the functions that its derive
/// makes with `#[serde(remote = "Type")]`. The type must derive each trait
/// named here: without the derive's function, the implementation calls itself.
///
/// Verus would verify the trait implementations that Serde's derive adds to a
/// verified type, but it does not know Serde's traits. These implementations
/// are ordinary code outside the proofs, which verified code cannot call. So
/// nothing checks a `verifier::type_invariant` on what `Deserialize` makes.
#[macro_export]
macro_rules! impl_serde {
    (Serialize for $type:ident) => {
        impl ::serde::Serialize for $type {
            fn serialize<S: ::serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                Self::serialize(self, serializer)
            }
        }
    };
    (Deserialize for $type:ident) => {
        impl<'de> ::serde::Deserialize<'de> for $type {
            fn deserialize<D: ::serde::Deserializer<'de>>(
                deserializer: D,
            ) -> Result<Self, D::Error> {
                Self::deserialize(deserializer)
            }
        }
    };
    (Serialize, Deserialize for $type:ident) => {
        $crate::impl_serde!(Serialize for $type);
        $crate::impl_serde!(Deserialize for $type);
    };
}
