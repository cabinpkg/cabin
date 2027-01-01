//! Any list of rules reads back as written: each rule is a name and
//! lines that Ninja reads as one variable and its value. [`accepted`]
//! and [`distinct`] add what makes Ninja refuse a rule it has read.

use super::*;
use crate::escape::{
    after, bad, esc, has_bad, lemma_eval_add, lemma_eval_one, lemma_eval_units, lemma_reads_back,
    units,
};
use crate::lexer_model::*;
use crate::manifest_model::{
    CommandSource, Token, edge_env, lookup_command, read_bindings, read_ident, token,
};
use crate::statement::{
    command_selected, header, is_name, lemma_eat_space, lemma_read_assignment, lemma_read_ident,
    lemma_read_no_bindings, lemma_run_name, lemma_token_indent, lemma_token_newline, rule_text,
};
use cabin_driver::LoweredActionKind;

verus! {

type Rule = (Seq<char>, Seq<(Seq<char>, Seq<Unit>)>);

/// A rule's line: the variable, the text after ` = `, and its value.
pub(super) ghost struct Line {
    pub key: Seq<char>,
    pub text: Seq<char>,
    pub value: Seq<Unit>,
}

pub(super) ghost struct Written {
    pub name: Seq<char>,
    pub lines: Seq<Line>,
}

/// Ninja reads `text`, up to the end of its line, as `value`.
pub(super) open spec fn reads(text: Seq<char>, value: Seq<Unit>) -> bool {
    forall|rest: Seq<char>| {
        &&& #[trigger] eat_whitespace(seq![' '] + (text + (seq!['\n'] + rest))) == 1
        &&& #[trigger] read(text + (seq!['\n'] + rest), false)
            == (Read::Done { units: value, consumed: text.len() + 1 })
    }
}

pub(super) open spec fn line_text(line: Line) -> Seq<char> {
    seq![' ', ' '] + line.key + seq![' ', '=', ' '] + line.text + seq!['\n']
}

pub(super) open spec fn lines_text(lines: Seq<Line>) -> Seq<char>
    decreases lines.len(),
{
    if lines.len() == 0 { seq![] } else { line_text(lines[0]) + lines_text(lines.skip(1)) }
}

pub(super) open spec fn values(lines: Seq<Line>) -> Seq<(Seq<char>, Seq<Unit>)> {
    lines.map_values(|line: Line| (line.key, line.value))
}

pub(super) open spec fn readable(lines: Seq<Line>) -> bool {
    forall|i: int| 0 <= i < lines.len() ==> is_name((#[trigger] lines[i]).key) && reads(lines[i].text, lines[i].value)
}

pub(super) open spec fn written_text(rule: Written) -> Seq<char> {
    "rule "@ + rule.name + seq!['\n'] + lines_text(rule.lines) + seq!['\n']
}

pub(super) open spec fn table_text(rules: Seq<Written>) -> Seq<char>
    decreases rules.len(),
{
    if rules.len() == 0 { seq![] } else { written_text(rules[0]) + table_text(rules.skip(1)) }
}

pub(super) open spec fn table(rules: Seq<Written>) -> Seq<Rule> {
    rules.map_values(|rule: Written| (rule.name, values(rule.lines)))
}

/// The form of ParseRule emitted here, through the following blank line
/// (Ninja 1.10.0 and 1.13.2, src/manifest_parser.cc). What ParseRule
/// also refuses is stated apart: see [`accepted`] and [`distinct`].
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

/// `count` rules, one after another, and what follows them.
pub(super) open spec fn read_rules(input: Seq<char>, count: nat) -> Option<(Seq<Rule>, Seq<char>)>
    decreases count,
{
    if count == 0 {
        Some((seq![], input))
    } else {
        match read_rule(input) {
            Some((rule, after)) => match read_rules(after, (count - 1) as nat) {
                Some((more, rest)) => Some((seq![rule] + more, rest)),
                None => None,
            },
            None => None,
        }
    }
}

#[verifier::spinoff_prover]
proof fn lemma_line(line: Line, tail: Seq<char>, more: Seq<(Seq<char>, Seq<Unit>)>, rest: Seq<char>)
    requires
        is_name(line.key), reads(line.text, line.value),
        read_bindings(tail + rest) == Some((more, tail.len())),
    ensures
        read_bindings(line_text(line) + tail + rest) == Some((
            seq![(line.key, line.value)] + more, line_text(line).len() + tail.len(),
        )),
{
    hide(token);
    hide(read);
    let behind = tail + rest;
    let end = seq!['\n'] + behind;
    assert(eat_whitespace(seq![' '] + (line.text + (seq!['\n'] + behind))) == 1);
    assert(read(line.text + (seq!['\n'] + behind), false)
        == (Read::Done { units: line.value, consumed: line.text.len() + 1 }));
    lemma_read_assignment(line.key, line.text, line.value, behind);
    let suffix = seq![' ', '=', ' '] + line.text + end;
    lemma_token_indent(line.key, suffix);
    let input = line_text(line) + tail + rest;
    assert(input =~= seq![' ', ' '] + (line.key + suffix));
    assert(input.skip(2) =~= line.key + seq![' ', '=', ' '] + line.text + seq!['\n'] + behind);
    assert(input.skip(line_text(line).len() as int) =~= behind);
}

proof fn lemma_lines(lines: Seq<Line>, rest: Seq<char>)
    requires
        readable(lines), rest.len() > 0, rest[0] == '\n',
    ensures
        read_bindings(lines_text(lines) + rest) == Some((values(lines), lines_text(lines).len())),
    decreases lines.len(),
{
    hide(read_bindings);
    if lines.len() == 0 {
        lemma_read_no_bindings(rest);
        assert(lines_text(lines) + rest =~= rest);
        assert(values(lines) =~= seq![]);
    } else {
        let tail = lines.skip(1);
        assert(readable(tail)) by {
            assert forall|i: int| 0 <= i < tail.len() implies is_name((#[trigger] tail[i]).key)
                && reads(tail[i].text, tail[i].value) by { assert(tail[i] == lines[i + 1]); }
        }
        lemma_lines(tail, rest);
        lemma_line(lines[0], lines_text(tail), values(tail), rest);
        assert(values(lines) =~= seq![(lines[0].key, lines[0].value)] + values(tail));
    }
}

proof fn lemma_written(rule: Written, rest: Seq<char>)
    requires
        is_name(rule.name), readable(rule.lines),
    ensures
        read_rule(written_text(rule) + rest) == Some(((rule.name, values(rule.lines)), rest)),
{
    hide(read_bindings);
    hide(read_ident);
    hide(token);
    hide(readable);
    reveal_strlit("rule ");
    let n = "rule "@.len() as int;
    let line_end = n + rule.name.len();
    let body = lines_text(rule.lines);
    let after = seq!['\n'] + rest;
    let lines = body + after;
    let tail = seq!['\n'] + lines;
    let input = written_text(rule) + rest;
    assert(input.take(n) =~= "rule "@);
    assert(input.skip(n) =~= rule.name + tail);
    lemma_read_ident(rule.name, tail);
    assert(eat_whitespace(tail) == 0);
    lemma_token_newline(lines);
    lemma_lines(rule.lines, after);
    lemma_token_newline(rest);
    assert(input.skip(line_end) =~= tail);
    assert(input.skip(line_end + 1) =~= lines);
    assert(input.skip(line_end + 1 + body.len()) =~= after);
    assert(input.skip(line_end + 2 + body.len()) =~= rest);
}

pub(super) open spec fn sound(rules: Seq<Written>) -> bool {
    forall|i: int| 0 <= i < rules.len() ==> is_name((#[trigger] rules[i]).name) && readable(rules[i].lines)
}

/// Theorem: the text of a sound list of rules reads as that list.
pub(super) proof fn lemma_table_reads(rules: Seq<Written>, rest: Seq<char>)
    requires sound(rules),
    ensures read_rules(table_text(rules) + rest, rules.len()) == Some((table(rules), rest)),
    decreases rules.len(),
{
    hide(read_rule);
    if rules.len() == 0 {
        assert(table_text(rules) + rest =~= rest);
        assert(table(rules) =~= seq![]);
    } else {
        let more = rules.skip(1);
        assert(sound(more)) by {
            assert forall|i: int| 0 <= i < more.len() implies is_name((#[trigger] more[i]).name)
                && readable(more[i].lines) by { assert(more[i] == rules[i + 1]); }
        }
        let after = table_text(more) + rest;
        assert(table_text(rules) + rest =~= written_text(rules[0]) + after);
        lemma_written(rules[0], after);
        lemma_table_reads(more, rest);
        assert(table(rules) =~= seq![(rules[0].name, values(rules[0].lines))] + table(more));
    }
}

/// What a rule's value is written from.
pub(super) ghost enum Piece {
    Text(Seq<char>),
    /// `$name`, up to a space or the end of the line.
    Ref(Seq<char>),
    /// A word spelled so that Ninja reads it back.
    Word(Seq<char>),
}

type Env = spec_fn(Seq<char>) -> Seq<char>;

impl Piece {
    pub(super) open spec fn text(self) -> Seq<char> {
        match self {
            Piece::Text(s) => s,
            Piece::Ref(name) => seq!['$'] + name,
            Piece::Word(s) => esc(s, false),
        }
    }

    pub(super) open spec fn units(self) -> Seq<Unit> {
        match self {
            Piece::Text(s) => s.map_values(|c: char| Unit::Lit(c)),
            Piece::Ref(name) => seq![Unit::Var(name)],
            Piece::Word(s) => units(s, false),
        }
    }

    pub(super) open spec fn value(self, env: Env) -> Seq<char> {
        match self {
            Piece::Text(s) | Piece::Word(s) => s,
            Piece::Ref(name) => env(name),
        }
    }

    pub(super) open spec fn plain(self) -> bool {
        match self {
            Piece::Text(s) => s.len() > 0 && forall|i: int| 0 <= i < s.len() ==> (#[trigger] s[i]) != '$' && !bad(s[i]),
            Piece::Ref(name) => name.len() > 0 && forall|i: int| 0 <= i < name.len() ==> is_name_char(#[trigger] name[i], false),
            Piece::Word(s) => s.len() > 0 && !has_bad(s),
        }
    }

    pub(super) open spec fn starts_with_space(self) -> bool {
        self matches Piece::Text(s) && s.len() > 0 && s[0] == ' '
    }
}

pub(super) open spec fn text_of(pieces: Seq<Piece>) -> Seq<char>
    decreases pieces.len(),
{
    if pieces.len() == 0 { seq![] } else { pieces[0].text() + text_of(pieces.skip(1)) }
}

pub(super) open spec fn units_of(pieces: Seq<Piece>) -> Seq<Unit>
    decreases pieces.len(),
{
    if pieces.len() == 0 { seq![] } else { pieces[0].units() + units_of(pieces.skip(1)) }
}

pub(super) open spec fn value_of(pieces: Seq<Piece>, env: Env) -> Seq<char>
    decreases pieces.len(),
{
    if pieces.len() == 0 { seq![] } else { pieces[0].value(env) + value_of(pieces.skip(1), env) }
}

/// Every piece is plain, and a space or nothing follows a reference.
pub(super) open spec fn spelled_apart(pieces: Seq<Piece>) -> bool {
    &&& forall|i: int| 0 <= i < pieces.len() ==> (#[trigger] pieces[i]).plain()
    &&& forall|i: int| 0 <= i < pieces.len() - 1 && (#[trigger] pieces[i]) is Ref ==> pieces[i + 1].starts_with_space()
}

proof fn lemma_char(c: char, tail: Seq<char>)
    requires c != '$', !bad(c),
    ensures read(seq![c] + tail, false) == after(seq![Unit::Lit(c)], 1, read(tail, false)),
{
    let text = seq![c] + tail;
    assert(text[0] == c);
    assert(text.skip(1) =~= tail);
}

proof fn lemma_text(s: Seq<char>, tail: Seq<char>)
    requires forall|i: int| 0 <= i < s.len() ==> (#[trigger] s[i]) != '$' && !bad(s[i]),
    ensures read(s + tail, false) == after(Piece::Text(s).units(), s.len(), read(tail, false)),
    decreases s.len(),
{
    if s.len() == 0 {
        assert(s + tail =~= tail);
        if let Read::Done { units, .. } = read(tail, false) {
            assert(Piece::Text(s).units() + units =~= units);
        }
    } else {
        let more = s.skip(1);
        lemma_text(more, tail);
        lemma_char(s[0], more + tail);
        assert(s + tail =~= seq![s[0]] + (more + tail));
        if let Read::Done { units, .. } = read(tail, false) {
            assert(Piece::Text(s).units() + units =~= seq![Unit::Lit(s[0])] + (Piece::Text(more).units() + units));
        }
    }
}

/// A simple reference consumes just the unbraced name before a space or LF.
proof fn lemma_reference(name: Seq<char>, end: Seq<char>)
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

proof fn lemma_pieces(pieces: Seq<Piece>, rest: Seq<char>)
    requires spelled_apart(pieces), rest.len() > 0, rest[0] == '\n',
    ensures read(text_of(pieces) + rest, false) == after(units_of(pieces), text_of(pieces).len(), read(rest, false)),
    decreases pieces.len(),
{
    hide(read);
    hide(esc);
    hide(units);
    if pieces.len() == 0 {
        assert(text_of(pieces) + rest =~= rest);
        if let Read::Done { units, .. } = read(rest, false) {
            assert(units_of(pieces) + units =~= units);
        }
    } else {
        let first = pieces[0];
        let more = pieces.skip(1);
        assert(first.plain());
        assert(spelled_apart(more)) by {
            assert forall|i: int| 0 <= i < more.len() implies (#[trigger] more[i]).plain() by { assert(more[i] == pieces[i + 1]); }
            assert forall|i: int| 0 <= i < more.len() - 1 && (#[trigger] more[i]) is Ref implies more[i + 1].starts_with_space() by {
                assert(more[i] == pieces[i + 1] && more[i + 1] == pieces[i + 2]);
            }
        }
        lemma_pieces(more, rest);
        let tail = text_of(more) + rest;
        assert(text_of(pieces) + rest =~= first.text() + tail);
        match first {
            Piece::Text(s) => lemma_text(s, tail),
            Piece::Word(s) => {
                lemma_reads_back(s, false);
                assert(read(esc(s, false) + tail, false) == after(units(s, false), esc(s, false).len(), read(tail, false)));
            },
            Piece::Ref(name) => {
                if more.len() > 0 {
                    assert(pieces[1] == more[0] && more[0].starts_with_space());
                    assert(tail[0] == ' ');
                } else {
                    assert(tail =~= rest);
                }
                lemma_reference(name, tail);
            },
        }
        assert(read(first.text() + tail, false) == after(first.units(), first.text().len(), read(tail, false)));
        if let Read::Done { units, .. } = read(rest, false) {
            assert(first.units() + (units_of(more) + units) =~= units_of(pieces) + units);
        }
    }
}

/// Theorem: a value written from pieces reads as those pieces.
#[verifier::spinoff_prover]
pub(super) proof fn lemma_pieces_read(pieces: Seq<Piece>)
    requires spelled_apart(pieces), pieces.len() > 0, !pieces[0].starts_with_space(),
    ensures reads(text_of(pieces), units_of(pieces)),
{
    hide(read);
    hide(esc);
    hide(units);
    let text = text_of(pieces);
    let value = units_of(pieces);
    assert forall|rest: Seq<char>| {
        &&& #[trigger] eat_whitespace(seq![' '] + (text + (seq!['\n'] + rest))) == 1
        &&& #[trigger] read(text + (seq!['\n'] + rest), false)
            == (Read::Done { units: value, consumed: text.len() + 1 })
    } by {
        let end = seq!['\n'] + rest;
        lemma_pieces(pieces, end);
        assert(read(end, false) == Read::Done { units: seq![], consumed: 1 }) by { reveal(read); }
        assert(value + Seq::<Unit>::empty() =~= value);
        lemma_eat_space(text + end);
        assert(pieces[0].plain());
        assert(eat_whitespace(text + end) == 0) by {
            match pieces[0] {
                Piece::Word(s) => {
                    lemma_reads_back(s, false);
                    assert(text + end =~= esc(s, false) + (text_of(pieces.skip(1)) + end));
                },
                _ => assert((text + end)[0] == pieces[0].text()[0]),
            }
        }
    }
}

/// Theorem: on an edge, such a value is its pieces, each evaluated.
pub(super) proof fn lemma_pieces_eval(pieces: Seq<Piece>, env: Env)
    ensures eval(units_of(pieces), env) == value_of(pieces, env),
    decreases pieces.len(),
{
    hide(units);
    if pieces.len() > 0 {
        let more = pieces.skip(1);
        lemma_pieces_eval(more, env);
        lemma_eval_add(pieces[0].units(), units_of(more), env);
        match pieces[0] {
            Piece::Text(s) => lemma_text_eval(s, env),
            Piece::Word(s) => lemma_eval_units(s, false, env),
            Piece::Ref(name) => lemma_eval_one(Unit::Var(name), env),
        }
    }
}

proof fn lemma_text_eval(s: Seq<char>, env: Env)
    ensures eval(Piece::Text(s).units(), env) == s,
    decreases s.len(),
{
    if s.len() > 0 {
        let more = s.skip(1);
        lemma_text_eval(more, env);
        lemma_eval_one(Unit::Lit(s[0]), env);
        lemma_eval_add(seq![Unit::Lit(s[0])], Piece::Text(more).units(), env);
        assert(Piece::Text(s).units() =~= seq![Unit::Lit(s[0])] + Piece::Text(more).units());
        assert(seq![s[0]] + more =~= s);
    } else {
        assert(Piece::Text(s).units() =~= seq![]);
        assert(s =~= seq![]);
    }
}

// The rules Cabin writes.

pub(super) open spec fn set(key: Seq<char>, pieces: Seq<Piece>) -> Line {
    Line { key, text: text_of(pieces), value: units_of(pieces) }
}

/// The line `key = $key`.
pub(super) open spec fn same(key: Seq<char>) -> Line {
    set(key, seq![Piece::Ref(key)])
}

pub(super) open spec fn rule(name: Seq<char>, command: Seq<Piece>, lines: Seq<Line>) -> Written {
    Written { name, lines: seq![set("command"@, command)] + lines + seq![same("description"@)] }
}

/// How Ninja discovers the headers of a compile or of preprocessed
/// assembly in `dialect`.
pub(super) open spec fn deps(dialect: Dialect) -> Seq<Line> {
    match dialect {
        Dialect::GnuLike => seq![same("depfile"@), set("deps"@, seq![Piece::Text("gcc"@)])],
        Dialect::Msvc => seq![
            set("deps"@, seq![Piece::Text("msvc"@)]),
            set("msvc_deps_prefix"@, seq![Piece::Text("Note: including file:"@)]),
        ],
    }
}

/// What `deps_lines` writes for `mode`.  For the mode of a dialect it is the
/// text of [`deps`].
pub(super) open spec fn deps_text(mode: NinjaDeps) -> Seq<char> {
    match mode {
        NinjaDeps::Gcc => "  depfile = $depfile\n  deps = gcc\n"@,
        NinjaDeps::Msvc { prefix } => "  deps = msvc\n  msvc_deps_prefix = "@ + prefix@ + seq!['\n'],
    }
}

/// The response file of an archive or a link, its inputs on lines of
/// their own.
pub(super) open spec fn input_lines() -> Seq<Line> {
    seq![set("rspfile"@, seq![Piece::Ref("rsp_file"@)]), set("rspfile_content"@, input_lines_content())]
}

pub(super) open spec fn input_lines_content() -> Seq<Piece> {
    seq![Piece::Ref("rsp_head"@), Piece::Text(" "@), Piece::Ref("in_newline"@), Piece::Text(" "@), Piece::Ref("rsp_tail"@)]
}

/// The edge's command.
pub(super) open spec fn own() -> Seq<Piece> {
    seq![Piece::Ref("command"@)]
}

/// The edge's `command`, run by Cabin (`runner <verb> $out -- ...`).
pub(super) open spec fn through(runner: Seq<char>, verb: Seq<char>, command: Seq<char>) -> Seq<Piece> {
    seq![Piece::Word(runner), Piece::Text(verb), Piece::Ref("out"@), Piece::Text(" -- "@), Piece::Ref(command)]
}

pub(super) open spec fn archiving(runner: Seq<char>) -> Seq<Piece> {
    through(runner, " recreate "@, "archivecmd"@)
}

/// Every rule of the file, in order.
pub(super) open spec fn every(dialect: Dialect, assembles: bool, modules: bool, by_line: bool, runner: Seq<char>) -> Seq<Written> {
    let checking = through(runner, " stamp "@, "checkcmd"@);
    let inputs = if by_line { input_lines() } else { seq![] };
    seq![
        rule("c_compile"@, own(), deps(dialect)), rule("cxx_compile"@, own(), deps(dialect)),
        rule("c_check"@, checking, deps(dialect)), rule("cxx_check"@, checking, deps(dialect)),
    ]
        + (if assembles { seq![rule("assemble"@, own(), if dialect is GnuLike { deps(dialect) } else { seq![] })] } else { seq![] })
        + (if modules {
            seq![
                rule("cxx_scan"@, own(), deps(dialect)),
                rule("cxx_collate"@, own(), seq![set("restat"@, seq![Piece::Text("1"@)])]),
            ]
        } else { seq![] })
        + seq![rule("cxx_archive"@, archiving(runner), inputs), rule("link_executable"@, own(), inputs)]
}

pub(super) open spec fn head(name: Seq<char>, command: Seq<char>, lines: Seq<char>) -> Seq<char> {
    "rule "@ + name + "\n  command = "@ + command + seq!['\n'] + lines + "  description = $description\n\n"@
}

proof fn lemma_lines_add(a: Seq<Line>, b: Seq<Line>)
    ensures lines_text(a + b) == lines_text(a) + lines_text(b),
    decreases a.len(),
{
    if a.len() == 0 {
        assert(a + b =~= b);
        assert(lines_text(a) + lines_text(b) =~= lines_text(b));
    } else {
        lemma_lines_add(a.skip(1), b);
        assert((a + b).skip(1) =~= a.skip(1) + b);
        assert(line_text(a[0]) + (lines_text(a.skip(1)) + lines_text(b)) =~= lines_text(a) + lines_text(b));
    }
}

proof fn lemma_one_line(line: Line)
    ensures lines_text(seq![line]) == line_text(line),
{
    reveal_with_fuel(lines_text, 2);
    assert(seq![line].skip(1) =~= seq![]);
    assert(line_text(line) + Seq::<char>::empty() =~= line_text(line));
}

/// The text one `push_rule` appends is the rule's.
pub(super) proof fn lemma_head(name: Seq<char>, command: Seq<Piece>, lines: Seq<Line>)
    ensures head(name, text_of(command), lines_text(lines)) == written_text(rule(name, command, lines)),
{
    reveal_strlit("rule ");
    reveal_strlit("\n  command = ");
    reveal_strlit("command");
    reveal_strlit("description");
    reveal_strlit("  description = $description\n\n");
    let c = set("command"@, command);
    let d = same("description"@);
    lemma_lines_add(seq![c] + lines, seq![d]);
    lemma_lines_add(seq![c], lines);
    lemma_one_line(c);
    lemma_one_line(d);
    lemma_one_piece(Piece::Ref("description"@));
    assert(head(name, text_of(command), lines_text(lines)) =~= written_text(rule(name, command, lines)));
}

proof fn lemma_one_piece(piece: Piece)
    ensures text_of(seq![piece]) == piece.text(), units_of(seq![piece]) == piece.units(),
{
    reveal_with_fuel(text_of, 2);
    reveal_with_fuel(units_of, 2);
    assert(seq![piece].skip(1) =~= seq![]);
    assert(piece.text() + Seq::<char>::empty() =~= piece.text());
    assert(piece.units() + Seq::<Unit>::empty() =~= piece.units());
}

pub(super) proof fn lemma_table_push(rules: Seq<Written>, next: Written)
    ensures table_text(rules.push(next)) == table_text(rules) + written_text(next),
    decreases rules.len(),
{
    let all = rules.push(next);
    if rules.len() == 0 {
        reveal_with_fuel(table_text, 2);
        assert(all.skip(1) =~= seq![]);
        assert(written_text(next) + Seq::<char>::empty() =~= table_text(rules) + written_text(next));
    } else {
        lemma_table_push(rules.skip(1), next);
        assert(all.skip(1) =~= rules.skip(1).push(next));
        assert(written_text(rules[0]) + (table_text(rules.skip(1)) + written_text(next)) =~= table_text(rules) + written_text(next));
    }
}

/// What the writer passes as a rule's extra lines, as text.
pub(super) proof fn lemma_fixed_lines()
    ensures
        lines_text(deps(Dialect::GnuLike)) == "  depfile = $depfile\n  deps = gcc\n"@,
        lines_text(deps(Dialect::Msvc)) == "  deps = msvc\n  msvc_deps_prefix = "@ + "Note: including file:"@ + seq!['\n'],
        lines_text(seq![set("restat"@, seq![Piece::Text("1"@)])]) == "  restat = 1\n"@,
        lines_text(input_lines()) == "  rspfile = $rsp_file\n  rspfile_content = $rsp_head $in_newline $rsp_tail\n"@,
        lines_text(seq![]) == ""@,
        ""@ == Seq::<char>::empty(),
{
    reveal_strlit("");
    assert(lines_text(seq![]) =~= ""@);
    assert(""@ =~= Seq::<char>::empty());
    lemma_gnu_deps();
    lemma_msvc_deps();
    lemma_restat();
    lemma_input_lines();
}

#[verifier::spinoff_prover]
proof fn lemma_gnu_deps()
    ensures lines_text(deps(Dialect::GnuLike)) == "  depfile = $depfile\n  deps = gcc\n"@,
{
    reveal_strlit("  depfile = $depfile\n  deps = gcc\n");
    reveal_strlit("depfile"); reveal_strlit("deps"); reveal_strlit("gcc");
    let (a, b) = (same("depfile"@), set("deps"@, seq![Piece::Text("gcc"@)]));
    lemma_lines_add(seq![a], seq![b]);
    lemma_one_line(a);
    lemma_one_line(b);
    lemma_one_piece(Piece::Ref("depfile"@));
    lemma_one_piece(Piece::Text("gcc"@));
    assert(deps(Dialect::GnuLike) =~= seq![a] + seq![b]);
    assert(line_text(a) + line_text(b) =~= "  depfile = $depfile\n  deps = gcc\n"@);
}

#[verifier::spinoff_prover]
proof fn lemma_msvc_deps()
    ensures lines_text(deps(Dialect::Msvc)) == "  deps = msvc\n  msvc_deps_prefix = "@ + "Note: including file:"@ + seq!['\n'],
{
    reveal_strlit("  deps = msvc\n  msvc_deps_prefix = ");
    reveal_strlit("deps"); reveal_strlit("msvc"); reveal_strlit("msvc_deps_prefix");
    let (a, b) = (set("deps"@, seq![Piece::Text("msvc"@)]), set("msvc_deps_prefix"@, seq![Piece::Text("Note: including file:"@)]));
    lemma_lines_add(seq![a], seq![b]);
    lemma_one_line(a);
    lemma_one_line(b);
    lemma_one_piece(Piece::Text("msvc"@));
    lemma_one_piece(Piece::Text("Note: including file:"@));
    assert(deps(Dialect::Msvc) =~= seq![a] + seq![b]);
    assert(line_text(a) + line_text(b) =~= "  deps = msvc\n  msvc_deps_prefix = "@ + "Note: including file:"@ + seq!['\n']);
}

#[verifier::spinoff_prover]
proof fn lemma_restat()
    ensures lines_text(seq![set("restat"@, seq![Piece::Text("1"@)])]) == "  restat = 1\n"@,
{
    reveal_strlit("  restat = 1\n"); reveal_strlit("restat"); reveal_strlit("1");
    let a = set("restat"@, seq![Piece::Text("1"@)]);
    lemma_one_line(a);
    lemma_one_piece(Piece::Text("1"@));
    assert(line_text(a) =~= "  restat = 1\n"@);
}

#[verifier::spinoff_prover]
proof fn lemma_input_lines()
    ensures lines_text(input_lines()) == "  rspfile = $rsp_file\n  rspfile_content = $rsp_head $in_newline $rsp_tail\n"@,
{
    reveal_strlit("  rspfile = $rsp_file\n  rspfile_content = $rsp_head $in_newline $rsp_tail\n");
    reveal_strlit("rspfile"); reveal_strlit("rspfile_content"); reveal_strlit("rsp_file"); reveal_strlit("rsp_head");
    reveal_strlit("in_newline"); reveal_strlit("rsp_tail"); reveal_strlit(" ");
    let (a, b) = (set("rspfile"@, seq![Piece::Ref("rsp_file"@)]), set("rspfile_content"@, input_lines_content()));
    lemma_lines_add(seq![a], seq![b]);
    lemma_one_line(a);
    lemma_one_line(b);
    lemma_one_piece(Piece::Ref("rsp_file"@));
    reveal_with_fuel(text_of, 6);
    assert(text_of(input_lines_content()) =~= seq!['$'] + "rsp_head"@ + seq![' ', '$'] + "in_newline"@ + seq![' ', '$'] + "rsp_tail"@);
    assert(input_lines() =~= seq![a] + seq![b]);
    assert(line_text(a) + line_text(b) =~= "  rspfile = $rsp_file\n  rspfile_content = $rsp_head $in_newline $rsp_tail\n"@);
}

proof fn lemma_names()
    ensures
        is_name("command"@), is_name("description"@), is_name("depfile"@), is_name("deps"@),
        is_name("msvc_deps_prefix"@), is_name("restat"@), is_name("rspfile"@), is_name("rspfile_content"@),
        is_name("c_check"@), is_name("cxx_check"@), is_name("assemble"@), is_name("cxx_scan"@),
        is_name("cxx_collate"@), is_name("cxx_archive"@), is_name("link_executable"@),
        is_name("c_compile"@), is_name("cxx_compile"@),
{
    reveal_strlit("c_compile"); reveal_strlit("cxx_compile");
    reveal_strlit("command"); reveal_strlit("description"); reveal_strlit("depfile"); reveal_strlit("deps");
    reveal_strlit("msvc_deps_prefix"); reveal_strlit("restat"); reveal_strlit("rspfile"); reveal_strlit("rspfile_content");
    reveal_strlit("c_check"); reveal_strlit("cxx_check"); reveal_strlit("assemble"); reveal_strlit("cxx_scan");
    reveal_strlit("cxx_collate"); reveal_strlit("cxx_archive"); reveal_strlit("link_executable");
}

/// A name of a variable the rules refer to is one Ninja reads whole.
proof fn lemma_refs()
    ensures
        Piece::Ref("command"@).plain(), Piece::Ref("description"@).plain(), Piece::Ref("depfile"@).plain(),
        Piece::Ref("out"@).plain(), Piece::Ref("checkcmd"@).plain(), Piece::Ref("archivecmd"@).plain(),
        Piece::Ref("rsp_file"@).plain(), Piece::Ref("rsp_head"@).plain(), Piece::Ref("in_newline"@).plain(),
        Piece::Ref("rsp_tail"@).plain(),
{
    reveal_strlit("command"); reveal_strlit("description"); reveal_strlit("depfile"); reveal_strlit("out");
    reveal_strlit("checkcmd"); reveal_strlit("archivecmd"); reveal_strlit("rsp_file"); reveal_strlit("rsp_head");
    reveal_strlit("in_newline"); reveal_strlit("rsp_tail");
}

proof fn lemma_texts()
    ensures
        Piece::Text("gcc"@).plain(), Piece::Text("msvc"@).plain(), Piece::Text("Note: including file:"@).plain(),
        Piece::Text("1"@).plain(), Piece::Text(" "@).plain(), Piece::Text(" stamp "@).plain(),
        Piece::Text(" recreate "@).plain(), Piece::Text(" -- "@).plain(),
        " "@[0] == ' ', " -- "@[0] == ' ', "gcc"@[0] != ' ', "msvc"@[0] != ' ', "Note: including file:"@[0] != ' ', "1"@[0] != ' ',
{
    reveal_strlit("gcc"); reveal_strlit("msvc"); reveal_strlit("Note: including file:"); reveal_strlit("1");
    reveal_strlit(" "); reveal_strlit(" stamp "); reveal_strlit(" recreate "); reveal_strlit(" -- ");
}

proof fn lemma_rule_sound(name: Seq<char>, command: Seq<Piece>, lines: Seq<Line>)
    requires
        spelled_apart(command), command.len() > 0, !command[0].starts_with_space(), readable(lines),
    ensures readable(rule(name, command, lines).lines),
{
    hide(reads);
    lemma_names();
    lemma_refs();
    lemma_pieces_read(command);
    lemma_pieces_read(seq![Piece::Ref("description"@)]);
    let all = rule(name, command, lines).lines;
    assert forall|i: int| 0 <= i < all.len() implies is_name((#[trigger] all[i]).key) && reads(all[i].text, all[i].value) by {
        if 0 < i <= lines.len() { assert(all[i] == lines[i - 1]); }
    }
}

proof fn lemma_through(runner: Seq<char>, verb: Seq<char>, command: Seq<char>)
    requires
        runner.len() > 0, !has_bad(runner),
        verb == " stamp "@ || verb == " recreate "@,
        command == "checkcmd"@ || command == "archivecmd"@,
    ensures
        spelled_apart(through(runner, verb, command)),
{
    lemma_refs();
    lemma_texts();
}

proof fn lemma_deps_readable(dialect: Dialect)
    ensures readable(deps(dialect)),
{
    hide(reads);
    lemma_names();
    lemma_refs();
    lemma_texts();
    lemma_pieces_read(seq![Piece::Ref("depfile"@)]);
    lemma_pieces_read(seq![Piece::Text("gcc"@)]);
    lemma_pieces_read(seq![Piece::Text("msvc"@)]);
    lemma_pieces_read(seq![Piece::Text("Note: including file:"@)]);
}

/// Theorem: the rules Cabin writes are sound whatever the build uses.
pub(super) proof fn lemma_rules_sound(dialect: Dialect, assembles: bool, modules: bool, by_line: bool, runner: Seq<char>)
    requires runner.len() > 0, !has_bad(runner),
    ensures sound(every(dialect, assembles, modules, by_line, runner)),
{
    hide(reads);
    hide(spelled_apart);
    lemma_names();
    lemma_refs();
    lemma_texts();
    assert(spelled_apart(own())) by { reveal(spelled_apart); }
    lemma_through(runner, " stamp "@, "checkcmd"@);
    lemma_through(runner, " recreate "@, "archivecmd"@);
    let none = Seq::<Line>::empty();
    let restat = seq![set("restat"@, seq![Piece::Text("1"@)])];
    lemma_deps_readable(dialect);
    assert(readable(restat) && readable(input_lines())) by {
        assert(spelled_apart(seq![Piece::Text("1"@)]) && spelled_apart(seq![Piece::Ref("rsp_file"@)])
            && spelled_apart(input_lines_content())) by { reveal(spelled_apart); }
        lemma_pieces_read(seq![Piece::Text("1"@)]);
        lemma_pieces_read(seq![Piece::Ref("rsp_file"@)]);
        lemma_pieces_read(input_lines_content());
    }
    let checking = through(runner, " stamp "@, "checkcmd"@);
    let inputs = if by_line { input_lines() } else { none };
    let asm = if dialect is GnuLike { deps(dialect) } else { none };
    lemma_rule_sound("c_compile"@, own(), deps(dialect));
    lemma_rule_sound("cxx_compile"@, own(), deps(dialect));
    lemma_rule_sound("c_check"@, checking, deps(dialect));
    lemma_rule_sound("cxx_check"@, checking, deps(dialect));
    lemma_rule_sound("assemble"@, own(), asm);
    lemma_rule_sound("cxx_scan"@, own(), deps(dialect));
    lemma_rule_sound("cxx_collate"@, own(), restat);
    lemma_rule_sound("cxx_archive"@, archiving(runner), inputs);
    lemma_rule_sound("link_executable"@, own(), inputs);
}

/// Whatever follows, Ninja reads `text` as exactly `rules`.
pub(super) open spec fn lists(text: Seq<char>, rules: Seq<Written>) -> bool {
    forall|rest: Seq<char>| #[trigger] read_rules(text + rest, rules.len()) == Some((table(rules), rest))
}

/// `text` is the version, `pipe` and the rules of [`every`], with no name
/// twice, and Ninja takes each.
pub(super) open spec fn section(
    text: Seq<char>, dialect: Dialect, assembles: bool, modules: bool, by_line: bool, runner: Seq<char>,
) -> bool {
    let rules = every(dialect, assembles, modules, by_line, runner);
    &&& exists|start: Seq<char>, more: Seq<char>| {
        &&& text == start + more
        &&& #[trigger] header(start, modules)
        &&& #[trigger] lists(more, rules)
    }
    &&& distinct(rules)
    &&& all_accepted(rules)
}

pub(super) proof fn lemma_none(start: Seq<char>)
    ensures start + table_text(seq![]) == start,
{
    assert(start + table_text(seq![]) =~= start);
}

/// Appending one rule to `start` and the rules `done`.
pub(super) proof fn lemma_pushed(start: Seq<char>, done: Seq<Written>, name: Seq<char>, command: Seq<Piece>, lines: Seq<Line>)
    ensures
        start + table_text(done) + head(name, text_of(command), lines_text(lines))
            == start + table_text(done.push(rule(name, command, lines))),
{
    lemma_head(name, command, lines);
    lemma_table_push(done, rule(name, command, lines));
    assert(start + table_text(done) + written_text(rule(name, command, lines))
        =~= start + (table_text(done) + written_text(rule(name, command, lines))));
}

pub(super) proof fn lemma_command_texts(runner: Seq<char>)
    ensures
        text_of(own()) == "$command"@,
        text_of(through(runner, " stamp "@, "checkcmd"@)) == esc(runner, false) + " stamp $out -- $checkcmd"@,
        text_of(through(runner, " recreate "@, "archivecmd"@)) == esc(runner, false) + " recreate $out -- $archivecmd"@,
{
    reveal_strlit("$command"); reveal_strlit("command"); reveal_strlit("archivecmd");
    reveal_strlit(" stamp $out -- $checkcmd"); reveal_strlit(" recreate $out -- $archivecmd"); reveal_strlit("checkcmd");
    reveal_strlit(" stamp "); reveal_strlit(" recreate "); reveal_strlit("out"); reveal_strlit(" -- ");
    reveal_with_fuel(text_of, 6);
    assert(text_of(own()) =~= "$command"@);
    assert(text_of(through(runner, " stamp "@, "checkcmd"@)) =~= esc(runner, false) + " stamp $out -- $checkcmd"@);
    assert(text_of(through(runner, " recreate "@, "archivecmd"@)) =~= esc(runner, false) + " recreate $out -- $archivecmd"@);
}

pub(super) proof fn lemma_section(
    start: Seq<char>, dialect: Dialect, assembles: bool, modules: bool, by_line: bool, runner: Seq<char>,
)
    requires
        runner.len() > 0, !has_bad(runner), header(start, modules),
    ensures
        section(start + table_text(every(dialect, assembles, modules, by_line, runner)), dialect, assembles, modules, by_line, runner),
{
    hide(header);
    let rules = every(dialect, assembles, modules, by_line, runner);
    lemma_rules_sound(dialect, assembles, modules, by_line, runner);
    lemma_distinct(dialect, assembles, modules, by_line, runner);
    lemma_all_accepted(dialect, assembles, modules, by_line, runner);
    assert forall|rest: Seq<char>| #[trigger] read_rules(table_text(rules) + rest, rules.len()) == Some((table(rules), rest)) by {
        lemma_table_reads(rules, rest);
    }
    assert(lists(table_text(rules), rules));
}

/// The keys Ninja 1.10.0 and 1.13.2 know in a rule (src/eval_env.cc,
/// Rule::IsReservedBinding).
pub(super) open spec fn reserved(key: Seq<char>) -> bool {
    ||| key == "command"@ || key == "depfile"@ || key == "dyndep"@ || key == "description"@
    ||| key == "deps"@ || key == "generator"@ || key == "pool"@ || key == "restat"@
    ||| key == "rspfile"@ || key == "rspfile_content"@ || key == "msvc_deps_prefix"@
}

pub(super) open spec fn binds(bindings: Seq<(Seq<char>, Seq<Unit>)>, key: Seq<char>) -> bool {
    exists|i: int| 0 <= i < bindings.len() && (#[trigger] bindings[i]).0 == key && bindings[i].1.len() > 0
}

/// Ninja's ParseRule takes a rule with these bindings: it knows each
/// key, there is a command, and the two `rspfile` keys come together.
/// No key comes twice, so none replaces another.
pub(super) open spec fn accepted(bindings: Seq<(Seq<char>, Seq<Unit>)>) -> bool {
    &&& forall|i: int| 0 <= i < bindings.len() ==> reserved((#[trigger] bindings[i]).0)
    &&& forall|i: int, j: int| 0 <= i < j < bindings.len() ==> (#[trigger] bindings[i]).0 != (#[trigger] bindings[j]).0
    &&& binds(bindings, "command"@)
    &&& binds(bindings, "rspfile"@) == binds(bindings, "rspfile_content"@)
}

pub(super) open spec fn all_accepted(rules: Seq<Written>) -> bool {
    forall|i: int| 0 <= i < rules.len() ==> accepted(values((#[trigger] rules[i]).lines))
}

/// The extra lines some rule here has.
spec fn extra(lines: Seq<Line>) -> bool {
    ||| lines == Seq::<Line>::empty() || lines == input_lines() || lines == deps(Dialect::GnuLike)
    ||| lines == deps(Dialect::Msvc) || lines == seq![set("restat"@, seq![Piece::Text("1"@)])]
}

#[verifier::spinoff_prover]
proof fn lemma_accepted(name: Seq<char>, command: Seq<Piece>, lines: Seq<Line>)
    requires extra(lines), units_of(command).len() > 0,
    ensures accepted(values(rule(name, command, lines).lines)),
{
    reveal_strlit("command"); reveal_strlit("description"); reveal_strlit("depfile"); reveal_strlit("deps");
    reveal_strlit("msvc_deps_prefix"); reveal_strlit("restat"); reveal_strlit("rspfile"); reveal_strlit("rspfile_content");
    let all = values(rule(name, command, lines).lines);
    assert("command"@.len() == 7 && "command"@[0] == 'c' && "depfile"@.len() == 7 && "depfile"@[0] == 'd' && "rspfile"@.len() == 7
        && "rspfile"@[0] == 'r' && "restat"@.len() == 6 && "deps"@.len() == 4 && "description"@.len() == 11
        && "rspfile_content"@.len() == 15 && "msvc_deps_prefix"@.len() == 16);
    let last = lines.len() as int + 1;
    assert(all.len() == last + 1 && all[0] == ("command"@, units_of(command)) && all[last].0 == "description"@);
    assert forall|i: int| 1 <= i < last implies #[trigger] all[i] == (lines[i - 1].key, lines[i - 1].value) by {}
    if lines == input_lines() {
        lemma_one_piece(Piece::Ref("rsp_file"@));
        lemma_units_nonempty(input_lines_content());
        assert(all[1].0 == "rspfile"@ && all[1].1.len() > 0);
        assert(all[2].0 == "rspfile_content"@ && all[2].1.len() > 0);
    } else {
        assert forall|i: int| 0 <= i < all.len() implies (#[trigger] all[i]).0 != "rspfile"@ && all[i].0 != "rspfile_content"@ by {}
    }
    assert(binds(all, "command"@)) by { assert(all[0].1.len() > 0); }
}

/// A value that starts with a reference or a nonempty text is not empty.
proof fn lemma_units_nonempty(pieces: Seq<Piece>)
    requires pieces.len() > 0, pieces[0].units().len() > 0,
    ensures units_of(pieces).len() > 0,
{
}

/// Theorem: Ninja takes every rule.
proof fn lemma_all_accepted(dialect: Dialect, assembles: bool, modules: bool, by_line: bool, runner: Seq<char>)
    requires runner.len() > 0,
    ensures all_accepted(every(dialect, assembles, modules, by_line, runner)),
{
    hide(accepted);
    let all = every(dialect, assembles, modules, by_line, runner);
    let checking = through(runner, " stamp "@, "checkcmd"@);
    let restat = seq![set("restat"@, seq![Piece::Text("1"@)])];
    let inputs = if by_line { input_lines() } else { seq![] };
    let asm = if dialect is GnuLike { deps(dialect) } else { seq![] };
    assert(units(runner, false).len() > 0);
    lemma_units_nonempty(own());
    lemma_units_nonempty(checking);
    lemma_units_nonempty(archiving(runner));
    lemma_accepted("c_compile"@, own(), deps(dialect));
    lemma_accepted("cxx_compile"@, own(), deps(dialect));
    lemma_accepted("c_check"@, checking, deps(dialect));
    lemma_accepted("cxx_check"@, checking, deps(dialect));
    lemma_accepted("assemble"@, own(), asm);
    lemma_accepted("cxx_scan"@, own(), deps(dialect));
    lemma_accepted("cxx_collate"@, own(), restat);
    lemma_accepted("cxx_archive"@, archiving(runner), inputs);
    lemma_accepted("link_executable"@, own(), inputs);
}

pub(super) open spec fn distinct(rules: Seq<Written>) -> bool {
    &&& forall|i: int, j: int| 0 <= i < j < rules.len() ==> (#[trigger] rules[i]).name != (#[trigger] rules[j]).name
    &&& forall|i: int| 0 <= i < rules.len() ==> (#[trigger] rules[i]).name != "phony"@
}

/// Theorem: Ninja sees each rule name once, and not its built-in one.
pub(super) proof fn lemma_distinct(dialect: Dialect, assembles: bool, modules: bool, by_line: bool, runner: Seq<char>)
    ensures distinct(every(dialect, assembles, modules, by_line, runner)),
{
    reveal_strlit("c_compile"); reveal_strlit("cxx_compile"); reveal_strlit("c_check"); reveal_strlit("cxx_check");
    reveal_strlit("assemble"); reveal_strlit("cxx_scan"); reveal_strlit("cxx_collate"); reveal_strlit("cxx_archive");
    reveal_strlit("link_executable"); reveal_strlit("phony");
    assert("c_compile"@[1] == '_' && "cxx_check"@[1] == 'x' && "assemble"@[0] == 'a' && "cxx_scan"@[0] == 'c');
    assert("cxx_compile"@[6] == 'm' && "cxx_collate"@[6] == 'l' && "cxx_archive"@[6] == 'c');
}

/// The command of a rule Ninja read: its last binding of that name.
pub(super) open spec fn command_of(bindings: Seq<(Seq<char>, Seq<Unit>)>) -> Seq<Unit> {
    bindings.filter(|b: (Seq<char>, Seq<Unit>)| b.0 == "command"@).last().1
}

/// The command of each rule Ninja read.
pub(super) open spec fn command_table(read: Seq<(Seq<char>, Seq<(Seq<char>, Seq<Unit>)>)>) -> Map<Seq<char>, Seq<Unit>>
    decreases read.len(),
{
    if read.len() == 0 { Map::empty() } else { command_table(read.drop_last()).insert(read.last().0, command_of(read.last().1)) }
}

proof fn lemma_command_table(rules: Seq<Written>, i: int)
    requires distinct(rules), 0 <= i < rules.len(),
    ensures
        command_table(table(rules)).dom().contains(rules[i].name),
        command_table(table(rules))[rules[i].name] == command_of(values(rules[i].lines)),
    decreases rules.len(),
{
    let front = rules.drop_last();
    assert(table(rules).drop_last() =~= table(front));
    if i < front.len() {
        assert(distinct(front)) by {
            assert forall|a: int, b: int| 0 <= a < b < front.len() implies (#[trigger] front[a]).name != (#[trigger] front[b]).name by {
                assert(front[a] == rules[a] && front[b] == rules[b]);
            }
            assert forall|a: int| 0 <= a < front.len() implies (#[trigger] front[a]).name != "phony"@ by { assert(front[a] == rules[a]); }
        }
        lemma_command_table(front, i);
        assert(front[i] == rules[i]);
        assert(rules[i].name != rules[rules.len() - 1].name);
    }
}

proof fn lemma_only_first(bindings: Seq<(Seq<char>, Seq<Unit>)>)
    requires
        bindings.len() > 0, bindings[0].0 == "command"@,
        forall|i: int| 1 <= i < bindings.len() ==> (#[trigger] bindings[i]).0 != "command"@,
    ensures command_of(bindings) == bindings[0].1,
    decreases bindings.len(),
{
    let f = |b: (Seq<char>, Seq<Unit>)| b.0 == "command"@;
    lemma_filter_first(bindings, f);
}

proof fn lemma_filter_first<A>(s: Seq<A>, f: spec_fn(A) -> bool)
    requires s.len() > 0, f(s[0]), forall|i: int| 1 <= i < s.len() ==> !f(#[trigger] s[i]),
    ensures s.filter(f) == seq![s[0]],
    decreases s.len(),
{
    reveal(Seq::filter);
    if s.len() > 1 {
        lemma_filter_first(s.drop_last(), f);
    } else {
        assert(s.drop_last() =~= seq![]);
        assert(s.filter(f) =~= seq![s[0]]);
    }
}

/// No extra line is another command.
proof fn lemma_one_command(name: Seq<char>, command: Seq<Piece>, lines: Seq<Line>)
    requires lines == Seq::<Line>::empty() || lines == input_lines() || lines == deps(Dialect::GnuLike)
        || lines == deps(Dialect::Msvc) || lines == seq![set("restat"@, seq![Piece::Text("1"@)])],
    ensures command_of(values(rule(name, command, lines).lines)) == units_of(command),
{
    reveal_strlit("command"); reveal_strlit("description"); reveal_strlit("depfile"); reveal_strlit("deps");
    reveal_strlit("msvc_deps_prefix"); reveal_strlit("restat"); reveal_strlit("rspfile"); reveal_strlit("rspfile_content");
    let all = values(rule(name, command, lines).lines);
    assert("restat"@.len() == 6 && "command"@.len() == 7 && "deps"@.len() == 4 && "depfile"@[0] == 'd' && "command"@[0] == 'c'
        && "rspfile"@[0] == 'r' && "rspfile_content"@.len() == 15 && "msvc_deps_prefix"@.len() == 16 && "description"@.len() == 11);
    assert forall|i: int| 1 <= i < all.len() implies (#[trigger] all[i]).0 != "command"@ by {
        if i <= lines.len() { assert(all[i].0 == lines[i - 1].key); } else { assert(all[i].0 == "description"@); }
    }
    lemma_only_first(all);
}

/// The command of the rule for `kind`.
pub(super) open spec fn command_for(kind: LoweredActionKind, runner: Seq<char>) -> Seq<Piece> {
    match kind {
        LoweredActionKind::SyntaxCheckC | LoweredActionKind::SyntaxCheckCpp => through(runner, " stamp "@, "checkcmd"@),
        LoweredActionKind::ArchiveStaticLibrary => archiving(runner),
        _ => own(),
    }
}

/// The file has the rule of this kind.
pub(super) open spec fn has_rule(kind: LoweredActionKind, assembles: bool, modules: bool) -> bool {
    &&& kind is Assemble ==> assembles
    &&& kind is ScanCpp || kind is CollateModules ==> modules
}

proof fn lemma_rule_of(
    kind: LoweredActionKind, dialect: Dialect, assembles: bool, modules: bool, by_line: bool, runner: Seq<char>,
)
    requires has_rule(kind, assembles, modules),
    ensures ({
        let read = table(every(dialect, assembles, modules, by_line, runner));
        command_table(read).dom().contains(rule_text(kind))
            && command_table(read)[rule_text(kind)] == units_of(command_for(kind, runner))
    }),
{
    let all = every(dialect, assembles, modules, by_line, runner);
    lemma_distinct(dialect, assembles, modules, by_line, runner);
    let a = if assembles { 1int } else { 0int };
    let m = if modules { 2int } else { 0int };
    let at = match kind {
        LoweredActionKind::CompileC => 0,
        LoweredActionKind::CompileCpp => 1,
        LoweredActionKind::SyntaxCheckC => 2,
        LoweredActionKind::SyntaxCheckCpp => 3,
        LoweredActionKind::Assemble => 4,
        LoweredActionKind::ScanCpp => 4 + a,
        LoweredActionKind::CollateModules => 5 + a,
        LoweredActionKind::ArchiveStaticLibrary => 4 + a + m,
        LoweredActionKind::LinkExecutable => 5 + a + m,
    };
    let lines = match kind {
        LoweredActionKind::CollateModules => seq![set("restat"@, seq![Piece::Text("1"@)])],
        LoweredActionKind::ArchiveStaticLibrary | LoweredActionKind::LinkExecutable => if by_line { input_lines() } else { seq![] },
        LoweredActionKind::Assemble if dialect is Msvc => seq![],
        _ => deps(dialect),
    };
    assert(all[at] == rule(rule_text(kind), command_for(kind, runner), lines));
    lemma_one_command(rule_text(kind), command_for(kind, runner), lines);
    lemma_command_table(all, at);
}

/// What Ninja runs for an edge of `kind` whose own command is `command`,
/// with `output` as its spelling of `$out`.
pub(super) open spec fn runs(
    kind: LoweredActionKind, runner: Seq<char>, output: Seq<char>, command: Seq<char>,
) -> Seq<char> {
    match kind {
        LoweredActionKind::SyntaxCheckC | LoweredActionKind::SyntaxCheckCpp => runner + " stamp "@ + output + " -- "@ + command,
        LoweredActionKind::ArchiveStaticLibrary => runner + " recreate "@ + output + " -- "@ + command,
        _ => command,
    }
}

pub(super) proof fn lemma_section_taken(
    text: Seq<char>, dialect: Dialect, assembles: bool, modules: bool, by_line: bool, runner: Seq<char>,
)
    requires section(text, dialect, assembles, modules, by_line, runner),
    ensures
        distinct(every(dialect, assembles, modules, by_line, runner)),
        all_accepted(every(dialect, assembles, modules, by_line, runner)),
{
    hide(distinct);
    hide(all_accepted);
    hide(every);
}

pub(super) open spec fn binds_command(bindings: Seq<(Variable, String)>) -> bool {
    bindings.filter(|b: (Variable, String)| b.0 is Command).len() > 0
}

/// The variables an edge's command sees: its own, with `$out` set by
/// Ninja.
pub(super) open spec fn with_output(local: Env, output: Seq<char>) -> Env {
    |key: Seq<char>| if key == "out"@ { output } else { local(key) }
}

/// Ninja, with `output` for its `$out`, looks up the command of this
/// edge and expands it to the last command bound, run through Cabin
/// where its kind asks for that.
pub(super) open spec fn edge_runs(
    edge: LoweredAction, bindings: Seq<(Variable, String)>, read: Seq<(Seq<char>, Seq<(Seq<char>, Seq<Unit>)>)>,
    runner: Seq<char>, file: Env, output: Seq<char>,
) -> bool {
    let s = statement_of(edge, bindings);
    let env = with_output(edge_env(s.bindings, file), output);
    let command = bindings.filter(|b: (Variable, String)| b.0 is Command).last().1@;
    let expected = runs(edge.kind, runner, output, command);
    match lookup_command(s, command_table(read), file) {
        Some(CommandSource::Edge(text)) => text == expected,
        Some(CommandSource::Rule(units)) => eval(units, env) == expected,
        None => false,
    }
}

/// Theorem: that holds under the file's rules for an edge that binds a
/// command and whose kind has a rule.
pub(super) proof fn lemma_edge_runs(
    edge: LoweredAction, bindings: Seq<(Variable, String)>, dialect: Dialect, assembles: bool, modules: bool, by_line: bool,
    runner: Seq<char>, file: Env, output: Seq<char>,
)
    requires
        has_rule(edge.kind, assembles, modules),
        command_selected(statement_of(edge, bindings), edge.kind, bindings),
        binds_command(bindings),
    ensures
        edge_runs(edge, bindings, table(every(dialect, assembles, modules, by_line, runner)), runner, file, output),
{
    let s = statement_of(edge, bindings);
    let local = edge_env(s.bindings, file);
    let env = with_output(local, output);
    let table = command_table(table(every(dialect, assembles, modules, by_line, runner)));
    let pieces = command_for(edge.kind, runner);
    lemma_rule_of(edge.kind, dialect, assembles, modules, by_line, runner);
    assert(s.line.rule == rule_text(edge.kind));
    let source = lookup_command(s, table, file);
    lemma_pieces_eval(pieces, env);
    reveal_strlit("out"); reveal_strlit("checkcmd"); reveal_strlit("archivecmd");
    reveal_with_fuel(value_of, 6);
    match edge.kind {
        LoweredActionKind::SyntaxCheckC | LoweredActionKind::SyntaxCheckCpp => {
            assert(value_of(pieces, env) =~= runner + " stamp "@ + output + " -- "@ + local("checkcmd"@));
        },
        LoweredActionKind::ArchiveStaticLibrary => {
            assert(value_of(pieces, env) =~= runner + " recreate "@ + output + " -- "@ + local("archivecmd"@));
        },
        _ => {},
    }
}

} // verus!
