//! What the proofs in [`crate::gc`], [`crate::check`] and [`crate::planner`] assume of
//! `std`, `camino` and `cabin-core`.  Verus runs with `--no-cheating`, so an
//! assumption anywhere else in the crate fails verification, and
//! nothing here may refer to the rest of the crate.
//!
//! The case folding itself is not modeled: `lowercase` is an opaque
//! function of the characters, and [`fold`] computes it. Path components
//! are opaque too. The standard library compares whole components.

#[cfg(verus_only)]
use std::path::Path;
use std::path::PathBuf;

#[cfg(verus_only)]
use cabin_driver::path_text;
use camino::{Utf8Path, Utf8PathBuf};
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

// A check keeps or drops this diagnostic whole. None of its fields
// influence which compiles stay.
#[cfg(verus_only)]
#[verifier::external_type_specification]
#[verifier::external_body]
pub struct ExStandardFlagConflict(cabin_core::StandardFlagConflict);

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

/// Keys for equality of `std::path::Component` on the host, in order.
/// A directory need not be UTF-8. An object's spelling always is.
pub uninterp spec fn dir_components(dir: PathBuf) -> Seq<int>;

/// The same component keys for the UTF-8 object path spelled by `text`.
pub uninterp spec fn components(text: Seq<char>) -> Seq<int>;

/// `Path::starts_with` compares the two component iterators, with no
/// filesystem lookup. Camino exposes the same path via `as_std_path`.
#[verifier::external_body]
pub fn starts_with(object: &Utf8PathBuf, dir: &PathBuf) -> (matches: bool)
    ensures
        matches == dir_components(*dir).is_prefix_of(components(path_text(*object))),
{
    object.as_std_path().starts_with(dir)
}

/// Camino borrows the same immutable UTF-8 path without changing its spelling.
pub uninterp spec fn borrowed(path: &Utf8PathBuf) -> &Utf8Path;

pub assume_specification[ Utf8PathBuf::as_path ](path: &Utf8PathBuf) -> (p: &Utf8Path)
    ensures
        p == borrowed(path),
;

/// The spelling returned by the host's `Path::join`. No assumption
/// about normalization or whether the second path is relative.
pub uninterp spec fn joined_text(dir: &Utf8Path, path: Utf8PathBuf) -> Seq<char>;

/// Camino delegates to `Path::join` on these two immutable inputs.
#[verifier::external_body]
pub fn join(dir: &Utf8Path, path: &Utf8PathBuf) -> (result: Utf8PathBuf)
    ensures
        path_text(result) == joined_text(dir, *path),
{
    dir.join(path)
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
