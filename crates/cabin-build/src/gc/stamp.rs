//! The stamps a recorded use writes to the catalog, as verified code
//! (`cargo verify`).

use std::collections::BTreeMap;

#[cfg(verus_only)]
use vstd::laws_cmp::{obeys_cmp, obeys_cmp_deep_eq};
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::btree::btree_map_inv;

#[cfg(verus_only)]
use super::select::{PROTECTED_AGE, age};

verus! {

/// What the proof takes from the standard library and does not prove:
/// `String` keys compare as a total order in which two are equal
/// exactly when they are the same text, and `entries` is a map that
/// library keeps well formed.
pub open spec fn sound(entries: &BTreeMap<String, u64>) -> bool {
    obeys_cmp::<String>() && obeys_cmp_deep_eq::<String>() && btree_map_inv(entries)
}

/// `path` is one of the first `count` of `products`, which are at
/// least that many.
pub open spec fn listed(products: Seq<String>, count: int, path: Seq<char>) -> bool {
    exists|i: int| 0 <= i < count && #[trigger] products[i]@ == path
}

/// The stamp of `path` once used on the active day `index`: the later
/// of that day and the stamp it had.
pub open spec fn used(before: Map<Seq<char>, u64>, index: u64, path: Seq<char>) -> u64 {
    if before.contains_key(path) && before[path] >= index {
        before[path]
    } else {
        index
    }
}

/// `after` is `before` with the first `count` of `products` used on
/// the active day `index`, and nothing else changed or added.
pub open spec fn stamped(
    before: Map<Seq<char>, u64>,
    after: Map<Seq<char>, u64>,
    products: Seq<String>,
    count: int,
    index: u64,
) -> bool {
    &&& forall|path: Seq<char>| #[trigger]
        after.contains_key(path) <==> before.contains_key(path) || listed(products, count, path)
    &&& forall|path: Seq<char>| #[trigger]
        after.contains_key(path) ==> after[path] == if listed(products, count, path) {
            used(before, index, path)
        } else {
            before[path]
        }
}

/// Stamp each of `products` with the active day `index`, unless it
/// already holds that stamp or a later one.  Returns whether `entries`
/// changed.
///
/// Given `sound`, Verus proves both sentences, the first as `stamped`,
/// and that a collection on that active day or the next finds each
/// product within the protected age (`lemma_stamped_is_protected`).
pub fn stamp(entries: &mut BTreeMap<String, u64>, products: &[String], index: u64) -> (changed: bool)
    ensures
        sound(old(entries)) ==> {
            let before = old(entries).deep_view();
            let after = final(entries).deep_view();
            &&& sound(final(entries))
            &&& stamped(before, after, products@, products@.len() as int, index)
            &&& changed <==> after != before
        },
{
    let mut changed = false;
    let mut i = 0;
    while i < products.len()
        invariant
            i <= products@.len(),
            sound(old(entries)) ==> {
                let before = old(entries).deep_view();
                &&& sound(entries)
                &&& stamped(before, entries.deep_view(), products@, i as int, index)
                &&& changed <==> exists|j: int|
                    0 <= j < i && !(before.contains_key(#[trigger] products@[j]@)
                        && before[products@[j]@] >= index)
            },
        decreases products@.len() - i,
    {
        let product = &products[i];
        let current = match entries.get(product) {
            Some(stamp) => *stamp >= index,
            None => false,
        };
        if !current {
            entries.insert(product.clone(), index);
            changed = true;
        }
        proof {
            if sound(old(entries)) {
                assert forall|path: Seq<char>|
                    listed(products@, i + 1, path) <==> listed(products@, i as int, path) || path
                        == product@ by {
                    if listed(products@, i + 1, path) {
                        let j = choose|j: int| 0 <= j < i + 1 && #[trigger] products@[j]@ == path;
                        if j < i {
                            assert(listed(products@, i as int, path));
                        }
                    }
                    if listed(products@, i as int, path) {
                        let j = choose|j: int| 0 <= j < i && #[trigger] products@[j]@ == path;
                        assert(products@[j]@ == path);
                    }
                    if path == product@ {
                        assert(products@[i as int]@ == path);
                    }
                }
                assert(stamped(
                    old(entries).deep_view(),
                    entries.deep_view(),
                    products@,
                    i + 1,
                    index,
                ));
            }
        }
        i += 1;
    }
    proof {
        if sound(old(entries)) {
            let before = old(entries).deep_view();
            let after = entries.deep_view();
            if changed {
                let j = choose|j: int|
                    0 <= j < i && !(before.contains_key(#[trigger] products@[j]@)
                        && before[products@[j]@] >= index);
                assert(listed(products@, i as int, products@[j]@));
                assert(after.contains_key(products@[j]@));
            } else {
                assert forall|path: Seq<char>| #[trigger]
                    after.contains_key(path) implies before.contains_key(path) && after[path]
                    == before[path] by {
                    if listed(products@, i as int, path) {
                        let j = choose|j: int| 0 <= j < i && #[trigger] products@[j]@ == path;
                        assert(before.contains_key(products@[j]@));
                    }
                }
                assert(after =~= before);
            }
        }
    }
    changed
}

/// A collection on the active day `now`, the day `index` of a use or
/// the one after it, finds each product of that use within
/// `PROTECTED_AGE`.
pub proof fn lemma_stamped_is_protected(
    before: Map<Seq<char>, u64>,
    after: Map<Seq<char>, u64>,
    products: Seq<String>,
    index: u64,
    now: u64,
    product: int,
)
    requires
        stamped(before, after, products, products.len() as int, index),
        0 <= product < products.len(),
        now <= index + PROTECTED_AGE,
    ensures
        after.contains_key(products[product]@),
        age(now, after[products[product]@]) <= PROTECTED_AGE,
{
    assert(listed(products, products.len() as int, products[product]@));
}

} // verus!
