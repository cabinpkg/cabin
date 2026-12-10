//! A model of how GNU-style tools split a response file into arguments,
//! and the spelling [`crate::Dialect::response_file_args`] gives an
//! argument in it, for the proof that the one reads back as the other.
//! It is spec-only: nothing here runs, and `cargo build` erases it.
//!
//! The model follows libiberty's `buildargv` (`argv.c`, read by GCC and
//! binutils) and LLVM's `TokenizeGNUCommandLine` (`CommandLine.cpp`, read
//! by Clang and `llvm-ar`) for the rules the spelling can reach.  Outside
//! quotes a backslash makes the next character literal, a separator ends
//! the argument, and `'` or `"` opens a span that the same quote closes
//! and in which the model takes every character literally; any other
//! character is literal.  The reader takes the set of separators as a
//! parameter: libiberty's are space, tab, newline, vertical tab, form
//! feed, and carriage return; LLVM's are space, tab, carriage return,
//! and newline.  The readers differ in two reachable rules.  `drop_nl`
//! selects the first: libiberty since GCC 15 drops a newline that
//! follows a backslash, where older libiberty and LLVM keep it.
//! `drop_empty` selects the second: libiberty keeps an empty token such
//! as `''` as an empty argument, and so does LLVM 23 or later, where
//! LLVM before that (llvm/llvm-project#187566) yields no argument for
//! it.  They also differ in what a backslash means inside a span, and in
//! a lone backslash that ends the input (LLVM keeps it, libiberty drops
//! it); the spelling produces neither, since it quotes only to spell the
//! empty argument, as `''`, and it never ends in a lone backslash.
//!
//! The model is transcribed by hand: the proof shows agreement with it,
//! and on Linux a CLI test sends paths with a space and a quote through
//! the response files of the real archiver and linker.  It stops at the
//! split: both readers go on to read an argument that begins with `@`
//! as another response file, and the spelling leaves `@` as it is.

use vstd::prelude::*;

verus! {

/// What reading one argument does with the input `s`, when `quote` is
/// the quote that is open, if any.  It returns the argument's characters
/// and the number of characters consumed.  A backslash that ends the
/// input stands for itself.
pub open spec fn read(
    sep: Set<char>,
    drop_nl: bool,
    s: Seq<char>,
    quote: Option<char>,
) -> (Seq<char>, nat)
    decreases s.len(),
{
    if s.len() == 0 {
        (seq![], 0)
    } else if quote is Some {
        let (text, used) = read(
            sep,
            drop_nl,
            s.skip(1),
            if s[0] == quote.unwrap() {
                None
            } else {
                quote
            },
        );
        if s[0] == quote.unwrap() {
            (text, 1 + used)
        } else {
            (seq![s[0]] + text, 1 + used)
        }
    } else if sep.contains(s[0]) {
        (seq![], 0)
    } else if s[0] == '\\' && s.len() > 1 {
        let (text, used) = read(sep, drop_nl, s.skip(2), None);
        if drop_nl && s[1] == '\n' {
            (text, 2 + used)
        } else {
            (seq![s[1]] + text, 2 + used)
        }
    } else if s[0] == '\'' || s[0] == '"' {
        let (text, used) = read(sep, drop_nl, s.skip(1), Some(s[0]));
        (text, 1 + used)
    } else {
        let (text, used) = read(sep, drop_nl, s.skip(1), None);
        (seq![s[0]] + text, 1 + used)
    }
}

/// `s` splits into `args`: the reader skips separators, reads an
/// argument, and repeats until the input ends.  A reader that drops
/// empty tokens (`drop_empty`) yields nothing for an empty argument.
pub open spec fn split(
    sep: Set<char>,
    drop_nl: bool,
    drop_empty: bool,
    s: Seq<char>,
) -> Seq<Seq<char>>
    decreases s.len(),
{
    if s.len() == 0 {
        seq![]
    } else if sep.contains(s[0]) {
        split(sep, drop_nl, drop_empty, s.skip(1))
    } else {
        let (arg, used) = read(sep, drop_nl, s, None);
        if 0 < used && used <= s.len() {
            let rest = split(sep, drop_nl, drop_empty, s.skip(used as int));
            if drop_empty && arg.len() == 0 {
                rest
            } else {
                seq![arg] + rest
            }
        } else {
            seq![]
        }
    }
}

// The spelling.

/// The characters the spelling puts a backslash before: ASCII
/// whitespace, vertical tab, both quotes, and backslash.
pub open spec fn escaped(c: char) -> bool {
    c == ' ' || c == '\t' || c == '\n' || c == '\x0b' || c == '\x0c' || c == '\r' || c == '\''
        || c == '"' || c == '\\'
}

/// The spelling of one character.
pub open spec fn esc(c: char) -> Seq<char> {
    if escaped(c) {
        seq!['\\', c]
    } else {
        seq![c]
    }
}

pub open spec fn spelled_chars(a: Seq<char>) -> Seq<char>
    decreases a.len(),
{
    if a.len() == 0 {
        seq![]
    } else {
        esc(a[0]) + spelled_chars(a.skip(1))
    }
}

/// What the GNU form appends for the argument `a`: each character
/// spelled, or `''` for the empty argument.
pub open spec fn spelled(a: Seq<char>) -> Seq<char> {
    if a.len() == 0 {
        seq!['\'', '\'']
    } else {
        spelled_chars(a)
    }
}

/// `sep` is a set of separators that either reader can have: it holds
/// the space and only escaped whitespace.  A quote or a backslash
/// separates in neither reader.
pub open spec fn separators(sep: Set<char>) -> bool {
    &&& sep.contains(' ')
    &&& forall|c: char| (#[trigger] sep.contains(c)) ==> escaped(c) && c != '\'' && c != '"' && c != '\\'
}

/// libiberty's separators and LLVM's are sets the theorems cover.
proof fn lemma_real_separators()
    ensures
        separators(set![' ', '\t', '\n', '\x0b', '\x0c', '\r']),
        separators(set![' ', '\t', '\r', '\n']),
{
}

/// Reading `spelled(a)` followed by a separator or the end of the input
/// gives `a` and consumes exactly the spelling, for every set of
/// separators and, when the reader drops a newline after a backslash,
/// for every argument without a newline.
pub open spec fn spelling_reads_back(a: Seq<char>) -> bool {
    forall|sep: Set<char>, drop_nl: bool, rest: Seq<char>|
        separators(sep) && (rest.len() == 0 || sep.contains(rest[0])) && (drop_nl ==> !a.contains('\n'))
            ==> read(sep, drop_nl, spelled(a) + rest, None) == (a, spelled(a).len())
}

/// What the reader gives back for an argument that starts with a
/// newline under libiberty's rule.
proof fn lemma_libiberty_drops_newline(sep: Set<char>)
    requires
        separators(sep),
    ensures
        read(sep, true, spelled(seq!['\n']), None).0 == Seq::<char>::empty(),
        read(sep, false, spelled(seq!['\n']), None).0 == seq!['\n'],
{
    reveal_with_fuel(read, 3);
    reveal_with_fuel(spelled_chars, 2);
    assert(!sep.contains('\\'));
}

/// A reader that drops empty tokens yields no argument for the spelling
/// of the empty argument, where one that keeps them yields it.
proof fn lemma_llvm_drops_empty(sep: Set<char>, drop_nl: bool)
    requires
        separators(sep),
    ensures
        split(sep, drop_nl, true, spelled(seq![])) == Seq::<Seq<char>>::empty(),
        split(sep, drop_nl, false, spelled(seq![])) == seq![Seq::<char>::empty()],
{
    let e = Seq::<char>::empty();
    lemma_spelled_reads_back(e);
    let s = spelled(e);
    assert(s + e =~= s);
    assert(read(sep, drop_nl, s, None) == (e, 2nat));
    assert(!sep.contains('\''));
    assert(s.skip(2) =~= e);
    reveal_with_fuel(split, 2);
}

proof fn lemma_chars_read_back(
    sep: Set<char>,
    drop_nl: bool,
    a: Seq<char>,
    rest: Seq<char>,
)
    requires
        separators(sep),
        rest.len() == 0 || sep.contains(rest[0]),
        drop_nl ==> !a.contains('\n'),
    ensures
        read(sep, drop_nl, spelled_chars(a) + rest, None) == (a, spelled_chars(a).len()),
    decreases a.len(),
{
    if a.len() == 0 {
        assert(spelled_chars(a) + rest =~= rest);
        if rest.len() > 0 {
            assert(sep.contains(rest[0]));
        }
    } else {
        let c = a[0];
        let tail = a.skip(1);
        assert(drop_nl ==> !tail.contains('\n')) by {
            if drop_nl && tail.contains('\n') {
                let i = choose|i: int| 0 <= i < tail.len() && tail[i] == '\n';
                assert(a[i + 1] == '\n');
                assert(a.contains('\n'));
            }
        }
        lemma_chars_read_back(sep, drop_nl, tail, rest);
        let whole = esc(c) + spelled_chars(tail) + rest;
        assert(spelled_chars(a) + rest =~= whole);
        if escaped(c) {
            assert(c != '\n' || !drop_nl) by {
                assert(a[0] == c);
            }
            assert(!sep.contains('\\'));
            assert(whole.skip(2) =~= spelled_chars(tail) + rest);
            assert(whole.len() > 1);
        } else {
            assert(!sep.contains(c));
            assert(whole.skip(1) =~= spelled_chars(tail) + rest);
        }
        assert(seq![c] + tail =~= a);
    }
}

/// The spelling of any argument reads back as that argument.
pub proof fn lemma_spelled_reads_back(a: Seq<char>)
    ensures
        spelling_reads_back(a),
{
    assert forall|sep: Set<char>, drop_nl: bool, rest: Seq<char>|
        separators(sep) && (rest.len() == 0 || sep.contains(rest[0])) && (drop_nl ==> !a.contains('\n'))
            implies read(sep, drop_nl, spelled(a) + rest, None) == (a, spelled(a).len()) by {
        if a.len() == 0 {
            let s = seq!['\'', '\''] + rest;
            assert(!sep.contains('\''));
            assert(a =~= Seq::<char>::empty());
            assert(s[1] == '\'');
            assert(s.skip(1)[0] == '\'');
            assert(s.len() > 1);
            assert(spelled(a) == seq!['\'', '\'']);
            reveal_with_fuel(read, 3);
            assert(s.skip(1) =~= seq!['\''] + rest);
            assert(s.skip(2) =~= rest);
            assert((seq!['\''] + rest).skip(1) =~= rest);
            if rest.len() > 0 {
                assert(sep.contains(rest[0]));
            }
        } else {
            lemma_chars_read_back(sep, drop_nl, a, rest);
        }
    }
}

/// Several arguments, each spelled, with one space between them and
/// nothing after the last.
pub open spec fn gnu_line(args: Seq<Seq<char>>) -> Seq<char>
    decreases args.len(),
{
    if args.len() == 0 {
        seq![]
    } else if args.len() == 1 {
        spelled(args[0])
    } else {
        spelled(args[0]) + seq![' '] + gnu_line(args.skip(1))
    }
}

/// The arguments split back out of their line, for every set of
/// separators, for every list of arguments without a newline when the
/// reader drops a newline after a backslash, and without an empty
/// argument when it drops empty tokens.
pub proof fn lemma_line_splits(
    sep: Set<char>,
    drop_nl: bool,
    drop_empty: bool,
    args: Seq<Seq<char>>,
)
    requires
        separators(sep),
        forall|i: int| 0 <= i < args.len() ==> (drop_nl ==> !(#[trigger] args[i]).contains('\n')),
        forall|i: int| 0 <= i < args.len() ==> (drop_empty ==> (#[trigger] args[i]).len() > 0),
    ensures
        split(sep, drop_nl, drop_empty, gnu_line(args)) == args,
    decreases args.len(),
{
    if args.len() > 0 {
        let a = args[0];
        lemma_spelled_reads_back(a);
        let sp = spelled(a);
        let tail = args.skip(1);
        let rest = if args.len() == 1 {
            Seq::<char>::empty()
        } else {
            seq![' '] + gnu_line(tail)
        };
        assert(gnu_line(args) =~= sp + rest);
        assert(rest.len() == 0 || sep.contains(rest[0]));
        assert(sep.contains(sp[0]) == false) by {
            lemma_spelled_head(sep, a);
        }
        assert((sp + rest).skip(sp.len() as int) =~= rest);
        assert(read(sep, drop_nl, sp + rest, None) == (a, sp.len()));
        if args.len() > 1 {
            assert(rest.skip(1) =~= gnu_line(tail));
            assert forall|i: int| 0 <= i < tail.len() implies !drop_nl || !(
            #[trigger] tail[i]).contains('\n') by {
                assert(tail[i] == args[i + 1]);
            }
            assert forall|i: int| 0 <= i < tail.len() implies !drop_empty || (
            #[trigger] tail[i]).len() > 0 by {
                assert(tail[i] == args[i + 1]);
            }
            lemma_line_splits(sep, drop_nl, drop_empty, tail);
            assert(split(sep, drop_nl, drop_empty, rest) == split(
                sep,
                drop_nl,
                drop_empty,
                gnu_line(tail),
            ));
            assert(args =~= seq![a] + tail);
        } else {
            assert(split(sep, drop_nl, drop_empty, rest) == Seq::<Seq<char>>::empty());
            assert(args =~= seq![a]);
        }
    }
}

/// A spelling never starts with a separator.
proof fn lemma_spelled_head(sep: Set<char>, a: Seq<char>)
    requires
        separators(sep),
    ensures
        spelled(a).len() > 0,
        !sep.contains(spelled(a)[0]),
{
    if a.len() == 0 {
    } else {
        assert(spelled_chars(a) =~= esc(a[0]) + spelled_chars(a.skip(1)));
        assert(spelled(a)[0] == esc(a[0])[0]);
    }
}

// Concrete facts, so that a wrong model or spelling cannot hide behind
// the general statement.

proof fn lemma_examples()
    ensures
        spelled(seq![]) == seq!['\'', '\''],
        spelled(seq!['a', ' ', 'b']) == seq!['a', '\\', ' ', 'b'],
        spelled(seq!['\'', '"', '\\']) == seq!['\\', '\'', '\\', '"', '\\', '\\'],
        spelled(seq!['\n', '\x0b']) == seq!['\\', '\n', '\\', '\x0b'],
        gnu_line(seq![seq!['a'], seq![], seq!['b', ' ']]) == seq![
            'a', ' ', '\'', '\'', ' ', 'b', '\\', ' ',
        ],
{
    reveal_with_fuel(spelled_chars, 4);
    reveal_with_fuel(gnu_line, 4);
}

} // verus!
