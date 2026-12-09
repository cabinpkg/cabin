//! Whether two of a build's products cannot both exist: they are one
//! path, or one needs a directory where the other is a file.
//!
//! Verus proves [`output_conflict`] finds such a pair exactly when one
//! exists, and that the Ninja edges of a build it finds none in write
//! files no two of which are such a pair (`VERIFICATION.md`).

use std::cmp::Ordering;

use camino::Utf8PathBuf;
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::slice::{cmp_fn_total_on, compare_le};
use vstd::string::StrSliceExecFns;
#[cfg(verus_only)]
use vstd::utf8::encode_utf8;

use crate::action::BuildAction;
#[cfg(verus_only)]
use crate::action::CompileAction;
#[cfg(verus_only)]
use crate::dialect::Dialect;
#[cfg(verus_only)]
use crate::lower::{LoweredAction, lemma_edge_writes_products, lowers};
#[cfg(verus_only)]
use crate::products::{optional, paths, products};
use crate::trusted::{cmp_bytes, is_separator_byte, lowercase_bytes, path_str};
#[cfg(verus_only)]
use crate::trusted::{is_separator, lex_cmp, lowercase, path_text};

verus! {

/// The bytes of the text a path is written with, the text in lowercase
/// when `fold_case`.
pub open spec fn spelling(path: Utf8PathBuf, fold_case: bool) -> Seq<u8> {
    encode_utf8(
        if fold_case {
            lowercase(path_text(path))
        } else {
            path_text(path)
        },
    )
}

/// The bytes two paths are compared by: the path's spelling, lowercase
/// when `fold_case`, with every separator a NUL.  A NUL sorts below
/// every other byte, so what lies beneath a path sorts right after it.
pub open spec fn key(path: Utf8PathBuf, fold_case: bool) -> Seq<u8> {
    spelling(path, fold_case).map_values(
        |byte: u8|
            if is_separator(byte) {
                0u8
            } else {
                byte
            },
    )
}

/// Whether a file at key `a` leaves no room for one at key `b`: `b` is
/// `a`, or `b` is beneath `a`, which then would have to be a directory.
pub open spec fn covers(a: Seq<u8>, b: Seq<u8>) -> bool {
    a.is_prefix_of(b) && (b.len() == a.len() || b[a.len() as int] == 0)
}

/// Whether `files[i]` and `files[j]` are two files that cannot both
/// exist.
pub open spec fn conflict(files: Seq<Utf8PathBuf>, fold_case: bool, i: int, j: int) -> bool {
    &&& 0 <= i < files.len()
    &&& 0 <= j < files.len()
    &&& i != j
    &&& covers(key(files[i], fold_case), key(files[j], fold_case))
}

/// Every product of `actions`, action by action.
pub open spec fn all_products(actions: Seq<BuildAction>) -> Seq<Utf8PathBuf>
    decreases actions.len(),
{
    if actions.len() == 0 {
        seq![]
    } else {
        all_products(actions.drop_last()) + products(actions.last())
    }
}

/// Two products that cannot both exist.
pub struct OutputConflict<'a> {
    /// The product that would be a file.
    pub first: &'a Utf8PathBuf,
    /// The product that is the same file or lies beneath it.
    pub second: &'a Utf8PathBuf,
    /// Whether [`Self::second`] lies beneath [`Self::first`], and they
    /// are not one file.
    pub nested: bool,
}

/// Whether `found` is `files[i]` and `files[j]`, two files that cannot
/// both exist.
pub open spec fn reports(
    found: OutputConflict,
    files: Seq<Utf8PathBuf>,
    fold_case: bool,
    i: int,
    j: int,
) -> bool {
    &&& conflict(files, fold_case, i, j)
    &&& *found.first == files[i]
    &&& *found.second == files[j]
    &&& found.nested == (key(files[i], fold_case) != key(files[j], fold_case))
}

/// Two of the products of `actions` that cannot both exist, as a
/// filesystem that ignores letter case when `fold_case` compares paths.
/// `None` means there are no such two.
///
/// Paths are compared as written: one path spelled two ways, through
/// `.`, `..`, a doubled separator, or a symlink, is two paths here.
/// The planner builds every product from one spelling of the build
/// directory followed by normalized components (no `.`, empty, or NUL
/// ones), so for its products the comparison is by component.
/// `fold_case` uses Unicode's default lowercase mapping, exact for
/// ASCII; a filesystem's own folding or normalization (APFS takes NFC
/// and NFD spellings for one name) can alias names this does not.
pub fn output_conflict(actions: &[BuildAction], fold_case: bool) -> (found: Option<
    OutputConflict<'_>,
>)
    ensures
        match found {
            Some(pair) => exists|i: int, j: int|
                reports(pair, all_products(actions@), fold_case, i, j),
            None => forall|i: int, j: int| !conflict(all_products(actions@), fold_case, i, j),
        },
{
    let files = all_files(actions);
    let ghost all = all_products(actions@);
    let mut keys: Vec<Vec<u8>> = Vec::new();
    let mut file = 0;
    while file < files.len()
        invariant
            file <= files.len(),
            keys@.len() == file,
            paths(files@) == all,
            forall|place: int|
                0 <= place < file ==> (#[trigger] keys@[place])@ == key(all[place], fold_case),
        decreases files.len() - file,
    {
        keys.push(path_key(files[file], fold_case));
        file += 1;
    }
    if let Some((first, second)) = covering_pair(keys.as_slice()) {
        let found = Some(
            OutputConflict {
                first: files[first],
                second: files[second],
                nested: keys[first].len() != keys[second].len(),
            },
        );
        proof {
            let (a, b) = (keys@[first as int]@, keys@[second as int]@);
            assert(a == key(all[first as int], fold_case));
            assert(b == key(all[second as int], fold_case));
            assert(a.len() == b.len() ==> a =~= b);
            assert(reports(found->0, all, fold_case, first as int, second as int));
        }
        found
    } else {
        assert forall|i: int, j: int| !conflict(all, fold_case, i, j) by {
            if conflict(all, fold_case, i, j) {
                assert(!covers(keys@[i]@, keys@[j]@));
            }
        }
        None
    }
}

/// Two places in `keys` the first of whose keys covers the second's.
fn covering_pair(keys: &[Vec<u8>]) -> (found: Option<(usize, usize)>)
    ensures
        match found {
            Some((first, second)) => {
                &&& first < keys.len()
                &&& second < keys.len()
                &&& first != second
                &&& covers(keys[first as int]@, keys[second as int]@)
            },
            None => no_pair(keys@),
        },
{
    // Sorting the keys puts a path right before whatever lies beneath
    // it, so only neighbors need comparing.
    let order = sorted_places(keys);
    let ghost sorted = in_order(order@, keys@);
    let mut next = 1;
    while next < order.len()
        invariant
            1 <= next,
            sorts(order@, keys@),
            sorted == in_order(order@, keys@),
            forall|p: int, q: int|
                0 <= p && q == p + 1 && q < next ==> !covers(
                    #[trigger] sorted[p],
                    #[trigger] sorted[q],
                ),
        decreases order.len() - next,
    {
        let first = order[next - 1];
        let second = order[next];
        assert(sorted[next - 1] == keys[first as int]@ && sorted[next as int] == keys[second as int]@);
        if covers_key(keys[first].as_slice(), keys[second].as_slice()) {
            return Some((first, second));
        }
        next += 1;
    }
    proof {
        lemma_neighbors_suffice(sorted);
        assert forall|i: int, j: int|
            0 <= i < keys.len() && 0 <= j < keys.len() && i != j implies !covers(
            #[trigger] keys[i]@,
            #[trigger] keys[j]@,
        ) by {
            assert(order@.contains(i as usize) && order@.contains(j as usize));
            let p = order@.index_of(i as usize);
            let q = order@.index_of(j as usize);
            assert(sorted[p] == keys[i]@ && sorted[q] == keys[j]@);
        }
    }
    None
}

/// Whether no key of `keys` covers another.
pub open spec fn no_pair(keys: Seq<Vec<u8>>) -> bool {
    forall|i: int, j: int|
        0 <= i < keys.len() && 0 <= j < keys.len() && i != j ==> !covers(
            #[trigger] keys[i]@,
            #[trigger] keys[j]@,
        )
}

/// Every product of `actions`.
fn all_files(actions: &[BuildAction]) -> (files: Vec<&Utf8PathBuf>)
    ensures
        paths(files@) == all_products(actions@),
{
    let mut files: Vec<&Utf8PathBuf> = Vec::new();
    let mut action = 0;
    while action < actions.len()
        invariant
            action <= actions.len(),
            paths(files@) == all_products(actions@.take(action as int)),
        decreases actions.len() - action,
    {
        let ghost before = files@;
        let mut written = actions[action].products();
        files.append(&mut written);
        action += 1;
        assert(actions@.take(action as int).drop_last() =~= actions@.take(action - 1));
        assert(paths(files@) =~= paths(before) + products(actions@[action - 1]));
    }
    assert(actions@.take(action as int) =~= actions@);
    files
}

/// The keys at the places `order` holds, in its order.
pub open spec fn in_order(order: Seq<usize>, keys: Seq<Vec<u8>>) -> Seq<Seq<u8>> {
    Seq::new(order.len(), |p: int| keys[order[p] as int]@)
}

/// Whether `order` holds every place in `keys` once, the least key's
/// first.
pub open spec fn sorts(order: Seq<usize>, keys: Seq<Vec<u8>>) -> bool {
    &&& order.len() == keys.len()
    &&& order.no_duplicates()
    &&& forall|p: int| 0 <= p < order.len() ==> #[trigger] order[p] < keys.len()
    &&& forall|place: usize| place < keys.len() ==> #[trigger] order.contains(place)
    &&& forall|p: int, q: int|
        0 <= p <= q < order.len() ==> lex_cmp(
            #[trigger] in_order(order, keys)[p],
            #[trigger] in_order(order, keys)[q],
        ) != Ordering::Greater
}

/// The places in `keys`, the least key's first.  Sorting places, not
/// keys, leaves each key at the place of its file.
fn sorted_places(keys: &[Vec<u8>]) -> (order: Vec<usize>)
    ensures
        sorts(order@, keys@),
{
    let mut order: Vec<usize> = Vec::new();
    let mut place = 0;
    while place < keys.len()
        invariant
            place <= keys.len(),
            order@ == Seq::new(place as nat, |place: int| place as usize),
        decreases keys.len() - place,
    {
        order.push(place);
        place += 1;
        assert(order@ =~= Seq::new(place as nat, |place: int| place as usize));
    }
    let ghost unsorted = order@;
    let compare = |a: &usize, b: &usize| -> (order: Ordering)
        requires
            *a < keys.len(),
            *b < keys.len(),
        ensures
            order == lex_cmp(keys@[*a as int]@, keys@[*b as int]@),
        { cmp_bytes(keys[*a].as_slice(), keys[*b].as_slice()) };
    assert(cmp_fn_total_on(compare, order@)) by {
        assert forall|a: Seq<u8>, b: Seq<u8>| lex_cmp(b, a) == flip(#[trigger] lex_cmp(a, b)) by {
            lemma_cmp_flips(a, b);
        }
        assert forall|a: Seq<u8>, b: Seq<u8>, c: Seq<u8>|
            #[trigger] lex_cmp(a, b) != Ordering::Greater && #[trigger] lex_cmp(b, c)
                != Ordering::Greater implies lex_cmp(a, c) != Ordering::Greater && (lex_cmp(a, b)
            == Ordering::Less || lex_cmp(b, c) == Ordering::Less ==> lex_cmp(a, c)
            == Ordering::Less) by {
            lemma_cmp_chains(a, b, c);
        }
    }
    order.sort_by(compare);
    proof {
        lemma_reordered(unsorted, order@);
        assert forall|p: int, q: int| 0 <= p <= q < order@.len() implies lex_cmp(
            #[trigger] in_order(order@, keys@)[p],
            #[trigger] in_order(order@, keys@)[q],
        ) != Ordering::Greater by {
            let (a, b) = (keys@[order@[p] as int]@, keys@[order@[q] as int]@);
            if p < q {
                assert(compare_le(compare, order@[p], order@[q]));
                assert(call_ensures(compare, (&order@[p], &order@[q]), lex_cmp(a, b)));
            } else {
                lemma_cmp_flips(a, a);
            }
        }
    }
    order
}

/// [`key`], computed.
fn path_key(path: &Utf8PathBuf, fold_case: bool) -> (bytes: Vec<u8>)
    ensures
        bytes@ == key(*path, fold_case),
{
    let text = path_str(path);
    let mut bytes = if fold_case {
        lowercase_bytes(text)
    } else {
        text.as_bytes_vec()
    };
    let ghost spelled = bytes@;
    let mut at = 0;
    while at < bytes.len()
        invariant
            bytes@.len() == spelled.len(),
            forall|done: int|
                0 <= done < at ==> #[trigger] bytes@[done] == (if is_separator(spelled[done]) {
                    0u8
                } else {
                    spelled[done]
                }),
            forall|left: int|
                at <= left < bytes@.len() ==> #[trigger] bytes@[left] == spelled[left],
        decreases bytes.len() - at,
    {
        if is_separator_byte(bytes[at]) {
            bytes.set(at, 0);
        }
        at += 1;
    }
    assert(bytes@ =~= key(*path, fold_case));
    bytes
}

/// [`covers`], computed.
fn covers_key(a: &[u8], b: &[u8]) -> (covered: bool)
    ensures
        covered == covers(a@, b@),
{
    b.starts_with(a) && (b.len() == a.len() || b[a.len()] == 0)
}

/// The order the other way round.
pub open spec fn flip(order: Ordering) -> Ordering {
    match order {
        Ordering::Less => Ordering::Greater,
        Ordering::Equal => Ordering::Equal,
        Ordering::Greater => Ordering::Less,
    }
}

proof fn lemma_cmp_flips(a: Seq<u8>, b: Seq<u8>)
    ensures
        lex_cmp(b, a) == flip(lex_cmp(a, b)),
    decreases a.len(),
{
    if a.len() != 0 && b.len() != 0 {
        lemma_cmp_flips(a.drop_first(), b.drop_first());
    }
}

proof fn lemma_cmp_equal(a: Seq<u8>, b: Seq<u8>)
    requires
        lex_cmp(a, b) == Ordering::Equal,
    ensures
        a == b,
    decreases a.len(),
{
    if a.len() == 0 {
        assert(a =~= b);
    } else {
        lemma_cmp_equal(a.drop_first(), b.drop_first());
        assert(a =~= seq![a[0]] + a.drop_first());
        assert(b =~= seq![b[0]] + b.drop_first());
    }
}

proof fn lemma_cmp_chains(a: Seq<u8>, b: Seq<u8>, c: Seq<u8>)
    requires
        lex_cmp(a, b) != Ordering::Greater,
        lex_cmp(b, c) != Ordering::Greater,
    ensures
        lex_cmp(a, c) != Ordering::Greater,
        lex_cmp(a, b) == Ordering::Less || lex_cmp(b, c) == Ordering::Less ==> lex_cmp(a, c)
            == Ordering::Less,
    decreases a.len(),
{
    if a.len() != 0 && b.len() != 0 && c.len() != 0 && a[0] == b[0] && b[0] == c[0] {
        lemma_cmp_chains(a.drop_first(), b.drop_first(), c.drop_first());
    }
}

proof fn lemma_prefix_sorts_first(a: Seq<u8>, b: Seq<u8>)
    requires
        a.is_prefix_of(b),
    ensures
        lex_cmp(a, b) != Ordering::Greater,
    decreases a.len(),
{
    if a.len() != 0 {
        assert(a[0] == b[0]);
        assert(a.drop_first().is_prefix_of(b.drop_first()));
        lemma_prefix_sorts_first(a.drop_first(), b.drop_first());
    }
}

/// Whatever sorts between a key and one it covers, it covers too: the
/// NUL that follows it in what lies beneath it is the least byte.
proof fn lemma_covers_between(a: Seq<u8>, k: Seq<u8>, b: Seq<u8>)
    requires
        lex_cmp(a, k) != Ordering::Greater,
        lex_cmp(k, b) != Ordering::Greater,
        covers(a, b),
    ensures
        covers(a, k),
    decreases a.len(),
{
    if a.len() == 0 {
        if k.len() != 0 && b.len() != 0 {
            assert(b[0] == 0);
        }
    } else {
        let (a1, k1, b1) = (a.drop_first(), k.drop_first(), b.drop_first());
        assert(a[0] == b[0]);
        assert(a1.is_prefix_of(b1));
        assert(covers(a1, b1)) by {
            if b.len() != a.len() {
                assert(b1[a1.len() as int] == b[a.len() as int]);
            }
        }
        lemma_covers_between(a1, k1, b1);
        assert(a.is_prefix_of(k)) by {
            assert forall|i: int| 0 <= i < a.len() implies a[i] == k[i] by {
                if i > 0 {
                    assert(a1[i - 1] == k1[i - 1]);
                }
            }
        }
        if k.len() != a.len() {
            assert(k1[a1.len() as int] == k[a.len() as int]);
        }
    }
}

/// Among sorted keys none of which covers the next, none covers
/// another.
proof fn lemma_neighbors_suffice(sorted: Seq<Seq<u8>>)
    requires
        forall|p: int, q: int|
            0 <= p <= q < sorted.len() ==> lex_cmp(#[trigger] sorted[p], #[trigger] sorted[q])
                != Ordering::Greater,
        forall|p: int, q: int|
            0 <= p && q == p + 1 && q < sorted.len() ==> !covers(
                #[trigger] sorted[p],
                #[trigger] sorted[q],
            ),
    ensures
        forall|p: int, q: int|
            0 <= p < sorted.len() && 0 <= q < sorted.len() && p != q ==> !covers(
                #[trigger] sorted[p],
                #[trigger] sorted[q],
            ),
{
    assert forall|p: int, q: int|
        0 <= p < sorted.len() && 0 <= q < sorted.len() && p != q implies !covers(
        #[trigger] sorted[p],
        #[trigger] sorted[q],
    ) by {
        if covers(sorted[p], sorted[q]) {
            lemma_prefix_sorts_first(sorted[p], sorted[q]);
            if p < q {
                lemma_covers_between(sorted[p], sorted[p + 1], sorted[q]);
            } else {
                // Sorted the other way too, so the two keys are equal.
                lemma_cmp_flips(sorted[q], sorted[p]);
                lemma_cmp_equal(sorted[q], sorted[p]);
                lemma_covers_between(sorted[q], sorted[q + 1], sorted[p]);
            }
        }
    }
}

/// A sort of the places `0..n` keeps each exactly once.
proof fn lemma_reordered(unsorted: Seq<usize>, order: Seq<usize>)
    requires
        unsorted == Seq::new(unsorted.len(), |place: int| place as usize),
        unsorted.len() <= usize::MAX,
        order.to_multiset() == unsorted.to_multiset(),
    ensures
        order.len() == unsorted.len(),
        order.no_duplicates(),
        forall|p: int| 0 <= p < order.len() ==> #[trigger] order[p] < order.len(),
        forall|place: usize| place < order.len() ==> #[trigger] order.contains(place),
{
    order.to_multiset_ensures();
    unsorted.to_multiset_ensures();
    assert(unsorted.no_duplicates());
    unsorted.lemma_multiset_has_no_duplicates();
    order.lemma_multiset_has_no_duplicates_conv();
    assert forall|p: int| 0 <= p < order.len() implies #[trigger] order[p] < order.len() by {
        assert(order.contains(order[p]));
        assert(unsorted.to_multiset().count(order[p]) > 0);
        assert(unsorted.contains(order[p]));
    }
    assert forall|place: usize| place < order.len() implies #[trigger] order.contains(place) by {
        assert(unsorted[place as int] == place);
        assert(unsorted.contains(place));
        assert(order.to_multiset().count(place) > 0);
    }
}

/// Where the products of `actions[n]` start in `all_products(actions)`.
pub open spec fn offset(actions: Seq<BuildAction>, n: int) -> int {
    all_products(actions.take(n)).len() as int
}

proof fn lemma_product_place(actions: Seq<BuildAction>, n: int, i: int)
    requires
        0 <= n < actions.len(),
        0 <= i < products(actions[n]).len(),
    ensures
        0 <= offset(actions, n) + i < all_products(actions).len(),
        all_products(actions)[offset(actions, n) + i] == products(actions[n])[i],
    decreases actions.len(),
{
    let rest = actions.drop_last();
    if n == actions.len() - 1 {
        assert(actions.take(n) =~= rest);
    } else {
        lemma_product_place(rest, n, i);
        assert(rest.take(n) =~= actions.take(n));
    }
}

proof fn lemma_places_apart(actions: Seq<BuildAction>, m: int, n: int)
    requires
        0 <= m < n <= actions.len(),
    ensures
        offset(actions, m) + products(actions[m]).len() <= offset(actions, n),
    decreases n,
{
    assert(actions.take(n).drop_last() =~= actions.take(n - 1));
    if m < n - 1 {
        lemma_places_apart(actions, m, n - 1);
    }
}

/// The files a Ninja edge's command writes: the edge's outputs, among
/// them the file its standard output is captured to, and its depfile.
pub open spec fn edge_files(edge: LoweredAction) -> Seq<Utf8PathBuf> {
    edge.outputs@ + optional(edge.depfile)
}

/// When [`output_conflict`] finds nothing in the `planned` actions, no
/// file an edge writes is, or lies beneath, a file another edge writes,
/// or another file of its own.  The edges may be lowered from other
/// actions than the planned ones, as long as each has the products of
/// the planned action in its place.
pub proof fn lemma_edges_write_apart(
    dialect: Dialect,
    planned: Seq<BuildAction>,
    lowered_from: Seq<BuildAction>,
    edges: Seq<LoweredAction>,
    fold_case: bool,
    m: int,
    i: int,
    n: int,
    j: int,
)
    requires
        forall|i: int, j: int| !conflict(all_products(planned), fold_case, i, j),
        lowered_from.len() == planned.len(),
        edges.len() == planned.len(),
        forall|n: int|
            0 <= n < planned.len() ==> products(#[trigger] lowered_from[n]) == products(planned[n]),
        forall|n: int|
            0 <= n < planned.len() ==> lowers(dialect, lowered_from[n], #[trigger] edges[n]),
        0 <= m < edges.len() && 0 <= i < edge_files(edges[m]).len(),
        0 <= n < edges.len() && 0 <= j < edge_files(edges[n]).len(),
        m != n || i != j,
    ensures
        !covers(key(edge_files(edges[m])[i], fold_case), key(edge_files(edges[n])[j], fold_case)),
{
    assert(lowers(dialect, lowered_from[m], edges[m]) && lowers(dialect, lowered_from[n], edges[n]));
    assert(products(lowered_from[m]) == products(planned[m]));
    assert(products(lowered_from[n]) == products(planned[n]));
    lemma_edge_writes_products(dialect, lowered_from[m]);
    lemma_edge_writes_products(dialect, lowered_from[n]);
    lemma_product_place(planned, m, i);
    lemma_product_place(planned, n, j);
    if m < n {
        lemma_places_apart(planned, m, n);
    } else if n < m {
        lemma_places_apart(planned, n, m);
    }
    assert(!conflict(
        all_products(planned),
        fold_case,
        offset(planned, m) + i,
        offset(planned, n) + j,
    ));
}

/// The Ninja writer lowers some compiles with
/// [`CompileAction::clang_depfile`] cleared.  Such a compile has the
/// products of the planned one, which is what
/// [`lemma_edges_write_apart`] asks of it.
pub proof fn lemma_products_whatever_clang_depfile(
    planned: CompileAction,
    lowered_from: CompileAction,
)
    requires
        lowered_from == (CompileAction { clang_depfile: lowered_from.clang_depfile, ..planned }),
    ensures
        products(BuildAction::Compile(lowered_from)) == products(BuildAction::Compile(planned)),
{
}

} // verus!
