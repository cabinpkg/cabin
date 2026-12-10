//! A model of how Ninja reads an evaluated string, for the proofs in
//! [`crate::escape`] to state what the escaping functions mean.  It is
//! spec-only: nothing here runs, and `cargo build` erases it.
//!
//! It follows `Lexer::ReadEvalString` and `Lexer::EatWhitespace` of
//! Ninja's `src/lexer.in.cc`, as read at `v1.11.1` and `v1.13.0`.  It
//! is transcribed by hand: the proofs show agreement with this model,
//! and nothing checks the model against Ninja.  The model reads
//! characters where Ninja reads bytes; every character it treats
//! specially is ASCII, which no byte of a longer UTF-8 sequence is.

use vstd::prelude::*;

verus! {

/// One piece of an `EvalString`: a character of text, or a reference
/// to a variable.  Ninja's `AddText` appends to the text piece before
/// it, so how a run of text is split into pieces is not observable;
/// one character per piece is the finest split.
pub enum Unit {
    Lit(char),
    Var(Seq<char>),
}

/// What reading one rule of the lexer does at the start of the input.
pub enum Step {
    /// Reading ends having consumed this many characters.
    Stop(nat),
    /// A piece is added, and this many characters are consumed.
    Emit(Unit, nat),
    /// A line continuation: this many characters are consumed and no
    /// piece is added.
    Skip(nat),
    /// The lexer reports an error.
    Fail,
}

/// How reading a string ends.
pub enum Read {
    Fail,
    Done { units: Seq<Unit>, consumed: nat },
}

/// The character at `i`; past the end of the input the lexer reads
/// the NUL that terminates it.
pub open spec fn at(input: Seq<char>, i: int) -> char {
    if 0 <= i < input.len() {
        input[i]
    } else {
        '\0'
    }
}

/// The characters `[^$ :\r\n|\000]`, which the lexer takes as text.
pub open spec fn is_text(c: char) -> bool {
    c != '$' && c != ' ' && c != ':' && c != '\r' && c != '\n' && c != '|' && c != '\0'
}

/// `simple_varname` is `[a-zA-Z0-9_-]+`, and `varname` adds `.`.
pub open spec fn is_name_char(c: char, dots: bool) -> bool {
    ('a' <= c <= 'z') || ('A' <= c <= 'Z') || ('0' <= c <= '9') || c == '_' || c == '-' || (dots
        && c == '.')
}

pub open spec fn is_space(c: char) -> bool {
    c == ' '
}

/// How many characters from `i` on satisfy `member`.
pub open spec fn run(input: Seq<char>, i: nat, member: spec_fn(char) -> bool) -> nat
    decreases input.len() - i,
{
    if i < input.len() && member(input[i as int]) {
        1 + run(input, i + 1, member)
    } else {
        0
    }
}

/// The rules for a `$` at the start of the input, `$^` included: the
/// writer's files require a Ninja older than 1.14, which reads `$^` as
/// a bad escape.
pub open spec fn dollar(input: Seq<char>) -> Step {
    let next = at(input, 1);
    if next == '$' || next == ' ' || next == ':' {
        Step::Emit(Unit::Lit(next), 2)
    } else if next == '\n' {
        Step::Skip(2 + run(input, 2, |c| is_space(c)))
    } else if next == '\r' && at(input, 2) == '\n' {
        Step::Skip(3 + run(input, 3, |c| is_space(c)))
    } else if next == '{' {
        let n = run(input, 2, |c| is_name_char(c, true)) as int;
        if n > 0 && at(input, 2 + n) == '}' {
            Step::Emit(Unit::Var(input.subrange(2, 2 + n)), (3 + n) as nat)
        } else {
            Step::Fail
        }
    } else if is_name_char(next, false) {
        let n = run(input, 1, |c| is_name_char(c, false)) as int;
        Step::Emit(Unit::Var(input.subrange(1, 1 + n)), (1 + n) as nat)
    } else {
        Step::Fail
    }
}

/// The rule the lexer applies at the start of the input; `path` is
/// `ReadEvalString`'s argument of that name.  A path ends before
/// whitespace, `:`, `|`, or a newline, and a value ends after its
/// newline.
pub open spec fn step(input: Seq<char>, path: bool) -> Step {
    let c = at(input, 0);
    if is_text(c) {
        Step::Emit(Unit::Lit(c), 1)
    } else if c == '\r' {
        if at(input, 1) == '\n' {
            Step::Stop(if path { 0 } else { 2 })
        } else {
            Step::Fail
        }
    } else if c == ' ' || c == ':' || c == '|' || c == '\n' {
        if path {
            Step::Stop(0)
        } else if c == '\n' {
            Step::Stop(1)
        } else {
            Step::Emit(Unit::Lit(c), 1)
        }
    } else if c == '$' {
        dollar(input)
    } else {
        Step::Fail
    }
}

/// `Lexer::ReadEvalString(eval, path, err)` on `input`: the pieces it
/// adds and the number of characters it consumes, which stops short of
/// the whitespace a path's reader then skips.
pub open spec fn read(input: Seq<char>, path: bool) -> Read
    decreases input.len(),
{
    match step(input, path) {
        Step::Stop(n) => Read::Done { units: seq![], consumed: n },
        Step::Emit(unit, k) => if 0 < k <= input.len() {
            match read(input.skip(k as int), path) {
                Read::Done { units, consumed } => Read::Done {
                    units: seq![unit] + units,
                    consumed: consumed + k,
                },
                Read::Fail => Read::Fail,
            }
        } else {
            Read::Fail
        },
        Step::Skip(k) => if 0 < k <= input.len() {
            match read(input.skip(k as int), path) {
                Read::Done { units, consumed } => Read::Done { units, consumed: consumed + k },
                Read::Fail => Read::Fail,
            }
        } else {
            Read::Fail
        },
        Step::Fail => Read::Fail,
    }
}

/// How many characters `Lexer::EatWhitespace` skips: spaces and line
/// continuations.  The lexer calls it after a token such as `=`, so a
/// value starts after what this skips.
pub open spec fn eat_whitespace(input: Seq<char>) -> nat
    decreases input.len(),
{
    if at(input, 0) == ' ' {
        1 + eat_whitespace(input.skip(1))
    } else if at(input, 0) == '$' && at(input, 1) == '\n' {
        2 + eat_whitespace(input.skip(2))
    } else if at(input, 0) == '$' && at(input, 1) == '\r' && at(input, 2) == '\n' {
        3 + eat_whitespace(input.skip(3))
    } else {
        0
    }
}

/// The text the pieces stand for, when `env` gives each variable's
/// value.
pub open spec fn eval(units: Seq<Unit>, env: spec_fn(Seq<char>) -> Seq<char>) -> Seq<char>
    decreases units.len(),
{
    if units.len() == 0 {
        seq![]
    } else {
        let head = match units[0] {
            Unit::Lit(c) => seq![c],
            Unit::Var(name) => env(name),
        };
        head + eval(units.skip(1), env)
    }
}

} // verus!
