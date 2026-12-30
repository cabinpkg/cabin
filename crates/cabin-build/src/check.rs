//! Transform a normal build graph into a syntax-check graph for
//! `cabin check`.  Each compile of a selected package becomes a
//! syntax-only check that produces a stamp instead of an object, which
//! `cabin-ninja` lowers via [`cabin_driver::lower()`] and renders
//! through the `c_check` / `cxx_check` rules. C++ module interfaces
//! and header units still compile so importers can read them. Keep
//! their scans and collations across package boundaries, and the
//! precompiled headers still read in binary form. A selected target without scans
//! still checks that its dependencies declare each module name once.

use std::path::PathBuf;

use cabin_core::PackageName;
#[cfg(verus_only)]
use cabin_driver::lower::{compile_lowerable, edge_implicit_inputs, refuses};
#[cfg(verus_only)]
use cabin_driver::products::edge_outputs;
use cabin_driver::{
    BuildAction, CollateAction, CollateUnit, CompileAction, CompileMode, PchUse, path_str,
};
#[cfg(verus_only)]
use cabin_driver::{Dialect, Unlowerable, path_text, same_path};
use camino::Utf8PathBuf;
#[cfg(verus_only)]
use vstd::laws_cmp::obeys_cmp;
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::btree::btree_set_inv;

use crate::PlannedStandardError;
use crate::graph::{BuildGraph, StandardViolation};
#[cfg(verus_only)]
use crate::planner::placed_at;
#[cfg(verus_only)]
pub use crate::trusted::{components, dir_components};
use crate::trusted::{path_from, starts_with};

verus! {

/// Whether `kept` has, in their order, what is kept of the wanted
/// ones among `all`, the `k`th of them from `all[from[k]]` as `checks`
/// has it: each wanted one once, and nothing else.
pub open spec fn kept_from<T>(
    all: Seq<T>,
    wanted: spec_fn(T) -> bool,
    checks: spec_fn(T, T) -> bool,
    kept: Seq<T>,
    from: Seq<int>,
) -> bool {
    &&& from.len() == kept.len()
    &&& forall|k: int|
        0 <= k < kept.len() ==> 0 <= #[trigger] from[k] < all.len() && wanted(all[from[k]])
            && checks(all[from[k]], kept[k])
    &&& forall|j: int, k: int| 0 <= j < k < kept.len() ==> #[trigger] from[j] < #[trigger] from[k]
    &&& forall|i: int| 0 <= i < all.len() && wanted(#[trigger] all[i]) ==> from.contains(i)
}

/// [`kept_from`] goes on when the next of `all` is kept as `next`.
proof fn lemma_kept<T>(
    all: Seq<T>,
    wanted: spec_fn(T) -> bool,
    checks: spec_fn(T, T) -> bool,
    kept: Seq<T>,
    from: Seq<int>,
    done: int,
    next: T,
)
    requires
        0 <= done < all.len(),
        kept_from(all.take(done), wanted, checks, kept, from),
        wanted(all[done]),
        checks(all[done], next),
    ensures
        kept_from(all.take(done + 1), wanted, checks, kept.push(next), from.push(done)),
{
    let more = from.push(done);
    assert forall|i: int|
        0 <= i < done + 1 && wanted(#[trigger] all.take(done + 1)[i]) implies more.contains(i) by {
        if i < done {
            assert(all.take(done)[i] == all[i]);
            let k = choose|k: int| 0 <= k < from.len() && from[k] == i;
            assert(more[k] == i);
        } else {
            assert(more[from.len() as int] == i);
        }
    }
    assert forall|k: int| 0 <= k < kept.len() + 1 implies 0 <= #[trigger] more[k] < done + 1
        && wanted(all.take(done + 1)[more[k]]) && checks(
        all.take(done + 1)[more[k]],
        kept.push(next)[k],
    ) by {
        if k < kept.len() {
            assert(more[k] == from[k]);
            assert(all.take(done)[from[k]] == all[from[k]]);
        }
    }
}

/// [`kept_from`] goes on when the next of `all` is not wanted.
proof fn lemma_dropped<T>(
    all: Seq<T>,
    wanted: spec_fn(T) -> bool,
    checks: spec_fn(T, T) -> bool,
    kept: Seq<T>,
    from: Seq<int>,
    done: int,
)
    requires
        0 <= done < all.len(),
        kept_from(all.take(done), wanted, checks, kept, from),
        !wanted(all[done]),
    ensures
        kept_from(all.take(done + 1), wanted, checks, kept, from),
{
    assert forall|i: int|
        0 <= i < done + 1 && wanted(#[trigger] all.take(done + 1)[i]) implies from.contains(i) by {
        assert(all.take(done)[i] == all[i]);
    }
    assert forall|k: int| 0 <= k < kept.len() implies 0 <= #[trigger] from[k] < done + 1 && wanted(
        all.take(done + 1)[from[k]],
    ) && checks(all.take(done + 1)[from[k]], kept[k]) by {
        assert(all.take(done)[from[k]] == all[from[k]]);
    }
}

/// Being kept as it is.
pub open spec fn same<T>() -> spec_fn(T, T) -> bool {
    |one: T, kept: T| kept == one
}

/// What is kept as it is of `some`, themselves kept as they are of
/// `all`, is kept as it is of `all`.
proof fn lemma_kept_of_kept<T>(
    all: Seq<T>,
    first: spec_fn(T) -> bool,
    some: Seq<T>,
    from: Seq<int>,
    wanted: spec_fn(T) -> bool,
    kept: Seq<T>,
    of: Seq<int>,
)
    requires
        kept_from(all, first, same(), some, from),
        kept_from(some, wanted, same(), kept, of),
        forall|one: T| #[trigger] wanted(one) ==> first(one),
    ensures
        kept_from(all, wanted, same(), kept, Seq::new(kept.len(), |k: int| from[of[k]])),
{
    let through = Seq::new(kept.len(), |k: int| from[of[k]]);
    assert forall|k: int| 0 <= k < kept.len() implies 0 <= #[trigger] through[k] < all.len()
        && wanted(all[through[k]]) && same()(all[through[k]], kept[k]) by {
        assert(some[of[k]] == all[from[of[k]]]);
    }
    assert forall|j: int, k: int| 0 <= j < k < kept.len() implies #[trigger] through[j]
        < #[trigger] through[k] by {
        assert(of[j] < of[k]);
    }
    assert forall|i: int| 0 <= i < all.len() && wanted(#[trigger] all[i]) implies through.contains(
        i,
    ) by {
        let m = choose|m: int| 0 <= m < from.len() && from[m] == i;
        assert(some[m] == all[i]);
        let k = choose|k: int| 0 <= k < of.len() && of[k] == m;
        assert(through[k] == i);
    }
}

/// A compile that writes a header unit or named module interface,
/// or the scan of a named interface.
pub open spec fn of_interface(compile: CompileAction) -> bool {
    compile.mode is HeaderUnit || (compile.modules matches Some(modules) && modules.interface is Some)
}

/// A check keeps the original command for interfaces and scans.
pub open spec fn stays(compile: CompileAction) -> bool {
    of_interface(compile) || compile.mode is Scan
}

/// An object's path begins with all components of some selected
/// package directory. A sibling whose name extends that directory's
/// last component is outside it. See [`into_check_graph`] for the
/// restriction on the supplied directories.
pub open spec fn selected(object: Utf8PathBuf, dirs: Seq<PathBuf>) -> bool {
    exists|i: int| 0 <= i < dirs.len() &&
        dir_components(#[trigger] dirs[i]).is_prefix_of(components(path_text(object)))
}

fn is_selected(object: &Utf8PathBuf, dirs: &[PathBuf]) -> (chosen: bool)
    ensures
        chosen == selected(*object, dirs@),
{
    for dir in iter: dirs
        invariant
            forall|i: int| 0 <= i < iter.index() ==>
                !dir_components(#[trigger] dirs@[i]).is_prefix_of(components(path_text(*object))),
    {
        if starts_with(object, dir) {
            return true;
        }
    }
    false
}

/// A check keeps the selected packages' compiles and the interface
/// producers and scans that their imports may need in other packages.
pub open spec fn wanted_compile(compile: CompileAction, dirs: Seq<PathBuf>) -> bool {
    of_interface(compile) || selected(compile.object, dirs)
}

/// The precompiled header `compile` is checked with: the header
/// itself in place of its binary form, unless the compile is modular.
pub open spec fn checked_pch(compile: CompileAction) -> Option<PchUse> {
    match (compile.modules, compile.pch) {
        (None, Some(PchUse::Binary(pch))) => Some(PchUse::Text(pch.header)),
        _ => compile.pch,
    }
}

/// Whether `check` is the syntax check of `compile`: the same compile
/// but for its description, which names the object, the mode, whose
/// stamp is the object's path with `.check` after it, and the
/// precompiled header.
pub open spec fn check_of(compile: CompileAction, check: CompileAction) -> bool {
    &&& match check.mode {
        CompileMode::SyntaxOnly { stamp } => path_text(stamp) == path_text(compile.object)
            + ".check"@,
        _ => false,
    }
    &&& check.pch == checked_pch(compile)
    &&& check.description@ == "CHECK "@ + path_text(compile.object)
    &&& check == CompileAction {
        mode: check.mode,
        pch: check.pch,
        description: check.description,
        ..compile
    }
}

/// Whether a check that wants `compile` runs `kept` for it.
pub open spec fn checks_compile(compile: CompileAction, kept: CompileAction) -> bool {
    if stays(compile) {
        kept == compile
    } else {
        check_of(compile, kept)
    }
}

/// What a check builds by default of a compile it runs as `kept`: the
/// object of one that stays and makes an object, the stamp of a
/// syntax check.
pub open spec fn default_of(compile: CompileAction, kept: CompileAction) -> Option<Utf8PathBuf> {
    if stays(compile) {
        if compile.mode is Object {
            Some(compile.object)
        } else {
            None
        }
    } else {
        match kept.mode {
            CompileMode::SyntaxOnly { stamp } => Some(stamp),
            _ => None,
        }
    }
}

/// Stamp file `cabin stamp` writes after a successful syntax check.  Lives
/// beside the object the normal build would have produced, so Ninja
/// creates the same parent directory and the retained depfile write
/// lands in an existing directory.
fn check_stamp_path(object: &Utf8PathBuf) -> (stamp: Utf8PathBuf)
    ensures
        path_text(stamp) == path_text(*object) + ".check"@,
{
    let mut text = path_str(object).to_owned();
    text.push_str(".check");
    path_from(text)
}

/// What Ninja prints for the check of the source `object` is made from.
fn check_description(object: &Utf8PathBuf) -> (description: String)
    ensures
        description@ == "CHECK "@ + path_text(*object),
{
    let mut description = "CHECK ".to_owned();
    description.push_str(path_str(object));
    description
}

/// What a check runs for `compile`, which is no precompile, and what
/// it builds by default of it.
fn check_compile(compile: CompileAction, dirs: &[PathBuf]) -> (kept: Option<
    (CompileAction, Option<Utf8PathBuf>),
>)
    ensures
        match kept {
            Some((kept, default)) => {
                &&& wanted_compile(compile, dirs@)
                &&& checks_compile(compile, kept)
                &&& default == default_of(compile, kept)
            },
            None => !wanted_compile(compile, dirs@),
        },
{
    // A check of a source that imports a module reads the module's
    // compiled interface, which only the real compile of its
    // source writes, whichever package it is in.
    let interface = matches!(compile.mode, CompileMode::HeaderUnit { .. }) || match &compile.modules {
        Some(modules) => modules.interface.is_some(),
        None => false,
    };
    if !interface && !is_selected(&compile.object, dirs) {
        return None;
    }
    if interface || matches!(compile.mode, CompileMode::Scan { .. }) {
        // A dependency's too: Ninja learns which compile writes a
        // compiled interface only from a compile it was asked for.
        let default = match &compile.mode {
            CompileMode::Object => Some(compile.object.clone()),
            _ => None,
        };
        return Some((compile, default));
    }
    let mut check = compile;
    let stamp = check_stamp_path(&check.object);
    let default = stamp.clone();
    check.description = check_description(&check.object);
    check.mode = CompileMode::SyntaxOnly { stamp };
    // A check reads the header itself rather than build what it
    // does not otherwise need.  A modular compile keeps the
    // precompiled form: Clang reads a module's interface with the
    // same flags it was compiled with.
    let text = match (&check.modules, &check.pch) {
        (None, Some(PchUse::Binary(pch))) => Some(pch.header.clone()),
        _ => None,
    };
    if let Some(header) = text {
        check.pch = Some(PchUse::Text(header));
    }
    Some((check, Some(default)))
}

/// Whether a check's collation keeps `unit`: it writes a compiled
/// module interface, or its output is under a selected directory.
pub open spec fn wanted_unit(unit: CollateUnit, dirs: Seq<PathBuf>) -> bool {
    unit.interface is Some || selected(unit.output, dirs)
}

/// [`wanted_unit`] for `dirs`.
pub open spec fn wants_unit(dirs: Seq<PathBuf>) -> spec_fn(CollateUnit) -> bool {
    |unit: CollateUnit| wanted_unit(unit, dirs)
}

/// Whether `kept` is `unit` as a check's collation has it: itself
/// when it writes a compiled module interface, and otherwise with the
/// stamp of its check for its output.
pub open spec fn checks_unit() -> spec_fn(CollateUnit, CollateUnit) -> bool {
    |unit: CollateUnit, kept: CollateUnit|
        if unit.interface is Some {
            kept == unit
        } else {
            &&& kept == CollateUnit { output: kept.output, ..unit }
            &&& path_text(kept.output) == path_text(unit.output) + ".check"@
        }
}

/// Whether `kept` are the units a check's collation has of `units`:
/// the wanted ones, each as [`checks_unit`] has it, in their order.
pub open spec fn units_checked(
    units: Seq<CollateUnit>,
    dirs: Seq<PathBuf>,
    kept: Seq<CollateUnit>,
) -> bool {
    &&& exists|from: Seq<int>| kept_from(units, wants_unit(dirs), checks_unit(), kept, from)
    &&& kept.len() > 0 <==> exists|u: int|
        0 <= u < units.len() && wanted_unit(#[trigger] units[u], dirs)
}

/// The units of a collation that a check keeps: what its target's
/// kept compiles need, and nothing of those a check drops.  Ninja
/// refuses a dyndep file that names an edge the build does not have.
fn check_units(units: Vec<CollateUnit>, dirs: &[PathBuf]) -> (kept: Vec<CollateUnit>)
    ensures
        units_checked(units@, dirs@, kept@),
{
    let ghost all = units@;
    let ghost mut from = Seq::<int>::empty();
    let mut kept = Vec::new();
    assert(kept_from(all.take(0), wants_unit(dirs@), checks_unit(), kept@, from));
    for unit in rest: units
        invariant
            rest.seq() == all,
            kept_from(all.take(rest.index()), wants_unit(dirs@), checks_unit(), kept@, from),
    {
        let ghost done = rest.index();
        if unit.interface.is_some() {
            proof {
                lemma_kept(all, wants_unit(dirs@), checks_unit(), kept@, from, done, unit);
                from = from.push(done);
            }
            kept.push(unit);
        } else if is_selected(&unit.output, dirs) {
            let mut stamped = unit;
            stamped.output = check_stamp_path(&stamped.output);
            proof {
                lemma_kept(all, wants_unit(dirs@), checks_unit(), kept@, from, done, stamped);
                from = from.push(done);
            }
            kept.push(stamped);
        } else {
            proof {
                lemma_dropped(all, wants_unit(dirs@), checks_unit(), kept@, from, done);
            };
        }
    }
    proof {
        assert(all.take(all.len() as int) =~= all);
        if kept@.len() > 0 {
            assert(wanted_unit(all[from[0]], dirs@));
        }
        if exists|u: int| 0 <= u < all.len() && wanted_unit(#[trigger] all[u], dirs@) {
            let u = choose|u: int| 0 <= u < all.len() && wanted_unit(#[trigger] all[u], dirs@);
            assert(from.contains(u));
        }
    }
    kept
}

pub open spec fn is_precompile() -> spec_fn(BuildAction) -> bool {
    |action: BuildAction|
        action matches BuildAction::Compile(compile) && compile.mode is Precompile
}

/// Whether a check has something to run for `action`, which is no
/// precompile. A collation can also be needed solely to detect a
/// second declaration of a module among a selected target's dependencies.
pub open spec fn wants(dirs: Seq<PathBuf>) -> spec_fn(BuildAction) -> bool {
    |action: BuildAction|
        match action {
            BuildAction::Compile(compile) => !(compile.mode is Precompile) && wanted_compile(
                compile,
                dirs,
            ),
            BuildAction::Collate(collate) => {
                ||| collate.dependencies@.len() > 1 && selected(collate.dyndep, dirs)
                ||| exists|u: int| 0 <= u < collate.units@.len()
                    && wanted_unit(#[trigger] collate.units@[u], dirs)
            },
            _ => false,
        }
}

/// Whether a check that wants `action` runs `kept` for it: the compile
/// as [`checks_compile`] has it, the collation with the units
/// [`units_checked`] keeps.
pub open spec fn checks(dirs: Seq<PathBuf>) -> spec_fn(BuildAction, BuildAction) -> bool {
    |action: BuildAction, kept: BuildAction|
        match (action, kept) {
            (BuildAction::Compile(compile), BuildAction::Compile(kept)) => checks_compile(
                compile,
                kept,
            ),
            (BuildAction::Collate(collate), BuildAction::Collate(kept)) => {
                &&& kept == CollateAction { units: kept.units, ..collate }
                &&& units_checked(collate.units@, dirs, kept.units@)
            },
            _ => false,
        }
}

/// The precompiled header `action` reads in its binary form, if it is
/// a compile that reads one.
pub open spec fn binary_of(action: BuildAction) -> Option<Utf8PathBuf> {
    match action {
        BuildAction::Compile(compile) => match compile.pch {
            Some(PchUse::Binary(pch)) => Some(pch.artifact),
            _ => None,
        },
        _ => None,
    }
}

fn binary(action: &BuildAction) -> (artifact: Option<&Utf8PathBuf>)
    ensures
        match artifact {
            Some(artifact) => binary_of(*action) == Some(*artifact),
            None => binary_of(*action) is None,
        },
{
    match action {
        BuildAction::Compile(compile) => match &compile.pch {
            Some(PchUse::Binary(pch)) => Some(&pch.artifact),
            _ => None,
        },
        _ => None,
    }
}

/// Whether one of `kept` reads the precompiled header `artifact` in
/// its binary form.
pub open spec fn read_by(kept: Seq<BuildAction>, artifact: Utf8PathBuf) -> bool {
    exists|k: int|
        0 <= k < kept.len() && (#[trigger] binary_of(kept[k]) matches Some(read) && same_path(
            read,
            artifact,
        ))
}

/// Whether `action` is a precompile whose header one of `kept` reads
/// in its binary form.
pub open spec fn precompiles_for(kept: Seq<BuildAction>) -> spec_fn(BuildAction) -> bool {
    |action: BuildAction|
        action matches BuildAction::Compile(compile) && compile.mode matches CompileMode::Precompile(
            pch,
        ) && read_by(kept, pch.artifact)
}

/// What a check builds by default of `action`, which it runs as
/// `kept`. No compile requests a collation without scans.
pub open spec fn default_for(action: BuildAction, kept: BuildAction) -> Option<Utf8PathBuf> {
    match (action, kept) {
        (BuildAction::Compile(compile), BuildAction::Compile(kept)) => default_of(compile, kept),
        (BuildAction::Collate(_), BuildAction::Collate(kept)) if kept.units@.len() == 0 =>
            Some(kept.dyndep),
        _ => None,
    }
}

/// What a check builds by default of what it runs as `kept`, the
/// `k`th of them for `actions[from[k]]`: each [`default_for`], in
/// that order.
pub open spec fn defaults_of(
    actions: Seq<BuildAction>,
    kept: Seq<BuildAction>,
    from: Seq<int>,
) -> Seq<Utf8PathBuf>
    decreases kept.len(),
{
    if kept.len() == 0 || from.len() == 0 {
        Seq::empty()
    } else {
        let before = defaults_of(actions, kept.drop_last(), from.drop_last());
        match default_for(actions[from.last()], kept.last()) {
            Some(default) => before.push(default),
            None => before,
        }
    }
}

/// [`defaults_of`] with `actions[done]` run as `next` after `kept`.
proof fn lemma_default(
    actions: Seq<BuildAction>,
    kept: Seq<BuildAction>,
    from: Seq<int>,
    done: int,
    next: BuildAction,
)
    ensures
        defaults_of(actions, kept.push(next), from.push(done)) == match default_for(
            actions[done],
            next,
        ) {
            Some(default) => defaults_of(actions, kept, from).push(default),
            None => defaults_of(actions, kept, from),
        },
{
    assert(kept.push(next).drop_last() =~= kept);
    assert(from.push(done).drop_last() =~= from);
}

/// Each [`default_for`] is one of [`defaults_of`].
proof fn lemma_defaults(actions: Seq<BuildAction>, kept: Seq<BuildAction>, from: Seq<int>)
    requires
        from.len() == kept.len(),
    ensures
        forall|k: int|
            0 <= k < kept.len() ==> (#[trigger] default_for(actions[from[k]], kept[k]) matches Some(
                default,
            ) ==> defaults_of(actions, kept, from).contains(default)),
    decreases kept.len(),
{
    if kept.len() > 0 {
        let fewer = kept.drop_last();
        let of = from.drop_last();
        let before = defaults_of(actions, fewer, of);
        let all = defaults_of(actions, kept, from);
        lemma_defaults(actions, fewer, of);
        assert forall|k: int| 0 <= k < kept.len() implies (#[trigger] default_for(
            actions[from[k]],
            kept[k],
        ) matches Some(default) ==> all.contains(default)) by {
            if let Some(built) = default_for(actions[from[k]], kept[k]) {
                if k < kept.len() - 1 {
                    assert(default_for(actions[of[k]], fewer[k]) == Some(built));
                    let d = choose|d: int| 0 <= d < before.len() && before[d] == built;
                    assert(all[d] == built);
                } else {
                    assert(all[before.len() as int] == built);
                }
            }
        }
    }
}

/// Whether `check` and `defaults` are the actions and the default
/// outputs of a check of the build that has `actions`, for the
/// packages built under `dirs`.  The first `run` of `check` are, in
/// their order, what the check runs of each action it [`wants`], as
/// [`checks`] has it; the rest are, in their order, the precompiles
/// among `actions` whose header one of those reads in its binary
/// form.  So a check assembles, archives and links nothing.  `defaults`
/// are, in the order of the actions they come of, what it builds by
/// default: [`defaults_of`].
pub open spec fn checked(
    actions: Seq<BuildAction>,
    dirs: Seq<PathBuf>,
    check: Seq<BuildAction>,
    defaults: Seq<Utf8PathBuf>,
) -> bool {
    exists|run: int, from: Seq<int>, precompiled: Seq<int>|
        {
            &&& 0 <= run <= check.len()
            &&& #[trigger] kept_from(actions, wants(dirs), checks(dirs), check.take(run), from)
            &&& defaults == defaults_of(actions, check.take(run), from)
            &&& #[trigger] kept_from(
                actions,
                precompiles_for(check.take(run)),
                same(),
                check.skip(run),
                precompiled,
            )
        }
}

/// A module table a collation has as an implicit input.
pub open spec fn reads_table(actions: Seq<BuildAction>, table: Utf8PathBuf) -> bool {
    exists|k: int| 0 <= k < actions.len() && #[trigger] actions[k] is Collate
        && edge_implicit_inputs(actions[k]).contains(table)
}

/// The planner publishes a table to dependents only for a target
/// declaring a module. Such a collation has an interface unit.
pub open spec fn writes_table(actions: Seq<BuildAction>, table: Utf8PathBuf) -> bool {
    exists|k: int| 0 <= k < actions.len() && (#[trigger] actions[k] matches
        BuildAction::Collate(c) && c.table == table && edge_outputs(actions[k]).contains(table)
        && exists|u: int| 0 <= u < c.units@.len() && (#[trigger] c.units@[u]).interface is Some)
}

/// A check introduces no new reason for the driver to refuse a
/// compile. Switching to a textual header can remove a refusal.
pub open spec fn lowering_from(
    actions: Seq<BuildAction>, kept: CompileAction,
) -> bool {
    exists|i: int| 0 <= i < actions.len() && (#[trigger] actions[i] matches
        BuildAction::Compile(original) && {
            &&& if original.mode is Precompile { kept == original } else {
                checks_compile(original, kept)
            }
            &&& forall|d: Dialect| compile_lowerable(d, original)
                ==> #[trigger] compile_lowerable(d, kept)
            &&& forall|r: Unlowerable, d: Dialect| #[trigger] refuses(r, d, kept)
                ==> refuses(r, d, original)
        })
}

proof fn lemma_lowering(
    actions: Seq<BuildAction>, dirs: Seq<PathBuf>, check: Seq<BuildAction>,
    n: int, from: Seq<int>, extra: Seq<int>,
)
    requires
        0 <= n <= check.len(),
        kept_from(actions, wants(dirs), checks(dirs), check.take(n), from),
        kept_from(actions, precompiles_for(check.take(n)), same(), check.skip(n), extra),
    ensures
        forall|c: CompileAction| #[trigger] check.contains(BuildAction::Compile(c))
            ==> lowering_from(actions, c),
{
    assert forall|c: CompileAction| #[trigger] check.contains(BuildAction::Compile(c))
        implies lowering_from(actions, c) by {
        let k = choose|k: int| 0 <= k < check.len() && check[k] == BuildAction::Compile(c);
        if k < n {
            assert(check.take(n)[k] == check[k]);
            assert(wants(dirs)(actions[from[k]]));
            assert(checks(dirs)(actions[from[k]], check[k]));
        } else {
            assert(check.skip(n)[k - n] == check[k]);
            assert(precompiles_for(check.take(n))(actions[extra[k - n]]));
            assert(actions[extra[k - n]] == check[k]);
        }
    }
}

/// A check introduces no new module-table read, and keeps every
/// interface table's producer, including in unselected dependencies.
proof fn lemma_tables(
    actions: Seq<BuildAction>, dirs: Seq<PathBuf>, check: Seq<BuildAction>,
    n: int, from: Seq<int>, extra: Seq<int>,
)
    requires
        0 <= n <= check.len(),
        kept_from(actions, wants(dirs), checks(dirs), check.take(n), from),
        kept_from(actions, precompiles_for(check.take(n)), same(), check.skip(n), extra),
    ensures
        forall|t: Utf8PathBuf| #[trigger] reads_table(check, t) ==> reads_table(actions, t),
        forall|t: Utf8PathBuf| #[trigger] writes_table(actions, t) ==> writes_table(check, t),
{
    assert forall|t: Utf8PathBuf| #[trigger] reads_table(check, t)
        implies reads_table(actions, t) by {
        let k = choose|k: int| 0 <= k < check.len() && #[trigger] check[k] is Collate
            && edge_implicit_inputs(check[k]).contains(t);
        if k < n {
            assert(check.take(n)[k] == check[k]);
            assert(checks(dirs)(actions[from[k]], check[k]));
            assert(edge_implicit_inputs(actions[from[k]]) == edge_implicit_inputs(check[k]));
        } else {
            assert(check.skip(n)[k - n] == check[k]);
            assert(precompiles_for(check.take(n))(actions[extra[k - n]]));
        }
    }
    assert forall|t: Utf8PathBuf| #[trigger] writes_table(actions, t)
        implies writes_table(check, t) by {
        let i = choose|i: int| 0 <= i < actions.len() && (#[trigger] actions[i] matches
            BuildAction::Collate(c) && c.table == t && edge_outputs(actions[i]).contains(t)
            && exists|u: int| 0 <= u < c.units@.len() && (#[trigger] c.units@[u]).interface is Some);
        let c = choose|c: CollateAction| actions[i] == BuildAction::Collate(c);
        let u = choose|u: int| 0 <= u < c.units@.len() && (#[trigger] c.units@[u]).interface is Some;
        assert(wanted_unit(c.units@[u], dirs));
        assert(wants(dirs)(actions[i]));
        let k = choose|k: int| 0 <= k < from.len() && from[k] == i;
        assert(check.take(n)[k] == check[k]);
        assert(checks(dirs)(actions[from[k]], check[k]));
        let kept = choose|c: CollateAction| check[k] == BuildAction::Collate(c);
        let units = choose|units: Seq<int>| kept_from(
            c.units@, wants_unit(dirs), checks_unit(), kept.units@, units,
        );
        let j = choose|j: int| 0 <= j < units.len() && units[j] == u;
        assert(kept.units@[j] == c.units@[u]);
        assert(edge_outputs(check[k])[1] == t);
    }
}

/// Without a scan, no compile requests this target's duplicate
/// declaration check. It must run by default.
pub open spec fn checks_declarations(
    actions: Seq<BuildAction>,
    dirs: Seq<PathBuf>,
    defaults: Seq<Utf8PathBuf>,
) -> bool {
    forall|c: CollateAction| #[trigger] actions.contains(BuildAction::Collate(c))
        && c.units@.len() == 0 && c.dependencies@.len() > 1 && selected(c.dyndep, dirs)
        ==> defaults.contains(c.dyndep)
}

fn check_collate(collate: CollateAction, dirs: &[PathBuf]) -> (kept: Option<CollateAction>)
    ensures
        match kept {
            Some(kept) => wants(dirs@)(BuildAction::Collate(collate)) && checks(dirs@)(
                BuildAction::Collate(collate),
                BuildAction::Collate(kept),
            ),
            None => !wants(dirs@)(BuildAction::Collate(collate)),
        },
{
    let mut kept = collate;
    let units = check_units(kept.units, dirs);
    if units.is_empty() && !(kept.dependencies.len() > 1 && is_selected(&kept.dyndep, dirs)) {
        return None;
    }
    kept.units = units;
    Some(kept)
}

/// Whether one of `read` is the path `artifact`.
pub open spec fn listed(read: Seq<Utf8PathBuf>, artifact: Utf8PathBuf) -> bool {
    exists|r: int| 0 <= r < read.len() && same_path(#[trigger] read[r], artifact)
}

/// The precompiled headers the compiles among `kept` read in their
/// binary form.
fn read_artifacts(kept: &[BuildAction]) -> (read: Vec<Utf8PathBuf>)
    ensures
        forall|artifact: Utf8PathBuf| #[trigger] read_by(kept@, artifact) <==> listed(read@, artifact),
{
    let mut read = Vec::new();
    let mut k = 0;
    while k < kept.len()
        invariant
            k <= kept.len(),
            forall|r: int|
                0 <= r < read@.len() ==> exists|j: int|
                    0 <= j < k && #[trigger] binary_of(kept@[j]) == Some(#[trigger] read@[r]),
            forall|j: int|
                0 <= j < k ==> (#[trigger] binary_of(kept@[j]) matches Some(artifact)
                    ==> read@.contains(artifact)),
        decreases kept.len() - k,
    {
        if let Some(artifact) = binary(&kept[k]) {
            let ghost before = read@;
            read.push(artifact.clone());
            proof {
                assert forall|j: int| 0 <= j < k + 1 implies (#[trigger] binary_of(
                    kept@[j],
                ) matches Some(artifact) ==> read@.contains(artifact)) by {
                    if let Some(artifact) = binary_of(kept@[j]) {
                        if j < k {
                            let r = choose|r: int| 0 <= r < before.len() && before[r] == artifact;
                            assert(read@[r] == artifact);
                        } else {
                            assert(read@[before.len() as int] == artifact);
                        }
                    }
                }
                assert forall|r: int| 0 <= r < read@.len() implies exists|j: int|
                    0 <= j < k + 1 && #[trigger] binary_of(kept@[j]) == Some(#[trigger] read@[r]) by {
                    if r < before.len() {
                        let j = choose|j: int|
                            0 <= j < k && #[trigger] binary_of(kept@[j]) == Some(before[r]);
                        assert(binary_of(kept@[j]) == Some(read@[r]));
                    } else {
                        assert(binary_of(kept@[k as int]) == Some(read@[r]));
                    }
                }
            };
        }
        k += 1;
    }
    proof {
        assert forall|artifact: Utf8PathBuf| #[trigger] read_by(kept@, artifact) <==> listed(
            read@,
            artifact,
        ) by {
            if read_by(kept@, artifact) {
                let j = choose|j: int|
                    0 <= j < kept@.len() && (#[trigger] binary_of(kept@[j]) matches Some(read)
                        && same_path(read, artifact));
                let one = binary_of(kept@[j]).unwrap();
                let r = choose|r: int| 0 <= r < read@.len() && read@[r] == one;
                assert(same_path(read@[r], artifact));
            }
            if listed(read@, artifact) {
                let r = choose|r: int| 0 <= r < read@.len() && same_path(#[trigger] read@[r], artifact);
                let j = choose|j: int|
                    0 <= j < kept@.len() && #[trigger] binary_of(kept@[j]) == Some(read@[r]);
                assert(binary_of(kept@[j]) matches Some(read) && same_path(read, artifact));
            }
        }
    }
    read
}

fn is_listed(read: &[Utf8PathBuf], artifact: &Utf8PathBuf) -> (found: bool)
    ensures
        found == listed(read@, *artifact),
{
    let mut r = 0;
    while r < read.len()
        invariant
            r <= read.len(),
            forall|q: int| 0 <= q < r ==> !same_path(#[trigger] read@[q], *artifact),
        decreases read.len() - r,
    {
        if read[r] == *artifact {
            return true;
        }
        r += 1;
    }
    false
}

/// The actions and the default outputs of the check of a build that
/// has `actions`, for the packages built under `dirs`: [`checked`].
fn check_actions(actions: Vec<BuildAction>, dirs: &[PathBuf]) -> (check: (
    Vec<BuildAction>,
    Vec<Utf8PathBuf>,
))
    ensures
        checked(actions@, dirs@, check.0@, check.1@),
        checks_sources(actions@, dirs@, check.0@, check.1@),
        checks_target_sources(actions@, dirs@, check.0@, check.1@),
        checks_declarations(actions@, dirs@, check.1@),
        forall|c: CompileAction| #[trigger] check.0@.contains(BuildAction::Compile(c))
            ==> lowering_from(actions@, c),
        forall|t: Utf8PathBuf| #[trigger] reads_table(check.0@, t) ==> reads_table(actions@, t),
        forall|t: Utf8PathBuf| #[trigger] writes_table(actions@, t) ==> writes_table(check.0@, t),
{
    let ghost all = actions@;
    let ghost mut from = Seq::<int>::empty();
    let ghost mut precompiled = Seq::<int>::empty();
    let mut kept = Vec::new();
    let mut defaults = Vec::new();
    let mut precompiles = Vec::new();
    assert(kept_from(all.take(0), wants(dirs@), checks(dirs@), kept@, from));
    assert(kept_from(all.take(0), is_precompile(), same(), precompiles@, precompiled));
    for action in rest: actions
        invariant
            rest.seq() == all,
            kept_from(all.take(rest.index()), wants(dirs@), checks(dirs@), kept@, from),
            defaults@ == defaults_of(all, kept@, from),
            kept_from(all.take(rest.index()), is_precompile(), same(), precompiles@, precompiled),
    {
        let ghost done = rest.index();
        match action {
            BuildAction::Compile(compile) => {
                if matches!(compile.mode, CompileMode::Precompile(_)) {
                    proof {
                        lemma_dropped(all, wants(dirs@), checks(dirs@), kept@, from, done);
                        lemma_kept(all, is_precompile(), same(), precompiles@, precompiled, done, all[done]);
                        precompiled = precompiled.push(done);
                    }
                    precompiles.push(BuildAction::Compile(compile));
                } else {
                    proof {
                        lemma_dropped(all, is_precompile(), same(), precompiles@, precompiled, done);
                    }
                    if let Some((check, default)) = check_compile(compile, dirs) {
                        let check = BuildAction::Compile(check);
                        proof {
                            lemma_kept(all, wants(dirs@), checks(dirs@), kept@, from, done, check);
                            lemma_default(all, kept@, from, done, check);
                            from = from.push(done);
                        }
                        kept.push(check);
                        if let Some(default) = default {
                            defaults.push(default);
                        }
                    } else {
                        proof {
                            lemma_dropped(all, wants(dirs@), checks(dirs@), kept@, from, done);
                        };
                    }
                }
            },
            BuildAction::Collate(collate) => {
                proof {
                    lemma_dropped(all, is_precompile(), same(), precompiles@, precompiled, done);
                }
                if let Some(collate) = check_collate(collate, dirs) {
                    if collate.units.is_empty() {
                        defaults.push(collate.dyndep.clone());
                    }
                    let collate = BuildAction::Collate(collate);
                    proof {
                        lemma_kept(all, wants(dirs@), checks(dirs@), kept@, from, done, collate);
                        lemma_default(all, kept@, from, done, collate);
                        from = from.push(done);
                    }
                    kept.push(collate);
                } else {
                    proof {
                        lemma_dropped(all, wants(dirs@), checks(dirs@), kept@, from, done);
                    };
                }
            },
            _ => proof {
                lemma_dropped(all, wants(dirs@), checks(dirs@), kept@, from, done);
                lemma_dropped(all, is_precompile(), same(), precompiles@, precompiled, done);
            },
        }
    }
    // The precompiles that the compiles kept still read.
    let ghost run = kept@;
    let ghost some = precompiles@;
    let ghost mut of = Seq::<int>::empty();
    let read = read_artifacts(kept.as_slice());
    proof {
        assert(all.take(all.len() as int) =~= all);
        assert(kept@.skip(run.len() as int) =~= Seq::<BuildAction>::empty());
        assert(kept_from(some.take(0), precompiles_for(run), same(), kept@.skip(run.len() as int), of));
    }
    for precompile in rest: precompiles
        invariant
            rest.seq() == some,
            run.len() <= kept@.len(),
            kept@.take(run.len() as int) == run,
            kept_from(
                some.take(rest.index()),
                precompiles_for(run),
                same(),
                kept@.skip(run.len() as int),
                of,
            ),
            forall|artifact: Utf8PathBuf| #[trigger] read_by(run, artifact) <==> listed(read@, artifact),
    {
        let ghost done = rest.index();
        let ghost before = kept@;
        let wanted = match &precompile {
            BuildAction::Compile(compile) => match &compile.mode {
                CompileMode::Precompile(pch) => is_listed(read.as_slice(), &pch.artifact),
                _ => false,
            },
            _ => false,
        };
        if wanted {
            proof {
                lemma_kept(
                    some,
                    precompiles_for(run),
                    same(),
                    before.skip(run.len() as int),
                    of,
                    done,
                    precompile,
                );
                of = of.push(done);
            }
            kept.push(precompile);
            proof {
                assert(kept@.skip(run.len() as int) =~= before.skip(run.len() as int).push(precompile));
                assert(kept@.take(run.len() as int) =~= before.take(run.len() as int));
            };
        } else {
            proof {
                lemma_dropped(some, precompiles_for(run), same(), before.skip(run.len() as int), of, done);
            };
        }
    }
    proof {
        assert(some.take(some.len() as int) =~= some);
        lemma_kept_of_kept(
            all,
            is_precompile(),
            some,
            precompiled,
            precompiles_for(run),
            kept@.skip(run.len() as int),
            of,
        );
        let n = run.len() as int;
        let through = Seq::new(kept@.skip(n).len(), |k: int| precompiled[of[k]]);
        assert(kept_from(all, wants(dirs@), checks(dirs@), kept@.take(n), from));
        assert(kept_from(all, precompiles_for(kept@.take(n)), same(), kept@.skip(n), through));
        assert(checked(all, dirs@, kept@, defaults@));
        lemma_tables(all, dirs@, kept@, n, from, through);
        lemma_lowering(all, dirs@, kept@, n, from, through);
        lemma_defaults(all, run, from);
        assert forall|c: CollateAction| #[trigger] all.contains(BuildAction::Collate(c))
            && c.units@.len() == 0 && c.dependencies@.len() > 1 && selected(c.dyndep, dirs@)
            implies defaults@.contains(c.dyndep) by {
            let i = choose|i: int| 0 <= i < all.len() && all[i] == BuildAction::Collate(c);
            assert(wants(dirs@)(all[i]));
            let k = choose|k: int| 0 <= k < from.len() && from[k] == i;
            assert(checks(dirs@)(all[from[k]], run[k]));
            assert(default_for(all[from[k]], run[k]) == Some(c.dyndep));
        }
        assert forall|source: Utf8PathBuf, end: int, action: int, input: int|
            0 <= end <= all.len() && #[trigger] placed_at(source, all.take(end), action, input)
            implies (all[action] matches BuildAction::Compile(compile) ==>
                (wanted_compile(compile, dirs@) ==>
                exists|k: int| #[trigger] source_checked(source, compile, kept@, defaults@, k))) by {
            if let BuildAction::Compile(compile) = all[action] {
                if wanted_compile(compile, dirs@) {
                    lemma_placed_source_is_checked(
                        source, all, end, action, input, dirs@, kept@, defaults@, compile,
                    );
                }
            }
        }
        lemma_check_targets(all, dirs@, kept@, defaults@);
    }
    (kept, defaults)
}

/// Whether `check[k]` is what a check runs for `compile`, a compile
/// of `source`, with what it builds by default of it among `defaults`.
pub open spec fn source_checked(
    source: Utf8PathBuf,
    compile: CompileAction,
    check: Seq<BuildAction>,
    defaults: Seq<Utf8PathBuf>,
    k: int,
) -> bool {
    &&& 0 <= k < check.len()
    &&& check[k] matches BuildAction::Compile(kept) && {
        &&& path_text(kept.source) == path_text(source)
        &&& checks_compile(compile, kept)
        &&& default_of(compile, kept) matches Some(default) ==> defaults.contains(default)
    }
}

/// A wanted compile placed in any prefix has a corresponding check.
/// The planner must establish placement in the final action sequence
/// and the caller must supply the directories that make it wanted.
pub open spec fn checks_sources(
    actions: Seq<BuildAction>,
    dirs: Seq<PathBuf>,
    check: Seq<BuildAction>,
    defaults: Seq<Utf8PathBuf>,
) -> bool {
    forall|source: Utf8PathBuf, end: int, action: int, input: int|
        0 <= end <= actions.len() && #[trigger] placed_at(source, actions.take(end), action, input)
        ==> (actions[action] matches BuildAction::Compile(compile) ==>
            (wanted_compile(compile, dirs) ==>
            exists|k: int| #[trigger] source_checked(source, compile, check, defaults, k)))
}

/// A placement is relative to one target. The corresponding check
/// builds the edge's output by default: the interface compile's object
/// or the syntax check's stamp.
pub open spec fn checks_target_sources(
    actions: Seq<BuildAction>,
    dirs: Seq<PathBuf>,
    check: Seq<BuildAction>,
    defaults: Seq<Utf8PathBuf>,
) -> bool {
    forall|source: Utf8PathBuf, start: int, end: int, action: int, input: int|
        0 <= start <= end <= actions.len()
        && #[trigger] placed_at(source, actions.subrange(start, end), action, input)
        ==> (actions[start + action] matches BuildAction::Compile(compile) ==>
            (wanted_compile(compile, dirs) ==> exists|k: int| {
                &&& #[trigger] source_checked(source, compile, check, defaults, k)
                &&& edge_outputs(check[k]).len() == 1
                &&& defaults.contains(edge_outputs(check[k])[0])
            }))
}

proof fn lemma_check_targets(
    actions: Seq<BuildAction>,
    dirs: Seq<PathBuf>,
    check: Seq<BuildAction>,
    defaults: Seq<Utf8PathBuf>,
)
    requires checks_sources(actions, dirs, check, defaults),
    ensures checks_target_sources(actions, dirs, check, defaults),
{
    assert forall|source: Utf8PathBuf, start: int, end: int, action: int, input: int|
        0 <= start <= end <= actions.len()
        && #[trigger] placed_at(source, actions.subrange(start, end), action, input)
        implies (actions[start + action] matches BuildAction::Compile(compile) ==>
            (wanted_compile(compile, dirs) ==> exists|k: int| {
                &&& #[trigger] source_checked(source, compile, check, defaults, k)
                &&& edge_outputs(check[k]).len() == 1
                &&& defaults.contains(edge_outputs(check[k])[0])
            })) by {
        let target = actions.subrange(start, end);
        assert(target[action] == actions.take(end)[start + action]);
        assert(target.last() == actions.take(end).last());
        assert(placed_at(source, actions.take(end), start + action, input));
        if let BuildAction::Compile(compile) = actions[start + action] {
            if wanted_compile(compile, dirs) {
                let k = choose|k: int| #[trigger] source_checked(source, compile, check, defaults, k);
                assert(edge_outputs(check[k]).len() == 1);
                assert(defaults.contains(edge_outputs(check[k])[0]));
            }
        }
    }
}

/// What a check runs of a source the planner placed
/// ([`placed_at`]) among the first `end` actions, where its check of
/// the source's target found it.  When the compile that makes its
/// object is one the check wants, the check runs that compile as
/// [`checks_compile`] has it, of the same source: the syntax check,
/// whose stamp the check builds by default, or the compile itself when
/// it stays.  Nothing is said of an assembly source: a check assembles
/// nothing.
pub proof fn lemma_placed_source_is_checked(
    source: Utf8PathBuf,
    actions: Seq<BuildAction>,
    end: int,
    action: int,
    input: int,
    dirs: Seq<PathBuf>,
    check: Seq<BuildAction>,
    defaults: Seq<Utf8PathBuf>,
    compile: CompileAction,
)
    requires
        0 <= end <= actions.len(),
        placed_at(source, actions.take(end), action, input),
        checked(actions, dirs, check, defaults),
        actions[action] == BuildAction::Compile(compile),
        wanted_compile(compile, dirs),
    ensures
        exists|k: int| #[trigger] source_checked(source, compile, check, defaults, k),
{
    let (run, from, precompiled) = choose|run: int, from: Seq<int>, precompiled: Seq<int>|
        {
            &&& 0 <= run <= check.len()
            &&& #[trigger] kept_from(actions, wants(dirs), checks(dirs), check.take(run), from)
            &&& defaults == defaults_of(actions, check.take(run), from)
            &&& #[trigger] kept_from(
                actions,
                precompiles_for(check.take(run)),
                same(),
                check.skip(run),
                precompiled,
            )
        };
    lemma_defaults(actions, check.take(run), from);
    assert(actions.take(end)[action] == actions[action]);
    assert(wants(dirs)(actions[action]));
    let k = choose|k: int| 0 <= k < from.len() && from[k] == action;
    assert(checks(dirs)(actions[from[k]], check.take(run)[k]));
    assert(check.take(run)[k] == check[k]);
    assert(default_for(actions[from[k]], check.take(run)[k]) matches Some(default)
        ==> defaults.contains(default));
    assert(source_checked(source, compile, check, defaults, k));
}

/// Does the check run a compile for this object, including a module
/// interface or its scan in an otherwise unselected package?
pub open spec fn compiles(actions: Seq<BuildAction>, object: Utf8PathBuf) -> bool {
    exists|i: int| 0 <= i < actions.len() && (#[trigger] actions[i] matches
        BuildAction::Compile(c) && same_path(c.object, object))
}

fn compiled(actions: &[BuildAction], object: &Utf8PathBuf) -> (found: bool)
    ensures
        found == compiles(actions@, *object),
{
    for action in iter: actions
        invariant
            forall|i: int| 0 <= i < iter.index() ==> (#[trigger] actions@[i] matches
                BuildAction::Compile(c) ==> !same_path(c.object, *object)),
    {
        if matches!(action, BuildAction::Compile(c) if c.object == *object) {
            return true;
        }
    }
    false
}

/// An interface conflict can be recorded against an assembly object
/// when a target compiles no C or C++. It matters only if a compile
/// survives. A dependency's retained compiles still need their standards.
pub open spec fn relevant(
    actions: Seq<BuildAction>,
    dirs: Seq<PathBuf>,
) -> spec_fn(StandardViolation) -> bool {
    |v: StandardViolation| {
        &&& !(v.error is AssemblyNeedsToolchain || v.error is StdModuleLink)
        &&& compiles(actions, v.object)
            || (!(v.error is ConflictingInterfaceDefines) && selected(v.object, dirs))
    }
}

fn check_violations(
    violations: Vec<StandardViolation>,
    actions: &[BuildAction],
    dirs: &[PathBuf],
) -> (kept: Vec<StandardViolation>)
    ensures
        kept@ == violations@.filter(relevant(actions@, dirs@)),
{
    let ghost all = violations@;
    let ghost wanted = relevant(actions@, dirs@);
    let mut kept = Vec::new();
    for violation in rest: violations
        invariant
            rest.seq() == all,
            wanted == relevant(actions@, dirs@),
            kept@ == all.take(rest.index()).filter(wanted),
    {
        let keep = match violation.error {
            PlannedStandardError::AssemblyNeedsToolchain { .. }
            | PlannedStandardError::StdModuleLink { .. } => false,
            PlannedStandardError::ConflictingInterfaceDefines { .. } =>
                compiled(actions, &violation.object),
            _ => is_selected(&violation.object, dirs) || compiled(actions, &violation.object),
        };
        proof {
            let done = rest.index();
            assert(all.take(done + 1) =~= all.take(done).push(violation));
            all.take(done).lemma_filter_push(violation, wanted);
        }
        if keep {
            kept.push(violation);
        }
    }
    assert(all.take(all.len() as int) =~= all);
    kept
}

/// The same graph rewrite applies to explicit directories and to a
/// selection projected from the workspace.
pub open spec fn rewritten(graph: BuildGraph, dirs: Seq<PathBuf>, check: BuildGraph) -> bool {
    &&& checked(graph.actions@, dirs, check.actions@, check.default_outputs@)
    &&& checks_sources(graph.actions@, dirs, check.actions@, check.default_outputs@)
    &&& checks_target_sources(graph.actions@, dirs, check.actions@, check.default_outputs@)
    &&& checks_declarations(graph.actions@, dirs, check.default_outputs@)
    &&& forall|c: CompileAction| #[trigger] check.actions@.contains(BuildAction::Compile(c))
        ==> lowering_from(graph.actions@, c)
    &&& forall|t: Utf8PathBuf| #[trigger] reads_table(check.actions@, t)
        ==> reads_table(graph.actions@, t)
    &&& forall|t: Utf8PathBuf| #[trigger] writes_table(graph.actions@, t)
        ==> writes_table(check.actions@, t)
    &&& check.standard_violations@ == graph.standard_violations@.filter(
        relevant(check.actions@, dirs),
    )
    &&& check.target_outputs@ == Map::empty()
    &&& check.shared_libraries@ == Map::empty()
    &&& check.exports@ == Map::empty()
    &&& check.plugins@ == Map::empty()
    &&& check.dialect == graph.dialect
    &&& check.planned_packages == graph.planned_packages
    &&& check.build_context_packages == graph.build_context_packages
    &&& check.compile_commands == graph.compile_commands
    &&& check.standard_compat_violations == graph.standard_compat_violations
    &&& check.pch_notes == graph.pch_notes
    &&& check.flag_stamps == graph.flag_stamps
}

/// The selected workspace entries in request order, filtered by the
/// planner's full package names before projecting to build directories.
#[verifier::prophetic]
pub open spec fn selected_directories<'a, P: 'a, N, D>(
    packages: Seq<P>, selection: Seq<usize>, name: N, directory: D,
    planned: Set<Seq<char>>, names: Seq<&'a PackageName>, dirs: Seq<PathBuf>,
) -> bool
    where N: Fn(&'a P) -> &'a PackageName, D: Fn(&PackageName) -> PathBuf,
{
    let kept = names.filter(|n: &PackageName| planned.contains(n.spelling()));
    &&& names.len() == selection.len()
    &&& forall|i: int| 0 <= i < names.len() ==> selection[i] < packages.len()
        && name.ensures((&packages[selection[i] as int],), #[trigger] names[i])
    &&& dirs.len() == kept.len()
    &&& forall|i: int| 0 <= i < dirs.len() ==> directory.ensures((kept[i],), #[trigger] dirs[i])
}

/// Check the selected entries in the workspace graph. Only planned
/// packages have been checked for scope collisions: an unplanned
/// `tools` directory would also select `tools/math`.
///
/// Supply the package name and target-context directory projections.
/// Membership assumes lawful string ordering and the tree invariant.
pub fn check_selected<'a, P, N, D>(
    graph: BuildGraph, packages: &'a [P], selection: &[usize], name: N, directory: D,
) -> (result: Option<BuildGraph>)
    where N: Fn(&'a P) -> &'a PackageName, D: Fn(&PackageName) -> PathBuf,
    requires
        forall|p: &P| #[trigger] name.requires((p,)),
        forall|n: &PackageName| #[trigger] directory.requires((n,)),
    ensures
        result is Some <==> forall|i: int| 0 <= i < selection.len()
            ==> #[trigger] selection@[i] < packages.len(),
        obeys_cmp::<String>() && btree_set_inv(&graph.planned_packages) && result is Some ==> {
            let check = result->Some_0;
            exists|names: Seq<&PackageName>, dirs: Seq<PathBuf>|
                #[trigger] selected_directories(packages@, selection@, name, directory,
                    graph.planned_packages.deep_view(), names, dirs)
                && rewritten(graph, dirs, check)
        },
{
    let ghost planned = graph.planned_packages.deep_view();
    let ghost mut names = Seq::<&PackageName>::empty();
    let mut dirs = Vec::new();
    for index in indices: selection
        invariant
            planned == graph.planned_packages.deep_view(),
            forall|p: &P| #[trigger] name.requires((p,)),
            forall|n: &PackageName| #[trigger] directory.requires((n,)),
            forall|i: int| 0 <= i < indices.index() ==> #[trigger] selection@[i] < packages.len(),
            obeys_cmp::<String>() && btree_set_inv(&graph.planned_packages) ==>
                selected_directories(packages@, selection@.take(indices.index()), name, directory,
                    planned, names, dirs@),
    {
        let pkg = name(packages.get(*index)?);
        proof {
            names.lemma_filter_push(pkg, |n: &PackageName| planned.contains(n.spelling()));
            names = names.push(pkg);
        }
        if pkg.is_in(&graph.planned_packages) {
            dirs.push(directory(pkg));
        }
    }
    assert(selection@.take(selection@.len() as int) =~= selection@);
    let check = into_check_graph(graph, &dirs);
    Some(check)
}

} // verus!

/// Check translation units under the selected packages' build
/// directories (`<build_dir>/<profile>/packages/<pkg>`). Ordinary
/// compiles become [`CompileMode::SyntaxOnly`] checks with a stamp.
/// Module interfaces still compile, even in dependencies, and so do the
/// header units the planner kept. A check never assembles, archives or links.
///
/// Lowering supplies the syntax-only flags. IDE tooling keeps the
/// original object commands in `compile_commands`. A standard violation
/// for a dependency's compile gates the check only if the compile stays.
///
/// Supply the build directories of exactly the selected packages in
/// [`BuildGraph::planned_packages`]. The planner rules out nested
/// directories only among planned packages. After target filtering,
/// including an unplanned `acme` would also select objects of `acme/kit`.
/// These [`std::path::PathBuf`]s are used only for ancestor comparisons
/// and never embedded in a command.
#[verus_spec(check =>
    ensures rewritten(graph, selected_pkg_dirs@, check),
)]
pub fn into_check_graph(graph: BuildGraph, selected_pkg_dirs: &[PathBuf]) -> BuildGraph {
    let (actions, default_outputs) = check_actions(graph.actions, selected_pkg_dirs);
    let standard_violations =
        check_violations(graph.standard_violations, &actions, selected_pkg_dirs);
    BuildGraph {
        actions,
        dialect: graph.dialect,
        default_outputs,
        // A check links nothing.
        target_outputs: std::collections::BTreeMap::new(),
        shared_libraries: std::collections::BTreeMap::new(),
        exports: std::collections::BTreeMap::new(),
        plugins: std::collections::BTreeMap::new(),
        planned_packages: graph.planned_packages,
        build_context_packages: graph.build_context_packages,
        compile_commands: graph.compile_commands,
        standard_violations,
        // Edge-level standard-compat violations describe the
        // resolved dependency graph, not planned compiles, so the
        // check rewrite's compile pruning does not apply to them.
        standard_compat_violations: graph.standard_compat_violations,
        pch_notes: graph.pch_notes,
        flag_stamps: graph.flag_stamps,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::CompileCommand;
    use cabin_core::{OptLevel, SourceLanguage};
    use cabin_driver::{
        ArchiveAction, CompileAction, CompileArguments, Dialect, LinkAction, LoweredActionKind,
        lower,
    };
    use std::assert_matches;
    use std::collections::BTreeSet;

    fn compile(language: SourceLanguage, object: &str) -> BuildAction {
        let depfile = format!("{object}.d");
        let standard = match language {
            SourceLanguage::C => cabin_core::LanguageStandard::C(cabin_core::CStandard::C11),
            SourceLanguage::Cxx => {
                cabin_core::LanguageStandard::Cxx(cabin_core::CxxStandard::Cxx17)
            }
        };
        BuildAction::Compile(CompileAction {
            standard,
            gnu_extensions: false,
            source: Utf8PathBuf::from("/src/a.cc"),
            object: Utf8PathBuf::from(object),
            mode: CompileMode::Object,
            depfile: Some(Utf8PathBuf::from(depfile)),
            clang_depfile: false,
            module_response: None,
            clang_cl: false,
            compiler: Utf8PathBuf::from("/usr/bin/c++"),
            target: None,
            sysroot: None,
            compiler_wrapper: None,
            arguments: CompileArguments {
                opt_level: OptLevel::O0,
                debug_info: false,
                define_ndebug: false,
                include_dirs: vec![],
                system_include_dirs: vec![],
                defines: vec![],
                instruction_sets: vec![],
                fp_contract: None,
                float_store: false,
                strict_aliasing: true,
                wrapv: false,
                objc_arc: false,
                pic: false,
                dynamic_runtime: false,
                zc_cplusplus: false,
                enable_cxx_modules: false,
                provider_flags: vec![],
                extra_flags: vec![],
            },
            modules: None,
            header_units: Vec::new(),
            header_map: None,
            pch: None,
            flag_files: Vec::new(),
            description: format!("CXX {object}"),
        })
    }

    fn archive(object_input: &str, lib: &str) -> BuildAction {
        BuildAction::Archive(ArchiveAction {
            archiver: Utf8PathBuf::from("/usr/bin/ar"),
            windows_rsp_quoting: false,
            output: Utf8PathBuf::from(lib),
            inputs: vec![Utf8PathBuf::from(object_input)],
            description: format!("AR {lib}"),
        })
    }

    fn link(object_input: &str, exe: &str) -> BuildAction {
        BuildAction::Link(LinkAction {
            linker: Utf8PathBuf::from("/usr/bin/c++"),
            clang_cl: false,
            target: None,
            sysroot: None,
            output: Utf8PathBuf::from(exe),
            produces: cabin_driver::LinkOutput::Executable,
            rpath: Vec::new(),
            rpath_link: Vec::new(),
            inputs: vec![Utf8PathBuf::from(object_input)],
            arguments: vec![],
            link_libs: vec![],
            frameworks: vec![],
            weak_frameworks: vec![],
            rerun_stamp: None,
            flag_files: Vec::new(),
            description: format!("LINK {exe}"),
        })
    }

    #[test]
    fn syntax_checks_preserve_msvc_extension_refusals() {
        for language in [SourceLanguage::C, SourceLanguage::Cxx] {
            let strict = compile(language, "/b/app/a.obj");
            let mut gnu = compile(language, "/b/app/b.obj");
            let BuildAction::Compile(action) = &mut gnu else {
                unreachable!()
            };
            action.gnu_extensions = true;
            let (checks, _) = check_actions(vec![strict, gnu], &[PathBuf::from("/b/app")]);
            let [strict, gnu] = checks.as_slice() else {
                panic!("expected both checks");
            };
            lower(Dialect::Msvc, strict).unwrap();
            assert_matches!(
                lower(Dialect::Msvc, gnu),
                Err(cabin_driver::Unlowerable::MsvcGnuExtensions)
            );
            lower(Dialect::GnuLike, gnu).unwrap();
        }
    }

    #[test]
    fn rewrites_workspace_compile_to_syntax_only() {
        let object = "/b/dev/packages/app/obj/app/src/a.cc.o";
        let graph = BuildGraph {
            dialect: Dialect::GnuLike,
            actions: vec![compile(SourceLanguage::Cxx, object)],
            default_outputs: vec![Utf8PathBuf::from("/b/dev/packages/app/app")],
            target_outputs: std::collections::BTreeMap::new(),
            shared_libraries: std::collections::BTreeMap::new(),
            exports: std::collections::BTreeMap::new(),
            plugins: std::collections::BTreeMap::new(),
            compile_commands: Vec::<CompileCommand>::new(),
            standard_violations: Vec::new(),
            standard_compat_violations: Vec::new(),
            pch_notes: Vec::new(),
            flag_stamps: std::collections::BTreeMap::new(),
            planned_packages: BTreeSet::default(),
            build_context_packages: BTreeSet::default(),
        };
        let out = into_check_graph(graph, &[PathBuf::from("/b/dev/packages/app")]);

        assert_eq!(out.actions.len(), 1);
        let stamp = Utf8PathBuf::from(format!("{object}.check"));
        // The transform is semantic: the surviving action is still a
        // compile, now in syntax-only mode with the stamp as its
        // target.  Driver, depfile, and flags are untouched.
        let BuildAction::Compile(c) = &out.actions[0] else {
            panic!("expected a compile action");
        };
        assert_eq!(c.standard.language(), SourceLanguage::Cxx);
        assert_eq!(
            c.mode,
            CompileMode::SyntaxOnly {
                stamp: stamp.clone()
            }
        );
        // depfile retained for incrementality; description retyped.
        assert_eq!(c.depfile, Some(Utf8PathBuf::from(format!("{object}.d"))));
        assert_eq!(c.description, format!("CHECK {object}"));
        // The new default target is the stamp, not the old exe.
        assert_eq!(out.default_outputs, vec![stamp.clone()]);

        // Lowering drops `-c` and `-o <object>`, retargets the retained
        // depfile at the stamp with `-MT`, appends `-fsyntax-only`, and
        // emits the stamp as the sole output.
        let lowered = lower(Dialect::GnuLike, &out.actions[0]).unwrap();
        assert_eq!(lowered.kind, LoweredActionKind::SyntaxCheckCpp);
        assert!(lowered.command.contains(&"-fsyntax-only".to_string()));
        assert!(
            !lowered.command.contains(&"-c".to_string()),
            "argv = {:?}",
            lowered.command
        );
        assert!(
            !lowered.command.contains(&"-o".to_string()),
            "argv = {:?}",
            lowered.command
        );
        assert!(lowered.command.contains(&"-MD".to_string()));
        assert!(lowered.command.contains(&"-MF".to_string()));
        let mt = lowered
            .command
            .iter()
            .position(|t| t == "-MT")
            .expect("-MT present");
        assert_eq!(lowered.command[mt + 1], format!("{object}.check"));
        assert_eq!(lowered.outputs, vec![stamp]);
        assert_eq!(
            lowered.depfile,
            Some(Utf8PathBuf::from(format!("{object}.d")))
        );
    }

    #[test]
    fn rewrites_c_compile_to_c_syntax_check() {
        let object = "/b/dev/packages/app/obj/app/src/a.c.o";
        let graph = BuildGraph {
            dialect: Dialect::GnuLike,
            actions: vec![compile(SourceLanguage::C, object)],
            default_outputs: vec![],
            target_outputs: std::collections::BTreeMap::new(),
            shared_libraries: std::collections::BTreeMap::new(),
            exports: std::collections::BTreeMap::new(),
            plugins: std::collections::BTreeMap::new(),
            compile_commands: Vec::<CompileCommand>::new(),
            standard_violations: Vec::new(),
            standard_compat_violations: Vec::new(),
            pch_notes: Vec::new(),
            flag_stamps: std::collections::BTreeMap::new(),
            planned_packages: BTreeSet::default(),
            build_context_packages: BTreeSet::default(),
        };
        let out = into_check_graph(graph, &[PathBuf::from("/b/dev/packages/app")]);
        assert_eq!(
            lower(Dialect::GnuLike, &out.actions[0]).unwrap().kind,
            LoweredActionKind::SyntaxCheckC
        );
    }

    #[test]
    fn drops_archive_and_link_actions() {
        let object = "/b/dev/packages/app/obj/app/src/a.cc.o";
        let graph = BuildGraph {
            dialect: Dialect::GnuLike,
            actions: vec![
                compile(SourceLanguage::Cxx, object),
                archive(object, "/b/dev/packages/app/libfoo.a"),
                link(object, "/b/dev/packages/app/app"),
            ],
            default_outputs: vec![],
            target_outputs: std::collections::BTreeMap::new(),
            shared_libraries: std::collections::BTreeMap::new(),
            exports: std::collections::BTreeMap::new(),
            plugins: std::collections::BTreeMap::new(),
            compile_commands: Vec::<CompileCommand>::new(),
            standard_violations: Vec::new(),
            standard_compat_violations: Vec::new(),
            pch_notes: Vec::new(),
            flag_stamps: std::collections::BTreeMap::new(),
            planned_packages: BTreeSet::default(),
            build_context_packages: BTreeSet::default(),
        };
        let out = into_check_graph(graph, &[PathBuf::from("/b/dev/packages/app")]);
        assert_eq!(out.actions.len(), 1, "only the compile survives");
        assert_matches!(
            &out.actions[0],
            BuildAction::Compile(c) if matches!(c.mode, CompileMode::SyntaxOnly { .. })
        );
    }

    #[test]
    fn preserves_compiler_wrapper_into_check_command() {
        // A ccache-wrapped C++ compile keeps its wrapper through the
        // check transform: the field is untouched, so lowering still
        // prefixes the check command with `ccache`.
        let object = "/b/dev/packages/app/obj/app/src/a.cc.o";
        let BuildAction::Compile(mut c) = compile(SourceLanguage::Cxx, object) else {
            unreachable!("compile builds a compile action");
        };
        c.compiler_wrapper = Some(Utf8PathBuf::from("/usr/local/bin/ccache"));
        let graph = BuildGraph {
            dialect: Dialect::GnuLike,
            actions: vec![BuildAction::Compile(c)],
            default_outputs: vec![],
            target_outputs: std::collections::BTreeMap::new(),
            shared_libraries: std::collections::BTreeMap::new(),
            exports: std::collections::BTreeMap::new(),
            plugins: std::collections::BTreeMap::new(),
            compile_commands: Vec::<CompileCommand>::new(),
            standard_violations: Vec::new(),
            standard_compat_violations: Vec::new(),
            pch_notes: Vec::new(),
            flag_stamps: std::collections::BTreeMap::new(),
            planned_packages: BTreeSet::default(),
            build_context_packages: BTreeSet::default(),
        };
        let out = into_check_graph(graph, &[PathBuf::from("/b/dev/packages/app")]);
        let lowered = lower(Dialect::GnuLike, &out.actions[0]).unwrap();
        assert_eq!(lowered.command[0], "/usr/local/bin/ccache");
        assert_eq!(lowered.command[1], "/usr/bin/c++");
        assert!(lowered.command.contains(&"-fsyntax-only".to_string()));
    }

    #[test]
    fn drops_dependency_package_compiles() {
        let app_obj = "/b/dev/packages/app/obj/app/src/a.cc.o";
        let dep_obj = "/b/dev/packages/tools/math/obj/dep/src/d.cc.o";
        let mut graph = BuildGraph {
            dialect: Dialect::GnuLike,
            actions: vec![
                compile(SourceLanguage::Cxx, app_obj),
                compile(SourceLanguage::Cxx, dep_obj),
            ],
            default_outputs: vec![],
            target_outputs: std::collections::BTreeMap::new(),
            shared_libraries: std::collections::BTreeMap::new(),
            exports: std::collections::BTreeMap::new(),
            plugins: std::collections::BTreeMap::new(),
            compile_commands: Vec::<CompileCommand>::new(),
            standard_violations: Vec::new(),
            standard_compat_violations: Vec::new(),
            pch_notes: Vec::new(),
            flag_stamps: std::collections::BTreeMap::new(),
            planned_packages: BTreeSet::default(),
            build_context_packages: BTreeSet::default(),
        };
        // Only app is both selected and planned. The selected tools
        // must not bring in the dependency tools/math.
        let packages = ["tools/math", "app", "tools"].map(|s| PackageName::new(s).unwrap());
        let check = |graph, selection: &[usize]| {
            check_selected(
                graph,
                &packages,
                selection,
                |p| p,
                |p| crate::layout::package_dir(std::path::Path::new("/b/dev"), false, p),
            )
        };
        assert!(check(graph.clone(), &[1, packages.len()]).is_none());
        graph.planned_packages = BTreeSet::from(["app".into(), "tools/math".into()]);
        let out = check(graph, &[1, 2]).unwrap();
        assert_eq!(out.actions.len(), 1);
        let app_stamp = Utf8PathBuf::from(format!("{app_obj}.check"));
        let BuildAction::Compile(c) = &out.actions[0] else {
            panic!("expected a compile action");
        };
        assert_eq!(
            c.mode,
            CompileMode::SyntaxOnly {
                stamp: app_stamp.clone()
            }
        );
        assert_eq!(out.default_outputs, vec![app_stamp]);
    }

    /// A check of a source that imports a module reads the compiled
    /// interface only a real compile writes, so those compiles stay,
    /// in a dependency too, with the scans and collations that order
    /// them; the collation no longer names a compile the check drops.
    #[test]
    fn keeps_what_compiles_the_module_interfaces_a_check_reads() {
        use cabin_driver::{CollateAction, CollateUnit, ModuleCompile, ModuleFormat};
        let unit = |object: &str, importable: bool| CollateUnit {
            source: Utf8PathBuf::from("/src/a.cc"),
            scan: Utf8PathBuf::from(format!("{object}.ddi")),
            output: Utf8PathBuf::from(object),
            map: Utf8PathBuf::from(format!("{object}.modmap")),
            interface: importable.then(|| Utf8PathBuf::from(format!("{object}.pcm"))),
            headers: Vec::new(),
        };
        // The compile of `object` and its scan.
        let modular = |object: &str, importable: bool| {
            let BuildAction::Compile(mut compile) = compile(SourceLanguage::Cxx, object) else {
                unreachable!()
            };
            compile.modules = Some(Box::new(ModuleCompile {
                format: ModuleFormat::Clang,
                interface: unit(object, importable).interface,
                map: unit(object, importable).map,
                dyndep: Utf8PathBuf::from("/build/modules.dd"),
            }));
            let mut scan = compile.clone();
            scan.mode = CompileMode::Scan {
                report: unit(object, importable).scan,
                scanner: None,
            };
            [BuildAction::Compile(compile), BuildAction::Compile(scan)]
        };
        let collate = |units: Vec<CollateUnit>| {
            BuildAction::Collate(CollateAction {
                target: "t".to_owned(),
                format: ModuleFormat::Clang,
                standard: "c++20".to_owned(),
                units,
                dependencies: Vec::new(),
                dyndep: Utf8PathBuf::from("/build/modules.dd"),
                table: Utf8PathBuf::from("/build/modules.json"),
                description: "MODULES t".to_owned(),
            })
        };
        let dep = "/build/dev/packages/dep/obj";
        let app = "/build/dev/packages/app/obj";
        let violation = |object: String| crate::graph::StandardViolation {
            object: Utf8PathBuf::from(object),
            error: PlannedStandardError::StandardUnsupportedOnMsvcDialect {
                target: "dep:lib".to_owned(),
                language: "C++",
                standard: "c++23",
            },
        };
        let mut actions = Vec::new();
        actions.extend(modular(&format!("{dep}/m.cppm.o"), true));
        actions.extend(modular(&format!("{dep}/impl.cc.o"), false));
        actions.push(collate(vec![
            unit(&format!("{dep}/m.cppm.o"), true),
            unit(&format!("{dep}/impl.cc.o"), false),
        ]));
        actions.extend(modular(&format!("{app}/n.cppm.o"), true));
        actions.extend(modular(&format!("{app}/main.cc.o"), false));
        actions.push(collate(vec![
            unit(&format!("{app}/n.cppm.o"), true),
            unit(&format!("{app}/main.cc.o"), false),
        ]));
        let checked = into_check_graph(
            BuildGraph {
                actions,
                dialect: Dialect::GnuLike,
                default_outputs: vec![],
                target_outputs: std::collections::BTreeMap::new(),
                shared_libraries: std::collections::BTreeMap::new(),
                exports: std::collections::BTreeMap::new(),
                plugins: std::collections::BTreeMap::new(),
                compile_commands: vec![],
                standard_violations: vec![
                    violation(format!("{dep}/m.cppm.o")),
                    violation(format!("{dep}/impl.cc.o")),
                ],
                standard_compat_violations: Vec::new(),
                pch_notes: Vec::new(),
                flag_stamps: std::collections::BTreeMap::new(),
                planned_packages: BTreeSet::default(),
                build_context_packages: BTreeSet::default(),
            },
            &[PathBuf::from("/build/dev/packages/app")],
        );
        // A dependency's compile that stays is held to its standard.
        let violations = checked.standard_violations.iter();
        assert_eq!(
            violations.map(|v| v.object.as_str()).collect::<Vec<_>>(),
            [format!("{dep}/m.cppm.o")]
        );

        let outputs: Vec<String> = checked
            .actions
            .iter()
            .map(|action| match action {
                BuildAction::Collate(collate) => {
                    let units = collate.units.iter().map(|unit| unit.output.as_str());
                    format!("collate {}", units.collect::<Vec<_>>().join(" "))
                }
                action => lower(Dialect::GnuLike, action).unwrap().outputs[0].to_string(),
            })
            .collect();
        assert_eq!(
            outputs,
            [
                format!("{dep}/m.cppm.o"),
                format!("{dep}/m.cppm.o.ddi"),
                format!("collate {dep}/m.cppm.o"),
                format!("{app}/n.cppm.o"),
                format!("{app}/n.cppm.o.ddi"),
                format!("{app}/main.cc.o.check"),
                format!("{app}/main.cc.o.ddi"),
                format!("collate {app}/n.cppm.o {app}/main.cc.o.check"),
            ]
        );
        // The selected package's sources, and every compile that
        // writes a compiled interface.
        assert_eq!(
            checked.default_outputs,
            [
                format!("{dep}/m.cppm.o"),
                format!("{app}/n.cppm.o"),
                format!("{app}/main.cc.o.check")
            ]
        );
    }

    #[test]
    fn passes_compile_commands_through_unchanged() {
        let cc = CompileCommand {
            directory: Utf8PathBuf::from("/b"),
            file: Utf8PathBuf::from("/src/a.cc"),
            arguments: vec!["/usr/bin/c++".into(), "-c".into(), "/src/a.cc".into()],
            output: Utf8PathBuf::from("/b/dev/packages/app/obj/app/src/a.cc.o"),
        };
        let graph = BuildGraph {
            dialect: Dialect::GnuLike,
            actions: vec![],
            default_outputs: vec![],
            target_outputs: std::collections::BTreeMap::new(),
            shared_libraries: std::collections::BTreeMap::new(),
            exports: std::collections::BTreeMap::new(),
            plugins: std::collections::BTreeMap::new(),
            compile_commands: vec![cc.clone()],
            standard_violations: Vec::new(),
            standard_compat_violations: Vec::new(),
            pch_notes: Vec::new(),
            flag_stamps: std::collections::BTreeMap::new(),
            planned_packages: BTreeSet::default(),
            build_context_packages: BTreeSet::default(),
        };
        let out = into_check_graph(graph, &[]);
        assert_eq!(out.compile_commands, vec![cc]);
    }

    #[test]
    fn check_rewrite_prunes_dependency_standard_violations() {
        use crate::graph::StandardViolation;
        let violation = |object: &str, target: &str, language, standard| StandardViolation {
            object: Utf8PathBuf::from(object),
            error: PlannedStandardError::StandardUnsupportedOnMsvcDialect {
                target: target.to_owned(),
                language,
                standard,
            },
        };
        let first = violation(
            "/abs/build/dev/packages/app/app/exotic.o",
            "app:app",
            "C",
            "c23",
        );
        let last = violation(
            "/abs/build/dev/packages/app/app/next.o",
            "app:app",
            "C++",
            "c++23",
        );
        let graph = BuildGraph {
            actions: vec![compile(
                SourceLanguage::Cxx,
                "/abs/build/dev/packages/app/app/main.o",
            )],
            dialect: Dialect::Msvc,
            default_outputs: Vec::new(),
            target_outputs: std::collections::BTreeMap::new(),
            shared_libraries: std::collections::BTreeMap::new(),
            exports: std::collections::BTreeMap::new(),
            plugins: std::collections::BTreeMap::new(),
            compile_commands: Vec::new(),
            standard_violations: vec![
                violation(
                    "/abs/build/dev/packages/dep/lib/dep.o",
                    "dep:lib",
                    "C++",
                    "c++23",
                ),
                first.clone(),
                last.clone(),
            ],
            standard_compat_violations: Vec::new(),
            pch_notes: Vec::new(),
            flag_stamps: std::collections::BTreeMap::new(),
            planned_packages: BTreeSet::default(),
            build_context_packages: BTreeSet::default(),
        };
        let selected = vec![PathBuf::from("/abs/build/dev/packages/app")];
        let checked = into_check_graph(graph, &selected);
        assert!(matches!(
            crate::validate_planned_standards(&checked),
            Err(crate::BuildError::PlannedStandard(error)) if error == first.error
        ));
        assert_eq!(checked.standard_violations, [first, last]);
    }
}
