//! How Ninja reads compile rules and the check and archive commands.
//! Unlike an edge binding, a rule binding keeps its variable references.

use super::*;
use crate::escape::{
    after, esc, has_bad, lemma_eval_add, lemma_eval_one, lemma_eval_units, lemma_read_ends,
    lemma_reads_back, pipe_name, units,
};
use crate::lexer_model::*;
use crate::manifest_model::{
    Token, assign, read_bindings, read_header, read_ident, read_let, token,
};
use crate::statement::{
    header, is_name, lemma_eat_space, lemma_read_assignment, lemma_read_ident,
    lemma_read_no_bindings, lemma_run_name, lemma_token_indent, lemma_token_newline,
};

verus! {

type Bindings = Seq<(Seq<char>, Seq<Unit>)>;
type Rule = (Seq<char>, Bindings);
type Env = spec_fn(Seq<char>) -> Seq<char>;

/// The form of ParseRule emitted here, through the following blank line
/// (Ninja 1.10.0 and 1.13.2, src/manifest_parser.cc). The caller checks
/// the names, reserved keys, required command and absence of duplicates
/// by demanding the exact two declarations in a fresh file.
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

spec fn line(key: Seq<char>, rhs: Seq<char>) -> Seq<char> {
    seq![' ', ' '] + key + seq![' ', '=', ' '] + rhs + seq!['\n']
}

proof fn lemma_prepend(
    key: Seq<char>, rhs: Seq<char>, value: Seq<Unit>, tail: Seq<char>, more: Bindings, rest: Seq<char>,
)
    requires
        is_name(key),
        (rhs == seq!['$'] + key && value == seq![Unit::Var(key)]
            && forall|i: int| 0 <= i < key.len() ==> is_name_char(#[trigger] key[i], false))
        || (!has_bad(rhs) && esc(rhs, false) == rhs && value == units(rhs, false)),
        read_bindings(tail + rest) == Some((more, tail.len())),
    ensures
        read_bindings(line(key, rhs) + tail + rest) == Some((
            seq![(key, value)] + more, line(key, rhs).len() + tail.len(),
        )),
{
    hide(token);
    hide(read);
    hide(esc);
    hide(units);
    let behind = tail + rest;
    let end = seq!['\n'] + behind;
    if !has_bad(rhs) && esc(rhs, false) == rhs && value == units(rhs, false) {
        lemma_reads_back(rhs, false);
        lemma_read_ends(rhs, rhs, false, end);
    } else {
        lemma_reference(key, end);
    }
    lemma_read_assignment(key, rhs, value, behind);
    let suffix = seq![' ', '=', ' '] + rhs + end;
    lemma_token_indent(key, suffix);
    let input = line(key, rhs) + tail + rest;
    assert(input =~= seq![' ', ' '] + (key + suffix));
    assert(input.skip(2) =~= key + seq![' ', '=', ' '] + rhs + seq!['\n'] + behind);
    assert(input.skip(line(key, rhs).len() as int) =~= behind);
}

proof fn lemma_key(key: Seq<char>)
    requires
        key == "command"@ || key == "depfile"@ || key == "deps"@
            || key == "msvc_deps_prefix"@ || key == "description"@
            || key == "c_compile"@ || key == "cxx_compile"@
            || key == "out"@ || key == "checkcmd"@ || key == "archivecmd"@,
    ensures
        is_name(key),
        forall|i: int| 0 <= i < key.len() ==> is_name_char(#[trigger] key[i], false),
{
    reveal_strlit("command");
    reveal_strlit("depfile");
    reveal_strlit("out");
    reveal_strlit("checkcmd");
    reveal_strlit("archivecmd");
    reveal_strlit("deps");
    reveal_strlit("msvc_deps_prefix");
    reveal_strlit("description");
    reveal_strlit("c_compile");
    reveal_strlit("cxx_compile");
    assert forall|i: int| 0 <= i < key.len() implies is_name_char(#[trigger] key[i], false) by {}
}

/// A value without `$` or a leading space is its own spelling.
proof fn lemma_plain(s: Seq<char>)
    requires
        forall|i: int| 0 <= i < s.len() ==> (#[trigger] s[i]) != '$',
        s.len() > 0 ==> s[0] != ' ',
    ensures
        esc(s, false) == s,
    decreases s.len(),
{
    if s.len() > 0 {
        lemma_plain(s.drop_last());
    }
    assert(esc(s, false) =~= s);
}

proof fn lemma_literal(s: Seq<char>)
    requires
        s == "gcc"@ || s == "msvc"@ || s == "Note: including file:"@
            || s == "stamp "@ || s == "recreate "@ || s == "-- "@,
    ensures
        !has_bad(s),
        esc(s, false) == s,
{
    reveal_strlit("gcc");
    reveal_strlit("msvc");
    reveal_strlit("Note: including file:");
    reveal_strlit("stamp ");
    reveal_strlit("recreate ");
    reveal_strlit("-- ");
    lemma_plain(s);
}

spec fn body(mode: NinjaDeps) -> Seq<char> {
    "  command = $command\n"@ + deps_text(mode) + "  description = $description\n"@
}

proof fn lemma_body(mode: NinjaDeps, rest: Seq<char>)
    requires
        supported(mode),
        rest.len() > 0, rest[0] == '\n',
    ensures
        read_bindings(body(mode) + rest) == Some((bindings(mode), body(mode).len())),
{
    hide(read_bindings);
    hide(esc);
    hide(units);
    reveal_strlit("  command = $command\n");
    reveal_strlit("  description = $description\n");
    reveal_strlit("command");
    reveal_strlit("description");
    let c = "command"@;
    let d = "description"@;
    let deps = "deps"@;
    lemma_key(c);
    lemma_key(d);
    lemma_key(deps);
    lemma_read_no_bindings(rest);
    let desc = line(d, seq!['$'] + d);
    let end = seq![(d, seq![Unit::Var(d)])];
    lemma_prepend(d, seq!['$'] + d, seq![Unit::Var(d)], seq![], seq![], rest);
    assert(desc + Seq::<char>::empty() =~= desc);
    assert(end + Seq::<(Seq<char>, Seq<Unit>)>::empty() =~= end);
    assert("  description = $description\n"@ =~= desc);
    assert("  command = $command\n"@ =~= line(c, seq!['$'] + c));
    let tail = deps_text(mode) + desc;
    assert(body(mode) =~= line(c, seq!['$'] + c) + tail);
    reveal_strlit("deps");
    let (a, x, first, b, y) = match mode {
        NinjaDeps::Gcc => {
            let key = "depfile"@;
            lemma_key(key);
            lemma_literal("gcc"@);
            (key, seq!['$'] + key, seq![Unit::Var(key)], deps, "gcc"@)
        },
        NinjaDeps::Msvc { prefix } => {
            lemma_key("msvc_deps_prefix"@);
            lemma_literal("msvc"@);
            lemma_literal(prefix@);
            (deps, "msvc"@, units("msvc"@, false), "msvc_deps_prefix"@, prefix@)
        },
    };
    let second = units(y, false);
    let last = line(b, y) + desc;
    let two = seq![(b, second)] + end;
    let three = seq![(a, first)] + two;
    assert(tail =~= line(a, x) + last) by {
        reveal_strlit("  depfile = $depfile\n  deps = gcc\n");
        reveal_strlit("  deps = msvc\n  msvc_deps_prefix = ");
        reveal_strlit("depfile");
        reveal_strlit("msvc_deps_prefix");
        reveal_strlit("gcc");
        reveal_strlit("msvc");
    }
    lemma_prepend(b, y, second, desc, end, rest);
    lemma_prepend(a, x, first, last, two, rest);
    lemma_prepend(c, seq!['$'] + c, seq![Unit::Var(c)], tail, three, rest);
    assert(bindings(mode) =~= seq![(c, seq![Unit::Var(c)])] + three);
}

spec fn definition(name: Seq<char>, mode: NinjaDeps) -> Seq<char> {
    "rule "@ + name + seq!['\n'] + body(mode) + seq!['\n']
}

proof fn lemma_rule(name: Seq<char>, mode: NinjaDeps, rest: Seq<char>)
    requires
        name == "c_compile"@ || name == "cxx_compile"@,
        supported(mode),
    ensures
        read_rule(definition(name, mode) + rest) == Some(((name, bindings(mode)), rest)),
{
    hide(read_bindings);
    hide(read_ident);
    hide(token);
    lemma_key(name);
    let n = "rule "@.len() as int;
    let line_end = n + name.len();
    let after = seq!['\n'] + rest;
    let lines = body(mode) + after;
    let tail = seq!['\n'] + lines;
    let input = definition(name, mode) + rest;
    assert(input.take(n) =~= "rule "@);
    assert(input.skip(n) =~= name + tail);
    lemma_read_ident(name, tail);
    assert(eat_whitespace(tail) == 0);
    lemma_token_newline(lines);
    lemma_body(mode, after);
    lemma_token_newline(rest);
    assert(input.skip(line_end) =~= tail);
    assert(input.skip(line_end + 1) =~= lines);
    assert(input.skip(line_end + 1 + body(mode).len()) =~= after);
    assert(input.skip(line_end + 2 + body(mode).len()) =~= rest);
}

pub(super) proof fn lemma_preamble(h: Seq<char>, modules: bool, mode: NinjaDeps, text: Seq<char>)
    requires
        header(h, modules),
        supported(mode),
        text == h + "rule c_compile\n"@ + "  command = $command\n"@ + deps_text(mode)
            + "  description = $description\n\n"@ + "rule cxx_compile\n"@
            + "  command = $command\n"@ + deps_text(mode) + "  description = $description\n\n"@,
    ensures
        preamble(text, modules, mode),
{
    hide(read_header);
    hide(read_rule);
    reveal_strlit("rule c_compile\n");
    reveal_strlit("rule cxx_compile\n");
    reveal_strlit("rule ");
    reveal_strlit("c_compile");
    reveal_strlit("cxx_compile");
    reveal_strlit("  description = $description\n\n");
    reveal_strlit("  description = $description\n");
    let c = "c_compile"@;
    let cxx = "cxx_compile"@;
    let version = if modules { "1.11"@ } else { "1.10"@ };
    assert("rule c_compile\n"@ =~= "rule "@ + c + seq!['\n']);
    assert("rule cxx_compile\n"@ =~= "rule "@ + cxx + seq!['\n']);
    assert("  description = $description\n\n"@ =~= "  description = $description\n"@ + seq!['\n']);
    assert(text =~= h + definition(c, mode) + definition(cxx, mode));
    assert forall|rest: Seq<char>, file: Env| #[trigger] read_preamble(text + rest, file) == Some((
        version, assign(assign(file, "ninja_required_version"@, version), pipe_name(), seq!['|']),
        (c, bindings(mode)), (cxx, bindings(mode)), rest,
    )) by {
        let second = definition(cxx, mode) + rest;
        let first = definition(c, mode) + second;
        assert(text + rest =~= h + first);
        assert((text + rest).skip(h.len() as int) =~= first);
        lemma_rule(c, mode, second);
        lemma_rule(cxx, mode, rest);
    }
}

/// Each rule keeps its references until expansion. The caller supplies
/// the spelling of $out and the effective per-edge command in the same
/// environment. A quoted runner token is nonempty, even for an empty word.
pub(super) open spec fn commands(
    runner: Seq<char>, dialect: Dialect, check: Seq<char>, archive: Seq<char>,
) -> bool {
    &&& expands(check, |env: Env|
        runner + " stamp "@ + env("out"@) + " -- "@ + env("checkcmd"@))
    &&& expands(archive, |env: Env| if dialect == Dialect::GnuLike {
        runner + " recreate "@ + env("out"@) + " -- "@ + env("archivecmd"@)
    } else {
        env("archivecmd"@)
    })
}

pub(super) open spec fn expands(text: Seq<char>, expected: spec_fn(Env) -> Seq<char>) -> bool {
    forall|rest: Seq<char>| {
        let parsed = #[trigger] read_let("command = "@ + text + seq!['\n'] + rest);
        match parsed {
            Some((key, parts, n)) => key == "command"@ && n == "command = "@.len() + text.len() + 1
                && forall|env: Env| #[trigger] eval(parts, env) == expected(env),
            None => false,
        }
    }
}

proof fn lemma_expands(text: Seq<char>, parts: Seq<Unit>, expected: spec_fn(Env) -> Seq<char>)
    requires
        forall|rest: Seq<char>| {
            &&& #[trigger] eat_whitespace(seq![' '] + (text + (seq!['\n'] + rest))) == 1
            &&& #[trigger] read(text + (seq!['\n'] + rest), false)
                == (Read::Done { units: parts, consumed: text.len() + 1 })
        },
        forall|env: Env| #[trigger] eval(parts, env) == expected(env),
    ensures
        expands(text, expected),
{
    hide(read);
    reveal_strlit("command = ");
    reveal_strlit("command");
    lemma_key("command"@);
    assert("command = "@ =~= "command"@ + seq![' ', '=', ' ']);
    assert forall|rest: Seq<char>|
        #[trigger] read_let("command = "@ + text + seq!['\n'] + rest)
            == Some(("command"@, parts, "command = "@.len() + text.len() + 1)) by {
        lemma_read_assignment("command"@, text, parts, rest);
    }
}

spec fn spaced(s: Seq<char>) -> Seq<Unit> {
    seq![Unit::Lit(' ')] + units(s, false)
}

/// The first space is inside the value, past the whitespace skip after '='.
proof fn lemma_spaced(s: Seq<char>, rest: Seq<char>)
    requires
        s == "stamp "@ || s == "recreate "@ || s == "-- "@,
    ensures
        read(seq![' '] + s + rest, false) == after(spaced(s), s.len() + 1, read(rest, false)),
{
    lemma_literal(s);
    lemma_reads_back(s, false);
    let text = seq![' '] + s + rest;
    assert(text.skip(1) =~= s + rest);
    assert(read(s + rest, false) == after(units(s, false), s.len(), read(rest, false)));
    if let Read::Done { units: tail, .. } = read(rest, false) {
        assert(seq![Unit::Lit(' ')] + (units(s, false) + tail) =~= spaced(s) + tail);
    }
}

proof fn lemma_eval_spaced(s: Seq<char>, env: Env)
    ensures
        eval(spaced(s), env) == seq![' '] + s,
{
    lemma_eval_one(Unit::Lit(' '), env);
    lemma_eval_units(s, false, env);
    lemma_eval_add(seq![Unit::Lit(' ')], units(s, false), env);
}

proof fn lemma_wrapped(runner: Seq<char>, verb: Seq<char>, payload: Seq<char>)
    requires
        runner.len() > 0, !has_bad(runner),
        verb == "stamp "@ || verb == "recreate "@,
        payload == "checkcmd"@ || payload == "archivecmd"@,
    ensures
        expands(
            esc(runner, false) + seq![' '] + verb + "$out -- $"@ + payload,
            |env: Env| runner + seq![' '] + verb + env("out"@) + " -- "@ + env(payload),
        ),
{
    hide(esc);
    hide(units);
    hide(read);
    hide(eval);
    reveal_strlit("$out -- $");
    reveal_strlit("out");
    reveal_strlit(" -- ");
    reveal_strlit("-- ");
    let text = esc(runner, false) + seq![' '] + verb + "$out -- $"@ + payload;
    let out = seq![Unit::Var("out"@)];
    let cmd = seq![Unit::Var(payload)];
    let a = units(runner, false) + spaced(verb);
    let parts = a + out + spaced("-- "@) + cmd;
    lemma_key(payload);
    lemma_key("out"@);
    lemma_reads_back(runner, false);
    assert("$out -- $"@ =~= seq!['$'] + "out"@ + seq![' '] + "-- "@ + seq!['$']);
    assert forall|rest: Seq<char>| {
        &&& #[trigger] eat_whitespace(seq![' '] + (text + (seq!['\n'] + rest))) == 1
        &&& #[trigger] read(text + (seq!['\n'] + rest), false)
            == (Read::Done { units: parts, consumed: text.len() + 1 })
    } by {
        let end = seq!['\n'] + rest;
        let last = seq!['$'] + payload + end;
        let sep = seq![' '] + "-- "@ + last;
        let args = seq!['$'] + "out"@ + sep;
        let tail = seq![' '] + verb + args;
        lemma_reference(payload, end);
        lemma_spaced("-- "@, last);
        lemma_reference("out"@, sep);
        lemma_spaced(verb, args);
        assert(text + end =~= esc(runner, false) + tail);
        lemma_eat_space(text + end);
        assert(parts =~= units(runner, false) + (spaced(verb) + (out + (spaced("-- "@) + cmd))));
    }
    assert forall|env: Env| #[trigger] eval(parts, env)
        == runner + seq![' '] + verb + env("out"@) + " -- "@ + env(payload) by {
        lemma_eval_spaced(verb, env);
        lemma_eval_spaced("-- "@, env);
        lemma_eval_one(Unit::Var("out"@), env);
        lemma_eval_one(Unit::Var(payload), env);
        lemma_eval_add(units(runner, false), spaced(verb), env);
        lemma_eval_add(a, out, env);
        lemma_eval_add(a + out, spaced("-- "@), env);
        lemma_eval_add(a + out + spaced("-- "@), cmd, env);
        assert(" -- "@ =~= seq![' '] + "-- "@);
        assert(runner + (seq![' '] + verb) =~= runner + seq![' '] + verb);
    }
    lemma_expands(text, parts, |env: Env|
        runner + seq![' '] + verb + env("out"@) + " -- "@ + env(payload));
}

pub(super) proof fn lemma_commands(
    runner: Seq<char>, dialect: Dialect, check: Seq<char>, archive: Seq<char>,
)
    requires
        runner.len() > 0, !has_bad(runner),
        check == esc(runner, false) + " stamp $out -- $checkcmd"@,
        archive == if dialect == Dialect::GnuLike {
            esc(runner, false) + " recreate $out -- $archivecmd"@
        } else {
            "$archivecmd"@
        },
    ensures
        commands(runner, dialect, check, archive),
{
    hide(esc);
    hide(read);
    reveal_strlit(" stamp $out -- $checkcmd");
    reveal_strlit(" recreate $out -- $archivecmd");
    reveal_strlit(" stamp ");
    reveal_strlit(" recreate ");
    reveal_strlit("stamp ");
    reveal_strlit("recreate ");
    reveal_strlit("$out -- $");
    reveal_strlit("checkcmd");
    reveal_strlit("archivecmd");
    reveal_strlit("$archivecmd");
    let head = esc(runner, false);
    assert(check =~= head + seq![' '] + "stamp "@ + "$out -- $"@ + "checkcmd"@);
    assert(runner + " stamp "@ =~= runner + seq![' '] + "stamp "@);
    lemma_wrapped(runner, "stamp "@, "checkcmd"@);
    if dialect == Dialect::GnuLike {
        assert(archive =~= head + seq![' '] + "recreate "@ + "$out -- $"@ + "archivecmd"@);
        assert(runner + " recreate "@ =~= runner + seq![' '] + "recreate "@);
        lemma_wrapped(runner, "recreate "@, "archivecmd"@);
    } else {
        lemma_key("archivecmd"@);
        assert(archive =~= seq!['$'] + "archivecmd"@);
        let parts = seq![Unit::Var("archivecmd"@)];
        assert forall|rest: Seq<char>| {
            &&& #[trigger] eat_whitespace(seq![' '] + (archive + (seq!['\n'] + rest))) == 1
            &&& #[trigger] read(archive + (seq!['\n'] + rest), false)
                == (Read::Done { units: parts, consumed: archive.len() + 1 })
        } by {
            lemma_reference("archivecmd"@, seq!['\n'] + rest);
        }
        assert forall|env: Env| #[trigger] eval(parts, env) == env("archivecmd"@) by {
            lemma_eval_one(Unit::Var("archivecmd"@), env);
        }
        lemma_expands(archive, parts, |env: Env| env("archivecmd"@));
    }
}

} // verus!
