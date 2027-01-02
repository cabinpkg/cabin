//! The file header and the statements the writer emits.
//!
//! The Verus proof uses the Ninja parser in `crate::manifest_model`.
//! For each `build` statement the parser expands every path back in its
//! original list and gives each bound name its last supplied value.
//! A supplied command takes precedence over the rule except for check
//! and archive, whose rules wrap it.
//!
//! The proof covers these statements:
//!
//! - those of a graph: one for each action in order, each of the edge
//!   [`cabin_driver::lower()`] gives that action or the `/showIncludes`
//!   form of it, with the bindings the writer answers for that edge;
//! - of a source that `cabin_build`'s planner placed in a target, the one
//!   that compiles or assembles it and the one that archives or links its
//!   object;
//! - of each target of a plan (`cabin_build::planner::fulfills`), those
//!   that build it; and
//! - the `default` statement, which the parser reads as the paths it was
//!   written of.
//!
//! What it says of a source and of a target holds when the graph written
//! still has that planner's actions (`cabin check` rewrites the target
//! context's).

#[cfg(verus_only)]
use camino::Utf8Path;
use camino::Utf8PathBuf;
use vstd::prelude::*;

#[cfg(verus_only)]
use cabin_build::planner::{
    Named, builds, fulfills, lemma_builds, made_for, needed, needs_nothing, placed_at, planned,
    planned_paths,
};
#[cfg(verus_only)]
use cabin_build::{BuildScriptOutput, PlanRequest};
#[cfg(verus_only)]
use cabin_driver::conflict::{
    all_products, conflict, covers, edge_files, key, lemma_edges_write_apart,
    lemma_products_whatever_clang_depfile,
};
#[cfg(verus_only)]
use cabin_driver::lower::{lowerable, lowers, lowers_with_description, refuses, texts};
#[cfg(verus_only)]
use cabin_driver::path_text;
#[cfg(verus_only)]
use cabin_driver::products::{edge_outputs, products};
use cabin_driver::{
    BuildAction, CompileAction, CompileMode, Dialect, LoweredAction, LoweredActionKind, lower,
    path_str,
};

use crate::error::NinjaError;
use crate::escape::append_escaped;
#[cfg(verus_only)]
use crate::escape::{
    bad, esc, esc_char, has_bad, has_pipe, lemma_eval_units, lemma_read_ends, lemma_reads_back,
    pipe_name, units,
};
#[cfg(verus_only)]
use crate::lexer_model::*;
#[cfg(verus_only)]
pub use crate::manifest_model::binds;
#[cfg(verus_only)]
use crate::manifest_model::*;
use crate::trusted::show_includes;

verus! {

/// The file in the profile directory, where Ninja runs, that records the
/// detected toolchain.
/// Every edge depends on it, so a compiler replaced at the same path
/// rebuilds everything.
pub const TOOLCHAIN_STAMP: &str = "cabin-toolchain.json";

// Specifications.

/// A text the parser can read back as one path: the spelling of an
/// empty one is nothing, which ends the list it would be in.
pub open spec fn spellable(s: Seq<char>) -> bool {
    s.len() > 0 && !has_bad(s)
}

pub open spec fn all_spellable(paths: Seq<Seq<char>>) -> bool {
    forall|i: int| 0 <= i < paths.len() ==> spellable(#[trigger] paths[i])
}

/// The pieces the parser reads each path as.
pub open spec fn pieces(paths: Seq<Seq<char>>) -> Seq<Seq<Unit>> {
    paths.map_values(|s: Seq<char>| units(s, true))
}

/// Each path's spelling behind a space.
pub open spec fn spaced(paths: Seq<Seq<char>>) -> Seq<char>
    decreases paths.len(),
{
    if paths.len() == 0 {
        seq![]
    } else {
        spaced(paths.drop_last()) + seq![' '] + esc(paths.last(), true)
    }
}

pub open spec fn rule_text(kind: LoweredActionKind) -> Seq<char> {
    match kind {
        LoweredActionKind::CompileC => "c_compile"@,
        LoweredActionKind::CompileCpp => "cxx_compile"@,
        LoweredActionKind::SyntaxCheckC => "c_check"@,
        LoweredActionKind::SyntaxCheckCpp => "cxx_check"@,
        LoweredActionKind::Assemble => "assemble"@,
        LoweredActionKind::ArchiveStaticLibrary => "cxx_archive"@,
        LoweredActionKind::LinkExecutable => "link_executable"@,
        LoweredActionKind::ScanCpp => "cxx_scan"@,
        LoweredActionKind::CollateModules => "cxx_collate"@,
    }
}

pub open spec fn dyndep_texts(action: LoweredAction) -> Seq<Seq<char>> {
    match action.dyndep {
        Some(dyndep) => seq![path_text(dyndep)],
        None => seq![],
    }
}

/// Whether every path on the statement's first line can be spelled.
pub open spec fn edge_spellable(action: LoweredAction) -> bool {
    &&& all_spellable(texts(action.outputs@))
    &&& all_spellable(texts(action.inputs@))
    &&& all_spellable(texts(action.implicit_inputs@))
    &&& all_spellable(dyndep_texts(action))
}

/// What the parser is to read the line as: the outputs, the rule, the
/// inputs the command names, the toolchain stamp and the files the
/// action reads beside its inputs as implicit inputs, and the dyndep
/// file as an order-only input.
pub open spec fn build_line_of(action: LoweredAction) -> BuildLine {
    BuildLine {
        outputs: pieces(texts(action.outputs@)),
        rule: rule_text(action.kind),
        explicit: pieces(texts(action.inputs@)),
        implicit: seq![units(TOOLCHAIN_STAMP@, true)] + pieces(texts(action.implicit_inputs@)),
        order_only: pieces(dyndep_texts(action)),
    }
}

/// The order-only list: the dyndep file behind its separator.
pub open spec fn order_only_text(action: LoweredAction) -> Seq<char> {
    match action.dyndep {
        Some(dyndep) => seq![' ', '|', '|', ' '] + esc(path_text(dyndep), true),
        None => seq![],
    }
}

/// The line as written.
pub open spec fn build_text(action: LoweredAction) -> Seq<char> {
    "build"@ + spaced(texts(action.outputs@)) + seq![':', ' '] + rule_text(action.kind) + spaced(
        texts(action.inputs@),
    ) + seq![' ', '|', ' '] + TOOLCHAIN_STAMP@ + spaced(texts(action.implicit_inputs@))
        + order_only_text(action) + seq!['\n']
}

/// The parser reads `line`, in front of any text, as `expected` and
/// no further.
pub open spec fn reads_as(line: Seq<char>, expected: BuildLine) -> bool {
    forall|rest: Seq<char>| #[trigger]
        read_build_line(line + rest) == Some((expected, line.len()))
}

// Lemmas.

/// A character that ends a list of paths and is no whitespace.
pub open spec fn ends_list(c: char) -> bool {
    c == ':' || c == '|' || c == '\n'
}

proof fn lemma_units_len(s: Seq<char>)
    ensures
        units(s, true).len() == s.len(),
    decreases s.len(),
{
    if s.len() > 0 {
        lemma_units_len(s.drop_last());
    }
}

pub(crate) proof fn lemma_spaced_front(paths: Seq<Seq<char>>)
    requires
        paths.len() > 0,
    ensures
        spaced(paths) == seq![' '] + esc(paths[0], true) + spaced(paths.skip(1)),
    decreases paths.len(),
{
    if paths.len() == 1 {
        assert(paths.drop_last() =~= Seq::<Seq<char>>::empty());
        assert(paths.skip(1) =~= Seq::<Seq<char>>::empty());
        assert(spaced(paths) =~= seq![' '] + esc(paths[0], true) + spaced(paths.skip(1)));
    } else {
        lemma_spaced_front(paths.drop_last());
        assert(paths.drop_last().skip(1) =~= paths.skip(1).drop_last());
        assert(paths.skip(1).last() == paths.last());
        assert(spaced(paths) =~= seq![' '] + esc(paths[0], true) + spaced(paths.skip(1)));
    }
}

/// At a character that ends a list, the parser reads the empty path
/// that ends it and consumes nothing.
pub(crate) proof fn lemma_read_no_paths(rest: Seq<char>)
    requires
        rest.len() > 0,
        ends_list(rest[0]),
    ensures
        read_paths(rest) == Some((Seq::<Seq<Unit>>::empty(), 0nat)),
{
    assert(rest.skip(0) =~= rest);
}

/// The parser reads the spelling of a path in front of a space or of
/// a character that ends a list as that path, and skips the
/// whitespace behind it.
proof fn lemma_read_path(first: Seq<char>, behind: Seq<char>)
    requires
        spellable(first),
        behind.len() > 0,
        behind[0] == ' ' || ends_list(behind[0]),
    ensures
        read_path(esc(first, true) + behind) == Some(
            (units(first, true), esc(first, true).len() + eat_whitespace(behind)),
        ),
        units(first, true).len() > 0,
        esc(first, true).len() > 0,
{
    let out = esc(first, true);
    assert(esc_char(first.last(), true, first.len() == 1).len() > 0);
    lemma_reads_back(first, true);
    lemma_units_len(first);
    lemma_read_ends(out, first, true, behind);
    assert((out + behind).skip(out.len() as int) =~= behind);
}

/// The spelling of a path is no whitespace.
pub(crate) proof fn lemma_spelling_starts(s: Seq<char>, behind: Seq<char>)
    requires
        spellable(s),
    ensures
        eat_whitespace(esc(s, true) + behind) == 0,
{
    lemma_reads_back(s, true);
}

pub(crate) proof fn lemma_eat_space(behind: Seq<char>)
    ensures
        eat_whitespace(seq![' '] + behind) == 1 + eat_whitespace(behind),
{
    assert((seq![' '] + behind).skip(1) =~= behind);
}

proof fn lemma_eat_end(rest: Seq<char>)
    requires
        rest.len() > 0,
        ends_list(rest[0]),
    ensures
        eat_whitespace(rest) == 0,
{
}

/// One round of the loop that reads a list.
proof fn lemma_read_paths_step(
    input: Seq<char>,
    path: Seq<Unit>,
    n: nat,
    more: Seq<Seq<Unit>>,
    m: nat,
)
    requires
        read_path(input) == Some((path, n)),
        path.len() > 0,
        0 < n <= input.len(),
        read_paths(input.skip(n as int)) == Some((more, m)),
    ensures
        read_paths(input) == Some((seq![path] + more, n + m)),
{
}

proof fn lemma_pieces_front(paths: Seq<Seq<char>>)
    requires
        paths.len() > 0,
    ensures
        pieces(paths) =~= seq![units(paths[0], true)] + pieces(paths.skip(1)),
{
}

/// The parser reads a path, the spaced paths behind it, and at most
/// one more space as those paths, up to a character that ends a list.
pub(crate) proof fn lemma_read_paths(
    first: Seq<char>,
    more: Seq<Seq<char>>,
    pad: Seq<char>,
    rest: Seq<char>,
)
    requires
        spellable(first),
        all_spellable(more),
        pad.len() == 0 || pad == seq![' '],
        rest.len() > 0,
        ends_list(rest[0]),
    ensures
        read_paths(esc(first, true) + spaced(more) + pad + rest) == Some(
            (
                seq![units(first, true)] + pieces(more),
                esc(first, true).len() + spaced(more).len() + pad.len(),
            ),
        ),
    decreases more.len(),
{
    hide(read_path);
    hide(read_paths);
    hide(eat_whitespace);
    hide(esc);
    hide(units);
    hide(spellable);
    let out = esc(first, true);
    let input = out + spaced(more) + pad + rest;
    if more.len() == 0 {
        let behind = pad + rest;
        assert(spaced(more) =~= Seq::<char>::empty()) by {
            reveal_with_fuel(spaced, 1);
        }
        assert(input =~= out + behind);
        lemma_read_path(first, behind);
        lemma_eat_end(rest);
        if pad.len() == 0 {
            assert(behind =~= rest);
        } else {
            assert(behind =~= seq![' '] + rest);
            lemma_eat_space(rest);
        }
        let n = (out.len() + pad.len()) as nat;
        assert(input.skip(n as int) =~= rest);
        lemma_read_no_paths(rest);
        lemma_read_paths_step(input, units(first, true), n, Seq::<Seq<Unit>>::empty(), 0);
        assert(seq![units(first, true)] + Seq::<Seq<Unit>>::empty() =~= seq![units(first, true)]
            + pieces(more));
    } else {
        let next = more[0];
        let tail = more.skip(1);
        assert(spellable(next));
        assert(all_spellable(tail)) by {
            assert forall|i: int| 0 <= i < tail.len() implies spellable(#[trigger] tail[i]) by {
                assert(tail[i] == more[i + 1]);
            }
        }
        lemma_spaced_front(more);
        let far = spaced(tail) + pad + rest;
        let after = esc(next, true) + far;
        let behind = seq![' '] + after;
        assert(input =~= out + behind);
        lemma_read_path(first, behind);
        lemma_eat_space(after);
        lemma_spelling_starts(next, far);
        let n = (out.len() + 1) as nat;
        assert(input.skip(n as int) =~= esc(next, true) + spaced(tail) + pad + rest);
        lemma_read_paths(next, tail, pad, rest);
        lemma_read_paths_step(
            input,
            units(first, true),
            n,
            seq![units(next, true)] + pieces(tail),
            (esc(next, true).len() + spaced(tail).len() + pad.len()) as nat,
        );
        lemma_pieces_front(more);
    }
}

/// A list of at least one path, behind the space the reader skipped.
pub(crate) proof fn lemma_read_spaced(paths: Seq<Seq<char>>, pad: Seq<char>, rest: Seq<char>)
    requires
        paths.len() > 0,
        all_spellable(paths),
        pad.len() == 0 || pad == seq![' '],
        rest.len() > 0,
        ends_list(rest[0]),
    ensures
        spaced(paths).len() > 0,
        spaced(paths)[0] == ' ',
        read_paths(spaced(paths).skip(1) + pad + rest) == Some(
            (pieces(paths), (spaced(paths).len() - 1 + pad.len()) as nat),
        ),
{
    let tail = paths.skip(1);
    lemma_spaced_front(paths);
    assert(all_spellable(tail)) by {
        assert forall|i: int| 0 <= i < tail.len() implies spellable(#[trigger] tail[i]) by {
            assert(tail[i] == paths[i + 1]);
        }
    }
    assert(spaced(paths).skip(1) =~= esc(paths[0], true) + spaced(tail));
    lemma_read_paths(paths[0], tail, pad, rest);
    lemma_pieces_front(paths);
}

/// A character that starts neither whitespace nor a line continuation.
pub open spec fn solid(c: char) -> bool {
    c != ' ' && c != '$'
}

pub(crate) proof fn lemma_eat_solid(text: Seq<char>)
    requires
        text.len() > 0,
        solid(text[0]),
    ensures
        eat_whitespace(text) == 0,
{
}

proof fn lemma_no_spaces(text: Seq<char>)
    requires
        text.len() > 0,
        text[0] != ' ',
    ensures
        run(text, 0, |c: char| c == ' ') == 0,
{
}

pub(crate) proof fn lemma_token_colon(tail: Seq<char>)
    requires
        eat_whitespace(tail) == 0,
    ensures
        token(seq![':', ' '] + tail) == Some((Token::Colon, 2nat)),
{
    let text = seq![':', ' '] + tail;
    lemma_no_spaces(text);
    assert(text.skip(1) =~= seq![' '] + tail);
    lemma_eat_space(tail);
}

pub(crate) proof fn lemma_token_pipe(tail: Seq<char>)
    requires
        eat_whitespace(tail) == 0,
    ensures
        token(seq!['|', ' '] + tail) == Some((Token::Pipe, 2nat)),
{
    let text = seq!['|', ' '] + tail;
    lemma_no_spaces(text);
    assert(text.skip(1) =~= seq![' '] + tail);
    lemma_eat_space(tail);
}

proof fn lemma_token_pipe2(tail: Seq<char>)
    requires
        eat_whitespace(tail) == 0,
    ensures
        token(seq!['|', '|', ' '] + tail) == Some((Token::Pipe2, 3nat)),
{
    let text = seq!['|', '|', ' '] + tail;
    lemma_no_spaces(text);
    assert(text.skip(2) =~= seq![' '] + tail);
    lemma_eat_space(tail);
}

pub(crate) proof fn lemma_token_newline(rest: Seq<char>)
    ensures
        token(seq!['\n'] + rest) == Some((Token::Newline, 1nat)),
{
    lemma_no_spaces(seq!['\n'] + rest);
}

/// A rule's name: `varname` characters, at least one.
pub open spec fn is_name(name: Seq<char>) -> bool {
    &&& name.len() > 0
    &&& forall|i: int| 0 <= i < name.len() ==> is_name_char(#[trigger] name[i], true)
}

pub(crate) proof fn lemma_run_name(name: Seq<char>, tail: Seq<char>, i: nat, dots: bool)
    requires
        forall|k: int| i <= k < name.len() ==> is_name_char(#[trigger] name[k], dots),
        i <= name.len(),
        tail.len() > 0,
        !is_name_char(tail[0], dots),
    ensures
        run(name + tail, i, |c: char| is_name_char(c, dots)) == name.len() - i,
    decreases name.len() - i,
{
    let text = name + tail;
    if i < name.len() {
        assert(text[i as int] == name[i as int]);
        lemma_run_name(name, tail, i + 1, dots);
    } else {
        assert(text[i as int] == tail[0]);
    }
}

pub(crate) proof fn lemma_read_ident(name: Seq<char>, tail: Seq<char>)
    requires
        is_name(name),
        tail.len() > 0,
        !is_name_char(tail[0], true),
    ensures
        read_ident(name + tail) == Some((name, name.len() + eat_whitespace(tail))),
{
    let text = name + tail;
    lemma_run_name(name, tail, 0, true);
    assert(text.subrange(0, name.len() as int) =~= name);
    assert(text.skip(name.len() as int) =~= tail);
}

/// A character with no spelling of its own in a path.
pub open spec fn plain(c: char) -> bool {
    c != '$' && c != ' ' && c != ':' && c != '|'
}

proof fn lemma_esc_plain(s: Seq<char>)
    requires
        forall|i: int| 0 <= i < s.len() ==> plain(#[trigger] s[i]),
    ensures
        esc(s, true) == s,
    decreases s.len(),
{
    if s.len() > 0 {
        lemma_esc_plain(s.drop_last());
        assert(s.drop_last() + seq![s.last()] =~= s);
    }
}

proof fn lemma_stamp()
    ensures
        spellable(TOOLCHAIN_STAMP@),
        esc(TOOLCHAIN_STAMP@, true) == TOOLCHAIN_STAMP@,
{
    reveal_strlit("cabin-toolchain.json");
    let s = TOOLCHAIN_STAMP@;
    assert forall|i: int| 0 <= i < s.len() implies plain(#[trigger] s[i]) && !bad(s[i]) by {}
    lemma_esc_plain(s);
}

proof fn lemma_rule_is_name(kind: LoweredActionKind)
    ensures
        is_name(rule_text(kind)),
{
    reveal_strlit("c_compile");
    reveal_strlit("cxx_compile");
    reveal_strlit("c_check");
    reveal_strlit("cxx_check");
    reveal_strlit("assemble");
    reveal_strlit("cxx_archive");
    reveal_strlit("link_executable");
    reveal_strlit("cxx_scan");
    reveal_strlit("cxx_collate");
    let name = rule_text(kind);
    assert forall|i: int| 0 <= i < name.len() implies is_name_char(#[trigger] name[i], true) by {}
}

// The line from each point the parser reaches, in front of `rest`.

spec fn from_newline(rest: Seq<char>) -> Seq<char> {
    seq!['\n'] + rest
}

/// From the order-only separator, or the newline when there is none.
spec fn from_order_only(action: LoweredAction, rest: Seq<char>) -> Seq<char> {
    match action.dyndep {
        Some(dyndep) => seq!['|', '|', ' '] + (esc(path_text(dyndep), true) + from_newline(rest)),
        None => from_newline(rest),
    }
}

/// The space in front of the order-only separator.
spec fn order_only_pad(action: LoweredAction) -> Seq<char> {
    match action.dyndep {
        Some(_) => seq![' '],
        None => seq![],
    }
}

spec fn from_stamp(action: LoweredAction, rest: Seq<char>) -> Seq<char> {
    TOOLCHAIN_STAMP@ + spaced(texts(action.implicit_inputs@)) + order_only_pad(action)
        + from_order_only(action, rest)
}

spec fn from_pipe(action: LoweredAction, rest: Seq<char>) -> Seq<char> {
    seq!['|', ' '] + from_stamp(action, rest)
}

/// From the first input, or the `|` when there is none.
spec fn from_inputs(action: LoweredAction, rest: Seq<char>) -> Seq<char> {
    let inputs = texts(action.inputs@);
    if inputs.len() > 0 {
        spaced(inputs).skip(1) + seq![' '] + from_pipe(action, rest)
    } else {
        from_pipe(action, rest)
    }
}

spec fn from_rule(action: LoweredAction, rest: Seq<char>) -> Seq<char> {
    rule_text(action.kind) + (seq![' '] + from_inputs(action, rest))
}

spec fn from_colon(action: LoweredAction, rest: Seq<char>) -> Seq<char> {
    seq![':', ' '] + from_rule(action, rest)
}

proof fn lemma_spaced_empty(paths: Seq<Seq<char>>)
    requires
        paths.len() == 0,
    ensures
        spaced(paths) =~= Seq::<char>::empty(),
        pieces(paths) =~= Seq::<Seq<Unit>>::empty(),
{
}

/// The order-only list reads as the dyndep file, when there is one.
proof fn lemma_read_order_only(action: LoweredAction, rest: Seq<char>)
    requires
        all_spellable(dyndep_texts(action)),
    ensures
        from_order_only(action, rest).len() >= from_newline(rest).len() > 0,
        ends_list(from_order_only(action, rest)[0]),
        read_list(from_order_only(action, rest), Token::Pipe2) == Some(
            (
                pieces(dyndep_texts(action)),
                (from_order_only(action, rest).len() - from_newline(rest).len()) as nat,
            ),
        ),
        from_order_only(action, rest).skip(
            from_order_only(action, rest).len() - from_newline(rest).len(),
        ) =~= from_newline(rest),
{
    hide(read);
    hide(run);
    hide(read_path);
    hide(read_paths);
    hide(token);
    hide(eat_whitespace);
    hide(esc);
    hide(units);
    hide(spellable);
    hide(spaced);
    let end = from_newline(rest);
    lemma_token_newline(rest);
    match action.dyndep {
        Some(dyndep) => {
            let text = path_text(dyndep);
            assert(dyndep_texts(action)[0] == text);
            assert(spellable(text));
            let spelling = esc(text, true);
            let tail = spelling + end;
            lemma_spelling_starts(text, end);
            lemma_token_pipe2(tail);
            let none = Seq::<Seq<char>>::empty();
            lemma_spaced_empty(none);
            assert(spelling + spaced(none) + Seq::<char>::empty() + end =~= tail);
            lemma_read_paths(text, none, Seq::<char>::empty(), end);
            assert(from_order_only(action, rest).skip(3) =~= tail);
            assert(seq![units(text, true)] + pieces(none) =~= pieces(dyndep_texts(action)));
            assert(tail.skip(spelling.len() as int) =~= end);
        },
        None => {
            lemma_spaced_empty(dyndep_texts(action));
            assert(end.skip(0) =~= end);
        },
    }
}

/// A list reads as its mark and the paths `front` spells.
proof fn lemma_read_marked_list(
    mark: Seq<char>,
    front: Seq<char>,
    end: Seq<char>,
    separator: Token,
    paths: Seq<Seq<Unit>>,
)
    requires
        token(mark + (front + end)) == Some((separator, mark.len())),
        read_paths(front + end) == Some((paths, front.len())),
    ensures
        read_list(mark + (front + end), separator) == Some((paths, mark.len() + front.len())),
        (mark + (front + end)).skip((mark.len() + front.len()) as int) =~= end,
{
    hide(read_paths);
    hide(token);
    assert((mark + (front + end)).skip(mark.len() as int) =~= front + end);
}

/// The implicit list reads as the toolchain stamp and the implicit
/// inputs.
proof fn lemma_read_implicit(action: LoweredAction, rest: Seq<char>)
    requires
        all_spellable(texts(action.implicit_inputs@)),
        all_spellable(dyndep_texts(action)),
    ensures
        from_pipe(action, rest).len() >= from_order_only(action, rest).len(),
        read_list(from_pipe(action, rest), Token::Pipe) == Some(
            (
                seq![units(TOOLCHAIN_STAMP@, true)] + pieces(texts(action.implicit_inputs@)),
                (from_pipe(action, rest).len() - from_order_only(action, rest).len()) as nat,
            ),
        ),
        from_pipe(action, rest).skip(
            from_pipe(action, rest).len() - from_order_only(action, rest).len(),
        ) =~= from_order_only(action, rest),
{
    hide(read);
    hide(run);
    hide(read_path);
    hide(read_paths);
    hide(token);
    hide(eat_whitespace);
    hide(esc);
    hide(units);
    hide(spellable);
    hide(spaced);
    hide(from_order_only);
    hide(read_list);
    hide(pieces);
    hide(all_spellable);
    let stamp = TOOLCHAIN_STAMP@;
    let implicit = texts(action.implicit_inputs@);
    let pad = order_only_pad(action);
    let end = from_order_only(action, rest);
    let tail = from_stamp(action, rest);
    lemma_stamp();
    assert(end.len() > 0 && ends_list(end[0])) by {
        lemma_read_order_only(action, rest);
    }
    assert(eat_whitespace(tail) == 0) by {
        lemma_spelling_starts(stamp, spaced(implicit) + pad + end);
        assert(tail =~= stamp + (spaced(implicit) + pad + end));
    }
    lemma_token_pipe(tail);
    lemma_read_paths(stamp, implicit, pad, end);
    lemma_read_marked_list(
        seq!['|', ' '],
        stamp + spaced(implicit) + pad,
        end,
        Token::Pipe,
        seq![units(stamp, true)] + pieces(implicit),
    );
}

/// The explicit list reads as the inputs.
proof fn lemma_read_inputs(action: LoweredAction, rest: Seq<char>)
    requires
        all_spellable(texts(action.inputs@)),
    ensures
        from_inputs(action, rest).len() >= from_pipe(action, rest).len(),
        eat_whitespace(from_inputs(action, rest)) == 0,
        read_paths(from_inputs(action, rest)) == Some(
            (
                pieces(texts(action.inputs@)),
                (from_inputs(action, rest).len() - from_pipe(action, rest).len()) as nat,
            ),
        ),
        from_inputs(action, rest).skip(
            from_inputs(action, rest).len() - from_pipe(action, rest).len(),
        ) =~= from_pipe(action, rest),
{
    hide(read);
    hide(run);
    hide(read_path);
    hide(read_paths);
    hide(token);
    hide(eat_whitespace);
    hide(esc);
    hide(units);
    hide(spellable);
    hide(spaced);
    hide(from_pipe);
    let inputs = texts(action.inputs@);
    let end = from_pipe(action, rest);
    assert(end.len() > 0 && end[0] == '|') by {
        reveal(from_pipe);
    }
    if inputs.len() == 0 {
        lemma_spaced_empty(inputs);
        lemma_read_no_paths(end);
        lemma_eat_end(end);
        assert(end.skip(0) =~= end);
    } else {
        lemma_read_spaced(inputs, seq![' '], end);
        lemma_spaced_front(inputs);
        assert(spaced(inputs).skip(1) =~= esc(inputs[0], true) + spaced(inputs.skip(1)));
        assert(from_inputs(action, rest) =~= esc(inputs[0], true) + (spaced(inputs.skip(1))
            + seq![' '] + end));
        lemma_spelling_starts(inputs[0], spaced(inputs.skip(1)) + seq![' '] + end);
    }
}

/// Theorem: the parser reads the line the writer makes of an edge
/// whose paths can be spelled as that edge's lists.
pub proof fn lemma_build_text_reads(action: LoweredAction)
    requires
        edge_spellable(action),
        action.outputs@.len() > 0,
    ensures
        build_text(action).len() >= 6,
        build_text(action).take(6) =~= "build "@,
        reads_as(build_text(action).skip(6), build_line_of(action)),
{
    reveal_strlit("build");
    reveal_strlit("build ");
    let outputs = texts(action.outputs@);
    let line = build_text(action).skip(6);
    lemma_spaced_front(outputs);
    assert(build_text(action).take(6) =~= "build "@);
    assert forall|rest: Seq<char>| #[trigger]
        read_build_line(line + rest) == Some((build_line_of(action), line.len())) by {
        lemma_line_reads(action, rest);
    }
}

pub(crate) proof fn lemma_skip_on(input: Seq<char>, n: nat, from_n: Seq<char>, k: nat, from_k: Seq<char>)
    requires
        n <= input.len(),
        input.skip(n as int) == from_n,
        k <= from_n.len(),
        from_n.skip(k as int) == from_k,
    ensures
        input.skip((n + k) as int) == from_k,
{
    assert(input.skip((n + k) as int) =~= from_n.skip(k as int));
}

/// The lists behind the rule read as the edge's inputs.
proof fn lemma_inputs_read(action: LoweredAction, rest: Seq<char>)
    requires
        edge_spellable(action),
    ensures
        read_inputs(from_inputs(action, rest)) == Some(
            (
                build_line_of(action).explicit,
                build_line_of(action).implicit,
                build_line_of(action).order_only,
                (from_inputs(action, rest).len() - rest.len()) as nat,
            ),
        ),
        from_inputs(action, rest).len() >= rest.len(),
        eat_whitespace(from_inputs(action, rest)) == 0,
{
    hide(read);
    hide(run);
    hide(read_path);
    hide(read_paths);
    hide(read_list);
    hide(token);
    hide(eat_whitespace);
    hide(esc);
    hide(units);
    hide(spellable);
    hide(spaced);
    hide(from_inputs);
    hide(from_pipe);
    hide(from_order_only);
    let s3 = from_inputs(action, rest);
    let s4 = from_pipe(action, rest);
    let s5 = from_order_only(action, rest);
    let s6 = from_newline(rest);
    lemma_read_inputs(action, rest);
    let a = (s3.len() - s4.len()) as nat;
    lemma_read_implicit(action, rest);
    let b = (s4.len() - s5.len()) as nat;
    lemma_skip_on(s3, a, s4, b, s5);
    lemma_read_order_only(action, rest);
    let c = (s5.len() - s6.len()) as nat;
    lemma_skip_on(s3, a + b, s5, c, s6);
    lemma_token_newline(rest);
}

proof fn lemma_line_reads(action: LoweredAction, rest: Seq<char>)
    requires
        edge_spellable(action),
        action.outputs@.len() > 0,
    ensures
        read_build_line(build_text(action).skip(6) + rest) == Some(
            (build_line_of(action), (build_text(action).len() - 6) as nat),
        ),
        build_text(action).len() >= 6,
{
    hide(read);
    hide(run);
    hide(read_path);
    hide(read_paths);
    hide(read_inputs);
    hide(read_ident);
    hide(token);
    hide(eat_whitespace);
    hide(esc);
    hide(units);
    hide(spellable);
    hide(spaced);
    hide(from_inputs);
    let outputs = texts(action.outputs@);
    let rule = rule_text(action.kind);
    let input = build_text(action).skip(6) + rest;
    let s1 = from_colon(action, rest);
    let s2 = from_rule(action, rest);
    let s3 = from_inputs(action, rest);
    // The outputs.
    lemma_line_split(action, rest);
    lemma_read_spaced(outputs, Seq::<char>::empty(), s1);
    let a = (spaced(outputs).len() - 1) as nat;
    assert(input.skip(a as int) =~= s1);
    // The colon and the rule.
    lemma_rule_is_name(action.kind);
    lemma_eat_solid(s2);
    lemma_token_colon(s2);
    assert(s1.skip(2) =~= s2);
    lemma_skip_on(input, a, s1, 2, s2);
    lemma_inputs_read(action, rest);
    lemma_eat_space(s3);
    lemma_read_ident(rule, seq![' '] + s3);
    let c = (rule.len() + 1) as nat;
    assert(s2.skip(c as int) =~= s3);
    lemma_skip_on(input, a + 2, s2, c, s3);
}

proof fn lemma_assoc(a: Seq<char>, b: Seq<char>, c: Seq<char>)
    ensures
        a + b + c == a + (b + c),
{
    assert(a + b + c =~= a + (b + c));
}

/// Ten pieces and what follows them, grouped from the right.
proof fn lemma_flat(
    b: Seq<char>,
    o: Seq<char>,
    c: Seq<char>,
    r: Seq<char>,
    i: Seq<char>,
    p: Seq<char>,
    s: Seq<char>,
    m: Seq<char>,
    x: Seq<char>,
    n: Seq<char>,
    rest: Seq<char>,
)
    ensures
        b + o + c + r + i + p + s + m + x + n + rest == b + (o + (c + (r + (i + (p + (s + (m + (x
            + (n + rest))))))))),
{
    let t9 = n + rest;
    lemma_assoc(b + o + c + r + i + p + s + m + x, n, rest);
    let t8 = x + t9;
    lemma_assoc(b + o + c + r + i + p + s + m, x, t9);
    let t7 = m + t8;
    lemma_assoc(b + o + c + r + i + p + s, m, t8);
    let t6 = s + t7;
    lemma_assoc(b + o + c + r + i + p, s, t7);
    let t5 = p + t6;
    lemma_assoc(b + o + c + r + i, p, t6);
    let t4 = i + t5;
    lemma_assoc(b + o + c + r, i, t5);
    let t3 = r + t4;
    lemma_assoc(b + o + c, r, t4);
    let t2 = c + t3;
    lemma_assoc(b + o, c, t3);
    lemma_assoc(b, o, t2);
}

proof fn lemma_tail_order_only(action: LoweredAction, rest: Seq<char>)
    ensures
        order_only_text(action) + (seq!['\n'] + rest) == order_only_pad(action) + from_order_only(
            action,
            rest,
        ),
{
    assert(order_only_text(action) + (seq!['\n'] + rest) =~= order_only_pad(action)
        + from_order_only(action, rest));
}

proof fn lemma_tail_pipe(action: LoweredAction, rest: Seq<char>)
    ensures
        seq![' ', '|', ' '] + (TOOLCHAIN_STAMP@ + (spaced(texts(action.implicit_inputs@)) + (
        order_only_pad(action) + from_order_only(action, rest)))) == seq![' '] + from_pipe(
            action,
            rest,
        ),
{
    hide(spaced);
    hide(from_order_only);
    hide(order_only_pad);
    assert(seq![' ', '|', ' '] + (TOOLCHAIN_STAMP@ + (spaced(texts(action.implicit_inputs@)) + (
    order_only_pad(action) + from_order_only(action, rest)))) =~= seq![' '] + from_pipe(
        action,
        rest,
    ));
}

proof fn lemma_tail_inputs(action: LoweredAction, rest: Seq<char>)
    ensures
        spaced(texts(action.inputs@)) + (seq![' '] + from_pipe(action, rest)) == seq![' ']
            + from_inputs(action, rest),
{
    hide(spaced);
    hide(esc);
    hide(from_pipe);
    let inputs = texts(action.inputs@);
    if inputs.len() == 0 {
        lemma_spaced_empty(inputs);
    } else {
        lemma_spaced_front(inputs);
    }
    assert(spaced(inputs) + (seq![' '] + from_pipe(action, rest)) =~= seq![' '] + from_inputs(
        action,
        rest,
    ));
}

/// What is behind the `build` token and its space, when the pieces
/// behind the token regroup as `outputs` and `behind`.
proof fn lemma_skip_front(
    build: Seq<char>,
    outputs: Seq<char>,
    behind: Seq<char>,
    flat: Seq<char>,
    rest: Seq<char>,
)
    requires
        flat + rest == build + (outputs + behind),
        build.len() == 5,
        outputs.len() >= 1,
        flat.len() >= 6,
    ensures
        flat.skip(6) + rest == outputs.skip(1) + Seq::<char>::empty() + behind,
{
    let whole = flat + rest;
    assert forall|k: int| 0 <= k < whole.len() - 6 implies #[trigger] (flat.skip(6) + rest)[k] == (
    outputs.skip(1) + Seq::<char>::empty() + behind)[k] by {
        assert((flat.skip(6) + rest)[k] == whole[k + 6]);
    }
    assert(flat.skip(6) + rest =~= outputs.skip(1) + Seq::<char>::empty() + behind);
}

/// The line behind the `build` token is the outputs and what follows
/// them.
proof fn lemma_line_split(action: LoweredAction, rest: Seq<char>)
    requires
        action.outputs@.len() > 0,
    ensures
        build_text(action).len() >= 6,
        build_text(action).skip(6) + rest == spaced(texts(action.outputs@)).skip(1)
            + Seq::<char>::empty() + from_colon(action, rest),
        build_text(action).len() - 6 + rest.len() == spaced(texts(action.outputs@)).len() - 1
            + from_colon(action, rest).len(),
{
    hide(spaced);
    hide(esc);
    hide(from_pipe);
    hide(from_inputs);
    hide(from_order_only);
    hide(order_only_text);
    hide(order_only_pad);
    reveal_strlit("build");
    let build = "build"@;
    let outputs = spaced(texts(action.outputs@));
    let colon = seq![':', ' '];
    let rule = rule_text(action.kind);
    let inputs = spaced(texts(action.inputs@));
    let pipe = seq![' ', '|', ' '];
    let stamp = TOOLCHAIN_STAMP@;
    let implicit = spaced(texts(action.implicit_inputs@));
    let order_only = order_only_text(action);
    let newline = seq!['\n'];
    lemma_spaced_front(texts(action.outputs@));
    lemma_flat(
        build,
        outputs,
        colon,
        rule,
        inputs,
        pipe,
        stamp,
        implicit,
        order_only,
        newline,
        rest,
    );
    lemma_tail_order_only(action, rest);
    lemma_tail_pipe(action, rest);
    lemma_tail_inputs(action, rest);
    let behind = from_colon(action, rest);
    assert(build_text(action) + rest == build + (outputs + behind));
    lemma_skip_front(build, outputs, behind, build_text(action), rest);
}

// The writer.

fn rule_name(kind: LoweredActionKind) -> (name: &'static str)
    ensures
        name@ == rule_text(kind),
{
    match kind {
        LoweredActionKind::CompileC => "c_compile",
        LoweredActionKind::CompileCpp => "cxx_compile",
        LoweredActionKind::SyntaxCheckC => "c_check",
        LoweredActionKind::SyntaxCheckCpp => "cxx_check",
        LoweredActionKind::Assemble => "assemble",
        LoweredActionKind::ArchiveStaticLibrary => "cxx_archive",
        LoweredActionKind::LinkExecutable => "link_executable",
        LoweredActionKind::ScanCpp => "cxx_scan",
        LoweredActionKind::CollateModules => "cxx_collate",
    }
}

/// `error` is of the kind `path` gives. The path that a
/// [`NinjaError::PathHasNewline`] carries is not stated.
pub open spec fn path_refused(path: Seq<char>, error: NinjaError) -> bool {
    !spellable(path) && if path.len() == 0 {
        error is EmptyPath
    } else {
        error is PathHasNewline
    }
}

/// The first of `paths` that has no spelling decides the kind of `error`.
pub open spec fn paths_refused(paths: Seq<Seq<char>>, error: NinjaError) -> bool {
    exists|i: int|
        0 <= i < paths.len() && path_refused(#[trigger] paths[i], error) && all_spellable(paths.take(i))
}

/// The paths of the edge's line, in the order they are written.
pub open spec fn line_paths(action: LoweredAction) -> Seq<Seq<char>> {
    texts(action.outputs@) + texts(action.inputs@) + texts(action.implicit_inputs@) + dyndep_texts(action)
}

/// `error` holds the first value of `bindings` that has no spelling.
pub open spec fn values_refused(bindings: Seq<(Variable, String)>, error: NinjaError) -> bool {
    exists|i: int| {
        &&& 0 <= i < bindings.len()
        &&& has_bad((#[trigger] bindings[i]).1@)
        &&& values_spellable(bindings.take(i))
        &&& error matches NinjaError::ValueHasNewline(value) && value@ == bindings[i].1@
    }
}

/// The first path of the line that has no spelling decides the kind of
/// `error`. When every path has one, `error` holds the first value
/// without.
pub open spec fn statement_refused(
    action: LoweredAction,
    bindings: Seq<(Variable, String)>,
    error: NinjaError,
) -> bool {
    if edge_spellable(action) {
        values_refused(bindings, error)
    } else {
        paths_refused(line_paths(action), error)
    }
}

/// The first bad path of a part is the first of the whole when all
/// before that part are fine.
proof fn lemma_part_refused(before: Seq<Seq<char>>, part: Seq<Seq<char>>, after: Seq<Seq<char>>)
    requires
        all_spellable(before),
    ensures
        forall|error: NinjaError| #[trigger] paths_refused(part, error) ==> !all_spellable(part)
            && paths_refused(before + part + after, error),
{
    let all = before + part + after;
    assert forall|error: NinjaError| #[trigger] paths_refused(part, error) implies !all_spellable(part)
        && paths_refused(all, error) by {
        let i = choose|i: int|
            0 <= i < part.len() && path_refused(#[trigger] part[i], error) && all_spellable(part.take(i));
        let at = before.len() + i;
        assert(all[at] == part[i]);
        assert forall|j: int| 0 <= j < at implies spellable(#[trigger] all.take(at)[j]) by {
            if j < before.len() {
                assert(all.take(at)[j] == before[j]);
            } else {
                assert(all.take(at)[j] == part.take(i)[j - before.len()]);
            }
        }
    }
}

/// Write the spelling of a path in a `build` statement.
///
/// # Errors
/// When the path is empty, or holds a character with no spelling.
fn append_path(out: &mut String, path: &Utf8PathBuf) -> (r: Result<(), NinjaError>)
    ensures
        match r {
            Ok(()) => spellable(path_text(*path))
                && final(out)@ == old(out)@ + esc(path_text(*path), true),
            Err(error) => path_refused(path_text(*path), error),
        },
{
    let text = path_str(path);
    if text.is_empty() {
        return Err(NinjaError::EmptyPath);
    }
    append_escaped(out, text, true)
}

/// The spelling of a path in a `build` statement.
///
/// # Errors
/// When the path is empty, or holds a character with no spelling.
fn spell_path(path: &Utf8PathBuf) -> (r: Result<String, NinjaError>)
    ensures
        match r {
            Ok(spelling) => spellable(path_text(*path)) && spelling@ == esc(path_text(*path), true),
            Err(error) => path_refused(path_text(*path), error),
        },
{
    let mut out = String::new();
    append_path(&mut out, path)?;
    Ok(out)
}

/// Writes each path behind a space.
fn write_spaced(out: &mut String, paths: &[Utf8PathBuf]) -> (r: Result<(), NinjaError>)
    ensures
        match r {
            Ok(()) => all_spellable(texts(paths@)) && final(out)@ == old(out)@ + spaced(
                texts(paths@),
            ),
            Err(error) => paths_refused(texts(paths@), error),
        },
{
    let mut i = 0;
    while i < paths.len()
        invariant
            i <= paths.len(),
            all_spellable(texts(paths@).take(i as int)),
            out@ == old(out)@ + spaced(texts(paths@).take(i as int)),
        decreases paths.len() - i,
    {
        out.push(' ');
        if let Err(error) = append_path(out, &paths[i]) {
            proof {
                assert(texts(paths@)[i as int] == path_text(paths@[i as int]));
            }
            return Err(error);
        }
        proof {
            let done = texts(paths@).take(i + 1);
            assert(done.drop_last() =~= texts(paths@).take(i as int));
            assert(out@ =~= old(out)@ + spaced(done));
        }
        i += 1;
    }
    proof {
        assert(texts(paths@).take(paths@.len() as int) =~= texts(paths@));
    }
    Ok(())
}

/// The line is its pieces in the order the writer appends them.
proof fn lemma_line_parts(
    start: Seq<char>,
    outputs: Seq<char>,
    rule: Seq<char>,
    inputs: Seq<char>,
    implicit: Seq<char>,
    order_only: Seq<char>,
    head: Seq<char>,
    line: Seq<char>,
)
    requires
        head == start + "build"@ + outputs + ": "@ + rule + inputs + " | "@ + TOOLCHAIN_STAMP@
            + implicit,
        line == (head + order_only).push('\n'),
    ensures
        line == start + ("build"@ + outputs + seq![':', ' '] + rule + inputs + seq![' ', '|', ' ']
            + TOOLCHAIN_STAMP@ + implicit + order_only + seq!['\n']),
{
    reveal_strlit(": ");
    reveal_strlit(" | ");
    assert(": "@ =~= seq![':', ' ']);
    assert(" | "@ =~= seq![' ', '|', ' ']);
    assert(line =~= start + ("build"@ + outputs + seq![':', ' '] + rule + inputs + seq![
        ' ',
        '|',
        ' ',
    ] + TOOLCHAIN_STAMP@ + implicit + order_only + seq!['\n']));
}

/// Writes the first line of an edge's `build` statement.
///
/// # Errors
/// When a path of the edge is empty, or holds a character with no
/// spelling.
pub fn write_build_line(out: &mut String, action: &LoweredAction) -> (r: Result<(), NinjaError>)
    ensures
        match r {
            Ok(()) => {
                &&& edge_spellable(*action)
                &&& final(out)@ == old(out)@ + build_text(*action)
                &&& action.outputs@.len() > 0 ==> build_text(*action).take(6) =~= "build "@
                    && reads_as(build_text(*action).skip(6), build_line_of(*action))
            },
            Err(error) => !edge_spellable(*action) && paths_refused(line_paths(*action), error),
        },
{
    let ghost start = out@;
    let ghost (outputs, inputs, implicit, dyndep) = (
        texts(action.outputs@), texts(action.inputs@), texts(action.implicit_inputs@), dyndep_texts(*action),
    );
    proof {
        let none = Seq::<Seq<char>>::empty();
        lemma_part_refused(none, outputs, inputs + implicit + dyndep);
        assert(none + outputs + (inputs + implicit + dyndep) =~= line_paths(*action));
    }
    out.push_str("build");
    write_spaced(out, &action.outputs)?;
    out.push_str(": ");
    out.push_str(rule_name(action.kind));
    proof {
        lemma_part_refused(outputs, inputs, implicit + dyndep);
        assert(outputs + inputs + (implicit + dyndep) =~= line_paths(*action));
    }
    write_spaced(out, &action.inputs)?;
    // Relative to the build root Ninja runs in (`-C`).
    out.push_str(" | ");
    out.push_str(TOOLCHAIN_STAMP);
    proof {
        lemma_part_refused(outputs + inputs, implicit, dyndep);
    }
    write_spaced(out, &action.implicit_inputs)?;
    let ghost head = out@;
    // Ninja reads a dyndep file once the edge that writes it has run,
    // which naming it as an input orders.
    if let Some(dyndep) = &action.dyndep {
        let spelling = match spell_path(dyndep) {
            Ok(spelling) => spelling,
            Err(error) => {
                proof {
                    let path = dyndep_texts(*action);
                    let none = Seq::<Seq<char>>::empty();
                    assert(path[0] == path_text(*dyndep));
                    assert(path.take(0) =~= none);
                    assert(paths_refused(path, error));
                    lemma_part_refused(outputs + inputs + implicit, path, none);
                    assert(outputs + inputs + implicit + path + none =~= line_paths(*action));
                }
                return Err(error);
            },
        };
        out.push_str(" || ");
        out.push_str(spelling.as_str());
    }
    proof {
        reveal_strlit(" || ");
        assert(out@ =~= head + order_only_text(*action));
    }
    out.push('\n');
    proof {
        lemma_line_parts(
            start,
            spaced(texts(action.outputs@)),
            rule_text(action.kind),
            spaced(texts(action.inputs@)),
            spaced(texts(action.implicit_inputs@)),
            order_only_text(*action),
            head,
            out@,
        );
        if action.outputs@.len() > 0 {
            lemma_build_text_reads(*action);
        }
    }
    Ok(())
}

// Bindings.

/// One binding's line.
pub open spec fn binding_text(name: Seq<char>, value: Seq<char>) -> Seq<char> {
    seq![' ', ' '] + name + seq![' ', '=', ' '] + esc(value, false) + seq!['\n']
}

/// Each binding's line, in order.
pub open spec fn bindings_text(bindings: Seq<(Seq<char>, Seq<char>)>) -> Seq<char>
    decreases bindings.len(),
{
    if bindings.len() == 0 {
        seq![]
    } else {
        bindings_text(bindings.drop_last()) + binding_text(bindings.last().0, bindings.last().1)
    }
}

/// Whether each binding has a name the parser reads as one and a value
/// that can be spelled.
pub open spec fn bindable(bindings: Seq<(Seq<char>, Seq<char>)>) -> bool {
    forall|i: int|
        0 <= i < bindings.len() ==> is_name((#[trigger] bindings[i]).0) && !has_bad(bindings[i].1)
}

/// What the parser is to read the bindings as.
pub open spec fn bound(bindings: Seq<(Seq<char>, Seq<char>)>) -> Seq<(Seq<char>, Seq<Unit>)> {
    bindings.map_values(|binding: (Seq<char>, Seq<char>)| (binding.0, units(binding.1, false)))
}

proof fn lemma_bindings_front(bindings: Seq<(Seq<char>, Seq<char>)>)
    requires
        bindings.len() > 0,
    ensures
        bindings_text(bindings) == binding_text(bindings[0].0, bindings[0].1) + bindings_text(
            bindings.skip(1),
        ),
    decreases bindings.len(),
{
    let first = binding_text(bindings[0].0, bindings[0].1);
    if bindings.len() == 1 {
        assert(bindings.drop_last() =~= Seq::<(Seq<char>, Seq<char>)>::empty());
        assert(bindings.skip(1) =~= Seq::<(Seq<char>, Seq<char>)>::empty());
        assert(bindings_text(bindings.drop_last()) =~= Seq::<char>::empty());
        assert(bindings_text(bindings) =~= first + bindings_text(bindings.skip(1)));
    } else {
        lemma_bindings_front(bindings.drop_last());
        assert(bindings.drop_last().skip(1) =~= bindings.skip(1).drop_last());
        assert(bindings.skip(1).last() == bindings.last());
        assert(bindings_text(bindings) =~= first + bindings_text(bindings.skip(1)));
    }
}

/// Both edge values and unevaluated rule expressions follow the same
/// assignment syntax. The RHS reader supplies the pieces through the LF.
pub(crate) proof fn lemma_read_assignment(
    name: Seq<char>, spelling: Seq<char>, pieces: Seq<Unit>, rest: Seq<char>,
)
    requires
        is_name(name),
        eat_whitespace(seq![' '] + (spelling + (seq!['\n'] + rest))) == 1,
        read(spelling + (seq!['\n'] + rest), false) == (Read::Done {
            units: pieces, consumed: spelling.len() + 1,
        }),
    ensures
        read_let(name + seq![' ', '=', ' '] + spelling + seq!['\n'] + rest)
            == Some((name, pieces, name.len() + spelling.len() + 4)),
{
    hide(read);
    hide(read_ident);
    hide(eat_whitespace);
    hide(is_name);
    let end = seq!['\n'] + rest;
    let from_value = spelling + end;
    let from_equals = seq!['=', ' '] + from_value;
    let input = name + seq![' ', '=', ' '] + spelling + seq!['\n'] + rest;
    assert(input =~= name + (seq![' '] + from_equals));
    lemma_read_ident(name, seq![' '] + from_equals);
    lemma_eat_space(from_equals);
    lemma_eat_solid(from_equals);
    let a = (name.len() + 1) as nat;
    assert(input.skip(a as int) =~= from_equals);
    lemma_no_spaces(from_equals);
    assert(from_equals.skip(1) =~= seq![' '] + from_value);
    assert(input.skip((a + 2) as int) =~= from_value);
}

/// The parser reads a binding's line behind its indent as the binding.
pub(crate) proof fn lemma_read_let(name: Seq<char>, value: Seq<char>, rest: Seq<char>)
    requires
        is_name(name),
        !has_bad(value),
    ensures
        read_let(name + seq![' ', '=', ' '] + esc(value, false) + seq!['\n'] + rest) == Some(
            (name, units(value, false), name.len() + 3 + esc(value, false).len() + 1),
        ),
{
    lemma_reads_back(value, false);
    lemma_read_ends(esc(value, false), value, false, seq!['\n'] + rest);
    lemma_read_assignment(name, esc(value, false), units(value, false), rest);
}

/// The version decision and the file binding that `expanded` and
/// `expanded_defaults` need. No following rule text is consumed.
pub open spec fn header(text: Seq<char>, modules: bool) -> bool {
    let version = if modules { "1.11"@ } else { "1.10"@ };
    forall|rest: Seq<char>, file: spec_fn(Seq<char>) -> Seq<char>| #[trigger]
        read_header(text + rest, file) == Some((
            version, assign(assign(file, "ninja_required_version"@, version), pipe_name(), seq!['|']),
            text.len(),
        ))
}

// The two fixed names and their values need no escaping.
proof fn lemma_header_literals(version: Seq<char>)
    requires
        version == "1.11"@ || version == "1.10"@,
    ensures
        is_name("ninja_required_version"@),
        is_name(pipe_name()),
        "pipe"@ == pipe_name(),
        !has_bad(version),
        esc(version, false) == version,
        !has_bad(seq!['|']),
        esc(seq!['|'], false) == seq!['|'],
        "ninja_required_version = "@ == "ninja_required_version"@ + seq![' ', '=', ' '],
        "\npipe = |\n\n"@ == seq!['\n'] + pipe_name() + seq![' ', '=', ' ', '|', '\n', '\n'],
{
    reveal_strlit("ninja_required_version");
    reveal_strlit("ninja_required_version = ");
    reveal_strlit("1.10");
    reveal_strlit("1.11");
    reveal_strlit("\npipe = |\n\n");
    reveal_strlit("pipe");
    let key = "ninja_required_version"@;
    assert forall|i: int| 0 <= i < key.len() implies is_name_char(#[trigger] key[i], true) by {}
    assert("pipe"@ =~= pipe_name());
    assert(esc(version, false) =~= version) by { reveal_with_fuel(esc, 5); }
    assert(esc(seq!['|'], false) =~= seq!['|']) by { reveal_with_fuel(esc, 2); }
    assert("ninja_required_version = "@ =~= key + seq![' ', '=', ' ']);
    assert("\npipe = |\n\n"@ =~= seq!['\n'] + pipe_name() + seq![' ', '=', ' ', '|', '\n', '\n']);
}

proof fn lemma_header(text: Seq<char>, modules: bool)
    requires
        text == "# Generated by cabin. Do not edit by hand.\n"@ + "ninja_required_version = "@
            + (if modules { "1.11"@ } else { "1.10"@ }) + "\npipe = |\n\n"@,
    ensures
        header(text, modules),
{
    hide(token);
    hide(read_let);
    hide(eval);
    hide(units);
    hide(esc);
    let version = if modules { "1.11"@ } else { "1.10"@ };
    lemma_header_literals(version);
    let key = "ninja_required_version"@;
    let pipe = pipe_name();
    let comment = "# Generated by cabin. Do not edit by hand.\n"@;
    let n = comment.len() as int;
    let a = key.len() + version.len() + 4;
    let b = pipe.len() + 5;
    assert forall|rest: Seq<char>, file: spec_fn(Seq<char>) -> Seq<char>| #[trigger]
        read_header(text + rest, file) == Some((
            version, assign(assign(file, key, version), pipe, seq!['|']), text.len(),
        )) by {
        let blank = seq!['\n'] + rest;
        let second = pipe + seq![' ', '=', ' '] + seq!['|'] + seq!['\n'] + blank;
        let first = key + seq![' ', '=', ' '] + version + seq!['\n'] + second;
        lemma_read_let(key, version, second);
        lemma_read_let(pipe, seq!['|'], blank);
        lemma_eval_units(version, false, file);
        lemma_eval_units(seq!['|'], false, assign(file, key, version));
        lemma_token_newline(rest);
        let input = text + rest;
        assert(input.take(n) =~= comment);
        assert(input.skip(n) =~= first);
        assert(input.skip(n + a) =~= second);
        assert(input.skip(n + a + b) =~= blank);
    }
}

pub open spec fn scans(action: BuildAction) -> bool {
    action matches BuildAction::Compile(c) && c.mode is Scan
}

/// Whether `action` runs under a module rule.
pub open spec fn for_modules(action: BuildAction) -> bool {
    action is Collate || scans(action)
}

pub open spec fn uses_modules(actions: Seq<BuildAction>) -> bool {
    exists|i: int| 0 <= i < actions.len() && for_modules(#[trigger] actions[i])
}

fn has_collation(actions: &[BuildAction]) -> (found: bool)
    ensures
        found == exists|i: int| 0 <= i < actions.len() && #[trigger] actions@[i] is Collate,
{
    for action in iter: actions
        invariant
            forall|i: int| 0 <= i < iter.index() ==> !(#[trigger] actions@[i] is Collate),
    {
        if matches!(action, BuildAction::Collate(_)) {
            return true;
        }
    }
    false
}

fn has_scan(actions: &[BuildAction]) -> (found: bool)
    ensures
        found == exists|i: int| 0 <= i < actions.len() && scans(#[trigger] actions@[i]),
{
    for action in iter: actions
        invariant
            forall|i: int| 0 <= i < iter.index() ==> !scans(#[trigger] actions@[i]),
    {
        if matches!(action, BuildAction::Compile(CompileAction { mode: CompileMode::Scan { .. }, .. })) {
            assert(scans(actions@[iter.index() as int]));
            return true;
        }
    }
    false
}

/// Modules need Ninja 1.11. Ninja has no escape for `|` in a path,
/// so `escape_path` references the file variable bound here.
pub(crate) fn write_header(actions: &[BuildAction]) -> (result: (String, bool))
    ensures
        result.1 == uses_modules(actions@),
        header(result.0@, result.1),
{
    let modules = has_collation(actions) || has_scan(actions);
    assert(modules == uses_modules(actions@));
    let version = if modules { "1.11" } else { "1.10" };
    let mut out = String::new();
    out.push_str("# Generated by cabin. Do not edit by hand.\n");
    out.push_str("ninja_required_version = ");
    out.push_str(version);
    out.push_str("\npipe = |\n\n");
    proof {
        lemma_header(out@, modules);
    }
    (out, modules)
}

/// A binding's line is an indent and what `ParseLet` reads.
pub(crate) proof fn lemma_token_indent(name: Seq<char>, tail: Seq<char>)
    requires
        is_name(name),
    ensures
        token(seq![' ', ' '] + (name + tail)) == Some((Token::Indent, 2nat)),
{
    let behind = name + tail;
    let text = seq![' ', ' '] + behind;
    assert(text.skip(2) =~= behind);
    lemma_eat_solid(behind);
    reveal_with_fuel(run, 3);
}

/// The parser reads one binding's line as the binding.
proof fn lemma_read_binding(name: Seq<char>, value: Seq<char>, behind: Seq<char>)
    requires
        is_name(name),
        !has_bad(value),
    ensures
        binding_text(name, value).len() > 2,
        token(binding_text(name, value) + behind) == Some((Token::Indent, 2nat)),
        read_let((binding_text(name, value) + behind).skip(2)) == Some(
            (name, units(value, false), (binding_text(name, value).len() - 2) as nat),
        ),
        (binding_text(name, value) + behind).skip(binding_text(name, value).len() as int)
            == behind,
{
    hide(read_let);
    hide(token);
    hide(esc);
    hide(units);
    hide(is_name);
    let spelling = esc(value, false);
    let line = binding_text(name, value);
    let tail = seq![' ', '=', ' '] + spelling + seq!['\n'] + behind;
    assert(line + behind =~= seq![' ', ' '] + (name + tail));
    lemma_token_indent(name, tail);
    assert((line + behind).skip(2) =~= name + seq![' ', '=', ' '] + spelling + seq!['\n']
        + behind);
    lemma_read_let(name, value, behind);
    assert((line + behind).skip(line.len() as int) =~= behind);
}

proof fn lemma_bound_front(bindings: Seq<(Seq<char>, Seq<char>)>)
    requires
        bindings.len() > 0,
    ensures
        bound(bindings) == seq![(bindings[0].0, units(bindings[0].1, false))] + bound(
            bindings.skip(1),
        ),
{
    assert(bound(bindings) =~= seq![(bindings[0].0, units(bindings[0].1, false))] + bound(
        bindings.skip(1),
    ));
}

/// At the newline of an empty line the bindings end.
pub(crate) proof fn lemma_read_no_bindings(rest: Seq<char>)
    requires
        rest.len() > 0,
        rest[0] == '\n',
    ensures
        read_bindings(rest) == Some((Seq::<(Seq<char>, Seq<Unit>)>::empty(), 0nat)),
{
    lemma_no_spaces(rest);
}

/// Theorem: the parser reads the lines the writer makes of bindings
/// as those bindings, in order, up to the newline that ends the
/// statement.
proof fn lemma_read_bindings(bindings: Seq<(Seq<char>, Seq<char>)>, rest: Seq<char>)
    requires
        bindable(bindings),
        rest.len() > 0,
        rest[0] == '\n',
    ensures
        read_bindings(bindings_text(bindings) + rest) == Some(
            (bound(bindings), bindings_text(bindings).len()),
        ),
    decreases bindings.len(),
{
    hide(read_let);
    hide(token);
    hide(esc);
    hide(units);
    hide(is_name);
    hide(binding_text);
    hide(bound);
    let input = bindings_text(bindings) + rest;
    if bindings.len() == 0 {
        assert(input =~= rest);
        lemma_read_no_bindings(rest);
        assert(bound(bindings) =~= Seq::<(Seq<char>, Seq<Unit>)>::empty()) by {
            reveal(bound);
        }
    } else {
        let name = bindings[0].0;
        let value = bindings[0].1;
        let more = bindings.skip(1);
        assert(is_name(name) && !has_bad(value));
        assert(bindable(more)) by {
            assert forall|i: int| 0 <= i < more.len() implies is_name((#[trigger] more[i]).0)
                && !has_bad(more[i].1) by {
                assert(more[i] == bindings[i + 1]);
            }
        }
        let first = binding_text(name, value);
        let behind = bindings_text(more) + rest;
        lemma_bindings_front(bindings);
        lemma_assoc(first, bindings_text(more), rest);
        lemma_read_binding(name, value, behind);
        lemma_read_bindings(more, rest);
        lemma_bound_front(bindings);
    }
}

/// A variable an edge binds.
#[derive(Clone, Copy)]
pub enum Variable {
    /// The command line, under the name the edge's rule reads it by.
    Command,
    Dyndep,
    Depfile,
    Deps,
    MsvcDepsPrefix,
    Rspfile,
    RspfileContent,
    RspFile,
    RspHead,
    RspTail,
    Description,
}

/// The name a variable is bound by.  A check edge's command line is
/// `checkcmd` and an archive edge's `archivecmd`, which their rules
/// wrap; bound as `command` it would run in place of the rule's.
pub open spec fn variable_text(kind: LoweredActionKind, variable: Variable) -> Seq<char> {
    match variable {
        Variable::Command => match kind {
            LoweredActionKind::SyntaxCheckC | LoweredActionKind::SyntaxCheckCpp => "checkcmd"@,
            LoweredActionKind::ArchiveStaticLibrary => "archivecmd"@,
            LoweredActionKind::CompileC
            | LoweredActionKind::CompileCpp
            | LoweredActionKind::Assemble
            | LoweredActionKind::LinkExecutable
            | LoweredActionKind::ScanCpp
            | LoweredActionKind::CollateModules => "command"@,
        },
        Variable::Dyndep => "dyndep"@,
        Variable::Depfile => "depfile"@,
        Variable::Deps => "deps"@,
        Variable::MsvcDepsPrefix => "msvc_deps_prefix"@,
        Variable::Rspfile => "rspfile"@,
        Variable::RspfileContent => "rspfile_content"@,
        Variable::RspFile => "rsp_file"@,
        Variable::RspHead => "rsp_head"@,
        Variable::RspTail => "rsp_tail"@,
        Variable::Description => "description"@,
    }
}

fn variable_name(kind: LoweredActionKind, variable: Variable) -> (name: &'static str)
    ensures
        name@ == variable_text(kind, variable),
{
    match variable {
        Variable::Command => match kind {
            LoweredActionKind::SyntaxCheckC | LoweredActionKind::SyntaxCheckCpp => "checkcmd",
            LoweredActionKind::ArchiveStaticLibrary => "archivecmd",
            LoweredActionKind::CompileC
            | LoweredActionKind::CompileCpp
            | LoweredActionKind::Assemble
            | LoweredActionKind::LinkExecutable
            | LoweredActionKind::ScanCpp
            | LoweredActionKind::CollateModules => "command",
        },
        Variable::Dyndep => "dyndep",
        Variable::Depfile => "depfile",
        Variable::Deps => "deps",
        Variable::MsvcDepsPrefix => "msvc_deps_prefix",
        Variable::Rspfile => "rspfile",
        Variable::RspfileContent => "rspfile_content",
        Variable::RspFile => "rsp_file",
        Variable::RspHead => "rsp_head",
        Variable::RspTail => "rsp_tail",
        Variable::Description => "description",
    }
}

pub(crate) proof fn lemma_variable_is_name(kind: LoweredActionKind, variable: Variable)
    ensures
        is_name(variable_text(kind, variable)),
        variable_text(kind, variable) != pipe_name(),
        variable_text(kind, variable) == variable_text(kind, Variable::Command)
            <==> variable is Command,
{
    reveal_strlit("checkcmd");
    reveal_strlit("archivecmd");
    reveal_strlit("command");
    reveal_strlit("dyndep");
    reveal_strlit("depfile");
    reveal_strlit("deps");
    reveal_strlit("msvc_deps_prefix");
    reveal_strlit("rspfile");
    reveal_strlit("rspfile_content");
    reveal_strlit("rsp_file");
    reveal_strlit("rsp_head");
    reveal_strlit("rsp_tail");
    reveal_strlit("description");
    let name = variable_text(kind, variable);
    if name == pipe_name() {
        assert(name[0] == 'p');
    }
    assert forall|i: int| 0 <= i < name.len() implies is_name_char(#[trigger] name[i], true) by {}
}

/// Each binding under the name it is written by.
pub open spec fn named(kind: LoweredActionKind, bindings: Seq<(Variable, String)>) -> Seq<
    (Seq<char>, Seq<char>),
> {
    bindings.map_values(
        |binding: (Variable, String)| (variable_text(kind, binding.0), binding.1@),
    )
}

/// Whether every value can be spelled.
pub open spec fn values_spellable(bindings: Seq<(Variable, String)>) -> bool {
    forall|i: int| 0 <= i < bindings.len() ==> !has_bad((#[trigger] bindings[i]).1@)
}

/// Whether the rule of an edge of this kind takes the edge's command
/// line under a name of its own (`checkcmd`, `archivecmd`), so that
/// the rule can run it through a wrapper.
pub open spec fn rule_wraps(kind: LoweredActionKind) -> bool {
    kind is SyntaxCheckC || kind is SyntaxCheckCpp || kind is ArchiveStaticLibrary
}

/// Theorem: an edge whose rule wraps its command line binds no
/// `command`, which Ninja would run in place of the rule's.
pub proof fn lemma_wrapped_command_stands(kind: LoweredActionKind, bindings: Seq<(Variable, String)>)
    requires
        rule_wraps(kind),
    ensures
        !binds(bound(named(kind, bindings)), "command"@),
{
    reveal_strlit("checkcmd");
    reveal_strlit("archivecmd");
    reveal_strlit("command");
    reveal_strlit("dyndep");
    reveal_strlit("depfile");
    reveal_strlit("deps");
    reveal_strlit("msvc_deps_prefix");
    reveal_strlit("rspfile");
    reveal_strlit("rspfile_content");
    reveal_strlit("rsp_file");
    reveal_strlit("rsp_head");
    reveal_strlit("rsp_tail");
    reveal_strlit("description");
    let pairs = bound(named(kind, bindings));
    assert forall|i: int| 0 <= i < pairs.len() implies (#[trigger] pairs[i]).0 != "command"@ by {
        let name = variable_text(kind, bindings[i].0);
        assert(pairs[i].0 == name);
        assert(name.len() != 7 || name[0] != 'c');
    }
}

/// The statement as written: its first line, its bindings, and the
/// empty line that ends it.
pub open spec fn statement_text(action: LoweredAction, bindings: Seq<(Variable, String)>) -> Seq<
    char,
> {
    build_text(action) + bindings_text(named(action.kind, bindings)) + seq!['\n']
}

/// What the parser is to read the statement as.
pub open spec fn statement_of(action: LoweredAction, bindings: Seq<(Variable, String)>) -> Statement {
    Statement { line: build_line_of(action), bindings: bound(named(action.kind, bindings)) }
}

/// Edge bindings override the file even when the last value is empty.
/// This is edge scope, before a rule supplies any fallback.
pub open spec fn resolves(
    pairs: Seq<(Seq<char>, Seq<Unit>)>, supplied: Seq<(Seq<char>, Seq<char>)>,
    file: spec_fn(Seq<char>) -> Seq<char>, name: Seq<char>,
) -> bool {
    let matching = supplied.filter(|p: (Seq<char>, Seq<char>)| p.0 == name);
    &&& binds(pairs, name) == (matching.len() > 0)
    &&& edge_env(pairs, file)(name)
        == if matching.len() > 0 { matching.last().1 } else { file(name) }
}

pub open spec fn resolved(statement: Statement, supplied: Seq<(Seq<char>, Seq<char>)>) -> bool {
    forall|file: spec_fn(Seq<char>) -> Seq<char>, name: Seq<char>|
        #[trigger] resolves(statement.bindings, supplied, file, name)
}

proof fn lemma_resolution(
    supplied: Seq<(Seq<char>, Seq<char>)>, file: spec_fn(Seq<char>) -> Seq<char>, name: Seq<char>,
)
    ensures
        resolves(bound(supplied), supplied, file, name),
    decreases supplied.len(),
{
    reveal(Seq::filter);
    let pairs = bound(supplied);
    if supplied.len() > 0 {
        let before = supplied.drop_last();
        assert(pairs.drop_last() =~= bound(before));
        assert(pairs.last() == (supplied.last().0, units(supplied.last().1, false)));
        if supplied.last().0 == name {
            lemma_eval_units(supplied.last().1, false, file);
            assert(pairs[pairs.len() - 1].0 == name);
        } else {
            lemma_resolution(before, file, name);
            assert(binds(pairs, name) == binds(pairs.drop_last(), name)) by {
                if binds(pairs, name) {
                    let i = choose|i: int| 0 <= i < pairs.len() && (#[trigger] pairs[i]).0 == name;
                    assert(pairs.drop_last()[i].0 == name);
                }
                if binds(pairs.drop_last(), name) {
                    let i = choose|i: int| 0 <= i < pairs.drop_last().len()
                        && (#[trigger] pairs.drop_last()[i]).0 == name;
                    assert(pairs[i].0 == name);
                }
            }
        }
    }
}

proof fn lemma_resolved(action: LoweredAction, bindings: Seq<(Variable, String)>)
    ensures
        resolved(statement_of(action, bindings), named(action.kind, bindings)),
{
    let statement = statement_of(action, bindings);
    let supplied = named(action.kind, bindings);
    assert forall|file: spec_fn(Seq<char>) -> Seq<char>, name: Seq<char>|
        #[trigger] resolves(statement.bindings, supplied, file, name) by {
        lemma_resolution(supplied, file, name);
    }
}

/// The last typed command supplies the command itself or the value
/// passed to the rule's wrapper, even when that value is empty.
pub open spec fn command_selected(
    s: Statement, kind: LoweredActionKind, bindings: Seq<(Variable, String)>,
) -> bool {
    let commands = bindings.filter(|b: (Variable, String)| b.0 is Command);
    commands.len() > 0 ==> {
        &&& s.bindings.len() > 0
        &&& forall|rules: Map<Seq<char>, Seq<Unit>>, file: spec_fn(Seq<char>) -> Seq<char>| {
            let source = #[trigger] lookup_command(s, rules, file);
            let value = commands.last().1@;
            let env = edge_env(s.bindings, file);
            if !rules.dom().contains(s.line.rule) {
                source is None
            } else {
                match kind {
                    LoweredActionKind::SyntaxCheckC | LoweredActionKind::SyntaxCheckCpp =>
                        source == Some(CommandSource::Rule(rules[s.line.rule])) && env("checkcmd"@) == value,
                    LoweredActionKind::ArchiveStaticLibrary =>
                        source == Some(CommandSource::Rule(rules[s.line.rule])) && env("archivecmd"@) == value,
                    _ => source == Some(CommandSource::Edge(value)),
                }
            }
        }
    }
}

proof fn lemma_command_value(
    kind: LoweredActionKind, bindings: Seq<(Variable, String)>, file: spec_fn(Seq<char>) -> Seq<char>,
)
    ensures ({
        let commands = bindings.filter(|b: (Variable, String)| b.0 is Command);
        let name = variable_text(kind, Variable::Command);
        let pairs = bound(named(kind, bindings));
        commands.len() > 0 ==> binds(pairs, name)
            && edge_env(pairs, file)(name) == commands.last().1@
    }),
    decreases bindings.len(),
{
    reveal(Seq::filter);
    if bindings.len() > 0 {
        let name = variable_text(kind, Variable::Command);
        let pairs = bound(named(kind, bindings));
        let before = bindings.drop_last();
        let last = bindings.last();
        assert(pairs.drop_last() =~= bound(named(kind, before)));
        assert(pairs.last() == (variable_text(kind, last.0), units(last.1@, false)));
        lemma_variable_is_name(kind, last.0);
        if last.0 is Command {
            lemma_eval_units(last.1@, false, file);
            assert(pairs[pairs.len() - 1].0 == name);
        } else {
            lemma_command_value(kind, before, file);
            if binds(pairs.drop_last(), name) {
                let i = choose|i: int| 0 <= i < pairs.drop_last().len()
                    && (#[trigger] pairs.drop_last()[i]).0 == name;
                assert(pairs[i].0 == name);
            }
        }
    }
}

pub(crate) proof fn lemma_command_selected(action: LoweredAction, bindings: Seq<(Variable, String)>)
    ensures command_selected(statement_of(action, bindings), action.kind, bindings),
{
    let s = statement_of(action, bindings);
    let kind = action.kind;
    let commands = bindings.filter(|b: (Variable, String)| b.0 is Command);
    if commands.len() > 0 {
        assert(bindings.len() > 0) by { reveal(Seq::filter); }
        if rule_wraps(kind) {
            lemma_wrapped_command_stands(kind, bindings);
        }
        assert forall|rules: Map<Seq<char>, Seq<Unit>>, file: spec_fn(Seq<char>) -> Seq<char>| {
            let source = #[trigger] lookup_command(s, rules, file);
            let value = commands.last().1@;
            let env = edge_env(s.bindings, file);
            if !rules.dom().contains(s.line.rule) {
                source is None
            } else if rule_wraps(kind) {
                source == Some(CommandSource::Rule(rules[s.line.rule]))
                    && env(variable_text(kind, Variable::Command)) == value
            } else {
                source == Some(CommandSource::Edge(value))
            }
        } by {
            lemma_command_value(kind, bindings, file);
        }
    }
}

/// The edge cannot change what a reference to `pipe` means.
proof fn lemma_pipe_stands(
    kind: LoweredActionKind, bindings: Seq<(Variable, String)>,
    file: spec_fn(Seq<char>) -> Seq<char>,
)
    ensures
        edge_env(bound(named(kind, bindings)), file)(pipe_name()) == file(pipe_name()),
    decreases bindings.len(),
{
    if bindings.len() > 0 {
        lemma_pipe_stands(kind, bindings.drop_last(), file);
        lemma_variable_is_name(kind, bindings.last().0);
        let pairs = bound(named(kind, bindings));
        assert(pairs.drop_last() =~= bound(named(kind, bindings.drop_last())));
        assert(pairs.last().0 == variable_text(kind, bindings.last().0));
    }
}

pub(crate) proof fn lemma_eval_paths(paths: Seq<Seq<char>>, env: spec_fn(Seq<char>) -> Seq<char>)
    requires
        forall|i: int| 0 <= i < paths.len() && has_pipe(#[trigger] paths[i])
            ==> env(pipe_name()) == seq!['|'],
    ensures
        eval_paths(pieces(paths), env) == paths,
{
    let result = eval_paths(pieces(paths), env);
    assert forall|i: int| 0 <= i < paths.len() implies #[trigger] result[i] == paths[i] by {
        lemma_eval_units(paths[i], true, env);
    }
    assert(result =~= paths);
}

/// The four lists after variable expansion, with their order and multiplicity.
/// The manifest header supplies `pipe = |`.
pub open spec fn paths_of(
    statement: Statement, edge: LoweredAction, file: spec_fn(Seq<char>) -> Seq<char>,
) -> bool {
    let env = edge_env(statement.bindings, file);
    &&& eval_paths(statement.line.outputs, env) == texts(edge.outputs@)
    &&& eval_paths(statement.line.explicit, env) == texts(edge.inputs@)
    &&& eval_paths(statement.line.implicit, env) == seq![TOOLCHAIN_STAMP@] + texts(edge.implicit_inputs@)
    &&& eval_paths(statement.line.order_only, env) == dyndep_texts(edge)
}

pub open spec fn expanded(statement: Statement, edge: LoweredAction) -> bool {
    forall|file: spec_fn(Seq<char>) -> Seq<char>| #[trigger] file(pipe_name()) == seq!['|']
        ==> paths_of(statement, edge, file)
}

proof fn lemma_paths_of(action: LoweredAction, bindings: Seq<(Variable, String)>)
    ensures
        expanded(statement_of(action, bindings), action),
{
    let statement = statement_of(action, bindings);
    let implicit = seq![TOOLCHAIN_STAMP@] + texts(action.implicit_inputs@);
    assert(statement.line.implicit =~= pieces(implicit));
    assert forall|file: spec_fn(Seq<char>) -> Seq<char>|
        #[trigger] file(pipe_name()) == seq!['|'] implies paths_of(statement, action, file) by {
        lemma_pipe_stands(action.kind, bindings, file);
        let env = edge_env(statement.bindings, file);
        lemma_eval_paths(texts(action.outputs@), env);
        lemma_eval_paths(texts(action.inputs@), env);
        lemma_eval_paths(implicit, env);
        lemma_eval_paths(dyndep_texts(action), env);
    }
}

/// The parser reads `text`, in front of any text, as `expected`, and
/// stops in front of the empty line that ends it.
pub open spec fn reads_as_statement(text: Seq<char>, expected: Statement) -> bool {
    forall|rest: Seq<char>| #[trigger]
        read_statement(text + rest) == Some((expected, (text.len() - 1) as nat))
}

proof fn lemma_skip_append(
    first: Seq<char>,
    second: Seq<char>,
    third: Seq<char>,
    rest: Seq<char>,
    n: int,
)
    requires
        0 <= n <= first.len(),
    ensures
        (first + second + third).skip(n) + rest == first.skip(n) + (second + (third + rest)),
{
    assert((first + second + third).skip(n) + rest =~= first.skip(n) + (second + (third + rest)));
}

proof fn lemma_skip_prefix(first: Seq<char>, behind: Seq<char>)
    ensures
        (first + behind).skip(first.len() as int) == behind,
{
    assert((first + behind).skip(first.len() as int) =~= behind);
}

proof fn lemma_names_bindable(kind: LoweredActionKind, bindings: Seq<(Variable, String)>)
    requires
        values_spellable(bindings),
    ensures
        bindable(named(kind, bindings)),
{
    let pairs = named(kind, bindings);
    assert forall|i: int| 0 <= i < pairs.len() implies is_name((#[trigger] pairs[i]).0)
        && !has_bad(pairs[i].1) by {
        lemma_variable_is_name(kind, bindings[i].0);
    }
}

#[verifier::spinoff_prover]
proof fn lemma_statement_reads_at(
    action: LoweredAction,
    bindings: Seq<(Variable, String)>,
    rest: Seq<char>,
)
    requires
        edge_spellable(action),
        values_spellable(bindings),
        action.outputs@.len() > 0,
    ensures
        statement_text(action, bindings).len() > 6,
        read_statement(statement_text(action, bindings).skip(6) + rest) == Some(
            (
                statement_of(action, bindings),
                (statement_text(action, bindings).skip(6).len() - 1) as nat,
            ),
        ),
{
    hide(read_build_line);
    hide(read_bindings);
    hide(build_text);
    hide(build_line_of);
    hide(bindings_text);
    hide(bound);
    hide(named);
    hide(edge_spellable);
    hide(values_spellable);
    let whole = build_text(action);
    let line = whole.skip(6);
    let pairs = named(action.kind, bindings);
    let end = seq!['\n'] + rest;
    let behind = bindings_text(pairs) + end;
    lemma_build_text_reads(action);
    lemma_names_bindable(action.kind, bindings);
    lemma_skip_append(whole, bindings_text(pairs), seq!['\n'], rest, 6);
    assert(read_build_line(line + behind) == Some((build_line_of(action), line.len())));
    lemma_skip_prefix(line, behind);
    lemma_read_bindings(pairs, end);
}

/// Theorem: the parser reads the statement the writer makes of an
/// edge as that edge's lists and bindings.
pub proof fn lemma_statement_reads(action: LoweredAction, bindings: Seq<(Variable, String)>)
    requires
        edge_spellable(action),
        values_spellable(bindings),
        action.outputs@.len() > 0,
    ensures
        statement_text(action, bindings).len() > 6,
        statement_text(action, bindings).take(6) =~= "build "@,
        reads_as_statement(statement_text(action, bindings).skip(6), statement_of(action, bindings)),
{
    let text = statement_text(action, bindings);
    lemma_build_text_reads(action);
    assert(text.take(6) =~= build_text(action).take(6));
    assert forall|rest: Seq<char>| #[trigger]
        read_statement(text.skip(6) + rest) == Some(
            (statement_of(action, bindings), (text.skip(6).len() - 1) as nat),
        ) by {
        lemma_statement_reads_at(action, bindings, rest);
    }
}

// The writer of bindings.

/// Writes one binding's line.
fn write_binding(out: &mut String, name: &str, value: &str) -> (r: Result<(), NinjaError>)
    ensures
        match r {
            Ok(()) => !has_bad(value@) && final(out)@ == old(out)@ + binding_text(name@, value@),
            Err(error) => error matches NinjaError::ValueHasNewline(bad) && bad@ == value@ && has_bad(value@),
        },
{
    out.push_str("  ");
    out.push_str(name);
    out.push_str(" = ");
    append_escaped(out, value, false)?;
    out.push('\n');
    proof {
        reveal_strlit("  ");
        reveal_strlit(" = ");
        assert(final(out)@ =~= old(out)@ + binding_text(name@, value@));
    }
    Ok(())
}

/// Writes an edge's `build` statement: its first line, its bindings
/// in order, and the empty line that ends it.
///
/// # Errors
/// When a path on the first line is empty, or one of those paths or a
/// value holds a character with no spelling.
pub fn write_statement(
    out: &mut String,
    action: &LoweredAction,
    bindings: &[(Variable, String)],
) -> (r: Result<(), NinjaError>)
    ensures
        match r {
            Ok(()) => {
                &&& edge_spellable(*action)
                &&& values_spellable(bindings@)
                &&& expanded(statement_of(*action, bindings@), *action)
                &&& resolved(statement_of(*action, bindings@), named(action.kind, bindings@))
                &&& command_selected(statement_of(*action, bindings@), action.kind, bindings@)
                &&& final(out)@ == old(out)@ + statement_text(*action, bindings@)
                &&& rule_wraps(action.kind) ==> !binds(
                    statement_of(*action, bindings@).bindings,
                    "command"@,
                )
                &&& action.outputs@.len() > 0 ==> statement_text(*action, bindings@).take(6)
                    =~= "build "@ && reads_as_statement(
                    statement_text(*action, bindings@).skip(6),
                    statement_of(*action, bindings@),
                )
            },
            Err(error) => statement_refused(*action, bindings@, error),
        },
{
    write_build_line(out, action)?;
    let ghost line = out@;
    let mut i = 0;
    while i < bindings.len()
        invariant
            i <= bindings.len(),
            edge_spellable(*action),
            values_spellable(bindings@.take(i as int)),
            out@ == line + bindings_text(named(action.kind, bindings@.take(i as int))),
        decreases bindings.len() - i,
    {
        let binding = &bindings[i];
        match write_binding(out, variable_name(action.kind, binding.0), binding.1.as_str()) {
            Ok(()) => {},
            Err(error) => {
                proof {
                    assert(has_bad(bindings@[i as int].1@));
                    assert(values_refused(bindings@, error));
                }
                return Err(error);
            },
        }
        proof {
            let done = bindings@.take(i + 1);
            assert(done.drop_last() =~= bindings@.take(i as int));
            assert(named(action.kind, done).drop_last() =~= named(
                action.kind,
                bindings@.take(i as int),
            ));
            assert(out@ =~= line + bindings_text(named(action.kind, done)));
        }
        i += 1;
    }
    out.push('\n');
    proof {
        assert(bindings@.take(bindings@.len() as int) =~= bindings@);
        assert(final(out)@ =~= old(out)@ + statement_text(*action, bindings@));
        lemma_paths_of(*action, bindings@);
        lemma_resolved(*action, bindings@);
        lemma_command_selected(*action, bindings@);
        if action.outputs@.len() > 0 {
            lemma_statement_reads(*action, bindings@);
        }
        if rule_wraps(action.kind) {
            lemma_wrapped_command_stands(action.kind, bindings@);
        }
    }
    Ok(())
}

// Every action's statement.

/// The compiles that report what they read only in a depfile. The scanner
/// cannot print includes. `clang-cl` prints those of a system header unit,
/// but not the header itself, which no input of the edge names. Where Ninja
/// could split a path, one that reads a Windows SDK header therefore reruns
/// on every build, and so do its importers: no edit is missed.
pub open spec fn needs_depfile(mode: CompileMode) -> bool {
    mode is Scan || mode matches CompileMode::HeaderUnit { system: true, .. }
}

pub(crate) fn keeps_depfile(mode: &CompileMode) -> (keeps: bool)
    ensures
        keeps == needs_depfile(*mode),
{
    matches!(mode, CompileMode::Scan { .. } | CompileMode::HeaderUnit { system: true, .. })
}

/// The action the writer lowers for `action`.  Through `cabin depfile`
/// (`translate`), a `clang-cl` compile that includes a Windows SDK
/// header would rerun on every build; `/showIncludes` keeps it
/// incremental, though blind to that header.
pub open spec fn shown(action: BuildAction, translate: bool) -> BuildAction {
    match action {
        BuildAction::Compile(compile) => if compile.clang_depfile && translate && !needs_depfile(compile.mode) {
            BuildAction::Compile(CompileAction { clang_depfile: false, ..compile })
        } else {
            action
        },
        _ => action,
    }
}

/// The `default` statement that names `paths`, and nothing when there
/// is none: Ninja then builds every output no edge reads.
pub open spec fn default_text(paths: Seq<Seq<char>>) -> Seq<char> {
    if paths.len() == 0 {
        seq![]
    } else {
        "default"@ + spaced(paths) + seq!['\n']
    }
}

/// Defaults see only file-level bindings.
pub open spec fn expanded_defaults(paths: Seq<Seq<char>>) -> bool {
    &&& default_text(paths).take(8) =~= "default "@
    &&& forall|rest: Seq<char>| #[trigger]
        read_default(default_text(paths).skip(8) + rest) == Some(
            (pieces(paths), default_text(paths).skip(8).len()),
        )
    &&& forall|file: spec_fn(Seq<char>) -> Seq<char>| #[trigger] file(pipe_name()) == seq!['|']
        ==> eval_paths(pieces(paths), file) == paths
}

/// Theorem: the parser reads the statement the writer makes of paths
/// that can be spelled as those targets, and no further.
pub proof fn lemma_default_reads(paths: Seq<Seq<char>>)
    requires
        paths.len() > 0,
        all_spellable(paths),
    ensures
        expanded_defaults(paths),
        default_text(paths).len() >= 8,
        default_text(paths).take(8) =~= "default "@,
        forall|rest: Seq<char>| #[trigger]
            read_default(default_text(paths).skip(8) + rest) == Some(
                (pieces(paths), default_text(paths).skip(8).len()),
            ),
{
    assert forall|file: spec_fn(Seq<char>) -> Seq<char>|
        #[trigger] file(pipe_name()) == seq!['|'] implies eval_paths(pieces(paths), file) == paths by {
        lemma_eval_paths(paths, file);
    }
    reveal_strlit("default");
    reveal_strlit("default ");
    lemma_spaced_front(paths);
    let text = default_text(paths);
    assert(text.take(8) =~= "default "@);
    assert forall|rest: Seq<char>| #[trigger]
        read_default(text.skip(8) + rest) == Some((pieces(paths), text.skip(8).len())) by {
        let end = seq!['\n'] + rest;
        let list = spaced(paths).skip(1);
        lemma_read_spaced(paths, seq![], end);
        assert(text.skip(8) + rest =~= list + seq![] + end);
        assert((list + seq![] + end).skip(list.len() as int) =~= end);
        lemma_token_newline(rest);
    }
}

/// Writes the `default` statement that names `paths`, and nothing when
/// there is none.
///
/// # Errors
/// When a path is empty, or holds a character with no spelling.
pub fn write_default(out: &mut String, paths: &[Utf8PathBuf]) -> (r: Result<(), NinjaError>)
    ensures
        match r {
            Ok(()) => {
                &&& all_spellable(texts(paths@))
                &&& final(out)@ == old(out)@ + default_text(texts(paths@))
                &&& paths.len() > 0 ==> expanded_defaults(texts(paths@))
            },
            Err(error) => paths_refused(texts(paths@), error),
        },
{
    if paths.is_empty() {
        return Ok(());
    }
    out.push_str("default");
    write_spaced(out, paths)?;
    out.push('\n');
    proof {
        lemma_default_reads(texts(paths@));
    }
    Ok(())
}

/// The statements of `edges`, each with its bindings, one after another.
pub open spec fn statements_text(
    edges: Seq<LoweredAction>,
    bindings: Seq<Seq<(Variable, String)>>,
) -> Seq<char>
    decreases edges.len(),
{
    if edges.len() == 0 || bindings.len() == 0 {
        seq![]
    } else {
        statements_text(edges.drop_last(), bindings.drop_last()) + statement_text(
            edges.last(),
            bindings.last(),
        )
    }
}

pub open spec fn statements_of(
    edges: Seq<LoweredAction>, bindings: Seq<Seq<(Variable, String)>>,
) -> Seq<Statement> {
    Seq::new(edges.len(), |i: int| statement_of(edges[i], bindings[i]))
}

pub open spec fn reads_as_statements(
    text: Seq<char>, edges: Seq<LoweredAction>, bindings: Seq<Seq<(Variable, String)>>,
) -> bool {
    forall|rest: Seq<char>| #[trigger] read_statements(text + rest, edges.len())
        == Some((statements_of(edges, bindings), rest))
}

#[verifier::spinoff_prover]
proof fn lemma_statements_read(
    edges: Seq<LoweredAction>, bindings: Seq<Seq<(Variable, String)>>,
)
    requires
        edges.len() == bindings.len(),
        forall|i: int| 0 <= i < edges.len() ==> #[trigger] spelled(edges[i], bindings[i]),
    ensures
        reads_as_statements(statements_text(edges, bindings), edges, bindings),
    decreases edges.len(),
{
    hide(read_statement);
    hide(statement_of);
    if edges.len() == 0 {
        assert(statements_of(edges, bindings) =~= seq![]);
        return;
    }
    let prev = edges.drop_last();
    let values = bindings.drop_last();
    assert forall|i: int| 0 <= i < prev.len() implies #[trigger] spelled(prev[i], values[i]) by {
        assert(spelled(edges[i], bindings[i]));
    }
    lemma_statements_read(prev, values);
    let prefix = statements_text(prev, values);
    let line = statement_text(edges.last(), bindings.last());
    let last = statement_of(edges.last(), bindings.last());
    let text = statements_text(edges, bindings);
    assert(spelled(edges.last(), bindings.last()));
    reveal_strlit("build");
    assert(line.len() > 6 && line.last() == '\n');
    assert(statements_of(edges, bindings) =~= statements_of(prev, values).push(last));
    assert forall|rest: Seq<char>| #[trigger] read_statements(text + rest, edges.len())
        == Some((statements_of(edges, bindings), rest)) by {
        let tail = line + rest;
        assert(text + rest =~= prefix + tail);
        assert(read_statements(prefix + tail, prev.len()) == Some((statements_of(prev, values), tail)));
        assert(tail.take(6) =~= line.take(6));
        assert(tail.skip(6) =~= line.skip(6) + rest);
        assert(read_statement(line.skip(6) + rest) == Some((last, (line.len() - 7) as nat)));
        assert(tail.skip(line.len() as int) =~= rest);
    }
}

/// Whether `edge`, with `bindings`, is what the writer writes for
/// `action`: for an answer of `translate`, the edge that the form of
/// the action [`shown`] gives lowers to, with the bindings `bind`
/// answers for that form and edge, in a statement Ninja reads as that
/// edge with those bindings.
#[verifier::prophetic]
pub open spec fn edge_written<T, B>(
    dialect: Dialect,
    translate: T,
    bind: B,
    action: BuildAction,
    edge: LoweredAction,
    bindings: Seq<(Variable, String)>,
) -> bool where
    T: Fn(&BuildAction) -> bool,
    B: Fn(&BuildAction, &LoweredAction, bool) -> Result<Vec<(Variable, String)>, NinjaError>,
 {
    &&& exists|translated: bool, values: Vec<(Variable, String)>|
        {
            &&& #[trigger] translate.ensures((&action,), translated)
            &&& lowerable(dialect, shown(action, translated))
            &&& lowers(dialect, shown(action, translated), edge)
            &&& #[trigger] bind.ensures((&shown(action, translated), &edge, translated), Ok(values))
            &&& values@ == bindings
        }
    &&& spelled(edge, bindings)
}

pub open spec fn spelled(edge: LoweredAction, bindings: Seq<(Variable, String)>) -> bool {
    &&& edge_spellable(edge)
    &&& expanded(statement_of(edge, bindings), edge)
    &&& values_spellable(bindings)
    &&& statement_text(edge, bindings).take(6) =~= "build "@
    &&& reads_as_statement(statement_text(edge, bindings).skip(6), statement_of(edge, bindings))
    &&& rule_wraps(edge.kind) ==> !binds(statement_of(edge, bindings).bindings, "command"@)
}

/// One action can stop emission only at lowering, binding or spelling.
/// A lowering error names a reason that applies to the compile. More
/// than one may apply. A binding error must satisfy the callback's
/// contract. A spelling error is the one [`statement_refused`] states.
#[verifier::prophetic]
pub open spec fn edge_refused<T, B>(
    dialect: Dialect,
    translate: T,
    bind: B,
    action: BuildAction,
    error: NinjaError,
) -> bool where
    T: Fn(&BuildAction) -> bool,
    B: Fn(&BuildAction, &LoweredAction, bool) -> Result<Vec<(Variable, String)>, NinjaError>,
 {
    exists|translated: bool| {
        let form = shown(action, translated);
        &&& #[trigger] translate.ensures((&action,), translated)
        &&& if lowerable(dialect, form) {
            exists|edge: LoweredAction| {
                &&& #[trigger] lowers_with_description(dialect, form, edge)
                &&& bind.ensures((&form, &edge, translated), Err(error))
                    || exists|values: Vec<(Variable, String)>|
                        #[trigger] bind.ensures((&form, &edge, translated), Ok(values))
                            && statement_refused(edge, values@, error)
            }
        } else {
            (form, error) matches (BuildAction::Compile(compile), NinjaError::Unlowerable(reason))
                && refuses(reason, dialect, compile)
        }
    }
}

/// Whether `edges`, with `bindings`, are what the writer writes for
/// `actions`: one edge for each action, in order.
#[verifier::prophetic]
pub open spec fn written<T, B>(
    dialect: Dialect,
    translate: T,
    bind: B,
    actions: Seq<BuildAction>,
    edges: Seq<LoweredAction>,
    bindings: Seq<Seq<(Variable, String)>>,
) -> bool where
    T: Fn(&BuildAction) -> bool,
    B: Fn(&BuildAction, &LoweredAction, bool) -> Result<Vec<(Variable, String)>, NinjaError>,
 {
    &&& edges.len() == actions.len()
    &&& bindings.len() == actions.len()
    &&& forall|i: int|
        0 <= i < actions.len() ==> #[trigger] edge_written(
            dialect,
            translate,
            bind,
            actions[i],
            edges[i],
            bindings[i],
        )
}

/// Even a binding that inspects the progress text sees the planner's
/// description. Keep this separate from `written` so placement proofs
/// still need only the build effects of lowering.
pub open spec fn described(
    dialect: Dialect, actions: Seq<BuildAction>, edges: Seq<LoweredAction>,
) -> bool {
    &&& edges.len() == actions.len()
    &&& forall|i: int, translated: bool| 0 <= i < actions.len()
        && #[trigger] lowers(dialect, shown(actions[i], translated), edges[i])
        ==> lowers_with_description(dialect, shown(actions[i], translated), edges[i])
}

proof fn lemma_described_push(
    dialect: Dialect, actions: Seq<BuildAction>, edges: Seq<LoweredAction>,
    action: BuildAction, edge: LoweredAction, translated: bool,
)
    requires
        described(dialect, actions, edges),
        lowers_with_description(dialect, shown(action, translated), edge),
    ensures
        described(dialect, actions.push(action), edges.push(edge)),
{
    let next = actions.push(action);
    let more = edges.push(edge);
    assert forall|i: int, t: bool| 0 <= i < next.len()
        && #[trigger] lowers(dialect, shown(next[i], t), more[i])
        implies lowers_with_description(dialect, shown(next[i], t), more[i]) by {
        if i < actions.len() {
            assert(lowers(dialect, shown(actions[i], t), edges[i]));
        }
    }
}

/// Every edge has an output.
proof fn lemma_lowered_has_output(dialect: Dialect, action: BuildAction, edge: LoweredAction)
    requires
        lowers(dialect, action, edge),
    ensures
        edge.outputs@.len() > 0,
{
    assert(edge.outputs@ == edge_outputs(action));
}

/// Writes the `build` statement of each of `actions`, in order.
/// `scope` gives what lasts as long as one action's lowering does,
/// `translate` says whether Ninja could misread an action's depfile,
/// and `bind` gives an edge its bindings.  What the bindings are is
/// `bind`'s to say: the proof is that Ninja reads the values it is
/// given, not that a command is the edge's.  `bind` is called only
/// with an edge the action lowers to.
///
/// # Errors
/// When an action has no command line in `dialect`, when `bind` fails,
/// and when a statement cannot be written. All preceding actions have
/// statements. The failing statement may have been started.
pub fn write_statements<G, S, T, B>(
    out: &mut String,
    dialect: Dialect,
    actions: &[BuildAction],
    scope: S,
    translate: T,
    bind: B,
) -> (r: Result<(), NinjaError>) where
    S: Fn() -> G,
    T: Fn(&BuildAction) -> bool,
    B: Fn(&BuildAction, &LoweredAction, bool) -> Result<Vec<(Variable, String)>, NinjaError>,

    requires
        scope.requires(()),
        forall|action: &BuildAction| translate.requires((action,)),
        forall|action: &BuildAction, edge: &LoweredAction, translated: bool|
            lowers(dialect, *action, *edge) ==> bind.requires((action, edge, translated)),
    ensures
        r is Ok ==> exists|edges: Seq<LoweredAction>, bindings: Seq<Seq<(Variable, String)>>|
            #![trigger written(dialect, translate, bind, actions@, edges, bindings)]
            written(dialect, translate, bind, actions@, edges, bindings)
                && (forall|i: int| 0 <= i < edges.len() ==> #[trigger] resolved(
                    statement_of(edges[i], bindings[i]), named(edges[i].kind, bindings[i]),
                ))
                && (forall|i: int| 0 <= i < edges.len() ==> #[trigger] command_selected(
                    statement_of(edges[i], bindings[i]), edges[i].kind, bindings[i],
                ))
                && placements_written(actions@, edges)
                && plans_written(actions@, edges)
                && writes_apart(actions@, edges)
                && described(dialect, actions@, edges)
                && reads_as_statements(final(out)@.skip(old(out)@.len() as int), edges, bindings)
                && final(out)@ == old(out)@ + statements_text(edges, bindings),
        r matches Err(error) ==> exists|
            i: int, edges: Seq<LoweredAction>, bindings: Seq<Seq<(Variable, String)>>,
        |
            #![trigger written(dialect, translate, bind, actions@.take(i), edges, bindings)]
            {
                &&& 0 <= i < actions.len()
                &&& written(dialect, translate, bind, actions@.take(i), edges, bindings)
                &&& described(dialect, actions@.take(i), edges)
                &&& edge_refused(dialect, translate, bind, actions@[i], error)
            },
{
    let ghost mut edges: Seq<LoweredAction> = seq![];
    let ghost mut bindings: Seq<Seq<(Variable, String)>> = seq![];
    let mut i = 0;
    while i < actions.len()
        invariant
            i <= actions.len(),
            scope.requires(()),
            forall|action: &BuildAction| translate.requires((action,)),
            forall|action: &BuildAction, edge: &LoweredAction, translated: bool|
                lowers(dialect, *action, *edge) ==> bind.requires((action, edge, translated)),
            written(dialect, translate, bind, actions@.take(i as int), edges, bindings),
            described(dialect, actions@.take(i as int), edges),
            out@ == old(out)@ + statements_text(edges, bindings),
        decreases actions.len() - i,
    {
        let translated = translate(&actions[i]);
        let show_includes_form;
        let action = match &actions[i] {
            BuildAction::Compile(compile) if compile.clang_depfile && translated
                && !keeps_depfile(&compile.mode) => {
                show_includes_form = BuildAction::Compile(show_includes(compile));
                &show_includes_form
            },
            action => action,
        };
        assert(*action == shown(actions@[i as int], translated));
        let lowered = {
            let _scope = scope();
            lower(dialect, action)
        };
        let edge = match lowered {
            Ok(edge) => edge,
            Err(reason) => {
                return Err(NinjaError::Unlowerable(reason));
            },
        };
        let bound = bind(action, &edge, translated);
        let values = match bound {
            Ok(values) => values,
            Err(error) => {
                return Err(error);
            },
        };
        write_statement(out, &edge, &values)?;
        proof {
            lemma_lowered_has_output(dialect, *action, edge);
            let done = actions@.take(i as int);
            let next = actions@.take(i as int + 1);
            let more_edges = edges.push(edge);
            let more_bindings = bindings.push(values@);
            assert(more_edges.drop_last() =~= edges);
            assert(more_bindings.drop_last() =~= bindings);
            assert(out@ =~= old(out)@ + statements_text(more_edges, more_bindings));
            assert forall|j: int| 0 <= j < next.len() implies #[trigger] edge_written(
                dialect,
                translate,
                bind,
                next[j],
                more_edges[j],
                more_bindings[j],
            ) by {
                if j < i {
                    assert(edge_written(dialect, translate, bind, done[j], edges[j], bindings[j]));
                } else {
                    assert(translate.ensures((&next[j],), translated));
                    assert(bind.ensures((&shown(next[j], translated), &edge, translated), Ok(values)));
                }
            }
            assert(written(dialect, translate, bind, next, more_edges, more_bindings));
            assert(next =~= done.push(actions@[i as int]));
            lemma_described_push(dialect, done, edges, actions@[i as int], edge, translated);
            edges = more_edges;
            bindings = more_bindings;
        }
        i += 1;
    }
    proof {
        assert(actions@.take(i as int) =~= actions@);
        assert forall|j: int| 0 <= j < edges.len() implies #[trigger] resolved(
            statement_of(edges[j], bindings[j]), named(edges[j].kind, bindings[j]),
        ) by {
            lemma_resolved(edges[j], bindings[j]);
        }
        assert forall|j: int| 0 <= j < edges.len() implies #[trigger] command_selected(
            statement_of(edges[j], bindings[j]), edges[j].kind, bindings[j],
        ) by {
            lemma_command_selected(edges[j], bindings[j]);
        }
        assert forall|j: int| 0 <= j < edges.len() implies #[trigger] spelled(edges[j], bindings[j]) by {
            assert(edge_written(dialect, translate, bind, actions@[j], edges[j], bindings[j]));
        }
        lemma_statements_read(edges, bindings);
        assert(out@.skip(old(out)@.len() as int) =~= statements_text(edges, bindings));
        lemma_placements_written(dialect, translate, bind, actions@, edges, bindings);
        lemma_plans_written(actions@, edges);
        lemma_writes_apart(dialect, translate, bind, actions@, edges, bindings);
    }
    Ok(())
}

/// Whether, of the statements of `edges`, the `made`th, one of those
/// from `start` up to `end`, is a compile or an assembly with `source`
/// as its only explicit input, and the last of those, an archive or a
/// link, takes its first output in as its `input`th input.
pub open spec fn source_written(
    source: Utf8PathBuf,
    edges: Seq<LoweredAction>,
    start: int,
    end: int,
    made: int,
    input: int,
) -> bool {
    let object = build_line_of(edges[made]);
    let target = build_line_of(edges[end - 1]);
    &&& 0 <= start <= made < end <= edges.len()
    &&& edges[made].kind is CompileC || edges[made].kind is CompileCpp
        || edges[made].kind is Assemble
    &&& object.explicit =~= seq![units(path_text(source), true)]
    &&& object.outputs.len() > 0
    &&& edges[end - 1].kind is ArchiveStaticLibrary || edges[end - 1].kind is LinkExecutable
    &&& 0 <= input < target.explicit.len()
    &&& target.explicit[input] == object.outputs[0]
}

/// Each placement keeps both positions in the emitted statements, even
/// when the same source or object occurs more than once.
pub open spec fn placements_written(actions: Seq<BuildAction>, edges: Seq<LoweredAction>) -> bool {
    forall|source: Utf8PathBuf, start: int, end: int, action: int, input: int|
        0 <= start < end <= actions.len()
            && #[trigger] placed_at(source, actions.subrange(start, end), action, input)
            ==> source_written(source, edges, start, end, start + action, input)
}

pub open spec fn path_written(
    path: Seq<char>, edges: Seq<LoweredAction>, start: int, end: int,
) -> bool {
    exists|source: Utf8PathBuf, made: int, input: int|
        path_text(source) == path && #[trigger] source_written(source, edges, start, end, made, input)
}

/// Within a target's checked action slice, each required path has an
/// object statement and an archive or link that reads its output.
spec fn target_paths_written(actions: Seq<BuildAction>, edges: Seq<LoweredAction>) -> bool {
    forall|paths: Seq<Seq<char>>, start: int, end: int, i: int|
        #![trigger planned_paths(paths, actions.subrange(start, end)), paths[i]]
        0 <= start <= end <= actions.len() && 0 <= i < paths.len()
            && planned_paths(paths, actions.subrange(start, end))
            ==> path_written(paths[i], edges, start, end)
}

proof fn lemma_target_paths_written(actions: Seq<BuildAction>, edges: Seq<LoweredAction>)
    requires
        placements_written(actions, edges),
    ensures
        target_paths_written(actions, edges),
{
    assert forall|paths: Seq<Seq<char>>, start: int, end: int, i: int|
        #![trigger planned_paths(paths, actions.subrange(start, end)), paths[i]]
        0 <= start <= end <= actions.len() && 0 <= i < paths.len()
            && planned_paths(paths, actions.subrange(start, end))
        implies path_written(paths[i], edges, start, end) by {
        let target = actions.subrange(start, end);
        let source = choose|source: Utf8PathBuf|
            path_text(source) == paths[i] && #[trigger] planned(source, target);
        let (action, input) = choose|action: int, input: int| #[trigger]
            placed_at(source, target, action, input);
        assert(source_written(source, edges, start, end, start + action, input));
    }
}

/// Of a plan's `actions`, those from `from` up to `end` were made for the
/// target `named`. Among their statements, each source it needs has one that
/// makes its object, and the target's archive or link takes that object.
/// That each statement is that of its action is for [`written`] to say.
pub open spec fn target_written(
    request: &PlanRequest, named: Named, clean: bool, actions: Seq<BuildAction>,
    edges: Seq<LoweredAction>, from: int, end: int,
) -> bool {
    &&& from <= end
    &&& from == end && needs_nothing(request, named) || exists|reported: Option<&BuildScriptOutput>, dirs: (&Utf8Path, &Utf8Path)| {
        &&& #[trigger] made_for(request, named, actions, from, end, reported, dirs)
        &&& forall|i: int| 0 <= i < needed(request, named, clean, reported, dirs).len()
            ==> path_written(#[trigger] needed(request, named, clean, reported, dirs)[i], edges, from, end)
    }
}

/// The statements of a plan of `order`, target by target.
pub open spec fn plan_written(
    request: &PlanRequest, order: Seq<Named>, clean: bool, actions: Seq<BuildAction>,
    edges: Seq<LoweredAction>,
) -> bool {
    exists|ends: Seq<int>| #[trigger] written_up_to(ends, request, order, clean, actions, edges)
}

/// The statements of each target in `order` end where `ends` says and
/// those of the next begin.
pub open spec fn written_up_to(
    ends: Seq<int>, request: &PlanRequest, order: Seq<Named>, clean: bool, actions: Seq<BuildAction>,
    edges: Seq<LoweredAction>,
) -> bool {
    &&& ends.len() == order.len() + 1 && ends[0] == 0 && ends.last() == edges.len()
    &&& forall|k: int| 0 <= k < order.len() ==> #[trigger] target_written(
        request, order[k], clean, actions, edges, ends[k], ends[k + 1],
    )
}

/// Wherever `actions` hold the plan of a request, their statements are those
/// of its targets. A graph can hold more than one plan, and an export's
/// archive can follow a plan. `cabin_build` keeps the definitions of
/// [`fulfills`], [`made_for`] and [`needs_nothing`] to itself.
pub open spec fn plans_written(actions: Seq<BuildAction>, edges: Seq<LoweredAction>) -> bool {
    forall|request: &PlanRequest, order: Seq<Named>, clean: bool, first: int, last: int|
        0 <= first <= last <= actions.len()
            && #[trigger] fulfills(request, order, clean, actions.subrange(first, last))
            ==> plan_written(request, order, clean, actions.subrange(first, last), edges.subrange(first, last))
}

proof fn lemma_plans_written(actions: Seq<BuildAction>, edges: Seq<LoweredAction>)
    requires
        edges.len() == actions.len(),
        placements_written(actions, edges),
    ensures
        plans_written(actions, edges),
{
    assert forall|
        request: &PlanRequest, order: Seq<Named>, clean: bool, first: int, last: int,
    |
        0 <= first <= last <= actions.len()
            && #[trigger] fulfills(request, order, clean, actions.subrange(first, last))
        implies plan_written(request, order, clean, actions.subrange(first, last), edges.subrange(first, last)) by {
        let (plan, lines) = (actions.subrange(first, last), edges.subrange(first, last));
        lemma_part_placed(actions, edges, first, last);
        lemma_target_paths_written(plan, lines);
        let ends = lemma_builds(request, order, clean, plan);
        assert forall|k: int| 0 <= k < order.len() implies #[trigger] target_written(
               request, order[k], clean, plan, lines, ends[k], ends[k + 1]) by {
            assert(builds(request, order[k], clean, plan, ends[k], ends[k + 1]));
        }
        assert(written_up_to(ends, request, order, clean, plan, lines));
    }
}

proof fn lemma_part_placed(actions: Seq<BuildAction>, edges: Seq<LoweredAction>, first: int, last: int)
    requires
        0 <= first <= last <= actions.len() == edges.len(),
        placements_written(actions, edges),
    ensures
        placements_written(actions.subrange(first, last), edges.subrange(first, last)),
{
    let (part, lines) = (actions.subrange(first, last), edges.subrange(first, last));
    assert forall|source: Utf8PathBuf, start: int, end: int, action: int, input: int|
        0 <= start < end <= part.len() && #[trigger] placed_at(source, part.subrange(start, end), action, input)
        implies source_written(source, lines, start, end, start + action, input) by {
        assert(part.subrange(start, end) =~= actions.subrange(first + start, first + end));
        assert(source_written(source, edges, first + start, first + end, first + start + action, input));
        assert(lines[start + action] == edges[first + start + action]);
        assert(lines[end - 1] == edges[first + end - 1]);
    }
}

/// If the planned products passed the conflict check, no two edge
/// outputs or depfiles coincide or lie beneath one another under the
/// same path comparison. This includes files of the same edge.
pub open spec fn writes_apart(actions: Seq<BuildAction>, edges: Seq<LoweredAction>) -> bool {
    forall|fold_case: bool, m: int, i: int, n: int, j: int|
        (forall|a: int, b: int| !conflict(all_products(actions), fold_case, a, b))
            && 0 <= m < edges.len() && 0 <= i < edge_files(edges[m]).len()
            && 0 <= n < edges.len() && 0 <= j < edge_files(edges[n]).len()
            && (m != n || i != j)
            ==> !#[trigger] covers(
                key(edge_files(edges[m])[i], fold_case),
                key(edge_files(edges[n])[j], fold_case),
            )
}

proof fn lemma_writes_apart<T, B>(
    dialect: Dialect,
    translate: T,
    bind: B,
    actions: Seq<BuildAction>,
    edges: Seq<LoweredAction>,
    bindings: Seq<Seq<(Variable, String)>>,
) where
    T: Fn(&BuildAction) -> bool,
    B: Fn(&BuildAction, &LoweredAction, bool) -> Result<Vec<(Variable, String)>, NinjaError>,

    requires
        written(dialect, translate, bind, actions, edges, bindings),
    ensures
        writes_apart(actions, edges),
{
    let forms = Seq::new(actions.len(), |i: int| {
        let t = choose|t: bool| lowers(dialect, #[trigger] shown(actions[i], t), edges[i]);
        shown(actions[i], t)
    });
    assert forall|i: int| 0 <= i < actions.len()
        implies lowers(dialect, forms[i], #[trigger] edges[i]) by {
        assert(edge_written(dialect, translate, bind, actions[i], edges[i], bindings[i]));
        assert(exists|t: bool| lowers(dialect, #[trigger] shown(actions[i], t), edges[i]));
    }
    assert forall|i: int| 0 <= i < actions.len()
        implies products(#[trigger] forms[i]) == products(actions[i]) by {
        if let (BuildAction::Compile(c), BuildAction::Compile(form)) = (actions[i], forms[i]) {
            lemma_products_whatever_clang_depfile(c, form);
        }
    }
    assert forall|fold_case: bool, m: int, i: int, n: int, j: int|
        (forall|a: int, b: int| !conflict(all_products(actions), fold_case, a, b))
            && 0 <= m < edges.len() && 0 <= i < edge_files(edges[m]).len()
            && 0 <= n < edges.len() && 0 <= j < edge_files(edges[n]).len()
            && (m != n || i != j)
            implies !#[trigger] covers(
                key(edge_files(edges[m])[i], fold_case),
                key(edge_files(edges[n])[j], fold_case),
            ) by {
        lemma_edges_write_apart(dialect, actions, forms, edges, fold_case, m, i, n, j);
    }
}

proof fn lemma_placements_written<T, B>(
    dialect: Dialect,
    translate: T,
    bind: B,
    actions: Seq<BuildAction>,
    edges: Seq<LoweredAction>,
    bindings: Seq<Seq<(Variable, String)>>,
) where
    T: Fn(&BuildAction) -> bool,
    B: Fn(&BuildAction, &LoweredAction, bool) -> Result<Vec<(Variable, String)>, NinjaError>,

    requires
        written(dialect, translate, bind, actions, edges, bindings),
    ensures
        placements_written(actions, edges),
{
    assert forall|source: Utf8PathBuf, start: int, end: int, action: int, input: int|
        0 <= start < end <= actions.len()
            && #[trigger] placed_at(source, actions.subrange(start, end), action, input)
            implies source_written(source, edges, start, end, start + action, input) by {
        let planner = actions.subrange(start, end);
        let made = start + action;
        assert(planner[action] == actions[made]);
        assert(planner.last() == actions[end - 1]);
        assert(edge_written(dialect, translate, bind, actions[made], edges[made], bindings[made]));
        assert(edge_written(
            dialect,
            translate,
            bind,
            actions[end - 1],
            edges[end - 1],
            bindings[end - 1],
        ));
    }
}

/// What Ninja reads of a source the planner placed.  When the actions
/// a graph is written from have, from `start` up to `end`, those the
/// planner had when it placed `source` in a target ([`planned`]), one
/// of their statements compiles or assembles the source and the last
/// archives or links what that statement makes.  The lemma names the
/// two lines; that Ninja reads each statement as its line is what
/// [`written`], assumed here, says of every statement.
pub proof fn lemma_planned_source_is_written<T, B>(
    dialect: Dialect,
    translate: T,
    bind: B,
    actions: Seq<BuildAction>,
    edges: Seq<LoweredAction>,
    bindings: Seq<Seq<(Variable, String)>>,
    source: Utf8PathBuf,
    start: int,
    end: int,
) where
    T: Fn(&BuildAction) -> bool,
    B: Fn(&BuildAction, &LoweredAction, bool) -> Result<Vec<(Variable, String)>, NinjaError>,

    requires
        written(dialect, translate, bind, actions, edges, bindings),
        0 <= start < end <= actions.len(),
        planned(source, actions.subrange(start, end)),
    ensures
        exists|made: int, input: int| #[trigger]
            source_written(source, edges, start, end, made, input),
{
    let planner = actions.subrange(start, end);
    let (action, input) = choose|action: int, input: int| #[trigger]
        placed_at(source, planner, action, input);
    lemma_placements_written(dialect, translate, bind, actions, edges, bindings);
    assert(source_written(source, edges, start, end, start + action, input));
}

} // verus!

#[cfg(test)]
mod tests {
    use assert_cmd::Command;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;

    use super::*;

    /// `manifest_model` is a model of Ninja's parser; this runs a
    /// statement the writer made through the real `ninja`, which lists
    /// each input in the list it read it in and prints the command it
    /// read.
    #[test]
    fn real_ninja_reads_each_path_in_its_list_and_the_bound_command() {
        let paths = |names: &[&str]| names.iter().map(Utf8PathBuf::from).collect::<Vec<_>>();
        let action = LoweredAction {
            kind: LoweredActionKind::LinkExecutable,
            inputs: paths(&["a", "b c", "d$e", "f:g", "h|i", "#j"]),
            implicit_inputs: paths(&["k l", "m||m"]),
            outputs: paths(&["o 1", "|o2"]),
            stdout: None,
            dyndep: Some("n |p".into()),
            depfile: None,
            command: Vec::new(),
            description: String::new(),
        };
        let (mut manifest, _) = write_header(&[]);
        manifest.push_str("rule link_executable\n  command = $command\n");
        let bindings = [
            (Variable::Command, "overridden".to_owned()),
            (Variable::Command, " run $it | x".to_owned()),
            (Variable::Description, "LINK o".to_owned()),
        ];
        write_statement(&mut manifest, &action, &bindings).unwrap();

        manifest.push_str(
            r"command = file
checkcmd = inherited
rule c_check
  command = stamp [$checkcmd]
",
        );
        let mut check = LoweredAction {
            kind: LoweredActionKind::SyntaxCheckC,
            outputs: paths(&["empty"]),
            dyndep: None,
            ..action
        };
        let overriding = [
            (Variable::Command, "overridden".to_owned()),
            (Variable::Command, String::new()),
        ];
        write_statement(&mut manifest, &check, &overriding).unwrap();
        check.outputs = paths(&["inherited"]);
        let description = [(Variable::Description, "CHECK".to_owned())];
        write_statement(&mut manifest, &check, &description).unwrap();
        // Without any local binding, the file scope itself is the edge scope.
        check.outputs = paths(&["unbound"]);
        write_statement(&mut manifest, &check, &[]).unwrap();

        let dir = TempDir::new().unwrap();
        dir.child("build.ninja").write_str(&manifest).unwrap();
        let ninja = |tool: &[&str]| {
            let ran = Command::new("ninja")
                .current_dir(dir.path())
                .arg("-t")
                .args(tool)
                .assert()
                .success();
            let printed = String::from_utf8(ran.get_output().stdout.clone()).unwrap();
            printed.lines().map(str::to_owned).collect::<Vec<_>>()
        };
        assert_eq!(
            ninja(&["query", "o 1"]),
            [
                "o 1:",
                "  input: link_executable",
                "    a",
                "    b c",
                "    d$e",
                "    f:g",
                "    h|i",
                "    #j",
                "    | cabin-toolchain.json",
                "    | k l",
                "    | m||m",
                "    || n |p",
                "  outputs:",
            ]
        );
        assert_eq!(ninja(&["commands", "o 1"]), [" run $it | x"]);
        assert_eq!(ninja(&["commands", "empty"]), ["stamp []"]);
        assert_eq!(ninja(&["commands", "inherited"]), ["stamp [inherited]"]);
        assert_eq!(ninja(&["commands", "unbound"]), ["file"]);
        assert_eq!(
            ninja(&["targets", "all"]),
            [
                "o 1: link_executable",
                "|o2: link_executable",
                "empty: c_check",
                "inherited: c_check",
                "unbound: c_check",
            ]
        );
    }

    /// `read_default` is a model of Ninja's parser too.  The real
    /// `ninja` lists the commands of the targets it would build: those
    /// the statement names, and every output no edge reads when there
    /// is no statement.
    #[test]
    fn real_ninja_builds_the_named_defaults_and_every_output_without_any() {
        const OUTPUTS: [&str; 6] = ["o 1", "d$e", "f:g", "h|i", "#j", "plain"];
        let built = |defaults: &[&str]| {
            let (mut manifest, _) = write_header(&[]);
            manifest.push_str("rule link_executable\n  command = $command\n");
            for output in OUTPUTS {
                let action = LoweredAction {
                    kind: LoweredActionKind::LinkExecutable,
                    inputs: Vec::new(),
                    implicit_inputs: Vec::new(),
                    outputs: vec![output.into()],
                    stdout: None,
                    dyndep: None,
                    depfile: None,
                    command: Vec::new(),
                    description: String::new(),
                };
                let bindings = [(Variable::Command, output.to_owned())];
                write_statement(&mut manifest, &action, &bindings).unwrap();
            }
            let defaults: Vec<Utf8PathBuf> = defaults.iter().map(Utf8PathBuf::from).collect();
            write_default(&mut manifest, &defaults).unwrap();

            let dir = TempDir::new().unwrap();
            dir.child("build.ninja").write_str(&manifest).unwrap();
            let ran = Command::new("ninja")
                .current_dir(dir.path())
                .args(["-t", "commands"])
                .assert()
                .success();
            let printed = String::from_utf8(ran.get_output().stdout.clone()).unwrap();
            printed.lines().map(str::to_owned).collect::<Vec<_>>()
        };
        assert_eq!(
            built(&["h|i", "o 1", "d$e", "#j", "f:g"]),
            ["h|i", "o 1", "d$e", "#j", "f:g"]
        );
        assert_eq!(built(&[]), OUTPUTS);
    }
}
