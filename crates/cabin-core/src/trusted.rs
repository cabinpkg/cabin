//! The shared opaque Camino path types and the stability of an extension
//! read on the same path. Verus needs one specification per type, including
//! both the owned path and its `Deref` target. Nothing in this trusted
//! module may refer to the rest of the crate.

use camino::{Utf8Path, Utf8PathBuf};
use vstd::prelude::*;

verus! {

#[verifier::external_type_specification]
#[verifier::external_body]
pub struct ExUtf8Path(Utf8Path);

#[verifier::external_type_specification]
#[verifier::external_body]
pub struct ExUtf8PathBuf(Utf8PathBuf);

/// Camino delegates to `Path::extension` on the same immutable
/// path. Only the stability of that observation is assumed.
pub uninterp spec fn extension(path: &Utf8Path) -> Option<Seq<char>>;

pub assume_specification[ Utf8Path::extension ](path: &Utf8Path) -> (ext: Option<&str>)
    ensures
        ext.deep_view() == extension(path),
;

} // verus!
