//! What Ninja has to build first in a build with C++ modules.
//!
//! A collation writes the dyndep file of a target's compiles.  If Ninja
//! loads it during the build, it forgets that a compile has to run because
//! its dependency record is missing or older than its object, or fails an
//! assertion.  So a first run of Ninja brings these files up to date.
//!
//! Ninja then loads each when it comes to a compile of its target.  Until
//! that, it knows no writer of the target's compiled interfaces, and takes
//! an old one that another target imports for up to date.  A target imports
//! only from collations that its own depends on.  So a run for a part of the
//! graph is preceded by one for the interfaces of all these collations.
//! `BuildGraph::default_outputs` names each interface before what imports it
//! from another target.

use std::collections::HashMap;

use cabin_driver::{
    BuildAction, CompileAction, CompileMode, Dialect, LoweredAction, Unlowerable, lower, path_str,
};
#[cfg(verus_only)]
use cabin_driver::{
    lower::{edge_implicit_inputs, edge_inputs, lowerable, lowers, texts},
    path_text,
    products::edge_outputs,
};
use camino::Utf8PathBuf;
#[cfg(verus_only)]
use vstd::prelude::*;
use vstd::prelude::{Ghost, Seq, verus};
#[cfg(verus_only)]
use vstd::std_specs::hash::{
    hash_map_deep_view_impl, hash_map_inv, lemma_hash_map_get_ensures_if_obeys_deep_eq,
    lemma_hash_map_insert_ensures_if_obeys_deep_eq,
};

use crate::BuildGraph;

verus! {

pub open spec fn writes(action: BuildAction, file: Seq<char>) -> bool {
    texts(edge_outputs(action)).contains(file)
}

pub open spec fn reads(action: BuildAction, file: Seq<char>) -> bool {
    texts(edge_inputs(action) + edge_implicit_inputs(action)).contains(file)
}

/// The step at `i` writes `file`.  The planner gives a file no second
/// writer.  With two, the last one counts.
pub open spec fn written_at(actions: Seq<BuildAction>, file: Seq<char>, i: int) -> bool {
    &&& 0 <= i < actions.len()
    &&& writes(actions[i], file)
    &&& forall|k: int| i < k < actions.len() ==> !writes(#[trigger] actions[k], file)
}

/// `steps` holds those that write a target, and for each of them those that
/// write what it reads.
pub open spec fn covers(actions: Seq<BuildAction>, targets: Seq<String>, steps: ISet<int>) -> bool {
    &&& forall|t: int, i: int| 0 <= t < targets.len() && #[trigger] written_at(actions, targets[t]@, i)
        ==> steps.contains(i)
    &&& forall|i: int, file: Seq<char>, j: int| #[trigger] steps.contains(i) && 0 <= i < actions.len()
        && reads(actions[i], file) && #[trigger] written_at(actions, file, j) ==> steps.contains(j)
}

/// The steps that `targets` reach, and no other.  What a dyndep file adds
/// is not among them.
pub open spec fn needed(actions: Seq<BuildAction>, targets: Seq<String>, steps: ISet<int>) -> bool {
    &&& covers(actions, targets, steps)
    &&& forall|other: ISet<int>| #[trigger] covers(actions, targets, other) ==> steps.subset_of(other)
}

/// The dyndep files of the collations in `steps`, in the order of the plan.
pub open spec fn tables(actions: Seq<BuildAction>, steps: ISet<int>) -> Seq<Seq<char>>
    decreases actions.len(),
{
    if actions.len() == 0 {
        seq![]
    } else {
        let before = tables(actions.drop_last(), steps);
        match actions.last() {
            BuildAction::Collate(collate) if steps.contains(actions.len() - 1) => before.push(path_text(collate.dyndep)),
            _ => before,
        }
    }
}

/// `found` are the [`tables`] of the steps that `targets` reach.
pub open spec fn found_for(actions: Seq<BuildAction>, targets: Seq<String>, found: Seq<Seq<char>>) -> bool {
    ||| found.len() == 0 && forall|i: int| 0 <= i < actions.len() ==> !(#[trigger] actions[i] is Collate)
    ||| exists|steps: ISet<int>| #[trigger] needed(actions, targets, steps) && found == tables(actions, steps)
}

/// `wanted` are the targets of a run that names `targets`.
pub open spec fn asked(graph: BuildGraph, targets: Option<Vec<String>>, wanted: Seq<String>) -> bool {
    match targets {
        Some(targets) => wanted == targets@,
        None => wanted.len() == graph.default_outputs.len()
            && forall|i: int| 0 <= i < wanted.len() ==> (#[trigger] wanted[i])@ == path_text(graph.default_outputs@[i]),
    }
}

/// The object of a compile that also writes an interface for the target of
/// one of `tables`.
pub open spec fn interface_for(action: BuildAction, tables: Seq<Seq<char>>) -> Option<Seq<char>> {
    match action {
        BuildAction::Compile(CompileAction { mode: CompileMode::Object, modules: Some(modules), object, .. })
            if modules.interface is Some && tables.contains(path_text(modules.dyndep)) => Some(path_text(object)),
        _ => None,
    }
}

/// Each [`interface_for`], in the order of the plan, in which a target comes
/// after those that it depends on.
pub open spec fn interfaces(actions: Seq<BuildAction>, tables: Seq<Seq<char>>) -> Seq<Seq<char>>
    decreases actions.len(),
{
    if actions.len() == 0 {
        seq![]
    } else {
        let before = interfaces(actions.drop_last(), tables);
        match interface_for(actions.last(), tables) {
            Some(object) => before.push(object),
            None => before,
        }
    }
}

pub open spec fn named(paths: Seq<&Utf8PathBuf>) -> Seq<Seq<char>> {
    paths.map_values(|path: &Utf8PathBuf| path_text(*path))
}

spec fn lowered(actions: Seq<BuildAction>, steps: Seq<LoweredAction>, dialect: Dialect) -> bool {
    &&& steps.len() == actions.len()
    &&& forall|i: int| 0 <= i < steps.len() ==> lowers(dialect, actions[i], #[trigger] steps[i])
}

/// `index` holds the last writer of each file that one of `steps` writes.
spec fn indexed(actions: Seq<BuildAction>, index: HashMap<String, usize>) -> bool {
    let at = index.deep_view();
    &&& hash_map_inv(&index)
    &&& forall|file: Seq<char>| #[trigger] at.contains_key(file) ==> written_at(actions, file, at[file] as int)
    &&& forall|file: Seq<char>, i: int| 0 <= i < actions.len() && writes(#[trigger] actions[i], file)
        ==> #[trigger] at.contains_key(file)
}

/// The writer of each file.
fn writers(steps: &[LoweredAction], Ghost(actions): Ghost<Seq<BuildAction>>, Ghost(dialect): Ghost<Dialect>)
    -> (index: HashMap<String, usize>)
    requires lowered(actions, steps@, dialect),
    ensures indexed(actions, index),
{
    broadcast use {
        lemma_hash_map_insert_ensures_if_obeys_deep_eq,
        vstd::std_specs::hash::group_hash_axioms,
    };
    let mut index = HashMap::new();
    proof {
        assert(vstd::laws_eq::obeys_deep_eq::<String>()) by {
            reveal(vstd::laws_eq::obeys_deep_eq);
        }
        assert(index.deep_view() =~= Map::<Seq<char>, usize>::empty()) by {
            reveal(hash_map_deep_view_impl);
        }
        assert(actions.take(0) =~= seq![]);
    }
    for (at, step) in rest: steps.iter().enumerate()
        invariant
            lowered(actions, steps@, dialect),
            vstd::laws_eq::obeys_deep_eq::<String>(),
            indexed(actions.take(rest.index() as int), index),
    {
        let ghost before = actions.take(at as int);
        let ghost after = actions.take(at + 1);
        let outputs = &step.outputs;
        assert(lowers(dialect, actions[at as int], steps@[at as int]));
        assert(after.drop_last() =~= before);
        for output in seen: outputs
            invariant
                vstd::laws_eq::obeys_deep_eq::<String>(),
                hash_map_inv(&index),
                at < actions.len(),
                before == actions.take(at as int),
                outputs@ == edge_outputs(actions[at as int]),
                forall|file: Seq<char>| #[trigger] index.deep_view().contains_key(file) ==> {
                    ||| index.deep_view()[file] == at && writes(actions[at as int], file)
                    ||| written_at(before, file, index.deep_view()[file] as int)
                        && !texts(outputs@.take(seen.index() as int)).contains(file)
                },
                forall|file: Seq<char>, i: int| 0 <= i < before.len() && writes(#[trigger] before[i], file)
                    ==> #[trigger] index.deep_view().contains_key(file),
                forall|i: int| 0 <= i < seen.index()
                    ==> #[trigger] index.deep_view().contains_key(path_text(outputs@[i])),
        {
            let ghost n = seen.index() as int;
            let ghost old = index.deep_view();
            proof {
                assert(texts(outputs@)[n] == path_text(outputs@[n]));
                assert forall|file: Seq<char>| texts(outputs@.take(n + 1)).contains(file) implies
                    file == path_text(outputs@[n]) || texts(outputs@.take(n)).contains(file) by {
                    let i = choose|i: int| 0 <= i <= n && #[trigger] texts(outputs@.take(n + 1))[i] == file;
                    if i < n {
                        assert(texts(outputs@.take(n))[i] == file);
                    }
                }
            }
            index.insert(path_str(output).to_owned(), at);
            assert(index.deep_view() =~= old.insert(path_text(outputs@[n]), at));
        }
        assert(outputs@.take(outputs@.len() as int) =~= outputs@);
        assert forall|file: Seq<char>| #[trigger] index.deep_view().contains_key(file) implies
            written_at(after, file, index.deep_view()[file] as int) by {
            let i = index.deep_view()[file] as int;
            if written_at(before, file, i) && !writes(actions[at as int], file) {
                assert forall|k: int| i < k < after.len() implies !writes(#[trigger] after[k], file) by {
                    if k < at {
                        assert(after[k] == before[k]);
                    }
                }
            }
        }
        assert forall|file: Seq<char>, i: int| 0 <= i < after.len() && writes(#[trigger] after[i], file)
            implies #[trigger] index.deep_view().contains_key(file) by {
            if i < at {
                assert(before[i] == after[i]);
            } else {
                let o = choose|o: int| 0 <= o < outputs@.len() && #[trigger] texts(outputs@)[o] == file;
                assert(index.deep_view().contains_key(path_text(outputs@[o])));
            }
        }
        assert(indexed(after, index));
    }
    assert(actions.take(actions.len() as int) =~= actions);
    index
}

fn collates(actions: &[BuildAction]) -> (found: bool)
    ensures !found ==> forall|i: int| 0 <= i < actions.len() ==> !(#[trigger] actions@[i] is Collate),
{
    for action in seen: actions
        invariant forall|i: int| 0 <= i < seen.index() ==> !(#[trigger] actions@[i] is Collate),
    {
        if matches!(action, BuildAction::Collate(_)) {
            return true;
        }
    }
    false
}

fn lists_path(paths: &[&Utf8PathBuf], path: &Utf8PathBuf) -> (found: bool)
    ensures found == named(paths@).contains(path_text(*path)),
{
    for one in seen: paths
        invariant forall|i: int| 0 <= i < seen.index() ==> #[trigger] named(paths@)[i] != path_text(*path),
    {
        assert(named(paths@)[seen.index() as int] == path_text(**one));
        if path_str(one) == path_str(path) {
            return true;
        }
    }
    false
}

spec fn lists(files: Seq<String>, file: Seq<char>) -> bool {
    exists|f: int| 0 <= f < files.len() && (#[trigger] files[f])@ == file
}

/// `taken` marks steps that write one of `files`, and `files` lists all
/// that these steps read.  Every cover holds the writers of `files`.
spec fn followed(actions: Seq<BuildAction>, targets: Seq<String>, files: Seq<String>, next: int, taken: Seq<bool>) -> bool {
    &&& taken.len() == actions.len()
    &&& 0 <= next <= files.len()
    &&& targets.is_prefix_of(files)
    &&& forall|f: int, i: int| 0 <= f < next && #[trigger] written_at(actions, files[f]@, i) ==> taken[i]
    &&& forall|i: int, file: Seq<char>| 0 <= i < taken.len() && #[trigger] taken[i] && #[trigger] reads(actions[i], file)
        ==> lists(files, file)
    &&& forall|other: ISet<int>, i: int| #[trigger] covers(actions, targets, other) && 0 <= i < taken.len()
        && #[trigger] taken[i] ==> other.contains(i)
    &&& forall|other: ISet<int>, f: int, i: int| #[trigger] covers(actions, targets, other) && 0 <= f < files.len()
        && #[trigger] written_at(actions, files[f]@, i) ==> other.contains(i)
}

impl BuildGraph {
    /// The dyndep files and then the compiles that Ninja has to build, each in
    /// a run of its own, before it builds `targets`, or by default the
    /// [`default_outputs`](Self::default_outputs).
    ///
    /// # Errors
    /// [`Unlowerable`] when [`lower()`] refuses a step.
    pub fn before_build(&self, targets: Option<Vec<String>>)
        -> (result: Result<(Vec<&Utf8PathBuf>, Vec<&Utf8PathBuf>), Unlowerable>)
        ensures
            result matches Ok((found, compiles)) ==> {
                &&& exists|wanted: Seq<String>| #[trigger] asked(*self, targets, wanted)
                    && found_for(self.actions@, wanted, named(found@))
                &&& named(compiles@) == if targets is Some { interfaces(self.actions@, named(found@)) } else { seq![] }
            },
            result is Err ==> exists|i: int| 0 <= i < self.actions.len()
                && !#[trigger] lowerable(self.dialect, self.actions@[i]),
    {
        let partial = targets.is_some();
        let wanted = if let Some(targets) = targets {
            targets
        } else {
            let mut all = Vec::new();
            for output in seen: &self.default_outputs
                invariant
                    all@.len() == seen.index(),
                    forall|i: int| 0 <= i < all@.len() ==> (#[trigger] all@[i])@ == path_text(self.default_outputs@[i]),
            {
                all.push(path_str(output).to_owned());
            }
            all
        };
        assert(asked(*self, targets, wanted@));
        let found = self.module_tables(wanted)?;
        let compiles = if partial { self.module_interfaces(&found) } else { Vec::new() };
        assert(!partial ==> named(compiles@) =~= seq![]);
        Ok((found, compiles))
    }

    /// The dyndep files of the collations that `targets` reach.  Without
    /// a collation, no step is lowered to find out that there are none.
    fn module_tables(&self, targets: Vec<String>) -> (result: Result<Vec<&Utf8PathBuf>, Unlowerable>)
        ensures
            result matches Ok(found) ==> found_for(self.actions@, targets@, named(found@)),
            result is Err ==> exists|i: int| 0 <= i < self.actions.len()
                && !#[trigger] lowerable(self.dialect, self.actions@[i]),
    {
        let mut found: Vec<&Utf8PathBuf> = Vec::new();
        if !collates(&self.actions) {
            return Ok(found);
        }
        let ghost actions = self.actions@;
        let ghost wanted = targets@;
        let mut steps: Vec<LoweredAction> = Vec::new();
        for action in seen: &self.actions
            invariant
                actions == self.actions@,
                steps@.len() == seen.index(),
                forall|i: int| 0 <= i < steps@.len() ==> lowers(self.dialect, actions[i], #[trigger] steps@[i]),
        {
            steps.push(lower(self.dialect, action)?);
        }
        let writers = writers(&steps, Ghost(actions), Ghost(self.dialect));
        let mut taken = vec![false; steps.len()];
        let mut files = targets;
        let mut next = 0;
        proof {
            assert(vstd::laws_eq::obeys_deep_eq::<String>()) by {
                reveal(vstd::laws_eq::obeys_deep_eq);
            }
        }
        while next < files.len()
            invariant
                vstd::laws_eq::obeys_deep_eq::<String>(),
                lowered(actions, steps@, self.dialect),
                indexed(actions, writers),
                followed(actions, wanted, files@, next as int, taken@),
            decreases usize::MAX - files.len(), files.len() - next,
        {
            broadcast use {
                lemma_hash_map_get_ensures_if_obeys_deep_eq,
                vstd::std_specs::hash::group_hash_axioms,
            };
            let ghost before = files@;
            let ghost marked = taken@;
            let ghost file = files@[next as int]@;
            if let Some(&at) = writers.get(&files[next]) {
                assert(written_at(actions, file, at as int));
                if !taken[at] {
                    taken[at] = true;
                    let step = &steps[at];
                    assert(lowers(self.dialect, actions[at as int], *step));
                    for input in seen: &step.inputs
                        invariant
                            files@.len() == before.len() + seen.index(),
                            before.is_prefix_of(files@),
                            forall|i: int| 0 <= i < seen.index()
                                ==> (#[trigger] files@[before.len() + i])@ == path_text(step.inputs@[i]),
                    {
                        files.push(path_str(input).to_owned());
                    }
                    let ghost first = files@;
                    for input in seen: &step.implicit_inputs
                        invariant
                            files@.len() == first.len() + seen.index(),
                            first.is_prefix_of(files@),
                            forall|i: int| 0 <= i < seen.index()
                                ==> (#[trigger] files@[first.len() + i])@ == path_text(step.implicit_inputs@[i]),
                    {
                        files.push(path_str(input).to_owned());
                    }
                    proof {
                        lemma_step(actions, wanted, before, first, files@, next as int, marked, at as int);
                    }
                    assert(followed(actions, wanted, files@, next as int, taken@));
                }
            }
            proof {
                assert forall|i: int| #[trigger] written_at(actions, file, i) implies taken@[i] by {
                    assert(writes(actions[i], file));
                    assert(writers.deep_view().contains_key(file));
                }
            }
            next += 1;
        }
        let ghost marked = ISet::new(|i: int| 0 <= i < taken.len() && taken@[i]);
        proof {
            lemma_needed(actions, wanted, files@, taken@, marked);
        }
        proof {
            assert(named(found@) =~= seq![]);
            assert(actions.take(0) =~= seq![]);
        }
        for (at, action) in rest: self.actions.iter().enumerate()
            invariant
                actions == self.actions@,
                taken.len() == actions.len(),
                marked == ISet::new(|i: int| 0 <= i < taken.len() && taken@[i]),
                named(found@) == tables(actions.take(rest.index() as int), marked),
        {
            let ghost before = found@;
            assert(actions.take(at + 1).drop_last() =~= actions.take(at as int));
            match action {
                BuildAction::Collate(collate) if taken[at] => {
                    found.push(&collate.dyndep);
                    assert(named(found@)
                        =~= named(before).push(path_text(collate.dyndep)));
                },
                _ => {},
            }
        }
        assert(actions.take(actions.len() as int) =~= actions);
        Ok(found)
    }

    /// The objects of the compiles that write the compiled interfaces of
    /// `tables`, dependencies first.
    fn module_interfaces(&self, tables: &[&Utf8PathBuf]) -> (found: Vec<&Utf8PathBuf>)
        ensures named(found@) == interfaces(self.actions@, named(tables@)),
    {
        let ghost actions = self.actions@;
        let mut found: Vec<&Utf8PathBuf> = Vec::new();
        proof {
            assert(named(found@) =~= seq![]);
            assert(actions.take(0) =~= seq![]);
        }
        for action in rest: &self.actions
            invariant
                actions == self.actions@,
                named(found@) == interfaces(actions.take(rest.index() as int), named(tables@)),
        {
            let ghost before = found@;
            let ghost at = rest.index() as int;
            assert(actions.take(at + 1).drop_last() =~= actions.take(at));
            match action {
                BuildAction::Compile(CompileAction { mode: CompileMode::Object, modules: Some(modules), object, .. })
                    if modules.interface.is_some() && lists_path(tables, &modules.dyndep) => {
                    found.push(object);
                    assert(named(found@) =~= named(before).push(path_text(*object)));
                },
                _ => {},
            }
        }
        assert(actions.take(actions.len() as int) =~= actions);
        found
    }
}

/// The step at `at` writes `before[next]`, and all it reads is now behind
/// `before`.
proof fn lemma_step(
    actions: Seq<BuildAction>, targets: Seq<String>, before: Seq<String>, first: Seq<String>, files: Seq<String>, next: int,
    marked: Seq<bool>, at: int,
)
    requires
        followed(actions, targets, before, next, marked),
        next < before.len(),
        written_at(actions, before[next]@, at),
        before.is_prefix_of(first),
        first.is_prefix_of(files),
        first.len() == before.len() + edge_inputs(actions[at]).len(),
        files.len() == first.len() + edge_implicit_inputs(actions[at]).len(),
        forall|i: int| 0 <= i < edge_inputs(actions[at]).len()
            ==> (#[trigger] first[before.len() + i])@ == path_text(edge_inputs(actions[at])[i]),
        forall|i: int| 0 <= i < edge_implicit_inputs(actions[at]).len()
            ==> (#[trigger] files[first.len() + i])@ == path_text(edge_implicit_inputs(actions[at])[i]),
    ensures
        followed(actions, targets, files, next, marked.update(at, true)),
{
    let taken = marked.update(at, true);
    let (inputs, implicit) = (edge_inputs(actions[at]), edge_implicit_inputs(actions[at]));
    let read = texts(inputs + implicit);
    assert forall|i: int, file: Seq<char>| 0 <= i < taken.len() && #[trigger] taken[i] && #[trigger] reads(actions[i], file)
        implies lists(files, file) by {
        if i == at {
            let k = choose|k: int| 0 <= k < read.len() && #[trigger] read[k] == file;
            if k < inputs.len() {
                assert(first[before.len() + k]@ == file);
                assert(files[before.len() + k]@ == file);
            } else {
                assert(files[first.len() + (k - inputs.len())]@ == file);
            }
        } else {
            assert(marked[i]);
            let f = choose|f: int| 0 <= f < before.len() && (#[trigger] before[f])@ == file;
            assert(files[f]@ == file);
        }
    }
    assert forall|other: ISet<int>, f: int, i: int| #[trigger] covers(actions, targets, other) && 0 <= f < files.len()
        && #[trigger] written_at(actions, files[f]@, i) implies other.contains(i) by {
        if f < before.len() {
            assert(files[f] == before[f]);
        } else {
            assert(other.contains(at));
            let k = f - before.len();
            assert(files[f]@ == read[k]) by {
                if k < inputs.len() {
                    assert(first[before.len() + k] == files[f]);
                } else {
                    assert(files[first.len() + (k - inputs.len())] == files[f]);
                }
            }
            assert(reads(actions[at], files[f]@));
        }
    }
    assert forall|f: int, i: int| 0 <= f < next && #[trigger] written_at(actions, files[f]@, i) implies taken[i] by {
        assert(files[f] == before[f]);
    }
}

proof fn lemma_needed(actions: Seq<BuildAction>, targets: Seq<String>, files: Seq<String>, taken: Seq<bool>, steps: ISet<int>)
    requires
        followed(actions, targets, files, files.len() as int, taken),
        steps == ISet::new(|i: int| 0 <= i < taken.len() && taken[i]),
    ensures
        needed(actions, targets, steps),
{
    assert forall|t: int, i: int| 0 <= t < targets.len() && #[trigger] written_at(actions, targets[t]@, i)
        implies steps.contains(i) by {
        assert(files[t] == targets[t]);
    }
    assert forall|i: int, file: Seq<char>, j: int| #[trigger] steps.contains(i) && 0 <= i < actions.len()
        && reads(actions[i], file) && #[trigger] written_at(actions, file, j) implies steps.contains(j) by {
        assert(taken[i]);
        assert(lists(files, file));
        let f = choose|f: int| 0 <= f < files.len() && (#[trigger] files[f])@ == file;
        assert(written_at(actions, files[f]@, j));
    }
    assert forall|other: ISet<int>| #[trigger] covers(actions, targets, other) implies steps.subset_of(other) by {
        assert forall|i: int| steps.contains(i) implies other.contains(i) by {
            assert(taken[i]);
        }
    }
}

} // verus!
