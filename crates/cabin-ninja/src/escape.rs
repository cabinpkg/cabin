//! The spellings of a path and of a variable's value in Ninja syntax,
//! with Verus proofs that Ninja's lexer (modeled in
//! `crate::lexer_model`) reads each spelling back as the text it was
//! made from.

use vstd::prelude::*;

use crate::error::NinjaError;
#[cfg(verus_only)]
use crate::lexer_model::*;
use crate::trusted::{dyndep_path_has_pipe, path_unrepresentable, value_unrepresentable};

verus! {

// Specifications.

/// The characters no spelling can stand for: a newline ends the
/// statement, a carriage return that does not precede a newline is a
/// lexing error, and a NUL is read as the end of the file.
pub open spec fn bad(c: char) -> bool {
    c == '\n' || c == '\r' || c == '\0'
}

pub open spec fn has_bad(s: Seq<char>) -> bool {
    exists|i: int| 0 <= i < s.len() && bad(#[trigger] s[i])
}

pub open spec fn has_pipe(s: Seq<char>) -> bool {
    exists|i: int| 0 <= i < s.len() && (#[trigger] s[i]) == '|'
}

/// The characters after which a path ends: what the writer puts after
/// one.
pub open spec fn delimiter(c: char) -> bool {
    c == ' ' || c == '\n' || c == ':' || c == '|'
}

/// The name of the variable `build.ninja` binds to `|`.
pub open spec fn pipe_name() -> Seq<char> {
    seq!['p', 'i', 'p', 'e']
}

pub open spec fn esc_path_char(c: char) -> Seq<char> {
    if c == ' ' {
        seq!['$', ' ']
    } else if c == ':' {
        seq!['$', ':']
    } else if c == '$' {
        seq!['$', '$']
    } else if c == '|' {
        seq!['$', '{', 'p', 'i', 'p', 'e', '}']
    } else {
        seq![c]
    }
}

pub open spec fn esc_path(s: Seq<char>) -> Seq<char>
    decreases s.len(),
{
    if s.len() == 0 {
        seq![]
    } else {
        esc_path_char(s[0]) + esc_path(s.skip(1))
    }
}

/// A value's leading space is the one a reader skips, so it is spelled
/// `$ `; a space anywhere else is text.
pub open spec fn esc_value_char(c: char, first: bool) -> Seq<char> {
    if c == '$' {
        seq!['$', '$']
    } else if c == ' ' && first {
        seq!['$', ' ']
    } else {
        seq![c]
    }
}

pub open spec fn esc_value_from(s: Seq<char>, first: bool) -> Seq<char>
    decreases s.len(),
{
    if s.len() == 0 {
        seq![]
    } else {
        esc_value_char(s[0], first) + esc_value_from(s.skip(1), false)
    }
}

pub open spec fn esc_value(s: Seq<char>) -> Seq<char> {
    esc_value_from(s, true)
}

/// The pieces of `s` as a path: each character is text but `|`, which
/// is a reference to `pipe`.
pub open spec fn path_units(s: Seq<char>) -> Seq<Unit>
    decreases s.len(),
{
    if s.len() == 0 {
        seq![]
    } else {
        seq![if s[0] == '|' { Unit::Var(pipe_name()) } else { Unit::Lit(s[0]) }] + path_units(
            s.skip(1),
        )
    }
}

/// The pieces of `s` as text only.
pub open spec fn lit_units(s: Seq<char>) -> Seq<Unit>
    decreases s.len(),
{
    if s.len() == 0 {
        seq![]
    } else {
        seq![Unit::Lit(s[0])] + lit_units(s.skip(1))
    }
}

pub open spec fn all_lit(units: Seq<Unit>) -> bool {
    forall|i: int| 0 <= i < units.len() ==> units[i] is Lit
}

/// What the path theorem says of `out`, the spelling of `s`: read as a
/// path in front of any character that ends one, it consumes `out` and
/// no more (the whitespace skip before a path stops at its start), and
/// its pieces stand for `s` in every environment that binds `pipe` to
/// `|`.  This is the lexer alone: Ninja's parser takes an empty path as
/// the end of a list.
pub open spec fn path_reads_back(out: Seq<char>, s: Seq<char>) -> bool {
    &&& forall|rest: Seq<char>|
        #![trigger eat_whitespace(out + rest)]
        s.len() > 0 ==> eat_whitespace(out + rest) == 0
    &&& forall|rest: Seq<char>|
        #![trigger read(out + rest, true)]
        rest.len() > 0 && delimiter(rest[0]) ==> read(out + rest, true) == Read::Done {
            units: path_units(s),
            consumed: out.len(),
        }
    &&& forall|env: spec_fn(Seq<char>) -> Seq<char>|
        #![trigger eval(path_units(s), env)]
        env(pipe_name()) == seq!['|'] ==> eval(path_units(s), env) == s
}

/// What the dyndep theorem says of `out`: the same, with no reference to
/// a variable at all.
pub open spec fn dyndep_reads_back(out: Seq<char>, s: Seq<char>) -> bool {
    &&& forall|rest: Seq<char>|
        #![trigger eat_whitespace(out + rest)]
        s.len() > 0 ==> eat_whitespace(out + rest) == 0
    &&& forall|rest: Seq<char>|
        #![trigger read(out + rest, true)]
        rest.len() > 0 && delimiter(rest[0]) ==> read(out + rest, true) == Read::Done {
            units: lit_units(s),
            consumed: out.len(),
        }
    &&& all_lit(lit_units(s))
    &&& forall|env: spec_fn(Seq<char>) -> Seq<char>|
        #![trigger eval(lit_units(s), env)]
        eval(lit_units(s), env) == s
}

/// What reading gives once `n` characters that stand for `units` are
/// read and `rest` is what reading goes on to give.
pub open spec fn after(units: Seq<Unit>, n: nat, rest: Read) -> Read {
    match rest {
        Read::Done { units: more, consumed } => Read::Done {
            units: units + more,
            consumed: n + consumed,
        },
        Read::Fail => Read::Fail,
    }
}

/// What the value theorem says of `out`, the spelling of `s`: in front
/// of any text, the whitespace skip before a value stops at the start of
/// a spelling that is not empty, and `out` reads as the text `s`, with
/// no reference to a variable, followed by what that text reads as.  A
/// newline alone ends the value ([`lemma_value_line`]).
pub open spec fn value_reads_back(out: Seq<char>, s: Seq<char>) -> bool {
    &&& forall|rest: Seq<char>|
        #![trigger eat_whitespace(out + rest)]
        eat_whitespace(out + rest) == if s.len() > 0 {
            0
        } else {
            eat_whitespace(rest)
        }
    &&& forall|rest: Seq<char>|
        #![trigger read(out + rest, false)]
        read(out + rest, false) == after(lit_units(s), out.len(), read(rest, false))
    &&& all_lit(lit_units(s))
    &&& forall|env: spec_fn(Seq<char>) -> Seq<char>|
        #![trigger eval(lit_units(s), env)]
        eval(lit_units(s), env) == s
}

// Lemmas.

proof fn lemma_esc_path_push(s: Seq<char>, c: char)
    ensures
        esc_path(s.push(c)) == esc_path(s) + esc_path_char(c),
    decreases s.len(),
{
    let t = s.push(c);
    if s.len() == 0 {
        assert(s =~= Seq::<char>::empty());
        assert(t =~= seq![c]);
        assert(t.skip(1) =~= Seq::<char>::empty());
        assert(esc_path(s) == Seq::<char>::empty());
        assert(esc_path(t) == esc_path_char(c) + esc_path(t.skip(1)));
        assert(esc_path_char(c) + seq![] =~= esc_path_char(c));
    } else {
        lemma_esc_path_push(s.skip(1), c);
        assert(t[0] == s[0]);
        assert(esc_path(t) == esc_path_char(t[0]) + esc_path(t.skip(1)));
        assert(esc_path(s) == esc_path_char(s[0]) + esc_path(s.skip(1)));
        assert(t.skip(1) =~= s.skip(1).push(c));
        assert(esc_path_char(s[0]) + (esc_path(s.skip(1)) + esc_path_char(c)) =~= (esc_path_char(
            s[0],
        ) + esc_path(s.skip(1))) + esc_path_char(c));
    }
}

proof fn lemma_esc_value_push(s: Seq<char>, first: bool, c: char)
    ensures
        esc_value_from(s.push(c), first) == esc_value_from(s, first) + esc_value_char(
            c,
            first && s.len() == 0,
        ),
    decreases s.len(),
{
    let t = s.push(c);
    if s.len() == 0 {
        assert(s =~= Seq::<char>::empty());
        assert(t =~= seq![c]);
        assert(t.skip(1) =~= Seq::<char>::empty());
        assert(esc_value_from(s, first) == Seq::<char>::empty());
        assert(esc_value_from(t, first) == esc_value_char(c, first) + esc_value_from(t.skip(1), false));
        assert(esc_value_char(c, first) + seq![] =~= esc_value_char(c, first));
    } else {
        lemma_esc_value_push(s.skip(1), false, c);
        assert(t[0] == s[0]);
        assert(esc_value_from(t, first) == esc_value_char(t[0], first) + esc_value_from(t.skip(1), false));
        assert(esc_value_from(s, first) == esc_value_char(s[0], first) + esc_value_from(s.skip(1), false));
        assert(t.skip(1) =~= s.skip(1).push(c));
        assert(esc_value_char(s[0], first) + (esc_value_from(s.skip(1), false) + esc_value_char(
            c,
            false,
        )) =~= (esc_value_char(s[0], first) + esc_value_from(s.skip(1), false)) + esc_value_char(
            c,
            false,
        ));
    }
}

/// A text character is read as itself, wherever it stands.
proof fn lemma_text_step(input: Seq<char>, path: bool)
    requires
        input.len() > 0,
        is_text(input[0]),
    ensures
        step(input, path) == Step::Emit(Unit::Lit(input[0]), 1),
{
}

/// A `$` and the character it escapes are read as that character.
proof fn lemma_escape_step(c: char, tail: Seq<char>)
    requires
        c == ' ' || c == ':' || c == '$',
    ensures
        step(esc_path_char(c) + tail, true) == Step::Emit(Unit::Lit(c), 2),
{
    let input = esc_path_char(c) + tail;
    assert(at(input, 0) == '$');
    assert(at(input, 1) == c);
}

/// `${pipe}` is read as a reference to `pipe`.
proof fn lemma_pipe_step(tail: Seq<char>)
    ensures
        step(esc_path_char('|') + tail, true) == Step::Emit(Unit::Var(pipe_name()), 7),
{
    let input = esc_path_char('|') + tail;
    reveal_with_fuel(run, 6);
    assert(input[0] == '$' && input[1] == '{');
    assert(input[2] == 'p' && input[3] == 'i' && input[4] == 'p' && input[5] == 'e');
    assert(input[6] == '}');
    assert(run(input, 6, |c: char| is_name_char(c, true)) == 0);
    assert(run(input, 2, |c: char| is_name_char(c, true)) == 4);
    assert(input.subrange(2, 6) =~= pipe_name());
}

proof fn lemma_path_read(s: Seq<char>, rest: Seq<char>)
    requires
        !has_bad(s),
        rest.len() > 0,
        delimiter(rest[0]),
    ensures
        read(esc_path(s) + rest, true) == (Read::Done {
            units: path_units(s),
            consumed: esc_path(s).len(),
        }),
    decreases s.len(),
{
    let input = esc_path(s) + rest;
    reveal_with_fuel(read, 2);
    if s.len() == 0 {
        assert(esc_path(s) =~= Seq::<char>::empty());
        assert(input =~= rest);
        assert(at(input, 0) == rest[0]);
    } else {
        let c = s[0];
        let t = s.skip(1);
        assert forall|i: int| 0 <= i < t.len() implies !bad(#[trigger] t[i]) by {
            assert(t[i] == s[i + 1]);
        }
        lemma_path_read(t, rest);
        let tail = esc_path(t) + rest;
        assert(!bad(c));
        assert(esc_path(s) == esc_path_char(c) + esc_path(t));
        assert(input =~= esc_path_char(c) + tail);
        assert(path_units(s) =~= seq![if c == '|' { Unit::Var(pipe_name()) } else { Unit::Lit(c) }]
            + path_units(t));
        if c == ' ' || c == ':' || c == '$' {
            lemma_escape_step(c, tail);
            assert(input.skip(2) =~= tail);
        } else if c == '|' {
            lemma_pipe_step(tail);
            assert(input.skip(7) =~= tail);
        } else {
            assert(esc_path_char(c) =~= seq![c]);
            assert(input =~= seq![c] + tail);
            assert(at(input, 0) == c);
            assert(input.skip(1) =~= tail);
        }
    }
}

proof fn lemma_eval_path_units(s: Seq<char>, env: spec_fn(Seq<char>) -> Seq<char>)
    requires
        env(pipe_name()) == seq!['|'],
    ensures
        eval(path_units(s), env) == s,
    decreases s.len(),
{
    if s.len() > 0 {
        lemma_eval_path_units(s.skip(1), env);
        let units = path_units(s);
        assert(units.skip(1) =~= path_units(s.skip(1)));
        assert(s =~= seq![s[0]] + s.skip(1));
    }
}

proof fn lemma_eval_lit_units(s: Seq<char>, env: spec_fn(Seq<char>) -> Seq<char>)
    ensures
        eval(lit_units(s), env) == s,
    decreases s.len(),
{
    if s.len() > 0 {
        lemma_eval_lit_units(s.skip(1), env);
        let units = lit_units(s);
        assert(units.skip(1) =~= lit_units(s.skip(1)));
        assert(s =~= seq![s[0]] + s.skip(1));
    }
}

proof fn lemma_lit_units_all_lit(s: Seq<char>)
    ensures
        all_lit(lit_units(s)),
    decreases s.len(),
{
    if s.len() > 0 {
        lemma_lit_units_all_lit(s.skip(1));
        let units = lit_units(s);
        assert forall|i: int| 0 <= i < units.len() implies units[i] is Lit by {
            if i > 0 {
                assert(units[i] == lit_units(s.skip(1))[i - 1]);
            }
        }
    }
}

/// The pieces of a path with no `|` are all text.
proof fn lemma_path_units_without_pipe(s: Seq<char>)
    requires
        !has_pipe(s),
    ensures
        path_units(s) == lit_units(s),
    decreases s.len(),
{
    if s.len() > 0 {
        let t = s.skip(1);
        assert forall|i: int| 0 <= i < t.len() implies t[i] != '|' by {
            assert(t[i] == s[i + 1]);
        }
        lemma_path_units_without_pipe(t);
        assert(s[0] != '|');
    }
}

/// The lexer skips nothing in front of a spelled non-empty path: its
/// first character is neither a space nor a `$` that continues a line.
proof fn lemma_path_starts_at_text(s: Seq<char>, rest: Seq<char>)
    requires
        !has_bad(s),
        s.len() > 0,
    ensures
        eat_whitespace(esc_path(s) + rest) == 0,
{
    let c = s[0];
    assert(esc_path(s) =~= esc_path_char(c) + esc_path(s.skip(1)));
    let input = esc_path(s) + rest;
    assert(input =~= esc_path_char(c) + (esc_path(s.skip(1)) + rest));
    reveal_with_fuel(eat_whitespace, 1);
    assert(at(input, 0) != ' ');
    if c == ' ' || c == ':' || c == '$' || c == '|' {
        assert(at(input, 0) == '$');
        assert(at(input, 1) != '\n' && at(input, 1) != '\r');
    } else {
        assert(at(input, 0) == c);
    }
}

/// Theorem (path): the spelling of a path that has no unrepresentable
/// character reads back as the path.
proof fn lemma_path_theorem(s: Seq<char>)
    requires
        !has_bad(s),
    ensures
        path_reads_back(esc_path(s), s),
{
    assert forall|rest: Seq<char>|
        rest.len() > 0 && delimiter(rest[0]) implies #[trigger] read(esc_path(s) + rest, true)
        == (Read::Done { units: path_units(s), consumed: esc_path(s).len() }) by {
        lemma_path_read(s, rest);
    }
    assert forall|rest: Seq<char>| s.len() > 0 implies #[trigger] eat_whitespace(esc_path(s) + rest)
        == 0 by {
        lemma_path_starts_at_text(s, rest);
    }
    assert forall|env: spec_fn(Seq<char>) -> Seq<char>|
        env(pipe_name()) == seq!['|'] implies #[trigger] eval(path_units(s), env) == s by {
        lemma_eval_path_units(s, env);
    }
}

/// Theorem (dyndep): the spelling of a path that has no unrepresentable
/// character and no `|` reads back as the path, with no reference to a
/// variable.
proof fn lemma_dyndep_theorem(s: Seq<char>)
    requires
        !has_bad(s),
        !has_pipe(s),
    ensures
        dyndep_reads_back(esc_path(s), s),
{
    lemma_path_units_without_pipe(s);
    lemma_lit_units_all_lit(s);
    assert forall|rest: Seq<char>|
        rest.len() > 0 && delimiter(rest[0]) implies #[trigger] read(esc_path(s) + rest, true)
        == (Read::Done { units: lit_units(s), consumed: esc_path(s).len() }) by {
        lemma_path_read(s, rest);
    }
    assert forall|rest: Seq<char>| s.len() > 0 implies #[trigger] eat_whitespace(esc_path(s) + rest)
        == 0 by {
        lemma_path_starts_at_text(s, rest);
    }
    assert forall|env: spec_fn(Seq<char>) -> Seq<char>| #[trigger]
        eval(lit_units(s), env) == s by {
        lemma_eval_lit_units(s, env);
    }
}

proof fn lemma_value_read(s: Seq<char>, first: bool, rest: Seq<char>)
    requires
        !has_bad(s),
    ensures
        read(esc_value_from(s, first) + rest, false) == after(
            lit_units(s),
            esc_value_from(s, first).len(),
            read(rest, false),
        ),
    decreases s.len(),
{
    let out = esc_value_from(s, first);
    let line = out + rest;
    reveal_with_fuel(read, 2);
    if s.len() == 0 {
        assert(out =~= Seq::<char>::empty());
        assert(line =~= rest);
        if let Read::Done { units, consumed } = read(rest, false) {
            assert(lit_units(s) + units =~= units);
        }
    } else {
        let c = s[0];
        let t = s.skip(1);
        assert forall|i: int| 0 <= i < t.len() implies !bad(#[trigger] t[i]) by {
            assert(t[i] == s[i + 1]);
        }
        lemma_value_read(t, false, rest);
        let tail = esc_value_from(t, false) + rest;
        assert(!bad(c));
        assert(out == esc_value_char(c, first) + esc_value_from(t, false));
        assert(line =~= esc_value_char(c, first) + tail);
        assert(lit_units(s) =~= seq![Unit::Lit(c)] + lit_units(t));
        if c == '$' || (c == ' ' && first) {
            assert(at(line, 0) == '$');
            assert(at(line, 1) == c);
            assert(line.skip(2) =~= tail);
        } else {
            assert(esc_value_char(c, first) =~= seq![c]);
            assert(at(line, 0) == c);
            assert(line.skip(1) =~= tail);
        }
        if let Read::Done { units, consumed } = read(rest, false) {
            assert(seq![Unit::Lit(c)] + (lit_units(t) + units) =~= lit_units(s) + units);
        }
    }
}

/// The lexer skips nothing of a spelled value: it does not start with
/// a space, and its `$` is not a line continuation.
proof fn lemma_value_starts_at_text(s: Seq<char>, rest: Seq<char>)
    requires
        !has_bad(s),
        s.len() > 0,
    ensures
        eat_whitespace(esc_value(s) + rest) == 0,
{
    let c = s[0];
    let input = esc_value(s) + rest;
    assert(!bad(c));
    assert(esc_value(s) =~= esc_value_char(c, true) + esc_value_from(s.skip(1), false));
    assert(input =~= esc_value_char(c, true) + (esc_value_from(s.skip(1), false) + rest));
    if c == '$' || c == ' ' {
        assert(at(input, 0) == '$');
        assert(at(input, 1) == c);
    } else {
        assert(at(input, 0) == c);
    }
}

/// Theorem (value): the spelling of a value that has no unrepresentable
/// character reads back as the value, whatever follows it.
proof fn lemma_value_theorem(s: Seq<char>)
    requires
        !has_bad(s),
    ensures
        value_reads_back(esc_value(s), s),
{
    assert forall|rest: Seq<char>| #[trigger]
        eat_whitespace(esc_value(s) + rest) == if s.len() > 0 {
            0
        } else {
            eat_whitespace(rest)
        } by {
        if s.len() > 0 {
            lemma_value_starts_at_text(s, rest);
        } else {
            assert(esc_value(s) + rest =~= rest);
        }
    }
    assert forall|rest: Seq<char>| #[trigger]
        read(esc_value(s) + rest, false) == after(
            lit_units(s),
            esc_value(s).len(),
            read(rest, false),
        ) by {
        lemma_value_read(s, true, rest);
    }
    lemma_lit_units_all_lit(s);
    assert forall|env: spec_fn(Seq<char>) -> Seq<char>| #[trigger]
        eval(lit_units(s), env) == s by {
        lemma_eval_lit_units(s, env);
    }
}

/// The line `key = value` ends at its newline: after the one space the
/// writer puts behind `=`, the lexer skips nothing more, and the
/// spelling and its newline read as the text `s`.
proof fn lemma_value_line(out: Seq<char>, s: Seq<char>)
    requires
        value_reads_back(out, s),
    ensures
        eat_whitespace(seq![' '] + (out + seq!['\n'])) == 1,
        read(out + seq!['\n'], false) == (Read::Done {
            units: lit_units(s),
            consumed: out.len() + 1,
        }),
{
    let end = seq!['\n'];
    let line = out + end;
    assert(read(end, false) == Read::Done { units: seq![], consumed: 1 });
    assert(lit_units(s) + Seq::<Unit>::empty() =~= lit_units(s));
    assert(read(line, false) == after(lit_units(s), out.len(), read(end, false)));
    assert((seq![' '] + line).skip(1) =~= line);
    assert(eat_whitespace(end) == 0);
    assert(eat_whitespace(line) == 0);
}

// The converse: nothing else can be spelled.

/// A piece that is text is not a character `avoid` names.
pub open spec fn avoids(unit: Unit, avoid: spec_fn(char) -> bool) -> bool {
    match unit {
        Unit::Lit(c) => !avoid(c),
        Unit::Var(_) => true,
    }
}

pub open spec fn all_avoid(units: Seq<Unit>, avoid: spec_fn(char) -> bool) -> bool {
    forall|i: int| 0 <= i < units.len() ==> #[trigger] avoids(units[i], avoid)
}

/// Whatever the lexer reads, a text piece is none of the unrepresentable
/// characters, and in a path is not `|` either: `avoid` names only such
/// characters.
proof fn lemma_read_avoids(input: Seq<char>, path: bool, avoid: spec_fn(char) -> bool)
    requires
        forall|c: char| #[trigger] avoid(c) ==> bad(c) || (path && c == '|'),
    ensures
        read(input, path) is Done ==> all_avoid(read(input, path)->Done_units, avoid),
    decreases input.len(),
{
    reveal_with_fuel(read, 2);
    match step(input, path) {
        Step::Emit(unit, k) => {
            if 0 < k <= input.len() {
                lemma_read_avoids(input.skip(k as int), path, avoid);
                if read(input.skip(k as int), path) is Done {
                    let units = read(input.skip(k as int), path)->Done_units;
                    assert(avoids(unit, avoid));
                    assert forall|i: int| 0 <= i < (seq![unit] + units).len() implies #[trigger] avoids(
                        (seq![unit] + units)[i],
                        avoid,
                    ) by {
                        if i > 0 {
                            assert((seq![unit] + units)[i] == units[i - 1]);
                        }
                    }
                }
            }
        },
        Step::Skip(k) => {
            if 0 < k <= input.len() {
                lemma_read_avoids(input.skip(k as int), path, avoid);
            }
        },
        _ => {},
    }
}

/// The text a read produces has none of the characters `avoid` names when
/// every variable's value has none either.
proof fn lemma_eval_avoids(
    units: Seq<Unit>,
    env: spec_fn(Seq<char>) -> Seq<char>,
    avoid: spec_fn(char) -> bool,
)
    requires
        all_avoid(units, avoid),
        forall|name: Seq<char>, j: int| 0 <= j < env(name).len() ==> !avoid(#[trigger] env(name)[j]),
    ensures
        forall|j: int| 0 <= j < eval(units, env).len() ==> !avoid(eval(units, env)[j]),
    decreases units.len(),
{
    if units.len() > 0 {
        let rest = units.skip(1);
        assert forall|i: int| 0 <= i < rest.len() implies #[trigger] avoids(rest[i], avoid) by {
            assert(rest[i] == units[i + 1]);
        }
        lemma_eval_avoids(rest, env, avoid);
        let head = match units[0] {
            Unit::Lit(c) => seq![c],
            Unit::Var(name) => env(name),
        };
        assert(avoids(units[0], avoid));
        assert(eval(units, env) == head + eval(rest, env));
    }
}

/// Theorem (necessity, path): a text with an unrepresentable character is
/// not what any path reads as, in any environment whose values have none.
proof fn lemma_path_unrepresentable(
    input: Seq<char>,
    s: Seq<char>,
    env: spec_fn(Seq<char>) -> Seq<char>,
)
    requires
        has_bad(s),
        read(input, true) is Done,
        forall|name: Seq<char>, j: int| 0 <= j < env(name).len() ==> !bad(#[trigger] env(name)[j]),
    ensures
        eval(read(input, true)->Done_units, env) != s,
{
    lemma_read_avoids(input, true, |c: char| bad(c));
    lemma_eval_avoids(read(input, true)->Done_units, env, |c: char| bad(c));
}

/// Theorem (necessity, value): the same for the reading of a value.
proof fn lemma_value_unrepresentable(
    input: Seq<char>,
    s: Seq<char>,
    env: spec_fn(Seq<char>) -> Seq<char>,
)
    requires
        has_bad(s),
        read(input, false) is Done,
        forall|name: Seq<char>, j: int| 0 <= j < env(name).len() ==> !bad(#[trigger] env(name)[j]),
    ensures
        eval(read(input, false)->Done_units, env) != s,
{
    lemma_read_avoids(input, false, |c: char| bad(c));
    lemma_eval_avoids(read(input, false)->Done_units, env, |c: char| bad(c));
}

/// Theorem (necessity, dyndep): a text with a `|` is not what a dyndep
/// path reads as, where no variable is bound.
proof fn lemma_dyndep_pipe(input: Seq<char>, s: Seq<char>)
    requires
        has_pipe(s),
        read(input, true) is Done,
    ensures
        eval(read(input, true)->Done_units, |name: Seq<char>| seq![]) != s,
{
    lemma_read_avoids(input, true, |c: char| c == '|');
    lemma_eval_avoids(
        read(input, true)->Done_units,
        |name: Seq<char>| seq![],
        |c: char| c == '|',
    );
}

// Code.

fn is_bad(c: char) -> (r: bool)
    ensures
        r == bad(c),
{
    c == '\n' || c == '\r' || c == '\0'
}

/// Escape a path for use as a token inside a Ninja `build` edge.
///
/// In token positions, Ninja recognizes `$$` for a literal `$`, `$ ` for a
/// literal space, and `$:` for a literal colon.  A `|` would separate
/// implicit inputs and `$|` is no escape, so it is spelled `${pipe}`, a
/// reference to the file-level `pipe = |` [`render_build_ninja`] writes.
/// A literal newline cannot be represented and is rejected; a lone
/// carriage return is a lexing error in Ninja and a NUL ends its input,
/// with no escape for either, so they are rejected the same way.
///
/// [`render_build_ninja`]: crate::writer::render_build_ninja
pub fn escape_path(s: &str) -> (r: Result<String, NinjaError>)
    ensures
        match r {
            Ok(out) => !has_bad(s@) && out@ == esc_path(s@) && path_reads_back(out@, s@),
            Err(_) => has_bad(s@),
        },
{
    let mut out = String::new();
    for c in iter: s.chars()
        invariant
            iter.seq() == s@,
            !has_bad(s@.take(iter.index())),
            out@ == esc_path(s@.take(iter.index())),
    {
        proof {
            lemma_esc_path_push(s@.take(iter.index()), c);
            assert(s@.take(iter.index() + 1) == s@.take(iter.index()).push(c));
        }
        if is_bad(c) {
            proof {
                assert(s@[iter.index()] == c);
            }
            return Err(path_unrepresentable(s));
        }
        match c {
            ' ' => out.push_str("$ "),
            ':' => out.push_str("$:"),
            '$' => out.push_str("$$"),
            '|' => out.push_str("${pipe}"),
            other => out.push(other),
        }
        proof {
            reveal_strlit("$ ");
            reveal_strlit("$:");
            reveal_strlit("$$");
            reveal_strlit("${pipe}");
            assert forall|i: int| 0 <= i < iter.index() + 1 implies !bad(#[trigger] s@.take(iter.index() + 1)[i]) by {
                if i < iter.index() {
                    assert(s@.take(iter.index() + 1)[i] == s@.take(iter.index())[i]);
                }
            }
        };
    }
    proof {
        assert(s@.take(s@.len() as int) == s@);
        lemma_path_theorem(s@);
    }
    Ok(out)
}

/// [`escape_path`] for a dyndep file, which has no `pipe` variable.
pub fn escape_dyndep_path(s: &str) -> (r: Result<String, NinjaError>)
    ensures
        match r {
            Ok(out) => !has_bad(s@) && !has_pipe(s@) && out@ == esc_path(s@) && dyndep_reads_back(
                out@,
                s@,
            ),
            Err(_) => has_bad(s@) || has_pipe(s@),
        },
{
    for c in iter: s.chars()
        invariant
            iter.seq() == s@,
            !has_pipe(s@.take(iter.index())),
    {
        if c == '|' {
            proof {
                assert(s@[iter.index()] == c);
            }
            return Err(dyndep_path_has_pipe(s));
        }
        proof {
            assert forall|i: int| 0 <= i < iter.index() + 1 implies #[trigger] s@.take(iter.index() + 1)[i]
                != '|' by {
                if i < iter.index() {
                    assert(s@.take(iter.index() + 1)[i] == s@.take(iter.index())[i]);
                }
            }
        };
    }
    proof {
        assert(s@.take(s@.len() as int) == s@);
    }
    match escape_path(s) {
        Ok(out) => {
            proof {
                lemma_dyndep_theorem(s@);
            }
            Ok(out)
        },
        Err(e) => Err(e),
    }
}

/// Escape a value for the right-hand side of a Ninja variable assignment.
///
/// In value positions `$` is special (used for variable references and
/// line continuation), and Ninja skips the spaces in front of a value, so
/// a leading space is spelled `$ `.  Other spaces are preserved verbatim.
/// A literal `\n` ends the variable line, a lone `\r` is a lexing error,
/// and a NUL ends Ninja's input; all three are rejected so a
/// manifest-derived value cannot inject sibling Ninja declarations.
pub fn escape_value(s: &str) -> (r: Result<String, NinjaError>)
    ensures
        match r {
            Ok(out) => !has_bad(s@) && out@ == esc_value(s@) && value_reads_back(out@, s@),
            Err(_) => has_bad(s@),
        },
{
    let mut out = String::new();
    let mut first = true;
    for c in iter: s.chars()
        invariant
            iter.seq() == s@,
            first == (iter.index() == 0),
            !has_bad(s@.take(iter.index())),
            out@ == esc_value(s@.take(iter.index())),
    {
        proof {
            lemma_esc_value_push(s@.take(iter.index()), true, c);
            assert(s@.take(iter.index() + 1) == s@.take(iter.index()).push(c));
        }
        if is_bad(c) {
            proof {
                assert(s@[iter.index()] == c);
            }
            return Err(value_unrepresentable(s));
        }
        if c == '$' {
            out.push_str("$$");
        } else if c == ' ' && first {
            out.push_str("$ ");
        } else {
            out.push(c);
        }
        first = false;
        proof {
            reveal_strlit("$ ");
            reveal_strlit("$$");
            assert forall|i: int| 0 <= i < iter.index() + 1 implies !bad(#[trigger] s@.take(iter.index() + 1)[i]) by {
                if i < iter.index() {
                    assert(s@.take(iter.index() + 1)[i] == s@.take(iter.index())[i]);
                }
            }
        };
    }
    proof {
        assert(s@.take(s@.len() as int) == s@);
        lemma_value_theorem(s@);
    }
    Ok(out)
}

} // verus!
