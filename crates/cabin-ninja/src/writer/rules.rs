//! How Ninja reads the compile rules. Unlike an edge binding, a rule
//! binding keeps its variable references.

use super::table::{head, lemma_compile_rule_reads};
use super::*;
use crate::escape::{after, pipe_name, units};
use crate::lexer_model::*;
use crate::manifest_model::{Token, assign, read_bindings, read_header, read_ident, token};
use crate::statement::{header, lemma_eat_space, lemma_run_name};

verus! {

type Bindings = Seq<(Seq<char>, Seq<Unit>)>;
type Rule = (Seq<char>, Bindings);
type Env = spec_fn(Seq<char>) -> Seq<char>;

/// The form of ParseRule emitted here, through the following blank line
/// (Ninja 1.10.0 and 1.13.2, src/manifest_parser.cc). What ParseRule
/// also refuses is stated apart: see [`super::table::accepted`] and
/// [`super::table::distinct`].
pub(super) open spec fn read_rule(input: Seq<char>) -> Option<(Rule, Seq<char>)> {
    let n = "rule "@.len() as int;
    if input.len() < n || input.take(n) != "rule "@ {
        None
    } else {
        match read_ident(input.skip(n)) {
            Some((name, i)) => match token(input.skip(n + i)) {
                Some((Token::Newline, j)) => match read_bindings(input.skip(n + i + j)) {
                    Some((bindings, k)) => match token(input.skip(n + i + j + k)) {
                        Some((Token::Newline, l)) => Some((
                            (name, bindings), input.skip(n + i + j + k + l),
                        )),
                        _ => None,
                    },
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        }
    }
}

pub(super) open spec fn read_preamble(input: Seq<char>, file: Env) -> Option<(Seq<char>, Env, Rule, Rule, Seq<char>)> {
    match read_header(input, file) {
        Some((version, env, n)) => match read_rule(input.skip(n as int)) {
            Some((c, after)) => match read_rule(after) {
                Some((cxx, rest)) => Some((version, env, c, cxx, rest)),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}

pub(super) open spec fn bindings(mode: NinjaDeps) -> Bindings {
    let deps = match mode {
        NinjaDeps::Gcc => seq![
            ("depfile"@, seq![Unit::Var("depfile"@)]),
            ("deps"@, units("gcc"@, false)),
        ],
        NinjaDeps::Msvc { prefix } => seq![
            ("deps"@, units("msvc"@, false)),
            ("msvc_deps_prefix"@, units(prefix@, false)),
        ],
    };
    seq![("command"@, seq![Unit::Var("command"@)])] + deps
        + seq![("description"@, seq![Unit::Var("description"@)])]
}

pub(super) open spec fn supported(mode: NinjaDeps) -> bool {
    match mode {
        NinjaDeps::Gcc => true,
        NinjaDeps::Msvc { prefix } => prefix@ == "Note: including file:"@,
    }
}

pub(super) open spec fn preamble(text: Seq<char>, modules: bool, mode: NinjaDeps) -> bool {
    let version = if modules { "1.11"@ } else { "1.10"@ };
    forall|rest: Seq<char>, file: Env| #[trigger] read_preamble(text + rest, file) == Some((
        version, assign(assign(file, "ninja_required_version"@, version), pipe_name(), seq!['|']),
        ("c_compile"@, bindings(mode)), ("cxx_compile"@, bindings(mode)), rest,
    ))
}

pub(super) open spec fn deps_text(mode: NinjaDeps) -> Seq<char> {
    match mode {
        NinjaDeps::Gcc => "  depfile = $depfile\n  deps = gcc\n"@,
        NinjaDeps::Msvc { prefix } => "  deps = msvc\n  msvc_deps_prefix = "@ + prefix@ + seq!['\n'],
    }
}

/// A simple reference consumes just the unbraced name before a space or LF.
pub(super) proof fn lemma_reference(name: Seq<char>, end: Seq<char>)
    requires
        name.len() > 0,
        forall|i: int| 0 <= i < name.len() ==> is_name_char(#[trigger] name[i], false),
        end.len() > 0, end[0] == '\n' || end[0] == ' ',
    ensures
        eat_whitespace(seq![' '] + (seq!['$'] + name + end)) == 1,
        read(seq!['$'] + name + end, false) == after(
            seq![Unit::Var(name)], name.len() + 1, read(end, false),
        ),
        end[0] == '\n' ==> read(seq!['$'] + name + end, false) == (Read::Done {
            units: seq![Unit::Var(name)], consumed: name.len() + 2,
        }),
{
    let word = seq!['$'] + name;
    let text = word + end;
    assert forall|i: int| 1 <= i < word.len() implies
        is_name_char(#[trigger] word[i], false) by { assert(word[i] == name[i - 1]); }
    lemma_run_name(word, end, 1, false);
    assert(text[1] == name[0]);
    assert(text.subrange(1, word.len() as int) =~= name);
    assert(text.skip(word.len() as int) =~= end);
    assert(step(text, false) == Step::Emit(Unit::Var(name), word.len()));
    if end[0] == '\n' {
        assert(read(end, false) == Read::Done { units: seq![], consumed: 1 });
        assert(seq![Unit::Var(name)] + Seq::<Unit>::empty() =~= seq![Unit::Var(name)]);
    }
    lemma_eat_space(text);
}

pub(super) proof fn lemma_preamble(h: Seq<char>, modules: bool, mode: NinjaDeps, text: Seq<char>)
    requires
        header(h, modules),
        supported(mode),
        text == h + head("c_compile"@, "$command"@, deps_text(mode)) + head("cxx_compile"@, "$command"@, deps_text(mode)),
    ensures
        preamble(text, modules, mode),
{
    hide(read_header);
    hide(read_rule);
    hide(head);
    let version = if modules { "1.11"@ } else { "1.10"@ };
    let (c, cxx) = ("c_compile"@, "cxx_compile"@);
    assert forall|rest: Seq<char>, file: Env| #[trigger] read_preamble(text + rest, file) == Some((
        version, assign(assign(file, "ninja_required_version"@, version), pipe_name(), seq!['|']),
        (c, bindings(mode)), (cxx, bindings(mode)), rest,
    )) by {
        let second = head(cxx, "$command"@, deps_text(mode)) + rest;
        let first = head(c, "$command"@, deps_text(mode)) + second;
        assert(text + rest =~= h + first);
        assert((text + rest).skip(h.len() as int) =~= first);
        lemma_compile_rule_reads(c, mode, second);
        lemma_compile_rule_reads(cxx, mode, rest);
    }
}

} // verus!
