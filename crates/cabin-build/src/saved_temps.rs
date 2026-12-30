//! What a build does about `-save-temps`.
//!
//! A compiler with this flag compiles what it reads back from the files
//! it keeps.  It can name them after the source's file name alone, so
//! two compiles at once could swap their sources: a check of an invalid
//! source could pass, and leave its stamp.  GCC takes a name for those
//! files from version 11 on, so each of its compiles gets its own.
//! Other compilers have no such option, so a build runs one job at a
//! time if two of their compiles would name the files alike.
//!
//! The text that a compiler keeps of a header has lost the macros the
//! header defines, so no header is precompiled with this flag.
//!
//! What Clang compiles from a module interface or a header unit refers
//! to the text it kept, which each importer reads again.  One job at a
//! time does not help there, so no two of them may share that file.

use std::collections::HashSet;

#[cfg(verus_only)]
use cabin_core::language_standard::language_of;
use cabin_core::{CompilerKind, SourceLanguage, ToolchainDetectionReport};
use cabin_driver::{
    BuildAction, CompileAction, CompileArguments, CompileMode, ModuleFormat, PchFormat, path_str,
    with_file_name,
};
#[cfg(verus_only)]
use cabin_driver::{file_stem, lower::words, path_text, sibling};
use vstd::prelude::verus;
#[cfg(verus_only)]
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::{std_specs::hash::hash_set_inv, utf8::encode_utf8};

use crate::trusted::fold;
#[cfg(verus_only)]
use crate::trusted::{borrowed, lowercase};
use crate::{BuildError, BuildGraph};

verus! {

/// Whether `flag` is a spelling of `-save-temps`.  `clang-cl` takes it
/// behind `/clang:` alone, and ignores the others with a warning.  GCC
/// takes `--save-temps` from `--sa` on.
pub open spec fn flag_saves_temps(flag: Seq<char>, clang_cl: bool) -> bool {
    let bytes = encode_utf8(flag);
    if clang_cl {
        ||| b"/clang:-save-temps"@.is_prefix_of(bytes)
        ||| b"/clang:--save-temps"@.is_prefix_of(bytes)
        ||| b"-clang:-save-temps"@.is_prefix_of(bytes)
        ||| b"-clang:--save-temps"@.is_prefix_of(bytes)
    } else {
        ||| b"-save-temps"@.is_prefix_of(bytes)
        ||| b"--save-temps"@.is_prefix_of(bytes)
        ||| b"--sa"@.is_prefix_of(bytes) && bytes.is_prefix_of(b"--save-temps"@)
    }
}

fn is_save_temps(flag: &str, clang_cl: bool) -> (saves: bool)
    ensures saves == flag_saves_temps(flag@, clang_cl),
{
    let flag = flag.as_bytes();
    if clang_cl {
        starts_with(flag, b"/clang:-save-temps") || starts_with(flag, b"/clang:--save-temps")
            || starts_with(flag, b"-clang:-save-temps") || starts_with(flag, b"-clang:--save-temps")
    } else {
        starts_with(flag, b"-save-temps") || starts_with(flag, b"--save-temps")
            || starts_with(flag, b"--sa") && starts_with(b"--save-temps", flag)
    }
}

fn starts_with(bytes: &[u8], start: &[u8]) -> (starts: bool)
    ensures starts == start@.is_prefix_of(bytes@),
{
    let starts = bytes.starts_with(start);
    proof {
        if starts {
            assert(bytes@.subrange(0, start@.len() as int) =~= start@);
        } else if start@.is_prefix_of(bytes@) {
            assert forall|i: int| 0 <= i < start@.len() implies start@[i] == #[trigger] bytes@[i] by {
                assert(bytes@.subrange(0, start@.len() as int)[i] == start@[i]);
            }
        }
    }
    starts
}

/// Whether `flag` asks for the directory of the object.
pub open spec fn flag_saves_beside(flag: Seq<char>) -> bool {
    ||| flag == "-save-temps=obj"@
    ||| flag == "--save-temps=obj"@
    ||| flag == "/clang:-save-temps=obj"@
    ||| flag == "/clang:--save-temps=obj"@
    ||| flag == "-clang:-save-temps=obj"@
    ||| flag == "-clang:--save-temps=obj"@
}

/// The last spelling of `-save-temps` in `flags`, which is the one that
/// counts.
pub open spec fn last_saving(flags: Seq<String>, clang_cl: bool) -> Option<Seq<char>>
    decreases flags.len(),
{
    if flags.len() == 0 {
        None
    } else if flag_saves_temps(flags.last()@, clang_cl) {
        Some(flags.last()@)
    } else {
        last_saving(flags.drop_last(), clang_cl)
    }
}

fn last_save_temps(flags: &[String], clang_cl: bool) -> (last: Option<&String>)
    ensures last.deep_view() == last_saving(flags@, clang_cl),
{
    let mut last = None;
    for flag in seen: flags
        invariant last.deep_view() == last_saving(flags@.take(seen.index() as int), clang_cl),
    {
        assert(flags@.take(seen.index() + 1).drop_last() =~= flags@.take(seen.index() as int));
        if is_save_temps(flag, clang_cl) {
            last = Some(flag);
        }
    }
    assert(flags@.take(flags@.len() as int) =~= flags@);
    last
}

/// [`last_saving`] for the flags of `c` that Cabin does not write
/// itself, in the order of its command.  A scan keeps no files.
pub open spec fn saving_flag(c: CompileAction) -> Option<Seq<char>> {
    match last_saving(c.arguments.extra_flags@, c.clang_cl) {
        _ if c.mode is Scan => None,
        None => last_saving(c.arguments.provider_flags@, c.clang_cl),
        flag => flag,
    }
}

fn save_temps_flag(c: &CompileAction) -> (flag: Option<&String>)
    ensures flag.deep_view() == saving_flag(*c),
{
    match last_save_temps(&c.arguments.extra_flags, c.clang_cl) {
        _ if matches!(c.mode, CompileMode::Scan { .. }) => None,
        None => last_save_temps(&c.arguments.provider_flags, c.clang_cl),
        flag => flag,
    }
}

/// What the [`saving_flag`] of `c` says to [`flag_saves_beside`].
pub open spec fn saves_beside(c: CompileAction) -> Option<bool> {
    match saving_flag(c) {
        Some(flag) => Some(flag_saves_beside(flag)),
        None => None,
    }
}

fn compile_saves_beside(c: &CompileAction) -> (beside: Option<bool>)
    ensures beside == saves_beside(*c),
{
    let flag = save_temps_flag(c)?.as_str();
    Some(
        flag == "-save-temps=obj" || flag == "--save-temps=obj" || flag == "/clang:-save-temps=obj"
            || flag == "/clang:--save-temps=obj" || flag == "-clang:-save-temps=obj" || flag
            == "-clang:--save-temps=obj",
    )
}

/// Whether `flag` makes GCC preprocess in a step of its own, as
/// `-save-temps` does.  It takes a long option from the first letters on
/// that no other option starts with.
pub open spec fn flag_splits_gcc(flag: Seq<char>, language: SourceLanguage) -> bool {
    let bytes = encode_utf8(flag);
    ||| flag == "-no-integrated-cpp"@
    ||| b"--no-i"@.is_prefix_of(bytes) && bytes.is_prefix_of(b"--no-integrated-cpp"@)
    ||| language is C && {
        ||| flag == "-traditional-cpp"@
        ||| b"--traditional-"@.is_prefix_of(bytes) && bytes.is_prefix_of(b"--traditional-cpp"@)
    }
}

fn splits_gcc(flag: &str, language: SourceLanguage) -> (splits: bool)
    ensures splits == flag_splits_gcc(flag@, language),
{
    let bytes = flag.as_bytes();
    flag == "-no-integrated-cpp" || starts_with(bytes, b"--no-i") && starts_with(
        b"--no-integrated-cpp",
        bytes,
    ) || matches!(language, SourceLanguage::C) && (flag == "-traditional-cpp" || starts_with(
        bytes,
        b"--traditional-",
    ) && starts_with(b"--traditional-cpp", bytes))
}

/// Whether a compile of `c` with `flag` precompiles a header without the
/// macros it defines: GCC and Clang then compile its preprocessed text,
/// which has none.  `cl` ignores the flags.
pub open spec fn flag_loses_macros(flag: Seq<char>, c: CompileAction) -> bool {
    c.mode matches CompileMode::Precompile(pch) && match pch.format {
        PchFormat::Gcc => flag_saves_temps(flag, false) || flag_splits_gcc(flag, language_of(c.standard)),
        PchFormat::Clang => flag_saves_temps(flag, false),
        PchFormat::Msvc => c.clang_cl && flag_saves_temps(flag, true),
    }
}

/// One of `flags` that is a reason for [`flag_loses_macros`], if any is.
fn losing_flag<'a>(flags: &'a [String], c: &CompileAction) -> (found: Option<&'a String>)
    ensures
        match found {
            Some(flag) => words(flags@).contains(flag@) && flag_loses_macros(flag@, *c),
            None => forall|word: Seq<char>| #[trigger] words(flags@).contains(word)
                ==> !flag_loses_macros(word, *c),
        },
{
    for flag in seen: flags
        invariant forall|i: int| 0 <= i < seen.index() ==> !flag_loses_macros(#[trigger] flags@[i]@, *c),
    {
        let CompileMode::Precompile(pch) = &c.mode else { return None };
        let loses = match pch.format {
            PchFormat::Gcc => is_save_temps(flag, false) || splits_gcc(flag, c.standard.language()),
            PchFormat::Clang => is_save_temps(flag, false),
            PchFormat::Msvc => c.clang_cl && is_save_temps(flag, true),
        };
        if loses {
            assert(words(flags@)[seen.index() as int] == flag@);
            return Some(flag);
        }
    }
    None
}

/// Whether `c` has `flag` from elsewhere than Cabin.
pub open spec fn has_raw_flag(c: CompileAction, flag: Seq<char>) -> bool {
    words(c.arguments.provider_flags@).contains(flag) || words(c.arguments.extra_flags@).contains(flag)
}

/// Whether `action` precompiles a header without its macros.
pub open spec fn loses_macros(action: BuildAction) -> bool {
    action matches BuildAction::Compile(c) && exists|flag: Seq<char>| #[trigger]
        has_raw_flag(c, flag) && flag_loses_macros(flag, c)
}

/// Refuse a graph that precompiles a header without its macros, which
/// no compiler reports.
///
/// # Errors
/// [`BuildError::PchLosesMacros`] for the first such header, with a flag
/// that is the reason.
pub fn validate_precompiled_macros(graph: &BuildGraph) -> (result: Result<(), BuildError>)
    ensures
        match result {
            Ok(()) => forall|i: int| 0 <= i < graph.actions@.len()
                ==> !loses_macros(#[trigger] graph.actions@[i]),
            Err(error) => {
                &&& error matches BuildError::PchLosesMacros { header, flag }
                &&& exists|i: int| 0 <= i < graph.actions@.len()
                    && (#[trigger] graph.actions@[i] matches BuildAction::Compile(c)
                        && (c.mode matches CompileMode::Precompile(pch) && pch.header == header)
                        && has_raw_flag(c, flag@) && flag_loses_macros(flag@, c))
                    && forall|j: int| 0 <= j < i ==> !loses_macros(#[trigger] graph.actions@[j])
            },
        },
{
    for action in seen: &graph.actions
        invariant forall|i: int| 0 <= i < seen.index() ==> !loses_macros(#[trigger] graph.actions@[i]),
    {
        let BuildAction::Compile(c) = action else { continue };
        let CompileMode::Precompile(pch) = &c.mode else { continue };
        let flag = match losing_flag(&c.arguments.provider_flags, c) {
            None => losing_flag(&c.arguments.extra_flags, c),
            flag => flag,
        };
        if let Some(flag) = flag {
            return Err(BuildError::PchLosesMacros { header: pch.header.clone(), flag: flag.clone() });
        }
    }
    Ok(())
}

/// Whether the compiler of `language` is a GCC with `-dumpbase-ext`.
pub open spec fn names_temps(report: ToolchainDetectionReport, language: SourceLanguage) -> bool {
    let compiler = match language {
        SourceLanguage::C => report.cc,
        SourceLanguage::Cxx => report.cxx,
    };
    compiler matches Some(found) && found.identity.kind == CompilerKind::Gcc && (
    found.identity.version matches Some(version) && version.major >= 11)
}

fn compiler_names_temps(report: &ToolchainDetectionReport, language: SourceLanguage) -> (names: bool)
    ensures names == names_temps(*report, language),
{
    let compiler = match language {
        SourceLanguage::C => &report.cc,
        SourceLanguage::Cxx => &report.cxx,
    };
    match compiler {
        Some(found) => matches!(found.identity.kind, CompilerKind::Gcc)
            && matches!(&found.identity.version, Some(version) if version.major >= 11),
        None => false,
    }
}

/// The options that name what GCC keeps for `c` after its object without
/// the `.o`.  A build already names those files so, unless the flag asks
/// for the working directory.  A check gets other names: it also writes
/// coverage notes, which would replace those of the build.  `-c` keeps
/// GCC from adding the source's name to them.
pub open spec fn name_words(c: CompileAction) -> Seq<Seq<char>> {
    let object = path_text(c.object);
    seq![
        "-c"@,
        "-dumpbase"@,
        if c.mode is SyntaxOnly { object + ".syntax"@ } else { object },
        "-dumpbase-ext"@,
        ".o"@,
    ]
}

fn name_options(c: &CompileAction) -> (options: Vec<String>)
    ensures words(options@) == name_words(*c),
{
    let mut name = path_str(&c.object).to_owned();
    if matches!(c.mode, CompileMode::SyntaxOnly { .. }) {
        name.push_str(".syntax");
    }
    let options =
        vec!["-c".to_owned(), "-dumpbase".to_owned(), name, "-dumpbase-ext".to_owned(), ".o".to_owned()];
    assert(words(options@) =~= name_words(*c));
    options
}

/// Whether the raw flags of `c` end with its [`name_words`].
/// No two compiles of a build write the same object.
pub open spec fn has_name(c: CompileAction) -> bool {
    name_words(c).is_suffix_of(words(c.arguments.extra_flags@))
}

fn compile_has_name(c: &CompileAction) -> (has: bool)
    ensures has == has_name(*c),
{
    let flags = c.arguments.extra_flags.as_slice();
    let name = name_options(c);
    let has = flags.ends_with(name.as_slice());
    proof {
        let (all, end) = (words(flags@), words(name@));
        let from = all.len() - end.len();
        if has {
            assert(all.subrange(from, all.len() as int) =~= end);
        } else if end.is_suffix_of(all) {
            assert forall|i: int| 0 <= i < end.len() implies name@[i]@ == #[trigger] flags@[from + i]@ by {
                assert(all.subrange(from, all.len() as int)[i] == end[i]);
            }
        }
    }
    has
}

/// The arguments of `compile` without the names that
/// [`BuildGraph::name_temps`] gave it, for another compile to use.
#[must_use]
pub fn arguments_without_name(compile: CompileAction) -> (arguments: CompileArguments)
    ensures
        arguments == (CompileArguments {
            extra_flags: arguments.extra_flags,
            ..compile.arguments
        }),
        ({
            let (before, after) = (words(compile.arguments.extra_flags@), words(arguments.extra_flags@));
            if has_name(compile) {
                before == after + name_words(compile)
            } else {
                after == before
            }
        }),
{
    let named = compile_has_name(&compile);
    let mut arguments = compile.arguments;
    if named {
        let ghost before = words(arguments.extra_flags@);
        let kept = arguments.extra_flags.len() - 5;
        arguments.extra_flags.truncate(kept);
        assert(before =~= words(arguments.extra_flags@) + before.subrange(kept as int, before.len() as int));
    }
    arguments
}

/// `after` is `before`, with [`name_words`] behind the raw flags of a
/// compile that keeps its temporary files, if its compiler takes them.
pub open spec fn named(
    report: ToolchainDetectionReport,
    before: BuildAction,
    after: BuildAction,
) -> bool {
    match before {
        BuildAction::Compile(plain) if saves_beside(plain) is Some
            && names_temps(report, language_of(plain.standard)) => {
            &&& after matches BuildAction::Compile(c)
            &&& has_name(c)
            &&& words(c.arguments.extra_flags@) == words(plain.arguments.extra_flags@)
                + name_words(plain)
            &&& c == (CompileAction {
                arguments: CompileArguments {
                    extra_flags: c.arguments.extra_flags, ..plain.arguments
                },
                ..plain
            })
        },
        _ => after == before,
    }
}

fn name_action(report: &ToolchainDetectionReport, action: BuildAction) -> (after: BuildAction)
    ensures named(*report, action, after),
{
    match action {
        BuildAction::Compile(mut compile) => {
            if compile_saves_beside(&compile).is_some()
                && compiler_names_temps(report, compile.standard.language()) {
                let ghost plain = words(compile.arguments.extra_flags@);
                let ghost name = name_words(compile);
                compile.arguments.extra_flags.append(&mut name_options(&compile));
                let ghost all = words(compile.arguments.extra_flags@);
                assert(all =~= plain + name);
                assert(all.subrange(plain.len() as int, all.len() as int) =~= name);
            }
            BuildAction::Compile(compile)
        },
        other => other,
    }
}

/// Where `c` keeps its files if it has no name of its own for them, up
/// to their extensions, or `None` if it keeps none: at the source's file
/// name in the working directory, or beside the object.  `clang-cl`
/// takes a directory from `-o` alone, which only a header unit gets.
pub open spec fn kept_name(c: CompileAction) -> Option<Seq<char>> {
    let stem = match file_stem(borrowed(&c.source)) {
        Some(stem) => stem,
        None => ""@,
    };
    match saves_beside(c) {
        None => None,
        Some(true) if c.mode is HeaderUnit || c.mode is Object && !c.clang_cl => Some(
            path_text(sibling(borrowed(&c.object), stem)),
        ),
        _ => Some(stem),
    }
}

fn kept_name_of(c: &CompileAction) -> (name: Option<String>)
    ensures name.deep_view() == kept_name(*c),
{
    let beside = compile_saves_beside(c)?;
    let stem = c.source.as_path().file_stem().unwrap_or("");
    let own_directory = match c.mode {
        CompileMode::HeaderUnit { .. } => true,
        CompileMode::Object => !c.clang_cl,
        _ => false,
    };
    Some(
        if beside && own_directory {
            path_str(&with_file_name(c.object.as_path(), stem)).to_owned()
        } else {
            stem.to_owned()
        },
    )
}

/// The [`kept_name`] of a compile without names of its own.  In
/// lowercase, because a file system can ignore the case.
pub open spec fn shared_name(action: BuildAction) -> Option<Seq<char>> {
    match action {
        BuildAction::Compile(c) if !has_name(c) => match kept_name(c) {
            Some(name) => Some(lowercase(name)),
            None => None,
        },
        _ => None,
    }
}

fn shared_name_of(action: &BuildAction) -> (name: Option<String>)
    ensures name.deep_view() == shared_name(*action),
{
    let BuildAction::Compile(c) = action else { return None };
    if compile_has_name(c) {
        return None;
    }
    Some(fold(&kept_name_of(c)?))
}

/// The extension of the text that the importers of what `c` compiles
/// read, or `None` if they read none.  GCC and `cl`, which alone give a
/// header unit a map or an object, do not refer to that text.
pub open spec fn kept_extension(c: CompileAction) -> Option<Seq<char>> {
    match (c.mode, c.modules) {
        (CompileMode::HeaderUnit { linked: None, .. }, _) if c.header_map is None => Some(".iih"@),
        (_, Some(modules)) if modules.interface is Some && (modules.format is Clang
            || modules.format is ClangCl) => Some(".iim"@),
        _ => None,
    }
}

fn extension_of(c: &CompileAction) -> (extension: Option<&'static str>)
    ensures extension.deep_view() == kept_extension(*c),
{
    match (&c.mode, &c.modules) {
        (CompileMode::HeaderUnit { linked: None, .. }, _) if c.header_map.is_none() => Some(".iih"),
        (_, Some(modules)) if modules.interface.is_some()
            && matches!(modules.format, ModuleFormat::Clang | ModuleFormat::ClangCl) => Some(".iim"),
        _ => None,
    }
}

/// The file that `action` leaves for its importers to read, as a file
/// system that ignores the case if `fold_case` finds it.
pub open spec fn kept_interface(action: BuildAction, fold_case: bool) -> Option<Seq<char>> {
    match action {
        BuildAction::Compile(c) => match (kept_name(c), kept_extension(c)) {
            (Some(name), Some(extension)) => {
                let file = name + extension;
                Some(if fold_case { lowercase(file) } else { file })
            },
            _ => None,
        },
        _ => None,
    }
}

fn interface_file(action: &BuildAction, fold_case: bool) -> (file: Option<String>)
    ensures file.deep_view() == kept_interface(*action, fold_case),
{
    let BuildAction::Compile(c) = action else { return None };
    let extension = extension_of(c)?;
    let mut file = kept_name_of(c)?;
    file.push_str(extension);
    Some(if fold_case { fold(&file) } else { file })
}

/// Whether the actions at `i` and `j` leave one [`kept_interface`].
pub open spec fn share_interface(actions: Seq<BuildAction>, fold_case: bool, i: int, j: int) -> bool {
    &&& 0 <= i < j < actions.len()
    &&& kept_interface(actions[i], fold_case) is Some
    &&& kept_interface(actions[i], fold_case) == kept_interface(actions[j], fold_case)
}

/// Refuse a graph with two interfaces that keep their text in one file.
///
/// # Errors
/// [`BuildError::SharedInterfaceTemps`] for two such interfaces.
#[verifier::loop_isolation(false)]
pub(crate) fn validate_kept_interfaces(graph: &BuildGraph, fold_case: bool) -> (result: Result<(), BuildError>)
    ensures
        match result {
            Ok(()) => forall|i: int, j: int| !#[trigger] share_interface(graph.actions@, fold_case, i, j),
            Err(error) => {
                &&& error matches BuildError::SharedInterfaceTemps { first, second, flag }
                &&& exists|i: int, j: int| #[trigger] share_interface(graph.actions@, fold_case, i, j)
                    && (graph.actions@[i] matches BuildAction::Compile(c) && c.source == first)
                    && (graph.actions@[j] matches BuildAction::Compile(c) && c.source == second
                        && saving_flag(c) == Some(flag@))
            },
        },
{
    let mut files: Vec<(Option<String>, &BuildAction)> = Vec::new();
    for action in seen: &graph.actions
        invariant
            files@.len() == seen.index(),
            forall|i: int| 0 <= i < files@.len() ==> *(#[trigger] files@[i]).1 == graph.actions@[i]
                && files@[i].0.deep_view() == kept_interface(graph.actions@[i], fold_case),
            forall|i: int, j: int| j < seen.index()
                ==> !#[trigger] share_interface(graph.actions@, fold_case, i, j),
    {
        let file = interface_file(action, fold_case);
        if let (Some(file), BuildAction::Compile(second)) = (&file, action) {
            for earlier in before: &files
                invariant forall|i: int| i < before.index()
                    ==> !#[trigger] share_interface(graph.actions@, fold_case, i, seen.index() as int),
            {
                let (Some(other), BuildAction::Compile(first)) = (&earlier.0, earlier.1) else { continue };
                if let (true, Some(flag)) = (other == file, save_temps_flag(second)) {
                    assert(share_interface(graph.actions@, fold_case, before.index() as int, seen.index() as int));
                    return Err(
                        BuildError::SharedInterfaceTemps {
                            first: first.source.clone(),
                            second: second.source.clone(),
                            flag: flag.clone(),
                        },
                    );
                }
            }
        }
        files.push((file, action));
    }
    Ok(())
}

/// Whether two of `actions` keep files at one [`shared_name`].
pub open spec fn share_temps(actions: Seq<BuildAction>) -> bool {
    exists|i: int, j: int| 0 <= i < j < actions.len() && #[trigger] shared_name(actions[i]) is Some
        && shared_name(actions[i]) == #[trigger] shared_name(actions[j])
}

impl BuildGraph {
    /// Give each compile of a plan names of its own for the files that
    /// `-save-temps` keeps, where its compiler takes them.  Nothing else
    /// of the plan changes.  `report` is of the toolchain it is for.
    #[must_use]
    pub fn name_temps(self, report: &ToolchainDetectionReport) -> (after: BuildGraph)
        ensures
            after == (BuildGraph { actions: after.actions, ..self }),
            after.actions@.len() == self.actions@.len(),
            forall|i: int| 0 <= i < self.actions@.len()
                ==> named(*report, self.actions@[i], #[trigger] after.actions@[i]),
    {
        let ghost before = self.actions@;
        let mut actions = Vec::new();
        for action in rest: self.actions
            invariant
                rest.seq() == before,
                actions@.len() == rest.index(),
                forall|i: int| 0 <= i < rest.index() ==> named(*report, before[i], #[trigger] actions@[i]),
        {
            actions.push(name_action(report, action));
        }
        BuildGraph { actions, ..self }
    }

    /// Whether two compiles at once could swap their sources.
    #[must_use]
    pub fn needs_one_job(&self) -> (needs: bool)
        ensures needs == share_temps(self.actions@),
    {
        let mut names = HashSet::new();
        proof {
            assert(vstd::laws_eq::obeys_deep_eq::<String>()) by {
                reveal(vstd::laws_eq::obeys_deep_eq);
            }
            assert(names.deep_view() =~= Set::<Seq<char>>::empty());
        }
        for action in seen: &self.actions
            invariant
                hash_set_inv(&names),
                vstd::laws_eq::obeys_deep_eq::<String>(),
                !share_temps(self.actions@.take(seen.index() as int)),
                forall|name: Seq<char>| #[trigger] names.deep_view().contains(name) <==> exists|i: int|
                    0 <= i < seen.index() && #[trigger] shared_name(self.actions@[i]) == Some(name),
        {
            let ghost at = seen.index() as int;
            if let Some(name) = shared_name_of(action) {
                assert(shared_name(self.actions@[at]) == Some(name@));
                if !names.insert(name) {
                    return true;
                }
            }
        }
        assert(self.actions@.take(self.actions@.len() as int) =~= self.actions@);
        false
    }
}

} // verus!
