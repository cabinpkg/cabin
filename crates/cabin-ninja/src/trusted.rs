//! External error payloads, conversion to a native path and the
//! derived `clone` of a compile. The writer chooses the error variant.

use std::path::PathBuf;

use cabin_driver::CompileAction;
use vstd::prelude::*;

verus! {

// I/O and serialization failures originate outside the verified writer.
// The proofs never inspect these payloads.
#[cfg(verus_only)]
#[verifier::external_type_specification]
#[verifier::external_body]
pub struct ExIoError(std::io::Error);

#[cfg(verus_only)]
#[verifier::external_type_specification]
#[verifier::external_body]
pub struct ExJsonError(serde_json::Error);

/// The native spelling in a path diagnostic is up to `std`.
#[verifier::external_body]
pub fn diagnostic_path(path: &str) -> PathBuf {
    PathBuf::from(path)
}

/// `compile`, reporting what it includes through `/showIncludes`.
/// Assumed of `CompileAction`'s derived `clone`: the copy has every
/// field of the original.
#[verifier::external_body]
pub fn show_includes(compile: &CompileAction) -> (shown: CompileAction)
    ensures
        shown == (CompileAction { clang_depfile: false, ..*compile }),
{
    CompileAction { clang_depfile: false, ..compile.clone() }
}

} // verus!
