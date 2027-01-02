//! The flags that a compiler reads from a response file.
//!
//! [`crate::saved_temps`] and [`crate::forced_includes`] act on some of
//! the raw flags of a compile.  They can also stand in a file that another
//! flag names, which the compiler alone expands.  So the compiler is asked
//! for them, and what it reports goes behind the raw flags, where those
//! modules find it.

use std::collections::HashMap;

#[cfg(verus_only)]
use cabin_core::language_standard::language_of;
use cabin_core::{ResolvedProfileFlags, SourceLanguage, ToolchainDetectionReport};
use cabin_driver::{BuildAction, CompileAction, CompileMode, PchFormat, lower::option_query};
#[cfg(verus_only)]
use cabin_driver::{
    CompileArguments,
    lower::{lists_options, option_query_words, words},
};
use vstd::prelude::verus;
#[cfg(verus_only)]
use vstd::{prelude::*, std_specs::hash::hash_map_wf, utf8::encode_utf8};

use crate::BuildGraph;
#[cfg(verus_only)]
use crate::forced_includes::flag_joins_precompile;
use crate::forced_includes::joins_precompile;
use crate::saved_temps::{
    compile_is_clang_unit, compile_saves_beside, drop_all_save_temps, splits_gcc, starts_with,
};
#[cfg(verus_only)]
use crate::saved_temps::{flag_splits_gcc, is_clang_unit, saves_beside, saves_nothing};

verus! {

/// Whether `flag` names a file with more flags: a response file, or a
/// configuration file of Clang's or a directory where it looks for one.
pub open spec fn flag_names_file(flag: Seq<char>) -> bool {
    b"@"@.is_prefix_of(encode_utf8(flag)) || b"--config"@.is_prefix_of(encode_utf8(flag))
}

/// [`flag_names_file`] for one of `flags`.
pub open spec fn names_file(flags: Seq<String>) -> bool {
    exists|i: int| 0 <= i < flags.len() && flag_names_file(#[trigger] flags[i]@)
}

/// Whether one of `flags` names a file with more flags.
fn name_file(flags: &[String]) -> (named: bool)
    ensures named == names_file(flags@),
{
    for flag in seen: flags
        invariant forall|i: int| 0 <= i < seen.index() ==> !flag_names_file(#[trigger] flags@[i]@),
    {
        let text = flag.as_str().as_bytes();
        if starts_with(text, b"@") || starts_with(text, b"--config") {
            assert(flags@[seen.index() as int]@ == flag@);
            return true;
        }
    }
    false
}

/// Whether a profile gives its sources a flag that names a file with
/// more flags.
pub open spec fn profile_names_file(flags: ResolvedProfileFlags) -> bool {
    names_file(flags.extra_compile_args@) || names_file(flags.cflags@) || names_file(flags.cxxflags@)
}

/// Whether the profile of a package names such a file
/// ([`profile_names_file`]).
pub open spec fn profiles_name_file(profiles: Map<usize, ResolvedProfileFlags>) -> bool {
    exists|package: usize| #[trigger] profiles.contains_key(package) && profile_names_file(profiles[package])
}

/// Whether a profile of `target` or `build_machine`, by package, gives its
/// sources a flag that names a file with more flags.
///
/// The maps come from code outside the proof, so no caller shows that they
/// are well formed.  The standard library keeps them so.
#[allow(clippy::implicit_hasher)]
#[must_use]
pub fn build_names_file(
    target: &HashMap<usize, ResolvedProfileFlags>,
    build_machine: Option<&HashMap<usize, ResolvedProfileFlags>>,
) -> (named: bool)
    requires
        hash_map_wf(target),
        build_machine matches Some(profiles) ==> hash_map_wf(profiles),
    ensures
        named == (profiles_name_file(target@) || (build_machine matches Some(profiles)
            && profiles_name_file(profiles@))),
{
    name_file_in(target) || match build_machine {
        Some(profiles) => name_file_in(profiles),
        None => false,
    }
}

fn name_file_in(profiles: &HashMap<usize, ResolvedProfileFlags>) -> (named: bool)
    requires
        hash_map_wf(profiles),
    ensures
        named == profiles_name_file(profiles@),
{
    broadcast use vstd::std_specs::hash::group_hash_axioms;

    let ghost held = profiles@.values();
    for flags in seen: profiles.values()
        invariant
            held == profiles@.values(),
            seen.seq().unref().to_set() == held,
            forall|i: int| 0 <= i < seen.index() ==> !profile_names_file(*#[trigger] seen.seq()[i]),
    {
        if name_file(&flags.extra_compile_args) || name_file(&flags.cflags) || name_file(&flags.cxxflags) {
            assert(seen.seq().unref()[seen.index() as int] == *flags);
            assert(held.contains(*flags));
            return true;
        }
    }
    assert forall|package: usize| #[trigger] profiles@.contains_key(package) implies
        !profile_names_file(profiles@[package]) by {
        assert(held.contains(profiles@[package]));
    }
    false
}

/// Whether a raw flag of `c` names a file with more flags.
pub open spec fn reads_flag_file(c: CompileAction) -> bool {
    names_file(c.arguments.provider_flags@) || names_file(c.arguments.extra_flags@)
}

pub(crate) fn compile_reads_flag_file(c: &CompileAction) -> (reads: bool)
    ensures reads == reads_flag_file(*c),
{
    name_file(&c.arguments.provider_flags) || name_file(&c.arguments.extra_flags)
}

/// The command that asks the compiler which `toolchain` has for `c` what it
/// reads, if [`reads_flag_file`].  `cl` reads no flag that matters.
pub open spec fn query_words(toolchain: ToolchainDetectionReport, c: CompileAction) -> Option<
    Seq<Seq<char>>,
> {
    let compiler = match language_of(c.standard) {
        SourceLanguage::C => toolchain.cc,
        SourceLanguage::Cxx => toolchain.cxx,
    };
    match compiler {
        Some(found) if reads_flag_file(c) && lists_options(found.identity.kind, c.standard) => Some(
            option_query_words(found.identity.kind, c),
        ),
        _ => None,
    }
}

fn query(toolchain: &ToolchainDetectionReport, c: &CompileAction) -> (query: Option<Vec<String>>)
    ensures
        query is Some <==> query_words(*toolchain, *c) is Some,
        query matches Some(command) ==> query_words(*toolchain, *c) == Some(words(command@)),
{
    hide(reads_flag_file);
    hide(option_query_words);
    if !compile_reads_flag_file(c) {
        return None;
    }
    let compiler = match c.standard.language() {
        SourceLanguage::C => &toolchain.cc,
        SourceLanguage::Cxx => &toolchain.cxx,
    };
    match compiler {
        Some(found) => option_query(found.identity.kind, c),
        None => None,
    }
}

/// Whether [`crate::saved_temps`] or [`crate::forced_includes`] acts on
/// `flag` in a compile of `c`.
/// GCC and Clang list any `-save-temps` without a value as this or as
/// `-save-temps=cwd`.  They list the argument of another option as a word
/// of its own, as the folder of `-I-save-temps-dir`, so a prefix without
/// the `=` is not enough.
pub open spec fn flag_matters(flag: Seq<char>, c: CompileAction) -> bool {
    ||| flag == "-save-temps"@
    ||| b"-save-temps="@.is_prefix_of(encode_utf8(flag))
    ||| b"--save-temps="@.is_prefix_of(encode_utf8(flag))
    ||| c.mode matches CompileMode::Precompile(pch) && pch.format is Gcc
        && flag_splits_gcc(flag, language_of(c.standard))
    ||| flag_joins_precompile(flag, c)
}

fn matters(flag: &str, c: &CompileAction) -> (does: bool)
    ensures does == flag_matters(flag@, *c),
{
    let gcc_precompiles = match &c.mode {
        CompileMode::Precompile(pch) => matches!(pch.format, PchFormat::Gcc),
        _ => false,
    };
    flag == "-save-temps" || starts_with(flag.as_bytes(), b"-save-temps=") || starts_with(
        flag.as_bytes(),
        b"--save-temps=",
    ) || gcc_precompiles && splits_gcc(flag, c.standard.language()) || joins_precompile(flag, c)
}

/// Those of the `reported` flags that matter for `c`, in the spelling
/// that its command takes.
///
/// The compiler reports an option's argument as a word of its own.  One
/// that reads like such a flag, as the directory in `-I-save-temps`, counts
/// as the flag.  A build that succeeds gives the same program, but it keeps
/// files, and it can fail where one with `-I./-save-temps` would succeed.
pub open spec fn read_words(reported: Seq<Seq<char>>, c: CompileAction) -> Seq<Seq<char>> {
    reported.filter(|flag: Seq<char>| flag_matters(flag, c)).map_values(
        |flag: Seq<char>| if c.clang_cl { "/clang:"@ + flag } else { flag },
    )
}

fn read_flags(reported: Vec<String>, c: &CompileAction) -> (read: Vec<String>)
    ensures words(read@) == read_words(words(reported@), *c),
{
    let ghost all = reported@;
    let mut read: Vec<String> = Vec::new();
    for flag in rest: reported
        invariant
            rest.seq() == all,
            words(read@) == read_words(words(all.take(rest.index() as int)), *c),
    {
        let ghost now = words(all.take(rest.index() + 1));
        proof {
            assert(now.drop_last() =~= words(all.take(rest.index() as int)));
            assert(now.last() == flag@);
            reveal(Seq::filter);
        }
        if matters(&flag, c) {
            let ghost before = read@;
            if c.clang_cl {
                let mut spelled = "/clang:".to_owned();
                spelled.push_str(&flag);
                read.push(spelled);
            } else {
                read.push(flag);
            }
            assert(words(read@) =~= words(before).push(read@.last()@));
            assert(words(read@) =~= read_words(now, *c));
        }
    }
    assert(all.take(all.len() as int) =~= all);
    read
}

/// `after` is `plain` with [`read_words`] behind its raw flags.
pub open spec fn joined(plain: CompileAction, reported: Seq<String>, after: CompileAction) -> bool {
    &&& after == (CompileAction {
        arguments: CompileArguments { extra_flags: after.arguments.extra_flags, ..plain.arguments },
        ..plain
    })
    &&& words(after.arguments.extra_flags@) == words(plain.arguments.extra_flags@)
        + read_words(words(reported), plain)
}

fn join(mut compile: CompileAction, reported: Vec<String>) -> (after: CompileAction)
    ensures joined(compile, reported@, after),
{
    hide(read_words);
    let ghost plain = words(compile.arguments.extra_flags@);
    let mut read = read_flags(reported, &compile);
    let ghost more = words(read@);
    compile.arguments.extra_flags.append(&mut read);
    assert(words(compile.arguments.extra_flags@) =~= plain + more);
    compile
}

/// `c` is `plain`, but a header unit of Clang's that names a file has lost
/// the flags that Cabin can take from it, so that what its compiler still
/// reports is in the file.
pub open spec fn left_to_file(plain: CompileAction, c: CompileAction) -> bool {
    if is_clang_unit(plain) && reads_flag_file(plain) && saves_beside(plain) is Some {
        saves_nothing(plain, c)
    } else {
        c == plain
    }
}

fn leave_to_file(plain: CompileAction) -> (c: CompileAction)
    ensures left_to_file(plain, c),
{
    if compile_is_clang_unit(&plain) && compile_reads_flag_file(&plain)
        && compile_saves_beside(&plain).is_some() {
        drop_all_save_temps(plain)
    } else {
        plain
    }
}

/// `after` is `plain`, [`joined`] with the answer of `ask` to its
/// [`query_words`] if it has some.
#[verifier::prophetic]
pub open spec fn answered<F: Fn(&Vec<String>) -> Vec<String>>(
    toolchain: ToolchainDetectionReport,
    ask: F,
    plain: CompileAction,
    after: CompileAction,
) -> bool {
    match query_words(toolchain, plain) {
        Some(query) => exists|asked: Vec<String>, reported: Vec<String>|
            query == words(asked@) && #[trigger] ask.ensures((&asked,), reported) && joined(
                plain,
                reported@,
                after,
            ),
        None => after == plain,
    }
}

/// `after` is `before`, but a compile is [`left_to_file`] and [`answered`].
#[verifier::prophetic]
pub open spec fn expanded<F: Fn(&Vec<String>) -> Vec<String>>(
    toolchain: ToolchainDetectionReport,
    ask: F,
    before: BuildAction,
    after: BuildAction,
) -> bool {
    match before {
        BuildAction::Compile(plain) => {
            &&& after matches BuildAction::Compile(c)
            &&& exists|left: CompileAction| #[trigger]
                left_to_file(plain, left) && answered(toolchain, ask, left, c)
        },
        _ => after == before,
    }
}

fn expand<F: Fn(&Vec<String>) -> Vec<String>>(
    toolchain: &ToolchainDetectionReport,
    ask: &F,
    action: BuildAction,
) -> (after: BuildAction)
    requires forall|query: &Vec<String>| ask.requires((query,)),
    ensures expanded(*toolchain, *ask, action, after),
{
    hide(query_words);
    hide(joined);
    hide(left_to_file);
    let BuildAction::Compile(compile) = action else {
        return action;
    };
    let left = leave_to_file(compile);
    let after = match query(toolchain, &left) {
        Some(query) => {
            let reported = ask(&query);
            join(left, reported)
        },
        None => left,
    };
    assert(answered(*toolchain, *ask, left, after));
    BuildAction::Compile(after)
}

impl BuildGraph {
    /// Put behind the raw flags of each compile those that it reads from
    /// a file and Cabin acts on.  Beside that, only a header unit of
    /// Clang's that names a file changes: it loses here what another one
    /// loses in [`Self::name_temps`].
    /// `toolchain` is what compiles the plan.  `ask` runs a command and
    /// returns the options that it lists.
    #[must_use]
    pub fn expand_response_files<F: Fn(&Vec<String>) -> Vec<String>>(
        self,
        toolchain: &ToolchainDetectionReport,
        ask: F,
    ) -> (after: BuildGraph)
        requires forall|query: &Vec<String>| ask.requires((query,)),
        ensures
            after == (BuildGraph { actions: after.actions, ..self }),
            after.actions@.len() == self.actions@.len(),
            forall|i: int| 0 <= i < self.actions@.len()
                ==> expanded(*toolchain, ask, self.actions@[i], #[trigger] after.actions@[i]),
    {
        let ghost before = self.actions@;
        let mut actions = Vec::new();
        for action in rest: self.actions
            invariant
                rest.seq() == before,
                forall|query: &Vec<String>| ask.requires((query,)),
                actions@.len() == rest.index(),
                forall|i: int| 0 <= i < rest.index() ==> expanded(*toolchain, ask, before[i], #[trigger] actions@[i]),
        {
            actions.push(expand(toolchain, &ask, action));
        }
        BuildGraph { actions, ..self }
    }
}

} // verus!
