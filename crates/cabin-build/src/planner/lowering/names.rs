//! Link libraries and Apple frameworks in package order.

use cabin_core::ResolvedProfileFlags;
use std::collections::{HashMap, HashSet};
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::hash::{hash_map_inv, hash_set_inv};

verus! {

pub(super) open spec fn field(flags: ResolvedProfileFlags, frameworks: bool) -> Seq<Seq<char>> {
    if frameworks { flags.frameworks.deep_view() } else { flags.link_libs.deep_view() }
}

pub(super) open spec fn contributions(
    script: Option<&ResolvedProfileFlags>,
    packages: Seq<usize>,
    flags: Map<usize, ResolvedProfileFlags>,
    frameworks: bool,
) -> Seq<Seq<char>> {
    let first = match script {
        Some(s) => field(*s, frameworks),
        None => Seq::empty(),
    };
    first + packages.map_values(|p: usize|
        if flags.contains_key(p) { field(flags[p], frameworks) } else { Seq::empty() }
    ).flatten_alt()
}

pub(super) open spec fn kept(names: Seq<Seq<char>>, dedup: bool) -> Seq<Seq<char>> {
    if dedup { names.remove_duplicates(Seq::empty()) } else { names }
}

fn append(
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
    names: &[String],
    dedup: bool,
    Ghost(before): Ghost<Seq<Seq<char>>>,
)
    requires
        old(out).deep_view() == kept(before, dedup),
        hash_set_inv(old(seen)),
        dedup ==> old(seen).deep_view() == before.to_set(),
    ensures
        final(out).deep_view() == kept(before + names.deep_view(), dedup),
        hash_set_inv(final(seen)),
        dedup ==> final(seen).deep_view() == (before + names.deep_view()).to_set(),
{
    for name in items: names
        invariant
            hash_set_inv(seen),
            ({
                let prefix = before + names.deep_view().take(items.index() as int);
                &&& out.deep_view() == kept(prefix, dedup)
                &&& dedup ==> seen.deep_view() == prefix.to_set()
            }),
    {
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
        }
        if !dedup || seen.insert(name.clone()) {
            out.push(name.clone());
        }
    }
    assert(names.deep_view().take(names@.len() as int) =~= names.deep_view());
}

fn collect(
    script: Option<&ResolvedProfileFlags>,
    packages: &[usize],
    flags: &HashMap<usize, ResolvedProfileFlags>,
    frameworks: bool,
    dedup: bool,
) -> (names: Vec<String>)
    requires hash_map_inv(flags),
    ensures names.deep_view() == kept(contributions(script, packages@, flags@, frameworks), dedup),
{
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    assert(names.deep_view() =~= Seq::<Seq<char>>::empty());
    assert(seen.deep_view() =~= Seq::<Seq<char>>::empty().to_set());
    if let Some(s) = script {
        let list = if frameworks { &s.frameworks } else { &s.link_libs };
        append(&mut names, &mut seen, list, dedup, Ghost(Seq::empty()));
    }
    for pkg in order: packages
        invariant
            hash_map_inv(flags),
            hash_set_inv(&seen),
            ({
                let prior = contributions(script, packages@.take(order.index() as int), flags@, frameworks);
                &&& names.deep_view() == kept(prior, dedup)
                &&& dedup ==> seen.deep_view() == prior.to_set()
            }),
    {
        let ghost prefix = packages@.take(order.index() as int);
        let ghost prior = contributions(script, prefix, flags@, frameworks);
        proof {
            let lists = packages@.take(order.index() + 1).map_values(|p: usize|
                if flags@.contains_key(p) { field(flags@[p], frameworks) } else { Seq::empty() }
            );
            assert(lists.drop_last() =~= prefix.map_values(|p: usize|
                if flags@.contains_key(p) { field(flags@[p], frameworks) } else { Seq::empty() }
            ));
            assert(contributions(script, packages@.take(order.index() + 1), flags@, frameworks)
                =~= prior + lists.last());
        }
        if let Some(s) = flags.get(pkg) {
            let list = if frameworks { &s.frameworks } else { &s.link_libs };
            append(&mut names, &mut seen, list, dedup, Ghost(prior));
        }
    }
    assert(packages@.take(packages@.len() as int) =~= packages@);
    names
}

/// Apple links warn about repetitions. Other linkers can need each
/// library after every package that uses it and have no frameworks.
/// The planner's flags use immutable usize keys and the default hasher.
pub(super) fn ordered(
    script: Option<&ResolvedProfileFlags>,
    packages: &[usize],
    flags: &HashMap<usize, ResolvedProfileFlags>,
    apple: bool,
) -> (result: (Vec<String>, Vec<String>))
    requires hash_map_inv(flags),
    ensures
        result.0.deep_view() == kept(contributions(script, packages@, flags@, false), apple),
        result.1.deep_view() == if apple {
            contributions(script, packages@, flags@, true).remove_duplicates(Seq::empty())
        } else { Seq::empty() },
{
    let libs = collect(script, packages, flags, false, apple);
    let frameworks = if apple { collect(script, packages, flags, true, true) } else { Vec::new() };
    (libs, frameworks)
}

} // verus!
