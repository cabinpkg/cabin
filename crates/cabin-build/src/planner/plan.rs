//! The plan while the planner makes it, as verified code (`cargo
//! verify`). The planner itself is plain code. An action gets into the
//! plan only by a function here, for the target whose turn it is. These
//! make the compiles, archives and links of a target from the request.
//! What the compiles read beside their sources, such as a precompiled
//! header, is the planner's to describe.

use cabin_core::{AssemblySyntax, SourceLanguage, Target, TargetKind};
#[cfg(verus_only)]
use cabin_core::{language_standard::standard_for, model::platform_rows};
use cabin_driver::{
    BuildAction, CollateAction, CollateUnit, CompileAction, CompileMode, Dialect, HeaderMap,
    ModuleSupport, PchUse, PrecompiledHeader,
};
#[cfg(verus_only)]
use cabin_driver::{CompileArguments, LinkAction, path_text};
#[cfg(verus_only)]
use camino::Utf8Path;
use camino::Utf8PathBuf;
use vstd::prelude::*;

#[cfg(verus_only)]
use super::BuildScriptOutput;
use super::compile::{Common, Given, Refusal, assemble_action, common, compile_action};
#[cfg(verus_only)]
use super::compile::{assembles, compiles, puts_together};
#[cfg(verus_only)]
use super::header_search::started;
use super::link::{Parts, Unlinkable, archive_action, link_action, linked_as};
#[cfg(verus_only)]
use super::link::{archives, links};
use super::lowering::{record_command, with_empty_imacros};
use super::sources::{
    Place, append_compile, check_manifest_sources, clang_depfile, finish_archive, finish_link,
    place_assembly, prepare_scan, target_actions,
};
#[cfg(verus_only)]
use super::sources::{
    ends_target, makes_object, placed_at, planned, planned_path, planned_paths, requested_paths,
};
#[cfg(verus_only)]
use super::std_module::built_at;
use super::unit::unit;
#[cfg(verus_only)]
use super::unit::{Unit, says};
use super::{PlanRequest, PreparedAssembly, PreparedSource, TargetId, header_units, std_module};
use crate::graph::{CompileCommand, StandardViolation};
use crate::layout::EMPTY_HEADER;

verus! {

/// What an action of the plan was made from.
#[cfg(verus_only)]
#[allow(inconsistent_fields)]
pub(super) ghost enum Origin {
    Source { plain: CompileAction, source: PreparedSource },
    Assembly { source: PreparedAssembly, assembler: Utf8PathBuf },
    Archive { library: Utf8PathBuf, objects: Vec<Utf8PathBuf> },
    Link { plain: LinkAction, languages: Seq<SourceLanguage>, parts: Parts },
    /// One of the five actions up to `last` that build the standard module.
    Standard { last: int, std: CompileAction, compat: CompileAction, support: ModuleSupport, standard: String },
    /// It makes no object of a source and ends no target.
    Beside,
}

/// `action` is `plain` with what the plan adds to a compile: how it reads
/// modules, header units and a precompiled header, or the empty header in
/// place of one, and whether Clang writes the depfile. Then it can lose
/// the compiler wrapper. It keeps all else but the files its flags name,
/// which are open for the reason that [`fulfills`] gives.
pub(super) open spec fn completes(action: CompileAction, plain: CompileAction, dialect: Dialect) -> bool {
    &&& action.compiler_wrapper == plain.compiler_wrapper || action.compiler_wrapper is None
    &&& action.clang_depfile == (action.clang_cl && action.compiler_wrapper is None)
    &&& reads_empty_header(action, plain, dialect)
    &&& extends(action, plain)
}

pub(super) open spec fn reads_empty_header(action: CompileAction, plain: CompileAction, dialect: Dialect) -> bool {
    let (flags, before) = (action.arguments.provider_flags@, plain.arguments.provider_flags@);
    if dialect is GnuLike && action.pch is None {
        &&& flags.len() == before.len() + 2 && flags.skip(2) == before
        &&& flags[0]@ == "-imacros"@ && flags[1]@ == EMPTY_HEADER@
    } else {
        flags == before
    }
}

pub(super) open spec fn extends(action: CompileAction, plain: CompileAction) -> bool {
    action == (CompileAction {
        compiler_wrapper: action.compiler_wrapper,
        clang_depfile: action.clang_depfile,
        module_response: action.module_response,
        modules: action.modules,
        header_units: action.header_units,
        header_map: action.header_map,
        pch: action.pch,
        flag_files: action.flag_files,
        arguments: CompileArguments {
            enable_cxx_modules: action.arguments.enable_cxx_modules,
            provider_flags: action.arguments.provider_flags,
            ..plain.arguments
        },
        ..plain
    })
}

proof fn lemma_extends(last: CompileAction, middle: CompileAction, first: CompileAction)
    requires
        extends(last, middle),
        extends(middle, first),
    ensures
        extends(last, first),
{
}

fn read_empty_header(dialect: Dialect, plain: CompileAction) -> (action: CompileAction)
    ensures
        reads_empty_header(action, plain, dialect),
        extends(action, plain),
        action.compiler_wrapper == plain.compiler_wrapper,
{
    let mut action = plain;
    let flags = action.arguments.provider_flags;
    action.arguments.provider_flags =
        with_empty_imacros(dialect, action.pch.is_some(), EMPTY_HEADER.to_owned(), flags);
    action
}

/// Give a compile that reads modules its scan and its module map.
fn scan(
    compile: &mut CompileAction, units: &mut Vec<CollateUnit>, modules: Option<(&ModuleSupport, bool, Utf8PathBuf)>,
) -> (result: Result<Option<CompileAction>, Utf8PathBuf>)
    ensures
        result matches Ok(scan) ==> {
            let (after, before) = (*final(compile), *old(compile));
            &&& extends(after, before)
            &&& after.compiler_wrapper == before.compiler_wrapper || after.compiler_wrapper is None
            &&& after.arguments.provider_flags == before.arguments.provider_flags
            &&& after.pch == before.pch
            &&& scan matches Some(scan) ==> !makes_object(BuildAction::Compile(scan))
        },
{
    let Some((support, importable, dyndep)) = modules else { return Ok(None) };
    Ok(Some(prepare_scan(compile, units, support, importable, dyndep)?))
}

/// Record the compile in `commands` if a `directory` is given, then choose
/// who writes its depfile. [`record_command`] says what it adds.
fn record(
    dialect: Dialect, compile: &mut CompileAction, commands: &mut Vec<CompileCommand>,
    directory: Option<Utf8PathBuf>,
)
    ensures
        ({
            let (after, before) = (*final(compile), *old(compile));
            &&& extends(after, before)
            &&& after.clang_depfile == (after.clang_cl && after.compiler_wrapper is None)
            &&& after.compiler_wrapper == before.compiler_wrapper
            &&& after.arguments.provider_flags == before.arguments.provider_flags
            &&& after.pch == before.pch
        }),
{
    if let Some(directory) = directory {
        record_command(commands, directory, dialect, compile);
    }
    // Only after the database entry, which keeps `/showIncludes`:
    // clang-tidy drops that from a database command but not
    // `/clang:-MD`, whose depfile it would write.  A compiler
    // wrapper keeps `/showIncludes` too, which its cache hit
    // replays: a hit need not write the depfile, and Ninja reads
    // a missing depfile as no dependencies.
    compile.clang_depfile = clang_depfile(compile);
}

/// What the last steps give of a drafted compile: the compile and its scan.
fn complete(
    dialect: Dialect, draft: CompileAction, units: &mut Vec<CollateUnit>,
    modules: Option<(&ModuleSupport, bool, Utf8PathBuf)>, commands: &mut Vec<CompileCommand>,
    directory: Option<Utf8PathBuf>,
) -> (result: Result<(CompileAction, Option<CompileAction>), Utf8PathBuf>)
    ensures
        result matches Ok((action, scan)) ==> {
            &&& completes(action, draft, dialect)
            &&& scan matches Some(scan) ==> !makes_object(BuildAction::Compile(scan))
        },
{
    hide(extends);
    let mut action = read_empty_header(dialect, draft);
    let ghost unscanned = action;
    let scan = scan(&mut action, units, modules)?;
    let ghost scanned = action;
    record(dialect, &mut action, commands, directory);
    proof {
        lemma_extends(action, scanned, unscanned);
        lemma_extends(action, unscanned, draft);
    }
    Ok((action, scan))
}

/// The plan has `actions[i]` from `origins[i]`, for the target of `common`.
pub(super) open spec fn asked(
    request: &PlanRequest, common: Common, actions: Seq<BuildAction>, origins: Seq<Origin>, i: int,
) -> bool {
    match (origins[i], actions[i]) {
        (Origin::Source { plain, source }, BuildAction::Compile(action)) => {
            &&& standard_for(common.standards, *common.target, source.language) matches Some(standard)
                && compiles(plain, request, common, source, standard)
            &&& completes(action, plain, request.dialect)
        },
        (Origin::Assembly { source, assembler }, BuildAction::Assemble(action)) =>
            assembles(action, request, common, source, assembler),
        (Origin::Archive { library, objects }, BuildAction::Archive(action)) =>
            common.target.kind is Library && archives(action, request, library, objects),
        (Origin::Link { plain, languages, parts }, BuildAction::Link(action)) => {
            &&& !(common.target.kind is Library)
            &&& links(plain, request, common.target.kind, languages, parts)
            &&& plain.inputs@.is_prefix_of(action.inputs@)
            &&& action == (LinkAction { inputs: action.inputs, flag_files: action.flag_files, ..plain })
        },
        (Origin::Standard { last, std, compat, support, standard }, _) =>
            last - 4 <= i <= last && built_at(actions, last, std, compat, support, standard),
        (Origin::Beside, action) => !makes_object(action) && !ends_target(action),
        _ => false,
    }
}

/// What the plan did for one entry of its order. Its actions start where
/// those of the entry before it end.
#[cfg(verus_only)]
pub(super) ghost struct Row<'a> {
    /// `None` for a target that needs no action.
    pub(super) common: Option<Common<'a>>,
    pub(super) end: int,
    /// Whether no violation was known when the target was done.
    pub(super) clean: bool,
}

pub type Named<'a> = (&'a TargetId, &'a Target);

pub(super) open spec fn stands_for(common: Common, request: &PlanRequest, named: Named) -> bool {
    exists|given: Given| #[trigger] puts_together(common, request, *named.0, named.1, given)
}

/// A header-only target, or one that a build script supplies. Only
/// [`maps_valid`](super::unit::maps_valid) ties the second to the request:
/// without it, any target passes for such a one.
pub closed spec fn needs_nothing(request: &PlanRequest, named: Named) -> bool {
    ||| named.1.kind is HeaderOnly
    ||| exists|unit: Unit| #[trigger] says(unit, request, *named.0)
        && (unit.reported matches Some(reported) && reported.external)
}

pub(super) open spec fn start(rows: Seq<Row>, k: int) -> int {
    if k == 0 { 0 } else { rows[k - 1].end }
}

/// Row `k` holds what the request asks for the target `named`. If the row
/// is clean, each source of the manifest that is for the platform, and each
/// source the build script reports, has an action that makes its object,
/// and the target's last action takes that object. That is so if sources
/// depend on platform conditions only, as the manifest parser has it.
pub(super) open spec fn served(
    request: &PlanRequest, named: Named, actions: Seq<BuildAction>, rows: Seq<Row>, origins: Seq<Origin>, k: int,
) -> bool {
    let (from, row) = (start(rows, k), rows[k]);
    &&& 0 <= from <= row.end <= actions.len()
    &&& match row.common {
        None => from == row.end && needs_nothing(request, named),
        Some(common) => {
            &&& stands_for(common, request, named)
            &&& forall|i: int| from <= i < row.end ==> #[trigger] asked(request, common, actions, origins, i)
            &&& row.clean && platform_rows(named.1.conditional_sources@) ==> planned_paths(
                requested_paths(
                    (named.1.sources@, named.1.conditional_sources@, request.platform),
                    common.unit.reported, (common.dirs.0, crate::trusted::borrowed(&common.dirs.1)),
                ),
                actions.subrange(from, row.end),
            )
        },
    }
}

/// `actions` is the plan of `order`, one target after the other
/// ([`served`]). `clean` is whether the planner recorded no violation. If
/// it recorded one, any target can lack an action for a source, or have none.
/// [`crate::validate_planned_standards`] refuses a graph that still holds
/// one. `cabin check` drops some before that, and that it is called before a
/// plan is written rests on plain code.
///
/// No proof covers what the planner finds: `order` and what [`Given`]
/// holds; the object, language and instruction sets of a source; what a
/// compile reads of modules, header units and a precompiled header, and
/// whether it keeps the compiler wrapper; the assembler; the files of an
/// archive; and the files, flags, libraries, frameworks and languages of a
/// link. Nor does one cover that each compile or assembly is of a source
/// the target has, nor what the standard module and an [`Origin::Beside`]
/// are made from. The files that flags name are open too, so that this still
/// holds once `plan_for` has added them ([`lemma_finished`]). What the
/// request's maps hold rests on [`maps_valid`](super::unit::maps_valid), and
/// with it whether a target needs any action ([`needs_nothing`]).
pub closed spec fn fulfills(
    request: &PlanRequest, order: Seq<Named>, clean: bool, actions: Seq<BuildAction>,
) -> bool {
    exists|rows: Seq<Row>, origins: Seq<Origin>| {
        &&& rows.len() == order.len()
        &&& start(rows, rows.len() as int) == actions.len()
        &&& clean ==> all_clean(rows)
        &&& #[trigger] all_served(request, order, actions, rows, origins)
    }
}

pub(super) open spec fn all_clean(rows: Seq<Row>) -> bool {
    forall|k: int| 0 <= k < rows.len() ==> (#[trigger] rows[k]).clean
}

pub(super) open spec fn all_served(
    request: &PlanRequest, order: Seq<Named>, actions: Seq<BuildAction>, rows: Seq<Row>, origins: Seq<Origin>,
) -> bool {
    forall|k: int| 0 <= k < rows.len() ==> #[trigger] served(request, order[k], actions, rows, origins, k)
}

/// `actions` from `from` up to `end` are those of the target `named`, made
/// from the request and from the settings the target's compiles share, as
/// far as [`fulfills`] says.
/// `reported` is what its build script reported, as far as
/// [`maps_valid`](super::unit::maps_valid) holds. `dirs` are the directories
/// of its manifest and of that script's output, as the planner found them:
/// no proof covers that these directories are those of its package.
pub closed spec fn made_for(
    request: &PlanRequest, named: Named, actions: Seq<BuildAction>, from: int, end: int,
    reported: Option<&BuildScriptOutput>, dirs: (&Utf8Path, &Utf8Path),
) -> bool {
    exists|common: Common, origins: Seq<Origin>| {
        &&& stands_for(common, request, named)
        &&& reported == common.unit.reported
        &&& dirs == (common.dirs.0, crate::trusted::borrowed(&common.dirs.1))
        &&& #[trigger] all_asked(request, common, actions, origins, from, end)
    }
}

spec fn all_asked(
    request: &PlanRequest, common: Common, actions: Seq<BuildAction>, origins: Seq<Origin>, from: int, end: int,
) -> bool {
    forall|i: int| from <= i < end ==> #[trigger] asked(request, common, actions, origins, i)
}

/// The sources that a plan has of the target `named`: those its manifest
/// has for the platform and those its build script reported. They are none
/// here if the planner recorded a violation, which lets it leave one out, or
/// if a source depends on more than the platform, which no manifest has.
pub open spec fn needed(
    request: &PlanRequest, named: Named, clean: bool, reported: Option<&BuildScriptOutput>, dirs: (&Utf8Path, &Utf8Path),
) -> Seq<Seq<char>> {
    if clean && platform_rows(named.1.conditional_sources@) {
        requested_paths((named.1.sources@, named.1.conditional_sources@, request.platform), reported, dirs)
    } else {
        Seq::empty()
    }
}

/// Of a plan, `actions` from `from` up to `end` are those of `named`. Each
/// source it needs has an action that makes its object, and the last of
/// these actions takes that object.
pub open spec fn builds(
    request: &PlanRequest, named: Named, clean: bool, actions: Seq<BuildAction>, from: int,
    end: int,
) -> bool {
    &&& 0 <= from <= end <= actions.len()
    &&& from == end && needs_nothing(request, named)
        || exists|reported: Option<&BuildScriptOutput>, dirs: (&Utf8Path, &Utf8Path)| {
            &&& #[trigger] made_for(request, named, actions, from, end, reported, dirs)
            &&& planned_paths(needed(request, named, clean, reported, dirs), actions.subrange(from, end))
        }
}

/// Each target of a plan has its actions, after those of the target
/// before it.
pub proof fn lemma_builds(
    request: &PlanRequest, order: Seq<Named>, clean: bool, actions: Seq<BuildAction>,
) -> (ends: Seq<int>)
    requires
        fulfills(request, order, clean, actions),
    ensures
        ends.len() == order.len() + 1,
        ends[0] == 0,
        ends.last() == actions.len(),
        forall|k: int| 0 <= k < order.len()
            ==> #[trigger] builds(request, order[k], clean, actions, ends[k], ends[k + 1]),
{
    let (rows, origins) = choose|rows: Seq<Row>, origins: Seq<Origin>| {
        &&& rows.len() == order.len()
        &&& start(rows, rows.len() as int) == actions.len()
        &&& clean ==> all_clean(rows)
        &&& #[trigger] all_served(request, order, actions, rows, origins)
    };
    let ends = Seq::new(order.len() + 1, |k: int| start(rows, k));
    assert forall|k: int| 0 <= k < order.len() implies
        #[trigger] builds(request, order[k], clean, actions, ends[k], ends[k + 1]) by {
        assert(served(request, order[k], actions, rows, origins, k));
        assert(ends[k + 1] == rows[k].end);
        if let Some(common) = rows[k].common {
            let dirs = (common.dirs.0, crate::trusted::borrowed(&common.dirs.1));
            assert(all_asked(request, common, actions, origins, ends[k], ends[k + 1]));
            assert(made_for(request, order[k], actions, ends[k], ends[k + 1], common.unit.reported, dirs));
        }
    }
    ends
}

/// The files that a compile waits for: what its `provider_flags` and
/// `extra_flags` call for, and then what its search calls for, which is where a
/// quoted include starts, its `include_dirs` and its `system_include_dirs`.
#[cfg(verus_only)]
type Files = (
    spec_fn(Seq<String>, Seq<String>) -> Seq<Utf8PathBuf>,
    spec_fn(Option<Utf8PathBuf>, Seq<Utf8PathBuf>, Seq<Utf8PathBuf>) -> Seq<Utf8PathBuf>,
);

/// `after` is `before` with its `files`. Those of a link are open.
spec fn names_files(before: BuildAction, after: BuildAction, files: Files) -> bool {
    match (before, after) {
        (BuildAction::Compile(plain), BuildAction::Compile(named)) => {
            &&& named == (CompileAction { flag_files: named.flag_files, ..plain })
            &&& named.flag_files@ == (files.0)(plain.arguments.provider_flags@, plain.arguments.extra_flags@)
                + (files.1)(started(plain), plain.arguments.include_dirs@, plain.arguments.system_include_dirs@)
        },
        (BuildAction::Link(plain), BuildAction::Link(named)) =>
            named == (LinkAction { flag_files: named.flag_files, ..plain }),
        _ => after == before,
    }
}

/// A plan is still the plan of the request once `plan_for` has named those
/// files. The writer's theorem is about the actions after that. No proof
/// covers that the loop in `plan_for` does what [`names_files`] says.
proof fn lemma_finished(
    request: &PlanRequest, order: Seq<Named>, clean: bool, actions: Seq<BuildAction>, finished: Seq<BuildAction>,
    files: Files,
)
    requires
        fulfills(request, order, clean, actions),
        finished.len() == actions.len(),
        forall|i: int| 0 <= i < actions.len() ==> names_files(actions[i], #[trigger] finished[i], files),
    ensures
        fulfills(request, order, clean, finished),
{
    let (rows, origins) = choose|rows: Seq<Row>, origins: Seq<Origin>| {
        &&& rows.len() == order.len()
        &&& start(rows, rows.len() as int) == actions.len()
        &&& clean ==> all_clean(rows)
        &&& #[trigger] all_served(request, order, actions, rows, origins)
    };
    let sources = Seq::new(actions.len(), |i: int| finished_origin(origins[i], finished));
    assert forall|k: int| 0 <= k < rows.len() implies
        #[trigger] served(request, order[k], finished, rows, sources, k) by {
        assert(served(request, order[k], actions, rows, origins, k));
        let (from, end) = (start(rows, k), rows[k].end);
        if let Some(common) = rows[k].common {
            assert forall|i: int| from <= i < end implies #[trigger] asked(request, common, finished, sources, i) by {
                assert(asked(request, common, actions, origins, i));
                lemma_finished_asked(request, common, actions, origins, finished, sources, files, i);
            }
            let (part, named) = (actions.subrange(from, end), finished.subrange(from, end));
            assert forall|paths: Seq<Seq<char>>| #[trigger] planned_paths(paths, part) implies
                planned_paths(paths, named) by {
                lemma_finished_paths(paths, part, named, files);
            }
        }
    }
    assert(all_served(request, order, finished, rows, sources));
}

spec fn finished_origin(origin: Origin, finished: Seq<BuildAction>) -> Origin {
    match origin {
        Origin::Standard { last, std, compat, support, standard } => Origin::Standard {
            last,
            std: with_files_of(std, finished[last - 3]),
            compat: with_files_of(compat, finished[last - 1]),
            support,
            standard,
        },
        origin => origin,
    }
}

spec fn with_files_of(plain: CompileAction, action: BuildAction) -> CompileAction {
    match action {
        BuildAction::Compile(named) => CompileAction { flag_files: named.flag_files, ..plain },
        _ => plain,
    }
}

proof fn lemma_finished_asked(
    request: &PlanRequest, common: Common, actions: Seq<BuildAction>, origins: Seq<Origin>,
    finished: Seq<BuildAction>, sources: Seq<Origin>,
    files: Files, i: int,
)
    requires
        0 <= i < actions.len() == finished.len(),
        asked(request, common, actions, origins, i),
        sources[i] == finished_origin(origins[i], finished),
        forall|i: int| 0 <= i < actions.len() ==> names_files(actions[i], #[trigger] finished[i], files),
    ensures
        asked(request, common, finished, sources, i),
{
    assert(names_files(actions[i], finished[i], files));
    if let Origin::Standard { last, .. } = origins[i] {
        assert(names_files(actions[last], finished[last], files));
        assert(names_files(actions[last - 1], finished[last - 1], files));
        assert(names_files(actions[last - 2], finished[last - 2], files));
        assert(names_files(actions[last - 3], finished[last - 3], files));
        assert(names_files(actions[last - 4], finished[last - 4], files));
    }
}

proof fn lemma_finished_paths(
    paths: Seq<Seq<char>>, part: Seq<BuildAction>, named: Seq<BuildAction>,
    files: Files,
)
    requires
        planned_paths(paths, part),
        named.len() == part.len(),
        forall|i: int| 0 <= i < part.len() ==> names_files(part[i], #[trigger] named[i], files),
    ensures
        planned_paths(paths, named),
{
    assert forall|i: int| 0 <= i < paths.len() implies planned_path(#[trigger] paths[i], named) by {
        assert(planned_path(paths[i], part));
        let source = choose|source: Utf8PathBuf| path_text(source) == paths[i] && #[trigger] planned(source, part);
        let (action, input) = choose|action: int, input: int| #[trigger] placed_at(source, part, action, input);
        assert(names_files(part[action], named[action], files));
        assert(names_files(part.last(), named[named.len() - 1], files));
        assert(placed_at(source, named, action, input));
        assert(planned(source, named));
    }
}

/// Later actions change nothing about a row.
proof fn lemma_grown(
    request: &PlanRequest, order: Seq<Named>, actions: Seq<BuildAction>, rows: Seq<Row>, origins: Seq<Origin>,
    later: Seq<BuildAction>, sources: Seq<Origin>,
)
    requires
        all_served(request, order, actions, rows, origins),
        actions.is_prefix_of(later),
        origins.is_prefix_of(sources),
        origins.len() == actions.len(),
    ensures
        all_served(request, order, later, rows, sources),
{
    assert forall|k: int| 0 <= k < rows.len() implies #[trigger] served(request, order[k], later, rows, sources, k) by {
        assert(served(request, order[k], actions, rows, origins, k));
        let (from, end) = (start(rows, k), rows[k].end);
        assert(later.subrange(from, end) =~= actions.subrange(from, end));
        if let Some(common) = rows[k].common {
            assert forall|i: int| from <= i < end implies #[trigger] asked(request, common, later, sources, i) by {
                assert(asked(request, common, actions, origins, i));
                lemma_asked_grown(request, common, actions, origins, later, sources, i);
            }
        }
    }
}

proof fn lemma_asked_grown(
    request: &PlanRequest, common: Common, actions: Seq<BuildAction>, origins: Seq<Origin>,
    later: Seq<BuildAction>, sources: Seq<Origin>, i: int,
)
    requires
        0 <= i < actions.len() == origins.len(),
        asked(request, common, actions, origins, i),
        actions.is_prefix_of(later),
        origins.is_prefix_of(sources),
    ensures
        asked(request, common, later, sources, i),
{
    assert(later[i] == actions[i] && sources[i] == origins[i]);
    if let Origin::Standard { last, .. } = origins[i] {
        assert(later[last] == actions[last]);
        assert(later[last - 1] == actions[last - 1]);
        assert(later[last - 2] == actions[last - 2]);
        assert(later[last - 3] == actions[last - 3]);
        assert(later[last - 4] == actions[last - 4]);
    }
}

/// Why a plan holds.
#[cfg(verus_only)]
pub(super) ghost struct Evidence<'a> {
    rows: Seq<Row<'a>>,
    /// Of each action.
    origins: Seq<Origin>,
    /// Of the draft.
    draft: Origin,
}

pub(super) struct Plan<'a> {
    request: &'a PlanRequest<'a>,
    /// Each target to build, after those it depends on.
    order: &'a [Named<'a>],
    /// How many of `order` are done, and how many actions they took.
    turn: usize,
    first: usize,
    /// Whether no violation was known when each of them was done.
    clean: bool,
    /// The target whose turn it is, once it has begun.
    current: Option<Common<'a>>,
    /// The compile that the planner is working on.
    draft: Option<CompileAction>,
    actions: Vec<BuildAction>,
}

impl<'a> Plan<'a> {
    spec fn backed(self, by: Evidence<'a>) -> bool {
        &&& self.turn == by.rows.len() <= self.order@.len()
        &&& self.first == start(by.rows, self.turn as int)
        &&& 0 <= self.first <= self.actions@.len() == by.origins.len()
        &&& all_served(self.request, self.order@, self.actions@, by.rows, by.origins)
        &&& self.clean ==> all_clean(by.rows)
        &&& self.first < self.actions@.len() ==> self.current is Some
        &&& self.draft is Some ==> self.current is Some
        &&& self.current matches Some(common) ==> {
            &&& self.turn < self.order@.len()
            &&& stands_for(common, self.request, self.order@[self.turn as int])
            &&& forall|i: int| self.first <= i < self.actions@.len()
                ==> #[trigger] asked(self.request, common, self.actions@, by.origins, i)
            &&& self.draft matches Some(action) ==> self.drafted(common, action, by.draft)
        }
    }

    spec fn drafted(self, common: Common, action: CompileAction, origin: Origin) -> bool {
        origin matches Origin::Source { plain, source } && {
            &&& standard_for(common.standards, *common.target, source.language) matches Some(standard)
                && compiles(plain, self.request, common, source, standard)
            &&& extends(action, plain)
            &&& action.compiler_wrapper == plain.compiler_wrapper || action.compiler_wrapper is None
            &&& action.arguments.provider_flags == plain.arguments.provider_flags
        }
    }

    /// Each function here keeps this. The plain ones below only read a plan:
    /// one that changed it could break this without failing a proof.
    pub(super) closed spec fn holds(self) -> bool {
        exists|by: Evidence| self.backed(by)
    }

    spec fn evidence(self) -> Evidence<'a> {
        choose|by: Evidence| self.backed(by)
    }

    pub(super) closed spec fn request(self) -> &'a PlanRequest<'a> {
        self.request
    }

    pub(super) closed spec fn order(self) -> Seq<Named<'a>> {
        self.order@
    }

    pub(super) open spec fn keeps(self, before: Self) -> bool {
        self.holds() && self.request() == before.request() && self.order() == before.order()
    }

    pub(super) fn new(request: &'a PlanRequest<'a>, order: &'a [Named<'a>]) -> (plan: Self)
        ensures
            plan.holds(),
            plan.request() == request,
            plan.order() == order@,
    {
        let plan = Plan {
            request,
            order,
            turn: 0,
            first: 0,
            clean: true,
            current: None,
            draft: None,
            actions: Vec::new(),
        };
        assert(plan.backed(Evidence { rows: Seq::empty(), origins: Seq::empty(), draft: Origin::Beside }));
        plan
    }

    /// Pass over the next target if it needs no action.
    pub(super) fn pass(&mut self)
        requires old(self).holds(),
        ensures final(self).keeps(*old(self)),
    {
        if self.current.is_some() || self.turn >= self.order.len() {
            return;
        }
        let (id, target) = self.order[self.turn];
        let supplied = match unit(self.request, id).reported {
            Some(reported) => reported.external,
            None => false,
        };
        if !target.kind.is_header_only() && !supplied {
            return;
        }
        let ghost by = self.evidence();
        self.turn += 1;
        proof { self.lemma_row(by, Row { common: None, end: self.first as int, clean: true }); };
    }

    /// A served target gets the next row.
    proof fn lemma_row(self, by: Evidence<'a>, row: Row<'a>)
        requires
            self.turn == by.rows.len() + 1 <= self.order@.len(),
            all_served(self.request, self.order@, self.actions@, by.rows, by.origins),
            served(self.request, self.order@[by.rows.len() as int], self.actions@, by.rows.push(row), by.origins, by.rows.len() as int),
            self.first == row.end == self.actions@.len() == by.origins.len(),
            self.clean ==> row.clean && all_clean(by.rows),
            self.current is None && self.draft is None,
        ensures
            self.holds(),
    {
        let rows = by.rows.push(row);
        assert forall|k: int| 0 <= k < rows.len() implies
            #[trigger] served(self.request, self.order@[k], self.actions@, rows, by.origins, k) by {
            if k < by.rows.len() {
                assert(served(self.request, self.order@[k], self.actions@, by.rows, by.origins, k));
                assert(rows[k] == by.rows[k]);
                assert(k > 0 ==> rows[k - 1] == by.rows[k - 1]);
            }
        }
        assert(self.backed(Evidence { rows, ..by }));
    }

    /// Begin the next target.
    pub(super) fn begin(&mut self, given: Given<'a>)
        requires old(self).holds(),
        ensures final(self).keeps(*old(self)),
    {
        if self.current.is_some() || self.turn >= self.order.len() {
            return;
        }
        let (id, target) = self.order[self.turn];
        let common = common(self.request, id, target, given);
        assert(puts_together(common, self.request, *id, target, given));
        let ghost by = self.evidence();
        self.current = Some(common);
        assert(self.backed(by));
    }

    /// Start on the compile of `source`.
    pub(super) fn draft(&mut self, source: &PreparedSource) -> (result: Result<(), Refusal>)
        requires old(self).holds(),
        ensures final(self).keeps(*old(self)),
    {
        let Some(common) = &self.current else { return Ok(()) };
        let action = compile_action(self.request, common, source)?;
        let ghost by = self.evidence();
        self.draft = Some(action);
        assert(self.backed(Evidence { draft: Origin::Source { plain: action, source: *source }, ..by }));
        Ok(())
    }

    /// GCC reads its precompiled header through no compiler cache but ccache.
    pub(super) fn drop_wrapper(&mut self)
        requires old(self).holds(),
        ensures final(self).keeps(*old(self)),
    {
        let ghost by = self.evidence();
        if let Some(mut action) = self.draft.take() {
            action.compiler_wrapper = None;
            self.draft = Some(action);
        }
        assert(self.backed(by));
    }

    pub(super) fn read_header(&mut self, header: Box<PrecompiledHeader>)
        requires old(self).holds(),
        ensures final(self).keeps(*old(self)),
    {
        let ghost by = self.evidence();
        if let Some(mut action) = self.draft.take() {
            action.pch = Some(PchUse::Binary(header));
            self.draft = Some(action);
        }
        assert(self.backed(by));
    }

    pub(super) fn import_units(
        &mut self, files: Vec<Utf8PathBuf>, map: Option<Box<HeaderMap>>, template: &CompileAction,
    )
        requires old(self).holds(),
        ensures final(self).keeps(*old(self)),
    {
        let ghost by = self.evidence();
        if let Some(mut action) = self.draft.take() {
            header_units::consume(&mut action, files, map, template);
            self.draft = Some(action);
        }
        assert(self.backed(by));
    }

    /// Add the draft, with its scan if it reads modules, and record it in
    /// `commands` if a `directory` is given. Fails with the path of the
    /// module map if GCC cannot read that path.
    pub(super) fn place(
        &mut self, objects: &mut Vec<Utf8PathBuf>, units: &mut Vec<CollateUnit>,
        modules: Option<(&ModuleSupport, bool, Utf8PathBuf)>, commands: &mut Vec<CompileCommand>,
        directory: Option<Utf8PathBuf>,
    ) -> (result: Result<Place, Utf8PathBuf>)
        requires old(self).holds(),
        ensures final(self).keeps(*old(self)),
    {
        let ghost by = self.evidence();
        let Some(draft) = self.draft.take() else {
            assert(self.backed(by));
            return Ok(Place::Missing);
        };
        let (action, scan) =
            match complete(self.request.dialect, draft, units, modules, commands, directory) {
                Ok(completed) => completed,
                Err(map) => {
                    assert(self.backed(by));
                    return Err(map);
                },
            };
        let ghost (actions, scanned, plain) = (self.actions@, scan is Some, by.draft->Source_plain);
        proof {
            lemma_extends(action, draft, plain);
            assert(completes(action, plain, self.request.dialect));
        }
        let place = append_compile(&mut self.actions, self.first, objects, action, scan);
        proof {
            let made = seq![by.draft];
            self.lemma_added(actions, by, if scanned { made.push(Origin::Beside) } else { made });
        }
        Ok(place)
    }

    /// Add the compile of a header that later compiles read precompiled.
    pub(super) fn precompile(&mut self, mut action: CompileAction, header: Box<PrecompiledHeader>)
        requires old(self).holds(),
        ensures final(self).keeps(*old(self)),
    {
        if self.current.is_none() {
            return;
        }
        action.mode = CompileMode::Precompile(header);
        let ghost (actions, by) = (self.actions@, self.evidence());
        self.actions.push(BuildAction::Compile(action));
        proof {
            self.lemma_added(actions, by, seq![Origin::Beside]);
        };
    }

    /// [`header_units::attach`]
    pub(super) fn header_unit(
        &mut self, template: CompileAction, source: Utf8PathBuf, object: Utf8PathBuf, system: bool,
        linked: Option<Utf8PathBuf>, imports: Vec<Utf8PathBuf>,
    ) -> (result: Result<(), Utf8PathBuf>)
        requires old(self).holds(),
        ensures final(self).keeps(*old(self)),
    {
        if self.current.is_none() {
            return Ok(());
        }
        let ghost (actions, by) = (self.actions@, self.evidence());
        let result = header_units::attach(&mut self.actions, template, source, object, system, linked, imports);
        proof {
            let more = self.actions@.len() > actions.len();
            self.lemma_added(actions, by, if more { seq![Origin::Beside] } else { seq![] });
        }
        result
    }

    /// [`std_module::attach`]
    pub(super) fn standard_module(
        &mut self, dependencies: &mut Vec<(Utf8PathBuf, bool)>, support: &ModuleSupport, std: CompileAction,
        compat: CompileAction, standard: String,
    ) -> (result: Result<(), Utf8PathBuf>)
        requires old(self).holds(),
        ensures final(self).keeps(*old(self)),
    {
        if self.current.is_none() {
            return Ok(());
        }
        let ghost (actions, by) = (self.actions@, self.evidence());
        let ghost last = actions.len() + 4int;
        let ghost origin = Origin::Standard { last, std, compat, support: *support, standard };
        let result = std_module::attach(&mut self.actions, dependencies, support, std, compat, standard);
        proof {
            let more = self.actions@.len() - actions.len();
            assert(self.actions@.take(actions.len() as int) =~= actions);
            self.lemma_added(actions, by, Seq::new(more as nat, |_i: int| origin));
        }
        result
    }

    pub(super) fn collate(&mut self, action: CollateAction)
        requires old(self).holds(),
        ensures final(self).keeps(*old(self)),
    {
        if self.current.is_none() {
            return;
        }
        let ghost (actions, by) = (self.actions@, self.evidence());
        self.actions.push(BuildAction::Collate(action));
        proof {
            self.lemma_added(actions, by, seq![Origin::Beside]);
        };
    }

    pub(super) fn assemble(
        &mut self, objects: &mut Vec<Utf8PathBuf>, source: &PreparedAssembly, assembler: Utf8PathBuf,
    ) -> (place: Place)
        requires old(self).holds(),
        ensures final(self).keeps(*old(self)),
    {
        let Some(common) = &self.current else { return Place::Missing };
        let action = assemble_action(self.request, common, source, assembler);
        let ghost (actions, by) = (self.actions@, self.evidence());
        let place = place_assembly(&mut self.actions, self.first, objects, action);
        proof {
            self.lemma_added(actions, by, seq![Origin::Assembly { source: *source, assembler }]);
        }
        place
    }

    /// End a library with the archive of its objects.
    pub(super) fn archive(&mut self, library: Utf8PathBuf, objects: Vec<Utf8PathBuf>)
        requires old(self).holds(),
        ensures final(self).keeps(*old(self)),
    {
        let Some(common) = &self.current else { return };
        if !matches!(common.target.kind, TargetKind::Library) {
            return;
        }
        let ghost origin = Origin::Archive { library, objects };
        let action = archive_action(self.request, library, objects);
        let ghost (actions, by) = (self.actions@, self.evidence());
        finish_archive(&mut self.actions, action);
        proof {
            self.lemma_added(actions, by, seq![origin]);
        };
    }

    /// End a target of another kind with a link, and give the file that a
    /// dependent's link takes. `libraries` follow the objects.
    pub(super) fn link(
        &mut self, languages: &[SourceLanguage], parts: Parts, libraries: Vec<Utf8PathBuf>,
    ) -> (result: Result<Utf8PathBuf, Unlinkable>)
        requires old(self).holds(),
        ensures final(self).keeps(*old(self)),
    {
        let Some(common) = &self.current else { return Err(Unlinkable::Driver) };
        let kind = common.target.kind;
        if matches!(kind, TargetKind::Library) {
            return Err(Unlinkable::Driver);
        }
        let ghost taken = parts;
        let action = link_action(self.request, kind, languages, parts)?;
        let file = linked_as(&action, kind);
        let ghost (actions, by) = (self.actions@, self.evidence());
        let ghost origin = Origin::Link { plain: action, languages: languages@, parts: taken };
        finish_link(&mut self.actions, action, libraries);
        proof {
            self.lemma_added(actions, by, seq![origin]);
        }
        Ok(file)
    }

    /// End the turn of the target, unless one of its sources has no action
    /// that makes its object, or its last action does not take that object
    /// ([`check_manifest_sources`]): then give the first such source.
    pub(super) fn end(
        &mut self, places: &[Place], violations: &[StandardViolation], assembler: Option<AssemblySyntax>,
    ) -> (missing: Option<usize>)
        requires old(self).holds(),
        ensures final(self).keeps(*old(self)),
    {
        let Some(common) = &self.current else { return None };
        let target = self.order[self.turn].1;
        let missing = check_manifest_sources(
            (&target.sources, &target.conditional_sources, &self.request.platform),
            common.unit.reported,
            (common.dirs.0, common.dirs.1.as_path()),
            places,
            (target_actions(&self.actions, self.first), violations),
            self.request.toolchain,
            assembler,
        );
        if missing.is_some() {
            return missing;
        }
        let ghost by = self.evidence();
        let ghost row = Row { common: self.current, end: self.actions@.len() as int, clean: violations@.len() == 0 };
        self.current = None;
        self.draft = None;
        self.turn += 1;
        self.first = self.actions.len();
        self.clean = self.clean && violations.is_empty();
        proof { self.lemma_row(by, row); }
        None
    }

    /// The actions, once every target is done. `violations` are those of
    /// the whole plan, so they hold each that [`Self::end`] was given. The
    /// planner can add the archives of an export after them.
    pub(super) fn finish(self, violations: &[StandardViolation]) -> (actions: Option<Vec<BuildAction>>)
        requires self.holds(),
        ensures
            actions matches Some(actions) ==> fulfills(self.request(), self.order(), violations@.len() == 0, actions@),
    {
        let lost = violations.is_empty() && !self.clean;
        if lost || self.turn < self.order.len() {
            return None;
        }
        let ghost by = self.evidence();
        assert(all_served(self.request, self.order@, self.actions@, by.rows, by.origins));
        Some(self.actions)
    }

    /// The plan still holds if it had `actions` before and what it has
    /// more is asked for, from `origins`.
    proof fn lemma_added(self, actions: Seq<BuildAction>, by: Evidence<'a>, origins: Seq<Origin>)
        requires
            self.turn == by.rows.len() < self.order@.len(),
            self.first == start(by.rows, self.turn as int),
            0 <= self.first <= actions.len() == by.origins.len(),
            self.actions@.len() == actions.len() + origins.len(),
            actions.is_prefix_of(self.actions@),
            all_served(self.request, self.order@, actions, by.rows, by.origins),
            self.clean ==> all_clean(by.rows),
            self.current matches Some(common) && {
                &&& stands_for(common, self.request, self.order@[self.turn as int])
                &&& forall|i: int| self.first <= i < actions.len()
                    ==> #[trigger] asked(self.request, common, actions, by.origins, i)
                &&& forall|i: int| actions.len() <= i < self.actions@.len()
                    ==> #[trigger] asked(self.request, common, self.actions@, by.origins + origins, i)
                &&& self.draft matches Some(action) ==> self.drafted(common, action, by.draft)
            },
        ensures
            self.holds(),
    {
        let after = by.origins + origins;
        lemma_grown(self.request, self.order@, actions, by.rows, by.origins, self.actions@, after);
        let common = self.current.unwrap();
        assert forall|i: int| self.first <= i < self.actions@.len() implies
            #[trigger] asked(self.request, common, self.actions@, after, i) by {
            if i < actions.len() {
                assert(asked(self.request, common, actions, by.origins, i));
                lemma_asked_grown(self.request, common, actions, by.origins, self.actions@, after, i);
            }
        }
        assert(self.backed(Evidence { origins: after, ..by }));
    }
}

} // verus!

/// What the planner reads of the plan.
impl Plan<'_> {
    pub(super) fn actions(&self) -> &[BuildAction] {
        &self.actions
    }

    /// The target that has begun.
    pub(super) fn common(&self) -> &Common<'_> {
        self.current.as_ref().expect("the planner began a target")
    }

    /// The compile that [`Self::draft`] started.
    pub(super) fn compile(&self) -> &CompileAction {
        self.draft.as_ref().expect("the planner drafted a compile")
    }
}
