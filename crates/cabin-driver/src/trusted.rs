//! What this crate's proofs assume of the code they do not check: the
//! types and functions of `std`, `camino`, and `cabin-core` that the
//! verified code uses.  Verus runs with `--no-cheating`, so an
//! assumption anywhere else in the crate fails verification, and
//! nothing here may refer to the rest of the crate.
//!
//! Every assumption has the same shape: the function returns one value
//! for one input.  Only [`cmp_bytes`] and a path's `clone` say which
//! value, and [`lowercase_bytes`] that its bytes are a text's UTF-8.

use std::cmp::Ordering;

#[cfg(verus_only)]
use cabin_core::SourceLanguage;
use cabin_core::{InstructionSet, LanguageStandard, OptLevel, Sysroot};
#[cfg(verus_only)]
use camino::Utf8Path;
use camino::Utf8PathBuf;
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::utf8::encode_utf8;

verus! {

// Types defined elsewhere.  A path is opaque: the proofs learn of it
// only what the functions below return.

#[cfg(verus_only)]
#[verifier::external_type_specification]
#[verifier::external_body]
pub struct ExUtf8PathBuf(Utf8PathBuf);

// `Utf8PathBuf`'s `Deref` target, which Verus must know to accept the
// `DerefMut` beside it.
#[cfg(verus_only)]
#[verifier::external_type_specification]
#[verifier::external_body]
pub struct ExUtf8Path(Utf8Path);

#[cfg(verus_only)]
#[verifier::external_type_specification]
#[verifier::external_body]
pub struct ExLanguageStandard(LanguageStandard);

#[cfg(verus_only)]
#[verifier::external_type_specification]
pub struct ExSourceLanguage(SourceLanguage);

#[cfg(verus_only)]
#[verifier::external_type_specification]
#[verifier::external_body]
pub struct ExSysroot(Sysroot);

#[cfg(verus_only)]
#[verifier::external_type_specification]
pub struct ExOptLevel(OptLevel);

#[cfg(verus_only)]
#[verifier::external_type_specification]
#[verifier::external_body]
pub struct ExInstructionSet(InstructionSet);

/// What [`LanguageStandard::language`] answers.
pub uninterp spec fn language_of(standard: LanguageStandard) -> SourceLanguage;

pub assume_specification[ LanguageStandard::language ](standard: LanguageStandard) -> (language:
    SourceLanguage)
    ensures
        language == language_of(standard),
;

/// The text [`gnu_std_string`] returns.
pub uninterp spec fn gnu_std_text(standard: LanguageStandard, gnu_extensions: bool) -> Seq<char>;

/// The `-std=` word of a standard.
#[verifier::external_body]
pub fn gnu_std_string(standard: LanguageStandard, gnu_extensions: bool) -> (text: String)
    ensures
        text@ == gnu_std_text(standard, gnu_extensions),
{
    if gnu_extensions {
        // The GNU spelling of every ISO level swaps the leading `c`
        // for `gnu`: `c++20` → `gnu++20`, `c17` → `gnu17`.  The data
        // model carries ISO levels only; this spelling exists at
        // lowering time alone.
        format!("-std=gnu{}", &standard.as_str()[1..])
    } else {
        format!("-std={standard}")
    }
}

/// Whether `cl` has a stable `/std:` flag for a standard: it stands
/// for `LanguageStandard::msvc_spelling` returning one, which no
/// verified code decides.  [`msvc_std_string`] panics when it is false.
pub uninterp spec fn msvc_has_std(standard: LanguageStandard) -> bool;

/// The text [`msvc_std_string`] returns.
pub uninterp spec fn msvc_std_text(standard: LanguageStandard) -> Seq<char>;

/// The `/std:` word of a standard.
#[verifier::external_body]
pub fn msvc_std_string(standard: LanguageStandard) -> (text: String)
    requires
        msvc_has_std(standard),
    ensures
        text@ == msvc_std_text(standard),
{
    standard
        .msvc_spelling()
        .unwrap_or_else(|| {
            unreachable!(
                "the planner validates MSVC-dialect standards before lowering; `{standard}` has no stable /std: flag"
            )
        })
        .to_owned()
}

/// The text [`opt_flag_string`] returns.
pub uninterp spec fn opt_flag_text(opt: OptLevel) -> Seq<char>;

/// The GCC / Clang `-O` flag of an optimization level.
#[verifier::external_body]
pub fn opt_flag_string(opt: OptLevel) -> (text: String)
    ensures
        text@ == opt_flag_text(opt),
{
    opt.as_flag().to_owned()
}

/// The text [`isa_flag_string`] returns.
pub uninterp spec fn isa_flag_text(isa: InstructionSet) -> Seq<char>;

/// The `-m<name>` flag of an instruction set.
#[verifier::external_body]
pub fn isa_flag_string(isa: InstructionSet) -> (text: String)
    ensures
        text@ == isa_flag_text(isa),
{
    format!("-m{}", isa.as_str())
}

/// The text [`null_device_string`] returns.
pub uninterp spec fn null_device_text() -> Seq<char>;

/// The path of the host's null device.
#[verifier::external_body]
pub fn null_device_string() -> (text: String)
    ensures
        text@ == null_device_text(),
{
    (if cfg!(windows) { "NUL" } else { "/dev/null" }).to_owned()
}

/// A clone is the path it was made from.
pub assume_specification[ <Utf8PathBuf as Clone>::clone ](path: &Utf8PathBuf) -> (copy: Utf8PathBuf)
    ensures
        copy == *path,
;

/// The text [`path_str`] returns.
pub uninterp spec fn path_text(path: Utf8PathBuf) -> Seq<char>;

/// The text `path` is written with.
#[verifier::external_body]
pub fn path_str(path: &Utf8PathBuf) -> (text: &str)
    ensures
        text@ == path_text(*path),
{
    path.as_str()
}

/// The text [`leaf_string`] returns.
pub uninterp spec fn leaf_text(path: Utf8PathBuf) -> Seq<char>;

/// The last component of `path`, or all of it when it has none.
#[verifier::external_body]
pub fn leaf_string(path: &Utf8PathBuf) -> (text: String)
    ensures
        text@ == leaf_text(*path),
{
    path.file_name().unwrap_or(path.as_str()).to_owned()
}

/// Whether a sysroot is an Apple SDK.
pub uninterp spec fn sysroot_apple(sysroot: Sysroot) -> bool;

/// The text of the directory a sysroot names.
pub uninterp spec fn sysroot_text(sysroot: Sysroot) -> Seq<char>;

/// Whether `sysroot` is an Apple SDK.
#[verifier::external_body]
pub fn sysroot_is_apple(sysroot: &Sysroot) -> (apple: bool)
    ensures
        apple == sysroot_apple(*sysroot),
{
    sysroot.apple
}

/// The directory `sysroot` names, as a command-line word.
#[verifier::external_body]
pub fn sysroot_string(sysroot: &Sysroot) -> (text: String)
    ensures
        text@ == sysroot_text(*sysroot),
{
    sysroot.path.to_string()
}

/// What `==` answers for two paths.  It compares components, so two
/// spellings of one path are the same path.
pub uninterp spec fn same_path(a: Utf8PathBuf, b: Utf8PathBuf) -> bool;

pub assume_specification[ <Utf8PathBuf as PartialEq>::eq ](a: &Utf8PathBuf, b: &Utf8PathBuf) -> (same: bool)
    ensures
        same == same_path(*a, *b),
;

/// The text [`lowercase_bytes`] encodes: `text` in Unicode's default
/// lowercase mapping.
pub uninterp spec fn lowercase(text: Seq<char>) -> Seq<char>;

/// The UTF-8 bytes of `text` in lowercase.
#[verifier::external_body]
pub fn lowercase_bytes(text: &str) -> (bytes: Vec<u8>)
    ensures
        bytes@ == encode_utf8(lowercase(text@)),
{
    text.to_lowercase().into_bytes()
}

/// What [`is_separator_byte`] answers.
pub uninterp spec fn is_separator(byte: u8) -> bool;

/// Whether `byte` separates the components of a path on this host.
#[verifier::external_body]
pub fn is_separator_byte(byte: u8) -> (separates: bool)
    ensures
        separates == is_separator(byte),
{
    std::path::is_separator(char::from(byte))
}

/// Lexicographic order: the first byte that differs decides, and a
/// prefix sorts before what it is a prefix of.
pub open spec fn lex_cmp(a: Seq<u8>, b: Seq<u8>) -> Ordering
    decreases a.len(),
{
    if a.len() == 0 {
        if b.len() == 0 {
            Ordering::Equal
        } else {
            Ordering::Less
        }
    } else if b.len() == 0 {
        Ordering::Greater
    } else if a[0] < b[0] {
        Ordering::Less
    } else if a[0] > b[0] {
        Ordering::Greater
    } else {
        lex_cmp(a.drop_first(), b.drop_first())
    }
}

/// `<[u8] as Ord>::cmp`, which the standard library documents as
/// lexicographic.
#[verifier::external_body]
pub fn cmp_bytes(a: &[u8], b: &[u8]) -> (order: Ordering)
    ensures
        order == lex_cmp(a@, b@),
{
    a.cmp(b)
}

} // verus!
