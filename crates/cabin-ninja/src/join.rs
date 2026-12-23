//! The command line Ninja hands to `CreateProcess` on Windows, with a
//! Verus proof that the C runtime's argument rules (modeled in
//! `cabin_driver::argv_model`) and its special program-name rule
//! recover the original argv. This assumes that the launch preserves
//! the command text through any code-page conversion. Executable
//! lookup and the OS command length limit are outside the model.

use vstd::prelude::*;

#[cfg(verus_only)]
use cabin_driver::argv_model::{
    body, lemma_quoted_reads_back, lemma_rep_push, plain, quoted, read, rep, scan, special,
    splits_to,
};
#[cfg(verus_only)]
use cabin_driver::dialect::{arg_texts, rsp_line};
use cabin_driver::join_args;

use crate::error::NinjaError;
#[cfg(verus_only)]
use crate::escape::{bad, has_bad};

verus! {

pub open spec fn has_nul(s: Seq<char>) -> bool {
    exists|i: int| 0 <= i < s.len() && (#[trigger] s[i]) == '\0'
}

/// A nonempty program with no embedded quote. Backslashes are literal
/// in the program token, so a trailing one must not be doubled before a
/// closing quote. A path to an executable cannot end in a separator.
pub open spec fn program_name(name: Seq<char>) -> bool {
    &&& name.len() > 0
    &&& !name.contains('"')
    &&& plain(name) || name.last() != '\\'
}

/// The two program forms Cabin emits, under the Universal CRT's
/// `parse_command_line` rules. In a bare name a space or tab ends the
/// token. Between quotes every character up to the closing quote is
/// literal, including backslashes. Only the remaining arguments use
/// the backslash and quote rules of `splits_to`.
pub open spec fn command_splits_to(line: Seq<char>, args: Seq<Seq<char>>) -> bool {
    &&& !line.contains('\0')
    &&& line.len() > 0 && args.len() > 0
    &&& {
        let name = args[0];
        let enclosed = line[0] == '"';
        let end: int = name.len() + if enclosed { 2int } else { 0int };
        &&& name.len() > 0 && !name.contains('"')
        &&& end <= line.len()
        &&& if enclosed {
            line.take(end) == seq!['"'] + name + seq!['"']
        } else {
            !name.contains(' ') && !name.contains('\t') && line.take(end) == name
        }
        &&& if args.len() == 1 {
            end == line.len()
        } else {
            end < line.len() && line[end] == ' ' && splits_to(
                line.skip(end + 1),
                args.skip(1),
            )
        }
    }
}

proof fn lemma_same_arguments(line: Seq<char>, a: Seq<Seq<char>>, b: Seq<Seq<char>>)
    requires
        splits_to(line, a),
        splits_to(line, b),
    ensures a == b,
    decreases a.len(),
{
    if a.len() > 1 {
        let used = read(line).1;
        lemma_same_arguments(line.skip((used + 1) as int), a.skip(1), b.skip(1));
    }
    if a.len() > 0 {
        assert(a =~= seq![a[0]] + a.skip(1));
        assert(b =~= seq![b[0]] + b.skip(1));
    }
}

/// Ending the program token earlier would put its delimiter inside
/// the other spelling of the name.
proof fn lemma_name_length(line: Seq<char>, a: Seq<Seq<char>>, b: Seq<Seq<char>>)
    requires
        command_splits_to(line, a),
        command_splits_to(line, b),
    ensures a[0].len() >= b[0].len(),
{
    let n = a[0].len() as int;
    if n < b[0].len() {
        if line[0] == '"' {
            assert(line.take(n + 2)[n + 1] == '"');
            assert(line.take(b[0].len() + 2int)[n + 1] == b[0][n]);
            assert(b[0].contains('"'));
        } else {
            assert(line[n] == ' ');
            assert(b[0][n] == line[n]);
            assert(b[0].contains(' '));
        }
    }
}

proof fn lemma_same_command(line: Seq<char>, a: Seq<Seq<char>>, b: Seq<Seq<char>>)
    requires
        command_splits_to(line, a),
        command_splits_to(line, b),
    ensures a == b,
{
    lemma_name_length(line, a, b);
    lemma_name_length(line, b, a);
    let end = a[0].len() + if line[0] == '"' { 2int } else { 0int };
    if line[0] == '"' {
        let prefix = line.take(end);
        assert(prefix.subrange(1, end - 1) =~= a[0]);
        assert(prefix.subrange(1, end - 1) =~= b[0]);
    }
    if a.len() > 1 {
        lemma_same_arguments(line.skip(end + 1), a.skip(1), b.skip(1));
    }
    assert(a =~= seq![a[0]] + a.skip(1));
    assert(b =~= seq![b[0]] + b.skip(1));
}

proof fn lemma_slashes(k: nat, c: char)
    requires bad(c),
    ensures !rep('\\', k).contains(c),
    decreases k,
{
    broadcast use vstd::seq_lib::lemma_seq_concat_contains_all_elements;
    if k > 0 {
        lemma_slashes((k - 1) as nat, c);
    }
}

proof fn lemma_body(s: Seq<char>, k: nat, c: char)
    requires bad(c),
    ensures body(s, k).contains(c) == s.contains(c),
    decreases s.len(),
{
    broadcast use vstd::seq_lib::lemma_seq_concat_contains_all_elements;
    if s.len() == 0 {
        lemma_slashes(2 * k, c);
    } else {
        assert(s =~= seq![s[0]] + s.skip(1));
        if s[0] == '\\' {
            lemma_body(s.skip(1), k + 1, c);
        } else {
            lemma_slashes(if s[0] == '"' { 2 * k + 1 } else { k }, c);
            lemma_body(s.skip(1), 0, c);
        }
    }
}

// A character Ninja cannot spell in a binding survives quoting exactly
// when it occurs in an argument, including the program name.
proof fn lemma_line(args: Seq<Seq<char>>, c: char)
    requires bad(c),
    ensures
        rsp_line(true, args).contains(c) == (exists|i: int|
            0 <= i < args.len() && (#[trigger] args[i]).contains(c)),
    decreases args.len(),
{
    broadcast use vstd::seq_lib::lemma_seq_concat_contains_all_elements;
    if args.len() > 0 {
        lemma_body(args[0], 0, c);
        assert(quoted(args[0]).contains(c) == args[0].contains(c));
        if args.len() > 1 {
            lemma_line(args.skip(1), c);
            assert forall|i: int| 0 <= i < args.len() && (#[trigger] args[i]).contains(c)
                implies rsp_line(true, args).contains(c) by {
                if i > 0 {
                    assert(args.skip(1)[i - 1] == args[i]);
                }
            }
            if rsp_line(true, args.skip(1)).contains(c) {
                let j = choose|j: int| 0 <= j < args.skip(1).len()
                    && (#[trigger] args.skip(1)[j]).contains(c);
                assert(args[j + 1] == args.skip(1)[j]);
            }
        }
    }
}

// No quote in the name, no backslash at the end: the program passes
// through unchanged inside the quotes.
proof fn lemma_literal_body(s: Seq<char>, k: nat)
    requires
        !s.contains('"'),
        if s.len() > 0 { s.last() != '\\' } else { k == 0 },
    ensures
        body(s, k) == rep('\\', k) + s + seq!['"'],
    decreases s.len(),
{
    if s.len() > 0 {
        vstd::seq_lib::lemma_seq_skip_contains(s, 1, '"');
        if s[0] == '\\' {
            lemma_literal_body(s.skip(1), k + 1);
            lemma_rep_push('\\', k);
            assert(rep('\\', k + 1) + s.skip(1) =~= rep('\\', k) + s);
        } else {
            lemma_literal_body(s.skip(1), 0);
            assert(rep('\\', k) + s + seq!['"'] =~= rep('\\', k) + seq![s[0]] + body(s.skip(1), 0));
        }
    }
}

proof fn lemma_command(line: Seq<char>, args: Seq<Seq<char>>)
    requires
        args.len() > 0,
        program_name(args[0]),
        !line.contains('\0'),
        line == rsp_line(true, args),
        splits_to(line, args),
    ensures
        command_splits_to(line, args),
{
    let name = args[0];
    let q = quoted(name);
    let rest = if args.len() == 1 { seq![] } else { seq![' '] + rsp_line(true, args.skip(1)) };
    assert(line =~= q + rest);
    lemma_quoted_reads_back(name);
    assert(read(q + rest) == (name, q.len()));
    assert(line.take(q.len() as int) =~= q);
    if plain(name) {
        assert(!special(name[0]));
        assert(!name.contains(' ') && !name.contains('\t'));
    } else {
        lemma_literal_body(name, 0);
        assert(q =~= seq!['"'] + name + seq!['"']);
    }
}

// The quoted directory suffix is doubled for an ordinary argument;
// the program scanner would copy both backslashes.
proof fn lemma_program_examples()
    ensures
        program_name(seq!['a', ' ', '\\', 'b']),
        command_splits_to(seq!['"', 'a', ' ', '\\', 'b', '"', ' ', '"', '"'],
            seq![seq!['a', ' ', '\\', 'b'], seq![]]),
        command_splits_to(seq!['c', 'l'], seq![seq!['c', 'l']]),
        !command_splits_to(seq!['"', 'a', ' ', '\\', '\\', '"'], seq![seq!['a', ' ', '\\']]),
{
    let spaced = seq!['"', 'a', ' ', '\\', 'b', '"', ' ', '"', '"'];
    assert(spaced.take(6) =~= seq!['"'] + seq!['a', ' ', '\\', 'b'] + seq!['"']);
    assert(spaced.skip(7) =~= seq!['"', '"']);
    assert(seq!['c', 'l'].take(2) =~= seq!['c', 'l']);
    reveal_with_fuel(scan, 3);
    reveal_with_fuel(splits_to, 2);
}

/// Whether `arg` holds a NUL.
fn contains_nul(arg: &str) -> (nul: bool)
    ensures
        nul == has_nul(arg@),
{
    for c in iter: arg.chars()
        invariant
            iter.seq() == arg@,
            forall|i: int| 0 <= i < iter.index() ==> arg@[i] != '\0',
    {
        if c == '\0' {
            assert(arg@[iter.index() as int] == '\0');
            return true;
        }
    }
    false
}

/// Join an argv into a single Windows command line, following the
/// C runtime's rules for splitting a command line into arguments, which
/// is how a program started by `CreateProcess` reads it.  This is the
/// quoting Ninja needs on Windows, where it launches commands with no
/// shell.
///
/// Returns [`NinjaError::UnquotableArgument`] for the first argument
/// containing a NUL byte (which cannot appear in a Windows command
/// line), matching `shell_join`'s contract.
///
/// Verus proves it returns `Err` exactly when an argument holds a NUL,
/// and otherwise `join_args`'s line: `windows_quote_arg`'s spelling of
/// each argument, one space between them.  That line splits back into
/// the arguments, in order, under the model's rules for arguments
/// (`splits_to`). With a program satisfying `program_name` it also
/// has exactly one reading under the separate first-token rule
/// (`command_splits_to`), down to the order and multiplicity of arguments.
/// The line has a CR or LF exactly when an argument does.
pub fn windows_join(args: &[String]) -> (r: Result<String, NinjaError>)
    ensures
        match r {
            Ok(out) => {
                &&& forall|i: int| 0 <= i < args@.len() ==> !has_nul(#[trigger] args@[i]@)
                &&& out@ == rsp_line(true, arg_texts(args@))
                &&& splits_to(out@, arg_texts(args@))
                &&& !has_nul(out@)
                &&& has_bad(out@) == (exists|i: int|
                    0 <= i < args@.len() && has_bad((#[trigger] args@[i])@))
                &&& args@.len() > 0 && program_name(args@[0]@)
                    ==> command_splits_to(out@, arg_texts(args@))
                &&& args@.len() > 0 && program_name(args@[0]@)
                    ==> forall|actual: Seq<Seq<char>>| #[trigger] command_splits_to(out@, actual)
                        ==> actual == arg_texts(args@)
            },
            Err(error) => error matches NinjaError::UnquotableArgument(arg)
                && exists|i: int| {
                    &&& 0 <= i < args@.len()
                    &&& has_nul((#[trigger] args@[i])@)
                    &&& arg@ == args@[i]@
                    &&& forall|j: int| 0 <= j < i ==> !has_nul(#[trigger] args@[j]@)
                },
        },
{
    let mut i = 0;
    while i < args.len()
        invariant
            i <= args.len(),
            forall|j: int| 0 <= j < i ==> !has_nul(#[trigger] args@[j]@),
        decreases args.len() - i,
    {
        if contains_nul(&args[i]) {
            return Err(NinjaError::UnquotableArgument(args[i].clone()));
        }
        i += 1;
    }
    let line = join_args(true, args);
    proof {
        let words = arg_texts(args@);
        lemma_line(words, '\0');
        lemma_line(words, '\r');
        lemma_line(words, '\n');
        assert forall|i: int| 0 <= i < args@.len() && has_bad((#[trigger] args@[i])@)
            implies has_bad(line@) by {
            assert(words[i] == args@[i]@);
        }
        assert forall|i: int| 0 <= i < words.len() implies {
            &&& !has_nul(#[trigger] words[i])
            &&& has_bad(words[i]) ==> exists|j: int|
                0 <= j < args@.len() && has_bad((#[trigger] args@[j])@)
        } by {
            assert(words[i] == args@[i]@);
        }
        assert(!has_nul(line@));
        assert(has_bad(line@) == (exists|j: int|
            0 <= j < args@.len() && has_bad((#[trigger] args@[j])@)));
        if words.len() > 0 && program_name(words[0]) {
            lemma_command(line@, words);
            assert forall|actual: Seq<Seq<char>>| #[trigger] command_splits_to(line@, actual)
                implies actual == words by {
                lemma_same_command(line@, words, actual);
            }
        }
    }
    Ok(line)
}

} // verus!

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;

    #[test]
    fn reports_the_first_argument_with_a_nul() {
        let args = ["cl", "", "src/one\0.c", "two\0.cpp"].map(String::from);
        assert_matches!(windows_join(&args), Err(NinjaError::UnquotableArgument(arg)) if arg == args[2]);
    }
}
