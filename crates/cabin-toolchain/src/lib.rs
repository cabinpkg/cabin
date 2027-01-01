//! Toolchain detection helpers used by the Cabin build pipeline.
//!
//! This crate owns toolchain resolution, subprocess-based tool detection,
//! sysroot selection, MSVC environment discovery, checks that the detected
//! compilers build for the requested platform, compile/link/run probes,
//! compiler-wrapper resolution, and Ninja lookup. It does not parse
//! manifests or write build plans;
//! downstream crates consume the typed resolved values and detection reports
//! exposed here.

pub mod detect;
pub mod error;
mod modules;
pub mod msvc;
pub mod ninja;
mod path_search;
pub mod probe;
pub mod resolve;
mod std_module;
pub mod sysroot;
pub mod target;
pub mod wrapper;

pub use detect::{
    DetectionError as ToolchainDetectionFailure, ProcessRunner, RunError, RunOutput, ToolRunner,
    detect_toolchain,
};
pub use error::ToolchainError;
pub use modules::{
    gcc_include_dirs, module_support, msvc_include_dirs, reported_flags, tidy_module_support,
    validate_module_scanner,
};
pub use msvc::{msvc_environment, msvc_tool_path, path_is_discovered_msvc_cl};
pub use ninja::{locate_ninja, ninja_reads_as_written};
pub use path_search::is_path_lookup_name;
pub use probe::{
    Answer, Check, Execution, ProbeError, ProbeRequest, ProbeRunner, ProbeToolchain, Step, probe,
};
pub use resolve::{
    ConfigToolEntry, ConfigToolchainLayer, Inputs as ResolveInputs, resolve_toolchain,
};
pub use std_module::{needs_module_probe, standard_module, standard_runtime};
pub use sysroot::{
    SysrootDialectError, build_script_toolchain, detect_toolchain_and_apple_sdk, explicit_sysroot,
};
pub use target::{
    BuildMachineToolchainError, CompilerTargetError, CompilerTargets, check_build_machine_beside,
    check_build_machine_compilers, check_compiler_targets,
};
pub use wrapper::{
    CompilerWrapperResolutionError, ConfigWrapperLayer, WrapperInputs, detect_compiler_wrapper,
    resolve_compiler_wrapper,
};
