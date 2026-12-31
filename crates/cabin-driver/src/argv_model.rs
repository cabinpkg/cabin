//! A model of how the Microsoft C runtime splits a command line into
//! arguments after the program name, and the spelling
//! [`crate::windows_quote_arg`] gives an argument, for the proof that the
//! one reads back as the other.  It is spec-only:
//! nothing here runs, and `cargo build` erases it.
//!
//! The model follows the rules of Microsoft's "Parsing C command-line
//! arguments" and the `parse_command_line` of the Universal CRT
//! (`argv_parsing.cpp`), which read one argument as follows: a run of `n`
//! backslashes before a double quote stands for `n / 2` backslashes; an
//! even `n` makes the quote a delimiter that toggles quoting, except that
//! inside quotes a quote followed by a quote is one literal quote, and an
//! odd `n` makes it a literal quote; any other backslash is literal; the
//! argument ends at a space or tab outside quotes, or at the end of the
//! input.  `cl` reads a response file by the same rules, but there other
//! Unicode spaces, such as U+3000, end an argument too.  The model lets
//! every character outside ASCII end one, so the proof holds for any reader
//! that takes some of them for a space.  The program name, the first token,
//! follows other rules and is not modeled.  The model is transcribed by
//! hand: the proof shows agreement with these rules as written, and CLI
//! tests pass defines with spaces, quotes, and backslashes, and a directory
//! with U+3000 in a response file, to the compiler a Windows host selects.

use vstd::{prelude::*, seq_lib::lemma_concat_associative};

verus! {

// The runtime's rules.

/// `n` copies of `c`.
pub open spec fn rep(c: char, n: nat) -> Seq<char>
    decreases n,
{
    if n == 0 {
        seq![]
    } else {
        seq![c] + rep(c, (n - 1) as nat)
    }
}

pub open spec fn is_blank(c: char) -> bool {
    c == ' ' || c == '\t' || c > '\x7f'
}

/// What reading one argument does with the input `s` after `pending`
/// backslashes, which have been counted and not yet decided, when
/// `quoted` says whether a quote is open.  It returns the argument's
/// characters and the number of characters consumed, `pending` included.
pub open spec fn scan(s: Seq<char>, pending: nat, quoted: bool) -> (Seq<char>, nat)
    decreases s.len(),
{
    if s.len() == 0 {
        (rep('\\', pending), pending)
    } else if s[0] == '\\' {
        scan(s.skip(1), pending + 1, quoted)
    } else if s[0] == '"' {
        let half = rep('\\', pending / 2);
        if pending % 2 == 1 {
            let (text, used) = scan(s.skip(1), 0, quoted);
            (half + seq!['"'] + text, pending + 1 + used)
        } else if quoted && s.len() > 1 && s[1] == '"' {
            let (text, used) = scan(s.skip(2), 0, quoted);
            (half + seq!['"'] + text, pending + 2 + used)
        } else {
            let (text, used) = scan(s.skip(1), 0, !quoted);
            (half + text, pending + 1 + used)
        }
    } else if !quoted && is_blank(s[0]) {
        (rep('\\', pending), pending)
    } else {
        let (text, used) = scan(s.skip(1), 0, quoted);
        (rep('\\', pending) + seq![s[0]] + text, pending + 1 + used)
    }
}

/// The first argument of `s`, which starts at a character that is not
/// blank, and the number of characters it takes.
pub open spec fn read(s: Seq<char>) -> (Seq<char>, nat) {
    scan(s, 0, false)
}

/// `s` splits into `args` under the model of the C runtime's rules for
/// arguments: reading starts at a character that is not blank,
/// gives the first argument, and ends at a space that begins the rest,
/// or at the end of `s` after the last argument.  The first token of a
/// real command line, the program name, is read by other rules; this
/// applies the rules for arguments to it.
pub open spec fn splits_to(s: Seq<char>, args: Seq<Seq<char>>) -> bool
    decreases args.len(),
{
    if args.len() == 0 {
        s.len() == 0
    } else {
        let (arg, used) = read(s);
        &&& s.len() > 0 && !is_blank(s[0])
        &&& arg == args[0]
        &&& if args.len() == 1 {
            used == s.len()
        } else {
            used < s.len() && s[used as int] == ' ' && splits_to(
                s.skip((used + 1) as int),
                args.skip(1),
            )
        }
    }
}

// What `windows_quote_arg` appends.

/// Whether `c` makes an argument need quotes.
pub open spec fn special(c: char) -> bool {
    c == ' ' || c == '\t' || c == '"' || c > '\x7f'
}

pub open spec fn plain(s: Seq<char>) -> bool {
    forall|i: int| 0 <= i < s.len() ==> !special(#[trigger] s[i])
}

/// The spelling of `k` backslashes followed by `s`, as the inside of a
/// quoted argument and the quote that closes it: backslashes before a
/// quote are doubled, and a quote of the argument is then escaped.
pub open spec fn body(s: Seq<char>, k: nat) -> Seq<char>
    decreases s.len(),
{
    if s.len() == 0 {
        rep('\\', 2 * k) + seq!['"']
    } else if s[0] == '\\' {
        body(s.skip(1), k + 1)
    } else if s[0] == '"' {
        rep('\\', 2 * k + 1) + seq!['"'] + body(s.skip(1), 0)
    } else {
        rep('\\', k) + seq![s[0]] + body(s.skip(1), 0)
    }
}

/// What `windows_quote_arg(arg, out)` appends to `out`.
pub open spec fn quoted(arg: Seq<char>) -> Seq<char> {
    if arg.len() > 0 && plain(arg) {
        arg
    } else {
        seq!['"'] + body(arg, 0)
    }
}

/// `q` read back: an argument starts at `q`, and whatever
/// blank-led text, or none, follows it, the model reads `arg`
/// from `q` and consumes exactly `q`.
pub open spec fn reads_back(q: Seq<char>, arg: Seq<char>) -> bool {
    &&& q.len() > 0 && !is_blank(q[0])
    &&& forall|rest: Seq<char>|
        (rest.len() == 0 || is_blank(rest[0])) ==> #[trigger] read(q + rest) == (arg, q.len())
}

// Proofs.

pub proof fn lemma_rep_add(c: char, n: nat, m: nat)
    ensures
        rep(c, n) + rep(c, m) == rep(c, n + m),
    decreases n,
{
    if n > 0 {
        lemma_rep_add(c, (n - 1) as nat, m);
        assert(rep(c, n) + rep(c, m) =~= seq![c] + (rep(c, (n - 1) as nat) + rep(c, m)));
    }
}

/// One more copy of `c` after `n`.
pub proof fn lemma_rep_push(c: char, n: nat)
    ensures
        rep(c, n) + seq![c] == rep(c, n + 1),
{
    lemma_rep_add(c, n, 1);
    reveal_with_fuel(rep, 2);
    assert(rep(c, 1) =~= seq![c]);
}

proof fn lemma_rep_len(c: char, n: nat)
    ensures
        rep(c, n).len() == n,
    decreases n,
{
    if n > 0 {
        lemma_rep_len(c, (n - 1) as nat);
    }
}

/// A run of backslashes is counted before what follows it is looked at.
proof fn lemma_scan_run(m: nat, s: Seq<char>, pending: nat, quoted: bool)
    ensures
        scan(rep('\\', m) + s, pending, quoted) == scan(s, pending + m, quoted),
    decreases m,
{
    if m > 0 {
        let run = rep('\\', m) + s;
        assert(run.skip(1) =~= rep('\\', (m - 1) as nat) + s);
        lemma_scan_run((m - 1) as nat, s, pending + 1, quoted);
    }
}

/// What follows an argument, which is nothing or a blank, ends it where
/// it stands.
proof fn lemma_scan_rest(rest: Seq<char>, pending: nat)
    requires
        rest.len() == 0 || is_blank(rest[0]),
    ensures
        scan(rest, pending, false) == (rep('\\', pending), pending),
{
}

/// The quote after `2 * k` backslashes closes the argument, which ends in
/// `k` of them.
proof fn lemma_scan_close(k: nat, rest: Seq<char>)
    requires
        rest.len() == 0 || is_blank(rest[0]),
    ensures
        scan(rep('\\', 2 * k) + seq!['"'] + rest, 0, true) == (rep('\\', k), 2 * k + 1),
{
    let after = seq!['"'] + rest;
    assert(rep('\\', 2 * k) + seq!['"'] + rest =~= rep('\\', 2 * k) + after);
    assert(after.skip(1) =~= rest);
    lemma_scan_run(2 * k, after, 0, true);
    lemma_scan_rest(rest, 0);
}

/// Inside quotes, `c` and the backslashes that `body` puts before it read
/// as `k` backslashes and `c`.
proof fn lemma_scan_char(c: char, k: nat, s: Seq<char>)
    requires
        c != '\\',
    ensures
        ({
            let n = if c == '"' { 2 * k + 1 } else { k };
            let (text, used) = scan(s, 0, true);
            scan(rep('\\', n) + seq![c] + s, 0, true) == (
                rep('\\', k) + seq![c] + text,
                n + 1 + used,
            )
        }),
{
    let n = if c == '"' { 2 * k + 1 } else { k };
    let after = seq![c] + s;
    assert(rep('\\', n) + seq![c] + s =~= rep('\\', n) + after);
    assert(after.skip(1) =~= s);
    lemma_scan_run(n, after, 0, true);
}

/// The inside of a quoted argument reads back as it was.
proof fn lemma_body_reads_back(s: Seq<char>, k: nat, rest: Seq<char>)
    requires
        rest.len() == 0 || is_blank(rest[0]),
    ensures
        scan(body(s, k) + rest, 0, true) == (rep('\\', k) + s, body(s, k).len()),
    decreases s.len(),
{
    if s.len() == 0 {
        lemma_scan_close(k, rest);
        lemma_rep_len('\\', 2 * k);
    } else {
        let tail = s.skip(1);
        assert(rep('\\', k) + s =~= rep('\\', k) + seq![s[0]] + tail);
        if s[0] == '\\' {
            lemma_body_reads_back(tail, k + 1, rest);
            lemma_rep_push('\\', k);
        } else {
            let n = if s[0] == '"' { 2 * k + 1 } else { k };
            lemma_body_reads_back(tail, 0, rest);
            lemma_scan_char(s[0], k, body(tail, 0) + rest);
            lemma_rep_len('\\', n);
            lemma_concat_associative(rep('\\', n) + seq![s[0]], body(tail, 0), rest);
        }
    }
}

/// An argument that needs no quotes reads back as it was.
proof fn lemma_plain_reads_back(s: Seq<char>, k: nat, rest: Seq<char>)
    requires
        plain(s),
        rest.len() == 0 || is_blank(rest[0]),
    ensures
        scan(s + rest, k, false) == (rep('\\', k) + s, k + s.len()),
    decreases s.len(),
{
    if s.len() == 0 {
        assert(s + rest =~= rest);
        lemma_scan_rest(rest, k);
        assert(rep('\\', k) + s =~= rep('\\', k));
    } else {
        assert(!special(s[0]));
        assert((s + rest).skip(1) =~= s.skip(1) + rest);
        assert(plain(s.skip(1))) by {
            assert forall|i: int| 0 <= i < s.skip(1).len() implies !special(
                #[trigger] s.skip(1)[i],
            ) by {
                assert(s.skip(1)[i] == s[i + 1]);
            }
        }
        if s[0] == '\\' {
            lemma_plain_reads_back(s.skip(1), k + 1, rest);
            lemma_rep_add('\\', k, 1);
            assert(rep('\\', 1) =~= seq!['\\']);
            assert(rep('\\', k) + s =~= rep('\\', k + 1) + s.skip(1));
        } else {
            lemma_plain_reads_back(s.skip(1), 0, rest);
            assert(rep('\\', k) + s =~= rep('\\', k) + seq![s[0]] + (rep('\\', 0) + s.skip(1)));
        }
    }
}

/// What `windows_quote_arg` appends is read back as the argument it was
/// given, whatever that is.
pub proof fn lemma_quoted_reads_back(arg: Seq<char>)
    ensures
        reads_back(quoted(arg), arg),
{
    assert forall|rest: Seq<char>|
        (rest.len() == 0 || is_blank(rest[0])) implies #[trigger] read(quoted(arg) + rest) == (
        arg,
        quoted(arg).len(),
    ) by {
        if arg.len() > 0 && plain(arg) {
            lemma_plain_reads_back(arg, 0, rest);
        } else {
            let open = seq!['"'];
            assert((open + body(arg, 0)) + rest =~= open + (body(arg, 0) + rest));
            assert((open + (body(arg, 0) + rest)).skip(1) =~= body(arg, 0) + rest);
            lemma_body_reads_back(arg, 0, rest);
            assert(rep('\\', 0) + arg =~= arg);
        }
    }
}

// Concrete spellings, so that a wrong `quoted` cannot hide behind the
// general statement.

proof fn lemma_examples()
    ensures
        quoted(seq!['a', ' ', 'b']) == seq!['"', 'a', ' ', 'b', '"'],
        quoted(seq!['a', '"', 'b']) == seq!['"', 'a', '\\', '"', 'b', '"'],
        quoted(seq!['C', ':', '\\', 'd', ' ', 'e', '\\']) == seq![
            '"', 'C', ':', '\\', 'd', ' ', 'e', '\\', '\\', '"',
        ],
        quoted(seq![]) == seq!['"', '"'],
        quoted(seq!['a', 'b']) == seq!['a', 'b'],
        read(seq!['"', '"']) == (seq![], 2nat),
        read(seq!['"', 'a', ' ', 'b', '"', ' ', 'c']) == (seq!['a', ' ', 'b'], 5nat),
{
    reveal_with_fuel(body, 8);
    reveal_with_fuel(rep, 4);
    reveal_with_fuel(scan, 8);
    let ab = seq!['a', 'b'];
    assert(plain(ab)) by {
        assert forall|i: int| 0 <= i < 2 implies !special(#[trigger] ab[i]) by {}
    }
}

} // verus!
