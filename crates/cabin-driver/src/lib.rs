//! Compiler-dialect drivers for Cabin's build backend.
//!
//! Cabin's planner ([`cabin_build`](../cabin_build/index.html))
//! produces a *toolchain-independent* semantic IR - a list of
//! [`BuildAction`]s describing what to compile, assemble, archive, and link,
//! with no compiler flags spelled out.  This crate is the single
//! boundary where that intent becomes a concrete command line.
//!
//! A [`Dialect`] names a compiler command-line family.  Two are
//! supported:
//!
//! - [`Dialect::GnuLike`] - the GCC / Clang driver (`-std=c++17`,
//!   `-O2`, `-D` / `-I` / `-isystem` / `-c` / `-o`, `-MD -MF`
//!   depfiles).
//! - [`Dialect::Msvc`] - the Microsoft `cl.exe` / `lib.exe` driver
//!   (`/std:c++17`, `/O2`, `/D` / `/I` / `/external:I` / `-c` /
//!   `/Fo`, `/showIncludes` dependency tracking).
//!
//! The dialect owns every platform- and toolchain-specific
//! decision: how artifacts are named ([`Dialect::object_extension`],
//! [`Dialect::static_library_name`], [`Dialect::executable_name`]),
//! how Ninja discovers header dependencies ([`Dialect::ninja_deps`]),
//! how its tools read a response file
//! ([`Dialect::response_file_args`]), and how each [`BuildAction`]
//! is spelled ([`lower()`]).  The planner
//! and the Ninja writer stay dialect-agnostic: they ask the dialect.
//!
//! Everything here is pure, deterministic, and free of I/O, so both
//! dialects are unit-testable on any host.
//!
//! [`BuildAction::products_for`] lists the files a command produces.
//! [`output_conflict`] checks the paths reserved by the plan.
//! [`garbled_by_clang_cl`] finds a link that must not run.
//! Verus proves the first two, the decision of the third, and that
//! [`lower()`] puts only an action's own products on its Ninja edge
//! (`cargo verify`).

#[cfg_attr(verus_only, verus::untrusted)]
pub mod action;
#[cfg(verus_only)]
#[cfg_attr(verus_only, verus::untrusted)]
pub mod argv_model;
#[cfg_attr(verus_only, verus::untrusted)]
pub mod clang_cl_link;
#[vstd::prelude::verus_verify]
pub mod conflict;
#[cfg_attr(verus_only, verus::untrusted)]
pub mod dialect;
#[vstd::prelude::verus_verify]
pub mod flag_files;
#[cfg(verus_only)]
#[cfg_attr(verus_only, verus::untrusted)]
pub mod gnu_model;
#[cfg_attr(verus_only, verus::untrusted)]
pub mod lower;
#[cfg_attr(verus_only, verus::untrusted)]
pub mod products;
#[vstd::prelude::verus_verify]
pub mod std_module;
#[cfg_attr(verus_only, verus::trusted)]
mod trusted;

pub use action::{
    ArchiveAction, AssembleAction, BuildAction, CollateAction, CollateUnit, CompileAction,
    CompileArguments, CompileMode, HeaderMap, LinkAction, LinkOutput, ModuleCompile, ModuleFormat,
    ModuleSupport, PchFormat, PchUse, PrecompiledHeader, SharedLibraryFormat,
};
pub use clang_cl_link::garbled_by_clang_cl;
pub use conflict::{OutputConflict, output_conflict};
pub use dialect::{Dialect, NinjaDeps, join_args, windows_quote_arg};
pub use flag_files::{flag_files, search_dirs};
pub use lower::{
    LoweredAction, LoweredActionKind, Unlowerable, compile_argv, lower, rescan_command,
};
#[cfg(verus_only)]
pub use trusted::{file_stem, path_text, same_path, sibling};
pub use trusted::{path_str, with_file_name};
