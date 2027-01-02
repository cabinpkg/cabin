//! The names of the files of an archive.
//!
//! Verus proves which fault [`named`] and [`parents`] report, the first one
//! that they come to, and which names have none: each is portable and that of
//! one file, and none is a directory above another.

use std::collections::BTreeSet;

#[cfg(verus_only)]
use cabin_fs::path::{
    PortabilityViolation, components, joined, lemma_walk, portable, reported, views, worded,
};
use cabin_fs::path::{component_portability, path_components};
use vstd::hash_set::StringHashSet;
#[cfg(verus_only)]
use vstd::laws_cmp::{obeys_cmp, obeys_cmp_deep_eq};
use vstd::prelude::*;

use super::layout::Entry;
#[cfg(verus_only)]
use super::layout::{File, files};
use crate::Reason;

/// The paths of the files of an archive.
pub(crate) type Contents = BTreeSet<String>;

/// The package's manifest, at the root of the archive.  The consistency
/// pass parses it.  The name must match exactly, also where a client's
/// filesystem would find a manifest of another letter case.
#[verus_verify]
pub(super) const ROOT_MANIFEST: &str = "cabin.toml";

verus! {

/// Texts that are equal in a lawful order are the same.
proof fn lemma_text_order()
    ensures obeys_cmp::<String>() ==> obeys_cmp_deep_eq::<String>(),
{
    reveal(vstd::laws_cmp::obeys_cmp_ord);
    reveal(vstd::laws_cmp::obeys_cmp_partial_ord);
}

pub(super) open spec fn texts(set: BTreeSet<String>) -> Set<Seq<char>> {
    set.deep_view()
}

/// `text` can read `bytes` as `name`, or as no text at all.
#[verifier::prophetic]
pub(super) open spec fn reads<T: Fn(&[u8]) -> Option<String>>(text: T, bytes: Seq<u8>, name: Option<Seq<char>>) -> bool {
    exists|arg: &[u8], answer: Option<String>| arg@ == bytes && #[trigger] text.ensures((arg,), answer) && match answer {
        Some(answer) => name == Some(answer@),
        None => name is None,
    }
}

#[verifier::prophetic]
pub(super) open spec fn folds_to<F: Fn(&str) -> String>(fold: F, name: Seq<char>, out: Seq<char>) -> bool {
    exists|arg: &str, answer: String| arg@ == name && answer@ == out && #[trigger] fold.ensures((arg,), answer)
}

/// `C:` and the like.
pub(super) open spec fn on_drive(name: Seq<char>) -> bool {
    name.len() >= 2 && vstd::std_specs::char::is_ascii_alphabetic(name[0]) && name[1] == ':'
}

/// This part of a path leads nowhere or somewhere else.
pub(super) open spec fn astray(part: Seq<char>) -> bool {
    part.len() == 0 || part == "."@ || part == ".."@
}

/// `name` is that of a file below the root, on every platform.
pub(super) open spec fn usable(name: Seq<char>) -> bool {
    &&& name.len() > 0 && name[0] != '/' && !on_drive(name) && !name.contains('\\')
    &&& forall|i: int| 0 <= i < components(name).len() ==> !astray(#[trigger] components(name)[i]) && portable(components(name)[i])
}

/// `reason` is the first one for which `name` is not `usable`.
pub(super) open spec fn judged(name: Seq<char>, reason: Reason) -> bool {
    let parts = components(name);
    if name.len() == 0 {
        reason == Reason::InvalidPath(None)
    } else if name[0] == '/' || on_drive(name) {
        reason is AbsolutePath
    } else if name.contains('\\') {
        reason == Reason::InvalidPath(None)
    } else if exists|i: int| 0 <= i < parts.len() && astray(#[trigger] parts[i]) {
        exists|i: int| {
            &&& 0 <= i < parts.len() && astray(#[trigger] parts[i])
            &&& forall|j: int| 0 <= j < i ==> !astray(#[trigger] parts[j])
            &&& reason == if parts[i] == ".."@ { Reason::PathTraversal } else { Reason::InvalidPath(None) }
        }
    } else {
        exists|i: int, rule: PortabilityViolation| {
            &&& 0 <= i < parts.len() && #[trigger] reported(parts[i], rule)
            &&& forall|j: int| 0 <= j < i ==> portable(#[trigger] parts[j])
            &&& reason == Reason::InvalidPath(Some(worded(rule)))
        }
    }
}

/// Classify an entry name against the safe-relative-path rules and
/// the shared portability set.  `cabin package` emits forward-slash
/// relative paths with `Normal` components only, so anything else is
/// rejected: absolute paths (POSIX or Windows-drive form), `..`
/// traversal, structural hazards (`\`, empty or `.` components, a
/// trailing directory marker), and - via the shared `cabin-fs`
/// predicate that pack time enforces too - the Windows-hostile
/// component shapes, whose violated rule becomes the parenthesized
/// detail.
pub(super) fn classify_path(path: &str) -> (reason: Option<Reason>)
    ensures
        match reason {
            Some(reason) => !usable(path@) && judged(path@, reason),
            None => usable(path@),
        },
{
    if path.is_empty() {
        return Some(Reason::InvalidPath(None));
    }
    let first = path.get_char(0);
    if first == '/' || path.unicode_len() >= 2 && first.is_ascii_alphabetic() && path.get_char(1) == ':' {
        return Some(Reason::AbsolutePath);
    }
    for ch in seen: path.chars()
        invariant
            seen.seq() == path@,
            path@.len() > 0 && path@[0] != '/' && !on_drive(path@),
            forall|i: int| 0 <= i < seen.index() ==> path@[i] != '\\',
    {
        if ch == '\\' {
            assert(path@[seen.index() as int] == '\\');
            return Some(Reason::InvalidPath(None));
        }
    }
    let parts = path_components(path);
    let ghost all = components(path@);
    for part in seen: &parts
        invariant
            views(parts@) == all && all == components(path@),
            path@.len() > 0 && path@[0] != '/' && !on_drive(path@) && !path@.contains('\\'),
            forall|i: int| 0 <= i < seen.index() ==> !astray(#[trigger] all[i]),
    {
        assert(all[seen.index() as int] == part@);
        let part = part.as_str();
        if part == ".." {
            return Some(Reason::PathTraversal);
        }
        // Covers empty (`a//b`), a `.` component, and the empty
        // last component a trailing `/` directory marker leaves.
        if part.is_empty() || part == "." {
            proof { reveal_strlit("."); reveal_strlit(".."); }
            return Some(Reason::InvalidPath(None));
        }
    }
    for part in seen: &parts
        invariant
            views(parts@) == all && all == components(path@),
            path@.len() > 0 && path@[0] != '/' && !on_drive(path@) && !path@.contains('\\'),
            forall|i: int| 0 <= i < all.len() ==> !astray(#[trigger] all[i]),
            forall|i: int| 0 <= i < seen.index() ==> portable(#[trigger] all[i]),
    {
        assert(all[seen.index() as int] == part@);
        if let Some(rule) = component_portability(part.as_str()) {
            return Some(Reason::InvalidPath(Some(rule.detail())));
        }
    }
    None
}

/// The Unix type in the high half is that of a file or absent, and the DOS
/// attribute of a directory is not set.
pub(super) open spec fn regular(attributes: u32) -> bool {
    let kind = attributes >> 16 & 0o170_000;
    (kind == 0 || kind == 0o100_000) && attributes & 0x10 == 0
}

/// Read the external attributes' type bits independently of the
/// version-made-by system byte (see the archive-format spec's "Entry
/// types").  Permission bits are ignored.
pub(super) fn is_regular(attributes: u32) -> (is: bool)
    ensures is == regular(attributes),
{
    matches!(attributes >> 16 & 0o170_000, 0 | 0o100_000) && attributes & 0x10 == 0
}

/// `file` can follow files of these `names` and `folds`.
pub(super) open spec fn fits(
    file: File, name: Seq<char>, out: Seq<char>, names: Seq<Seq<char>>, folds: Seq<Seq<char>>, longest: int,
) -> bool {
    &&& file.name.len() <= longest
    &&& usable(name)
    &&& regular(file.attributes)
    &&& !names.contains(name)
    &&& !folds.contains(out)
}

/// `file` cannot, and `reason` is the first rule it breaks.
#[verifier::prophetic]
pub(super) open spec fn stops<T: Fn(&[u8]) -> Option<String>, F: Fn(&str) -> String>(
    file: File, names: Seq<Seq<char>>, folds: Seq<Seq<char>>, longest: int, text: T, fold: F, reason: Reason,
) -> bool {
    if file.name.len() > longest {
        reason is PathTooLong
    } else {
        ||| reads(text, file.name, None) && reason == Reason::InvalidPath(None)
        ||| exists|name: Seq<char>| #[trigger] reads(text, file.name, Some(name)) && {
            if !usable(name) {
                judged(name, reason)
            } else if !regular(file.attributes) {
                reason is ForbiddenEntryType
            } else if names.contains(name) {
                reason is DuplicatePath
            } else {
                reason is CaseConflict && exists|out: Seq<char>| #[trigger] folds_to(fold, name, out) && folds.contains(out)
            }
        }
    }
}

/// The first `names.len()` of `files` have these names and folds, and each
/// fits those before it.
#[verifier::prophetic]
pub(super) open spec fn accepted<T: Fn(&[u8]) -> Option<String>, F: Fn(&str) -> String>(
    files: Seq<File>, names: Seq<Seq<char>>, folds: Seq<Seq<char>>, longest: int, text: T, fold: F,
) -> bool {
    &&& names.len() == folds.len() <= files.len()
    &&& forall|i: int| 0 <= i < names.len() ==> {
        &&& reads(text, files[i].name, Some(#[trigger] names[i]))
        &&& folds_to(fold, names[i], folds[i])
        &&& fits(files[i], names[i], folds[i], names.take(i), folds.take(i), longest)
    }
}

pub(super) struct Names {
    pub(super) files: Contents,
    pub(super) folded: StringHashSet,
    /// Which file is the root manifest.
    pub(super) manifest: Option<usize>,
}

pub(super) open spec fn sound(found: Names) -> bool {
    vstd::std_specs::btree::btree_set_inv(&found.files) && found.folded.well_formed()
}

pub(super) open spec fn describes(found: Names, names: Seq<Seq<char>>, folds: Seq<Seq<char>>) -> bool {
    &&& sound(found)
    &&& texts(found.files) == names.to_set()
    &&& found.folded@ == folds.to_set()
    &&& match found.manifest {
        Some(at) => at < names.len() && names[at as int] == ROOT_MANIFEST@,
        None => !names.contains(ROOT_MANIFEST@),
    }
}

/// `result` is what the names of `files` come to: all of them, or the first
/// fault of one.
#[verifier::prophetic]
pub(super) open spec fn named_as<T: Fn(&[u8]) -> Option<String>, F: Fn(&str) -> String>(
    files: Seq<File>, longest: usize, text: T, fold: F, result: Result<Names, Reason>,
) -> bool {
    exists|names: Seq<Seq<char>>, folds: Seq<Seq<char>>| {
        &&& #[trigger] accepted(files, names, folds, longest as int, text, fold)
        &&& match result {
            Ok(found) => names.len() == files.len() && describes(found, names, folds),
            Err(reason) => names.len() < files.len()
                && stops(files[names.len() as int], names, folds, longest as int, text, fold, reason),
        }
    }
}

pub(super) fn named<T: Fn(&[u8]) -> Option<String>, F: Fn(&str) -> String>(
    entries: &[Entry<'_>], longest: usize, text: T, fold: F,
) -> (result: Result<Names, Reason>)
    requires
        obeys_cmp::<String>(),
        forall|bytes: &[u8]| text.requires((bytes,)),
        forall|name: &str| fold.requires((name,)),
    ensures
        named_as(files(entries@), longest, text, fold, result),
        result matches Ok(found) ==> sound(found),
{
    let mut found = Names { files: BTreeSet::new(), folded: StringHashSet::new(), manifest: None };
    let ghost mut names: Seq<Seq<char>> = seq![];
    let ghost mut folds: Seq<Seq<char>> = seq![];
    proof {
        lemma_text_order();
        assert(texts(found.files) =~= names.to_set());
        assert(found.folded@ =~= folds.to_set());
    }
    for (at, entry) in seen: entries.iter().enumerate()
        invariant
            obeys_cmp::<String>() && obeys_cmp_deep_eq::<String>(),
            forall|bytes: &[u8]| text.requires((bytes,)),
            forall|name: &str| fold.requires((name,)),
            names.len() == seen.index(),
            accepted(files(entries@), names, folds, longest as int, text, fold),
            describes(found, names, folds),
    {
        let ghost file = files(entries@)[names.len() as int];
        // Name rules (raw-byte length cap, UTF-8, portability).
        if entry.name.len() > longest {
            assert(stops(file, names, folds, longest as int, text, fold, Reason::PathTooLong));
            return Err(Reason::PathTooLong);
        }
        let answer = text(entry.name);
        assert(text.ensures((entry.name,), answer));
        let Some(name) = answer else {
            assert(reads(text, file.name, None));
            return Err(Reason::InvalidPath(None));
        };
        assert(reads(text, file.name, Some(name@)));
        if let Some(reason) = classify_path(name.as_str()) {
            return Err(reason);
        }
        // Type gate: regular files only.
        if !is_regular(entry.attributes) {
            return Err(Reason::ForbiddenEntryType);
        }
        let out = fold(name.as_str());
        assert(folds_to(fold, name@, out@));
        if name.as_str() == ROOT_MANIFEST {
            found.manifest = Some(at);
        }
        if !found.files.insert(name) {
            return Err(Reason::DuplicatePath);
        }
        if !found.folded.insert(out) {
            return Err(Reason::CaseConflict);
        }
        proof {
            lemma_accepted(files(entries@), names, folds, name@, out@, longest as int, text, fold);
            names.lemma_push_to_set_commute(name@);
            folds.lemma_push_to_set_commute(out@);
            names = names.push(name@);
            folds = folds.push(out@);
        };
    }
    Ok(found)
}

/// One more name that fits those before it.
proof fn lemma_accepted<T: Fn(&[u8]) -> Option<String>, F: Fn(&str) -> String>(
    files: Seq<File>, names: Seq<Seq<char>>, folds: Seq<Seq<char>>, name: Seq<char>, out: Seq<char>, longest: int, text: T, fold: F,
)
    requires
        accepted(files, names, folds, longest, text, fold),
        names.len() < files.len(),
        reads(text, files[names.len() as int].name, Some(name)),
        folds_to(fold, name, out),
        fits(files[names.len() as int], name, out, names, folds, longest),
    ensures accepted(files, names.push(name), folds.push(out), longest, text, fold),
{
    let (more, outs) = (names.push(name), folds.push(out));
    assert forall|i: int| 0 <= i < more.len() implies {
        &&& reads(text, files[i].name, Some(#[trigger] more[i]))
        &&& folds_to(fold, more[i], outs[i])
        &&& fits(files[i], more[i], outs[i], more.take(i), outs.take(i), longest)
    } by {
        assert(more.take(i) =~= names.take(i) && outs.take(i) =~= folds.take(i));
        if i < names.len() { assert(more[i] == names[i]); }
        assert(names.take(names.len() as int) =~= names && folds.take(folds.len() as int) =~= folds);
    }
}

/// The directories above a file, the outermost first.
pub(super) open spec fn leading(parts: Seq<Seq<char>>) -> Seq<Seq<char>> {
    Seq::new((parts.len() - 1) as nat, |k: int| joined(parts.take(k + 1)))
}

/// Those above each of `names` in turn, each as often as it is one.
pub(super) open spec fn directories(names: Seq<Seq<char>>) -> Seq<Seq<char>>
    decreases names.len(),
{
    if names.len() == 0 { seq![] } else { directories(names.drop_last()) + leading(components(names.last())) }
}

/// What directory `n` of `dirs` is refused for.
#[verifier::prophetic]
pub(super) open spec fn misplaced<F: Fn(&str) -> String>(
    dirs: Seq<Seq<char>>, n: int, files: Set<Seq<char>>, folded: Set<Seq<char>>, most: int, fold: F, reason: Option<Reason>,
) -> bool {
    if dirs.take(n).contains(dirs[n]) {
        reason is None
    } else if dirs.take(n + 1).to_set().len() > most {
        reason == Some(Reason::TooManyEntries)
    } else if files.contains(dirs[n]) {
        reason == Some(Reason::PathConflict)
    } else {
        exists|out: Seq<char>| #[trigger] folds_to(fold, dirs[n], out)
            && reason == if folded.contains(out) { Some(Reason::CaseConflict) } else { None }
    }
}

/// None of the first `n` of `dirs` is refused.
#[verifier::prophetic]
pub(super) open spec fn placed<F: Fn(&str) -> String>(dirs: Seq<Seq<char>>, n: int, found: Names, most: usize, fold: F) -> bool {
    forall|i: int| 0 <= i < n ==> #[trigger] misplaced(dirs, i, texts(found.files), found.folded@, most as int, fold, None)
}

/// Those above file `i` follow those above the files before it.
proof fn lemma_directories(names: Seq<Seq<char>>, i: int)
    requires 0 <= i < names.len(),
    ensures
        ({
            let (before, all) = (directories(names.take(i)), directories(names));
            let own = leading(components(names[i]));
            &&& directories(names.take(i + 1)) == before + own
            &&& before.len() + own.len() <= all.len()
            &&& forall|k: int| 0 <= k < own.len() ==> all[before.len() + k] == #[trigger] own[k]
        }),
{
    lemma_leads(names, i + 1);
    assert(names.take(i + 1).drop_last() =~= names.take(i));
    let (before, own, more) = (directories(names.take(i)), leading(components(names[i])), directories(names.take(i + 1)));
    assert forall|k: int| 0 <= k < own.len() implies directories(names)[before.len() + k] == #[trigger] own[k] by {
        assert(more[before.len() + k] == own[k]);
    }
}

proof fn lemma_leads(names: Seq<Seq<char>>, i: int)
    requires 0 <= i <= names.len(),
    ensures directories(names.take(i)).is_prefix_of(directories(names)),
    decreases names.len() - i,
{
    if i < names.len() {
        lemma_leads(names, i + 1);
        assert(names.take(i + 1).drop_last() =~= names.take(i));
        assert(directories(names.take(i + 1)) == directories(names.take(i)) + leading(components(names[i])));
        assert(directories(names.take(i)).is_prefix_of(directories(names.take(i + 1))));
    } else {
        assert(names.take(i) =~= names);
    }
}

/// The paths of `set` in increasing order.
pub(super) open spec fn in_order(set: BTreeSet<String>, order: Seq<&String>) -> bool {
    &&& vstd::std_specs::btree::increasing_seq(order)
    &&& order.no_duplicates() && order.unref().to_set() == set@
}

pub(super) open spec fn spelled(order: Seq<&String>) -> Seq<Seq<char>> {
    order.map_values(|name: &String| name@)
}

/// `result` is what the directories above the files of `found` come to, in
/// the order of the files' names.
#[verifier::prophetic]
pub(super) open spec fn parted<F: Fn(&str) -> String>(found: Names, most: usize, fold: F, result: Result<(), Reason>) -> bool {
    exists|order: Seq<&String>| #[trigger] in_order(found.files, order) && {
        let dirs = directories(spelled(order));
        match result {
            Ok(()) => placed(dirs, dirs.len() as int, found, most, fold),
            Err(reason) => exists|n: int| {
                &&& 0 <= n < dirs.len() && #[trigger] placed(dirs, n, found, most, fold)
                &&& misplaced(dirs, n, texts(found.files), found.folded@, most as int, fold, Some(reason))
            },
        }
    }
}

/// A regular file used as another entry's parent directory has no
/// consistent extraction.  Exact-name form is `path_conflict`;
/// case-folded form (`a` vs `A/b`) is `case_conflict`, checked
/// second so the more specific exact form wins.
/// The same pass counts the directories extraction would make,
/// which the entry limit caps too.
pub(super) fn parents<F: Fn(&str) -> String>(found: &Names, most: usize, fold: F) -> (result: Result<(), Reason>)
    requires
        obeys_cmp::<String>(),
        sound(*found),
        forall|name: &str| fold.requires((name,)),
    ensures parted(*found, most, fold, result),
{
    let mut listed = StringHashSet::new();
    let mut prefix = String::new();
    let paths = found.files.iter();
    let ghost order = vstd::std_specs::iter::IteratorSpec::remaining(&paths);
    let ghost names = spelled(order);
    let ghost dirs = directories(names);
    let ghost mut n = 0int;
    proof {
        lemma_text_order();
        assert(in_order(found.files, order));
        assert(names.take(0) =~= seq![]);
        assert(listed@ =~= dirs.take(0).to_set());
    }
    for path in seen: paths
        invariant
            obeys_cmp::<String>() && obeys_cmp_deep_eq::<String>(),
            sound(*found) && listed.well_formed(),
            forall|name: &str| fold.requires((name,)),
            seen.seq() == order && in_order(found.files, order) && names == spelled(order) && dirs == directories(names),
            n == directories(names.take(seen.index() as int)).len() <= dirs.len(),
            listed@ == dirs.take(n).to_set() && listed@.len() <= most,
            placed(dirs, n, *found, most, fold),
    {
        let ghost start = n;
        let ghost own = leading(components(path@));
        proof { lemma_directories(names, seen.index() as int); }
        prefix.clear();
        for ch in walked: path.chars()
            invariant
                obeys_cmp::<String>() && obeys_cmp_deep_eq::<String>(),
                sound(*found) && listed.well_formed(),
                forall|name: &str| fold.requires((name,)),
                in_order(found.files, order) && names == spelled(order) && dirs == directories(names),
                walked.seq() == path@ && prefix@ == path@.take(walked.index() as int),
                0 <= start && n + 1 == start + components(prefix@).len() && start + own.len() <= dirs.len(),
                own == leading(components(path@)),
                forall|k: int| 0 <= k < own.len() ==> dirs[start + k] == #[trigger] own[k],
                listed@ == dirs.take(n).to_set() && listed@.len() <= most,
                placed(dirs, n, *found, most, fold),
        {
            proof {
                lemma_walk(path@, walked.index() as int);
                assert(path@.take(walked.index() + 1) =~= prefix@.push(ch));
            }
            if ch == '/' {
                proof {
                    assert(own[n - start] == prefix@);
                    assert(dirs[n] == prefix@);
                    assert(dirs.take(n + 1) =~= dirs.take(n).push(prefix@));
                    dirs.take(n).lemma_push_to_set_commute(prefix@);
                }
                if listed.contains(prefix.as_str()) {
                    assert(dirs.take(n + 1).to_set() =~= dirs.take(n).to_set());
                } else {
                    listed.insert(prefix.clone());
                    if listed.len() > most {
                        return Err(Reason::TooManyEntries);
                    }
                    if found.files.contains(&prefix) {
                        return Err(Reason::PathConflict);
                    }
                    let out = fold(prefix.as_str());
                    assert(folds_to(fold, dirs[n], out@));
                    if found.folded.contains(out.as_str()) {
                        return Err(Reason::CaseConflict);
                    }
                }
                proof { n = n + 1; };
            }
            prefix.push(ch);
        }
        assert(path@.take(path@.len() as int) =~= path@);
    }
    assert(names.take(names.len() as int) =~= names);
    Ok(())
}

} // verus!
