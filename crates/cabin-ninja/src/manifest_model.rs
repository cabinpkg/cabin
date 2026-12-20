//! A model of how Ninja's parser reads the header, `build` statements
//! and `default`, for the proofs in [`crate::statement`] to state
//! which list each path of an edge lands in, which name each binding
//! has and which targets are the defaults.  It is spec-only.
//!
//! It follows `ManifestParser::ParseEdge`, `ManifestParser::ParseLet`
//! and `ManifestParser::ParseDefault` of Ninja's
//! `src/manifest_parser.cc` and `Lexer::ReadToken`, `Lexer::ReadIdent`,
//! `Lexer::ReadPath` and `Lexer::ReadVarValue` of `src/lexer.in.cc`, as
//! read at `v1.10.0` and `v1.13.1`.  It is transcribed by hand: the
//! proofs show agreement with this model, and tests in
//! `crate::statement` run statements through Ninja itself.
//! It covers the statements the writer emits: where the parser would
//! read an implicit output (`|` before the `:`), a validation (`|@`),
//! or a comment after the fixed header, the model gives no reading.
//! It includes the edge environment for path evaluation, before path
//! canonicalization.
//! For an edge with local bindings it selects the command from the edge
//! or a supplied rule table, before expanding the rule's command.

use vstd::prelude::*;

use crate::lexer_model::*;

verus! {

/// The tokens of `Lexer::ReadToken` that `ParseEdge` asks for; any
/// other is `Other`.
pub enum Token {
    Newline,
    Indent,
    Colon,
    Pipe,
    Pipe2,
    PipeAt,
    Equals,
    Other,
}

/// `Lexer::ReadToken` at the start of `input`: the token, and the
/// characters consumed with the whitespace the lexer skips behind it.
/// re2c takes the longest match, so spaces before a newline belong to
/// the newline and `||` is not two `|`.  `None` at a `#`.
pub open spec fn token(input: Seq<char>) -> Option<(Token, nat)> {
    let spaces = run(input, 0, |c: char| c == ' ');
    let c = at(input, spaces as int);
    let next = at(input, spaces as int + 1);
    if c == '#' {
        None
    } else if c == '\n' {
        Some((Token::Newline, spaces + 1))
    } else if c == '\r' && next == '\n' {
        Some((Token::Newline, spaces + 2))
    } else if spaces > 0 {
        Some((Token::Indent, spaces + eat_whitespace(input.skip(spaces as int))))
    } else if c == ':' {
        Some((Token::Colon, 1 + eat_whitespace(input.skip(1))))
    } else if c == '|' && next == '@' {
        Some((Token::PipeAt, 2 + eat_whitespace(input.skip(2))))
    } else if c == '|' && next == '|' {
        Some((Token::Pipe2, 2 + eat_whitespace(input.skip(2))))
    } else if c == '|' {
        Some((Token::Pipe, 1 + eat_whitespace(input.skip(1))))
    } else if c == '=' {
        Some((Token::Equals, 1 + eat_whitespace(input.skip(1))))
    } else {
        Some((Token::Other, 0))
    }
}

/// `Lexer::ReadIdent`: the longest run of `varname` characters, which
/// must not be empty, and the whitespace behind it.
pub open spec fn read_ident(input: Seq<char>) -> Option<(Seq<char>, nat)> {
    let n = run(input, 0, |c: char| is_name_char(c, true));
    if n == 0 {
        None
    } else {
        Some((input.subrange(0, n as int), n + eat_whitespace(input.skip(n as int))))
    }
}

/// `Lexer::ReadPath`: an evaluated string read as a path, and the
/// whitespace behind it.
pub open spec fn read_path(input: Seq<char>) -> Option<(Seq<Unit>, nat)> {
    match read(input, true) {
        Read::Fail => None,
        Read::Done { units, consumed } => Some(
            (units, consumed + eat_whitespace(input.skip(consumed as int))),
        ),
    }
}

/// The loop `ParseEdge` reads each of its lists with: paths up to one
/// that is empty, which ends the list.
pub open spec fn read_paths(input: Seq<char>) -> Option<(Seq<Seq<Unit>>, nat)>
    decreases input.len(),
{
    match read_path(input) {
        None => None,
        Some((units, n)) => if units.len() == 0 {
            Some((seq![], n))
        } else if 0 < n <= input.len() {
            match read_paths(input.skip(n as int)) {
                None => None,
                Some((more, m)) => Some((seq![units] + more, n + m)),
            }
        } else {
            None
        },
    }
}

/// A list `ParseEdge` reads only behind `separator`
/// (`PeekToken(separator)`): empty when another token comes next.
pub open spec fn read_list(input: Seq<char>, separator: Token) -> Option<(Seq<Seq<Unit>>, nat)> {
    match token(input) {
        None => None,
        Some((found, n)) => if found == separator {
            match read_paths(input.skip(n as int)) {
                None => None,
                Some((paths, m)) => Some((paths, n + m)),
            }
        } else {
            Some((seq![], 0))
        },
    }
}

/// The first line of a `build` statement: each path as its pieces, in
/// the list the parser puts it in.
pub struct BuildLine {
    pub outputs: Seq<Seq<Unit>>,
    pub rule: Seq<char>,
    pub explicit: Seq<Seq<Unit>>,
    pub implicit: Seq<Seq<Unit>>,
    pub order_only: Seq<Seq<Unit>>,
}

/// `ParseEdge` from behind the rule's name through the newline that
/// ends the line: the explicit, implicit and order-only inputs, and
/// the characters consumed.
pub open spec fn read_inputs(input: Seq<char>) -> Option<
    (Seq<Seq<Unit>>, Seq<Seq<Unit>>, Seq<Seq<Unit>>, nat),
> {
    match read_paths(input) {
        None => None,
        Some((explicit, a)) => match read_list(input.skip(a as int), Token::Pipe) {
            None => None,
            Some((implicit, b)) => match read_list(input.skip((a + b) as int), Token::Pipe2) {
                None => None,
                Some((order_only, c)) => match token(input.skip((a + b + c) as int)) {
                    // A validation (`|@`) has no reading here.
                    Some((Token::Newline, d)) => Some(
                        (explicit, implicit, order_only, a + b + c + d),
                    ),
                    _ => None,
                },
            },
        },
    }
}

/// `ParseEdge` from behind the `build` token through the newline that
/// ends the line: the statement, and the characters consumed.  A
/// statement with no output is an error.
pub open spec fn read_build_line(input: Seq<char>) -> Option<(BuildLine, nat)> {
    match read_paths(input) {
        None => None,
        Some((outputs, a)) => match token(input.skip(a as int)) {
            // An implicit output (`|`) has no reading here.
            Some((Token::Colon, b)) => if outputs.len() == 0 {
                None
            } else {
                match read_ident(input.skip((a + b) as int)) {
                    None => None,
                    Some((rule, c)) => match read_inputs(input.skip((a + b + c) as int)) {
                        None => None,
                        Some((explicit, implicit, order_only, d)) => Some(
                            (
                                BuildLine { outputs, rule, explicit, implicit, order_only },
                                a + b + c + d,
                            ),
                        ),
                    },
                }
            },
            _ => None,
        },
    }
}

/// `ManifestParser::ParseLet` starting at the variable's name: that name,
/// its value's pieces, and the characters consumed, the value's
/// newline included.
pub open spec fn read_let(input: Seq<char>) -> Option<(Seq<char>, Seq<Unit>, nat)> {
    match read_ident(input) {
        None => None,
        Some((name, a)) => match token(input.skip(a as int)) {
            Some((Token::Equals, b)) => match read(input.skip((a + b) as int), false) {
                Read::Fail => None,
                Read::Done { units, consumed } => Some((name, units, a + b + consumed)),
            },
            _ => None,
        },
    }
}

/// A top-level right-hand side sees the environment before its own
/// assignment (`ManifestParser::Parse`, Ninja v1.10.0 and v1.13.2).
pub open spec fn assign(
    file: spec_fn(Seq<char>) -> Seq<char>, name: Seq<char>, value: Seq<char>,
) -> spec_fn(Seq<char>) -> Seq<char> {
    |key: Seq<char>| if key == name { value } else { file(key) }
}

/// Only the fixed leading comment and two non-keyword identifiers used
/// here. `ReadToken` skips the comment, then `Parse` unreads each IDENT
/// for `ParseLet`. Return the value passed to `CheckNinjaVersion`, the
/// resulting environment (if accepted) and the extent through a blank line.
pub open spec fn read_header(
    input: Seq<char>, file: spec_fn(Seq<char>) -> Seq<char>,
) -> Option<(Seq<char>, spec_fn(Seq<char>) -> Seq<char>, nat)> {
    let comment = "# Generated by cabin. Do not edit by hand.\n"@;
    let n = comment.len();
    if input.len() < n || input.take(n as int) != comment {
        None
    } else {
        match read_let(input.skip(n as int)) {
            Some((key, version, a)) if key == "ninja_required_version"@ => {
                let required = eval(version, file);
                let before = assign(file, key, required);
                match read_let(input.skip((n + a) as int)) {
                    Some((name, value, b)) if name == "pipe"@ => {
                        match token(input.skip((n + a + b) as int)) {
                            Some((Token::Newline, c)) => Some((
                                required, assign(before, name, eval(value, before)), n + a + b + c,
                            )),
                            _ => None,
                        }
                    },
                    _ => None,
                }
            },
            _ => None,
        }
    }
}

/// The loop `ParseEdge` reads a statement's bindings with: one for
/// each indented line, in order, up to a line that starts with
/// another token.
pub open spec fn read_bindings(input: Seq<char>) -> Option<(Seq<(Seq<char>, Seq<Unit>)>, nat)>
    decreases input.len(),
{
    match token(input) {
        None => None,
        Some((Token::Indent, a)) => match read_let(input.skip(a as int)) {
            None => None,
            Some((name, value, b)) => if 0 < a + b <= input.len() {
                match read_bindings(input.skip((a + b) as int)) {
                    None => None,
                    Some((more, c)) => Some((seq![(name, value)] + more, a + b + c)),
                }
            } else {
                None
            },
        },
        Some(_) => Some((seq![], 0)),
    }
}

/// A `build` statement: its first line and its bindings.
pub struct Statement {
    pub line: BuildLine,
    pub bindings: Seq<(Seq<char>, Seq<Unit>)>,
}

/// `ParseEdge` adds the edge's bindings in order. Each right-hand side
/// sees the file environment. Paths see the last binding of each name
/// (`BindingEnv::AddBinding` and `LookupVariable` in `src/eval_env.cc`,
/// Ninja v1.10.0 and v1.13.2).
pub open spec fn edge_env(
    bindings: Seq<(Seq<char>, Seq<Unit>)>,
    file: spec_fn(Seq<char>) -> Seq<char>,
) -> spec_fn(Seq<char>) -> Seq<char>
    decreases bindings.len(),
{
    if bindings.len() == 0 {
        file
    } else {
        let before = edge_env(bindings.drop_last(), file);
        |name: Seq<char>| if bindings.last().0 == name {
            eval(bindings.last().1, file)
        } else {
            before(name)
        }
    }
}

/// Whether one of the bindings has this name.
pub open spec fn binds(bindings: Seq<(Seq<char>, Seq<Unit>)>, name: Seq<char>) -> bool {
    exists|i: int| 0 <= i < bindings.len() && (#[trigger] bindings[i]).0 == name
}

/// The text of a local command is already evaluated. A rule command
/// still needs expansion in the edge environment.
pub enum CommandSource {
    Edge(Seq<char>),
    Rule(Seq<Unit>),
}

/// On an edge with bindings, ParseEdge looks up the rule and creates
/// a child BindingEnv. For "command", EdgeEnv::LookupVariable uses
/// LookupWithFallback: even an empty edge value wins over the rule.
/// The table holds the command of each successfully parsed rule.
/// See src/{manifest_parser,graph,eval_env}.cc in Ninja 1.10.0 and 1.13.2.
pub open spec fn lookup_command(
    edge: Statement,
    rules: Map<Seq<char>, Seq<Unit>>,
    file: spec_fn(Seq<char>) -> Seq<char>,
) -> Option<CommandSource>
    recommends edge.bindings.len() > 0,
{
    if !rules.dom().contains(edge.line.rule) {
        None
    } else if binds(edge.bindings, "command"@) {
        Some(CommandSource::Edge(edge_env(edge.bindings, file)("command"@)))
    } else {
        Some(CommandSource::Rule(rules[edge.line.rule]))
    }
}

/// Path texts before Ninja canonicalizes them.
pub open spec fn eval_paths(
    paths: Seq<Seq<Unit>>,
    env: spec_fn(Seq<char>) -> Seq<char>,
) -> Seq<Seq<char>> {
    paths.map_values(|path: Seq<Unit>| eval(path, env))
}

/// `ParseEdge` from behind the `build` token to the end of the
/// statement's last binding.
pub open spec fn read_statement(input: Seq<char>) -> Option<(Statement, nat)> {
    match read_build_line(input) {
        None => None,
        Some((line, a)) => match read_bindings(input.skip(a as int)) {
            None => None,
            Some((bindings, b)) => Some((Statement { line, bindings }, a + b)),
        },
    }
}

/// Read a run of Cabin's `build` statements, consuming the blank line
/// after each one. Return the untouched suffix for the next parser.
pub open spec fn read_statements(input: Seq<char>, count: nat) -> Option<(Seq<Statement>, Seq<char>)>
    decreases count,
{
    if count == 0 {
        Some((seq![], input))
    } else {
        match read_statements(input, (count - 1) as nat) {
            Some((prev, rest)) if rest.len() >= 6 && rest.take(6) == "build "@ => {
                match read_statement(rest.skip(6)) {
                    Some((s, n)) if 6 + n < rest.len() && rest[6 + n as int] == '\n' => {
                        Some((prev.push(s), rest.skip(7 + n as int)))
                    },
                    _ => None,
                }
            },
            _ => None,
        }
    }
}

/// `ParseDefault` from behind the `default` token through the newline
/// that ends the statement: each target as its pieces, and the
/// characters consumed.  A statement with no target is an error.
pub open spec fn read_default(input: Seq<char>) -> Option<(Seq<Seq<Unit>>, nat)> {
    match read_paths(input) {
        None => None,
        Some((targets, a)) => match token(input.skip(a as int)) {
            Some((Token::Newline, b)) => if targets.len() == 0 {
                None
            } else {
                Some((targets, a + b))
            },
            _ => None,
        },
    }
}

} // verus!
