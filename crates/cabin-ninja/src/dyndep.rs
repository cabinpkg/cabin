//! The dyndep file a collation writes, with a Verus proof that Ninja
//! reads it as what each compile writes and reads.
//!
//! [`read_dyndep`] follows `DyndepParser` of Ninja's
//! `src/dyndep_parser.cc`, as read at `v1.10.0` and `v1.13.1`, on top
//! of the reading of tokens and paths in [`crate::manifest_model`]. It
//! is transcribed by hand and covers what [`render`] writes: a comment,
//! an empty line and a statement's `restat` have no reading.
//! `ninja_reads_what_a_collation_writes` runs Ninja itself.
//!
//! Not part of the model is what Ninja does with the paths it has read.
//! It takes `./a` for `a`, and refuses a file with two statements for one
//! output or with an output that `build.ninja` does not make. That the
//! rows have the distinct objects of a target's compiles is up to the
//! planner.

use vstd::prelude::*;

use crate::error::NinjaError;
use crate::escape::escape_dyndep_path;
#[cfg(verus_only)]
use crate::escape::{esc, has_bad, has_pipe, lemma_eval_units, units};
#[cfg(verus_only)]
use crate::lexer_model::*;
#[cfg(verus_only)]
use crate::manifest_model::*;
#[cfg(verus_only)]
use crate::statement::*;

verus! {

/// What the file adds to the compile that writes the object `output`.
pub(crate) struct Row<'a> {
    pub output: &'a str,
    /// The compiled interface the compile writes too.
    pub writes: Option<&'a str>,
    /// The compiled interfaces it reads.
    pub reads: Vec<&'a str>,
}

/// One statement, with its paths expanded.
#[cfg(verus_only)]
pub(crate) ghost struct Added {
    pub output: Seq<char>,
    pub writes: Seq<Seq<char>>,
    pub reads: Seq<Seq<char>>,
}

pub(crate) open spec fn strings(paths: Seq<&str>) -> Seq<Seq<char>> {
    paths.map_values(|path: &str| path@)
}

pub(crate) open spec fn added(row: Row) -> Added {
    Added {
        output: row.output@,
        writes: match row.writes {
            Some(path) => seq![path@],
            None => seq![],
        },
        reads: strings(row.reads@),
    }
}

/// The parser evaluates every path in an environment of its own, to
/// which it adds nothing.
pub(crate) open spec fn unbound() -> spec_fn(Seq<char>) -> Seq<char> {
    |name: Seq<char>| seq![]
}

/// Ninja refuses a path that is empty once it is expanded.
pub(crate) open spec fn no_empty_path(row: Added) -> bool {
    &&& row.output.len() > 0
    &&& forall|i: int| 0 <= i < row.writes.len() ==> #[trigger] row.writes[i].len() > 0
    &&& forall|i: int| 0 <= i < row.reads.len() ==> #[trigger] row.reads[i].len() > 0
}

/// `DyndepParser::ParseEdge` from behind the `build` token through the
/// newline that ends the line: one explicit output, implicit outputs
/// behind a `|`, the rule `dyndep` and implicit inputs behind a `|`.
/// More explicit outputs, an explicit input and `||`, even with nothing
/// behind it, are errors.
pub(crate) open spec fn read_row(input: Seq<char>) -> Option<(Added, nat)> {
    match read_paths(input) {
        None => None,
        Some((outputs, a)) => match read_list(input.skip(a as int), Token::Pipe) {
            None => None,
            Some((writes, b)) => match token(input.skip((a + b) as int)) {
                Some((Token::Colon, c)) => match read_ident(input.skip((a + b + c) as int)) {
                    None => None,
                    Some((rule, d)) => match read_reads(input.skip((a + b + c + d) as int)) {
                        None => None,
                        Some((reads, e)) => {
                            let row = Added {
                                output: eval(outputs[0], unbound()),
                                writes: eval_paths(writes, unbound()),
                                reads: eval_paths(reads, unbound()),
                            };
                            if outputs.len() == 1 && rule == "dyndep"@ && no_empty_path(row) {
                                Some((row, a + b + c + d + e))
                            } else {
                                None
                            }
                        },
                    },
                },
                _ => None,
            },
        },
    }
}

/// The end of the line, from behind the rule: implicit inputs alone.
pub(crate) open spec fn read_reads(input: Seq<char>) -> Option<(Seq<Seq<Unit>>, nat)> {
    match read_paths(input) {
        Some((explicit, a)) if explicit.len() == 0 => match read_list(input.skip(a as int), Token::Pipe) {
            None => None,
            Some((reads, b)) => match token(input.skip((a + b) as int)) {
                Some((Token::Newline, c)) => Some((reads, a + b + c)),
                _ => None,
            },
        },
        _ => None,
    }
}

/// The loop of `DyndepParser::Parse`: statements up to the end.
pub(crate) open spec fn read_rows(input: Seq<char>) -> Option<Seq<Added>>
    decreases input.len(),
{
    if input.len() == 0 {
        Some(seq![])
    } else if input.len() >= 6 && input.take(6) == "build "@ {
        match read_row(input.skip(6)) {
            Some((row, n)) if n <= input.len() - 6 => match read_rows(input.skip(6 + n as int)) {
                Some(more) => Some(seq![row] + more),
                None => None,
            },
            _ => None,
        }
    } else {
        None
    }
}

/// `DyndepParser::Parse` on a whole file. Its first statement gives the
/// version: every version of Ninja that reads such a file accepts `1`.
pub(crate) open spec fn read_dyndep(text: Seq<char>) -> Option<Seq<Added>> {
    match read_let(text) {
        Some((name, version, n)) if name == "ninja_dyndep_version"@
            && eval(version, unbound()) == "1"@ => read_rows(text.skip(n as int)),
        _ => None,
    }
}

// The file as written.

spec fn list_text(paths: Seq<Seq<char>>) -> Seq<char> {
    if paths.len() == 0 { seq![] } else { seq![' ', '|'] + spaced(paths) }
}

spec fn behind_reads(row: Added, rest: Seq<char>) -> Seq<char> {
    list_text(row.reads) + (seq!['\n'] + rest)
}

spec fn behind_writes(row: Added, rest: Seq<char>) -> Seq<char> {
    seq![':', ' '] + ("dyndep"@ + behind_reads(row, rest))
}

spec fn row_text(row: Added) -> Seq<char> {
    "build"@ + spaced(seq![row.output]) + list_text(row.writes) + seq![':', ' '] + "dyndep"@
        + list_text(row.reads) + seq!['\n']
}

/// A path a dyndep file can hold, where no variable stands for `|`.
pub(crate) open spec fn holdable(path: Seq<char>) -> bool {
    spellable(path) && !has_pipe(path)
}

pub(crate) open spec fn all_holdable(paths: Seq<Seq<char>>) -> bool {
    forall|i: int| 0 <= i < paths.len() ==> holdable(#[trigger] paths[i])
}

pub(crate) open spec fn row_holdable(row: Added) -> bool {
    holdable(row.output) && all_holdable(row.writes) && all_holdable(row.reads)
}

/// A list behind its separator, from where the space in front of the
/// separator is skipped, up to the token that ends it.
proof fn lemma_read_list(paths: Seq<Seq<char>>, end: Seq<char>)
    requires
        all_spellable(paths),
        end.len() > 0,
        end[0] == ':' || end[0] == '\n',
    ensures
        ({
            let input = if paths.len() == 0 { end } else { (list_text(paths) + end).skip(1) };
            let n = input.len() - end.len();
            &&& n >= 0
            &&& input.len() > 0 && ends_list(input[0])
            &&& eat_whitespace(input) == 0
            &&& list_text(paths) + end == if paths.len() == 0 { input } else { seq![' '] + input }
            &&& read_list(input, Token::Pipe) == Some((pieces(paths), n as nat))
            &&& input.skip(n) == end
        }),
{
    hide(read_paths);
    hide(esc);
    hide(units);
    hide(spellable);
    hide(spaced);
    if paths.len() == 0 {
        assert(list_text(paths) + end =~= end);
        assert(end.skip(0) =~= end);
        assert(pieces(paths) =~= Seq::<Seq<Unit>>::empty());
        assert(run(end, 0, |c: char| c == ' ') == 0);
    } else {
        lemma_read_spaced(paths, Seq::<char>::empty(), end);
        lemma_spaced_front(paths);
        let tail = spaced(paths).skip(1) + end;
        let input = (list_text(paths) + end).skip(1);
        assert(input =~= seq!['|', ' '] + tail);
        assert(list_text(paths) + end =~= seq![' '] + input);
        assert(tail =~= esc(paths[0], true) + (spaced(paths.skip(1)) + end));
        lemma_spelling_starts(paths[0], spaced(paths.skip(1)) + end);
        lemma_token_pipe(tail);
        assert(input.skip(2) =~= tail);
        assert(spaced(paths).skip(1) + Seq::<char>::empty() + end =~= tail);
        assert(input.skip(input.len() - end.len()) =~= end);
        lemma_eat_solid(input);
    }
}

/// The parts of a line, each read where the one before it ends.
proof fn lemma_read_row(
    input: Seq<char>, outputs: Seq<Seq<Unit>>, a: nat, writes: Seq<Seq<Unit>>, b: nat, c: nat, d: nat,
    reads: Seq<Seq<Unit>>, e: nat,
)
    requires
        read_paths(input) == Some((outputs, a)),
        outputs.len() == 1,
        read_list(input.skip(a as int), Token::Pipe) == Some((writes, b)),
        token(input.skip((a + b) as int)) == Some((Token::Colon, c)),
        read_ident(input.skip((a + b + c) as int)) == Some(("dyndep"@, d)),
        read_reads(input.skip((a + b + c + d) as int)) == Some((reads, e)),
        no_empty_path(Added {
            output: eval(outputs[0], unbound()),
            writes: eval_paths(writes, unbound()),
            reads: eval_paths(reads, unbound()),
        }),
    ensures
        read_row(input) == Some((
            Added {
                output: eval(outputs[0], unbound()),
                writes: eval_paths(writes, unbound()),
                reads: eval_paths(reads, unbound()),
            },
            a + b + c + d + e,
        )),
{
}

/// From the first thing behind the rule and its space.
proof fn lemma_read_reads(reads: Seq<Seq<char>>, rest: Seq<char>)
    requires
        all_spellable(reads),
    ensures
        ({
            let behind = list_text(reads) + (seq!['\n'] + rest);
            let input = behind.skip(eat_whitespace(behind) as int);
            &&& behind.len() > 0 && !is_name_char(behind[0], true)
            &&& eat_whitespace(behind) <= behind.len()
            &&& input.len() > rest.len()
            &&& read_reads(input) == Some((pieces(reads), (input.len() - rest.len()) as nat))
        }),
{
    hide(read_paths);
    hide(token);
    hide(eat_whitespace);
    hide(spaced);
    hide(spellable);
    let newline = seq!['\n'] + rest;
    let behind = list_text(reads) + newline;
    lemma_read_list(reads, newline);
    let input = if reads.len() == 0 { newline } else { behind.skip(1) };
    if reads.len() != 0 {
        lemma_eat_space(input);
    }
    assert(behind.skip(eat_whitespace(behind) as int) =~= input);
    lemma_read_no_paths(input);
    assert(input.skip(0) =~= input);
    let n = (input.len() - newline.len()) as nat;
    assert(input.skip((0 + n) as int) =~= newline);
    lemma_token_newline(rest);
}

/// The pieces of a row's paths mean those paths, and no path is empty.
proof fn lemma_row_means(row: Added)
    requires
        row_holdable(row),
    ensures
        eval(units(row.output, true), unbound()) == row.output,
        eval_paths(pieces(row.writes), unbound()) == row.writes,
        eval_paths(pieces(row.reads), unbound()) == row.reads,
        no_empty_path(row),
{
    lemma_eval_paths(row.writes, unbound());
    lemma_eval_paths(row.reads, unbound());
    lemma_eval_units(row.output, true, unbound());
}

#[verifier::spinoff_prover]
proof fn lemma_row_reads(row: Added, rest: Seq<char>)
    requires
        row_holdable(row),
    ensures
        row_text(row).len() >= 6,
        row_text(row).take(6) == "build "@,
        read_row(row_text(row).skip(6) + rest) == Some((row, (row_text(row).len() - 6) as nat)),
{
    hide(read_paths);
    hide(read_list);
    hide(read_reads);
    hide(read_row);
    hide(eat_whitespace);
    hide(token);
    hide(read_ident);
    hide(esc);
    hide(units);
    hide(spellable);
    hide(eval);
    hide(eval_paths);
    hide(no_empty_path);
    hide(list_text);
    hide(spaced);
    hide(is_name_char);
    reveal_strlit("build");
    reveal_strlit("build ");
    reveal_strlit("dyndep");
    let none = Seq::<Seq<char>>::empty();
    let output = esc(row.output, true);
    assert(spaced(none) =~= Seq::<char>::empty()) by {
        reveal_with_fuel(spaced, 1);
    }
    assert(spaced(seq![row.output]) =~= seq![' '] + output) by {
        lemma_spaced_front(seq![row.output]);
        assert(seq![row.output].skip(1) =~= none);
    }
    lemma_row_means(row);
    let end = behind_reads(row, rest);
    let name = "dyndep"@ + end;
    let colon = behind_writes(row, rest);
    let input = row_text(row).skip(6) + rest;
    let writes = list_text(row.writes);
    assert(row_text(row).take(6) =~= "build "@);
    assert(input =~= output + (writes + colon));
    // The output.
    lemma_read_list(row.writes, colon);
    let pad = if row.writes.len() == 0 { Seq::<char>::empty() } else { seq![' '] };
    let from_writes = if row.writes.len() == 0 { colon } else { (writes + colon).skip(1) };
    assert(input =~= output + spaced(none) + pad + from_writes);
    lemma_read_paths(row.output, none, pad, from_writes);
    let outputs = seq![units(row.output, true)] + pieces(none);
    let a = (output.len() + pad.len()) as nat;
    assert(input.skip(a as int) =~= from_writes);
    // What the compile writes too.
    let b = (from_writes.len() - colon.len()) as nat;
    lemma_skip_on(input, a, from_writes, b, colon);
    // The rule.
    lemma_eat_solid(name);
    lemma_token_colon(name);
    assert(colon.skip(2) =~= name);
    lemma_skip_on(input, a + b, colon, 2, name);
    lemma_read_reads(row.reads, rest);
    assert(is_name("dyndep"@)) by {
        reveal(is_name_char);
    }
    lemma_read_ident("dyndep"@, end);
    let d = (6 + eat_whitespace(end)) as nat;
    // What it reads.
    let from_reads = end.skip(eat_whitespace(end) as int);
    assert(name.skip(d as int) =~= from_reads);
    lemma_skip_on(input, a + b + 2, name, d, from_reads);
    let e = (from_reads.len() - rest.len()) as nat;
    lemma_read_row(input, outputs, a, pieces(row.writes), b, 2, d, pieces(row.reads), e);
    assert(row_text(row).len() == 5 + 1 + output.len() + writes.len() + 2 + 6 + list_text(row.reads).len() + 1);
}

pub(crate) open spec fn all_added(rows: Seq<Row>) -> Seq<Added> {
    rows.map_values(|row: Row| added(row))
}

/// The statements of `rows` in front of `rest` read as the rows and
/// what `rest` reads as.
spec fn body_reads(body: Seq<char>, rows: Seq<Added>) -> bool {
    forall|rest: Seq<char>| #[trigger] read_rows(body + rest) == match read_rows(rest) {
        Some(more) => Some(rows + more),
        None => None,
    }
}

proof fn lemma_body_push(body: Seq<char>, rows: Seq<Added>, row: Added)
    requires
        body_reads(body, rows),
        row_holdable(row),
    ensures
        body_reads(body + row_text(row), rows.push(row)),
{
    hide(read_row);
    let line = row_text(row);
    assert forall|rest: Seq<char>| #[trigger] read_rows(body + line + rest) == match read_rows(rest) {
        Some(more) => Some(rows.push(row) + more),
        None => None,
    } by {
        let tail = line + rest;
        assert(body + line + rest =~= body + tail);
        lemma_row_reads(row, rest);
        assert(tail.take(6) =~= line.take(6));
        assert(tail.skip(6) =~= line.skip(6) + rest);
        assert(tail.skip(line.len() as int) =~= rest);
        if let Some(more) = read_rows(rest) {
            assert(rows + (seq![row] + more) =~= rows.push(row) + more);
        }
    }
}

fn write_path(out: &mut String, path: &str) -> (r: Result<(), NinjaError>)
    ensures
        r is Ok ==> holdable(path@) && final(out)@ == old(out)@ + seq![' '] + esc(path@, true),
        r is Err <==> !holdable(path@),
{
    if path.is_empty() {
        return Err(NinjaError::EmptyPath);
    }
    let spelling = escape_dyndep_path(path)?;
    out.push(' ');
    out.push_str(spelling.as_str());
    Ok(())
}

fn write_list(out: &mut String, paths: &[&str]) -> (r: Result<(), NinjaError>)
    ensures
        r is Ok ==> all_holdable(strings(paths@))
            && final(out)@ == old(out)@ + list_text(strings(paths@)),
        r is Err ==> !all_holdable(strings(paths@)),
{
    let ghost all = strings(paths@);
    if paths.is_empty() {
        assert(out@ + list_text(all) =~= out@);
        return Ok(());
    }
    out.push_str(" |");
    let ghost start = out@;
    proof { reveal_strlit(" |"); }
    for path in iter: paths
        invariant
            all == strings(paths@),
            all_holdable(all.take(iter.index())),
            out@ == start + spaced(all.take(iter.index())),
    {
        proof {
            let done = all.take(iter.index() + 1);
            assert(done.drop_last() =~= all.take(iter.index()));
            assert(done.last() == path@);
            assert(all[iter.index()] == path@);
        }
        let ghost before = out@;
        write_path(out, path)?;
        assert(out@ =~= start + spaced(all.take(iter.index() + 1)));
    }
    assert(all.take(all.len() as int) =~= all);
    assert(out@ =~= old(out)@ + list_text(all));
    Ok(())
}

fn write_row(out: &mut String, row: &Row) -> (r: Result<(), NinjaError>)
    ensures
        r is Ok ==> row_holdable(added(*row)) && final(out)@ == old(out)@ + row_text(added(*row)),
        r is Err ==> !row_holdable(added(*row)),
{
    let ghost all = added(*row);
    out.push_str("build");
    write_path(out, row.output)?;
    proof {
        let own = seq![all.output];
        assert(own.drop_last() =~= Seq::<Seq<char>>::empty());
        reveal_with_fuel(spaced, 2);
        assert(spaced(own) =~= seq![' '] + esc(all.output, true));
    }
    if let Some(path) = row.writes {
        let paths = [path];
        assert(strings(paths@) =~= all.writes);
        write_list(out, &paths)?;
    }
    out.push_str(": dyndep");
    write_list(out, &row.reads)?;
    out.push('\n');
    proof {
        reveal_strlit("build");
        reveal_strlit(": dyndep");
        reveal_strlit("dyndep");
        assert(out@ =~= old(out)@ + row_text(all));
    }
    Ok(())
}

/// The dyndep file that says `rows`.
///
/// # Errors
/// When a path is empty, or holds a character with no spelling.
pub(crate) fn render(rows: &[Row]) -> (r: Result<String, NinjaError>)
    ensures
        match r {
            Ok(text) => read_dyndep(text@) == Some(all_added(rows@)),
            Err(_) => exists|i: int| 0 <= i < rows@.len() && !row_holdable(added(#[trigger] rows@[i])),
        },
{
    let mut out = "ninja_dyndep_version = 1\n".to_owned();
    let ghost header = out@;
    let ghost body = Seq::<char>::empty();
    assert(header + body =~= header);
    assert(body_reads(body, all_added(rows@.take(0)))) by {
        assert forall|rest: Seq<char>| #[trigger] read_rows(body + rest) == match read_rows(rest) {
            Some(more) => Some(all_added(rows@.take(0)) + more),
            None => None,
        } by {
            assert(body + rest =~= rest);
            if let Some(more) = read_rows(rest) {
                assert(all_added(rows@.take(0)) + more =~= more);
            }
        }
    }
    for row in iter: rows
        invariant
            out@ == header + body,
            body_reads(body, all_added(rows@.take(iter.index()))),
    {
        assert(rows@[iter.index()] == *row);
        write_row(&mut out, row)?;
        proof {
            let i = iter.index();
            lemma_body_push(body, all_added(rows@.take(i)), added(*row));
            assert(all_added(rows@.take(i)).push(added(*row)) =~= all_added(rows@.take(i + 1)));
            body = body + row_text(added(*row));
        }
        assert(out@ =~= header + body);
    }
    proof {
        assert(rows@.take(rows@.len() as int) =~= rows@);
        assert(body + Seq::<char>::empty() =~= body);
        assert(all_added(rows@) + Seq::<Added>::empty() =~= all_added(rows@));
        lemma_header(body);
        assert(header.len() == 25 && (header + body).skip(25) =~= body) by {
            reveal_strlit("ninja_dyndep_version = 1\n");
        }
    }
    Ok(out)
}

proof fn lemma_header(rest: Seq<char>)
    ensures
        read_let("ninja_dyndep_version = 1\n"@ + rest) matches Some((name, version, n))
            && name == "ninja_dyndep_version"@ && eval(version, unbound()) == "1"@ && n == 25,
{
    reveal_strlit("ninja_dyndep_version = 1\n");
    reveal_strlit("ninja_dyndep_version");
    reveal_strlit("1");
    let name = "ninja_dyndep_version"@;
    let value = "1"@;
    assert(is_name(name));
    assert(!has_bad(value));
    reveal_with_fuel(esc, 2);
    assert(esc(value, false) =~= value);
    lemma_read_let(name, value, rest);
    lemma_eval_units(value, false, unbound());
    assert("ninja_dyndep_version = 1\n"@ + rest
        =~= name + seq![' ', '=', ' '] + esc(value, false) + seq!['\n'] + rest);
}

} // verus!

#[cfg(test)]
mod tests {
    use assert_cmd::Command;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;

    use super::*;

    /// `read_dyndep` is a model of Ninja's parser. In a dry run the real
    /// `ninja` compiles what the default needs only through the file.
    #[test]
    fn ninja_reads_what_a_collation_writes() {
        let interface = "m $x: y.pcm";
        let rows = [
            Row {
                output: "use.o",
                writes: None,
                reads: vec![interface],
            },
            Row {
                output: "decl.o",
                writes: Some(interface),
                reads: Vec::new(),
            },
        ];
        let dir = TempDir::new().unwrap();
        dir.child("x.dd")
            .write_str(&render(&rows).unwrap())
            .unwrap();
        dir.child("build.ninja")
            .write_str(
                "rule cc
  command = compile $out
  dyndep = x.dd
build use.o: cc || x.dd
build decl.o: cc || x.dd
default use.o
",
            )
            .unwrap();
        let ran = Command::new("ninja")
            .current_dir(dir.path())
            .args(["-n", "-v"])
            .assert()
            .success();
        let printed = String::from_utf8(ran.get_output().stdout.clone()).unwrap();
        let commands: Vec<&str> = printed
            .lines()
            .filter_map(|line| line.split_once("] ").map(|(_, command)| command))
            .collect();
        assert_eq!(commands, ["compile decl.o", "compile use.o"]);
    }

    #[test]
    fn a_path_that_would_change_the_statement_is_refused() {
        let render = |output, writes, read| {
            render(&[Row {
                output,
                writes,
                reads: vec![read],
            }])
        };
        assert!(render("a.o", Some("a.pcm"), "b.pcm").is_ok());
        assert!(matches!(
            render("", None, "b.pcm"),
            Err(NinjaError::EmptyPath)
        ));
        assert!(matches!(
            render("a.o", Some("a|.pcm"), "b.pcm"),
            Err(NinjaError::DyndepPathHasPipe(_))
        ));
        assert!(matches!(
            render("a.o", None, "b\n.pcm"),
            Err(NinjaError::PathHasNewline(_))
        ));
    }
}
