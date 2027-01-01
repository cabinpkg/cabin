//! Where the files of an archive are in its bytes.
//!
//! The end record is the last 22 bytes, the directory before it lists the
//! files, and their local records fill the rest from the first byte on.
//! `archive` says so exactly, and Verus proves that [`entries`] accepts
//! those bytes and no others, up to a limit on the number of files.  What
//! a general-purpose zip library papers over - zip64 sizes, data
//! descriptors, extra fields, comments, bytes that no record owns, headers
//! that disagree - therefore has no reading here, and `lemma_streamed` adds
//! that a reader which ignores the directory finds the same files.  Whether
//! names, types and contents are fit for a package is up to [`super`].

#[cfg(verus_only)]
use vstd::bytes::{spec_u16_from_le_bytes, spec_u32_from_le_bytes};
use vstd::prelude::*;

use crate::Reason;

verus! {

/// `PK\x03\x04`, `PK\x01\x02` and `PK\x05\x06`, which begin a local, a
/// directory and the end record.
pub(super) const LOCAL_SIG: u32 = 0x0403_4b50;
pub(super) const LISTING_SIG: u32 = 0x0201_4b50;
pub(super) const END_SIG: u32 = 0x0605_4b50;

/// `PK\x06\x07`, which begins a zip64 locator.
pub(super) const LOCATOR_SIG: u32 = 0x0706_4b50;

/// The UTF-8 flag, the only one an entry can have.
pub(super) const UTF8: u16 = 0x0800;

/// A size, an offset or a count of all ones stands for a zip64 record.
pub(super) const ZIP64: u32 = 0xFFFF_FFFF;
pub(super) const ZIP64_COUNT: u16 = 0xFFFF;

/// One file of an archive.
#[derive(Debug, Clone, Copy)]
pub(super) struct Entry<'a> {
    pub(super) name: &'a [u8],
    /// Stored (0) or deflated (8).
    pub(super) method: u16,
    pub(super) crc: u32,
    /// Of the file, where `data` can be compressed.
    pub(super) size: u32,
    pub(super) attributes: u32,
    pub(super) data: &'a [u8],
}

/// What the proofs know of an [`Entry`].
#[cfg(verus_only)]
pub(super) ghost struct File {
    pub(super) name: Seq<u8>,
    pub(super) method: u16,
    pub(super) crc: u32,
    pub(super) size: u32,
    pub(super) attributes: u32,
    pub(super) data: Seq<u8>,
}

pub(super) open spec fn file(entry: Entry<'_>) -> File {
    File {
        name: entry.name@,
        method: entry.method,
        crc: entry.crc,
        size: entry.size,
        attributes: entry.attributes,
        data: entry.data@,
    }
}

pub(super) open spec fn files(entries: Seq<Entry<'_>>) -> Seq<File> {
    entries.map_values(|entry: Entry<'_>| file(entry))
}

pub(super) open spec fn le16(bytes: Seq<u8>, at: int) -> u16 {
    spec_u16_from_le_bytes(bytes.subrange(at, at + 2))
}

pub(super) open spec fn le32(bytes: Seq<u8>, at: int) -> u32 {
    spec_u32_from_le_bytes(bytes.subrange(at, at + 4))
}

pub(super) open spec fn flags(name: Seq<u8>) -> u16 {
    if forall|i: int| 0 <= i < name.len() ==> #[trigger] name[i] < 0x80 { 0 } else { UTF8 }
}

/// Stored or deflated.
pub(super) open spec fn known(method: u16) -> bool {
    method == 0 || method == 8
}

/// What the profile asks of a file on its own.
pub(super) open spec fn allowed(file: File) -> bool {
    &&& known(file.method)
    &&& file.method == 0 ==> file.size == file.data.len()
    &&& file.size != ZIP64 && file.data.len() != ZIP64
}

/// The part both headers of `file` share is at `at`: from the flags to
/// the length of the extra fields, which is 0.
pub(super) open spec fn described(bytes: Seq<u8>, at: int, file: File) -> bool {
    &&& le16(bytes, at) == flags(file.name)
    &&& le16(bytes, at + 2) == file.method
    &&& le32(bytes, at + 8) == file.crc
    &&& le32(bytes, at + 12) == file.data.len()
    &&& le32(bytes, at + 16) == file.size
    &&& le16(bytes, at + 20) == file.name.len()
    &&& le16(bytes, at + 22) == 0
}

/// The local record of `file` is at `at`.
pub(super) open spec fn stored(bytes: Seq<u8>, at: int, file: File) -> bool {
    let data = at + 30 + file.name.len();
    &&& le32(bytes, at) == LOCAL_SIG
    &&& described(bytes, at + 6, file)
    &&& bytes.subrange(at + 30, data) == file.name
    &&& bytes.subrange(data, data + file.data.len()) == file.data
}

/// The directory record of `file` is at `at`, and says that the local one
/// is at `local`.  It has no comment and is on the first disk.
pub(super) open spec fn listed(bytes: Seq<u8>, at: int, file: File, local: int) -> bool {
    &&& le32(bytes, at) == LISTING_SIG
    &&& described(bytes, at + 8, file)
    &&& le16(bytes, at + 32) == 0
    &&& le16(bytes, at + 34) == 0
    &&& le32(bytes, at + 38) == file.attributes
    &&& le32(bytes, at + 42) == local && local != ZIP64
    &&& bytes.subrange(at + 46, at + 46 + file.name.len()) == file.name
}

/// The length of the local records of `files`.
pub(super) open spec fn records(files: Seq<File>) -> int
    decreases files.len(),
{
    if files.len() == 0 { 0 } else {
        records(files.drop_last()) + 30 + files.last().name.len() + files.last().data.len()
    }
}

/// The length of the directory of `files`.
pub(super) open spec fn directory(files: Seq<File>) -> int
    decreases files.len(),
{
    if files.len() == 0 { 0 } else { directory(files.drop_last()) + 46 + files.last().name.len() }
}

/// The record at `at` ends an archive on a single disk without a comment.
pub(super) open spec fn ended(bytes: Seq<u8>, at: int, files: Seq<File>) -> bool {
    &&& le32(bytes, at) == END_SIG
    &&& le16(bytes, at + 4) == 0
    &&& le16(bytes, at + 6) == 0
    &&& le16(bytes, at + 8) == files.len()
    &&& le16(bytes, at + 10) == files.len() && files.len() != ZIP64_COUNT
    &&& le32(bytes, at + 12) == directory(files) && directory(files) != ZIP64
    &&& le32(bytes, at + 16) == records(files) && records(files) != ZIP64
    &&& le16(bytes, at + 20) == 0
}

/// Each of `files` has its local record right after those of the files
/// before it, and likewise its directory record from `start` on.
pub(super) open spec fn in_place(bytes: Seq<u8>, start: int, files: Seq<File>) -> bool {
    forall|i: int| 0 <= i < files.len() ==> {
        let file = #[trigger] files[i];
        let local = records(files.take(i));
        &&& allowed(file)
        &&& stored(bytes, local, file)
        &&& listed(bytes, start + directory(files.take(i)), file, local)
    }
}

/// `bytes` are the archive of `files` and nothing else: their local
/// records, the directory in the same order, and the end record.  Some
/// readers take the 20 bytes before that for a zip64 locator whatever the
/// end record says, so the last directory record must not look like one.
pub(super) open spec fn archive(bytes: Seq<u8>, files: Seq<File>) -> bool {
    &&& bytes.len() == records(files) + directory(files) + 22
    &&& in_place(bytes, records(files), files)
    &&& ended(bytes, records(files) + directory(files), files)
    &&& bytes.len() >= 42 ==> le32(bytes, bytes.len() - 42) != LOCATOR_SIG
}

/// Why the end record of `bytes` is refused, if it is.
pub(super) open spec fn unended(bytes: Seq<u8>, most: int) -> Option<Reason> {
    let end = bytes.len() - 22;
    let (here, count) = (le16(bytes, end + 8), le16(bytes, end + 10));
    let (size, start) = (le32(bytes, end + 12), le32(bytes, end + 16));
    if end < 0 || le32(bytes, end) != END_SIG || le16(bytes, end + 4) != 0 || le16(bytes, end + 6) != 0
        || le16(bytes, end + 20) != 0 {
        Some(Reason::ArchiveInvalid)
    } else if here == ZIP64_COUNT || count == ZIP64_COUNT || size == ZIP64 || start == ZIP64 {
        Some(Reason::UnsupportedZipFeature("zip64"))
    } else if end >= 20 && le32(bytes, end - 20) == LOCATOR_SIG || here != count || start + size != end {
        Some(Reason::ArchiveInvalid)
    } else if count > most {
        Some(Reason::TooManyEntries)
    } else {
        None
    }
}

/// Why a file is refused, if it is, whose directory record is at `listing`
/// and has to end by `end`, and whose local one has to be at `local` and end
/// by `start`.
pub(super) open spec fn unlisted(bytes: Seq<u8>, listing: int, end: int, local: int, start: int) -> Option<Reason> {
    let (flagged, method, crc) = (le16(bytes, listing + 8), le16(bytes, listing + 10), le32(bytes, listing + 16));
    let (compressed, size, offset) = (le32(bytes, listing + 20), le32(bytes, listing + 24), le32(bytes, listing + 42));
    let (length, extra, comment) = (le16(bytes, listing + 28), le16(bytes, listing + 30), le16(bytes, listing + 32));
    let name = bytes.subrange(listing + 46, listing + 46 + length);
    let data = local + 30 + le16(bytes, local + 26);
    if end - listing < 46 || le32(bytes, listing) != LISTING_SIG || listing + 46 + length + extra + comment > end {
        Some(Reason::ArchiveInvalid)
    } else if extra != 0 {
        Some(Reason::UnsupportedZipFeature("extra field"))
    } else if comment != 0 {
        Some(Reason::UnsupportedZipFeature("comment"))
    } else if compressed == ZIP64 || size == ZIP64 || offset == ZIP64 {
        Some(Reason::UnsupportedZipFeature("zip64"))
    } else if le16(bytes, listing + 34) != 0 {
        Some(Reason::ArchiveInvalid)
    } else if !known(method) {
        Some(Reason::UnsupportedZipFeature("method"))
    } else if flagged != flags(name) {
        Some(Reason::UnsupportedZipFeature(if flagged & 0x0008 != 0 { "data descriptor" } else { "gp flag" }))
    } else if method == 0 && compressed != size {
        Some(Reason::HeaderMismatch("size"))
    } else if offset != local || start - local < 30 || le32(bytes, local) != LOCAL_SIG {
        Some(Reason::ArchiveInvalid)
    } else if le16(bytes, local + 28) != 0 {
        Some(Reason::UnsupportedZipFeature("extra field"))
    } else if data > start {
        Some(Reason::ArchiveInvalid)
    } else if bytes.subrange(local + 30, data) != name || le16(bytes, local + 6) != flagged
        || le16(bytes, local + 8) != method || le32(bytes, local + 14) != crc
        || le32(bytes, local + 18) != compressed || le32(bytes, local + 22) != size {
        Some(Reason::HeaderMismatch("local header"))
    } else if data + compressed > start {
        Some(Reason::ArchiveInvalid)
    } else {
        None
    }
}

/// `reason` is the first one for which `bytes` are no archive of at most
/// `most` files: that of the end record, of the first file that has one, or
/// of the space that the files leave.
pub(super) open spec fn unread(bytes: Seq<u8>, most: int, reason: Reason) -> bool {
    let end = bytes.len() - 22;
    let (count, start) = (le16(bytes, end + 10), le32(bytes, end + 16) as int);
    match unended(bytes, most) {
        Some(fault) => reason == fault,
        None => exists|before: Seq<File>| #[trigger] in_place(bytes, start, before) && {
            let (listing, local) = (start + directory(before), records(before));
            &&& listing <= end && local <= start
            &&& if before.len() < count {
                unlisted(bytes, listing, end, local, start) == Some(reason)
            } else {
                before.len() == count && (listing != end || local != start) && reason is ArchiveInvalid
            }
        },
    }
}

/// The first files take no more room than all.
pub(super) proof fn lemma_first(files: Seq<File>, i: int)
    requires 0 <= i <= files.len(),
    ensures
        0 <= records(files.take(i)) <= records(files),
        0 <= directory(files.take(i)) <= directory(files),
    decreases files.len(),
{
    if i == files.len() {
        assert(files.take(i) =~= files);
        if i > 0 {
            lemma_first(files.drop_last(), i - 1);
            assert(files.drop_last().take(i - 1) =~= files.drop_last());
        }
    } else {
        lemma_first(files.drop_last(), i);
        assert(files.drop_last().take(i) =~= files.take(i));
    }
}

/// One more file adds its two records.
pub(super) proof fn lemma_next(files: Seq<File>, i: int)
    requires 0 <= i < files.len(),
    ensures
        records(files.take(i + 1)) == records(files.take(i)) + 30 + files[i].name.len() + files[i].data.len(),
        directory(files.take(i + 1)) == directory(files.take(i)) + 46 + files[i].name.len(),
{
    assert(files.take(i + 1).drop_last() =~= files.take(i));
    assert(files.take(i + 1).last() == files[i]);
}

fn u16_at(bytes: &[u8], at: usize) -> (value: u16)
    requires at + 2 <= bytes@.len(),
    ensures value == le16(bytes@, at as int),
{
    let pair = [bytes[at], bytes[at + 1]];
    assert(pair@ =~= bytes@.subrange(at as int, at + 2));
    u16::from_le_bytes(pair)
}

fn u32_at(bytes: &[u8], at: usize) -> (value: u32)
    requires at + 4 <= bytes@.len(),
    ensures value == le32(bytes@, at as int),
{
    let four = [bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]];
    assert(four@ =~= bytes@.subrange(at as int, at + 4));
    u32::from_le_bytes(four)
}

fn flags_of(name: &[u8]) -> (value: u16)
    ensures value == flags(name@),
{
    for byte in seen: name
        invariant
            seen.seq().len() == name@.len(),
            forall|i: int| 0 <= i < name@.len() ==> *(#[trigger] seen.seq()[i]) == name@[i],
            forall|i: int| 0 <= i < seen.index() ==> #[trigger] name@[i] < 0x80,
    {
        if *byte >= 0x80 {
            assert(name@[seen.index() as int] >= 0x80);
            return UTF8;
        }
    }
    0
}

/// Both records of `file` are in place and in their regions.
spec fn placed(bytes: Seq<u8>, listing: int, end: int, local: int, start: int, file: File) -> bool {
    &&& allowed(file)
    &&& listed(bytes, listing, file, local)
    &&& stored(bytes, local, file)
    &&& listing + 46 + file.name.len() <= end
    &&& local + 30 + file.name.len() + file.data.len() <= start
}

/// The file that the records at `listing` and `local` describe.
spec fn file_at(bytes: Seq<u8>, listing: int, local: int) -> File {
    let length = le16(bytes, listing + 28);
    let data = local + 30 + length;
    File {
        name: bytes.subrange(listing + 46, listing + 46 + length),
        method: le16(bytes, listing + 10),
        crc: le32(bytes, listing + 16),
        size: le32(bytes, listing + 24),
        attributes: le32(bytes, listing + 38),
        data: bytes.subrange(data, data + le32(bytes, listing + 20)),
    }
}

/// Only a file that is in place there has no reason against it.
proof fn lemma_unlisted(bytes: Seq<u8>, listing: int, end: int, local: int, start: int)
    requires 0 <= local <= start <= listing <= end <= bytes.len(),
    ensures
        match unlisted(bytes, listing, end, local, start) {
            Some(_) => forall|file: File| !placed(bytes, listing, end, local, start, file),
            None => placed(bytes, listing, end, local, start, file_at(bytes, listing, local)),
        },
{
    hide(le16);
    hide(le32);
    hide(flags);
    let fault = unlisted(bytes, listing, end, local, start);
    assert forall|file: File| placed(bytes, listing, end, local, start, file) implies fault is None by {
        assert(bytes.subrange(local + 30, local + 30 + file.name.len()) == bytes.subrange(listing + 46, listing + 46 + file.name.len()));
    }
}

/// Reads the file whose directory record is at `listing` and whose local
/// record is at `local`, where `start` and `end` limit the directory.
fn entry_at(bytes: &[u8], listing: usize, end: usize, local: usize, start: usize) -> (result: Result<Entry<'_>, Reason>)
    requires local <= start <= listing <= end <= bytes@.len(),
    ensures
        match result {
            Ok(entry) => {
                &&& unlisted(bytes@, listing as int, end as int, local as int, start as int) is None
                &&& file(entry) == file_at(bytes@, listing as int, local as int)
            },
            Err(reason) => unlisted(bytes@, listing as int, end as int, local as int, start as int) == Some(reason),
        },
{
    hide(le16);
    hide(le32);
    hide(flags);
    if end - listing < 46 || u32_at(bytes, listing) != LISTING_SIG {
        return Err(Reason::ArchiveInvalid);
    }
    let method = u16_at(bytes, listing + 10);
    let crc = u32_at(bytes, listing + 16);
    let compressed = u32_at(bytes, listing + 20);
    let size = u32_at(bytes, listing + 24);
    let name_len = usize::from(u16_at(bytes, listing + 28));
    let extra_len = usize::from(u16_at(bytes, listing + 30));
    let comment_len = usize::from(u16_at(bytes, listing + 32));
    let attributes = u32_at(bytes, listing + 38);
    let offset = u32_at(bytes, listing + 42);
    if end - listing - 46 < name_len + extra_len + comment_len {
        return Err(Reason::ArchiveInvalid);
    }
    let name = &bytes[listing + 46..listing + 46 + name_len];
    if extra_len != 0 {
        return Err(Reason::UnsupportedZipFeature("extra field"));
    }
    if comment_len != 0 {
        return Err(Reason::UnsupportedZipFeature("comment"));
    }
    if compressed == ZIP64 || size == ZIP64 || offset == ZIP64 {
        return Err(Reason::UnsupportedZipFeature("zip64"));
    }
    // The end record already says that there is a single disk; a record
    // that disagrees is malformed, and not a request for a feature.
    if u16_at(bytes, listing + 34) != 0 {
        return Err(Reason::ArchiveInvalid);
    }
    if method != 0 && method != 8 {
        return Err(Reason::UnsupportedZipFeature("method"));
    }
    let flags = u16_at(bytes, listing + 8);
    if flags != flags_of(name) {
        return Err(Reason::UnsupportedZipFeature(if flags & 0x0008 != 0 { "data descriptor" } else { "gp flag" }));
    }
    if method == 0 && compressed != size {
        return Err(Reason::HeaderMismatch("size"));
    }

    if offset as usize != local || start - local < 30 || u32_at(bytes, local) != LOCAL_SIG {
        return Err(Reason::ArchiveInvalid);
    }
    if u16_at(bytes, local + 28) != 0 {
        return Err(Reason::UnsupportedZipFeature("extra field"));
    }
    let local_name_len = usize::from(u16_at(bytes, local + 26));
    if start - local - 30 < local_name_len {
        return Err(Reason::ArchiveInvalid);
    }
    let data = local + 30 + local_name_len;
    let local_name = &bytes[local + 30..data];
    let same_name = local_name == name;
    assert(same_name == (local_name@ =~= name@));
    if !same_name
        || u16_at(bytes, local + 6) != flags
        || u16_at(bytes, local + 8) != method
        || u32_at(bytes, local + 14) != crc
        || u32_at(bytes, local + 18) != compressed
        || u32_at(bytes, local + 22) != size
    {
        return Err(Reason::HeaderMismatch("local header"));
    }
    if start - data < compressed as usize {
        return Err(Reason::ArchiveInvalid);
    }
    let data = &bytes[data..data + compressed as usize];
    Ok(Entry { name, method, crc, size, attributes, data })
}

/// The records at one place are those of one file.
proof fn lemma_one_file(bytes: Seq<u8>, listing: int, local: int, a: File, b: File)
    requires
        listed(bytes, listing, a, local),
        listed(bytes, listing, b, local),
        stored(bytes, local, a),
        stored(bytes, local, b),
    ensures a == b,
{
    assert(a.name =~= b.name);
    assert(a.data =~= b.data);
}

/// One more file in place after `files`.
proof fn lemma_push(bytes: Seq<u8>, start: int, files: Seq<File>, file: File)
    requires
        in_place(bytes, start, files),
        allowed(file),
        stored(bytes, records(files), file),
        listed(bytes, start + directory(files), file, records(files)),
    ensures
        in_place(bytes, start, files.push(file)),
        records(files.push(file)) == records(files) + 30 + file.name.len() + file.data.len(),
        directory(files.push(file)) == directory(files) + 46 + file.name.len(),
{
    let now = files.push(file);
    assert(now.drop_last() =~= files);
    assert forall|i: int| 0 <= i < now.len() implies {
        let file = #[trigger] now[i];
        let local = records(now.take(i));
        &&& allowed(file)
        &&& stored(bytes, local, file)
        &&& listed(bytes, start + directory(now.take(i)), file, local)
    } by {
        if i < files.len() {
            assert(now.take(i) =~= files.take(i));
            assert(now[i] == files[i]);
        } else {
            assert(now.take(i) =~= files);
        }
    }
}

/// `bytes` can only be the archive of `count` files that begin with `known`.
spec fn begins(bytes: Seq<u8>, count: int, known: Seq<File>) -> bool {
    forall|files: Seq<File>| #[trigger] archive(bytes, files) ==>
        files.len() == count && files.take(known.len() as int) == known
}

/// `count` files, whose directory is from `start` to `end`, fit the end
/// record of `bytes` and nothing else does.
spec fn outlined(bytes: Seq<u8>, count: int, start: int, end: int) -> bool {
    &&& 0 <= start <= end && end + 22 == bytes.len()
    &&& forall|files: Seq<File>| #[trigger] archive(bytes, files) ==>
        files.len() == count && records(files) == start && start + directory(files) == end
    &&& forall|files: Seq<File>| files.len() == count && records(files) == start && start + directory(files) == end
        ==> #[trigger] ended(bytes, end, files)
    &&& bytes.len() >= 42 ==> le32(bytes, bytes.len() - 42) != LOCATOR_SIG
}

/// If more files are to come, the next one is at the next place.
proof fn lemma_next_placed(bytes: Seq<u8>, count: int, start: int, end: int, known: Seq<File>)
    requires
        outlined(bytes, count, start, end),
        begins(bytes, count, known),
        known.len() < count,
    ensures
        forall|files: Seq<File>| #[trigger] archive(bytes, files) ==>
            placed(bytes, start + directory(known), end, records(known), start, files[known.len() as int]),
{
    let k = known.len() as int;
    assert forall|files: Seq<File>| #[trigger] archive(bytes, files) implies
        placed(bytes, start + directory(known), end, records(known), start, files[k]) by {
        lemma_first(files, k + 1);
        lemma_next(files, k);
    }
}

/// If `file` is at the next place, it is the next file of the archive.
proof fn lemma_begins(bytes: Seq<u8>, count: int, start: int, end: int, known: Seq<File>, file: File)
    requires
        outlined(bytes, count, start, end),
        begins(bytes, count, known),
        known.len() < count,
        placed(bytes, start + directory(known), end, records(known), start, file),
    ensures begins(bytes, count, known.push(file)),
{
    let k = known.len() as int;
    lemma_next_placed(bytes, count, start, end, known);
    assert forall|files: Seq<File>| #[trigger] archive(bytes, files) implies
        files.len() == count && files.take(k + 1) == known.push(file) by {
        lemma_one_file(bytes, start + directory(known), records(known), files[k], file);
        assert(files.take(k + 1) =~= files.take(k).push(files[k]));
    }
}

/// Before the first file is read, `begins` holds with none known.
proof fn lemma_begins_empty(bytes: Seq<u8>, count: int, start: int, end: int)
    requires outlined(bytes, count, start, end),
    ensures begins(bytes, count, seq![]),
{
    assert forall|files: Seq<File>| #[trigger] archive(bytes, files) implies files.take(0) == seq![] by {
        assert(files.take(0) =~= seq![]);
    }
}

/// Once `known` has all `count` files, `bytes` can be the archive of no
/// others, and are that of `known` exactly if their records fill the file
/// up to the end record.
proof fn lemma_whole(bytes: Seq<u8>, count: int, start: int, end: int, known: Seq<File>)
    requires
        outlined(bytes, count, start, end),
        begins(bytes, count, known),
        in_place(bytes, start, known),
        known.len() == count,
    ensures
        archive(bytes, known) == (records(known) == start && start + directory(known) == end),
        forall|files: Seq<File>| #[trigger] archive(bytes, files) ==> files == known,
{
    assert forall|files: Seq<File>| #[trigger] archive(bytes, files) implies files == known by {
        assert(files.take(count) =~= files);
    }
}

/// The end record has no reason against it only if it can be that of an
/// archive.
proof fn lemma_unended(bytes: Seq<u8>, most: int)
    ensures
        match unended(bytes, most) {
            Some(_) => forall|files: Seq<File>| #[trigger] archive(bytes, files) ==> files.len() > most,
            None => {
                let end = bytes.len() - 22;
                let (count, start) = (le16(bytes, end + 10), le32(bytes, end + 16));
                count <= most && outlined(bytes, count as int, start as int, end)
            },
        },
{
    hide(le16);
    hide(le32);
    hide(in_place);
    assert forall|files: Seq<File>| #[trigger] archive(bytes, files) implies {
        let end = bytes.len() - 22;
        &&& ended(bytes, end, files) && end == records(files) + directory(files)
        &&& records(files) >= 0 && directory(files) >= 0
        &&& end >= 20 ==> le32(bytes, end - 20) != LOCATOR_SIG
    } by {
        lemma_first(files, 0);
    }
}

/// How many files `bytes` says to have, and where their directory starts
/// and ends.
fn outline(bytes: &[u8], most: usize) -> (result: Result<(usize, usize, usize), Reason>)
    ensures
        match result {
            Ok((count, start, end)) => {
                &&& unended(bytes@, most as int) is None && end + 22 == bytes@.len()
                &&& count == le16(bytes@, end + 10) && start == le32(bytes@, end + 16) && start <= end
            },
            Err(reason) => unended(bytes@, most as int) == Some(reason),
        },
{
    hide(le16);
    hide(le32);
    if bytes.len() < 22 {
        return Err(Reason::ArchiveInvalid);
    }
    let end = bytes.len() - 22;
    if u32_at(bytes, end) != END_SIG || u16_at(bytes, end + 4) != 0 || u16_at(bytes, end + 6) != 0
        || u16_at(bytes, end + 20) != 0 {
        return Err(Reason::ArchiveInvalid);
    }
    let count_here = u16_at(bytes, end + 8);
    let count = u16_at(bytes, end + 10);
    let size = u32_at(bytes, end + 12);
    let start = u32_at(bytes, end + 16);
    // The reason table names zip64, so look for it before the counts are
    // compared.
    if count_here == ZIP64_COUNT || count == ZIP64_COUNT || size == ZIP64 || start == ZIP64 {
        return Err(Reason::UnsupportedZipFeature("zip64"));
    }
    if end >= 20 && u32_at(bytes, end - 20) == LOCATOR_SIG {
        return Err(Reason::ArchiveInvalid);
    }
    let start = start as usize;
    if count_here != count || start > end || end - start != size as usize {
        return Err(Reason::ArchiveInvalid);
    }
    let count = usize::from(count);
    if count > most {
        return Err(Reason::TooManyEntries);
    }
    Ok((count, start, end))
}

/// The files of an archive, or why `bytes` is not one with at most `most`.
pub(super) fn entries(bytes: &[u8], most: usize) -> (result: Result<Vec<Entry<'_>>, Reason>)
    ensures
        match result {
            Ok(entries) => {
                &&& archive(bytes@, files(entries@)) && entries@.len() <= most
                &&& forall|i: int| 0 <= i < entries@.len() ==> known((#[trigger] entries@[i]).method)
            },
            Err(reason) => {
                &&& forall|files: Seq<File>| #[trigger] archive(bytes@, files) ==> files.len() > most
                &&& unread(bytes@, most as int, reason)
            },
        },
{
    hide(archive);
    hide(outlined);
    hide(in_place);
    hide(begins);
    hide(unended);
    hide(unlisted);
    proof {
        lemma_unended(bytes@, most as int);
    }
    let (count, start, end) = outline(bytes, most)?;
    let mut entries: Vec<Entry<'_>> = Vec::with_capacity(count);
    let mut listing = start;
    let mut local = 0;
    proof {
        reveal(outlined);
        reveal(in_place);
        assert(files(entries@) =~= seq![]);
        lemma_begins_empty(bytes@, count as int, start as int, end as int);
    }
    while entries.len() < count
        invariant
            entries@.len() <= count <= most,
            outlined(bytes@, count as int, start as int, end as int),
            unended(bytes@, most as int) is None,
            end + 22 == bytes@.len() && count == le16(bytes@, end + 10) && start == le32(bytes@, end + 16),
            forall|i: int| 0 <= i < entries@.len() ==> known((#[trigger] entries@[i]).method),
            local <= start <= listing <= end <= bytes@.len(),
            local == records(files(entries@)),
            listing == start + directory(files(entries@)),
            in_place(bytes@, start as int, files(entries@)),
            begins(bytes@, count as int, files(entries@)),
        decreases count - entries.len(),
    {
        let ghost before = files(entries@);
        proof {
            lemma_next_placed(bytes@, count as int, start as int, end as int, before);
            lemma_unlisted(bytes@, listing as int, end as int, local as int, start as int);
        }
        let entry = entry_at(bytes, listing, end, local, start)?;
        proof {
            lemma_push(bytes@, start as int, before, file(entry));
            lemma_begins(bytes@, count as int, start as int, end as int, before, file(entry));
        }
        listing += 46 + entry.name.len();
        local += 30 + entry.name.len() + entry.data.len();
        entries.push(entry);
        assert(files(entries@) =~= before.push(file(entry)));
    }
    proof {
        lemma_whole(bytes@, count as int, start as int, end as int, files(entries@));
    }
    if listing != end || local != start {
        return Err(Reason::ArchiveInvalid);
    }
    Ok(entries)
}

/// What a reader finds that starts at `at` and never looks at the
/// directory: the name and the data of each local record.
pub(super) open spec fn streamed(bytes: Seq<u8>, at: int) -> Seq<(Seq<u8>, Seq<u8>)>
    decreases bytes.len() - at,
{
    let extra = at + 30 + le16(bytes, at + 26);
    let data = extra + le16(bytes, at + 28);
    let next = data + le32(bytes, at + 18);
    if at < 0 || next > bytes.len() || le32(bytes, at) != LOCAL_SIG {
        seq![]
    } else {
        seq![(bytes.subrange(at + 30, extra), bytes.subrange(data, next))] + streamed(bytes, next)
    }
}

pub(super) open spec fn parts(files: Seq<File>) -> Seq<(Seq<u8>, Seq<u8>)> {
    files.map_values(|file: File| (file.name, file.data))
}

/// A reader that never looks at the directory finds the files that it lists.
pub(super) proof fn lemma_streamed(bytes: Seq<u8>, files: Seq<File>)
    requires archive(bytes, files),
    ensures streamed(bytes, 0) == parts(files),
{
    lemma_streamed_from(bytes, files, 0);
    assert(files.skip(0) =~= files);
}

/// It finds `file` first where the local record of `file` is.
proof fn lemma_streamed_file(bytes: Seq<u8>, at: int, file: File)
    requires
        stored(bytes, at, file),
        0 <= at,
        at + 30 + file.name.len() + file.data.len() <= bytes.len(),
    ensures
        streamed(bytes, at) == seq![(file.name, file.data)]
            + streamed(bytes, at + 30 + file.name.len() + file.data.len()),
{
}

/// It finds none at the end of the local records.
proof fn lemma_streamed_end(bytes: Seq<u8>, files: Seq<File>)
    requires archive(bytes, files),
    ensures streamed(bytes, records(files)) == Seq::<(Seq<u8>, Seq<u8>)>::empty(),
{
    // What follows is the directory, or the end record if there is none.
    if files.len() > 0 {
        assert(files.take(0) =~= seq![]);
        assert(listed(bytes, records(files) + directory(files.take(0)), files[0], records(files.take(0))));
    }
}

/// The local record of file `i`.
proof fn lemma_stored(bytes: Seq<u8>, files: Seq<File>, i: int)
    requires
        archive(bytes, files),
        0 <= i < files.len(),
    ensures
        stored(bytes, records(files.take(i)), files[i]),
        0 <= records(files.take(i)),
        records(files.take(i + 1)) == records(files.take(i)) + 30 + files[i].name.len() + files[i].data.len(),
        records(files.take(i + 1)) <= bytes.len(),
{
    lemma_first(files, i);
    lemma_first(files, i + 1);
    lemma_next(files, i);
}

proof fn lemma_streamed_from(bytes: Seq<u8>, files: Seq<File>, i: int)
    requires
        archive(bytes, files),
        0 <= i <= files.len(),
    ensures streamed(bytes, records(files.take(i))) == parts(files.skip(i)),
    decreases files.len() - i,
{
    hide(archive);
    hide(stored);
    hide(streamed);
    hide(records);
    if i < files.len() {
        lemma_streamed_from(bytes, files, i + 1);
        lemma_stored(bytes, files, i);
        lemma_streamed_file(bytes, records(files.take(i)), files[i]);
        assert(parts(files.skip(i)) =~= seq![(files[i].name, files[i].data)] + parts(files.skip(i + 1)));
    } else {
        lemma_streamed_end(bytes, files);
        assert(files.take(i) =~= files);
        assert(parts(files.skip(i)) =~= seq![]);
    }
}

} // verus!
