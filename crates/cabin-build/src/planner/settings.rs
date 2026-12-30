//! What the compiles of a target share: the folders they search, the
//! macros they define and the flags of its package, as verified code
//! (`cargo verify`).  Which dependencies offer theirs, and in what order,
//! is up to [`super::lowering::collect_interface`].

use std::collections::HashSet;

#[cfg(verus_only)]
use cabin_core::build_flags::macro_key;
use cabin_core::{ResolvedProfileFlags, SourceLanguage, macro_name};
#[cfg(verus_only)]
use cabin_driver::{path_text, same_path};
use camino::{Utf8Path, Utf8PathBuf};
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::{std_specs::hash::hash_set_inv, utf8::encode_utf8};

use crate::trusted::join;
#[cfg(verus_only)]
use crate::trusted::joined_text;

verus! {

pub open spec fn defines(list: Seq<Seq<char>>, name: Seq<char>) -> bool {
    exists|i: int| 0 <= i < list.len() && macro_key(#[trigger] list[i]) == name
}

/// `near`, then what `far` defines and `near` does not.
pub open spec fn over(near: Seq<Seq<char>>, far: Seq<Seq<char>>) -> Seq<Seq<char>> {
    near + far.filter(|define: Seq<char>| !defines(near, macro_key(define)))
}

fn extend_over(near: &mut Vec<String>, far: &[String])
    ensures final(near).deep_view() == over(old(near).deep_view(), far.deep_view()),
{
    let ghost before = near.deep_view();
    assert(vstd::laws_eq::obeys_deep_eq::<String>()) by {
        reveal(vstd::laws_eq::obeys_deep_eq);
    }
    let mut names: HashSet<String> = HashSet::new();
    assert(names.deep_view() =~= Set::empty());
    for define in seen: near.iter()
        invariant
            hash_set_inv(&names),
            vstd::laws_eq::obeys_deep_eq::<String>(),
            near.deep_view() == before,
            forall|name: Seq<char>| #[trigger] names.deep_view().contains(name) <==> defines(before.take(seen.index() as int), name),
    {
        let ghost done = before.take(seen.index() as int);
        let ghost held = names.deep_view();
        proof {
            let next = before.take(seen.index() + 1);
            assert(define@ == before[seen.index() as int]);
            assert(next =~= done.push(define@));
            assert forall|name: Seq<char>| defines(next, name) <==> defines(done, name) || name == macro_key(define@) by {
                if defines(done, name) {
                    let i = choose|i: int| 0 <= i < done.len() && macro_key(#[trigger] done[i]) == name;
                    assert(next[i] == done[i]);
                }
                assert(next[done.len() as int] == define@);
            }
        }
        let name = macro_name(define).to_owned();
        assert(name@ == macro_key(define@));
        names.insert(name);
        assert(names.deep_view() =~= held.insert(macro_key(define@)));
    }
    assert(before.take(before.len() as int) =~= before);
    let ghost kept = |define: Seq<char>| !defines(before, macro_key(define));
    assert(far.deep_view().take(0).filter(kept) =~= Seq::empty());
    assert(near.deep_view() =~= before + far.deep_view().take(0).filter(kept));
    for define in seen: far
        invariant
            hash_set_inv(&names),
            vstd::laws_eq::obeys_deep_eq::<String>(),
            kept == |define: Seq<char>| !defines(before, macro_key(define)),
            forall|name: Seq<char>| #[trigger] names.deep_view().contains(name) <==> defines(before, name),
            near.deep_view() == before + far.deep_view().take(seen.index() as int).filter(kept),
    {
        let ghost done = far.deep_view().take(seen.index() as int);
        proof {
            assert(define@ == far.deep_view()[seen.index() as int]);
            assert(far.deep_view().take(seen.index() + 1) =~= done.push(define@));
            done.lemma_filter_push(define@, kept);
        }
        let name = macro_name(define).to_owned();
        assert(name@ == macro_key(define@));
        let known = names.contains(&name);
        assert(known == names.deep_view().contains(name@));
        assert(kept(define@) == !known);
        let ghost had = near.deep_view();
        if known {
            assert(done.push(define@).filter(kept) =~= done.filter(kept));
        } else {
            near.push(define.clone());
            assert(near.deep_view() =~= had.push(define@));
            assert(done.push(define@).filter(kept) =~= done.filter(kept).push(define@));
        }
        assert(near.deep_view() =~= before + done.push(define@).filter(kept));
    }
    assert(far.deep_view().take(far@.len() as int) =~= far.deep_view());
}

/// The definitions a target's compiles get: all of its own and its build
/// script's, then those of its package, then those its dependencies offer,
/// for macros that no group before defines.
pub(super) fn macros(target: Vec<String>, script: &[String], package: &[String], offered: &[String]) -> (all: Vec<String>)
    ensures
        all.deep_view() == over(
            over(target.deep_view() + script.deep_view(), package.deep_view()), offered.deep_view(),
        ),
{
    let mut all = target;
    all.extend_from_slice(script);
    assert(all.deep_view() =~= target.deep_view() + script.deep_view());
    extend_over(&mut all, package);
    extend_over(&mut all, offered);
    all
}

pub open spec fn listed(dirs: Seq<Utf8PathBuf>, dir: Utf8PathBuf) -> bool {
    exists|i: int| 0 <= i < dirs.len() && same_path(#[trigger] dirs[i], dir)
}

/// `dirs`, then each of `more` that is in neither `dirs` nor `other` and
/// is no repeat.
pub open spec fn with_new(dirs: Seq<Utf8PathBuf>, more: Seq<Utf8PathBuf>, other: Seq<Utf8PathBuf>) -> Seq<Utf8PathBuf>
    decreases more.len(),
{
    if more.len() == 0 {
        dirs
    } else {
        let before = with_new(dirs, more.drop_last(), other);
        if listed(before, more.last()) || listed(other, more.last()) { before } else { before.push(more.last()) }
    }
}

fn contains(dirs: &[Utf8PathBuf], dir: &Utf8PathBuf) -> (found: bool)
    ensures found == listed(dirs@, *dir),
{
    for one in seen: dirs
        invariant forall|i: int| 0 <= i < seen.index() ==> !same_path(#[trigger] dirs@[i], *dir),
    {
        assert(*one == dirs@[seen.index() as int]);
        if *one == *dir {
            return true;
        }
    }
    false
}

pub(super) fn extend_new(dirs: &mut Vec<Utf8PathBuf>, more: Vec<Utf8PathBuf>, other: &[Utf8PathBuf])
    ensures final(dirs)@ == with_new(old(dirs)@, more@, other@),
{
    let ghost all = more@;
    assert(all.take(0) =~= Seq::empty());
    for dir in seen: more
        invariant
            seen.seq() == all,
            dirs@ == with_new(old(dirs)@, all.take(seen.index() as int), other@),
    {
        proof {
            let next = all.take(seen.index() + 1);
            assert(next.drop_last() =~= all.take(seen.index() as int));
            assert(next.last() == dir);
        }
        if !contains(dirs, &dir) && !contains(other, &dir) {
            dirs.push(dir);
        }
    }
    assert(all.take(all.len() as int) =~= all);
}

/// The lists of user and system folders once each of `dirs`, marked `true`
/// for a system folder, is in one of them: its first mention decides which.
pub open spec fn divided(
    lists: (Seq<Utf8PathBuf>, Seq<Utf8PathBuf>), dirs: Seq<(Utf8PathBuf, bool)>,
) -> (Seq<Utf8PathBuf>, Seq<Utf8PathBuf>)
    decreases dirs.len(),
{
    if dirs.len() == 0 {
        lists
    } else {
        let (user, system) = divided(lists, dirs.drop_last());
        let (dir, marked) = dirs.last();
        if listed(user, dir) || listed(system, dir) {
            (user, system)
        } else if marked {
            (user, system.push(dir))
        } else {
            (user.push(dir), system)
        }
    }
}

/// Adds the folders a dependency offers.
pub(super) fn add_folders(user: &mut Vec<Utf8PathBuf>, system: &mut Vec<Utf8PathBuf>, dirs: Vec<(Utf8PathBuf, bool)>)
    ensures (final(user)@, final(system)@) == divided((old(user)@, old(system)@), dirs@),
{
    let ghost all = dirs@;
    let ghost before = (user@, system@);
    assert(all.take(0) =~= Seq::empty());
    for (dir, marked) in seen: dirs
        invariant
            seen.seq() == all,
            (user@, system@) == divided(before, all.take(seen.index() as int)),
    {
        proof {
            let next = all.take(seen.index() + 1);
            assert(next.drop_last() =~= all.take(seen.index() as int));
            assert(next.last() == (dir, marked));
        }
        if !contains(user, &dir) && !contains(system, &dir) {
            if marked {
                system.push(dir);
            } else {
                user.push(dir);
            }
        }
    }
    assert(all.take(all.len() as int) =~= all);
}

/// The value a definition gives its macro: what follows the first `=`, and
/// `1` without one.
pub open spec fn value(define: Seq<char>) -> Seq<u8> {
    let bytes = encode_utf8(define);
    match bytes.index_of_first(b'=') {
        Some(i) => bytes.skip(i + 1),
        None => seq![b'1'],
    }
}

fn same_value(a: &str, b: &str) -> (same: bool)
    ensures same == (value(a@) == value(b@)),
{
    let same = match (given_value(a), given_value(b)) {
        (None, None) => true,
        (Some(one), Some(other)) => one == other,
        (Some(only), None) | (None, Some(only)) => only.len() == 1 && only[0] == b'1',
    };
    assert(same == (value(a@) =~= value(b@)));
    same
}

/// What follows the first `=` of `define`.
fn given_value(define: &str) -> (given: Option<&[u8]>)
    ensures
        match given {
            Some(given) => value(define@) == given@,
            None => value(define@) == seq![b'1'],
        },
{
    let bytes = define.as_bytes();
    proof {
        bytes@.index_of_first_ensures(b'=');
    }
    for (i, byte) in seen: bytes.iter().enumerate()
        invariant
            bytes@ == encode_utf8(define@),
            bytes@.index_of_first(b'=') matches Some(at) ==> 0 <= at < bytes@.len() && bytes@[at] == b'='
                && forall|j: int| 0 <= j < at ==> #[trigger] bytes@[j] != b'=',
            bytes@.index_of_first(b'=') is None ==> !bytes@.contains(b'='),
            forall|j: int| 0 <= j < seen.index() ==> #[trigger] bytes@[j] != b'=',
    {
        if *byte == b'=' {
            assert(bytes@.contains(b'='));
            return Some(&bytes[i + 1..]);
        }
    }
    None
}

/// The first of `macros` that defines the macro of `define`.
pub open spec fn standing(macros: Seq<Seq<char>>, define: Seq<char>) -> Option<int> {
    macros.map_values(|one: Seq<char>| macro_key(one)).index_of_first(macro_key(define))
}

fn find_standing(macros: &[String], define: &str) -> (at: Option<usize>)
    ensures
        match at {
            Some(at) => at < macros@.len() && standing(macros.deep_view(), define@) == Some(at as int),
            None => standing(macros.deep_view(), define@) is None,
        },
{
    let name = macro_name(define);
    let ghost keys = macros.deep_view().map_values(|one: Seq<char>| macro_key(one));
    proof {
        keys.index_of_first_ensures(name@);
    }
    for (i, one) in seen: macros.iter().enumerate()
        invariant
            name@ == macro_key(define@),
            keys == macros.deep_view().map_values(|one: Seq<char>| macro_key(one)),
            forall|j: int| 0 <= j < seen.index() ==> #[trigger] keys[j] != name@,
            keys.index_of_first(name@) matches Some(at) ==> 0 <= at < keys.len() && keys[at] == name@
                && forall|j: int| 0 <= j < at ==> #[trigger] keys[j] != name@,
            keys.index_of_first(name@) is None ==> !keys.contains(name@),
    {
        assert(keys[i as int] == macro_key(one@));
        if macro_name(one) == name {
            assert(keys.contains(name@));
            return Some(i);
        }
    }
    None
}

/// The macros of dependencies once `offered` is added to `macros`, and the
/// clashes.  The first definition of a macro stands.  Each later one that
/// gives it another value is a clash: the place of the one that stands, and
/// its own in `offered`.
pub open spec fn with_offered(
    macros: Seq<Seq<char>>, offered: Seq<Seq<char>>,
) -> (Seq<Seq<char>>, Seq<(usize, usize)>)
    decreases offered.len(),
{
    if offered.len() == 0 {
        (macros, Seq::empty())
    } else {
        let (macros, clashes) = with_offered(macros, offered.drop_last());
        let define = offered.last();
        match standing(macros, define) {
            None => (macros.push(define), clashes),
            Some(at) if value(macros[at]) == value(define) => (macros, clashes),
            Some(at) => (macros, clashes.push((at as usize, (offered.len() - 1) as usize))),
        }
    }
}

/// Adds the macros a dependency offers to those of the dependencies before
/// it, and gives the clashes.
pub(super) fn offer(macros: &mut Vec<String>, offered: &[&String]) -> (clashes: Vec<(usize, usize)>)
    ensures (final(macros).deep_view(), clashes@) == with_offered(old(macros).deep_view(), offered.deep_view()),
{
    let mut clashes: Vec<(usize, usize)> = Vec::new();
    let ghost before = macros.deep_view();
    let ghost all = offered.deep_view();
    assert(all.take(0) =~= Seq::empty());
    assert(clashes@ =~= Seq::empty());
    for (k, define) in seen: offered.iter().enumerate()
        invariant
            all == offered.deep_view(),
            (macros.deep_view(), clashes@) == with_offered(before, all.take(seen.index() as int)),
    {
        let ghost had = macros.deep_view();
        proof {
            let next = all.take(k + 1);
            assert(next.drop_last() =~= all.take(k as int));
            assert(next.last() == define@);
        }
        match find_standing(macros, define) {
            None => {
                macros.push((*define).clone());
                assert(macros.deep_view() =~= had.push(define@));
            },
            Some(at) => {
                assert(had[at as int] == macros@[at as int]@);
                if !same_value(&macros[at], define) {
                    clashes.push((at, k));
                }
            },
        }
    }
    assert(all.take(all.len() as int) =~= all);
    clashes
}

/// One more macro changes no place, and has its own if it is the first.
proof fn lemma_standing(macros: Seq<Seq<char>>, more: Seq<char>, define: Seq<char>)
    ensures
        standing(macros, define) matches Some(at) ==> 0 <= at < macros.len()
            && standing(macros.push(more), define) == Some(at),
        standing(macros, define) is None && macro_key(more) == macro_key(define)
            ==> standing(macros.push(more), define) == Some(macros.len() as int),
{
    let keys = macros.map_values(|one: Seq<char>| macro_key(one));
    let longer = macros.push(more).map_values(|one: Seq<char>| macro_key(one));
    let name = macro_key(define);
    assert(longer =~= keys.push(macro_key(more)));
    keys.index_of_first_ensures(name);
    longer.index_of_first_ensures(name);
    if let Some(at) = keys.index_of_first(name) {
        assert(longer[at] == name);
    } else if macro_key(more) == name {
        assert(longer[keys.len() as int] == name);
        assert(longer.contains(name));
        let at = longer.index_of_first(name)->Some_0;
        if at < keys.len() {
            assert(keys[at] == name);
            assert(keys.contains(name));
        }
    }
}

/// A definition that stands keeps its place whatever is offered later.
pub proof fn lemma_stays(macros: Seq<Seq<char>>, offered: Seq<Seq<char>>, define: Seq<char>)
    ensures
        standing(macros, define) matches Some(at) ==> {
            let all = with_offered(macros, offered).0;
            &&& 0 <= at < macros.len() <= all.len()
            &&& standing(all, define) == Some(at) && all[at] == macros[at]
        },
    decreases offered.len(),
{
    if offered.len() == 0 {
        lemma_standing(macros, define, define);
    } else {
        lemma_stays(macros, offered.drop_last(), define);
        lemma_standing(with_offered(macros, offered.drop_last()).0, offered.last(), define);
    }
}

/// Whatever a dependency offers has the value of the definition that
/// stands, or is a clash.  By [`lemma_stays`] that definition is the same
/// for all dependencies, so no two values of a macro pass unnoticed.
pub proof fn lemma_offered(macros: Seq<Seq<char>>, offered: Seq<Seq<char>>, k: int)
    requires 0 <= k < offered.len() <= usize::MAX,
    ensures
        ({
            let (all, clashes) = with_offered(macros, offered);
            &&& standing(all, offered[k]) matches Some(at) && 0 <= at < all.len()
                && (value(all[at]) == value(offered[k]) || clashes.contains((at as usize, k as usize)))
        }),
    decreases offered.len(),
{
    let (had, before) = with_offered(macros, offered.drop_last());
    let (all, clashes) = with_offered(macros, offered);
    let define = offered.last();
    lemma_standing(had, define, offered[k]);
    lemma_standing(had, define, define);
    if k < offered.len() - 1 {
        lemma_offered(macros, offered.drop_last(), k);
        let clash = (standing(had, offered[k])->Some_0 as usize, k as usize);
        if before.contains(clash) {
            let c = choose|c: int| 0 <= c < before.len() && before[c] == clash;
            assert(clashes[c] == clash);
        }
    } else if clashes.len() > before.len() {
        assert(clashes.last() == (standing(had, define)->Some_0 as usize, k as usize));
        assert(clashes.contains(clashes.last()));
    }
}

/// `paths` are `dirs` as seen from `root`.
pub open spec fn rooted(paths: Seq<Utf8PathBuf>, root: &Utf8Path, dirs: Seq<Utf8PathBuf>) -> bool {
    &&& paths.len() == dirs.len()
    &&& forall|i: int| 0 <= i < dirs.len() ==> path_text(#[trigger] paths[i]) == joined_text(root, dirs[i])
}

/// `dirs` are the folders of a target's compiles: `user`, then those of its
/// package, whose root is `root`, and apart from them the `system` ones.  A
/// compiler that cannot tell system folders (`marks_system`) searches them
/// last.  No folder is added twice.
pub(super) open spec fn gathers(
    dirs: (Seq<Utf8PathBuf>, Seq<Utf8PathBuf>), user: Seq<Utf8PathBuf>, system: Seq<Utf8PathBuf>, root: &Utf8Path,
    package: Seq<Utf8PathBuf>, marks_system: bool,
) -> bool {
    exists|paths: Seq<Utf8PathBuf>| {
        let own = with_new(user, paths, system);
        &&& #[trigger] rooted(paths, root, package)
        &&& if marks_system {
            dirs.0 == own && dirs.1 == system
        } else {
            dirs.0 == with_new(own, system, Seq::empty()) && dirs.1.len() == 0
        }
    }
}

pub(super) fn folders(
    mut user: Vec<Utf8PathBuf>, system: Vec<Utf8PathBuf>, root: &Utf8Path, package: &[Utf8PathBuf], marks_system: bool,
) -> (dirs: (Vec<Utf8PathBuf>, Vec<Utf8PathBuf>))
    ensures gathers((dirs.0@, dirs.1@), user@, system@, root, package@, marks_system),
{
    let mut paths = Vec::with_capacity(package.len());
    for dir in seen: package
        invariant
            paths@.len() == seen.index(),
            forall|i: int| 0 <= i < paths@.len() ==> path_text(#[trigger] paths@[i]) == joined_text(root, package@[i]),
    {
        assert(*dir == package@[seen.index() as int]);
        paths.push(join(root, dir));
    }
    let ghost own = paths@;
    assert(rooted(own, root, package@));
    extend_new(&mut user, paths, &system);
    if marks_system {
        (user, system)
    } else {
        let none: Vec<Utf8PathBuf> = Vec::new();
        assert(none@ =~= Seq::empty());
        extend_new(&mut user, system, &none);
        (user, none)
    }
}

/// The package's extra flags for a compile of `language`: those for both
/// languages come first, so that those for one have the last word.
pub open spec fn package_flags(package: Option<&ResolvedProfileFlags>, language: SourceLanguage) -> Seq<Seq<char>> {
    match package {
        None => Seq::empty(),
        Some(package) => package.extra_compile_args.deep_view() + match language {
            SourceLanguage::C => package.cflags.deep_view(),
            SourceLanguage::Cxx => package.cxxflags.deep_view(),
        },
    }
}

pub(super) fn extra_flags(package: Option<&ResolvedProfileFlags>, language: SourceLanguage) -> (flags: Vec<String>)
    ensures flags.deep_view() == package_flags(package, language),
{
    let Some(package) = package else {
        let none: Vec<String> = Vec::new();
        assert(none.deep_view() =~= Seq::empty());
        return none;
    };
    let mut flags = package.extra_compile_args.clone();
    let own = match language {
        SourceLanguage::C => &package.cflags,
        SourceLanguage::Cxx => &package.cxxflags,
    };
    flags.extend_from_slice(own);
    assert(flags.deep_view() =~= package.extra_compile_args.deep_view() + own.deep_view());
    flags
}

} // verus!
