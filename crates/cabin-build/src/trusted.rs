//! What the proofs in [`crate::gc`] assume of `std`.  Verus runs with
//! `--no-cheating`, so an assumption anywhere else in the crate fails
//! verification, and nothing here may refer to the rest of the crate.
//!
//! The case folding itself is not modeled: `lowercase` is an opaque
//! function of the characters, and [`fold`] computes it.

use vstd::prelude::*;

verus! {

/// The characters of `text.to_lowercase()`.
pub uninterp spec fn lowercase(text: Seq<char>) -> Seq<char>;

/// `text.to_lowercase()`: one value for one input.
#[verifier::external_body]
pub fn fold(text: &str) -> (folded: String)
    ensures
        folded@ == lowercase(text@),
{
    text.to_lowercase()
}

} // verus!
