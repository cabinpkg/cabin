//! The destinations that the entries of an archive have claimed.
//!
//! Two shapes have no consistent extraction, and `cabin package` makes
//! neither: a file written twice, where the last one would win, and a file
//! that another entry uses as a directory, in either order.  Verus proves
//! that a [`TargetTree`] refuses both and that it counts each directory that
//! its entries make, listed or only implied, once.

use cabin_fs::path::leading_paths;
#[cfg(verus_only)]
use cabin_fs::path::{above, joined, lemma_longer, views};
use vstd::hash_map::StringHashMap;
use vstd::hash_set::StringHashSet;
use vstd::prelude::*;

verus! {

/// Why an entry cannot have its destination.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ClaimError {
    /// This path would be a file and a directory.
    Conflict(String),
    Duplicate,
    TooManyDirectories,
}

/// One accepted entry.
#[allow(dead_code, reason = "only the proof reads it")]
pub(super) ghost struct Claim {
    pub(super) parts: Seq<Seq<char>>,
    pub(super) dir: bool,
    /// The collision fold of each part, if spellings are compared.
    pub(super) folds: Option<Seq<Seq<char>>>,
}

pub(super) open spec fn makes(claim: Claim, path: Seq<char>) -> bool {
    above(path, claim.parts) || claim.dir && path == joined(claim.parts)
}

/// The spelling of each path of `parts` is the one on record.
pub(super) open spec fn recorded(spellings: Map<Seq<char>, String>, parts: Seq<Seq<char>>, folds: Seq<Seq<char>>) -> bool {
    &&& folds.len() == parts.len()
    &&& forall|k: int| 0 < k <= parts.len() ==> {
        let key = joined(#[trigger] folds.take(k));
        spellings.contains_key(key) && spellings[key]@ == joined(parts.take(k))
    }
}

/// One of `parts`' paths, or a directory above it, differs from one that
/// an entry has claimed only by what the folds equate.
pub(super) open spec fn respells(claims: Seq<Claim>, parts: Seq<Seq<char>>, folds: Seq<Seq<char>>) -> bool {
    exists|i: int, l: int, k: int| #[trigger] respells_at(claims, i, l, parts, folds, k)
}

pub(super) open spec fn respells_at(claims: Seq<Claim>, i: int, l: int, parts: Seq<Seq<char>>, folds: Seq<Seq<char>>, k: int) -> bool {
    &&& 0 <= i < claims.len() && claims[i].folds is Some
    &&& 0 < l <= claims[i].parts.len() && 0 < k <= parts.len()
    &&& joined(claims[i].folds->Some_0.take(l)) == joined(folds.take(k))
    &&& joined(claims[i].parts.take(l)) != joined(parts.take(k))
}

/// No path is two files, or a file and a directory, and no two paths whose
/// folds are equal are spelled differently.
pub(super) open spec fn consistent(claims: Seq<Claim>) -> bool {
    &&& forall|i: int, j: int| 0 <= i < claims.len() && 0 <= j < claims.len() && !(#[trigger] claims[i]).dir ==> {
        &&& !makes(#[trigger] claims[j], joined(claims[i].parts))
        &&& i != j && !claims[j].dir ==> joined(claims[i].parts) != joined(claims[j].parts)
    }
    &&& forall|i: int, j: int, k: int, l: int|
        0 <= i < claims.len() && 0 <= j < claims.len() && claims[i].folds is Some && claims[j].folds is Some
            && 0 < k <= claims[i].parts.len() && 0 < l <= claims[j].parts.len()
            && joined(#[trigger] claims[i].folds->Some_0.take(k)) == joined(#[trigger] claims[j].folds->Some_0.take(l))
            ==> joined(claims[i].parts.take(k)) == joined(claims[j].parts.take(l))
}

/// `key` is the path of the first `k` folds.
pub(super) open spec fn fold_of(folds: Option<Seq<Seq<char>>>, k: int, key: Seq<char>) -> bool {
    folds is Some && 0 < k <= folds->Some_0.len() && key == joined(folds->Some_0.take(k))
}

pub(super) open spec fn spelled_by(claims: Seq<Claim>, i: int, l: int, key: Seq<char>) -> bool {
    0 <= i < claims.len() && fold_of(claims[i].folds, l, key)
}

#[verifier::prophetic]
pub(super) open spec fn folds_to<F: Fn(&str) -> String>(fold: F, part: Seq<char>, out: Seq<char>) -> bool {
    exists|arg: &str, answer: String| arg@ == part && answer@ == out && #[trigger] fold.ensures((arg,), answer)
}

/// `out` holds an answer of `fold` for each part.
#[verifier::prophetic]
pub(super) open spec fn folded<F: Fn(&str) -> String>(fold: F, parts: Seq<Seq<char>>, out: Seq<Seq<char>>) -> bool {
    &&& out.len() == parts.len()
    &&& forall|i: int| 0 <= i < parts.len() ==> folds_to(fold, parts[i], #[trigger] out[i])
}

/// `files` and `dirs` are what `claims` make, and no path is claimed twice.
pub(super) open spec fn described(claims: Seq<Claim>, files: Set<Seq<char>>, dirs: Set<Seq<char>>) -> bool {
    &&& forall|path: Seq<char>| #[trigger] files.contains(path) <==> exists|i: int|
        0 <= i < claims.len() && !(#[trigger] claims[i]).dir && path == joined(claims[i].parts)
    &&& forall|path: Seq<char>| #[trigger] dirs.contains(path) <==> exists|i: int|
        0 <= i < claims.len() && makes(#[trigger] claims[i], path)
    &&& forall|path: Seq<char>| #![trigger files.contains(path)] #![trigger dirs.contains(path)]
        !(files.contains(path) && dirs.contains(path))
    &&& forall|i: int, j: int| 0 <= i < j < claims.len() && !(#[trigger] claims[i]).dir && !(#[trigger] claims[j]).dir
        ==> joined(claims[i].parts) != joined(claims[j].parts)
}

/// The paths are relative to the destination, their parts joined by `/`.
pub(super) struct TargetTree {
    files: StringHashSet,
    dirs: StringHashSet,
    /// The first spelling of each path, by its collision fold.
    spellings: StringHashMap<String>,
    claims: Ghost<Seq<Claim>>,
}

impl TargetTree {
    /// Each function here keeps this.
    pub(super) closed spec fn holds(self) -> bool {
        &&& self.files.well_formed() && self.dirs.well_formed() && self.spellings.well_formed()
        &&& described(self.claims@, self.files@, self.dirs@)
        &&& forall|i: int| 0 <= i < self.claims@.len() ==> ((#[trigger] self.claims@[i]).folds matches Some(folds)
            ==> recorded(self.spellings@, self.claims@[i].parts, folds))
    }

    /// The entries accepted so far.
    pub(super) closed spec fn claims(self) -> Seq<Claim> {
        self.claims@
    }

    pub(super) closed spec fn files(self) -> Set<Seq<char>> {
        self.files@
    }

    pub(super) closed spec fn dirs(self) -> Set<Seq<char>> {
        self.dirs@
    }

    pub(super) closed spec fn spellings(self) -> Map<Seq<char>, String> {
        self.spellings@
    }

    /// Each spelling is that of a claim or, before the next claim, of the
    /// entry with `folds`.
    pub(super) open spec fn sourced(self, folds: Option<Seq<Seq<char>>>) -> bool {
        forall|key: Seq<char>| #[trigger] self.spellings().contains_key(key) ==> {
            ||| exists|i: int, l: int| #[trigger] spelled_by(self.claims(), i, l, key)
            ||| exists|k: int| #[trigger] fold_of(folds, k, key)
        }
    }

    /// `path` keeps an entry from its destination: it would be a file and a
    /// directory.
    pub(super) open spec fn conflict(self, parts: Seq<Seq<char>>, dir: bool, path: Seq<char>) -> bool {
        ||| self.files().contains(path) && (above(path, parts) || dir && path == joined(parts))
        ||| !dir && path == joined(parts) && self.dirs().contains(path)
    }

    pub(super) open spec fn blocked(self, parts: Seq<Seq<char>>, dir: bool) -> bool {
        exists|path: Seq<char>| #[trigger] self.conflict(parts, dir, path)
    }

    /// Another file has the destination.
    pub(super) open spec fn taken(self, parts: Seq<Seq<char>>, dir: bool) -> bool {
        !dir && self.files().contains(joined(parts))
    }

    pub(super) open spec fn free(self, parts: Seq<Seq<char>>, dir: bool) -> bool {
        !self.blocked(parts, dir) && !self.taken(parts, dir)
    }

    /// The path of `folds` up to part `k` is on record in another spelling.
    spec fn differs(self, parts: Seq<Seq<char>>, folds: Seq<Seq<char>>, k: int) -> bool {
        &&& 0 < k <= parts.len()
        &&& self.spellings().contains_key(joined(folds.take(k)))
        &&& self.spellings()[joined(folds.take(k))]@ != joined(parts.take(k))
    }

    proof fn lemma_respells(self, parts: Seq<Seq<char>>, folds: Seq<Seq<char>>)
        requires self.holds(), self.sourced(None),
        ensures respells(self.claims(), parts, folds) <==> exists|k: int| #[trigger] self.differs(parts, folds, k),
    {
        let claims = self.claims@;
        if exists|k: int| #[trigger] self.differs(parts, folds, k) {
            let k = choose|k: int| #[trigger] self.differs(parts, folds, k);
            let key = joined(folds.take(k));
            let (i, l) = choose|i: int, l: int| #[trigger] spelled_by(claims, i, l, key);
            assert(recorded(self.spellings@, claims[i].parts, claims[i].folds->Some_0));
            assert(joined(claims[i].folds->Some_0.take(l)) == key);
            assert(respells_at(claims, i, l, parts, folds, k));
        }
        if respells(claims, parts, folds) {
            let (i, l, k) = choose|i: int, l: int, k: int| #[trigger] respells_at(claims, i, l, parts, folds, k);
            assert(recorded(self.spellings@, claims[i].parts, claims[i].folds->Some_0));
            assert(joined(claims[i].folds->Some_0.take(l)) == joined(folds.take(k)));
            assert(self.differs(parts, folds, k));
        }
    }

    pub(super) proof fn lemma_consistent(self)
        requires self.holds(),
        ensures
            consistent(self.claims()),
            described(self.claims(), self.files(), self.dirs()),
    {
        let claims = self.claims@;
        assert forall|i: int, j: int| 0 <= i < claims.len() && 0 <= j < claims.len() && !(#[trigger] claims[i]).dir implies {
            &&& !makes(#[trigger] claims[j], joined(claims[i].parts))
            &&& i != j && !claims[j].dir ==> joined(claims[i].parts) != joined(claims[j].parts)
        } by {
            assert(self.files@.contains(joined(claims[i].parts)));
            if makes(claims[j], joined(claims[i].parts)) {
                assert(self.dirs@.contains(joined(claims[i].parts)));
            }
        }
    }

    pub(super) fn new() -> (tree: Self)
        ensures tree.holds(), tree.sourced(None), tree.claims().len() == 0, tree.dirs().len() == 0,
    {
        Self {
            files: StringHashSet::new(),
            dirs: StringHashSet::new(),
            spellings: StringHashMap::new(),
            claims: Ghost(Seq::empty()),
        }
    }

    /// Whether the destination, or a directory above it, differs from one on
    /// record only by what `fold` equates.  Otherwise its spelling is put on
    /// record, with those of the directories above it.
    pub(super) fn respelled<F: Fn(&str) -> String>(&mut self, parts: &[String], fold: F)
        -> (result: (bool, Ghost<Seq<Seq<char>>>))
        requires
            old(self).holds(),
            old(self).sourced(None),
            forall|part: &str| fold.requires((part,)),
        ensures
            final(self).holds(),
            final(self).claims() == old(self).claims(),
            final(self).files() == old(self).files(),
            final(self).dirs() == old(self).dirs(),
            folded(fold, views(parts@), result.1@),
            result.0 == respells(old(self).claims(), views(parts@), result.1@),
            result.0 ==> *final(self) == *old(self),
            !result.0 ==> {
                &&& recorded(final(self).spellings(), views(parts@), result.1@)
                &&& final(self).sourced(Some(result.1@))
            },
    {
        let ghost all = views(parts@);
        let mut folds: Vec<String> = Vec::new();
        for part in seen: parts
            invariant
                all == views(parts@),
                forall|part: &str| fold.requires((part,)),
                folded(fold, all.take(seen.index() as int), views(folds@)),
        {
            let ghost before = views(folds@);
            let part = part.as_str();
            let answer = fold(part);
            assert(folds_to(fold, all[seen.index() as int], answer@)) by {
                assert(fold.ensures((part,), answer));
            }
            folds.push(answer);
            assert(views(folds@) =~= before.push(answer@));
        }
        assert(all.take(all.len() as int) =~= all);
        let ghost names = views(folds@);
        proof { self.lemma_respells(all, names); }
        let mut keys = leading_paths(&folds);
        let mut paths = leading_paths(parts);
        for i in 0..paths.len()
            invariant
                self.holds(),
                *self == *old(self),
                all == views(parts@) && folded(fold, all, names),
                all.len() == names.len() == paths@.len() == keys@.len(),
                forall|k: int| 0 < k <= all.len() ==> (#[trigger] keys@[k - 1])@ == joined(names.take(k)),
                forall|k: int| 0 < k <= all.len() ==> (#[trigger] paths@[k - 1])@ == joined(all.take(k)),
                forall|k: int| k <= i ==> !#[trigger] self.differs(all, names, k),
                respells(old(self).claims(), all, names) <==> exists|k: int| #[trigger] old(self).differs(all, names, k),
        {
            assert(keys@[i + 1 - 1]@ == joined(names.take(i + 1)));
            assert(paths@[i + 1 - 1]@ == joined(all.take(i + 1)));
            if matches!(self.spellings.get(&keys[i]), Some(first) if *first != paths[i]) {
                let result = (true, Ghost(names));
                assert(old(self).differs(views(parts@), result.1@, i + 1));
                return result;
            }
        }
        let ghost before = self.spellings@;
        assert(!respells(old(self).claims(), all, names));
        while let (Some(key), Some(path)) = (keys.pop(), paths.pop())
            invariant
                self.files@ == old(self).files@ && self.dirs@ == old(self).dirs@ && self.claims@ == old(self).claims@,
                self.files.well_formed() && self.dirs.well_formed() && self.spellings.well_formed(),
                paths@.len() == keys@.len() <= all.len() == names.len(),
                forall|k: int| 0 < k <= keys@.len() ==> (#[trigger] keys@[k - 1])@ == joined(names.take(k)),
                forall|k: int| 0 < k <= keys@.len() ==> (#[trigger] paths@[k - 1])@ == joined(all.take(k)),
                before == old(self).spellings@ && old(self).sourced(None),
                !respells(old(self).claims(), all, names),
                all == views(parts@) && folded(fold, all, names),
                forall|k: int| !#[trigger] old(self).differs(all, names, k),
                forall|key: Seq<char>| #[trigger] before.contains_key(key) ==> self.spellings@.contains_key(key)
                    && self.spellings@[key]@ == before[key]@,
                forall|k: int| keys@.len() < k <= all.len() ==> self.spellings@.contains_key(joined(#[trigger] names.take(k)))
                    && self.spellings@[joined(names.take(k))]@ == joined(all.take(k)),
                forall|key: Seq<char>| #[trigger] self.spellings@.contains_key(key) ==> before.contains_key(key)
                    || exists|k: int| #[trigger] fold_of(Some(names), k, key),
            ensures
                keys@.len() == 0,
            decreases keys@.len(),
        {
            let ghost at = keys@.len() + 1;
            proof {
                assert(!old(self).differs(all, names, at as int));
                assert(fold_of(Some(names), at as int, key@));
                assert forall|k: int| at < k <= all.len() implies joined(#[trigger] names.take(k)) != key@ by {
                    lemma_longer(names, at as int, k);
                }
            }
            self.spellings.insert(key, path);
        }
        proof {
            assert(self.claims() == old(self).claims());
            assert forall|key: Seq<char>| #[trigger] self.spellings().contains_key(key) implies {
                ||| exists|i: int, l: int| #[trigger] spelled_by(self.claims(), i, l, key)
                ||| exists|k: int| #[trigger] fold_of(Some(names), k, key)
            } by {
                if before.contains_key(key) { assert(old(self).spellings().contains_key(key)); }
            }
            assert(self.sourced(Some(names)));
        }
        (false, Ghost(names))
    }

    /// Gives an entry its destination.  A refused one leaves the claims as
    /// they are, unless there are too many directories.
    #[allow(unused_variables, reason = "only the proof reads `folds`")]
    pub(super) fn claim(&mut self, parts: &[String], dir: bool, folds: Ghost<Option<Seq<Seq<char>>>>, most: usize)
        -> (result: Result<String, ClaimError>)
        requires
            old(self).holds(),
            old(self).sourced(folds@),
            folds@ matches Some(folds) ==> recorded(old(self).spellings(), views(parts@), folds),
        ensures
            final(self).holds(),
            old(self).free(views(parts@), dir) ==> final(self).sourced(None),
            match result {
                Err(ClaimError::Conflict(path)) => old(self).conflict(views(parts@), dir, path@),
                Err(ClaimError::Duplicate) => !old(self).blocked(views(parts@), dir) && old(self).taken(views(parts@), dir),
                Err(ClaimError::TooManyDirectories) => old(self).free(views(parts@), dir) && final(self).dirs().len() > most,
                Ok(path) => {
                    &&& old(self).free(views(parts@), dir) && final(self).dirs().len() <= most
                    &&& path@ == joined(views(parts@))
                },
            },
            final(self).claims() == if old(self).free(views(parts@), dir) {
                old(self).claims().push(Claim { parts: views(parts@), dir, folds: folds@ })
            } else {
                old(self).claims()
            },
    {
        let ghost all = views(parts@);
        let mut paths = leading_paths(parts);
        let path = paths.pop().unwrap_or_default();
        assert(all.take(all.len() as int) =~= all);
        for leader in seen: &paths
            invariant
                self.holds(),
                *self == *old(self),
                seen.seq().len() == paths@.len(),
                forall|k: int| 0 <= k < paths@.len() ==> *(#[trigger] seen.seq()[k]) == paths@[k],
                all == views(parts@),
                paths@.len() < all.len() || paths@.len() == 0,
                forall|k: int| 0 < k <= paths@.len() ==> (#[trigger] paths@[k - 1])@ == joined(all.take(k)),
                paths@.len() + 1 >= all.len(),
                forall|k: int| 0 < k <= seen.index() ==> !self.files@.contains(joined(#[trigger] all.take(k))),
        {
            let ghost i = seen.index();
            assert(paths@[i + 1 - 1]@ == joined(all.take(i + 1)));
            assert(*seen.seq()[i] == paths@[i]);
            if self.files.contains(leader) {
                assert(above(leader@, all));
                assert(old(self).conflict(views(parts@), dir, leader@));
                return Err(ClaimError::Conflict(leader.clone()));
            }
        }
        if if dir { self.files.contains(&path) } else { self.dirs.contains(&path) } {
            assert(self.conflict(all, dir, path@));
            return Err(ClaimError::Conflict(path));
        }
        if !dir && self.files.contains(&path) {
            return Err(ClaimError::Duplicate);
        }
        let ghost claims = self.claims@;
        let ghost leaders = paths@;
        for parent in seen: paths
            invariant
                seen.seq() == leaders,
                all == views(parts@),
                forall|k: int| 0 < k <= leaders.len() ==> (#[trigger] leaders[k - 1])@ == joined(all.take(k)),
                leaders.len() < all.len() <= leaders.len() + 1 || leaders.len() == all.len() == 0,
                self.files@ == old(self).files@ && self.spellings@ == old(self).spellings@ && self.claims@ == claims,
                self.files.well_formed() && self.dirs.well_formed() && self.spellings.well_formed(),
                forall|path: Seq<char>| #[trigger] self.dirs@.contains(path) <==> old(self).dirs@.contains(path)
                    || exists|i: int| 0 <= i < seen.index() && path == (#[trigger] seen.seq()[i])@,
        {
            self.dirs.insert(parent);
        }
        if dir {
            self.dirs.insert(path.clone());
        } else {
            self.files.insert(path.clone());
        }
        let ghost claim = Claim { parts: all, dir, folds: folds@ };
        proof {
            assert forall|path: Seq<char>| #[trigger] self.dirs@.contains(path) <==> old(self).dirs@.contains(path)
                || makes(claim, path) by {
                if exists|i: int| 0 <= i < leaders.len() && path == (#[trigger] leaders[i])@ {
                    let i = choose|i: int| 0 <= i < leaders.len() && path == (#[trigger] leaders[i])@;
                    assert(leaders[i + 1 - 1]@ == joined(all.take(i + 1)));
                }
                if above(path, all) {
                    let k = choose|k: int| 0 < k < all.len() && path == joined(#[trigger] all.take(k));
                    assert(leaders[k - 1]@ == path);
                }
            }
            lemma_claimed(*old(self), claim, self.files@, self.dirs@);
            let after = claims.push(claim);
            assert forall|i: int| 0 <= i < after.len() implies ((#[trigger] after[i]).folds matches Some(folds)
                ==> recorded(self.spellings@, after[i].parts, folds)) by {
                if i < claims.len() { assert(after[i] == claims[i]); }
            }
        }
        self.claims = Ghost(claims.push(claim));
        proof {
            let after = claims.push(claim);
            assert(self.claims() == after && self.spellings() == old(self).spellings());
            assert forall|key: Seq<char>| #[trigger] self.spellings().contains_key(key) implies
                exists|i: int, l: int| #[trigger] spelled_by(after, i, l, key) by {
                assert(old(self).spellings().contains_key(key));
                if exists|i: int, l: int| #[trigger] spelled_by(claims, i, l, key) {
                    let (i, l) = choose|i: int, l: int| #[trigger] spelled_by(claims, i, l, key);
                    assert(spelled_by(after, i, l, key));
                } else {
                    let k = choose|k: int| #[trigger] fold_of(folds@, k, key);
                    assert(spelled_by(after, claims.len() as int, k, key));
                }
            }
            assert(self.sourced(None));
        }
        if self.dirs.len() > most {
            return Err(ClaimError::TooManyDirectories);
        }
        Ok(path)
    }
}

proof fn lemma_claimed(tree: TargetTree, claim: Claim, files: Set<Seq<char>>, dirs: Set<Seq<char>>)
    requires
        tree.holds(),
        tree.free(claim.parts, claim.dir),
        files == if claim.dir { tree.files() } else { tree.files().insert(joined(claim.parts)) },
        forall|path: Seq<char>| #[trigger] dirs.contains(path) <==> tree.dirs().contains(path) || makes(claim, path),
    ensures described(tree.claims().push(claim), files, dirs),
{
    let (before, after, own) = (tree.claims(), tree.claims().push(claim), joined(claim.parts));
    let last = before.len() as int;
    assert(after[last] == claim);
    assert(forall|i: int| 0 <= i < last ==> after[i] == before[i]);
    assert forall|path: Seq<char>| #[trigger] files.contains(path) <==> exists|i: int|
        0 <= i < after.len() && !(#[trigger] after[i]).dir && path == joined(after[i].parts) by {
        if files.contains(path) && tree.files().contains(path) {
            let i = choose|i: int| 0 <= i < last && !(#[trigger] before[i]).dir && path == joined(before[i].parts);
            assert(after[i] == before[i]);
        }
    }
    assert forall|path: Seq<char>| #[trigger] dirs.contains(path) <==> exists|i: int|
        0 <= i < after.len() && makes(#[trigger] after[i], path) by {
        if dirs.contains(path) && tree.dirs().contains(path) {
            let i = choose|i: int| 0 <= i < last && makes(#[trigger] before[i], path);
            assert(after[i] == before[i]);
        }
    }
    assert forall|path: Seq<char>| #![trigger files.contains(path)] #![trigger dirs.contains(path)]
        !(files.contains(path) && dirs.contains(path)) by {
        assert(!tree.conflict(claim.parts, claim.dir, path));
        if above(own, claim.parts) {
            let k = choose|k: int| 0 < k < claim.parts.len() && own == joined(#[trigger] claim.parts.take(k));
            lemma_longer(claim.parts, k, claim.parts.len() as int);
            assert(claim.parts.take(claim.parts.len() as int) =~= claim.parts);
        }
    }
    assert forall|i: int, j: int| 0 <= i < j < after.len() && !(#[trigger] after[i]).dir && !(#[trigger] after[j]).dir
        implies joined(after[i].parts) != joined(after[j].parts) by {
        assert(after[i] == before[i]);
        assert(tree.files().contains(joined(before[i].parts)));
        if j < last { assert(after[j] == before[j]); }
    }
}

} // verus!
