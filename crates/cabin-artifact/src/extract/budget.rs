//! What an extraction may still read.
//!
//! Verus proves that a [`Budget`] never allows a read past a cap, and that
//! it charges what was read to the caps that cover it.

use vstd::prelude::*;

verus! {

/// Which cap a stream ran into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CapExceeded {
    Stream,
    Metadata,
}

/// The decompressed bytes that a tar.gz may still have.  Bytes outside of
/// file bodies - headers, padding, and the records that the tar reader keeps
/// in memory - also count as metadata.
#[derive(Debug, Clone, Copy)]
pub(super) struct Budget {
    pub(super) stream: u64,
    pub(super) metadata: u64,
    /// The bytes that are read now belong to a file.
    pub(super) in_body: bool,
    pub(super) exceeded: Option<CapExceeded>,
}

/// How many bytes of a buffer of `len` a reader may fill.
pub(super) fn at_most(remaining: u64, len: usize) -> (allowed: usize)
    ensures allowed == vstd::math::min(remaining as int, len as int),
{
    match usize::try_from(remaining) {
        Ok(remaining) if remaining < len => remaining,
        _ => len,
    }
}

impl Budget {
    pub(super) open spec fn remaining(self) -> u64 {
        if self.in_body || self.stream <= self.metadata { self.stream } else { self.metadata }
    }

    /// How many bytes of a buffer of `len` the next read may fill.
    pub(super) fn allowance(self, len: usize) -> (allowed: usize)
        ensures allowed == vstd::math::min(self.remaining() as int, len as int),
    {
        at_most(if self.in_body || self.stream <= self.metadata { self.stream } else { self.metadata }, len)
    }

    /// The budget after a read of `read` bytes.
    pub(super) fn charge(self, read: usize) -> (after: Self)
        ensures
            after == (Self {
                stream: vstd::math::clip(self.stream - read) as u64,
                metadata: if self.in_body { self.metadata } else { vstd::math::clip(self.metadata - read) as u64 },
                ..self
            }),
    {
        Self {
            stream: self.stream.saturating_sub(read as u64),
            metadata: if self.in_body { self.metadata } else { self.metadata.saturating_sub(read as u64) },
            ..self
        }
    }

    /// The budget after a byte turned up where none was left.
    pub(super) fn overrun(self) -> (after: Self)
        ensures
            after == (Self {
                exceeded: Some(if self.in_body || self.stream == 0 { CapExceeded::Stream } else { CapExceeded::Metadata }),
                ..self
            }),
    {
        let cap = if self.in_body || self.stream == 0 { CapExceeded::Stream } else { CapExceeded::Metadata };
        Self { exceeded: Some(cap), ..self }
    }
}

/// Where the next tar header starts if a body of `size` bytes is at `body`:
/// at the next multiple of 512 bytes from there.
pub(super) fn next_header(body: u64, size: u64) -> (at: u64)
    ensures
        body + size + 511 <= u64::MAX ==> {
            &&& at == body + (size + 511) / 512 * 512
            &&& size <= at - body < size + 512
        },
{
    let padded = size.saturating_add(511);
    assert(padded & !511 == padded / 512 * 512) by (bit_vector);
    body.saturating_add(padded & !511)
}

} // verus!
