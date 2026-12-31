//! Ninja serialization backend for Cabin.
//!
//! This crate consumes a [`cabin_build::BuildGraph`] and writes:
//!
//! - `build.ninja` describing the same actions in Ninja's syntax;
//! - `compile_commands.json`, the Clang JSON Compilation Database.
//!
//! It also reads back what a build writes: the GCC-style depfiles that
//! Ninja's own parser would misread (see [`depfile`]), and the module
//! scans that [`collate_modules`] turns into the dyndep file and the
//! module maps of the compiles.
//!
//! Ninja-specific concerns (rule layout, escaping, depfile wiring) live
//! here.  The build planner stays Ninja-agnostic.

#[cfg_attr(verus_only, verus::untrusted)]
mod collate;
pub mod compile_commands;
#[cfg_attr(verus_only, verus::untrusted)]
pub mod depfile;
#[vstd::prelude::verus_verify]
mod dyndep;
#[cfg_attr(verus_only, verus::untrusted)]
pub mod error;
#[vstd::prelude::verus_verify]
mod escape;
#[vstd::prelude::verus_verify]
mod join;
#[cfg(verus_only)]
#[cfg_attr(verus_only, verus::untrusted)]
mod lexer_model;
#[cfg(verus_only)]
#[cfg_attr(verus_only, verus::untrusted)]
mod manifest_model;
#[vstd::prelude::verus_verify]
mod reads;
#[vstd::prelude::verus_verify]
mod statement;
#[cfg_attr(verus_only, verus::trusted)]
mod trusted;
#[cfg_attr(verus_only, verus::untrusted)]
pub mod writer;

pub use collate::{CollateError, CollatedModule, collate_modules, read_modules};
pub use compile_commands::write_compile_commands;
pub use depfile::msvc_deps_report;
pub use error::NinjaError;
pub use writer::{write_build_ninja, write_empty_header};
