//! The compiled module interfaces each compile of a target reads, as
//! verified code (`cargo verify`).

use std::collections::BTreeMap;

#[cfg(verus_only)]
use vstd::laws_cmp::{obeys_cmp, obeys_cmp_deep_eq};
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::btree::{
    btree_map_deep_view_impl, btree_map_inv, lemma_btree_map_deepview_dom,
};
#[cfg(verus_only)]
use vstd::std_specs::cmp::OrdSpec;
#[cfg(verus_only)]
use vstd::std_specs::iter::IteratorSpec;

verus! {

/// Map operations on string keys need a lawful order, agreement
/// with equality of text, and a well-formed tree. `lemma_string_order`
/// derives the second condition from the first.
pub open spec fn sound(map: &BTreeMap<String, String>) -> bool {
    obeys_cmp::<String>() && obeys_cmp_deep_eq::<String>() && btree_map_inv(map)
}

/// An entry of `map` is an entry of its deep view.
proof fn lemma_entry(map: &BTreeMap<String, String>, key: String)
    requires
        sound(map),
        map@.contains_key(key),
    ensures
        map.deep_view().contains_key(key@),
        map.deep_view()[key@] == map@[key]@,
{
    reveal(btree_map_deep_view_impl);
    reveal(vstd::laws_cmp::obeys_cmp_ord);
    broadcast use
        vstd::map::group_map_lemmas,
        vstd::set::group_set_lemmas,
        Set::lemma_map_contains,
    ;

    assert(map.deep_view().contains_key(key.deep_view()));
    let stored = choose|stored: String|
        map@.contains_key(stored) && #[trigger] stored.deep_view() == key.deep_view();
    assert(stored.cmp_spec(&key) is Equal);
    assert(stored == key);
}

/// An entry of the deep view of `map` is an entry of `map`.
proof fn lemma_deep_entry(map: &BTreeMap<String, String>, name: Seq<char>)
    requires
        sound(map),
        map.deep_view().contains_key(name),
    ensures
        exists|key: String| #[trigger] map@.contains_key(key) && key@ == name,
{
    reveal(btree_map_deep_view_impl);
    broadcast use
        vstd::map::group_map_lemmas,
        vstd::set::group_set_lemmas,
        Set::lemma_map_contains,
    ;

    let key = choose|key: String| map@.contains_key(key) && #[trigger] key.deep_view() == name;
    assert(map@.contains_key(key) && key@ == name);
}

/// Add every entry of `from` to `into`, in place of one `into` has
/// under the same name.
fn add(into: &mut BTreeMap<String, String>, from: &BTreeMap<String, String>)
    ensures
        sound(old(into)) && sound(from) ==> {
            &&& sound(final(into))
            &&& with(old(into).deep_view(), from.deep_view(), final(into).deep_view())
        },
{
    let mut entries = from.iter();
    let ghost all = entries.remaining();
    // Counted, so that the loop ends whatever the iterator does: that
    // the iterator ends is the library's word, which `sound` holds.
    let count = from.len();
    let mut seen = 0;
    while seen < count
        invariant
            seen <= count,
            sound(old(into)) && sound(from) ==> {
                let before = old(into).deep_view();
                let added = from.deep_view();
                let now = into.deep_view();
                &&& sound(into)
                &&& all.len() == count
                &&& entries.remaining() == all.skip(seen as int)
                &&& forall|i: int|
                    0 <= i < all.len() ==> from@.contains_key(*(#[trigger] all[i]).0)
                        && from@[*all[i].0] == *all[i].1
                &&& forall|i: int|
                    0 <= i < seen ==> now.contains_key((#[trigger] all[i]).0@) && now[all[i].0@]
                        == all[i].1@
                &&& forall|name: Seq<char>| #[trigger]
                    before.contains_key(name) ==> now.contains_key(name)
                &&& forall|name: Seq<char>| #[trigger]
                    now.contains_key(name) ==> (added.contains_key(name) && now[name]
                        == added[name]) || (before.contains_key(name) && now[name]
                        == before[name])
            },
        decreases count - seen,
    {
        let ghost was = into.deep_view();
        if let Some((name, interface)) = entries.next() {
            into.insert(name.clone(), interface.clone());
            proof {
                if sound(old(into)) && sound(from) {
                    assert(all.skip(seen as int)[0] == all[seen as int]);
                    assert(all.skip(seen as int).drop_first() =~= all.skip(seen + 1));
                    lemma_entry(from, *name);
                    assert(into.deep_view() == was.insert(name@, interface@));
                    assert forall|i: int| 0 <= i < seen + 1 implies into.deep_view().contains_key(
                        (#[trigger] all[i]).0@,
                    ) && into.deep_view()[all[i].0@] == all[i].1@ by {
                        if i < seen && all[i].0@ == name@ {
                            lemma_entry(from, *all[i].0);
                        }
                    }
                }
            };
        } else {
            proof {
                if sound(old(into)) && sound(from) {
                    assert(all.skip(seen as int).len() > 0);
                }
            };
        }
        seen += 1;
    }
    proof {
        if sound(old(into)) && sound(from) {
            assert forall|name: Seq<char>| #[trigger]
                from.deep_view().contains_key(name) implies into.deep_view().contains_key(name)
                && into.deep_view()[name] == from.deep_view()[name] by {
                lemma_deep_entry(from, name);
                let key = choose|key: String| #[trigger] from@.contains_key(key) && key@ == name;
                lemma_entry(from, key);
                assert(all.contains((&key, &from@[key])));
                let i = choose|i: int| 0 <= i < all.len() && all[i] == (&key, &from@[key]);
                assert(into.deep_view().contains_key(all[i].0@));
            }
        }
    };
}

/// Where the module a source imports is declared.
pub enum Declared<'a> {
    /// By the source of this target at this index.
    Here(usize),
    /// By a dependency, whose table gives what a compile importing the
    /// module reads with it.
    There(&'a BTreeMap<String, String>),
}

/// A module a source imports, and its compiled interface.
pub struct Import<'a> {
    pub module: &'a str,
    pub interface: &'a str,
    pub declared: Declared<'a>,
}

/// Each of the first `count` of `order` comes after the sources it
/// imports a module from.
pub open spec fn follows(imports: Seq<Vec<Import>>, order: Seq<usize>, count: int) -> bool {
    forall|p: int, k: int|
        0 <= p < count && 0 <= k < imports[order[p] as int]@.len() ==> (
        #[trigger] imports[order[p] as int]@[k].declared matches Declared::Here(declarer)
            ==> exists|q: int| 0 <= q < p && order[q] == declarer)
}

/// `order` lists every source once, each after the sources it imports
/// a module from.
pub open spec fn ordered(imports: Seq<Vec<Import>>, order: Seq<usize>) -> bool {
    &&& forall|p: int| 0 <= p < order.len() ==> #[trigger] order[p] < imports.len()
    &&& order.no_duplicates()
    &&& forall|source: usize| source < imports.len() ==> #[trigger] order.contains(source)
    &&& follows(imports, order, order.len() as int)
}

/// `done` marks the first `count` of `order`, each of which it has a
/// flag for, and no other source.
pub open spec fn marks(order: Seq<usize>, done: Seq<bool>, count: int) -> bool {
    forall|i: int|
        0 <= i < done.len() ==> (#[trigger] done[i] <==> exists|q: int|
            0 <= q < count && order[q] == i)
}

/// String equality is equality of text in vstd. A lawful ordering
/// therefore agrees with the deep view of a string.
proof fn lemma_string_order()
    ensures
        obeys_cmp::<String>() ==> obeys_cmp_deep_eq::<String>(),
{
    reveal(vstd::laws_cmp::obeys_cmp_ord);
    reveal(vstd::laws_cmp::obeys_cmp_partial_ord);
}

/// String's lexicographic order is lawful and the imported maps are
/// well formed. Serde deserializes each from `BTreeMap::new` and
/// `insert`, which preserve the invariant for a lawful key order.
pub open spec fn tables_sound(imports: Seq<Vec<Import>>) -> bool {
    &&& obeys_cmp::<String>()
    &&& forall|source: int, k: int|
        0 <= source < imports.len() && 0 <= k < imports[source]@.len() ==> (
        #[trigger] imports[source]@[k].declared matches Declared::There(table)
            ==> btree_map_inv(table))
}

/// Every one of `maps` is a map the standard library keeps well
/// formed.
pub open spec fn maps_sound(maps: Seq<BTreeMap<String, String>>) -> bool {
    forall|i: int| 0 <= i < maps.len() ==> btree_map_inv(#[trigger] &maps[i])
}

/// `after` is `before` with the entries of `added`, each in place of
/// one `before` has under the same name.
pub open spec fn with(
    before: Map<Seq<char>, Seq<char>>,
    added: Map<Seq<char>, Seq<char>>,
    after: Map<Seq<char>, Seq<char>>,
) -> bool {
    &&& forall|name: Seq<char>| #[trigger]
        added.contains_key(name) ==> after.contains_key(name) && after[name] == added[name]
    &&& forall|name: Seq<char>| #[trigger] before.contains_key(name) ==> after.contains_key(name)
    &&& forall|name: Seq<char>| #[trigger]
        after.contains_key(name) ==> (added.contains_key(name) && after[name] == added[name]) || (
        before.contains_key(name) && after[name] == before[name])
}

/// Each source `source` imports a module from is marked in `done`.
pub open spec fn declarers_done(imports: Seq<Vec<Import>>, done: Seq<bool>, source: int) -> bool {
    forall|k: int|
        0 <= k < imports[source]@.len() ==> (
        #[trigger] imports[source]@[k].declared matches Declared::Here(declarer) ==> declarer
            < done.len() && done[declarer as int])
}

/// `all` holds the module `import` names and all that is read with it.
pub open spec fn holds(
    reads: Seq<BTreeMap<String, String>>,
    all: Map<Seq<char>, Seq<char>>,
    import: Import,
) -> bool {
    &&& all.contains_key(import.module@)
    &&& match import.declared {
        Declared::Here(declarer) => declarer < reads.len() && forall|name: Seq<char>|
            reads[declarer as int].deep_view().contains_key(name) ==> #[trigger] all.contains_key(
                name,
            ),
        Declared::There(table) => forall|name: Seq<char>|
            table.deep_view().contains_key(name) ==> #[trigger] all.contains_key(name),
    }
}

/// The compile of `source` reads each module it imports and, with it,
/// all the compile of that module's own source reads, or all its
/// dependency's table lists.
pub open spec fn reads_imports(
    imports: Seq<Vec<Import>>,
    reads: Seq<BTreeMap<String, String>>,
    source: int,
) -> bool {
    forall|k: int|
        0 <= k < imports[source]@.len() ==> holds(
            reads,
            reads[source].deep_view(),
            #[trigger] imports[source]@[k],
        )
}

/// Import `k` of `source` is why its compile reads `name` as
/// `interface`: it names that module, or what is read with it does.
pub open spec fn reads_for(
    imports: Seq<Vec<Import>>,
    reads: Seq<BTreeMap<String, String>>,
    source: int,
    name: Seq<char>,
    interface: Seq<char>,
    k: int,
) -> bool {
    let import = imports[source]@[k];
    &&& 0 <= k < imports[source]@.len()
    &&& (import.module@ == name && import.interface@ == interface) || match import.declared {
        Declared::Here(declarer) => declarer < reads.len()
            && reads[declarer as int].deep_view().contains_key(name)
            && reads[declarer as int].deep_view()[name] == interface,
        Declared::There(table) => table.deep_view().contains_key(name)
            && table.deep_view()[name] == interface,
    }
}

/// The compile of `source` reads nothing but that.
pub open spec fn reads_only_imports(
    imports: Seq<Vec<Import>>,
    reads: Seq<BTreeMap<String, String>>,
    source: int,
) -> bool {
    forall|name: Seq<char>| #[trigger]
        reads[source].deep_view().contains_key(name) ==> exists|k: int|
            reads_for(imports, reads, source, name, reads[source].deep_view()[name], k)
}

/// `naming` has every module `imports` names, and every module a
/// table lists, with the interface it has there: a name has one
/// interface.
pub open spec fn named(imports: Seq<Vec<Import>>, naming: Map<Seq<char>, Seq<char>>) -> bool {
    forall|source: int, k: int|
        0 <= source < imports.len() && 0 <= k < imports[source]@.len() ==> {
            let import = #[trigger] imports[source]@[k];
            &&& naming.contains_key(import.module@)
            &&& naming[import.module@] == import.interface@
            &&& import.declared matches Declared::There(table) ==> forall|name: Seq<char>|
                #[trigger] table.deep_view().contains_key(name) ==> naming.contains_key(name)
                    && naming[name] == table.deep_view()[name]
        }
}

/// Where a name has one interface, the compiles of the first `count`
/// of `order` read each module as that interface.
proof fn lemma_reads_named_upto(
    imports: Seq<Vec<Import>>,
    order: Seq<usize>,
    reads: Seq<BTreeMap<String, String>>,
    naming: Map<Seq<char>, Seq<char>>,
    count: int,
)
    requires
        ordered(imports, order),
        reads.len() == imports.len(),
        forall|source: int|
            0 <= source < imports.len() ==> #[trigger] reads_only_imports(imports, reads, source),
        named(imports, naming),
        0 <= count <= order.len(),
    ensures
        forall|p: int, name: Seq<char>|
            0 <= p < count && #[trigger] reads[order[p] as int].deep_view().contains_key(name)
                ==> naming.contains_key(name) && reads[order[p] as int].deep_view()[name]
                == naming[name],
    decreases count,
{
    if count > 0 {
        lemma_reads_named_upto(imports, order, reads, naming, count - 1);
        let source = order[count - 1] as int;
        assert(reads_only_imports(imports, reads, source));
        assert forall|name: Seq<char>| #[trigger]
            reads[source].deep_view().contains_key(name) implies naming.contains_key(name)
            && reads[source].deep_view()[name] == naming[name] by {
            let interface = reads[source].deep_view()[name];
            let k = choose|k: int| reads_for(imports, reads, source, name, interface, k);
            let import = imports[source]@[k];
            if !(import.module@ == name && import.interface@ == interface) {
                if let Declared::Here(declarer) = import.declared {
                    // The declarer comes earlier in `order`.
                    let q = choose|q: int| 0 <= q < count - 1 && order[q] == declarer;
                    assert(reads[order[q] as int].deep_view().contains_key(name));
                }
            }
        }
    }
}

/// Where a name has one interface, each compile reads a module as
/// that interface.
pub proof fn lemma_reads_named(
    imports: Seq<Vec<Import>>,
    order: Seq<usize>,
    reads: Seq<BTreeMap<String, String>>,
    naming: Map<Seq<char>, Seq<char>>,
)
    requires
        ordered(imports, order),
        reads.len() == imports.len(),
        forall|source: int|
            0 <= source < imports.len() ==> #[trigger] reads_only_imports(imports, reads, source),
        named(imports, naming),
    ensures
        forall|source: usize, name: Seq<char>|
            source < imports.len() && #[trigger] reads[source as int].deep_view().contains_key(name)
                ==> naming.contains_key(name) && reads[source as int].deep_view()[name]
                == naming[name],
{
    lemma_reads_named_upto(imports, order, reads, naming, order.len() as int);
    assert forall|source: usize, name: Seq<char>|
        source < imports.len() && #[trigger] reads[source as int].deep_view().contains_key(
            name,
        ) implies naming.contains_key(name) && reads[source as int].deep_view()[name]
        == naming[name] by {
        assert(order.contains(source));
        let p = choose|p: int| 0 <= p < order.len() && order[p] == source;
        assert(reads[order[p] as int].deep_view().contains_key(name));
    }
}

/// What the compile of source `index` reads, given in `reads` what
/// the compiles of the sources marked in `done` read.  `None` unless
/// every source it imports a module from is marked.
fn read_by(
    imports: &[Vec<Import>],
    reads: &[BTreeMap<String, String>],
    done: &[bool],
    index: usize,
) -> (result: Option<BTreeMap<String, String>>)
    requires
        index < imports@.len(),
        reads@.len() == imports@.len(),
        done@.len() == imports@.len(),
    ensures
        result is Some <==> declarers_done(imports@, done@, index as int),
        result matches Some(all) ==> (tables_sound(imports@) && maps_sound(reads@) ==> {
            &&& btree_map_inv(&all)
            &&& forall|j: int|
                0 <= j < imports@[index as int]@.len() ==> holds(
                    reads@,
                    all.deep_view(),
                    #[trigger] imports@[index as int]@[j],
                )
            &&& forall|name: Seq<char>| #[trigger]
                all.deep_view().contains_key(name) ==> exists|j: int|
                    reads_for(imports@, reads@, index as int, name, all.deep_view()[name], j)
        }),
{
    let source = &imports[index];
    let mut all: BTreeMap<String, String> = BTreeMap::new();
    proof {
        broadcast use lemma_btree_map_deepview_dom;

        assert(all.deep_view().dom() =~= Set::empty());
    }
    let mut k = 0;
    while k < source.len()
        invariant
            k <= source@.len(),
            source == &imports@[index as int],
            index < imports@.len(),
            reads@.len() == imports@.len(),
            done@.len() == imports@.len(),
            forall|j: int|
                0 <= j < k ==> (#[trigger] source@[j].declared matches Declared::Here(declarer)
                    ==> declarer < done@.len() && done@[declarer as int]),
            tables_sound(imports@) && maps_sound(reads@) ==> {
                &&& btree_map_inv(&all)
                &&& forall|j: int|
                    0 <= j < k ==> holds(reads@, all.deep_view(), #[trigger] source@[j])
                &&& forall|name: Seq<char>| #[trigger]
                    all.deep_view().contains_key(name) ==> exists|j: int|
                        j < k && reads_for(
                            imports@,
                            reads@,
                            index as int,
                            name,
                            all.deep_view()[name],
                            j,
                        )
            },
        decreases source@.len() - k,
    {
        proof {
            lemma_string_order();
        }
        let import = &source[k];
        let ghost was = all.deep_view();
        match import.declared {
            Declared::Here(declarer) => {
                if declarer >= imports.len() || !done[declarer] {
                    return None;
                }
                add(&mut all, &reads[declarer]);
            },
            Declared::There(table) => {
                add(&mut all, table);
            },
        }
        let ghost added = all.deep_view();
        proof {
            if tables_sound(imports@) && maps_sound(reads@) {
                assert(btree_map_inv(&all));
                assert(forall|name: Seq<char>| #[trigger]
                    was.contains_key(name) ==> added.contains_key(name));
            }
        }
        all.insert(import.module.to_owned(), import.interface.to_owned());
        proof {
            if tables_sound(imports@) && maps_sound(reads@) {
                let now = all.deep_view();
                lemma_read_with(imports@, reads@, index as int, k as int, was, added, now);
            }
        }
        k += 1;
    }
    Some(all)
}

/// `now`, what the compile of `source` reads once import `k` is
/// counted: `added` is `was`, what it read for the imports before `k`,
/// with all that is read with the module `k` names, and `now` is
/// `added` with that module.
proof fn lemma_read_with(
    imports: Seq<Vec<Import>>,
    reads: Seq<BTreeMap<String, String>>,
    source: int,
    k: int,
    was: Map<Seq<char>, Seq<char>>,
    added: Map<Seq<char>, Seq<char>>,
    now: Map<Seq<char>, Seq<char>>,
)
    requires
        0 <= k < imports[source]@.len(),
        forall|j: int| 0 <= j < k ==> holds(reads, was, #[trigger] imports[source]@[j]),
        forall|name: Seq<char>| #[trigger]
            was.contains_key(name) ==> exists|j: int|
                j < k && reads_for(imports, reads, source, name, was[name], j),
        match imports[source]@[k].declared {
            Declared::Here(declarer) => declarer < reads.len() && with(
                was,
                reads[declarer as int].deep_view(),
                added,
            ),
            Declared::There(table) => with(was, table.deep_view(), added),
        },
        now == added.insert(imports[source]@[k].module@, imports[source]@[k].interface@),
    ensures
        forall|j: int| 0 <= j < k + 1 ==> holds(reads, now, #[trigger] imports[source]@[j]),
        forall|name: Seq<char>| #[trigger]
            now.contains_key(name) ==> exists|j: int|
                j < k + 1 && reads_for(imports, reads, source, name, now[name], j),
{
    let import = imports[source]@[k];
    assert forall|j: int| 0 <= j < k + 1 implies holds(
        reads,
        now,
        #[trigger] imports[source]@[j],
    ) by {
        // A name an earlier import put in `was` is still a name of
        // `added`, which also has those read with this import.
        let held = if j < k {
            was
        } else {
            added
        };
        match imports[source]@[j].declared {
            Declared::Here(declarer) => {
                assert forall|name: Seq<char>|
                    reads[declarer as int].deep_view().contains_key(
                        name,
                    ) implies #[trigger] now.contains_key(name) by {
                    assert(held.contains_key(name));
                }
            },
            Declared::There(table) => {
                assert forall|name: Seq<char>|
                    table.deep_view().contains_key(name) implies #[trigger] now.contains_key(
                    name,
                ) by {
                    assert(held.contains_key(name));
                }
            },
        }
        if j < k {
            assert(was.contains_key(imports[source]@[j].module@));
        }
    }
    assert forall|name: Seq<char>| #[trigger] now.contains_key(name) implies exists|j: int|
        j < k + 1 && reads_for(imports, reads, source, name, now[name], j) by {
        if name != import.module@ && was.contains_key(name) && added[name] == was[name] {
            let j = choose|j: int| j < k && reads_for(imports, reads, source, name, was[name], j);
            assert(reads_for(imports, reads, source, name, now[name], j));
        } else {
            assert(reads_for(imports, reads, source, name, now[name], k));
        }
    }
}

/// Marking `index`, whose compile reads `reads[index]`, leaves what
/// was proved of the sources marked before, and proves it of `index`.
proof fn lemma_marked(
    imports: Seq<Vec<Import>>,
    before: Seq<BTreeMap<String, String>>,
    reads: Seq<BTreeMap<String, String>>,
    was_done: Seq<bool>,
    index: int,
)
    requires
        0 <= index < imports.len(),
        before.len() == imports.len(),
        was_done.len() == imports.len(),
        !was_done[index],
        reads == before.update(index, reads[index]),
        forall|i: int|
            0 <= i < imports.len() && (was_done[i] || i == index) ==> #[trigger] declarers_done(
                imports,
                was_done,
                i,
            ),
        forall|i: int|
            0 <= i < imports.len() && was_done[i] ==> #[trigger] reads_imports(imports, before, i),
        forall|i: int|
            0 <= i < imports.len() && was_done[i] ==> #[trigger] reads_only_imports(
                imports,
                before,
                i,
            ),
        forall|j: int|
            0 <= j < imports[index]@.len() ==> holds(
                before,
                reads[index].deep_view(),
                #[trigger] imports[index]@[j],
            ),
        forall|name: Seq<char>| #[trigger]
            reads[index].deep_view().contains_key(name) ==> exists|j: int|
                reads_for(imports, before, index, name, reads[index].deep_view()[name], j),
    ensures
        forall|i: int|
            0 <= i < imports.len() && (was_done[i] || i == index) ==> #[trigger] reads_imports(
                imports,
                reads,
                i,
            ),
        forall|i: int|
            0 <= i < imports.len() && (was_done[i] || i == index)
                ==> #[trigger] reads_only_imports(imports, reads, i),
{
    assert forall|i: int|
        0 <= i < imports.len() && (#[trigger] was_done[i] || i == index) implies reads_imports(
        imports,
        reads,
        i,
    ) && reads_only_imports(imports, reads, i) by {
        assert(declarers_done(imports, was_done, i));
        if i != index {
            assert(reads_imports(imports, before, i));
            assert(reads_only_imports(imports, before, i));
        }
        // A source marked before, or imported from here, is not
        // `index`: what its compile reads is as it was.
        assert forall|j: int| 0 <= j < imports[i]@.len() implies (
        #[trigger] imports[i]@[j].declared matches Declared::Here(declarer) ==> declarer != index
            && reads[declarer as int] == before[declarer as int]) by {
            if let Declared::Here(declarer) = imports[i]@[j].declared {
                assert(was_done[declarer as int]);
            }
        }
        assert forall|j: int| 0 <= j < imports[i]@.len() implies holds(
            reads,
            reads[i].deep_view(),
            #[trigger] imports[i]@[j],
        ) by {
            assert(holds(before, reads[i].deep_view(), imports[i]@[j]));
        }
        assert forall|name: Seq<char>| #[trigger]
            reads[i].deep_view().contains_key(name) implies exists|j: int|
            reads_for(imports, reads, i, name, reads[i].deep_view()[name], j) by {
            let j = choose|j: int|
                reads_for(imports, before, i, name, reads[i].deep_view()[name], j);
            assert(reads_for(imports, reads, i, name, reads[i].deep_view()[name], j));
        }
    }
}

/// A source that comes after those it imports a module from, in an
/// order whose sources before it `done` marks, imports only from
/// marked sources.
proof fn lemma_declarers_marked(
    imports: Seq<Vec<Import>>,
    order: Seq<usize>,
    done: Seq<bool>,
    p: int,
)
    requires
        0 <= p < order.len(),
        order[p] < imports.len(),
        done.len() == imports.len(),
        forall|q: int| 0 <= q < p ==> #[trigger] order[q] < imports.len(),
        marks(order, done, p),
        follows(imports, order, p + 1),
    ensures
        declarers_done(imports, done, order[p] as int),
{
    assert forall|k: int| 0 <= k < imports[order[p] as int]@.len() implies (
    #[trigger] imports[order[p] as int]@[k].declared matches Declared::Here(declarer) ==> declarer
        < done.len() && done[declarer as int]) by {
        if let Declared::Here(declarer) = imports[order[p] as int]@[k].declared {
            let q = choose|q: int| 0 <= q < p && order[q] == declarer;
            assert(done[declarer as int]);
        }
    }
}

/// Whether every flag is set.
fn all_set(flags: &[bool]) -> (all: bool)
    ensures
        all <==> forall|i: int| 0 <= i < flags@.len() ==> #[trigger] flags@[i],
{
    let mut i = 0;
    while i < flags.len()
        invariant
            i <= flags@.len(),
            forall|j: int| 0 <= j < i ==> #[trigger] flags@[j],
        decreases flags@.len() - i,
    {
        if !flags[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// For each source, the compiled interface of every module its compile
/// reads, by module name: those it imports and those they import.
/// `None` unless `order` lists every source once, each after the
/// sources it imports a module from.
///
/// Given `tables_sound`, Verus proves that each answer holds every
/// module its source imports with all that is read with it
/// (`reads_imports`), and nothing else (`reads_only_imports`); so
/// where a name has one interface, as the modules of one program do,
/// each module is read as that interface (`lemma_reads_named`).
pub fn reads(imports: &[Vec<Import>], order: &[usize]) -> (result: Option<
    Vec<BTreeMap<String, String>>,
>)
    ensures
        result is Some <==> ordered(imports@, order@),
        result matches Some(reads) ==> reads@.len() == imports@.len(),
        result matches Some(reads) ==> (tables_sound(imports@) ==> maps_sound(reads@)),
        result matches Some(reads) ==> (tables_sound(imports@) ==> forall|source: int|
            0 <= source < imports@.len() ==> #[trigger] reads_imports(imports@, reads@, source)),
        result matches Some(reads) ==> (tables_sound(imports@) ==> forall|source: int|
            0 <= source < imports@.len() ==> #[trigger] reads_only_imports(
                imports@,
                reads@,
                source,
            )),
{
    let mut reads: Vec<BTreeMap<String, String>> = Vec::new();
    let mut done: Vec<bool> = Vec::new();
    while reads.len() < imports.len()
        invariant
            reads@.len() == done@.len(),
            reads@.len() <= imports@.len(),
            forall|i: int| 0 <= i < done@.len() ==> !#[trigger] done@[i],
            maps_sound(reads@),
        decreases imports@.len() - reads@.len(),
    {
        reads.push(BTreeMap::new());
        done.push(false);
    }
    let mut p = 0;
    while p < order.len()
        invariant
            p <= order@.len(),
            reads@.len() == imports@.len(),
            done@.len() == imports@.len(),
            forall|q: int| 0 <= q < p ==> #[trigger] order@[q] < imports@.len(),
            forall|q: int, r: int| 0 <= q < r < p ==> order@[q] != order@[r],
            marks(order@, done@, p as int),
            follows(imports@, order@, p as int),
            forall|i: int|
                0 <= i < done@.len() && done@[i] ==> #[trigger] declarers_done(imports@, done@, i),
            tables_sound(imports@) ==> maps_sound(reads@),
            tables_sound(imports@) ==> forall|i: int|
                0 <= i < done@.len() && done@[i] ==> #[trigger] reads_imports(imports@, reads@, i),
            tables_sound(imports@) ==> forall|i: int|
                0 <= i < done@.len() && done@[i] ==> #[trigger] reads_only_imports(
                    imports@,
                    reads@,
                    i,
                ),
        decreases order@.len() - p,
    {
        let index = order[p];
        if index >= imports.len() || done[index] {
            return None;
        }
        let ghost before = reads@;
        let ghost was_done = done@;
        if let Some(all) = read_by(imports, reads.as_slice(), done.as_slice(), index) {
            reads.set(index, all);
            done.set(index, true);
        } else {
            proof {
                if ordered(imports@, order@) {
                    lemma_declarers_marked(imports@, order@, done@, p as int);
                }
            };
            return None;
        }
        proof {
            lemma_declarers_marked(imports@, order@, was_done, p as int);
            assert(order@[p as int] == index);
            assert forall|i: int|
                0 <= i < done@.len() && done@[i] implies #[trigger] declarers_done(
                imports@,
                done@,
                i,
            ) by {
                assert(declarers_done(imports@, was_done, i));
            }
            if tables_sound(imports@) {
                lemma_marked(imports@, before, reads@, was_done, index as int);
            }
        }
        p += 1;
    }
    if !all_set(done.as_slice()) {
        proof {
            if ordered(imports@, order@) {
                let i = choose|i: int| 0 <= i < done@.len() && !#[trigger] done@[i];
                assert(order@.contains(i as usize));
                let q = choose|q: int| 0 <= q < order@.len() && order@[q] == i;
            }
        };
        return None;
    }
    proof {
        assert forall|source: usize| source < imports@.len() implies #[trigger] order@.contains(
            source,
        ) by {
            assert(done@[source as int]);
        }
        if tables_sound(imports@) {
            assert forall|source: int| 0 <= source < imports@.len() implies reads_imports(
                imports@,
                reads@,
                source,
            ) && reads_only_imports(imports@, reads@, source) by {
                assert(done@[source]);
            }
        }
    }
    Some(reads)
}

} // verus!
