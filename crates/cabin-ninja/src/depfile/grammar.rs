//! A recoverable language of Make depfiles, after the compiler has selected
//! and normalized names. See GCC 16 libcpp/mkdeps.cc (munge, make_write_name)
//! and Clang 23 clang/lib/Frontend/DependencyFile.cpp (PrintFilename).
//! In particular this says nothing about distinct names Clang normalizes
//! to the same bytes, unquoted -MT text or a wrapper rewriting the file.

use super::{after_word, complete, remaining, slashes};
use vstd::prelude::*;

verus! {

/// Each extra target can wrap after its name. Each prerequisite can wrap
/// before its name. The colon follows the last target without a space.
pub struct Rule {
    pub earlier: Seq<(Seq<u8>, bool)>,
    pub target: Seq<u8>,
    pub inputs: Seq<(bool, Seq<u8>)>,
}

pub struct Format {
    pub gcc: bool,
    pub crlf: bool,
    pub final_newline: bool,
}

/// Avoid a backslash at a word boundary (ambiguous with an escaped space
/// or continuation), before a colon (a wrapper escape), or before Clang's
/// raw tab. A colon at the end of a nonfinal target would start inputs.
pub open spec fn safe(name: Seq<u8>, gcc: bool) -> bool {
    &&& name.len() > 0 && name.last() != b'\\'
    &&& forall|i: int| 0 <= i < name.len() ==> {
        let c = #[trigger] name[i];
        &&& !matches!(c, 0 | b'\r' | b'\n')
        &&& i > 0 && name[i - 1] == b'\\' ==> c != b':' && (gcc || c != b'\t')
    }
}

pub open spec fn supported(r: Rule, gcc: bool) -> bool {
    &&& safe(r.target, gcc)
    &&& forall|i: int| 0 <= i < r.earlier.len() ==> {
        let name = (#[trigger] r.earlier[i]).0;
        safe(name, gcc) && name.last() != b':'
    }
    &&& forall|i: int| 0 <= i < r.inputs.len() ==> safe((#[trigger] r.inputs[i]).1, gcc)
}

/// Extra bytes the producer inserts before c. Spaces and GCC tabs
/// double the preceding backslashes before adding the escape.
pub open spec fn escape(c: u8, gcc: bool, preceding: nat) -> Seq<u8> {
    if c == b' ' || (gcc && c == b'\t') {
        Seq::new(preceding + 1, |_: int| b'\\')
    } else if c == b'#' {
        seq![b'\\']
    } else if c == b'$' {
        seq![b'$']
    } else {
        seq![]
    }
}

pub open spec fn quote(name: Seq<u8>, gcc: bool, preceding: nat) -> Seq<u8>
    decreases name.len(),
{
    if name.len() == 0 {
        seq![]
    } else {
        let c = name[0];
        escape(c, gcc, preceding).push(c)
            + quote(name.skip(1), gcc, if c == b'\\' { preceding + 1 } else { 0 })
    }
}

pub open spec fn newline(crlf: bool) -> Seq<u8> {
    if crlf { seq![b'\r', b'\n'] } else { seq![b'\n'] }
}

pub open spec fn gap(wrap: bool, f: Format) -> Seq<u8> {
    if wrap {
        seq![b' ', b'\\'] + newline(f.crlf)
            + if f.gcc { seq![b' '] } else { seq![b' ', b' '] }
    } else {
        seq![b' ']
    }
}

pub open spec fn targets(earlier: Seq<(Seq<u8>, bool)>, f: Format) -> Seq<u8>
    decreases earlier.len(),
{
    if earlier.len() == 0 {
        seq![]
    } else {
        quote(earlier[0].0, f.gcc, 0) + gap(earlier[0].1, f) + targets(earlier.skip(1), f)
    }
}

pub open spec fn inputs(words: Seq<(bool, Seq<u8>)>, f: Format) -> Seq<u8>
    decreases words.len(),
{
    if words.len() == 0 {
        seq![]
    } else {
        gap(words[0].0, f) + quote(words[0].1, f.gcc, 0) + inputs(words.skip(1), f)
    }
}

pub open spec fn file(rules: Seq<Rule>, f: Format) -> Seq<u8>
    decreases rules.len(),
{
    if rules.len() == 0 {
        seq![]
    } else {
        let r = rules[0];
        let end = if rules.len() > 1 || f.final_newline { newline(f.crlf) } else { seq![] };
        targets(r.earlier, f) + quote(r.target, f.gcc, 0).push(b':')
            + inputs(r.inputs, f) + end + file(rules.skip(1), f)
    }
}

pub open spec fn expected(rules: Seq<Rule>) -> Seq<Seq<u8>>
    decreases rules.len(),
{
    if rules.len() == 0 {
        seq![]
    } else {
        rules[0].inputs.map_values(|p: (bool, Seq<u8>)| p.1) + expected(rules.skip(1))
    }
}

pub open spec fn recovers(content: Seq<u8>, paths: Seq<Seq<u8>>) -> bool {
    forall|rules: Seq<Rule>, f: Format|
        content == #[trigger] file(rules, f)
            && (forall|i: int| 0 <= i < rules.len() ==> supported(#[trigger] rules[i], f.gcc))
        ==> paths == expected(rules)
}

proof fn lemma_slashes(rest: Seq<u8>, word: Seq<u8>, run: nat, n: nat, active: bool)
    ensures
        remaining(slashes(n) + rest, word, run, active) == remaining(rest, word, run + n, active),
    decreases n,
{
    if n > 0 {
        let bytes = slashes(n) + rest;
        assert(bytes[0] == b'\\');
        assert(bytes.skip(1) =~= slashes((n - 1) as nat) + rest);
        lemma_slashes(rest, word, run + 1, (n - 1) as nat, active);
    }
}

/// The parser delays each backslash run until it sees the following byte.
proof fn lemma_byte(c: u8, gcc: bool, rest: Seq<u8>, word: Seq<u8>, run: nat, active: bool)
    requires
        !matches!(c, 0 | b'\\' | b'\r' | b'\n'),
        run > 0 ==> c != b':' && (gcc || c != b'\t'),
    ensures
        remaining(escape(c, gcc, run).push(c) + rest, word, run, active)
            == remaining(rest, (word + slashes(run)).push(c), 0, active),
{
    let bytes = escape(c, gcc, run).push(c) + rest;
    let suffix = seq![c] + rest;
    assert(suffix.skip(1) =~= rest);
    if c == b' ' || (gcc && c == b'\t') {
        assert(bytes =~= slashes(run + 1) + suffix);
        lemma_slashes(suffix, word, run, run + 1, active);
        assert((run + (run + 1)) / 2 == run);
        assert(remaining(suffix, word, run + (run + 1), active)
            == remaining(rest, (word + slashes(run)).push(c), 0, active));
    } else if c == b'#' {
        assert(bytes.skip(1) =~= suffix);
        assert((word + slashes(run + 1)).drop_last() =~= word + slashes(run));
        assert(remaining(suffix, word, run + 1, active)
            == remaining(rest, (word + slashes(run)).push(c), 0, active));
    } else if c == b'$' {
        assert(bytes.skip(1) =~= suffix);
    } else {
        assert(bytes =~= suffix);
    }
}

proof fn lemma_name(
    name: Seq<u8>, gcc: bool, rest: Seq<u8>, word: Seq<u8>, run: nat, active: bool,
)
    requires
        name.len() == 0 ==> run == 0,
        name.len() > 0 ==> safe(name, gcc),
        run > 0 ==> name[0] != b':' && (gcc || name[0] != b'\t'),
    ensures
        remaining(quote(name, gcc, run) + rest, word, run, active)
            == remaining(rest, word + slashes(run) + name, 0, active),
    decreases name.len(),
{
    hide(remaining);
    if name.len() == 0 {
        assert(word + slashes(run) + name =~= word);
        return;
    }
    let c = name[0];
    let tail = name.skip(1);
    let next = if c == b'\\' { run + 1 } else { 0nat };
    let more = quote(tail, gcc, next) + rest;
    let head = word + slashes(run);
    assert(tail.len() > 0 ==> safe(tail, gcc)) by {
        assert forall|i: int| 0 <= i < tail.len() implies #[trigger] tail[i] == name[i + 1] by {}
    }
    assert(quote(name, gcc, run) + rest =~= escape(c, gcc, run).push(c) + more);
    if c == b'\\' {
        assert(escape(c, gcc, run).push(c) =~= slashes(1));
        lemma_slashes(more, word, run, 1, active);
        assert(word + slashes(next) + tail =~= head + name);
        lemma_name(tail, gcc, rest, word, next, active);
    } else {
        lemma_byte(c, gcc, more, word, run, active);
        assert(head.push(c) + slashes(0) + tail =~= head + name);
        lemma_name(tail, gcc, rest, head.push(c), 0, active);
    }
}

proof fn lemma_space(word: Seq<u8>, active: bool, rest: Seq<u8>)
    ensures
        remaining(seq![b' '] + rest, word, 0, active)
            == complete(word, active) + remaining(rest, seq![], 0, after_word(word, active)),
{
    assert((seq![b' '] + rest).skip(1) =~= rest);
    assert(word + slashes(0) =~= word);
}

proof fn lemma_gap(wrap: bool, f: Format, word: Seq<u8>, active: bool, rest: Seq<u8>)
    ensures
        remaining(gap(wrap, f) + rest, word, 0, active)
            == complete(word, active) + remaining(rest, seq![], 0, after_word(word, active)),
{
    hide(remaining);
    if wrap {
        let last = if f.gcc { rest } else { seq![b' '] + rest };
        let after = seq![b' '] + last;
        let line = seq![b'\\'] + newline(f.crlf) + after;
        let next = after_word(word, active);
        assert(gap(wrap, f) + rest =~= seq![b' '] + line);
        lemma_space(word, active, line);
        assert(remaining(line, seq![], 0, next) == remaining(after, seq![], 0, next)) by {
            reveal_with_fuel(remaining, 3);
            let end = line.skip(1);
            assert((seq![] + slashes(1)).drop_last() =~= seq![]);
            assert(if f.crlf { end.skip(1).skip(1) =~= after } else { end.skip(1) =~= after });
        }
        lemma_space(seq![], next, last);
        lemma_space(seq![], next, rest);
    } else {
        lemma_space(word, active, rest);
    }
}

proof fn lemma_targets(earlier: Seq<(Seq<u8>, bool)>, f: Format, rest: Seq<u8>)
    requires
        forall|i: int| 0 <= i < earlier.len() ==> {
            let name = (#[trigger] earlier[i]).0;
            safe(name, f.gcc) && name.last() != b':'
        },
    ensures
        remaining(targets(earlier, f) + rest, seq![], 0, false)
            == remaining(rest, seq![], 0, false),
    decreases earlier.len(),
{
    if earlier.len() > 0 {
        let (name, wrap) = earlier[0];
        let tail = earlier.skip(1);
        let after = targets(tail, f) + rest;
        let suffix = gap(wrap, f) + after;
        assert(targets(earlier, f) + rest =~= quote(name, f.gcc, 0) + suffix);
        lemma_name(name, f.gcc, suffix, seq![], 0, false);
        assert(seq![] + slashes(0) + name =~= name);
        lemma_gap(wrap, f, name, false, after);
        assert forall|i: int| 0 <= i < tail.len() implies #[trigger] tail[i] == earlier[i + 1] by {}
        lemma_targets(tail, f, rest);
    }
}

/// The end of a rule, or of a file without a final newline.
proof fn lemma_end(f: Format, word: Seq<u8>, active: bool, end: bool, rest: Seq<u8>)
    requires
        active || (word.len() > 0 && word.last() == b':'),
        !end ==> rest.len() == 0,
    ensures
        remaining((if end { newline(f.crlf) } else { seq![] }) + rest, word, 0, active)
            == complete(word, active) + remaining(rest, seq![], 0, false),
{
    let suffix = (if end { newline(f.crlf) } else { seq![] }) + rest;
    reveal_with_fuel(remaining, 3);
    assert(word + slashes(0) =~= word);
    if end {
        if f.crlf {
            assert(suffix.skip(1).skip(1) =~= rest);
        } else {
            assert(suffix.skip(1) =~= rest);
        }
    }
}

proof fn lemma_inputs(
    words: Seq<(bool, Seq<u8>)>, f: Format, word: Seq<u8>, active: bool, end: bool, rest: Seq<u8>,
)
    requires
        active || (word.len() > 0 && word.last() == b':'),
        !end ==> rest.len() == 0,
        forall|i: int| 0 <= i < words.len() ==> safe((#[trigger] words[i]).1, f.gcc),
    ensures
        remaining(inputs(words, f) + (if end { newline(f.crlf) } else { seq![] }) + rest,
            word, 0, active)
            == complete(word, active) + words.map_values(|p: (bool, Seq<u8>)| p.1)
                + remaining(rest, seq![], 0, false),
    decreases words.len(),
{
    hide(remaining);
    hide(gap);
    hide(quote);
    hide(newline);
    let newline = if end { newline(f.crlf) } else { seq![] };
    let suffix = newline + rest;
    assert(inputs(words, f) + newline + rest =~= inputs(words, f) + suffix);
    if words.len() == 0 {
        assert(words.map_values(|p: (bool, Seq<u8>)| p.1) =~= seq![]);
        assert(inputs(words, f) + suffix =~= suffix);
        lemma_end(f, word, active, end, rest);
    } else {
        let (wrap, name) = words[0];
        let tail = words.skip(1);
        let after = inputs(tail, f) + suffix;
        let from_name = quote(name, f.gcc, 0) + after;
        assert(inputs(words, f) + suffix =~= gap(wrap, f) + from_name);
        lemma_gap(wrap, f, word, active, from_name);
        lemma_name(name, f.gcc, after, seq![], 0, true);
        assert(seq![] + slashes(0) + name =~= name);
        assert forall|i: int| 0 <= i < tail.len() implies #[trigger] tail[i] == words[i + 1] by {}
        lemma_inputs(tail, f, name, true, end, rest);
        assert(after =~= inputs(tail, f) + newline + rest);
        assert(complete(name, true) == seq![name]);
        assert(remaining(inputs(words, f) + suffix, word, 0, active)
            == complete(word, active) + remaining(after, name, 0, true));
        assert(words.map_values(|p: (bool, Seq<u8>)| p.1)
            =~= seq![name] + tail.map_values(|p: (bool, Seq<u8>)| p.1));
    }
}

proof fn lemma_rules(rules: Seq<Rule>, f: Format)
    requires
        forall|i: int| 0 <= i < rules.len() ==> supported(#[trigger] rules[i], f.gcc),
    ensures
        remaining(file(rules, f), seq![], 0, false) == expected(rules),
    decreases rules.len(),
{
    hide(targets);
    hide(inputs);
    hide(quote);
    hide(newline);
    if rules.len() > 0 {
        let r = rules[0];
        let tail = rules.skip(1);
        let rest = file(tail, f);
        let end = rules.len() > 1 || f.final_newline;
        let body = inputs(r.inputs, f) + (if end { newline(f.crlf) } else { seq![] }) + rest;
        let colon = seq![b':'] + body;
        let last = quote(r.target, f.gcc, 0) + colon;
        assert(file(rules, f) =~= targets(r.earlier, f) + last);
        lemma_targets(r.earlier, f, last);
        lemma_name(r.target, f.gcc, colon, seq![], 0, false);
        assert(seq![] + slashes(0) + r.target =~= r.target);
        assert(colon.skip(1) =~= body);
        assert(r.target + slashes(0) =~= r.target);
        lemma_inputs(r.inputs, f, r.target.push(b':'), false, end, rest);
        assert forall|i: int| 0 <= i < tail.len() implies #[trigger] tail[i] == rules[i + 1] by {}
        lemma_rules(tail, f);
    }
}

pub(super) proof fn lemma_recovers(content: Seq<u8>)
    ensures recovers(content, remaining(content, seq![], 0, false)),
{
    assert forall|rules: Seq<Rule>, f: Format|
        content == #[trigger] file(rules, f)
            && (forall|i: int| 0 <= i < rules.len() ==> supported(#[trigger] rules[i], f.gcc))
        implies remaining(content, seq![], 0, false) == expected(rules) by {
        lemma_rules(rules, f);
    }
}

} // verus!
