//! The spellings of a path and of a variable's value in Ninja syntax,
//! with Verus proofs that Ninja's lexer (modeled in
//! `crate::lexer_model`) reads each spelling back as the text it was
//! made from, and that no spelling exists for the characters rejected
//! unless a variable's value supplies them.

use vstd::prelude::*;

use crate::error::NinjaError;
#[cfg(verus_only)]
use crate::lexer_model::*;
use crate::trusted::diagnostic_path;

verus! {

// Specifications.  `path` selects a path token (`escape_path`,
// `escape_dyndep_path`) or a variable's value (`escape_value`).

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

/// The name of the variable `build.ninja` binds to `|`.
pub open spec fn pipe_name() -> Seq<char> {
    seq!['p', 'i', 'p', 'e']
}

/// The spelling of `c`; `first` is whether it starts the text, where a
/// value's space is the one a reader skips.
pub open spec fn esc_char(c: char, path: bool, first: bool) -> Seq<char> {
    if c == '$' || (path && (c == ' ' || c == ':')) || (!path && c == ' ' && first) {
        seq!['$', c]
    } else if path && c == '|' {
        seq!['$', '{', 'p', 'i', 'p', 'e', '}']
    } else {
        seq![c]
    }
}

pub open spec fn esc(s: Seq<char>, path: bool) -> Seq<char>
    decreases s.len(),
{
    if s.len() == 0 {
        seq![]
    } else {
        esc(s.drop_last(), path) + esc_char(s.last(), path, s.len() == 1)
    }
}

/// A character is text, but in a path `|` is a reference to `pipe`.
pub open spec fn unit_of(c: char, path: bool) -> Unit {
    if path && c == '|' {
        Unit::Var(pipe_name())
    } else {
        Unit::Lit(c)
    }
}

pub open spec fn units(s: Seq<char>, path: bool) -> Seq<Unit>
    decreases s.len(),
{
    if s.len() == 0 {
        seq![]
    } else {
        units(s.drop_last(), path).push(unit_of(s.last(), path))
    }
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

/// What the theorems say of `out`, the spelling of `s`: in front of any
/// text, the whitespace skip before it stops at the start of a spelling
/// that is not empty, and `out` reads as the pieces of `s` followed by
/// what that text reads as; so a path read in front of a character that
/// ends it consumes `out` and no more.  The pieces stand for `s` in
/// every environment, or, for a path with a `|`, in every environment
/// that binds `pipe` to `|`.  This is the lexer alone: Ninja's parser
/// takes an empty path as the end of a list.
pub open spec fn reads_back(out: Seq<char>, s: Seq<char>, path: bool) -> bool {
    &&& forall|rest: Seq<char>|
        #![trigger eat_whitespace(out + rest)]
        eat_whitespace(out + rest) == if s.len() > 0 {
            0
        } else {
            eat_whitespace(rest)
        }
    &&& forall|rest: Seq<char>|
        #![trigger read(out + rest, path)]
        read(out + rest, path) == after(units(s, path), out.len(), read(rest, path))
    &&& forall|env: spec_fn(Seq<char>) -> Seq<char>|
        #![trigger eval(units(s, path), env)]
        (path && has_pipe(s) ==> env(pipe_name()) == seq!['|']) ==> eval(units(s, path), env) == s
}

// Lemmas.

proof fn lemma_after_add(a: Seq<Unit>, n: nat, b: Seq<Unit>, k: nat, r: Read)
    ensures
        after(a, n, after(b, k, r)) == after(a + b, n + k, r),
{
    if let Read::Done { units, consumed } = r {
        assert(a + (b + units) =~= (a + b) + units);
    }
}

/// The text one piece stands for.
pub open spec fn text_of(unit: Unit, env: spec_fn(Seq<char>) -> Seq<char>) -> Seq<char> {
    match unit {
        Unit::Lit(c) => seq![c],
        Unit::Var(name) => env(name),
    }
}

pub(crate) proof fn lemma_eval_one(unit: Unit, env: spec_fn(Seq<char>) -> Seq<char>)
    ensures
        eval(seq![unit], env) == text_of(unit, env),
{
    reveal_with_fuel(eval, 2);
    assert(seq![unit].skip(1) =~= Seq::<Unit>::empty());
    assert(eval(seq![unit], env) == text_of(unit, env) + eval(Seq::<Unit>::empty(), env));
    assert(text_of(unit, env) + Seq::<char>::empty() =~= text_of(unit, env));
}

pub(crate) proof fn lemma_eval_add(a: Seq<Unit>, b: Seq<Unit>, env: spec_fn(Seq<char>) -> Seq<char>)
    ensures
        eval(a + b, env) == eval(a, env) + eval(b, env),
    decreases a.len(),
{
    if a.len() == 0 {
        assert(a + b =~= b);
    } else {
        lemma_eval_add(a.skip(1), b, env);
        assert((a + b).skip(1) =~= a.skip(1) + b);
        let head = text_of(a[0], env);
        assert(head + (eval(a.skip(1), env) + eval(b, env)) =~= (head + eval(a.skip(1), env))
            + eval(b, env));
    }
}

/// `${pipe}` is read as a reference to `pipe`.
proof fn lemma_pipe_step(tail: Seq<char>)
    ensures
        step(esc_char('|', true, false) + tail, true) == Step::Emit(Unit::Var(pipe_name()), 7),
{
    let input = esc_char('|', true, false) + tail;
    reveal_with_fuel(run, 6);
    assert(input[0] == '$' && input[1] == '{');
    assert(input[2] == 'p' && input[3] == 'i' && input[4] == 'p' && input[5] == 'e');
    assert(input[6] == '}');
    assert(run(input, 6, |c: char| is_name_char(c, true)) == 0);
    assert(run(input, 2, |c: char| is_name_char(c, true)) == 4);
    assert(input.subrange(2, 6) =~= pipe_name());
}

/// An escaped character `$c` is read as the text `c`.
#[verifier::spinoff_prover]
proof fn lemma_chunk_dollar(c: char, path: bool, tail: Seq<char>)
    requires
        c == '$' || c == ' ' || c == ':',
    ensures
        read(seq!['$', c] + tail, path) == after(seq![Unit::Lit(c)], 2, read(tail, path)),
        eat_whitespace(seq!['$', c] + tail) == 0,
{
    let input = seq!['$', c] + tail;
    reveal_with_fuel(read, 2);
    reveal_with_fuel(eat_whitespace, 1);
    assert(at(input, 0) == '$' && at(input, 1) == c);
    assert(input.skip(2) =~= tail);
}

#[verifier::spinoff_prover]
proof fn lemma_chunk_plain(c: char, path: bool, tail: Seq<char>)
    requires
        !bad(c),
        c != '$' && !(path && (c == ' ' || c == ':' || c == '|')),
    ensures
        read(seq![c] + tail, path) == after(seq![Unit::Lit(c)], 1, read(tail, path)),
        c != ' ' ==> eat_whitespace(seq![c] + tail) == 0,
{
    let input = seq![c] + tail;
    reveal_with_fuel(read, 2);
    reveal_with_fuel(eat_whitespace, 1);
    assert(at(input, 0) == c);
    assert(input.skip(1) =~= tail);
}

/// One spelled character is read as its piece, and skips nothing when
/// it starts the text.
proof fn lemma_chunk(c: char, path: bool, first: bool, tail: Seq<char>)
    requires
        !bad(c),
    ensures
        read(esc_char(c, path, first) + tail, path) == after(
            seq![unit_of(c, path)],
            esc_char(c, path, first).len(),
            read(tail, path),
        ),
        first ==> eat_whitespace(esc_char(c, path, first) + tail) == 0,
{
    if c == '|' && path {
        lemma_pipe_step(tail);
        reveal_with_fuel(read, 2);
        reveal_with_fuel(eat_whitespace, 1);
        let input = esc_char(c, path, first) + tail;
        assert(input.skip(7) =~= tail);
    } else if c == '$' || (path && (c == ' ' || c == ':')) || (!path && c == ' ' && first) {
        lemma_chunk_dollar(c, path, tail);
    } else {
        lemma_chunk_plain(c, path, tail);
    }
}

/// The spelling of a text with no unrepresentable character reads as
/// the text's pieces, whatever follows it.
proof fn lemma_esc_read(s: Seq<char>, path: bool, rest: Seq<char>)
    requires
        !has_bad(s),
    ensures
        read(esc(s, path) + rest, path) == after(
            units(s, path),
            esc(s, path).len(),
            read(rest, path),
        ),
        eat_whitespace(esc(s, path) + rest) == if s.len() > 0 {
            0
        } else {
            eat_whitespace(rest)
        },
    decreases s.len(),
{
    if s.len() == 0 {
        assert(esc(s, path) + rest =~= rest);
        if let Read::Done { units, consumed } = read(rest, path) {
            assert(Seq::<Unit>::empty() + units =~= units);
        }
    } else {
        let init = s.drop_last();
        let c = s.last();
        assert(!bad(c));
        assert(!has_bad(init));
        let chunk = esc_char(c, path, s.len() == 1);
        lemma_esc_read(init, path, chunk + rest);
        lemma_chunk(c, path, s.len() == 1, rest);
        lemma_after_add(units(init, path), esc(init, path).len(), seq![unit_of(c, path)], chunk.len(), read(rest, path));
        assert(esc(s, path) + rest =~= esc(init, path) + (chunk + rest));
        assert(units(s, path) =~= units(init, path) + seq![unit_of(c, path)]);
    }
}

pub(crate) proof fn lemma_eval_units(s: Seq<char>, path: bool, env: spec_fn(Seq<char>) -> Seq<char>)
    requires
        path && has_pipe(s) ==> env(pipe_name()) == seq!['|'],
    ensures
        eval(units(s, path), env) == s,
    decreases s.len(),
{
    if s.len() > 0 {
        let init = s.drop_last();
        let c = s.last();
        assert(has_pipe(init) ==> has_pipe(s));
        assert(c == '|' ==> has_pipe(s)) by {
            if c == '|' {
                assert(s[s.len() - 1] == '|');
            }
        }
        lemma_eval_units(init, path, env);
        lemma_eval_add(units(init, path), seq![unit_of(c, path)], env);
        assert(units(s, path) =~= units(init, path) + seq![unit_of(c, path)]);
        lemma_eval_one(unit_of(c, path), env);
        assert(s =~= init + seq![c]);
    }
}

/// Theorem: the spelling of a text that has no unrepresentable
/// character reads back as the text.
pub(crate) proof fn lemma_reads_back(s: Seq<char>, path: bool)
    requires
        !has_bad(s),
    ensures
        reads_back(esc(s, path), s, path),
{
    assert forall|rest: Seq<char>| #[trigger] eat_whitespace(esc(s, path) + rest) == if s.len() > 0 {
        0
    } else {
        eat_whitespace(rest)
    } by {
        lemma_esc_read(s, path, rest);
    }
    assert forall|rest: Seq<char>| #[trigger]
        read(esc(s, path) + rest, path) == after(
            units(s, path),
            esc(s, path).len(),
            read(rest, path),
        ) by {
        lemma_esc_read(s, path, rest);
    }
    assert forall|env: spec_fn(Seq<char>) -> Seq<char>|
        (path && has_pipe(s) ==> env(pipe_name()) == seq!['|']) implies #[trigger] eval(
        units(s, path),
        env,
    ) == s by {
        lemma_eval_units(s, path, env);
    }
}

/// Corollary: where the writer puts a spelling, the read ends with it.
/// A path in front of a character that ends one reads as its pieces and
/// consumes the spelling alone; a value reads up to its newline, after
/// the one space the writer puts behind `=`.
pub(crate) proof fn lemma_read_ends(out: Seq<char>, s: Seq<char>, path: bool, rest: Seq<char>)
    requires
        reads_back(out, s, path),
        rest.len() > 0,
        if path {
            rest[0] == ' ' || rest[0] == ':' || rest[0] == '|' || rest[0] == '\n'
        } else {
            rest[0] == '\n'
        },
    ensures
        read(out + rest, path) == (Read::Done {
            units: units(s, path),
            consumed: out.len() + if path { 0nat } else { 1nat },
        }),
        !path ==> eat_whitespace(seq![' '] + (out + rest)) == 1,
{
    assert(read(rest, path) == Read::Done { units: seq![], consumed: if path { 0nat } else { 1nat } });
    assert(units(s, path) + Seq::<Unit>::empty() =~= units(s, path));
    assert(read(out + rest, path) == after(units(s, path), out.len(), read(rest, path)));
    if !path {
        assert((seq![' '] + (out + rest)).skip(1) =~= out + rest);
        assert(eat_whitespace(rest) == 0);
        assert(eat_whitespace(out + rest) == 0);
    }
}

// The converse: nothing else can be spelled.

/// Whatever the lexer reads, a text piece is none of the unrepresentable
/// characters, and in a path is not `|` either, so the text it stands
/// for has no character `avoid` names when `avoid` names only such
/// characters and no variable's value has one.
proof fn lemma_read_avoids(
    input: Seq<char>,
    path: bool,
    avoid: spec_fn(char) -> bool,
    env: spec_fn(Seq<char>) -> Seq<char>,
)
    requires
        forall|c: char| #[trigger] avoid(c) ==> bad(c) || (path && c == '|'),
        forall|name: Seq<char>, j: int| 0 <= j < env(name).len() ==> !avoid(#[trigger] env(name)[j]),
    ensures
        read(input, path) is Done ==> forall|j: int|
            0 <= j < eval(read(input, path)->Done_units, env).len() ==> !avoid(
                #[trigger] eval(read(input, path)->Done_units, env)[j],
            ),
    decreases input.len(),
{
    reveal_with_fuel(read, 2);
    match step(input, path) {
        Step::Emit(unit, k) => {
            if 0 < k <= input.len() {
                lemma_read_avoids(input.skip(k as int), path, avoid, env);
                if read(input.skip(k as int), path) is Done {
                    let units = read(input.skip(k as int), path)->Done_units;
                    lemma_eval_add(seq![unit], units, env);
                    lemma_eval_one(unit, env);
                }
            }
        },
        Step::Skip(k) => {
            if 0 < k <= input.len() {
                lemma_read_avoids(input.skip(k as int), path, avoid, env);
            }
        },
        _ => {},
    }
}

/// Theorem (necessity): a text with an unrepresentable character is not
/// what any read of a path or of a value gives, in any environment whose
/// values have none.
proof fn lemma_unrepresentable(
    input: Seq<char>,
    path: bool,
    s: Seq<char>,
    env: spec_fn(Seq<char>) -> Seq<char>,
)
    requires
        has_bad(s),
        read(input, path) is Done,
        forall|name: Seq<char>, j: int| 0 <= j < env(name).len() ==> !bad(#[trigger] env(name)[j]),
    ensures
        eval(read(input, path)->Done_units, env) != s,
{
    lemma_read_avoids(input, path, |c: char| bad(c), env);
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
    lemma_read_avoids(input, true, |c: char| c == '|', |name: Seq<char>| seq![]);
}

// Code.

fn is_bad(c: char) -> (r: bool)
    ensures
        r == bad(c),
{
    c == '\n' || c == '\r' || c == '\0'
}

// No character needs quoting and none is forbidden. In particular,
// a space at the start of a value would be skipped by Ninja.
fn can_copy(s: &str, path: bool) -> (plain: bool)
    ensures
        plain ==> !has_bad(s@) && esc(s@, path) == s@,
{
    let mut first = true;
    for c in iter: s.chars()
        invariant
            iter.seq() == s@,
            first == (iter.index() == 0),
            !has_bad(s@.take(iter.index())),
            esc(s@.take(iter.index()), path) == s@.take(iter.index()),
    {
        if is_bad(c) || c == '$' || (c == ' ' && (path || first))
            || (path && (c == ':' || c == '|')) {
            return false;
        }
        proof {
            let prefix = s@.take(iter.index() + 1);
            assert(prefix.drop_last() =~= s@.take(iter.index()));
            assert(prefix =~= prefix.drop_last() + seq![c]);
            assert forall|i: int| 0 <= i < prefix.len() implies !bad(#[trigger] prefix[i]) by {
                if i < iter.index() {
                    assert(prefix[i] == s@.take(iter.index())[i]);
                }
            }
        }
        first = false;
    }
    assert(s@.take(s@.len() as int) == s@);
    true
}

/// Append a path token or a variable value to the manifest. As with
/// the rest of the statement, discard the buffer on error.
pub(crate) fn append_escaped(out: &mut String, s: &str, path: bool) -> (r: Result<(), NinjaError>)
    ensures
        match r {
            Ok(()) => !has_bad(s@) && final(out)@ == old(out)@ + esc(s@, path)
                && reads_back(esc(s@, path), s@, path),
            Err(error) => has_bad(s@) && if path {
                error is PathHasNewline
            } else {
                error matches NinjaError::ValueHasNewline(value) && value@ == s@
            },
        },
{
    if can_copy(s, path) {
        out.push_str(s);
        proof { lemma_reads_back(s@, path); }
        return Ok(());
    }
    let mut first = true;
    for c in iter: s.chars()
        invariant
            iter.seq() == s@,
            first == (iter.index() == 0),
            !has_bad(s@.take(iter.index())),
            out@ == old(out)@ + esc(s@.take(iter.index()), path),
    {
        if is_bad(c) {
            proof {
                assert(s@[iter.index()] == c);
            }
            return Err(if path {
                NinjaError::PathHasNewline(diagnostic_path(s))
            } else {
                NinjaError::ValueHasNewline(s.to_owned())
            });
        }
        match c {
            '$' => out.push_str("$$"),
            ' ' if path || first => out.push_str("$ "),
            ':' if path => out.push_str("$:"),
            '|' if path => out.push_str("${pipe}"),
            other => out.push(other),
        }
        first = false;
        proof {
            reveal_strlit("$ ");
            reveal_strlit("$:");
            reveal_strlit("$$");
            reveal_strlit("${pipe}");
            let prefix = s@.take(iter.index() + 1);
            assert(prefix.drop_last() =~= s@.take(iter.index()));
            assert(out@ =~= old(out)@ + esc(prefix, path));
            assert forall|i: int| 0 <= i < prefix.len() implies !bad(#[trigger] prefix[i]) by {
                if i < iter.index() {
                    assert(prefix[i] == s@.take(iter.index())[i]);
                }
            }
        };
    }
    proof {
        assert(s@.take(s@.len() as int) == s@);
        lemma_reads_back(s@, path);
    }
    Ok(())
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
            Ok(out) => !has_bad(s@) && out@ == esc(s@, true) && reads_back(out@, s@, true),
            Err(error) => has_bad(s@) && error is PathHasNewline,
        },
{
    let mut out = String::new();
    append_escaped(&mut out, s, true)?;
    Ok(out)
}

/// [`escape_path`] for a dyndep file, which has no `pipe` variable.
pub fn escape_dyndep_path(s: &str) -> (r: Result<String, NinjaError>)
    ensures
        match r {
            Ok(out) => !has_bad(s@) && !has_pipe(s@) && out@ == esc(s@, true) && reads_back(
                out@,
                s@,
                true,
            ),
            Err(error) => if has_pipe(s@) {
                error is DyndepPathHasPipe
            } else {
                has_bad(s@) && error is PathHasNewline
            },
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
            return Err(NinjaError::DyndepPathHasPipe(diagnostic_path(s)));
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
    escape_path(s)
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
            Ok(out) => !has_bad(s@) && out@ == esc(s@, false) && reads_back(out@, s@, false),
            Err(error) => error matches NinjaError::ValueHasNewline(value)
                && value@ == s@ && has_bad(s@),
        },
{
    let mut out = String::new();
    append_escaped(&mut out, s, false)?;
    Ok(out)
}

} // verus!

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::fmt::Write as _;

    use assert_cmd::Command;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;

    use super::*;

    #[test]
    fn diagnostics_keep_the_rejected_text() {
        for name in ["a/./mód|ule\n.o", "src/日本語|a\r.cc", "lib/ü|b\0.c"] {
            assert_matches!(escape_path(name), Err(NinjaError::PathHasNewline(p)) if p.as_os_str() == name);
            assert_matches!(escape_dyndep_path(name), Err(NinjaError::DyndepPathHasPipe(p)) if p.as_os_str() == name);
            assert_matches!(escape_value(name), Err(NinjaError::ValueHasNewline(s)) if s == name);
        }
    }

    /// `lexer_model` is a model of Ninja's lexer; this checks it against
    /// the real `ninja` on the characters that matter to it, each at the
    /// start and at the end of a text.
    #[test]
    fn real_ninja_reads_back_what_the_escapes_wrote() {
        let mut texts: Vec<String> = ["#", "é", "$$", "${x}", "a$ b", "  "]
            .map(String::from)
            .into();
        texts.extend(["a日c", "日 $é|z", "aé b", "aé:b", "aé$b"].map(String::from));
        for c in ["$", " ", ":", "|", "#", "é"] {
            texts.extend([format!("{c}a"), format!("a{c}")]);
        }

        let ninja = |manifest: String, tool: &str| {
            let dir = TempDir::new().unwrap();
            dir.child("build.ninja").write_str(&manifest).unwrap();
            let ran = Command::new("ninja")
                .current_dir(dir.path())
                .args(["-t", tool, "all"])
                .assert()
                .success();
            let mut lines: Vec<String> = String::from_utf8(ran.get_output().stdout.clone())
                .unwrap()
                .lines()
                .map(str::to_owned)
                .collect();
            lines.sort_unstable();
            lines
        };
        let expected = |suffix: &str, texts: &[String]| {
            let mut lines: Vec<String> = texts.iter().map(|t| format!("{t}{suffix}")).collect();
            lines.sort_unstable();
            lines
        };

        let mut manifest = String::from("pipe = |\n");
        for t in &texts {
            writeln!(manifest, "build {}: phony", escape_path(t).unwrap()).unwrap();
        }
        assert_eq!(ninja(manifest, "targets"), expected(": phony", &texts));

        // A dyndep path has no `pipe` to refer to, and reads as any path.
        let no_pipe: Vec<String> = texts.iter().filter(|t| !t.contains('|')).cloned().collect();
        let mut manifest = String::new();
        for t in &no_pipe {
            writeln!(manifest, "build {}: phony", escape_dyndep_path(t).unwrap()).unwrap();
        }
        assert_eq!(ninja(manifest, "targets"), expected(": phony", &no_pipe));

        let mut manifest = String::new();
        for (i, t) in texts.iter().enumerate() {
            writeln!(
                manifest,
                "rule r{i}
  command = {}
build o{i}: r{i}",
                escape_value(t).unwrap()
            )
            .unwrap();
        }
        manifest += "build all: phony";
        for i in 0..texts.len() {
            write!(manifest, " o{i}").unwrap();
        }
        manifest += "\n";
        assert_eq!(ninja(manifest, "commands"), expected("", &texts));
    }
}
