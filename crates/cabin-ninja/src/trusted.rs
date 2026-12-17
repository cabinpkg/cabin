//! What the proofs in this crate assume of the code they do not
//! check: the error type, the functions that build its values, and the
//! derived `clone` of a compile.  Verus runs with `--no-cheating`, so an
//! assumption anywhere else in the crate fails verification, and
//! nothing here may refer to the rest of the crate.
//!
//! An error is opaque: the proofs learn of it only that the function
//! returned `Err`, which is what the theorems say.
//!
//! The module-read contents are conditional on `tables_sound` in
//! `reads`. The caller relies on lawful `String` ordering and on
//! Serde building each imported map by `BTreeMap::new` and `insert`.
//! The proof leaves both premises explicit.

use std::path::PathBuf;

use cabin_driver::{CompileAction, Unlowerable};
use vstd::prelude::*;

use crate::error::NinjaError;

verus! {

#[cfg(verus_only)]
#[verifier::external_type_specification]
#[verifier::external_body]
pub struct ExNinjaError(NinjaError);

/// [`NinjaError::PathHasNewline`] for `path`.
#[verifier::external_body]
pub fn path_unrepresentable(path: &str) -> NinjaError {
    NinjaError::PathHasNewline(PathBuf::from(path))
}

/// [`NinjaError::EmptyPath`].
#[verifier::external_body]
pub fn empty_path() -> NinjaError {
    NinjaError::EmptyPath
}

/// [`NinjaError::DyndepPathHasPipe`] for `path`.
#[verifier::external_body]
pub fn dyndep_path_has_pipe(path: &str) -> NinjaError {
    NinjaError::DyndepPathHasPipe(PathBuf::from(path))
}

/// [`NinjaError::UnquotableArgument`] for `arg`.
#[verifier::external_body]
pub fn unquotable_argument(arg: &str) -> NinjaError {
    NinjaError::UnquotableArgument(arg.to_owned())
}

/// [`NinjaError::ValueHasNewline`] for `value`.
#[verifier::external_body]
pub fn value_unrepresentable(value: &str) -> NinjaError {
    NinjaError::ValueHasNewline(value.to_owned())
}

/// [`NinjaError::Unlowerable`] for `reason`.
#[verifier::external_body]
pub fn unlowerable(reason: Unlowerable) -> NinjaError {
    NinjaError::Unlowerable(reason)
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
