//! A zip that no rule of the extraction refuses.
//!
//! The registry verifier proves with [`lemma_extracts`] and [`lemma_ends`]
//! that the extractor, with its released limits and no options, takes each
//! archive of at most `MAX_TOTAL_BYTES` bytes that the verifier accepts under
//! its default limits.  The lemmas use the contracts of
//! `Extraction::read_limit` and `Extraction::finish`, and for the other
//! proved functions that a zip goes through the specifications that their
//! contracts promise.  A rule in any of these that refuses such an archive
//! breaks them here.  They do not notice a function that stops promising its
//! specification, or a check in the code around the proved functions.  How
//! the zip parser and the decoder read an archive, and what the file system
//! does, is not part of them.

use cabin_fs::path::{above, components, joined, lemma_joined, portable};
use vstd::prelude::*;
use vstd::utf8::encode_utf8;

use super::end_record::{EndRecordError, LISTING_SIG, le16, le32, read, signed};
use super::path::{Fate, counts, fate, kept};
use super::plan::{
    Extraction, Kind, Refusal, begun, charged, counted, entered, for_zip, kind_of, named_as,
    settled,
};
use super::tree::{Claim, described, makes};
use super::{
    ExtractLimits, MAX_ENTRIES, MAX_ENTRY_BYTES, MAX_PATH_BYTES, SafeExtractOptions, WINDOW,
};

verus! {

/// What the extraction hears of an entry whose name does not end in a slash.
pub ghost struct Listed {
    pub name: Seq<char>,
    /// The Unix mode, if there is one.
    pub mode: Option<u32>,
    pub size: nat,
}

/// With this mode, or without one, the name alone tells a file from a
/// directory.
pub open spec fn unremarkable(mode: Option<u32>) -> bool {
    mode matches Some(mode) ==> mode & 0o170_000 == 0 || mode & 0o170_000 == 0o100_000 || mode & 0o170_000 == 0o040_000
}

/// Each of `files` has a name of its own that is portable, and all the
/// directories above them are in `dirs`, which has none of the files.
pub open spec fn plain(files: Seq<Listed>, dirs: Set<Seq<char>>) -> bool {
    &&& files.len() <= MAX_ENTRIES && dirs.len() <= MAX_ENTRIES
    &&& forall|i: int| 0 <= i < files.len() ==> {
        let name = (#[trigger] files[i]).name;
        &&& encode_utf8(name).len() <= MAX_PATH_BYTES
        &&& name.len() > 0 && name[0] != '/'
        &&& forall|k: int| 0 <= k < components(name).len() ==> {
            let part = #[trigger] components(name)[k];
            part.len() > 0 && part != "."@ && portable(part)
        }
        &&& unremarkable(files[i].mode)
        &&& !dirs.contains(name)
        &&& forall|path: Seq<char>| #[trigger] above(path, components(name)) ==> dirs.contains(path)
    }
    &&& forall|i: int, j: int| 0 <= i < j < files.len() ==> (#[trigger] files[i]).name != (#[trigger] files[j]).name
}

pub open spec fn total(files: Seq<Listed>) -> nat
    decreases files.len(),
{
    if files.len() == 0 { 0 } else { total(files.drop_last()) + files.last().size }
}

/// What `safe_extract_zip` does without any option.
spec fn ordinary() -> SafeExtractOptions<'static> {
    SafeExtractOptions { strip_prefix: None, skip_symlinks: false, skip_case_collisions: false, skip_excluded_names: false }
}

/// `file` can take the extraction from `before` to `after`, written with the
/// size that it declares.
#[verifier::prophetic]
spec fn handled<F: Fn(&str) -> String>(before: Extraction<'static>, after: Extraction<'static>, file: Listed, fold: F) -> bool {
    exists|within: Extraction<'static>, path: String| {
        &&& #[trigger] entered(before, within, file.name, kind_of(file.mode, false), true, fold, Ok(Some(path)))
        &&& charged(within, after, file.size as u64, file.size as u64, Ok(()))
    }
}

/// `state` is one that the extraction of a zip of `files` can be in after
/// the first `n` of them.
#[verifier::prophetic]
spec fn reached<F: Fn(&str) -> String>(state: Extraction<'static>, files: Seq<Listed>, limits: ExtractLimits, fold: F, n: int) -> bool
    decreases n,
{
    if n <= 0 {
        exists|fresh: Extraction<'static>| #[trigger] begun(fresh, ordinary(), limits)
            && counted(fresh, state, files.len() as usize, Ok(()))
    } else {
        exists|before: Extraction<'static>| #[trigger] handled(before, state, files[n - 1], fold)
            && reached(before, files, limits, fold, n - 1)
    }
}

/// The limits that the client applies to a zip of `compressed` bytes.
spec fn applied(compressed: nat) -> ExtractLimits {
    for_zip(ExtractLimits::shipped(), compressed as int)->Some_0
}

/// With its released limits and no options, the extraction of a zip of
/// `compressed` bytes gives each of `files` the path that is its name, reads
/// past its size, and refuses nothing, whatever it answers within its
/// contracts.
#[verifier::prophetic]
pub closed spec fn extracts<F: Fn(&str) -> String>(files: Seq<Listed>, compressed: nat, fold: F) -> bool {
    &&& for_zip(ExtractLimits::shipped(), compressed as int) is Some
    &&& {
        let limits = applied(compressed);
        &&& forall|fresh: Extraction<'static>, state: Extraction<'static>, result: Result<(), Refusal>|
            #[trigger] begun(fresh, ordinary(), limits) && #[trigger] counted(fresh, state, files.len() as usize, result)
                ==> result is Ok
        &&& forall|n: int, before: Extraction<'static>, within: Extraction<'static>, result: Result<Option<String>, Refusal>|
            0 <= n < files.len() && #[trigger] reached(before, files, limits, fold, n)
                && #[trigger] entered(before, within, files[n].name, kind_of(files[n].mode, false), true, fold, result)
                ==> result is Ok && result->Ok_0 is Some && result->Ok_0->Some_0@ == files[n].name
        &&& forall|n: int, before: Extraction<'static>, within: Extraction<'static>, state: Extraction<'static>,
            path: String, result: Result<(), Refusal>|
            0 <= n < files.len() && #[trigger] reached(before, files, limits, fold, n)
                && #[trigger] entered(before, within, files[n].name, kind_of(files[n].mode, false), true, fold, Ok(Some(path)))
                && #[trigger] charged(within, state, files[n].size as u64, files[n].size as u64, result)
                ==> result is Ok
        &&& forall|n: int, before: Extraction<'static>, within: Extraction<'static>, path: String, most: u64|
            0 <= n < files.len() && #[trigger] reached(before, files, limits, fold, n)
                && #[trigger] entered(before, within, files[n].name, kind_of(files[n].mode, false), true, fold, Ok(Some(path)))
                && #[trigger] call_ensures(Extraction::<'static>::read_limit, (&within,), most)
                ==> files[n].size < most
        &&& forall|state: Extraction<'static>, result: Result<(), Refusal>|
            reached(state, files, limits, fold, files.len() as int)
                && #[trigger] call_ensures(Extraction::<'static>::finish, (&state,), result)
                ==> result is Ok
    }
}

spec fn claims(files: Seq<Listed>, n: int) -> Seq<Claim> {
    Seq::new(n as nat, |i: int| Claim { parts: components(files[i].name), dir: false, folds: None })
}

/// What [`plain`] and the sizes of `files` come to.
spec fn fit(files: Seq<Listed>, dirs: Set<Seq<char>>, limits: ExtractLimits) -> bool {
    &&& plain(files, dirs)
    &&& limits.max_entries == MAX_ENTRIES && limits.max_path_bytes == MAX_PATH_BYTES && limits.max_entry_bytes == MAX_ENTRY_BYTES
    &&& forall|i: int| 0 <= i < files.len() ==> (#[trigger] files[i]).size <= MAX_ENTRY_BYTES
    &&& total(files) <= limits.max_total_bytes
}

proof fn lemma_all_kept(parts: Seq<Seq<char>>)
    requires forall|k: int| 0 <= k < parts.len() ==> (#[trigger] parts[k]).len() > 0 && parts[k] != "."@,
    ensures parts.filter(counts()) == parts,
    decreases parts.len(),
{
    reveal(Seq::filter);
    if parts.len() > 0 {
        lemma_all_kept(parts.drop_last());
        assert(parts.last() == parts[parts.len() - 1]);
        assert(parts.drop_last().push(parts.last()) =~= parts);
    }
}

/// A plain name says where its file goes.
proof fn lemma_destined(state: Extraction<'static>, files: Seq<Listed>, dirs: Set<Seq<char>>, limits: ExtractLimits, n: int)
    requires
        fit(files, dirs, limits) && 0 <= n < files.len(),
        state.options() == ordinary() && state.limits() == limits,
    ensures
        kind_of(files[n].mode, false) is File,
        state.early(files[n].name, Kind::File, true) is None,
        fate(files[n].name, None, false) == Fate::At(components(files[n].name)),
        named_as(files[n].name, Kind::File, ordinary()),
        joined(components(files[n].name)) == files[n].name,
{
    let name = files[n].name;
    lemma_all_kept(components(name));
    lemma_joined(name);
    assert(kept(name) == components(name));
    assert(components(name).last() == components(name)[components(name).len() - 1]);
}

/// The state after `n` files has these and nothing else.
proof fn lemma_reached<F: Fn(&str) -> String>(
    state: Extraction<'static>, files: Seq<Listed>, dirs: Set<Seq<char>>, limits: ExtractLimits, fold: F, n: int,
)
    requires fit(files, dirs, limits) && 0 <= n <= files.len() && reached(state, files, limits, fold, n),
    ensures
        state.holds() && state.options() == ordinary() && state.limits() == limits,
        state.written() == total(files.take(n)) <= total(files),
        state.tree().claims() == claims(files, n),
        described(state.tree().claims(), state.tree().files(), state.tree().dirs()),
    decreases n,
{
    lemma_part(files, n);
    if n == 0 {
        assert(files.take(0) =~= seq![]);
        assert(state.tree().claims() =~= claims(files, 0));
    } else {
        let file = files[n - 1];
        let before = choose|before: Extraction<'static>| #[trigger] handled(before, state, file, fold)
            && reached(before, files, limits, fold, n - 1);
        let (within, path) = choose|within: Extraction<'static>, path: String| {
            &&& #[trigger] entered(before, within, file.name, kind_of(file.mode, false), true, fold, Ok(Some(path)))
            &&& charged(within, state, file.size as u64, file.size as u64, Ok(()))
        };
        lemma_reached(before, files, dirs, limits, fold, n - 1);
        lemma_destined(before, files, dirs, limits, n - 1);
        assert(files.take(n).drop_last() =~= files.take(n - 1));
        assert(files.take(n).last() == files[n - 1]);
        let folds = choose|folds: Option<Seq<Seq<char>>>| {
            &&& #[trigger] settled(before.tree(), within.tree(), MAX_ENTRIES, components(file.name), Kind::File, true, folds, Ok(Some(path)))
            &&& folds is Some <==> before.compares(Kind::File)
        };
        assert(within.tree().claims() == claims(files, n - 1).push(Claim { parts: components(file.name), dir: false, folds: None }));
        assert(state.tree().claims() =~= claims(files, n));
    }
    state.lemma_described();
}

proof fn lemma_part(files: Seq<Listed>, n: int)
    requires 0 <= n <= files.len(),
    ensures
        total(files.take(n)) <= total(files),
        n < files.len() ==> total(files.take(n)) + files[n].size <= total(files),
    decreases files.len() - n,
{
    if n < files.len() {
        lemma_part(files, n + 1);
        assert(files.take(n + 1).drop_last() =~= files.take(n));
        assert(files.take(n + 1).last() == files[n]);
    } else {
        assert(files.take(n) =~= files);
    }
}

/// The next file gets its name as its path.
proof fn lemma_enters<F: Fn(&str) -> String>(
    before: Extraction<'static>, within: Extraction<'static>, files: Seq<Listed>, dirs: Set<Seq<char>>, limits: ExtractLimits,
    fold: F, n: int, result: Result<Option<String>, Refusal>,
)
    requires
        fit(files, dirs, limits) && 0 <= n < files.len() && reached(before, files, limits, fold, n),
        entered(before, within, files[n].name, kind_of(files[n].mode, false), true, fold, result),
    ensures result is Ok && result->Ok_0 is Some && result->Ok_0->Some_0@ == files[n].name,
{
    lemma_reached(before, files, dirs, limits, fold, n);
    lemma_destined(before, files, dirs, limits, n);
    let (tree, name, parts) = (before.tree(), files[n].name, components(files[n].name));
    let folds = choose|folds: Option<Seq<Seq<char>>>| {
        &&& #[trigger] settled(tree, within.tree(), MAX_ENTRIES, parts, Kind::File, true, folds, result)
        &&& folds is Some <==> before.compares(Kind::File)
    };
    assert(folds is None);
    assert forall|i: int| 0 <= i < n implies joined((#[trigger] tree.claims()[i]).parts) == files[i].name by {
        lemma_joined(files[i].name);
    }
    assert forall|path: Seq<char>| !#[trigger] tree.conflict(parts, false, path) by {
        if tree.files().contains(path) && above(path, parts) {
            let i = choose|i: int| 0 <= i < tree.claims().len() && !(#[trigger] tree.claims()[i]).dir
                && path == joined(tree.claims()[i].parts);
            assert(files[i].name == path);
            assert(dirs.contains(path));
        }
        if path == joined(parts) && tree.dirs().contains(path) {
            let i = choose|i: int| 0 <= i < tree.claims().len() && makes(#[trigger] tree.claims()[i], path);
            assert(above(path, components(files[i].name)));
        }
    }
    if tree.files().contains(name) {
        let i = choose|i: int| 0 <= i < tree.claims().len() && !(#[trigger] tree.claims()[i]).dir
            && name == joined(tree.claims()[i].parts);
        assert(files[i].name == files[n].name);
    }
    let after = within.tree();
    if described(after.claims(), after.files(), after.dirs()) && after.claims() == tree.claims().push(Claim { parts, dir: false, folds }) {
        assert forall|path: Seq<char>| after.dirs().contains(path) implies dirs.contains(path) by {
            let i = choose|i: int| 0 <= i < after.claims().len() && makes(#[trigger] after.claims()[i], path);
            assert(above(path, components(files[i].name)));
        }
        vstd::set_lib::lemma_len_subset(after.dirs(), dirs);
    }
}

/// The extraction of a zip refuses no plain files whose sizes keep to its
/// caps.
pub proof fn lemma_extracts<F: Fn(&str) -> String>(files: Seq<Listed>, dirs: Set<Seq<char>>, compressed: nat, fold: F)
    requires
        plain(files, dirs),
        forall|i: int| 0 <= i < files.len() ==> (#[trigger] files[i]).size <= MAX_ENTRY_BYTES,
        compressed <= super::MAX_TOTAL_BYTES,
        total(files) <= super::MAX_TOTAL_BYTES,
        total(files) <= super::MAX_DECOMPRESSION_RATIO * compressed || total(files) <= super::RATIO_FLOOR_BYTES,
    ensures extracts(files, compressed, fold),
{
    let limits = applied(compressed);
    assert(fit(files, dirs, limits));
    assert forall|n: int, before: Extraction<'static>, within: Extraction<'static>, result: Result<Option<String>, Refusal>|
        0 <= n < files.len() && #[trigger] reached(before, files, limits, fold, n)
            && #[trigger] entered(before, within, files[n].name, kind_of(files[n].mode, false), true, fold, result)
        implies result is Ok && result->Ok_0 is Some && result->Ok_0->Some_0@ == files[n].name by
    {
        lemma_enters(before, within, files, dirs, limits, fold, n, result);
    }
    assert forall|n: int, before: Extraction<'static>, within: Extraction<'static>, state: Extraction<'static>, path: String,
        result: Result<(), Refusal>|
        0 <= n < files.len() && #[trigger] reached(before, files, limits, fold, n)
            && #[trigger] entered(before, within, files[n].name, kind_of(files[n].mode, false), true, fold, Ok(Some(path)))
            && #[trigger] charged(within, state, files[n].size as u64, files[n].size as u64, result)
        implies result is Ok by
    {
        lemma_reached(before, files, dirs, limits, fold, n);
        lemma_part(files, n);
    }
    assert forall|n: int, before: Extraction<'static>, within: Extraction<'static>, path: String, most: u64|
        0 <= n < files.len() && #[trigger] reached(before, files, limits, fold, n)
            && #[trigger] entered(before, within, files[n].name, kind_of(files[n].mode, false), true, fold, Ok(Some(path)))
            && #[trigger] call_ensures(Extraction::<'static>::read_limit, (&within,), most)
        implies files[n].size < most by
    {
        lemma_reached(before, files, dirs, limits, fold, n);
    }
    assert forall|state: Extraction<'static>, result: Result<(), Refusal>|
        reached(state, files, limits, fold, files.len() as int)
            && #[trigger] call_ensures(Extraction::<'static>::finish, (&state,), result)
        implies result is Ok by
    {
        lemma_reached(state, files, dirs, limits, fold, files.len() as int);
    }
}

/// The extractor settles on an end record that lists `count` entries, and
/// finds the directory that it says is at `start`.
pub closed spec fn ends(bytes: Seq<u8>, count: u16, start: int) -> bool {
    let from = if bytes.len() > WINDOW { bytes.len() - WINDOW } else { 0 };
    &&& read(bytes.skip(from), from, applied(bytes.len()).max_entries as int) == Ok::<_, EndRecordError>((count, start as u64))
    &&& count > 0 ==> signed(bytes, start, LISTING_SIG)
}

/// The largest directory of a zip of `compressed` bytes that the parser can
/// list within the client's cap on what it reads, if it reads the directory
/// once and at most [`WINDOW`] bytes besides, to find it.
pub closed spec fn directory_cap(compressed: nat) -> int {
    applied(compressed).max_zip_directory_bytes - WINDOW
}

pub proof fn lemma_directory_cap(compressed: nat)
    requires compressed <= super::MAX_TOTAL_BYTES,
    ensures directory_cap(compressed) == 10 * 1024 * 1024 - 128 * 1024,
{
}

pub open spec fn u16_in(bytes: Seq<u8>, at: int) -> u16 {
    vstd::bytes::spec_u16_from_le_bytes(bytes.subrange(at, at + 2))
}

pub open spec fn u32_in(bytes: Seq<u8>, at: int) -> u32 {
    vstd::bytes::spec_u32_from_le_bytes(bytes.subrange(at, at + 4))
}

/// A record in the last 22 bytes, without a comment, is the one that
/// counts.
pub proof fn lemma_ends(bytes: Seq<u8>, count: u16, start: int)
    requires
        22 <= bytes.len() <= super::MAX_TOTAL_BYTES,
        count <= MAX_ENTRIES,
        ({
            let at = bytes.len() - 22;
            &&& u32_in(bytes, at) == 0x0605_4b50
            &&& u16_in(bytes, at + 4) == 0 && u16_in(bytes, at + 6) == 0
            &&& u16_in(bytes, at + 8) == count && u16_in(bytes, at + 10) == count
            &&& 0 <= start && start == at - u32_in(bytes, at + 12) && u32_in(bytes, at + 16) == start
            &&& u16_in(bytes, at + 20) == 0
            &&& bytes.len() >= 42 ==> u32_in(bytes, at - 20) != 0x0706_4b50
        }),
        count > 0 ==> start + 4 <= bytes.len() && u32_in(bytes, start) == 0x0201_4b50,
    ensures ends(bytes, count, start),
{
    let from = if bytes.len() > WINDOW { bytes.len() - WINDOW } else { 0 };
    let tail = bytes.skip(from);
    let (at, end) = (bytes.len() - 22, tail.len() - 22);
    assert forall|i: int, n: int| 0 <= i && 0 <= n && i + n <= tail.len() implies
        #[trigger] tail.subrange(i, i + n) == bytes.subrange(from + i, from + i + n) by
    {
        assert(tail.subrange(i, i + n) =~= bytes.subrange(from + i, from + i + n));
    }
    assert(le32(tail, end) == u32_in(bytes, at));
    if end >= 20 {
        assert(le32(tail, end - 20) == u32_in(bytes, at - 20));
    }
    assert(le16(tail, end + 4) == u16_in(bytes, at + 4));
    assert(le16(tail, end + 6) == u16_in(bytes, at + 6));
    assert(le16(tail, end + 8) == u16_in(bytes, at + 8));
    assert(le16(tail, end + 10) == u16_in(bytes, at + 10));
    assert(le32(tail, end + 12) == u32_in(bytes, at + 12));
    assert(le32(tail, end + 16) == u32_in(bytes, at + 16));
    assert(le16(tail, end + 20) == u16_in(bytes, at + 20));
}

} // verus!
