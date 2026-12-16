//! What the proofs in [`crate::escape`] assume of the code they do not
//! check: the error type and the functions that build its values.  Verus
//! runs with `--no-cheating`, so an assumption anywhere else in the crate
//! fails verification, and nothing here may refer to the rest of the
//! crate.
//!
//! An error is opaque: the proofs learn of it only that the function
//! returned `Err`, which is what the theorems say.

use std::path::PathBuf;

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

} // verus!
