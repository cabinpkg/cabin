//! The shared checksum representation: `sha256:<64 lowercase hex>`.
//!
//! Wherever Cabin reads or writes the digest of a package archive or an
//! upstream archive as data - a manifest, a lockfile, an index entry, a
//! registry payload, vendor metadata - it is serialized in this
//! self-describing spelling.
//! [`Checksum`] parses it strictly, holds it canonically, and renders
//! it back; a checksum boundary being added or changed parses into the
//! type instead of threading raw strings.  The prefix names the
//! algorithm, so that no key name has to; `sha256` is the only
//! supported one.
//!
//! A packaging-revision id (the digest's leading 16 hex characters,
//! see [`crate::registry`]) is a derived *identifier*, not a
//! checksum: it is carried bare and never parses as a [`Checksum`].

use std::fmt;

use serde::de::{Deserializer, Error as _};
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::string::StringSliceAdditionalSpecFns;

/// The one checksum algorithm prefix Cabin supports.
#[verus_verify]
const CHECKSUM_PREFIX: &str = "sha256:";

/// Why a checksum string was rejected.  The message is the normative
/// user-facing sentence; callers with field context wrap it (the
/// manifest parser prefixes `[package.upstream]`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct ChecksumError {
    pub value: String,
}

// Written out, since Verus verifies what a derive adds to this type and cannot
// verify what thiserror generates.
impl std::fmt::Display for ChecksumError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "checksum {:?} must be `sha256:` followed by 64 lowercase hexadecimal characters \
             (sha256 is the only supported algorithm)",
            self.value
        )
    }
}

impl std::error::Error for ChecksumError {}

/// A validated `sha256:<64 lowercase hex>` archive checksum, stored
/// in its canonical serialized spelling.  Constructed only by
/// [`Checksum::parse`] or by hashing bytes, so a value in hand is
/// always well-formed; display, serialization, and [`Checksum::as_str`]
/// all yield the identical prefixed string.
#[derive(Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[verus_verify]
pub struct Checksum(String);

verus! {

pub open spec fn lower_hex(bytes: Seq<u8>) -> bool {
    forall|i: int| 0 <= i < bytes.len() ==> {
        let b = #[trigger] bytes[i];
        b'0' <= b <= b'9' || b'a' <= b <= b'f'
    }
}

pub(crate) fn is_lower_hex(bytes: &[u8]) -> (ok: bool)
    ensures
        ok == lower_hex(bytes@),
{
    bytes.iter().all(|b: &u8| -> (digit: bool)
        ensures digit == (b'0' <= *b <= b'9' || b'a' <= *b <= b'f'),
    {
        matches!(*b, b'0'..=b'9' | b'a'..=b'f')
    })
}

pub open spec fn canonical(bytes: Seq<u8>) -> bool {
    &&& bytes.len() == 71
    &&& bytes.take(7) =~= "sha256:".spec_bytes()
    &&& lower_hex(bytes.skip(7))
}

// The derived clone does not bring the source's type invariant into scope.
impl Clone for Checksum {
    fn clone(&self) -> (copy: Self)
        ensures copy == *self,
    {
        proof { use_type_invariant(self); }
        Self(self.0.clone())
    }
}

impl Checksum {
    #[verifier::type_invariant]
    spec fn well_formed(&self) -> bool {
        canonical(vstd::utf8::encode_utf8(self.spelling()))
    }

    pub closed spec fn spelling(&self) -> Seq<char> {
        self.0@
    }

    /// Parse the canonical spelling, strictly: the exact `sha256:`
    /// prefix followed by exactly 64 lowercase hexadecimal
    /// characters.  Anything else - a bare digest, uppercase hex, a
    /// truncated body, surrounding whitespace - is rejected; there is
    /// no lenient or legacy form.
    ///
    /// # Errors
    /// Returns [`ChecksumError`] echoing the rejected value.
    pub fn parse(value: &str) -> (result: Result<Self, ChecksumError>)
        ensures
            result is Ok <==> canonical(value.spec_bytes()),
            match result {
                Ok(checksum) => checksum.spelling() == value@,
                Err(error) => error.value@ == value@,
            },
    {
        let bytes = value.as_bytes();
        let prefix = CHECKSUM_PREFIX.as_bytes();
        proof {
            reveal_strlit("sha256:");
            vstd::string::is_ascii_spec_bytes("sha256:");
            assert(prefix@.len() == 7);
        }
        let digest_ok = bytes.len() == prefix.len() + 64
            && bytes.starts_with(prefix)
            && is_lower_hex(&bytes[prefix.len()..]);
        if !digest_ok {
            return Err(ChecksumError {
                value: value.to_owned(),
            });
        }
        Ok(Self(value.to_owned()))
    }

    /// The canonical `sha256:<hex>` spelling - exactly what
    /// serialization and display emit.
    #[must_use]
    pub fn as_str(&self) -> (value: &str)
        ensures
            value@ == self.spelling(),
            canonical(value.spec_bytes()),
    {
        proof { use_type_invariant(self); }
        self.0.as_str()
    }

    fn from_digest(digest: [u8; 32]) -> (checksum: Self)
        ensures
            canonical(vstd::utf8::encode_utf8(checksum.spelling())),
            crate::hash::encodes(vstd::utf8::encode_utf8(checksum.spelling()).skip(7), digest@),
    {
        let hex = crate::hash::hex_digest(&digest);
        let mut value = CHECKSUM_PREFIX.to_owned();
        value.push_str(&hex);
        proof {
            reveal_strlit("sha256:");
            vstd::string::is_ascii_spec_bytes("sha256:");
            vstd::utf8::encode_utf8_concat(CHECKSUM_PREFIX@, hex@);
            let bytes = vstd::utf8::encode_utf8(value@);
            assert(bytes.take(7) =~= CHECKSUM_PREFIX.spec_bytes());
            assert(bytes.skip(7) =~= vstd::utf8::encode_utf8(hex@));
        }
        Self(value)
    }

    /// The 64-character lowercase hex digest without the algorithm
    /// prefix - the form hashing comparisons and content-addressed
    /// path leaves consume.
    #[must_use]
    pub fn hex(&self) -> (hex: &str)
        ensures
            hex.spec_bytes() == vstd::utf8::encode_utf8(self.spelling()).skip(7),
            hex.spec_bytes().len() == 64,
            lower_hex(hex.spec_bytes()),
    {
        let value = self.as_str();
        proof {
            reveal_strlit("sha256:");
            vstd::string::is_ascii_spec_bytes("sha256:");
            vstd::utf8::encode_utf8_valid_utf8(value@);
            vstd::utf8::is_char_boundary_iff_is_leading_byte(value.spec_bytes(), 7);
            assert(value.spec_bytes().skip(7)[0] == value.spec_bytes()[7]);
        }
        value.split_at(CHECKSUM_PREFIX.len()).1
    }

    /// The packaging-revision identifier this digest mints: its
    /// leading [`crate::registry::PACKAGING_REVISION_HEX_LEN`] hex
    /// characters, carried bare everywhere revisions appear.
    #[must_use]
    pub fn revision_id(&self) -> (id: &str)
        ensures
            id.spec_bytes() == vstd::utf8::encode_utf8(self.spelling()).skip(7).take(16),
            id.spec_bytes().len() == 16,
            lower_hex(id.spec_bytes()),
    {
        let hex = self.hex();
        proof {
            vstd::utf8::encode_utf8_valid_utf8(hex@);
            vstd::utf8::is_char_boundary_iff_is_leading_byte(hex.spec_bytes(), 16);
        }
        hex.split_at(crate::registry::PACKAGING_REVISION_HEX_LEN).0
    }
}

} // verus!

impl Checksum {
    /// Hash `bytes` with SHA-256.
    #[must_use]
    pub fn of_bytes(bytes: &[u8]) -> Self {
        use sha2::Digest as _;
        Self::from_digest(sha2::Sha256::digest(bytes).into())
    }

    /// Stream `reader` through SHA-256.
    ///
    /// # Errors
    /// Returns the [`std::io::Error`] propagated from reading
    /// `reader`; interrupted reads are retried, not errors.
    pub fn of_reader<R: std::io::Read>(reader: R) -> std::io::Result<Self> {
        crate::hash::digest_copy(reader, std::io::sink()).map(Self::from_digest)
    }
}

impl fmt::Display for Checksum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for Checksum {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Checksum {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::parse(&value).map_err(D::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const SHA: &str = "9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23";

    fn checksum() -> Checksum {
        Checksum::parse(&format!("sha256:{SHA}")).unwrap()
    }

    #[test]
    fn parses_the_canonical_spelling() {
        let parsed = checksum();
        assert_eq!(parsed.as_str(), format!("sha256:{SHA}"));
        assert_eq!(parsed.hex(), SHA);
        assert_eq!(parsed.to_string(), format!("sha256:{SHA}"));
    }

    #[test]
    fn rejects_everything_that_is_not_the_canonical_spelling() {
        for value in [
            // A bare digest carries no algorithm.
            SHA,
            "sha256:deadbeef",
            &format!("sha512:{SHA}"),
            // Uppercase is a different spelling of the same bytes;
            // one canonical form keeps string equality equal to
            // digest equality everywhere.
            &format!("sha256:{}", SHA.to_uppercase()),
            &format!("sha256:g{}", &SHA[1..]),
            // Correct byte length with the prefix boundary inside a character.
            &format!("sha256é{}", &SHA[1..]),
            &format!("sha256:é{}", &SHA[2..]),
            // The prefix is case-sensitive too: `SHA256:` is not the
            // canonical spelling.
            &format!("SHA256:{SHA}"),
            &format!("sha256:sha256:{SHA}"),
            &format!(" sha256:{SHA}"),
            &format!("sha256:{SHA} "),
            &format!("sha256:{SHA}ff"),
            "sha256:",
            "",
            // A packaging-revision id is an identifier, not a
            // checksum; the grammars must stay disjoint.
            "9a93b2b7dfdac77c",
            "sha256:9a93b2b7dfdac77c",
        ] {
            let err = Checksum::parse(value).unwrap_err();
            assert_eq!(err.value, value, "{value:?}");
            assert!(
                err.to_string().contains("64 lowercase hexadecimal"),
                "{err}"
            );
        }
    }

    #[test]
    fn hashing_constructors_agree_with_the_shared_primitives() {
        // SHA-256 of the empty input, a fixed reference value.
        let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert_eq!(Checksum::of_bytes(b"").hex(), empty);
        assert_eq!(Checksum::of_reader(Cursor::new(b"")).unwrap().hex(), empty);

        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let expected = Checksum::of_bytes(b"abc");
        assert_eq!(expected.as_str(), format!("sha256:{abc}"));
        assert_eq!(Checksum::of_reader(Cursor::new(b"abc")).unwrap(), expected);
        assert_eq!(expected.revision_id(), &abc[..16]);
    }

    #[test]
    fn revision_id_is_the_leading_hex_prefix() {
        let parsed = checksum();
        assert_eq!(parsed.revision_id(), "9a93b2b7dfdac77c");
        assert!(crate::registry::is_valid_packaging_revision(
            parsed.revision_id()
        ));
    }

    #[test]
    fn serde_round_trips_and_rejects_malformed_values() {
        let json = serde_json::to_string(&checksum()).unwrap();
        assert_eq!(json, format!("\"sha256:{SHA}\""));
        let back: Checksum = serde_json::from_str(&json).unwrap();
        assert_eq!(back, checksum());

        for bad in [
            format!("\"{SHA}\""),
            format!("\"sha256:{}\"", SHA.to_uppercase()),
            "\"sha256:\"".to_owned(),
            "42".to_owned(),
        ] {
            let err = serde_json::from_str::<Checksum>(&bad).unwrap_err();
            assert!(
                err.to_string().contains("64 lowercase hexadecimal")
                    || err.to_string().contains("expected a string"),
                "{bad}: {err}"
            );
        }
    }

    #[test]
    fn ordering_and_equality_follow_the_canonical_string() {
        let a = Checksum::parse(&format!("sha256:{}", "a".repeat(64))).unwrap();
        let b = Checksum::parse(&format!("sha256:{}", "b".repeat(64))).unwrap();
        assert!(a < b);
        assert_eq!(a, a.clone());
    }
}
