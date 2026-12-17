//! Package names sharing an output tree must not claim each other's
//! directories. A bare `name` and a scoped `name/pkg` share
//! `packages/name`, so cleaning the former could delete the latter.

use cabin_core::PackageName;
use std::collections::HashSet;
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::{borrow::BorrowSpec, cmp::PartialEqSpec, hash::hash_set_inv};
#[cfg(verus_only)]
use vstd::utf8::{decode_utf8, encode_utf8};

verus! {

pub(super) open spec fn spellings(names: Seq<&PackageName>) -> Seq<Seq<char>> {
    names.map_values(|name: &PackageName| name.spelling())
}

pub(super) open spec fn scope_of(name: &PackageName) -> Option<Seq<char>> {
    let bytes = encode_utf8(name.spelling());
    match bytes.index_of_first(b'/') {
        None => None,
        Some(i) => Some(decode_utf8(bytes.take(i))),
    }
}

pub(super) open spec fn collides(names: Seq<&PackageName>, i: int) -> bool {
    match scope_of(names[i]) {
        Some(scope) => spellings(names).contains(scope),
        None => false,
    }
}

/// Check only packages reached by this plan. A scope has no slash,
/// so a matching full name necessarily belongs to a bare package.
pub(super) fn checked_names(
    names: &[&PackageName],
) -> (result: Result<HashSet<String>, (String, String)>)
    ensures
        match result {
            Ok(set) => {
                &&& hash_set_inv(&set)
                &&& set.deep_view() == spellings(names@).to_set()
                &&& forall|i: int| 0 <= i < names@.len() ==> !collides(names@, i)
            },
            Err((bare, scoped)) => exists|i: int| {
                &&& 0 <= i < names@.len()
                &&& #[trigger] collides(names@, i)
                &&& scope_of(names@[i]) == Some(bare@)
                &&& names@[i].spelling() == scoped@
                &&& forall|j: int| 0 <= j < i ==> !collides(names@, j)
            },
        },
{
    let mut set = HashSet::new();
    for name in rows: names
        invariant
            hash_set_inv(&set),
            set.deep_view() == spellings(names@).take(rows.index() as int).to_set(),
    {
        proof {
            assert(vstd::laws_eq::obeys_deep_eq::<String>()) by {
                reveal(vstd::laws_eq::obeys_deep_eq);
            }
            let prefix = spellings(names@).take(rows.index() as int);
            assert(spellings(names@).take(rows.index() + 1) =~= prefix.push(name.spelling()));
            prefix.lemma_push_to_set_commute(name.spelling());
        }
        set.insert(name.as_str().to_owned());
    }
    assert(spellings(names@).take(names@.len() as int) =~= spellings(names@));
    for name in rows: names
        invariant
            hash_set_inv(&set),
            set.deep_view() == spellings(names@).to_set(),
            forall|j: int| 0 <= j < rows.index() ==> !collides(names@, j),
    {
        if let Some(scope) = name.scope() {
            proof {
                vstd::utf8::encode_utf8_decode_utf8(scope@);
                assert(scope_of(name) == Some(scope@));
            }
            let found = set.contains(scope);
            assert(found == set.deep_view().contains(scope@)) by {
                broadcast use Set::lemma_map_contains;
                if set.deep_view().contains(scope@) {
                    let s = choose|s: String| set@.contains(s) && #[trigger] s@ == scope@;
                    assert(scope.eq_spec(<String as BorrowSpec<str>>::borrow_spec(&s)));
                }
            }
            assert(collides(names@, rows.index() as int) == found);
            if found {
                return Err((scope.to_owned(), name.as_str().to_owned()));
            }
        }
        assert(!collides(names@, rows.index() as int));
    }
    Ok(set)
}

} // verus!
