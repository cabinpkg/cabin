//! Link libraries and Apple frameworks in package order.

use cabin_core::ResolvedProfileFlags;
use std::collections::{HashMap, HashSet};
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::hash::{hash_map_inv, hash_set_inv};

verus! {

/// What the system supplies for a link, by bare name.
pub(crate) struct SystemNames {
    pub(crate) link_libs: Vec<String>,
    pub(crate) frameworks: Vec<String>,
    /// Those the program can run without.
    pub(crate) weak_frameworks: Vec<String>,
}

#[derive(Clone, Copy)]
pub(super) enum Field {
    LinkLibs,
    Frameworks,
    WeakFrameworks,
}

pub(super) open spec fn field(flags: ResolvedProfileFlags, field: Field) -> Seq<Seq<char>> {
    match field {
        Field::LinkLibs => flags.link_libs.deep_view(),
        Field::Frameworks => flags.frameworks.deep_view(),
        Field::WeakFrameworks => flags.weak_frameworks.deep_view(),
    }
}

fn listed(flags: &ResolvedProfileFlags, of: Field) -> (list: &Vec<String>)
    ensures list.deep_view() == field(*flags, of),
{
    match of {
        Field::LinkLibs => &flags.link_libs,
        Field::Frameworks => &flags.frameworks,
        Field::WeakFrameworks => &flags.weak_frameworks,
    }
}

pub(super) open spec fn contributions(
    script: Option<&ResolvedProfileFlags>,
    packages: Seq<usize>,
    flags: Map<usize, ResolvedProfileFlags>,
    of: Field,
) -> Seq<Seq<char>> {
    let first = match script {
        Some(s) => field(*s, of),
        None => Seq::empty(),
    };
    first + packages.map_values(|p: usize|
        if flags.contains_key(p) { field(flags[p], of) } else { Seq::empty() }
    ).flatten_alt()
}

pub(super) open spec fn kept(names: Seq<Seq<char>>, dedup: bool) -> Seq<Seq<char>> {
    if dedup { names.remove_duplicates(Seq::empty()) } else { names }
}

/// `out` follows `front`, and both together are what is kept of `before`.
fn append(
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
    names: &[String],
    dedup: bool,
    Ghost(front): Ghost<Seq<Seq<char>>>,
    Ghost(before): Ghost<Seq<Seq<char>>>,
)
    requires
        front + old(out).deep_view() == kept(before, dedup),
        hash_set_inv(old(seen)),
        dedup ==> old(seen).deep_view() == before.to_set(),
    ensures
        front + final(out).deep_view() == kept(before + names.deep_view(), dedup),
        hash_set_inv(final(seen)),
        dedup ==> final(seen).deep_view() == (before + names.deep_view()).to_set(),
{
    assert(before + names.deep_view().take(0) =~= before);
    for name in items: names
        invariant
            hash_set_inv(seen),
            ({
                let prefix = before + names.deep_view().take(items.index() as int);
                &&& front + out.deep_view() == kept(prefix, dedup)
                &&& dedup ==> seen.deep_view() == prefix.to_set()
            }),
    {
        let ghost shown = out.deep_view();
        proof {
            assert(vstd::laws_eq::obeys_deep_eq::<String>()) by {
                reveal(vstd::laws_eq::obeys_deep_eq);
            }
            let prefix = before + names.deep_view().take(items.index() as int);
            assert(before + names.deep_view().take(items.index() + 1) =~= prefix.push(name@));
            prefix.lemma_push_to_set_commute(name@);
            prefix.lemma_remove_duplicates_append(name@, Seq::empty());
            assert(prefix.push(name@) =~= prefix + seq![name@]);
            assert(prefix + Seq::empty() =~= prefix);
            assert(front + shown.push(name@) =~= (front + shown) + seq![name@]);
        }
        if !dedup || seen.insert(name.clone()) {
            out.push(name.clone());
            assert(out.deep_view() =~= shown.push(name@));
        }
    }
    assert(names.deep_view().take(names@.len() as int) =~= names.deep_view());
}

/// The names of one field, with `dedup` only those that `before`, already
/// in `seen`, does not have.
fn collect(
    script: Option<&ResolvedProfileFlags>,
    packages: &[usize],
    flags: &HashMap<usize, ResolvedProfileFlags>,
    of: Field,
    dedup: bool,
    seen: &mut HashSet<String>,
    Ghost(before): Ghost<Seq<Seq<char>>>,
) -> (names: Vec<String>)
    requires
        hash_map_inv(flags),
        hash_set_inv(old(seen)),
        dedup ==> old(seen).deep_view() == before.to_set(),
    ensures
        ({
            let all = before + contributions(script, packages@, flags@, of);
            &&& kept(before, dedup) + names.deep_view() == kept(all, dedup)
            &&& hash_set_inv(final(seen))
            &&& dedup ==> final(seen).deep_view() == all.to_set()
        }),
{
    let mut names = Vec::new();
    let ghost front = kept(before, dedup);
    assert(front + names.deep_view() =~= front);
    assert(before + contributions(None, packages@.take(0), flags@, of) =~= before);
    if let Some(s) = script {
        append(&mut names, seen, listed(s, of), dedup, Ghost(front), Ghost(before));
        assert(before + contributions(script, packages@.take(0), flags@, of) =~= before + field(*s, of));
    }
    for pkg in order: packages
        invariant
            hash_map_inv(flags),
            hash_set_inv(seen),
            ({
                let prior = before + contributions(script, packages@.take(order.index() as int), flags@, of);
                &&& front + names.deep_view() == kept(prior, dedup)
                &&& dedup ==> seen.deep_view() == prior.to_set()
            }),
    {
        let ghost prefix = packages@.take(order.index() as int);
        let ghost prior = before + contributions(script, prefix, flags@, of);
        proof {
            let lists = packages@.take(order.index() + 1).map_values(|p: usize|
                if flags@.contains_key(p) { field(flags@[p], of) } else { Seq::empty() }
            );
            assert(lists.drop_last() =~= prefix.map_values(|p: usize|
                if flags@.contains_key(p) { field(flags@[p], of) } else { Seq::empty() }
            ));
            assert(before + contributions(script, packages@.take(order.index() + 1), flags@, of)
                =~= prior + lists.last());
        }
        if let Some(s) = flags.get(pkg) {
            append(&mut names, seen, listed(s, of), dedup, Ghost(front), Ghost(prior));
        }
    }
    assert(packages@.take(packages@.len() as int) =~= packages@);
    names
}

/// Apple links warn about repetitions. Other linkers can need each
/// library after every package that uses it and have no frameworks.
/// A link names each framework once, and weakly only if every package
/// that lists it does: one that lists it in `frameworks` needs it.
/// The planner's flags use immutable usize keys and the default hasher.
pub(super) fn ordered(
    script: Option<&ResolvedProfileFlags>,
    packages: &[usize],
    flags: &HashMap<usize, ResolvedProfileFlags>,
    apple: bool,
) -> (names: SystemNames)
    requires hash_map_inv(flags),
    ensures
        names.link_libs.deep_view()
            == kept(contributions(script, packages@, flags@, Field::LinkLibs), apple),
        !apple ==> names.frameworks@.len() == 0 && names.weak_frameworks@.len() == 0,
        apple ==> ({
            let needed = contributions(script, packages@, flags@, Field::Frameworks);
            let weak = contributions(script, packages@, flags@, Field::WeakFrameworks);
            &&& names.frameworks.deep_view() == needed.remove_duplicates(Seq::empty())
            &&& names.frameworks.deep_view() + names.weak_frameworks.deep_view()
                == (needed + weak).remove_duplicates(Seq::empty())
        }),
{
    let ghost none = Seq::<Seq<char>>::empty();
    let mut seen = HashSet::new();
    assert(seen.deep_view() =~= none.to_set());
    let link_libs = collect(script, packages, flags, Field::LinkLibs, apple, &mut seen, Ghost(none));
    let (mut frameworks, mut weak_frameworks) = (Vec::new(), Vec::new());
    let ghost needed = contributions(script, packages@, flags@, Field::Frameworks);
    if apple {
        let mut seen = HashSet::new();
        assert(seen.deep_view() =~= none.to_set());
        frameworks = collect(script, packages, flags, Field::Frameworks, true, &mut seen, Ghost(none));
        assert(none + needed =~= needed);
        weak_frameworks =
            collect(script, packages, flags, Field::WeakFrameworks, true, &mut seen, Ghost(needed));
        assert(none + frameworks.deep_view() =~= frameworks.deep_view());
    }
    proof {
        let libs = contributions(script, packages@, flags@, Field::LinkLibs);
        assert(none + libs =~= libs);
        assert(none + link_libs.deep_view() =~= link_libs.deep_view());
    }
    SystemNames { link_libs, frameworks, weak_frameworks }
}

} // verus!
