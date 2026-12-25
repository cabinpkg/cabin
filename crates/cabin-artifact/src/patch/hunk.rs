//! One hunk of a patch, read from the lines after its header.
//!
//! [`body`] says what those lines mean, and Verus proves that
//! [`read_hunk`] accepts a hunk exactly when they are as many as its
//! header announces, and keeps just what they mean.

use super::hunks::{HunkLine, HunkLineKind, TextLine};
#[cfg(verus_only)]
use super::hunks::{Line, line, lines, new_side, old_side};
use vstd::prelude::*;

verus! {

/// The numbers of a hunk header.
#[derive(Debug, Clone, Copy)]
pub(super) struct Header {
    pub(super) old_start: usize,
    pub(super) old_count: usize,
    pub(super) new_start: usize,
    pub(super) new_count: usize,
}

/// A hunk whose lines are as many as its header says.  Only
/// [`read_hunk`] makes one.
#[derive(Debug)]
pub(super) struct Hunk<'a> {
    header: Header,
    lines: Vec<HunkLine<'a>>,
}

impl<'a> Hunk<'a> {
    #[verifier::type_invariant]
    spec fn as_announced(self) -> bool {
        &&& self.header.old_count > 0 ==> self.header.old_start > 0
        &&& old_side(self.lines@).len() == self.header.old_count
        &&& new_side(self.lines@).len() == self.header.new_count
    }

    pub(super) closed spec fn numbers(self) -> Header {
        self.header
    }

    /// Each line of the hunk with what it stands for.
    pub(super) closed spec fn body(self) -> Seq<(HunkLineKind, Line)> {
        marked(self.lines@)
    }

    pub(super) closed spec fn content(self) -> Seq<HunkLine<'a>> {
        self.lines@
    }

    pub(super) fn header(&self) -> (header: Header)
        ensures
            header == self.numbers(),
            header.old_count > 0 ==> header.old_start > 0,
    {
        proof { use_type_invariant(self); }
        self.header
    }

    pub(super) fn lines(&self) -> (lines: &[HunkLine<'a>])
        ensures
            lines@ == self.content(),
            marked(lines@) == self.body(),
            old_side(lines@).len() == self.numbers().old_count,
            new_side(lines@).len() == self.numbers().new_count,
    {
        proof { use_type_invariant(self); }
        &self.lines
    }
}

pub(super) open spec fn marked(ls: Seq<HunkLine<'_>>) -> Seq<(HunkLineKind, Line)> {
    ls.map_values(|l: HunkLine<'_>| (l.kind, line(l.line)))
}

pub(super) open spec fn without_cr(line: Seq<u8>) -> Seq<u8> {
    if line.len() > 0 && line.last() == b'\r' { line.drop_last() } else { line }
}

/// The exact `\ No newline at end of file` marker (a trailing `\r`
/// from a CRLF-encoded patch is tolerated).  Anything else beginning
/// with `\` is malformed.
pub(super) open spec fn is_marker(line: Seq<u8>) -> bool {
    without_cr(line) == b"\\ No newline at end of file"@
}

/// What the lines of a hunk say about a file, each with what it stands
/// for.  A marker takes the terminator from the line in front of it,
/// which must still have one.  `None`: they are no lines of a hunk.
pub(super) open spec fn body(ls: Seq<Line>) -> Option<Seq<(HunkLineKind, Line)>>
    decreases ls.len(),
{
    if ls.len() == 0 {
        Some(seq![])
    } else {
        let (bytes, newline) = ls.last();
        match body(ls.drop_last()) {
            Some(before) if bytes.len() > 0 => {
                if bytes[0] == b' ' {
                    Some(before.push((HunkLineKind::Context, (bytes.skip(1), newline))))
                } else if bytes[0] == b'-' {
                    Some(before.push((HunkLineKind::Remove, (bytes.skip(1), newline))))
                } else if bytes[0] == b'+' {
                    Some(before.push((HunkLineKind::Add, (bytes.skip(1), newline))))
                } else if bytes[0] == b'\\' && is_marker(bytes) && before.len() > 0 && before.last().1.1 {
                    Some(before.drop_last().push((before.last().0, (before.last().1.0, false))))
                } else {
                    None
                }
            },
            _ => None,
        }
    }
}

/// How many of `ls` are not of this kind.
pub(super) open spec fn others(ls: Seq<(HunkLineKind, Line)>, kind: HunkLineKind) -> nat
    decreases ls.len(),
{
    if ls.len() == 0 { 0 } else { others(ls.drop_last(), kind) + if ls.last().0 == kind { 0nat } else { 1 } }
}

spec fn is_note(ls: Seq<Line>, at: int) -> bool {
    0 <= at < ls.len() && ls[at].0.len() > 0 && ls[at].0[0] == b'\\'
}

/// The first `end` of the lines `after` a header are its hunk: as many as
/// it says.  One `\`-line behind the last of them belongs to it.
///
/// A zero start is only meaningful with a zero count (pure insertion
/// / deletion anchor).  A hunk that neither removes nor adds anything
/// (`@@ -0,0 +0,0 @@`) is a no-op git never emits; accepting it would
/// let a fake zero-length hunk create or delete an empty file,
/// slipping past the hunkless-section guard.
pub(super) closed spec fn is_hunk(header: Header, after: Seq<Line>, end: int) -> bool {
    &&& header.old_count > 0 ==> header.old_start > 0
    &&& header.new_count > 0 ==> header.new_start > 0
    &&& header.old_count > 0 || header.new_count > 0
    &&& 0 <= end <= after.len()
    &&& body(after.take(end)) matches Some(body) && others(body, HunkLineKind::Add) == header.old_count
        && others(body, HunkLineKind::Remove) == header.new_count
    &&& is_note(after, end) ==> is_note(after, end - 1)
}

/// Read the hunk whose header is `header` from the front of `after`, the
/// lines that follow it.  Returns the hunk and how many lines it takes, or
/// what is wrong with it, a text that only tests check.
pub(super) fn read_hunk<'a>(
    header: Header, after: &[TextLine<'a>],
) -> (read: Result<(Hunk<'a>, usize), &'static str>)
    ensures
        match read {
            Ok((hunk, end)) => {
                &&& is_hunk(header, lines(after@), end as int)
                &&& hunk.numbers() == header
                &&& body(lines(after@).take(end as int)) == Some(hunk.body())
            },
            Err(_) => forall|end: int| !is_hunk(header, lines(after@), end),
        },
{
    let ghost all = lines(after@);
    let (old_start, old_count) = (header.old_start, header.old_count);
    let (new_start, new_count) = (header.new_start, header.new_count);
    if (old_count > 0 && old_start == 0) || (new_count > 0 && new_start == 0)
        || (old_count == 0 && new_count == 0)
    {
        return Err("invalid hunk header");
    }
    let mut lines: Vec<HunkLine<'a>> = Vec::new();
    let mut old_seen = 0usize;
    let mut new_seen = 0usize;
    let mut index = 0usize;
    assert(all.take(0) =~= seq![]);
    assert(marked(lines@) =~= seq![]);
    while old_seen < old_count || new_seen < new_count
        invariant
            all == super::hunks::lines(after@),
            header == (Header { old_start, old_count, new_start, new_count }),
            old_seen <= old_count,
            new_seen <= new_count,
            index <= after.len(),
            old_side(lines@).len() == old_seen,
            new_side(lines@).len() == new_seen,
            body(all.take(index as int)) == Some(marked(lines@)),
            forall|end: int| end < index ==> !is_hunk(header, all, end),
            old_seen < old_count || new_seen < new_count || index > 0 && !is_note(all, index - 1),
        decreases after.len() - index,
    {
        proof {
            lemma_counts(lines@);
            lemma_short(header, all, index as int);
        }
        if index >= after.len() {
            return Err("truncated hunk");
        }
        let line = after[index];
        proof {
            lemma_next(header, all, index as int);
            assert forall|one, kind| #[trigger] others(marked(lines@).push(one), kind)
                >= others(marked(lines@), kind) + if one.0 == kind { 0nat } else { 1 } by {
                assert(marked(lines@).push(one).drop_last() =~= marked(lines@));
            }
        }
        // `diff` always writes an explicit space marker on an empty
        // context line; strictness rejects the bare-line spelling some
        // tools tolerate.
        if line.bytes.is_empty() {
            return Err("hunk line must start with ' ', '+', '-', or '\\'");
        }
        let first = line.bytes[0];
        let kind = match first {
            b' ' if old_seen < old_count && new_seen < new_count => HunkLineKind::Context,
            b'-' if old_seen < old_count => HunkLineKind::Remove,
            b'+' if new_seen < new_count => HunkLineKind::Add,
            b' ' | b'-' | b'+' => return Err("hunk line counts disagree with the header"),
            b'\\' => {
                mark_no_newline(&mut lines, line.bytes)?;
                index += 1;
                continue;
            },
            _ => return Err("hunk line must start with ' ', '+', '-', or '\\'"),
        };
        match kind {
            HunkLineKind::Context => {
                old_seen += 1;
                new_seen += 1;
            },
            HunkLineKind::Remove => old_seen += 1,
            HunkLineKind::Add => new_seen += 1,
        }
        let ghost before = lines@;
        let content = &line.bytes[1..];
        lines.push(HunkLine { kind, line: TextLine { bytes: content, newline: line.newline } });
        index += 1;
        assert(lines@.drop_last() =~= before);
        assert(marked(lines@) =~= marked(before).push(marked(lines@).last()));
    }
    proof {
        lemma_counts(lines@);
        if index < all.len() { lemma_next(header, all, index as int); }
    }
    // A trailing marker applies to the hunk's final line. A `\ garbage`
    // line here is as malformed as one inside the hunk.
    if index < after.len() && !after[index].bytes.is_empty() && after[index].bytes[0] == b'\\' {
        mark_no_newline(&mut lines, after[index].bytes)?;
        proof { lemma_counts(lines@); }
        index += 1;
    }
    Ok((Hunk { header, lines }, index))
}

proof fn lemma_counts(ls: Seq<HunkLine<'_>>)
    ensures
        others(marked(ls), HunkLineKind::Add) == old_side(ls).len(),
        others(marked(ls), HunkLineKind::Remove) == new_side(ls).len(),
    decreases ls.len(),
{
    if ls.len() > 0 {
        assert(marked(ls).drop_last() =~= marked(ls.drop_last()));
        lemma_counts(ls.drop_last());
    }
}

/// No hunk is as short as `index` lines when they are fewer than the
/// header says.
proof fn lemma_short(header: Header, all: Seq<Line>, index: int)
    requires
        0 <= index <= all.len(),
        body(all.take(index)) matches Some(found) && (others(found, HunkLineKind::Add) < header.old_count
            || others(found, HunkLineKind::Remove) < header.new_count),
    ensures forall|end: int| end <= index ==> !is_hunk(header, all, end),
{
    assert forall|end: int| end <= index implies !is_hunk(header, all, end) by {
        if 0 <= end {
            lemma_grows(all, end, index, HunkLineKind::Add);
            lemma_grows(all, end, index, HunkLineKind::Remove);
        }
    }
}

/// No hunk takes the line at `index` when the lines up to it are no body,
/// or are more than the header says.
proof fn lemma_next(header: Header, all: Seq<Line>, index: int)
    requires 0 <= index < all.len(),
    ensures
        all.take(index + 1).drop_last() == all.take(index),
        all.take(index + 1).last() == all[index],
        match body(all.take(index + 1)) {
            Some(found) => others(found, HunkLineKind::Add) > header.old_count
                || others(found, HunkLineKind::Remove) > header.new_count,
            None => true,
        } ==> forall|end: int| end > index ==> !is_hunk(header, all, end),
{
    assert(all.take(index + 1).drop_last() =~= all.take(index));
    assert forall|end: int| index < end <= all.len() && is_hunk(header, all, end) implies {
        &&& body(all.take(index + 1)) matches Some(found)
            && others(found, HunkLineKind::Add) <= header.old_count
            && others(found, HunkLineKind::Remove) <= header.new_count
    } by {
        lemma_grows(all, index + 1, end, HunkLineKind::Add);
        lemma_grows(all, index + 1, end, HunkLineKind::Remove);
    }
}

/// More lines never make a body of what was none, nor a count smaller.
proof fn lemma_grows(all: Seq<Line>, a: int, b: int, kind: HunkLineKind)
    requires 0 <= a <= b <= all.len(),
    ensures
        body(all.take(b)) matches Some(later) ==> body(all.take(a)) matches Some(sooner)
            && others(sooner, kind) <= others(later, kind),
    decreases b - a,
{
    if a < b {
        lemma_grows(all, a, b - 1, kind);
        assert(all.take(b).drop_last() =~= all.take(b - 1));
        if let (Some(before), Some(later)) = (body(all.take(b - 1)), body(all.take(b))) {
            if later.len() == before.len() {
                assert(later.drop_last() =~= before.drop_last());
            } else {
                assert(later.drop_last() =~= before);
            }
        }
    }
}

/// Take the terminator from the last of `lines`, as `marker`, the
/// `\`-line after it, says.
fn mark_no_newline(lines: &mut [HunkLine<'_>], marker: &[u8]) -> (result: Result<(), &'static str>)
    ensures
        result is Ok <==> is_marker(marker@) && old(lines)@.len() > 0 && old(lines)@.last().line.newline,
        result is Ok ==> {
            let before = marked(old(lines)@);
            &&& marked(final(lines)@) == before.drop_last().push((before.last().0, (before.last().1.0, false)))
            &&& old_side(final(lines)@).len() == old_side(old(lines)@).len()
            &&& new_side(final(lines)@).len() == new_side(old(lines)@).len()
        },
{
    if !is_no_newline_marker(marker) {
        return Err("invalid no-newline marker");
    }
    if lines.is_empty() {
        return Err("misplaced no-newline marker");
    }
    // A line takes at most one marker; a second (the line's terminator is
    // already cleared) is a malformed duplicate.
    let last = lines.len() - 1;
    if !lines[last].line.newline {
        return Err("duplicate no-newline marker");
    }
    lines[last].line.newline = false;
    proof {
        assert(lines@.drop_last() =~= old(lines)@.drop_last());
        let before = marked(old(lines)@);
        assert(marked(lines@) =~= before.drop_last().push((before.last().0, (before.last().1.0, false))));
    }
    Ok(())
}

pub(super) fn is_no_newline_marker(line: &[u8]) -> (is: bool)
    ensures is == is_marker(line@),
{
    let marker: &[u8] = b"\\ No newline at end of file";
    let line = strip_cr(line);
    let is = line == marker;
    assert(is == (line@ =~= marker@));
    is
}

/// Strip one trailing `\r`, so headers of a CRLF-encoded patch file
/// parse.  Hunk *content* lines keep their `\r` bytes - byte-exact
/// matching means a CRLF patch applies to CRLF content.
pub(super) fn strip_cr(line: &[u8]) -> (stripped: &[u8])
    ensures stripped@ == without_cr(line@),
{
    if !line.is_empty() && line[line.len() - 1] == b'\r' {
        let stripped = &line[..line.len() - 1];
        assert(stripped@ =~= line@.drop_last());
        stripped
    } else {
        line
    }
}

} // verus!
