//! Which catalog entries a collection removes, as verified code
//! (`cargo verify`). An entry `e[i]` pairs a comparison key with the
//! active-day index of last use. `now` is the current active-day index.
//! `same_file` groups keys with one lowercase form. The caller must
//! supply such keys for any spellings that can name the same output.

// Verus does not take a `let` inside a condition chain.
#![allow(clippy::collapsible_if)]

use std::cmp::Ordering;

use vstd::hash_map::StringHashMap;
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::slice::{cmp_fn_total_on, compare_le};

use crate::trusted::fold;
#[cfg(verus_only)]
use crate::trusted::lowercase;

verus! {

broadcast use vstd::seq_lib::lemma_seq_contains_after_push;

/// Products used this many active days ago or more recently are never
/// collected.
pub const PROTECTED_AGE: u64 = 1;

/// Active days since the use `index` (a clock that moved back counts 0).
pub open spec fn age(now: u64, index: u64) -> u64 {
    if now >= index {
        (now - index) as u64
    } else {
        0
    }
}

/// Active days since entry `j` was used.
pub open spec fn ago(e: Seq<(&str, u64)>, now: u64, j: int) -> u64 {
    age(now, e[j].1)
}

pub open spec fn same_file(e: Seq<(&str, u64)>, i: int, j: int) -> bool {
    lowercase(e[i].0@) == lowercase(e[j].0@)
}

/// `a` is the smallest age over the spellings of `i`'s file.
pub open spec fn is_file_age(e: Seq<(&str, u64)>, now: u64, i: int, a: u64) -> bool {
    &&& forall|j: int| 0 <= j < e.len() && same_file(e, i, j) ==> a <= #[trigger] ago(e, now, j)
    &&& exists|j: int| 0 <= j < e.len() && same_file(e, i, j) && #[trigger] ago(e, now, j) == a
}

/// How long ago `i`'s file was last used, under any of its spellings.
pub open spec fn file_age(e: Seq<(&str, u64)>, now: u64, i: int) -> u64 {
    choose|a: u64| is_file_age(e, now, i, a)
}

/// `i` could be counted against the size budget: it is within `max_age`
/// and has a size.
pub open spec fn candidate(
    e: Seq<(&str, u64)>,
    now: u64,
    max_age: u64,
    sizes: Seq<Option<u64>>,
    i: int,
) -> bool {
    file_age(e, now, i) <= max_age && sizes[i] is Some
}

/// `i` is the first candidate of its file, so its size is counted once.
pub open spec fn counted(
    e: Seq<(&str, u64)>,
    now: u64,
    max_age: u64,
    sizes: Seq<Option<u64>>,
    i: int,
) -> bool {
    &&& candidate(e, now, max_age, sizes, i)
    &&& forall|j: int|
        0 <= j < i && same_file(e, i, j) ==> !#[trigger] candidate(e, now, max_age, sizes, j)
}

/// `a` is removed before `b`: the file unused longer first, and of two as
/// old the earlier position.
pub open spec fn sooner(e: Seq<(&str, u64)>, now: u64, a: usize, b: usize) -> bool {
    file_age(e, now, a as int) > file_age(e, now, b as int) || (file_age(e, now, a as int)
        == file_age(e, now, b as int) && a < b)
}

pub open spec fn weight(sizes: Seq<Option<u64>>, i: int) -> int {
    match sizes[i] {
        Some(bytes) => bytes as int,
        None => 0,
    }
}

/// The counted sizes among the first `n` positions, less those of the
/// `evicted` positions.
pub open spec fn retained_sum(
    e: Seq<(&str, u64)>,
    now: u64,
    max_age: u64,
    sizes: Seq<Option<u64>>,
    evicted: Seq<usize>,
    n: int,
) -> int
    decreases n,
{
    if n <= 0 {
        0
    } else {
        retained_sum(e, now, max_age, sizes, evicted, n - 1) + if counted(
            e,
            now,
            max_age,
            sizes,
            n - 1,
        ) && !evicted.contains((n - 1) as usize) {
            weight(sizes, n - 1)
        } else {
            0
        }
    }
}

proof fn lemma_file_age(e: Seq<(&str, u64)>, now: u64, i: int, a: u64)
    requires
        is_file_age(e, now, i, a),
    ensures
        file_age(e, now, i) == a,
{
    let b = file_age(e, now, i);
    assert(is_file_age(e, now, i, b));
    let ja = choose|j: int| 0 <= j < e.len() && same_file(e, i, j) && ago(e, now, j) == a;
    let jb = choose|j: int| 0 <= j < e.len() && same_file(e, i, j) && ago(e, now, j) == b;
}

/// Evicting a position that is not yet evicted moves its weight, if it is
/// counted, out of the sum.
proof fn lemma_retained_remove(
    e: Seq<(&str, u64)>,
    now: u64,
    max_age: u64,
    sizes: Seq<Option<u64>>,
    evicted: Seq<usize>,
    o: usize,
    n: int,
)
    requires
        n <= usize::MAX,
        !evicted.contains(o),
    ensures
        retained_sum(e, now, max_age, sizes, evicted, n) == retained_sum(
            e,
            now,
            max_age,
            sizes,
            evicted.push(o),
            n,
        ) + if o < n && counted(e, now, max_age, sizes, o as int) {
            weight(sizes, o as int)
        } else {
            0
        },
    decreases n,
{
    if n > 0 {
        lemma_retained_remove(e, now, max_age, sizes, evicted, o, n - 1);
        reveal_with_fuel(retained_sum, 2);
    }
}

/// A sum is nonnegative and, over at most `u64::MAX` positions, fits `u128`.
proof fn lemma_retained_bound(
    e: Seq<(&str, u64)>,
    now: u64,
    max_age: u64,
    sizes: Seq<Option<u64>>,
    evicted: Seq<usize>,
    n: int,
)
    ensures
        0 <= retained_sum(e, now, max_age, sizes, evicted, n),
        0 <= n ==> retained_sum(e, now, max_age, sizes, evicted, n) <= n * 0xFFFF_FFFF_FFFF_FFFFint,
        0 <= n <= 0xFFFF_FFFF_FFFF_FFFF ==> retained_sum(e, now, max_age, sizes, evicted, n)
            <= u128::MAX,
    decreases n,
{
    if n > 0 {
        lemma_retained_bound(e, now, max_age, sizes, evicted, n - 1);
        if n <= 0xFFFF_FFFF_FFFF_FFFF {
            assert(n * 0xFFFF_FFFF_FFFF_FFFFint <= 0xFFFF_FFFF_FFFF_FFFFint
                * 0xFFFF_FFFF_FFFF_FFFFint) by (nonlinear_arith)
                requires
                    0 <= n <= 0xFFFF_FFFF_FFFF_FFFF,
            ;
        }
    }
}

proof fn lemma_push_no_duplicates(s: Seq<usize>, o: usize)
    requires
        s.no_duplicates(),
        !s.contains(o),
    ensures
        s.push(o).no_duplicates(),
{
    vstd::seq_lib::lemma_no_dup_in_concat(s, seq![o]);
    assert(s.push(o) =~= s + seq![o]);
}

/// What `newest` (the smallest age seen of each folded spelling) holds
/// after the first `k` entries.
spec fn newest_after(e: Seq<(&str, u64)>, now: u64, map: Map<Seq<char>, u64>, k: int) -> bool {
    &&& forall|j: int| 0 <= j < k ==> map.contains_key(#[trigger] lowercase(e[j].0@))
    &&& forall|j: int| 0 <= j < k ==> map[#[trigger] lowercase(e[j].0@)] <= ago(e, now, j)
    &&& forall|key: Seq<char>|
        #[trigger] map.contains_key(key) ==> exists|j: int|
            0 <= j < k && lowercase(e[j].0@) == key && map[key] == ago(e, now, j)
}

/// The age of every entry's file.
pub fn file_ages(e: &[(&str, u64)], now: u64) -> (ages: Vec<u64>)
    ensures
        ages.len() == e.len(),
        forall|i: int| 0 <= i < e.len() ==> #[trigger] ages[i] == file_age(e@, now, i),
        forall|i: int| 0 <= i < e.len() ==> is_file_age(e@, now, i, #[trigger] ages[i]),
{
    let n = e.len();
    let mut newest = StringHashMap::<u64>::new();
    let mut k = 0;
    while k < n
        invariant
            k <= n,
            n == e.len(),
            newest.well_formed(),
            newest_after(e@, now, newest@, k as int),
        decreases n - k,
    {
        let key = fold(e[k].0);
        let days = now.saturating_sub(e[k].1);
        let best = match newest.get(key.as_str()) {
            Some(known) => if *known < days {
                *known
            } else {
                days
            },
            None => days,
        };
        let ghost before = newest@;
        newest.insert(key, best);
        proof {
            let last = lowercase(e@[k as int].0@);
            assert(days == ago(e@, now, k as int));
            assert forall|key: Seq<char>| #[trigger] newest@.contains_key(key) implies exists|j: int|
                0 <= j < k + 1 && lowercase(e@[j].0@) == key && newest@[key] == ago(e@, now, j) by {
                if key != last {
                    assert(before.contains_key(key));
                }
                if before.contains_key(key) {
                    let j = choose|j: int|
                        0 <= j < k && lowercase(e@[j].0@) == key && before[key] == ago(e@, now, j);
                }
            }
        }
        k += 1;
    }
    let mut ages = Vec::new();
    let mut i = 0;
    while i < n
        invariant
            i <= n,
            n == e.len(),
            newest.well_formed(),
            newest_after(e@, now, newest@, n as int),
            ages.len() == i,
            forall|j: int| 0 <= j < i ==> #[trigger] is_file_age(e@, now, j, ages[j]),
        decreases n - i,
    {
        let key = fold(e[i].0);
        proof {
            let j = choose|j: int|
                0 <= j < n && lowercase(e@[j].0@) == lowercase(e@[i as int].0@)
                    && newest@[lowercase(e@[i as int].0@)] == ago(e@, now, j);
        }
        // Always found: the first pass inserted every folded name.
        if let Some(found) = newest.get(key.as_str()) {
            ages.push(*found);
        }
        i += 1;
    }
    proof {
        assert forall|i: int| 0 <= i < n implies #[trigger] ages[i] == file_age(e@, now, i) by {
            lemma_file_age(e@, now, i, ages[i]);
        }
    }
    ages
}

/// `a` before `b` in the removal order: the oldest first, then by
/// position.
spec fn before(ages: Seq<u64>, a: usize, b: usize) -> Ordering {
    if ages[a as int] > ages[b as int] {
        Ordering::Less
    } else if ages[a as int] < ages[b as int] {
        Ordering::Greater
    } else if a < b {
        Ordering::Less
    } else if a > b {
        Ordering::Greater
    } else {
        Ordering::Equal
    }
}

spec fn flip(order: Ordering) -> Ordering {
    match order {
        Ordering::Less => Ordering::Greater,
        Ordering::Equal => Ordering::Equal,
        Ordering::Greater => Ordering::Less,
    }
}

/// `picked`, oldest first.
fn by_age(ages: &[u64], picked: Vec<usize>) -> (sorted: Vec<usize>)
    requires
        forall|k: int| 0 <= k < picked.len() ==> picked[k] < ages.len(),
        picked@.no_duplicates(),
    ensures
        sorted.len() == picked.len(),
        sorted@.no_duplicates(),
        forall|x: usize| sorted@.contains(x) <==> picked@.contains(x),
        forall|p: int, q: int|
            0 <= p < q < sorted.len() ==> #[trigger] before(ages@, sorted[p], sorted[q])
                == Ordering::Less,
{
    let mut sorted = picked;
    let ghost unsorted = sorted@;
    let compare = |a: &usize, b: &usize| -> (order: Ordering)
        requires
            *a < ages.len(),
            *b < ages.len(),
        ensures
            order == before(ages@, *a, *b),
        {
            if ages[*a] > ages[*b] {
                Ordering::Less
            } else if ages[*a] < ages[*b] {
                Ordering::Greater
            } else if *a < *b {
                Ordering::Less
            } else if *a > *b {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        };
    assert(cmp_fn_total_on(compare, sorted@)) by {
        assert forall|a: usize, b: usize| before(ages@, b, a) == flip(#[trigger] before(ages@, a, b)) by {}
        assert forall|a: usize, b: usize, c: usize|
            #[trigger] before(ages@, a, b) != Ordering::Greater && #[trigger] before(ages@, b, c)
                != Ordering::Greater implies before(ages@, a, c) != Ordering::Greater && (before(ages@, a, b)
            == Ordering::Less || before(ages@, b, c) == Ordering::Less ==> before(ages@, a, c)
            == Ordering::Less) by {}
    }
    sorted.sort_by(compare);
    proof {
        unsorted.to_multiset_ensures();
        sorted@.to_multiset_ensures();
        unsorted.lemma_multiset_has_no_duplicates();
        sorted@.lemma_multiset_has_no_duplicates_conv();
        assert forall|x: usize| sorted@.contains(x) <==> unsorted.contains(x) by {
            assert(sorted@.contains(x) ==> sorted@.to_multiset().count(x) > 0);
            assert(unsorted.contains(x) ==> unsorted.to_multiset().count(x) > 0);
        }
        assert forall|p: int, q: int| 0 <= p < q < sorted.len() implies before(
            ages@,
            sorted[p],
            sorted[q],
        ) == Ordering::Less by {
            assert(compare_le(compare, sorted@[p], sorted@[q]));
            assert(call_ensures(compare, (&sorted@[p], &sorted@[q]), before(ages@, sorted@[p], sorted@[q])));
        }
    }
    sorted
}

/// Every stamp is within the age limit, even before grouping aliases.
/// A stamp ahead of the clock is still fresh.
pub open spec fn all_recent(e: Seq<(&str, u64)>, now: u64, max_age: u64) -> bool {
    forall|i: int| 0 <= i < e.len() ==> now <= (#[trigger] e[i]).1 as int + max_age
}

/// A size limit always needs file sizes. Without one, only an old
/// stamp can make file identity matter to collection.
pub fn needs_metadata(
    e: &[(&str, u64)], now: u64, max_age: u64, budget: Option<u64>,
) -> (needed: bool)
    ensures
        needed == (budget is Some || !all_recent(e@, now, max_age)),
{
    if budget.is_some() {
        return true;
    }
    for entry in seen: e
        invariant
            forall|i: int| 0 <= i < seen.index() ==> now <= (#[trigger] e@[i]).1 as int + max_age,
    {
        if now.saturating_sub(entry.1) > max_age {
            return true;
        }
    }
    false
}

/// The age of every entry's file, and the positions unused for more than
/// `max_age` days, in removal order.  Nothing selected shares a file with
/// a use within `max_age`.
pub fn unused(e: &[(&str, u64)], now: u64, max_age: u64) -> (res: (Vec<u64>, Vec<usize>))
    ensures
        all_recent(e@, now, max_age) ==> res.1.len() == 0,
        res.0.len() == e.len(),
        forall|i: int| 0 <= i < e.len() ==> #[trigger] res.0[i] == file_age(e@, now, i),
        forall|k: int| 0 <= k < res.1.len() ==> #[trigger] res.1[k] < e.len(),
        res.1@.no_duplicates(),
        forall|i: int|
            0 <= i < e.len() ==> (res.1@.contains(i as usize) <==> file_age(e@, now, i)
                > max_age),
        forall|p: int, q: int| 0 <= p < q < res.1.len() ==> sooner(e@, now, res.1[p], res.1[q]),
        forall|k: int, j: int|
            0 <= k < res.1.len() && 0 <= j < e.len() && #[trigger] same_file(
                e@,
                res.1[k] as int,
                j,
            ) ==> ago(e@, now, j) > max_age,
{
    let n = e.len();
    let ages = file_ages(e, now);
    let mut picked: Vec<usize> = Vec::new();
    let mut i = 0;
    while i < n
        invariant
            i <= n,
            n == e.len(),
            ages.len() == n,
            picked@.no_duplicates(),
            forall|x: usize| picked@.contains(x) <==> (x < i && ages[x as int] > max_age),
        decreases n - i,
    {
        if ages[i] > max_age {
            proof {
                lemma_push_no_duplicates(picked@, i);
            }
            picked.push(i);
        }
        i += 1;
    }
    proof {
        assert forall|k: int| 0 <= k < picked.len() implies picked[k] < ages.len() by {
            assert(picked@.contains(picked[k]));
        }
    }
    let sorted = by_age(&ages, picked);
    proof {
        assert forall|k: int| 0 <= k < sorted.len() implies #[trigger] sorted[k] < n by {
            assert(sorted@.contains(sorted[k]));
        }
        assert forall|k: int, j: int|
            0 <= k < sorted.len() && 0 <= j < n && #[trigger] same_file(
                e@,
                sorted[k] as int,
                j,
            ) implies ago(e@, now, j) > max_age by {
            assert(sorted@.contains(sorted[k]));
        }
        assert forall|p: int, q: int| 0 <= p < q < sorted.len() implies sooner(
            e@,
            now,
            sorted[p],
            sorted[q],
        ) by {
            assert(before(ages@, sorted[p], sorted[q]) == Ordering::Less);
        }
        if all_recent(e@, now, max_age) && sorted.len() > 0 {
            let j = sorted[0] as int;
            assert(same_file(e@, j, j));
            assert(ago(e@, now, j) > max_age);
        }
    }
    (ages, sorted)
}

/// The positions a size budget evicts and the bytes still counted
/// afterwards: the counted entries in removal order, up to the first at
/// which the counted bytes fit `budget` or which was used within
/// `PROTECTED_AGE`.
pub fn size_budget(e: &[(&str, u64)], now: u64, max_age: u64, budget: u64, sizes: &[Option<u64>]) -> (res: (
    Vec<usize>,
    u128,
))
    requires
        sizes.len() == e.len(),
    ensures
        forall|k: int|
            0 <= k < res.0.len() ==> #[trigger] res.0[k] < e.len() && counted(
                e@,
                now,
                max_age,
                sizes@,
                res.0[k] as int,
            ),
        res.0@.no_duplicates(),
        forall|p: int, q: int| 0 <= p < q < res.0.len() ==> sooner(e@, now, res.0[p], res.0[q]),
        forall|k: int, j: int|
            0 <= k < res.0.len() && 0 <= j < e.len() && #[trigger] same_file(
                e@,
                res.0[k] as int,
                j,
            ) ==> ago(e@, now, j) > PROTECTED_AGE,
        res.1 as int == retained_sum(e@, now, max_age, sizes@, res.0@, e.len() as int),
        res.1 <= budget || forall|i: int|
            0 <= i < e.len() && counted(e@, now, max_age, sizes@, i)
                && !res.0@.contains(i as usize) ==> file_age(e@, now, i) <= PROTECTED_AGE,
        res.0.len() > 0 ==> res.1 + weight(sizes@, res.0@.last() as int) > budget,
        forall|i: int, k: int|
            0 <= i < e.len() && counted(e@, now, max_age, sizes@, i)
                && !res.0@.contains(i as usize) && 0 <= k < res.0.len() ==> sooner(
                e@,
                now,
                res.0[k],
                i as usize,
            ),
{
    let n = e.len();
    let ages = file_ages(e, now);
    // The first candidate of each file is counted.
    let mut seen = StringHashMap::<bool>::new();
    let mut order: Vec<usize> = Vec::new();
    let mut total: u128 = 0;
    let mut i = 0;
    while i < n
        invariant
            i <= n,
            n == e.len(),
            n == sizes.len(),
            ages.len() == n,
            forall|j: int| 0 <= j < n ==> #[trigger] ages[j] == file_age(e@, now, j),
            seen.well_formed(),
            forall|key: Seq<char>|
                #[trigger] seen@.contains_key(key) <==> exists|j: int|
                    0 <= j < i && lowercase(e@[j].0@) == key && candidate(
                        e@,
                        now,
                        max_age,
                        sizes@,
                        j,
                    ),
            order@.no_duplicates(),
            forall|x: usize|
                order@.contains(x) <==> (x < i && counted(e@, now, max_age, sizes@, x as int)),
            total as int == retained_sum(e@, now, max_age, sizes@, Seq::<usize>::empty(), i as int),
        decreases n - i,
    {
        let key = fold(e[i].0);
        proof {
            assert(usize::MAX <= u64::MAX);
            lemma_retained_bound(e@, now, max_age, sizes@, Seq::<usize>::empty(), i as int + 1);
            reveal_with_fuel(retained_sum, 2);
        }
        if ages[i] <= max_age && !seen.contains_key(key.as_str()) {
            if let Some(bytes) = sizes[i] {
                proof {
                    assert(counted(e@, now, max_age, sizes@, i as int));
                    lemma_push_no_duplicates(order@, i);
                }
                seen.insert(key, true);
                order.push(i);
                total += u128::from(bytes);
            }
        }
        proof {
            assert forall|key: Seq<char>|
                #[trigger] seen@.contains_key(key) <==> exists|j: int|
                    0 <= j < i + 1 && lowercase(e@[j].0@) == key && candidate(
                        e@,
                        now,
                        max_age,
                        sizes@,
                        j,
                    ) by {
                if candidate(e@, now, max_age, sizes@, i as int) {
                    assert(lowercase(e@[i as int].0@) == lowercase(e@[i as int].0@));
                }
            }
        }
        i += 1;
    }
    let ghost order_view = order@;
    proof {
        assert forall|k: int| 0 <= k < order.len() implies order[k] < ages.len() by {
            assert(order@.contains(order[k]));
        }
    }
    let sorted = by_age(&ages, order);
    proof {
        assert forall|k: int| 0 <= k < sorted.len() implies #[trigger] sorted[k] < n by {
            assert(sorted@.contains(sorted[k]));
        }
    }
    let mut evict: Vec<usize> = Vec::new();
    let mut at = 0;
    while at < sorted.len() && total > u128::from(budget) && ages[sorted[at]] > PROTECTED_AGE
        invariant
            n == e.len(),
            n == sizes.len(),
            ages.len() == n,
            forall|j: int| 0 <= j < n ==> #[trigger] ages[j] == file_age(e@, now, j),
            forall|x: usize|
                order_view.contains(x) <==> (x < n && counted(e@, now, max_age, sizes@, x as int)),
            forall|x: usize| sorted@.contains(x) <==> order_view.contains(x),
            sorted@.no_duplicates(),
            forall|k: int| 0 <= k < sorted.len() ==> sorted[k] < n,
            at <= sorted.len(),
            evict.len() == at,
            forall|k: int| 0 <= k < at ==> evict[k] == sorted[k],
            evict@.no_duplicates(),
            total as int == retained_sum(e@, now, max_age, sizes@, evict@, n as int),
            forall|k: int| 0 <= k < at ==> ages[sorted[k] as int] > PROTECTED_AGE,
            at > 0 ==> total + weight(sizes@, sorted[at - 1] as int) > budget,
        decreases sorted.len() - at,
    {
        let o = sorted[at];
        proof {
            assert(sorted@.contains(o));
            assert(order_view.contains(o));
            assert(counted(e@, now, max_age, sizes@, o as int));
            assert(!evict@.contains(o)) by {
                if evict@.contains(o) {
                    let k = choose|k: int| 0 <= k < evict.len() && evict[k] == o;
                }
            }
            assert(usize::MAX <= u64::MAX);
            lemma_retained_remove(e@, now, max_age, sizes@, evict@, o, n as int);
            lemma_retained_bound(e@, now, max_age, sizes@, evict@.push(o), n as int);
            lemma_push_no_duplicates(evict@, o);
        }
        if let Some(bytes) = sizes[o] {
            total -= u128::from(bytes);
        }
        evict.push(o);
        at += 1;
    }
    proof {
        assert forall|k: int| 0 <= k < evict.len() implies #[trigger] evict[k] < n
            && counted(e@, now, max_age, sizes@, evict[k] as int) by {
            assert(sorted@.contains(sorted[k]));
        }
        // Every counted entry still kept sits in `sorted` at or after `at`.
        assert forall|i: int|
            0 <= i < n && counted(e@, now, max_age, sizes@, i) && !evict@.contains(
                i as usize,
            ) implies exists|p: int| at <= p < sorted.len() && sorted[p] == i by {
            assert(sorted@.contains(i as usize));
            let p = choose|p: int| 0 <= p < sorted.len() && sorted[p] == i as usize;
        }
        assert forall|i: int, k: int|
            0 <= i < n && counted(e@, now, max_age, sizes@, i) && !evict@.contains(i as usize) && 0
                <= k < evict.len() implies sooner(e@, now, evict[k], i as usize) by {
            let p = choose|p: int| at <= p < sorted.len() && sorted[p] == i;
            assert(before(ages@, sorted[k], sorted[p]) == Ordering::Less);
        }
        assert forall|p: int, q: int| 0 <= p < q < evict.len() implies sooner(
            e@,
            now,
            evict[p],
            evict[q],
        ) by {
            assert(before(ages@, sorted[p], sorted[q]) == Ordering::Less);
        }
        if total > budget as u128 {
            assert forall|i: int|
                0 <= i < n && counted(e@, now, max_age, sizes@, i) && !evict@.contains(
                    i as usize,
                ) implies file_age(e@, now, i) <= PROTECTED_AGE by {
                let p = choose|p: int| at <= p < sorted.len() && sorted[p] == i;
                assert(p > at ==> before(ages@, sorted[at as int], sorted[p]) == Ordering::Less);
            }
        }
    }
    (evict, total)
}

} // verus!
