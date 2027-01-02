//! What the client's extractor makes of an archive that passes a scan.
//!
//! `docs/remote-registry.md` ("Server checks versus client extraction")
//! promises that the client's rules refuse no archive that the verifier
//! accepts with its default limits.  [`lemma_client_takes`] proves it from
//! the contracts of both sides, under these premises:
//!
//! - the archive is no larger than the client's cap on an archive file;
//! - the client extracts without options, as it does a package with sources of
//!   its own; from a recipe it leaves out a file if its path, or a directory
//!   above it, differs from an earlier one only by case or normalization;
//! - `text` is the decoding of UTF-8;
//! - to list the files the zip parser reads the directory once and at most
//!   128 KiB besides; it gives them in order, with the names and sizes there
//!   and a mode that is [`mode_of`] their attributes, takes none for a
//!   directory whose name does not end in a slash, and reports none as doubled
//!   or overlapping if their names differ and their records follow each other;
//! - the client's decoder reads each file to its end without an error, and its
//!   size is the one declared, as the verifier's decoder said.
//!
//! The file system is not part of it, and can refuse what the rules accept,
//! such as a name that is too long for it.
//!
//! The last two premises are about the `zip` crate.  `tests/verify.rs` checks
//! what follows from them on real archives (`the_client_extracts_*`), and
//! `cabin-artifact` what the parser reads.

use cabin_artifact::extract::MAX_TOTAL_BYTES;
use cabin_artifact::extract::plain::{self, Listed};
use cabin_fs::path::{above, components, joined};
use cabin_package::archive::{MAX_ENTRIES, MAX_PATH_BYTES};
use vstd::prelude::*;
use vstd::utf8::encode_utf8;

use super::layout::{File, archive, directory, records};
use super::names::{
    Names, accepted, describes, directories, in_order, leading, misplaced, named_as, parted,
    placed, reads, regular, spelled, texts, usable,
};
use super::{Contents, Decoded, Entry, scanned};
use crate::{Limits, Reason};

verus! {

/// `mode` can stand for `attributes`: it has the type in their upper half,
/// or that of a file or a directory by the DOS attributes, or is absent.
pub(super) open spec fn mode_of(attributes: u32, mode: Option<u32>) -> bool {
    mode matches Some(mode) ==> {
        ||| mode & 0o170_000 == attributes >> 16 & 0o170_000
        ||| mode & 0o170_000 == 0o100_000
        ||| mode & 0o170_000 == 0o040_000
    }
}

/// What the client hears of `files`, by their names and modes.
pub(super) open spec fn listing(files: Seq<File>, names: Seq<Seq<char>>, modes: Seq<Option<u32>>) -> Seq<Listed> {
    Seq::new(files.len(), |i: int| Listed { name: names[i], mode: modes[i], size: files[i].size as nat })
}

/// The first `n` directories are none of the files, and at most `most`.
proof fn lemma_placed<F: Fn(&str) -> String>(dirs: Seq<Seq<char>>, n: int, found: Names, most: usize, fold: F)
    requires
        0 <= n <= dirs.len(),
        placed(dirs, dirs.len() as int, found, most, fold),
    ensures
        dirs.take(n).to_set().len() <= most,
        forall|path: Seq<char>| #[trigger] dirs.take(n).contains(path) ==> !texts(found.files).contains(path),
    decreases n,
{
    if n > 0 {
        lemma_placed(dirs, n - 1, found, most, fold);
        assert(misplaced(dirs, n - 1, texts(found.files), found.folded@, most as int, fold, None));
        let (before, all, last) = (dirs.take(n - 1), dirs.take(n), dirs[n - 1]);
        assert(all =~= before.push(last));
        assert(!texts(found.files).contains(last)) by {
            if before.contains(last) {}
        }
        assert forall|path: Seq<char>| #[trigger] all.contains(path) implies !texts(found.files).contains(path) by {
            let i = choose|i: int| 0 <= i < all.len() && all[i] == path;
            if i < n - 1 {
                assert(before[i] == path);
                assert(before.contains(path));
            }
        }
        if before.contains(last) {
            assert(all.to_set() =~= before.to_set());
        }
    } else {
        assert(dirs.take(0).to_set() =~= Set::empty());
    }
}

/// Every directory above one of `names` is among theirs.
proof fn lemma_leading(names: Seq<Seq<char>>, i: int, path: Seq<char>)
    requires 0 <= i < names.len() && above(path, components(names[i])),
    ensures directories(names).contains(path),
    decreases names.len(),
{
    let (before, own) = (directories(names.drop_last()), leading(components(names.last())));
    if i < names.len() - 1 {
        lemma_leading(names.drop_last(), i, path);
        let k = choose|k: int| 0 <= k < before.len() && before[k] == path;
        assert((before + own)[k] == path);
    } else {
        let parts = components(names[i]);
        let k = choose|k: int| 0 < k < parts.len() && path == joined(#[trigger] parts.take(k));
        assert(own[k - 1] == path);
        assert((before + own)[before.len() + k - 1] == path);
    }
}

/// The names of a set are those that it spells in order.
proof fn lemma_spelled(files: Contents, order: Seq<&String>, name: Seq<char>)
    requires in_order(files, order) && texts(files).contains(name),
    ensures spelled(order).contains(name),
{
    let text = choose|text: String| files@.contains(text) && text.deep_view() == name;
    assert(order.unref().contains(text));
    let i = choose|i: int| 0 <= i < order.len() && order.unref()[i] == text;
    assert(spelled(order)[i] == name);
}

proof fn lemma_total(files: Seq<File>, names: Seq<Seq<char>>, modes: Seq<Option<u32>>)
    requires names.len() == files.len() && modes.len() == files.len(),
    ensures
        plain::total(listing(files, names, modes)) == super::contents::declared(files),
        forall|i: int| 0 <= i < files.len() ==> (#[trigger] files[i]).size <= super::contents::declared(files),
    decreases files.len(),
{
    if files.len() > 0 {
        let less = listing(files.drop_last(), names.drop_last(), modes.drop_last());
        lemma_total(files.drop_last(), names.drop_last(), modes.drop_last());
        assert(listing(files, names, modes).drop_last() =~= less);
        assert forall|i: int| 0 <= i < files.len() implies (#[trigger] files[i]).size <= super::contents::declared(files) by {
            if i < files.len() - 1 { assert(files.drop_last()[i] == files[i]); }
        }
    }
}

proof fn lemma_kind(attributes: u32, mode: Option<u32>)
    requires regular(attributes) && mode_of(attributes, mode),
    ensures plain::unremarkable(mode),
{
}

/// The directory of up to `n` files whose names keep to `longest` bytes.
proof fn lemma_directory(files: Seq<File>, longest: int)
    requires forall|i: int| 0 <= i < files.len() ==> (#[trigger] files[i]).name.len() <= longest,
    ensures directory(files) <= files.len() * (46 + longest),
    decreases files.len(),
{
    if files.len() > 0 {
        let less = files.drop_last();
        assert forall|i: int| 0 <= i < less.len() implies (#[trigger] less[i]).name.len() <= longest by {
            assert(less[i] == files[i]);
        }
        lemma_directory(less, longest);
        assert(files.last() == files[files.len() - 1]);
        assert(files.len() * (46 + longest) == less.len() * (46 + longest) + (46 + longest)) by (nonlinear_arith)
            requires files.len() == less.len() + 1;
    }
}

/// The client, for which the parser gives the `files` of an accepted
/// archive these `names` and `modes`, writes each file to the path that is
/// its name, and refuses nothing.
#[verifier::prophetic]
pub(super) open spec fn taken<F: Fn(&str) -> String>(
    bytes: Seq<u8>, files: Seq<File>, names: Seq<Seq<char>>, modes: Seq<Option<u32>>, fold: F,
) -> bool {
    &&& plain::ends(bytes, files.len() as u16, records(files))
    &&& directory(files) <= plain::directory_cap(bytes.len())
    &&& plain::extracts(listing(files, names, modes), bytes.len(), fold)
}

/// `files` are those of the archive, `names` are how the client reads their
/// names, and it takes them whatever modes it is given for them.
#[verifier::prophetic]
pub(super) open spec fn welcome<F: Fn(&str) -> String>(
    bytes: Seq<u8>, files: Seq<File>, names: Seq<Seq<char>>, found: Contents, fold: F,
) -> bool {
    &&& archive(bytes, files) && names.len() == files.len() && names.to_set() == texts(found)
    &&& forall|i: int| 0 <= i < files.len() ==> (#[trigger] files[i]).name == encode_utf8(names[i])
    &&& forall|modes: Seq<Option<u32>>| modes.len() == files.len()
        && (forall|i: int| 0 <= i < files.len() ==> mode_of(files[i].attributes, #[trigger] modes[i]))
            ==> #[trigger] taken(bytes, files, names, modes, fold)
}

/// What a scan knows of the `files` that it accepts: their `names`, and the
/// directories above them.
spec fn settled(files: Seq<File>, names: Seq<Seq<char>>, dirs: Set<Seq<char>>, found: Contents) -> bool {
    &&& names.len() == files.len() <= MAX_ENTRIES && dirs.len() <= MAX_ENTRIES
    &&& names.to_set() == texts(found)
    &&& forall|i: int| 0 <= i < files.len() ==> {
        let name = #[trigger] names[i];
        &&& files[i].name == encode_utf8(name) && files[i].name.len() <= MAX_PATH_BYTES
        &&& usable(name) && regular(files[i].attributes) && !dirs.contains(name)
        &&& forall|path: Seq<char>| #[trigger] above(path, components(name)) ==> dirs.contains(path)
    }
    &&& forall|i: int, j: int| 0 <= i < j < files.len() ==> #[trigger] names[i] != #[trigger] names[j]
}

proof fn lemma_settled<Text, Fold>(files: Seq<File>, known: Names, text: Text, fold: Fold)
    where
        Text: Fn(&[u8]) -> Option<String>,
        Fold: Fn(&str) -> String,
    requires
        files.len() <= MAX_ENTRIES,
        named_as(files, MAX_PATH_BYTES, text, fold, Ok(known)),
        parted(known, MAX_ENTRIES, fold, Ok(())),
        forall|raw: Seq<u8>, name: Seq<char>| #[trigger] reads(text, raw, Some(name)) ==> raw == encode_utf8(name),
    ensures exists|names: Seq<Seq<char>>, dirs: Set<Seq<char>>| #[trigger] settled(files, names, dirs, known.files),
{
    let (names, folds) = choose|names: Seq<Seq<char>>, folds: Seq<Seq<char>>| {
        &&& #[trigger] accepted(files, names, folds, MAX_PATH_BYTES as int, text, fold)
        &&& names.len() == files.len() && describes(known, names, folds)
    };
    let order = choose|order: Seq<&String>| #[trigger] in_order(known.files, order)
        && placed(directories(spelled(order)), directories(spelled(order)).len() as int, known, MAX_ENTRIES, fold);
    let all = directories(spelled(order));
    let dirs = all.to_set();
    lemma_placed(all, all.len() as int, known, MAX_ENTRIES, fold);
    assert(all.take(all.len() as int) =~= all);
    assert forall|i: int| 0 <= i < files.len() implies {
        let name = #[trigger] names[i];
        &&& files[i].name == encode_utf8(name) && files[i].name.len() <= MAX_PATH_BYTES
        &&& usable(name) && regular(files[i].attributes) && !dirs.contains(name)
        &&& forall|path: Seq<char>| #[trigger] above(path, components(name)) ==> dirs.contains(path)
    } by {
        assert(names.to_set().contains(names[i]));
        assert(reads(text, files[i].name, Some(names[i])));
        lemma_spelled(known.files, order, names[i]);
        let at = choose|at: int| 0 <= at < spelled(order).len() && spelled(order)[at] == names[i];
        assert forall|path: Seq<char>| #[trigger] above(path, components(names[i])) implies dirs.contains(path) by {
            lemma_leading(spelled(order), at, path);
        }
        if all.contains(names[i]) {}
    }
    assert forall|i: int, j: int| 0 <= i < j < files.len() implies #[trigger] names[i] != #[trigger] names[j] by {
        assert(names.take(j)[i] == names[i]);
    }
    assert(settled(files, names, dirs, known.files));
}

proof fn lemma_taken<F: Fn(&str) -> String>(
    bytes: Seq<u8>, files: Seq<File>, names: Seq<Seq<char>>, dirs: Set<Seq<char>>, modes: Seq<Option<u32>>, found: Contents, fold: F,
)
    requires
        archive(bytes, files) && settled(files, names, dirs, found),
        bytes.len() <= MAX_TOTAL_BYTES,
        super::contents::declared(files) <= super::budget::cap(bytes.len(), Limits::shipped()),
        modes.len() == files.len(),
        forall|i: int| 0 <= i < files.len() ==> mode_of(files[i].attributes, #[trigger] modes[i]),
    ensures taken(bytes, files, names, modes, fold),
{
    hide(super::layout::archive);
    hide(records);
    hide(directory);
    Limits::lemma_shipped();
    let all = listing(files, names, modes);
    assert forall|i: int| 0 <= i < files.len() implies (#[trigger] files[i]).name.len() <= MAX_PATH_BYTES by {
        assert(names[i] == names[i]);
    }
    lemma_directory(files, MAX_PATH_BYTES as int);
    assert(files.len() * (46 + MAX_PATH_BYTES) <= MAX_ENTRIES * (46 + MAX_PATH_BYTES)) by (nonlinear_arith)
        requires files.len() <= MAX_ENTRIES;
    plain::lemma_directory_cap(bytes.len());
    lemma_ending(bytes, files);
    lemma_total(files, names, modes);
    assert(plain::total(all) <= 32 * bytes.len() || plain::total(all) <= cabin_artifact::extract::RATIO_FLOOR_BYTES) by {
        assert(Limits::shipped().ratio_cap * bytes.len() == 10 * bytes.len());
    }
    assert(plain::plain(all, dirs)) by {
        assert forall|i: int| 0 <= i < all.len() implies plain::unremarkable((#[trigger] all[i]).mode) by {
            assert(names[i] == all[i].name && modes[i] == all[i].mode);
            lemma_kind(files[i].attributes, modes[i]);
        }
        assert forall|i: int, j: int| 0 <= i < j < all.len() implies (#[trigger] all[i]).name != (#[trigger] all[j]).name by {
            assert(names[i] == all[i].name && names[j] == all[j].name);
        }
        assert forall|i: int| 0 <= i < all.len() implies usable((#[trigger] all[i]).name) by {
            assert(names[i] == all[i].name);
        }
    }
    assert forall|i: int| 0 <= i < all.len() implies (#[trigger] all[i]).size <= cabin_artifact::extract::MAX_ENTRY_BYTES by {
        assert(all[i].size == files[i].size);
    }
    plain::lemma_extracts(all, dirs, bytes.len(), fold);
}

pub(super) proof fn lemma_client_takes<Text, Fold, Decode>(
    bytes: Seq<u8>, text: Text, fold: Fold, decode: Decode, found: (Vec<u8>, Contents),
)
    where
        Text: Fn(&[u8]) -> Option<String>,
        Fold: Fn(&str) -> String,
        Decode: Fn(&Entry<'_>, u64, bool) -> Result<Decoded, Reason>,
    requires
        scanned(bytes, Limits::shipped(), text, fold, decode, Ok(found)),
        bytes.len() <= MAX_TOTAL_BYTES,
        forall|raw: Seq<u8>, name: Seq<char>| #[trigger] reads(text, raw, Some(name)) ==> raw == encode_utf8(name),
    ensures exists|files: Seq<File>, names: Seq<Seq<char>>| #[trigger] welcome(bytes, files, names, found.1, fold),
{
    hide(super::layout::archive);
    hide(named_as);
    hide(parted);
    hide(settled);
    Limits::lemma_shipped();
    let limits = Limits::shipped();
    let files = choose|files: Seq<File>| #[trigger] archive(bytes, files) && files.len() <= limits.max_entries
        && exists|names: Names| #[trigger] super::passes(files, bytes.len(), limits, text, fold, decode, names, found);
    let known = choose|names: Names| #[trigger] super::passes(files, bytes.len(), limits, text, fold, decode, names, found);
    lemma_settled(files, known, text, fold);
    let (names, dirs) = choose|names: Seq<Seq<char>>, dirs: Set<Seq<char>>| #[trigger] settled(files, names, dirs, known.files);
    assert forall|modes: Seq<Option<u32>>| modes.len() == files.len()
        && (forall|i: int| 0 <= i < files.len() ==> mode_of(files[i].attributes, #[trigger] modes[i]))
        implies #[trigger] taken(bytes, files, names, modes, fold) by
    {
        lemma_taken(bytes, files, names, dirs, modes, found.1, fold);
    }
    assert(names.len() == files.len() && names.to_set() == texts(found.1)
        && forall|i: int| 0 <= i < files.len() ==> (#[trigger] files[i]).name == encode_utf8(names[i])) by
    {
        reveal(settled);
        assert forall|i: int| 0 <= i < files.len() implies (#[trigger] files[i]).name == encode_utf8(names[i]) by {
            assert(names[i] == names[i]);
        }
    }
    assert(welcome(bytes, files, names, found.1, fold));
}

/// The directory of an archive with files starts with the record of one.
proof fn lemma_opening(bytes: Seq<u8>, files: Seq<File>)
    requires archive(bytes, files) && files.len() > 0,
    ensures super::layout::le32(bytes, records(files)) == super::layout::LISTING_SIG && directory(files) >= 46,
{
    hide(records);
    hide(directory);
    super::layout::lemma_first(files, 1);
    super::layout::lemma_next(files, 0);
    lemma_nothing(files);
    let first = files[0];
    assert(super::layout::listed(bytes, records(files) + directory(files.take(0)), first, records(files.take(0))));
}

proof fn lemma_nothing(files: Seq<File>)
    ensures records(files.take(0)) == 0 && directory(files.take(0)) == 0,
{
}

/// The client settles on the end record of an archive.
proof fn lemma_ending(bytes: Seq<u8>, files: Seq<File>)
    requires archive(bytes, files) && files.len() <= MAX_ENTRIES && bytes.len() <= MAX_TOTAL_BYTES,
    ensures plain::ends(bytes, files.len() as u16, records(files)),
{
    hide(records);
    hide(directory);
    hide(super::layout::in_place);
    super::layout::lemma_first(files, 0);
    lemma_nothing(files);
    if files.len() > 0 {
        lemma_opening(bytes, files);
    }
    plain::lemma_ends(bytes, files.len() as u16, records(files));
}

} // verus!
