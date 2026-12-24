//! The lines of a text file, and what the hunks of a patch make of them.
//!
//! [`patched`] says what hunks mean, and Verus proves that [`assemble`]
//! does just that.  Reading a patch into hunks, checking the lines its
//! headers give for the new file, and all file access are plain code in
//! [`super`].

use vstd::prelude::*;

verus! {

/// One line of a text file or hunk: its bytes without the `\n`
/// terminator, plus whether the terminator was present.  The flag is
/// part of byte-exact matching - a final line without a trailing
/// newline only matches a hunk line marked `\ No newline at end of
/// file`.
#[derive(Debug, Clone, Copy)]
pub(super) struct TextLine<'a> {
    pub(super) bytes: &'a [u8],
    pub(super) newline: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HunkLineKind {
    Context,
    Remove,
    Add,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct HunkLine<'a> {
    pub(super) kind: HunkLineKind,
    pub(super) line: TextLine<'a>,
}

#[derive(Debug)]
pub(super) struct Hunk<'a> {
    pub(super) old_start: usize,
    pub(super) old_count: usize,
    pub(super) lines: Vec<HunkLine<'a>>,
}

/// Why hunks do not apply to a file.
#[derive(Debug, Clone, Copy)]
pub(super) enum Refusal {
    /// A hunk starts before the end of the one in front of it.
    Order,
    /// The file does not have a hunk's old lines at their place, or a line
    /// without a terminator would not be the last.
    Mismatch,
}

#[cfg(verus_only)]
pub(super) type Line = (Seq<u8>, bool);

pub(super) open spec fn line(l: TextLine<'_>) -> Line {
    (l.bytes@, l.newline)
}

pub(super) open spec fn lines(ls: Seq<TextLine<'_>>) -> Seq<Line> {
    ls.map_values(|l: TextLine<'_>| line(l))
}

/// The bytes of these lines, one after another.
pub(super) open spec fn text(ls: Seq<Line>) -> Seq<u8>
    decreases ls.len(),
{
    if ls.len() == 0 {
        seq![]
    } else {
        text(ls.drop_last()) + ls.last().0 + if ls.last().1 { seq![b'\n'] } else { seq![] }
    }
}

/// What a hunk finds in the file: its context and removed lines.
pub(super) open spec fn old_side(ls: Seq<HunkLine<'_>>) -> Seq<Line>
    decreases ls.len(),
{
    if ls.len() == 0 {
        seq![]
    } else {
        old_side(ls.drop_last()) + if ls.last().kind is Add { seq![] } else { seq![line(ls.last().line)] }
    }
}

/// What it leaves there: its context and added lines.
pub(super) open spec fn new_side(ls: Seq<HunkLine<'_>>) -> Seq<Line>
    decreases ls.len(),
{
    if ls.len() == 0 {
        seq![]
    } else {
        new_side(ls.drop_last()) + if ls.last().kind is Remove { seq![] } else { seq![line(ls.last().line)] }
    }
}

/// The lines in front of a hunk. The header's start is the 1-based first
/// line it matches; with nothing to match it is the line it follows.
pub(super) open spec fn anchor(hunk: Hunk<'_>) -> int {
    if hunk.old_count == 0 { hunk.old_start as int } else { hunk.old_start - 1 }
}

/// What the hunks make of `old` from line `from` on: each finds its old
/// lines at its place and puts its new lines there, and every line between
/// hunks stays. The first hunk that does not fit decides the refusal.
pub(super) open spec fn patched(old: Seq<Line>, hunks: Seq<Hunk<'_>>, from: int) -> Result<Seq<Line>, Refusal>
    decreases hunks.len(),
{
    if hunks.len() == 0 {
        Ok(old.skip(from))
    } else {
        let hunk = hunks[0];
        let at = anchor(hunk);
        let end = at + old_side(hunk.lines@).len();
        if at < from {
            Err(Refusal::Order)
        } else if end > old.len() || old.subrange(at, end) != old_side(hunk.lines@) {
            Err(Refusal::Mismatch)
        } else {
            match patched(old, hunks.skip(1), end) {
                Ok(rest) => Ok(old.subrange(from, at) + new_side(hunk.lines@) + rest),
                Err(refusal) => Err(refusal),
            }
        }
    }
}

/// Only the last line may lack its terminator.
pub(super) open spec fn terminated(ls: Seq<Line>) -> bool {
    forall|i: int| 0 <= i < ls.len() - 1 ==> (#[trigger] ls[i]).1
}

/// These are the lines of `bytes`: together they are its bytes, only the
/// last may lack its terminator, and then it is not empty, and no line
/// holds a `\n` of its own.
pub(super) open spec fn lines_of(ls: Seq<Line>, bytes: Seq<u8>) -> bool {
    &&& text(ls) == bytes
    &&& terminated(ls)
    &&& ls.len() > 0 && !ls.last().1 ==> ls.last().0.len() > 0
    &&& forall|i: int| 0 <= i < ls.len() ==> !(#[trigger] ls[i]).0.contains(b'\n')
}

/// Split `bytes` after every `\n`.  A trailing byte run without a
/// terminator becomes a final line with `newline: false`; an empty
/// input yields no lines.
pub(super) fn split_lines(bytes: &[u8]) -> (split: Vec<TextLine<'_>>)
    ensures lines_of(lines(split@), bytes@),
{
    let mut split: Vec<TextLine<'_>> = Vec::new();
    let mut start = 0;
    assert(lines(split@) =~= seq![]);
    assert(bytes@.take(0) =~= seq![]);
    for (index, byte) in seen: bytes.iter().enumerate()
        invariant
            start <= seen.index() <= bytes.len(),
            text(lines(split@)) == bytes@.take(start as int),
            forall|i: int| 0 <= i < split.len() ==> (#[trigger] lines(split@)[i]).1 && !lines(split@)[i].0.contains(b'\n'),
            forall|i: int| start <= i < seen.index() ==> bytes@[i] != b'\n',
    {
        if *byte == b'\n' {
            let ghost before = lines(split@);
            split.push(TextLine { bytes: &bytes[start..index], newline: true });
            proof {
                let next = (bytes@.subrange(start as int, index as int), true);
                assert(lines(split@) =~= before.push(next));
                assert(before.push(next).drop_last() =~= before);
                assert(bytes@.take(start as int) + next.0 + seq![b'\n'] =~= bytes@.take(index + 1));
            }
            start = index + 1;
        }
    }
    assert(bytes@.take(bytes@.len() as int) =~= bytes@);
    if start < bytes.len() {
        let ghost before = lines(split@);
        split.push(TextLine { bytes: &bytes[start..], newline: false });
        proof {
            let next = (bytes@.skip(start as int), false);
            assert(lines(split@) =~= before.push(next));
            assert(before.push(next).drop_last() =~= before);
            assert(bytes@.take(start as int) + next.0 + Seq::<u8>::empty() =~= bytes@);
        }
        assert(text(lines(split@)) == bytes@);
    }
    split
}

fn same(a: &TextLine<'_>, b: &TextLine<'_>) -> (same: bool)
    ensures same == (line(*a) == line(*b)),
{
    let equal = a.bytes == b.bytes;
    assert(equal == (a.bytes@ =~= b.bytes@));
    a.newline == b.newline && equal
}

/// Append `ls` to `out`.
fn append<'a>(out: &mut Vec<TextLine<'a>>, ls: &[TextLine<'a>])
    ensures lines(final(out)@) == lines(old(out)@) + lines(ls@),
{
    out.extend_from_slice(ls);
    assert(lines(out@) =~= lines(old(out)@) + lines(ls@));
}

/// The bytes of `out`.  A line without a terminator is only coherent as
/// the final line; an interior one means the patch's no-newline markers
/// disagree with where the file actually ends.
fn joined(out: &[TextLine<'_>]) -> (result: Result<Vec<u8>, Refusal>)
    ensures
        if terminated(lines(out@)) {
            result matches Ok(bytes) && bytes@ == text(lines(out@))
        } else {
            result == Err::<Vec<u8>, Refusal>(Refusal::Mismatch)
        },
{
    let ghost new = lines(out@);
    let mut bytes: Vec<u8> = Vec::new();
    let mut open = false;
    for one in seen: out
        invariant
            new == lines(out@),
            bytes@ == text(new.take(seen.index() as int)),
            forall|i: int| 0 <= i < seen.index() - 1 ==> (#[trigger] new[i]).1,
            open == (seen.index() > 0 && !new[seen.index() - 1].1),
    {
        if open {
            return Err(Refusal::Mismatch);
        }
        assert(new.take(seen.index() + 1).drop_last() =~= new.take(seen.index() as int));
        bytes.extend_from_slice(one.bytes);
        if one.newline {
            bytes.push(b'\n');
        }
        open = !one.newline;
        assert(bytes@ =~= text(new.take(seen.index() + 1)));
    }
    assert(new.take(new.len() as int) =~= new);
    Ok(bytes)
}

/// The new bytes of a file whose lines are `old`, with `hunks` applied.
pub(super) fn assemble<'a>(old: &[TextLine<'a>], hunks: &[Hunk<'a>]) -> (result: Result<Vec<u8>, Refusal>)
    requires
        forall|i: int| 0 <= i < hunks.len() ==> (#[trigger] hunks[i]).old_count > 0 ==> hunks[i].old_start > 0,
    ensures
        match patched(lines(old@), hunks@, 0) {
            Err(refusal) => result == Err::<Vec<u8>, Refusal>(refusal),
            Ok(new) => if terminated(new) {
                result matches Ok(bytes) && bytes@ == text(new)
            } else {
                result == Err::<Vec<u8>, Refusal>(Refusal::Mismatch)
            },
        },
{
    let ghost file = lines(old@);
    let ghost whole = patched(file, hunks@, 0);
    let mut out: Vec<TextLine<'a>> = Vec::new();
    let mut cursor = 0usize;
    assert(lines(out@) =~= seq![]);
    assert(hunks@.skip(0) =~= hunks@);
    for hunk in done: hunks
        invariant
            file == lines(old@),
            whole == patched(file, hunks@, 0),
            cursor <= old.len(),
            forall|i: int| 0 <= i < hunks.len() ==> (#[trigger] hunks[i]).old_count > 0 ==> hunks[i].old_start > 0,
            whole == match patched(file, hunks@.skip(done.index() as int), cursor as int) {
                Ok(rest) => Ok::<Seq<Line>, Refusal>(lines(out@) + rest),
                Err(refusal) => Err(refusal),
            },
    {
        let ghost left = hunks@.skip(done.index() as int);
        proof {
            assert(left[0] == *hunk);
            assert(left.skip(1) =~= hunks@.skip(done.index() + 1));
        }
        // For a non-empty old side the header's start is the 1-based
        // first matched line; for a pure insertion it is the line the
        // insertion follows, so the anchor is the same expression's
        // 0-based successor.
        let anchor = if hunk.old_count == 0 { hunk.old_start } else { hunk.old_start - 1 };
        if anchor < cursor {
            return Err(Refusal::Order);
        }
        if anchor > old.len() {
            return Err(Refusal::Mismatch);
        }
        let ghost before = lines(out@);
        append(&mut out, &old[cursor..anchor]);
        let ghost start = cursor as int;
        assert(lines(old@.subrange(start, anchor as int)) =~= file.subrange(start, anchor as int));
        cursor = anchor;
        let ghost kept = lines(out@);
        let ghost side = old_side(hunk.lines@);
        for hunk_line in seen: &hunk.lines
            invariant
                file == lines(old@),
                anchor <= cursor <= old.len(),
                cursor == anchor + old_side(hunk.lines@.take(seen.index() as int)).len(),
                file.subrange(anchor as int, cursor as int) == old_side(hunk.lines@.take(seen.index() as int)),
                lines(out@) == kept + new_side(hunk.lines@.take(seen.index() as int)),
                side == old_side(hunk.lines@),
                whole == patched(file, hunks@, 0),
                anchor as int == crate::patch::hunks::anchor(*hunk),
                (anchor + side.len() > file.len() || file.subrange(anchor as int, anchor + side.len()) != side)
                    ==> whole == Err::<Seq<Line>, Refusal>(Refusal::Mismatch),
        {
            let ghost n = seen.index() as int;
            let ghost sofar = lines(out@);
            proof {
                let prefix = hunk.lines@.take(n + 1);
                assert(prefix.drop_last() =~= hunk.lines@.take(n));
                assert(prefix.last() == *hunk_line);
                lemma_old_side_prefix(hunk.lines@, n + 1);
            }
            match hunk_line.kind {
                HunkLineKind::Context | HunkLineKind::Remove => {
                    let Some(actual) = old.get(cursor) else {
                        return Err(Refusal::Mismatch);
                    };
                    // Byte-exact: content and terminator presence
                    // both match, or the patch does not apply.
                    if !same(actual, &hunk_line.line) {
                        proof {
                            let end = anchor + side.len();
                            if end <= file.len() && file.subrange(anchor as int, end) == side {
                                assert(file.subrange(anchor as int, end)[cursor - anchor] == side[cursor - anchor]);
                                assert(side.take(old_side(hunk.lines@.take(n + 1)).len() as int)[cursor - anchor] == side[cursor - anchor]);
                            }
                        }
                        return Err(Refusal::Mismatch);
                    }
                    assert(file.subrange(anchor as int, cursor + 1) =~= file.subrange(anchor as int, cursor as int).push(file[cursor as int]));
                    cursor += 1;
                    if matches!(hunk_line.kind, HunkLineKind::Context) {
                        out.push(hunk_line.line);
                        assert(lines(out@) =~= sofar.push(line(hunk_line.line)));
                    }
                }
                HunkLineKind::Add => {
                    out.push(hunk_line.line);
                    assert(lines(out@) =~= sofar.push(line(hunk_line.line)));
                },
            }
            assert(lines(out@) =~= kept + new_side(hunk.lines@.take(n + 1)));
        }
        proof {
            assert(hunk.lines@.take(hunk.lines@.len() as int) =~= hunk.lines@);
            if let Ok(rest) = patched(file, left.skip(1), cursor as int) {
                assert(before + (file.subrange(start, anchor as int) + new_side(hunk.lines@) + rest) =~= lines(out@) + rest);
            }
        }
        assert(cursor <= old.len());
    }
    let ghost gathered = lines(out@);
    append(&mut out, &old[cursor..]);
    assert(lines(old@.skip(cursor as int)) =~= file.skip(cursor as int));
    joined(&out)
}

/// The old lines of a hunk's first lines are the first of its old lines.
proof fn lemma_old_side_prefix(ls: Seq<HunkLine<'_>>, n: int)
    requires 0 <= n <= ls.len(),
    ensures
        old_side(ls.take(n)).len() <= old_side(ls).len(),
        old_side(ls.take(n)) == old_side(ls).take(old_side(ls.take(n)).len() as int),
    decreases ls.len() - n,
{
    if n == ls.len() {
        assert(ls.take(n) =~= ls);
        assert(old_side(ls).take(old_side(ls).len() as int) =~= old_side(ls));
    } else {
        lemma_old_side_prefix(ls, n + 1);
        assert(ls.take(n + 1).drop_last() =~= ls.take(n));
        assert(old_side(ls.take(n)) =~= old_side(ls).take(old_side(ls.take(n)).len() as int));
    }
}

} // verus!
