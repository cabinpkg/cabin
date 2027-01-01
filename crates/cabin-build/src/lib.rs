//! Backend-independent build planning for Cabin, and the build
//! directory the plan writes to.
//!
//! [`planner`] turns a workspace package graph plus a resolved C/C++
//! toolchain into a [`BuildGraph`]: compile, assemble, archive, and link
//! actions plus the metadata needed to write a Clang-style compilation
//! database.
//! The graph is backend-agnostic: `cabin-ninja` serializes it as
//! `build.ninja` + `compile_commands.json`.  [`check`] rewrites it for
//! `cabin check`, and [`validate`] refuses a toolchain that cannot run it.
//!
//! [`layout`] names the paths of the build directory, [`owner`] claims
//! it, and [`clean`] and [`gc`] remove from it.  [`link_diagnostics`]
//! explains a failed build from its output.

#![allow(
    clippy::too_many_lines,
    // Remaining hits are `field: Default::default()` in test graph
    // fixtures, where clippy's typed-default suggestion is MaybeIncorrect.
    clippy::default_trait_access
)]

#[vstd::prelude::verus_verify]
pub mod check;
pub mod clean;
#[cfg_attr(verus_only, verus::untrusted)]
pub mod error;
#[cfg_attr(verus_only, verus::untrusted)]
pub mod forced_includes;
pub mod gc;
#[cfg_attr(verus_only, verus::untrusted)]
pub mod graph;
pub mod layout;
pub mod link_diagnostics;
pub mod module_tables;
pub mod owner;
pub mod planner;
#[cfg_attr(verus_only, verus::untrusted)]
pub mod response_files;
#[cfg_attr(verus_only, verus::untrusted)]
pub mod saved_temps;
#[cfg_attr(verus_only, verus::untrusted)]
pub mod standard_compat;
#[cfg(test)]
mod test_graph;
#[cfg_attr(verus_only, verus::trusted)]
mod trusted;
#[cfg_attr(verus_only, verus::untrusted)]
pub mod validate;

// The toolchain-independent build IR and its dialect selector live in
// `cabin-driver`; re-export the pieces that appear in this crate's
// public surface (`BuildGraph`, `PlanRequest`) so consumers keep one
// import path.  The lowering itself (`cabin_driver::lower`) is a
// backend concern, consumed directly by `cabin-ninja`.
pub use cabin_driver::{
    ArchiveAction, BuildAction, CompileAction, CompileArguments, CompileMode, Dialect, LinkAction,
    ModuleFormat,
};
pub use check::into_check_graph;
pub use error::{BuildError, FeatureGateFix, PlannedStandardError};
pub use graph::{
    BuildGraph, CompileCommand, InterfaceViolationKind, LibraryExport, ModuleExport, PchNote,
    StandardViolation,
};
pub use planner::{
    BuildScript, BuildScriptInputs, BuildScriptOutput, ManifestTargetSelector, PlanRequest, Probes,
    SystemTargetInterface, build_script_inputs, libraries_left_to_build_scripts, plan,
    planned_packages, select_all_targets, select_build_dependency_targets, select_targets_of_kind,
    selector_required_features_met,
};
pub use standard_compat::{
    ClashingBound, DeclScope, DeclSite, EdgeRequirement, RequirementOrigin, StandardCompatViolation,
};
pub use validate::{
    RequestedStandards, clang_cl_languages, declares_c_sources, gcc_languages,
    msvc_external_includes_supported, pch_formats, requested_standards_of,
    validate_compile_standards, validate_output_paths, validate_planned_standards,
    validate_toolchain_for_backend, validate_toolchain_standards,
};
