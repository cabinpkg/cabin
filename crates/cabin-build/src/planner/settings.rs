//! What the compiles of a target share: the folders they search, the
//! macros they define and the flags of its package, as verified code
//! (`cargo verify`).  Which folders and macros its dependencies offer is
//! up to [`super::lowering::collect_interface`].

use std::collections::HashSet;

#[cfg(verus_only)]
use cabin_core::build_flags::macro_key;
use cabin_core::{ResolvedProfileFlags, SourceLanguage, macro_name};
#[cfg(verus_only)]
use cabin_driver::{path_text, same_path};
use camino::{Utf8Path, Utf8PathBuf};
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::hash::hash_set_inv;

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

fn extend_new(dirs: &mut Vec<Utf8PathBuf>, more: Vec<Utf8PathBuf>, other: &[Utf8PathBuf])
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

/// `paths` are `dirs` as seen from `root`.
pub open spec fn rooted(paths: Seq<Utf8PathBuf>, root: &Utf8Path, dirs: Seq<Utf8PathBuf>) -> bool {
    &&& paths.len() == dirs.len()
    &&& forall|i: int| 0 <= i < dirs.len() ==> path_text(#[trigger] paths[i]) == joined_text(root, dirs[i])
}

/// The folders of a target's compiles: `user`, then those of its package,
/// whose root is `root`, and apart from them the `system` ones.  A compiler
/// that cannot tell system folders (`marks_system`) searches them last.  No
/// folder is added twice.
pub(super) fn folders(
    mut user: Vec<Utf8PathBuf>, system: Vec<Utf8PathBuf>, root: &Utf8Path, package: &[Utf8PathBuf], marks_system: bool,
) -> (dirs: (Vec<Utf8PathBuf>, Vec<Utf8PathBuf>))
    ensures
        exists|paths: Seq<Utf8PathBuf>| {
            let own = with_new(user@, paths, system@);
            &&& #[trigger] rooted(paths, root, package@)
            &&& if marks_system {
                dirs.0@ == own && dirs.1@ == system@
            } else {
                dirs.0@ == with_new(own, system@, Seq::empty()) && dirs.1@.len() == 0
            }
        },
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
pub(super) fn extra_flags(package: Option<&ResolvedProfileFlags>, language: SourceLanguage) -> (flags: Vec<String>)
    ensures
        flags.deep_view() == match package {
            None => Seq::empty(),
            Some(package) => package.extra_compile_args.deep_view() + match language {
                SourceLanguage::C => package.cflags.deep_view(),
                SourceLanguage::Cxx => package.cxxflags.deep_view(),
            },
        },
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
