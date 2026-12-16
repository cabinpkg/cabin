//! What the proofs in [`crate::gc`] and [`crate::check`] assume of
//! `std` and `camino`.  Verus runs with `--no-cheating`, so an
//! assumption anywhere else in the crate fails verification, and
//! nothing here may refer to the rest of the crate.
//!
//! The case folding itself is not modeled: `lowercase` is an opaque
//! function of the characters, and [`fold`] computes it.  Nor is which
//! objects a check selects: [`is_selected`] answers one way for one
//! object and one list of directories.

#[cfg(verus_only)]
use std::path::Path;
use std::path::PathBuf;

#[cfg(verus_only)]
use cabin_driver::path_text;
use camino::Utf8PathBuf;
use vstd::prelude::*;

verus! {

#[cfg(verus_only)]
#[verifier::external_type_specification]
#[verifier::external_body]
pub struct ExPathBuf(PathBuf);

// `PathBuf`'s `Deref` target, which Verus must know to accept the
// `DerefMut` beside it.
#[cfg(verus_only)]
#[verifier::external_type_specification]
#[verifier::external_body]
pub struct ExPath(Path);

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

/// What [`is_selected`] answers.
pub uninterp spec fn selected(object: Utf8PathBuf, dirs: Seq<PathBuf>) -> bool;

/// Whether `object` is under one of `dirs`, compared by components.
///
/// Assumed: the answer depends on nothing but the two.
#[verifier::external_body]
pub fn is_selected(object: &Utf8PathBuf, dirs: &[PathBuf]) -> (chosen: bool)
    ensures
        chosen == selected(*object, dirs@),
{
    dirs.iter().any(|dir| object.as_std_path().starts_with(dir))
}

/// The path `text` spells.
///
/// Assumed: a path made from a text has that text.
#[verifier::external_body]
pub fn path_from(text: String) -> (path: Utf8PathBuf)
    ensures
        path_text(path) == text@,
{
    Utf8PathBuf::from(text)
}

} // verus!
