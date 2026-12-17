//! Shared opaque types and the stability of a path extension read.
//! Nothing in this trusted module may refer to the rest of the crate.

use camino::{Utf8Path, Utf8PathBuf};
use vstd::prelude::*;

verus! {

#[verifier::external_type_specification]
#[verifier::external_body]
pub struct ExUtf8Path(Utf8Path);

#[verifier::external_type_specification]
#[verifier::external_body]
pub struct ExUtf8PathBuf(Utf8PathBuf);

/// A dependency carries its version requirement through platform
/// selection. No parsing, comparison or matching behavior is assumed.
#[verifier::external_type_specification]
#[verifier::external_body]
pub struct ExVersionReq(semver::VersionReq);

/// Camino delegates to `Path::extension` on the same immutable
/// path. Only the stability of that observation is assumed.
pub uninterp spec fn extension(path: &Utf8Path) -> Option<Seq<char>>;

pub assume_specification[ Utf8Path::extension ](path: &Utf8Path) -> (ext: Option<&str>)
    ensures
        ext.deep_view() == extension(path),
;

} // verus!
