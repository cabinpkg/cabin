//! Shared hash-encoding helpers used across the workspace.

use std::io::{Read, Write};

use sha2::{Digest, Sha256};
use vstd::prelude::*;

verus! {

pub open spec fn digit_value(digit: u8) -> int {
    if digit <= b'9' { digit - b'0' } else { digit - b'a' + 10 }
}

pub open spec fn encodes(hex: Seq<u8>, digest: Seq<u8>) -> bool {
    &&& hex.len() == 2 * digest.len()
    &&& crate::checksum::lower_hex(hex)
    &&& forall|i: int| 0 <= i < digest.len() ==>
        16 * digit_value(hex[2 * i]) + digit_value(hex[2 * i + 1]) == #[trigger] digest[i]
}

fn digit(n: u8) -> (c: char)
    requires n < 16,
    ensures
        '0' <= c <= '9' || 'a' <= c <= 'f',
        digit_value(c as u8) == n,
{
    let byte = if n < 10 { b'0' + n } else { b'a' + (n - 10) };
    byte as char
}

/// Lower-case hex encoding of a digest (or any byte slice).
pub fn hex_digest(digest: &[u8]) -> (hex: String)
    ensures
        encodes(vstd::utf8::encode_utf8(hex@), digest@),
{
    let mut hex = String::new();
    for byte in iter: digest
        invariant
            hex@.len() == 2 * iter.index(),
            forall|j: int| 0 <= j < hex@.len() ==> {
                let c = #[trigger] hex@[j];
                '0' <= c <= '9' || 'a' <= c <= 'f'
            },
            forall|i: int| 0 <= i < iter.index() ==>
                16 * digit_value(hex@[2 * i] as u8) + digit_value(hex@[2 * i + 1] as u8)
                    == #[trigger] digest@[i],
    {
        hex.push(digit(*byte / 16));
        hex.push(digit(*byte % 16));
    }
    proof {
        vstd::utf8::is_ascii_chars_encode_utf8(hex@);
    }
    hex
}

} // verus!

/// Stream `reader` through SHA-256 and return the lower-case hex
/// digest.  Callers own opening the file and mapping any
/// [`std::io::Error`] into their crate's own error type (and
/// re-attaching path context).
///
/// # Errors
/// Returns the [`std::io::Error`] propagated from reading `reader`.
/// An interrupted read is retried, not an error.
pub fn hash_reader<R: Read>(reader: R) -> std::io::Result<String> {
    hash_copy(reader, std::io::sink())
}

/// Stream `reader` into `writer` in 64 KiB chunks, hashing the bytes
/// with SHA-256 as they pass through, and return the lower-case hex
/// digest.  Intended for stream-to-temp-and-verify archive staging:
/// the digest covers exactly the bytes written, so a source that
/// changed or was truncated surfaces as a checksum mismatch, not a
/// silently bad archive.
///
/// Like [`hash_reader`], callers own opening and creating the handles
/// and mapping any [`std::io::Error`] into their crate's own error
/// type with path context.
///
/// # Errors
/// Returns the first non-`Interrupted` [`std::io::Error`] encountered
/// while reading `reader` or writing `writer`; interrupted reads and
/// writes are retried.
pub fn hash_copy<R: Read, W: Write>(reader: R, writer: W) -> std::io::Result<String> {
    Ok(hex_digest(&digest_copy(reader, writer)?))
}

pub(crate) fn digest_copy<R: Read, W: Write>(
    mut reader: R,
    mut writer: W,
) -> std::io::Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        // `write_all` retries `Interrupted` itself; `read` does not.
        let n = match reader.read(&mut buf) {
            Ok(n) => n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        writer.write_all(&buf[..n])?;
    }
    Ok(hasher.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// SHA-256 of the empty input, a fixed reference value.
    const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    #[test]
    fn hex_digest_encodes_lower_case_hex() {
        assert_eq!(hex_digest(&[]), "");
        assert_eq!(hex_digest(&[0x00]), "00");
        assert_eq!(hex_digest(&[0x00, 0x0f, 0xa5, 0xff]), "000fa5ff");
        for byte in 0..=u8::MAX {
            assert_eq!(hex_digest(&[byte]), format!("{byte:02x}"));
        }
    }

    #[test]
    fn hash_reader_matches_known_sha256_vectors() {
        assert_eq!(hash_reader(Cursor::new(b"")).unwrap(), EMPTY_SHA256);
        assert_eq!(
            hash_reader(Cursor::new(b"abc")).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        );
    }

    #[test]
    fn hash_reader_streams_input_larger_than_one_chunk() {
        // Larger than the 64 KiB streaming buffer, and not a multiple
        // of it, so the loop runs several times with a short tail.
        let data = vec![0xabu8; 3 * 64 * 1024 + 7];
        let expected = hex_digest(&Sha256::digest(&data));
        assert_eq!(hash_reader(Cursor::new(&data)).unwrap(), expected);
    }

    #[test]
    fn hash_reader_propagates_read_errors() {
        struct FailingReader;
        impl Read for FailingReader {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("read failed"))
            }
        }
        let err = hash_reader(FailingReader).unwrap_err();
        assert_eq!(err.to_string(), "read failed");
    }

    #[test]
    fn hash_copy_writes_bytes_verbatim_and_returns_matching_digest() {
        let data = vec![0x5au8; 64 * 1024 + 3];
        let mut copied = Vec::new();
        let digest = hash_copy(Cursor::new(&data), &mut copied).unwrap();
        assert_eq!(copied, data);
        assert_eq!(digest, hash_reader(Cursor::new(&data)).unwrap());
    }

    #[test]
    fn hash_copy_of_empty_input_writes_nothing() {
        let mut copied = Vec::new();
        let digest = hash_copy(Cursor::new(b""), &mut copied).unwrap();
        assert!(copied.is_empty());
        assert_eq!(digest, EMPTY_SHA256);
    }

    #[test]
    fn hash_copy_propagates_write_errors() {
        struct FailingWriter;
        impl Write for FailingWriter {
            fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("write failed"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let err = hash_copy(Cursor::new(b"payload"), FailingWriter).unwrap_err();
        assert_eq!(err.to_string(), "write failed");
    }

    /// A reader interrupted by a signal answers `Interrupted` once and
    /// then delivers; both primitives must retry rather than fail the
    /// hash.
    struct InterruptedOnce<'a> {
        data: &'a [u8],
        interrupted: bool,
    }

    impl Read for InterruptedOnce<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if !self.interrupted {
                self.interrupted = true;
                return Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
            }
            self.data.read(buf)
        }
    }

    #[test]
    fn an_interrupted_read_is_retried() {
        let expected = hash_reader(&b"bytes"[..]).unwrap();
        let reader = InterruptedOnce {
            data: b"bytes",
            interrupted: false,
        };
        assert_eq!(hash_reader(reader).unwrap(), expected);

        let mut copied = Vec::new();
        let reader = InterruptedOnce {
            data: b"bytes",
            interrupted: false,
        };
        assert_eq!(hash_copy(reader, &mut copied).unwrap(), expected);
        assert_eq!(copied, b"bytes");
    }
}
