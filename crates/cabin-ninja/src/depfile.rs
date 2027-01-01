//! Guarding and translating the Makefile depfiles GCC and Clang write for `-MD`.

use crate::writer::DEPFILE_DEPS_PREFIX;
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::char::to_ascii_lowercase;
#[cfg(verus_only)]
use vstd::utf8::encode_utf8;

/// Read the prerequisites the compiler recorded for a module scan.
///
/// # Errors
/// When the retained scan depfile cannot be read.
pub fn read_prerequisites(path: &std::path::Path) -> std::io::Result<Vec<Vec<u8>>> {
    Ok(depfile_prerequisites(&std::fs::read(path)?))
}

/// Ninja cancels an interior `..` against the previous component. On Unix
/// the compiler follows symlinks first. Compare the canonical paths through
/// the last such traversal, since even two mounts of the same directory can
/// give different meanings to a relative symlink in the remaining suffix.
///
/// The callback accepts arbitrary bytes. Verus has no specifications for
/// filesystem resolution or Path. We rely on stable paths during the
/// compile, so a repeated prefix can reuse its first observation.
#[cfg(unix)]
fn for_ninja(inputs: Vec<Vec<u8>>) -> Result<Vec<Vec<u8>>, &'static [u8]> {
    use std::os::unix::ffi::OsStrExt as _;

    let seen = std::cell::RefCell::new(std::collections::HashMap::new());
    checked_inputs(inputs, |path| {
        let mut seen = seen.borrow_mut();
        if let Some(&same) = seen.get(path) {
            return same;
        }
        let prefix = std::path::Path::new(std::ffi::OsStr::from_bytes(path));
        let actual = prefix.canonicalize().ok();
        let lexical = std::path::absolute(prefix)
            .and_then(|abs| cabin_fs::without_dot_dots(&abs).canonicalize())
            .ok();
        let same = same_directory(
            actual.as_deref().map(|p| p.as_os_str().as_bytes()),
            lexical.as_deref().map(|p| p.as_os_str().as_bytes()),
        );
        seen.insert(path.to_vec(), same);
        same
    })
}

verus! {

/// Whether GCC can leave the headers of the system out of a depfile with
/// `argument`: `-MMD` wins over the `-MD` of Cabin, and can be in a response
/// or specs file.  GCC takes the shortest clear start of a long option, such
/// as `--write-u` for `--write-user-dependencies`.  A specs file that GCC finds
/// without an option stays unseen.
pub open spec fn may_shorten(argument: Seq<u8>) -> bool {
    ||| exists|i: int| #[trigger] has_at(argument, b"-MMD"@, i)
    ||| has_at(argument, b"@"@, 0)
    ||| has_at(argument, b"-specs"@, 0)
    ||| has_at(argument, b"--sp"@, 0)
    ||| has_at(argument, b"--write-u"@, 0)
}

pub open spec fn has_at(text: Seq<u8>, part: Seq<u8>, at: int) -> bool {
    0 <= at <= text.len() - part.len() && text.subrange(at, at + part.len()) == part
}

fn starts_at(text: &[u8], part: &[u8], at: usize) -> (starts: bool)
    ensures starts == has_at(text@, part@, at as int),
{
    let starts = at <= text.len() && text[at..].starts_with(part);
    assert(starts ==> text@.subrange(at as int, at + part@.len()) =~= part@);
    starts
}

fn shortens(argument: &[u8]) -> (may: bool)
    ensures may == may_shorten(argument@),
{
    for i in 0..argument.len()
        invariant forall|j: int| 0 <= j < i ==> !#[trigger] has_at(argument@, b"-MMD"@, j),
    {
        if starts_at(argument, b"-MMD", i) {
            return true;
        }
    }
    starts_at(argument, b"@", 0) || starts_at(argument, b"-specs", 0)
        || starts_at(argument, b"--sp", 0) || starts_at(argument, b"--write-u", 0)
}

/// The variable of ccache to set for a compile with these `arguments`, and its
/// opposite to remove, if the `depfile` is that of a precompiled header for
/// GCC.  Cabin alone names the files: `pch.h.gch` and `pch.h.gch.d`.
///
/// By default ccache finds a `.gch` by the text that GCC preprocesses, which
/// has neither the macros nor the comments of a header.  It would restore one
/// with an old macro, or one that GCC does not match with a `#pragma once`
/// header any more, so have it compare the files that the depfile names, if
/// these are all.
#[must_use]
pub fn ccache_setting(depfile: &[u8], arguments: &[String]) -> (setting: Option<[&'static str; 2]>)
    ensures
        setting == if !has_at(depfile@, b".gch.d"@, depfile@.len() - 6) {
            None
        } else if exists|i: int| 0 <= i < arguments@.len()
            && #[trigger] may_shorten(encode_utf8(arguments@[i]@)) {
            Some(["CCACHE_DISABLE", "CCACHE_NODISABLE"])
        } else {
            Some(["CCACHE_DEPEND", "CCACHE_NODEPEND"])
        },
{
    if depfile.len() < 6 || !starts_at(depfile, b".gch.d", depfile.len() - 6) {
        return None;
    }
    for argument in iter: arguments
        invariant
            has_at(depfile@, b".gch.d"@, depfile@.len() - 6),
            forall|i: int| 0 <= i < iter.index() ==> !#[trigger] may_shorten(encode_utf8(arguments@[i]@)),
    {
        if shortens(argument.as_str().as_bytes()) {
            assert(may_shorten(encode_utf8(arguments@[iter.index() as int]@)));
            return Some(["CCACHE_DISABLE", "CCACHE_NODISABLE"]);
        }
    }
    Some(["CCACHE_DEPEND", "CCACHE_NODEPEND"])
}

#[cfg(unix)]
fn same_directory(actual: Option<&[u8]>, lexical: Option<&[u8]>) -> (same: bool)
    ensures
        same <==> actual is Some && lexical is Some && actual.unwrap()@ == lexical.unwrap()@,
{
    match (actual, lexical) {
        (Some(a), Some(b)) => {
            let same = a.len() == b.len() && a.starts_with(b);
            proof {
                if same {
                    assert(a@ =~= b@);
                } else if a@ == b@ {
                    assert forall|i: int| 0 <= i < b.len() implies #[trigger] a@[i] == b@[i] by {}
                }
            }
            same
        },
        _ => false,
    }
}

#[cfg(unix)]
spec fn parent_at(path: Seq<u8>, end: int) -> bool {
    &&& 4 <= end <= path.len()
    &&& path[end - 4] == b'/'
    &&& path[end - 3] == b'.'
    &&& path[end - 2] == b'.'
    &&& path[end - 1] == b'/'
}

#[cfg(unix)]
fn parent_prefix(path: &[u8]) -> (prefix: Option<&[u8]>)
    ensures
        prefix.is_some() == (exists|end: int| parent_at(path@, end)),
        prefix matches Some(p) ==> {
            &&& parent_at(path@, p@.len() as int)
            &&& p@ == path@.take(p@.len() as int)
            &&& forall|end: int| parent_at(path@, end) ==> end <= p@.len()
        },
{
    let mut end = path.len();
    while end >= 4
        invariant
            end <= path.len(),
            forall|i: int| parent_at(path@, i) ==> i <= end,
        decreases end,
    {
        if path[end - 1] == b'/' && path[end - 2] == b'.'
            && path[end - 3] == b'.' && path[end - 4] == b'/'
        {
            assert(parent_at(path@, end as int));
            let p = &path[..end];
            assert(p@ =~= path@.take(end as int));
            return Some(p);
        }
        end -= 1;
    }
    None
}

#[cfg(unix)]
#[verifier::prophetic]
spec fn observed<F: Fn(&[u8]) -> bool>(read: F, path: Seq<u8>, ok: bool) -> bool {
    exists|p: &[u8]| {
        &&& #[trigger] read.ensures((p,), ok)
        &&& parent_at(path, p@.len() as int)
        &&& p@ == path.take(p@.len() as int)
        &&& forall|end: int| parent_at(path, end) ==> end <= p@.len()
    }
}

#[cfg(unix)]
#[verifier::prophetic]
spec fn trackable<F: Fn(&[u8]) -> bool>(read: F, path: Seq<u8>) -> bool {
    (exists|end: int| parent_at(path, end)) ==> observed(read, path, true)
}

/// Only return the decoded list if every parent traversal was checked.
/// Both the native and translated channel force a retry on an error.
#[cfg(unix)]
fn checked_inputs<F: Fn(&[u8]) -> bool>(
    inputs: Vec<Vec<u8>>, read: F,
) -> (out: Result<Vec<Vec<u8>>, &'static [u8]>)
    requires
        forall|p: &[u8]| read.requires((p,)),
    ensures
        out matches Ok(kept) ==> {
            &&& kept == inputs
            &&& forall|i: int| 0 <= i < inputs.len() ==> trackable(read, #[trigger] inputs@[i]@)
        },
        out matches Err(bytes) ==> {
            &&& bytes@ == b"cabin: cabin-untracked-dependency\n"@
            &&& exists|i: int| 0 <= i < inputs.len() && observed(read, #[trigger] inputs@[i]@, false)
        },
{
    for path in iter: &inputs
        invariant
            forall|p: &[u8]| read.requires((p,)),
            forall|i: int| 0 <= i < iter.index() ==> trackable(read, #[trigger] inputs@[i]@),
    {
        if let Some(prefix) = parent_prefix(path) {
            if !read(prefix) {
                assert(read.ensures((prefix,), false));
                assert(observed(read, inputs@[iter.index()]@, false));
                return Err(b"cabin: cabin-untracked-dependency\n");
            }
            assert(read.ensures((prefix,), true));
            assert(observed(read, path@, true));
        }
        assert(trackable(read, path@));
    }
    Ok(inputs)
}

/// Ninja 1.10's depfile word alphabet, plus space, hash, dollar and
/// backslash for the compiler's escapes. This only checks the alphabet,
/// not the form of an escape or a rule.
pub open spec fn path_byte(b: u8) -> bool {
    ||| b >= 128
    ||| b'0' <= b <= b'9'
    ||| b'A' <= b <= b'Z'
    ||| b'a' <= b <= b'z'
    ||| matches!(b,
        b'+' | b',' | b'/' | b'_' | b':' | b'.' | b'~' | b'(' | b')' | b'{' | b'}'
        | b'%' | b'=' | b'@' | b'[' | b']' | b'!' | b'-' | b' ' | b'#' | b'$' | b'\\')
}

pub(crate) fn splits_path(b: u8) -> (split: bool)
    ensures
        split == !path_byte(b),
{
    b < 32 || matches!(b,
        127 | b'"' | b'&' | b'\'' | b'*' | b';' | b'<' | b'>'
        | b'?' | b'^' | b'`' | b'|')
}

spec fn ends_in_colon(path: Seq<u8>) -> bool {
    path.len() > 0 && path.last() == b':'
}

pub closed spec fn colon_prerequisite(content: Seq<u8>) -> bool {
    let inputs = remaining(content, Seq::empty(), 0, false);
    exists|i: int| 0 <= i < inputs.len() && ends_in_colon(#[trigger] inputs[i])
}

/// A header name can introduce a delimiter absent from the command.
/// An empty slice also covers a wrapper that omitted the file.
/// Ninja's gcc dependency reader uses the prerequisites, ignoring the
/// target. While this relative name stays absent the edge stays dirty.
fn gcc_inputs(content: &[u8]) -> (result: Result<Vec<Vec<u8>>, &'static [u8]>)
    ensures
        result.is_err() == (content.len() == 0 || colon_prerequisite(content@)
            || exists|i: int| 0 <= i < content.len() && !path_byte(#[trigger] content@[i])
                && content@[i] != b'\r' && content@[i] != b'\n'),
        result matches Ok(kept) ==> paths(kept@) == remaining(content@, Seq::empty(), 0, false),
        result matches Err(bytes) ==> bytes@ == b"cabin: cabin-untracked-dependency\n"@,
{
    if content.is_empty() {
        return Err(b"cabin: cabin-untracked-dependency\n");
    }
    for byte in iter: content
        invariant
            forall|j: int| 0 <= j < iter.index() ==> path_byte(#[trigger] content@[j])
                || content@[j] == b'\r' || content@[j] == b'\n',
    {
        let b = *byte;
        if b != b'\r' && b != b'\n' && splits_path(b) {
            return Err(b"cabin: cabin-untracked-dependency\n");
        }
    }
    // Ninja strips a final colon even from a prerequisite. Use the same
    // decoder as the translated channel to exclude targets (including
    // -MP rules) and leave embedded colons such as drive letters alone.
    let inputs = depfile_prerequisites(content);
    for path in iter: &inputs
        invariant
            paths(inputs@) == remaining(content@, Seq::empty(), 0, false),
            forall|i: int| 0 <= i < iter.index() ==> !ends_in_colon(#[trigger] inputs@[i]@),
    {
        if !path.is_empty() && path[path.len() - 1] == b':' {
            assert(ends_in_colon(paths(inputs@)[iter.index()]));
            return Err(b"cabin: cabin-untracked-dependency\n");
        }
    }
    assert(!colon_prerequisite(content@));
    Ok(inputs)
}

/// CLParser::IsSystemInclude in Ninja's src/clparser.cc compares
/// ASCII without regard to case. Non-ASCII bytes remain distinct.
spec fn matches_at(path: Seq<u8>, name: Seq<u8>, start: int) -> bool {
    &&& 0 <= start < path.len()
    &&& start + name.len() <= path.len()
    &&& forall|j: int| 0 <= j < name.len() ==>
        to_ascii_lowercase(#[trigger] path[start + j] as char)
            == to_ascii_lowercase(name[j] as char)
}

spec fn contains(path: Seq<u8>, name: Seq<u8>) -> bool {
    exists|i: int| matches_at(path, name, i)
}

#[verifier::loop_isolation(false)]
fn contains_name(path: &[u8], name: &[u8]) -> (found: bool)
    ensures
        found == contains(path@, name@),
{
    'candidate: for start in 0..path.len()
        invariant
            forall|i: int| 0 <= i < start ==> !matches_at(path@, name@, i),
    {
        if name.len() > path.len() - start {
            return false;
        }
        for j in 0..name.len()
            invariant
                forall|k: int| 0 <= k < j ==>
                    to_ascii_lowercase(#[trigger] path@[start + k] as char)
                        == to_ascii_lowercase(name@[k] as char),
        {
            if !(path[start + j] as char).eq_ignore_ascii_case(&(name[j] as char)) {
                assert(!matches_at(path@, name@, start as int));
                continue 'candidate;
            }
        }
        assert(matches_at(path@, name@, start as int));
        return true;
    }
    false
}

/// Cabin checks the bytes in the depfile. Ninja can additionally
/// normalize paths before applying its system-header filter.
spec fn omitted(path: Seq<u8>, windows: bool) -> bool {
    ||| windows && path.len() > 260
    ||| contains(path, b"program files"@)
    ||| contains(path, b"microsoft visual studio"@)
}

spec fn line(prefix: Seq<u8>, path: Seq<u8>) -> Seq<u8> {
    prefix.push(b' ') + path.push(b'\n')
}

spec fn lines(paths: Seq<Vec<u8>>, prefix: Seq<u8>, windows: bool) -> Seq<u8> {
    paths.fold_left(Seq::empty(), |out: Seq<u8>, p: Vec<u8>|
        if omitted(p@, windows) { out } else { out + line(prefix, p@) })
}

spec fn any_omitted(paths: Seq<Vec<u8>>, windows: bool) -> bool {
    exists|i: int| 0 <= i < paths.len() && omitted(#[trigger] paths[i]@, windows)
}

fn append_line(out: &mut Vec<u8>, prefix: &[u8], path: &[u8])
    ensures
        final(out)@ == old(out)@ + line(prefix@, path@),
{
    out.extend_from_slice(prefix);
    out.push(b' ');
    out.extend_from_slice(path);
    out.push(b'\n');
    assert(out@ =~= old(out)@ + line(prefix@, path@));
}

fn report_paths(paths: &[Vec<u8>], prefix: &[u8], windows: bool) -> (out: Vec<u8>)
    ensures
        out@.len() > 0,
        out@ == lines(paths@, prefix@, windows)
            + if paths.len() == 0 || any_omitted(paths@, windows) {
                line(prefix@, b"cabin-untracked-dependency"@)
            } else { Seq::empty() },
{
    let mut report = Vec::new();
    let mut dropped = false;
    for path in iter: paths
        invariant
            report@ == lines(paths@.take(iter.index()), prefix@, windows),
            dropped == any_omitted(paths@.take(iter.index()), windows),
            iter.index() > 0 && !dropped ==> report@.len() > 0,
    {
        if (windows && path.len() > 260)
            || contains_name(path, b"program files")
            || contains_name(path, b"microsoft visual studio")
        {
            dropped = true;
        } else {
            append_line(&mut report, prefix, path);
        }
        proof {
            let i = iter.index();
            let next = paths@.take(i + 1);
            assert(next.drop_last() =~= paths@.take(i));
            assert(next.last() == *path);
        };
    }
    assert(paths@.take(paths@.len() as int) =~= paths@);
    // A single relative name avoids any system-header spelling in
    // the build root. Rebuilding relies on this file remaining absent.
    if dropped || paths.is_empty() {
        append_line(&mut report, prefix, b"cabin-untracked-dependency");
    }
    report
}

} // verus!

/// The replacement for a depfile Ninja's GCC reader cannot track.
///
/// On Unix, call this in the directory where Ninja ran the compiler
/// while paths are still stable. It resolves relative prerequisites
/// from there. If a prefix through the last `..` resolves differently
/// with Ninja's lexical cancellation, or cannot be checked, replace
/// the entire list with a missing prerequisite.
#[must_use]
pub fn gcc_depfile_fallback(content: &[u8]) -> Option<&'static [u8]> {
    let inputs = gcc_inputs(content);
    #[cfg(unix)]
    let inputs = inputs.and_then(for_ninja);
    inputs.err()
}

/// What `cabin depfile` prints for Ninja's `deps = msvc`: a line of
/// [`DEPFILE_DEPS_PREFIX`] and the path for each prerequisite of the
/// depfile `content`.
///
/// On Unix, as for [`gcc_depfile_fallback`], call this in the directory
/// where Ninja ran the compiler while paths are still stable. Relative
/// paths are resolved from there. A parent traversal that Ninja would
/// resolve differently or that cannot be checked replaces the entire
/// list with the missing prerequisite.
///
/// Ninja drops a dependency whose path contains `program files` or
/// `microsoft visual studio` as a system header, and on Windows rejects
/// one longer than 260 bytes.  Such a path is left out and the report
/// names a file Cabin never creates. A report with no prerequisites
/// names the same file. While it is absent, the compile reruns on
/// every build.
#[must_use]
pub fn msvc_deps_report(content: &[u8]) -> Vec<u8> {
    let inputs = depfile_prerequisites(content);
    #[cfg(unix)]
    let inputs = for_ninja(inputs).unwrap_or_default();
    report_paths(&inputs, DEPFILE_DEPS_PREFIX.as_bytes(), cfg!(windows))
}

verus! {

spec fn slashes(n: nat) -> Seq<u8> {
    Seq::new(n, |_: int| b'\\')
}

spec fn complete(word: Seq<u8>, after_target: bool) -> Seq<Seq<u8>> {
    if after_target && word.len() > 0 { seq![word] } else { Seq::empty() }
}

spec fn after_word(word: Seq<u8>, after_target: bool) -> bool {
    after_target || (word.len() > 0 && word.last() == b':')
}

/// The prerequisites still due, including a pending word. A rule starts
/// with targets and crosses into prerequisites at the first word ending
/// in a colon. Continuations end a word but keep that rule open.
spec fn remaining(bytes: Seq<u8>, word: Seq<u8>, run: nat, after_target: bool)
    -> Seq<Seq<u8>>
    decreases bytes.len(),
{
    let full = word + slashes(run);
    if bytes.len() == 0 {
        complete(full, after_target)
    } else {
        let c = bytes[0];
        let rest = bytes.skip(1);
        if c == b'\\' {
            remaining(rest, word, run + 1, after_target)
        } else if (c == b' ' || c == b'\t') && run % 2 == 1 {
            remaining(rest, (word + slashes(run / 2)).push(c), 0, after_target)
        } else if run > 0 && (c == b'#' || (c == b':' && rest.len() > 0
            && !matches!(rest.first(), 0 | b' ' | b'\t' | b'\r' | b'\n'))) {
            remaining(rest, full.drop_last().push(c), 0, after_target)
        } else if run > 0 && (c == b'\n'
            || (c == b'\r' && rest.len() > 0 && rest[0] == b'\n')) {
            let w = full.drop_last();
            let tail = if c == b'\r' { rest.skip(1) } else { rest };
            complete(w, after_target) + remaining(tail, Seq::empty(), 0, after_word(w, after_target))
        } else if c == b' ' || c == b'\r' || c == b'\n' {
            complete(full, after_target) + remaining(
                rest, Seq::empty(), 0, c != b'\n' && after_word(full, after_target),
            )
        } else {
            let tail = if c == b'$' && rest.len() > 0 && rest[0] == b'$' {
                rest.skip(1)
            } else {
                rest
            };
            remaining(tail, full.push(c), 0, after_target)
        }
    }
}

spec fn paths(words: Seq<Vec<u8>>) -> Seq<Seq<u8>> {
    words.map_values(|w: Vec<u8>| w@)
}

fn end_word(out: &mut Vec<Vec<u8>>, word: Vec<u8>, after_target: bool) -> (after: bool)
    ensures
        paths(final(out)@) == paths(old(out)@) + complete(word@, after_target),
        after == after_word(word@, after_target),
{
    if word.is_empty() {
        return after_target;
    }
    if after_target {
        out.push(word);
        assert(paths(out@) =~= paths(old(out)@) + seq![word@]);
        true
    } else {
        word[word.len() - 1] == b':'
    }
}

fn append_slashes(word: &mut Vec<u8>, count: usize)
    requires
        old(word).len() + count <= usize::MAX,
    ensures
        final(word)@ == old(word)@ + slashes(count as nat),
{
    word.resize(word.len() + count, b'\\');
    assert(word@ =~= old(word)@ + slashes(count as nat));
}

/// The prerequisites decoded from a GCC/Clang `-MD` depfile, in order.
///
/// This describes the bytes. GCC can write `a\ b` for either the
/// single name `a b` or the two names `a\` and `b`.
///
/// Undoes the compilers' escaping: a space or tab preceded by 2N+1
/// backslashes is N backslashes and that character. `\#` is `#`, `$$` is
/// `$`, and `\:` is `:` only before a byte other than NUL, space, tab,
/// carriage return or newline. Otherwise the backslash stays. An
/// unescaped space, carriage return, or newline and a backslash before a
/// newline separate words, an unescaped newline ends a rule, and the
/// words of a rule up to one ending in `:` are its targets.  Unlike
/// Ninja, which ends a path at `;`, `|`, a tab, and similar bytes and
/// keeps the backslash of an escaped tab, every other byte is part of
/// the path: GCC escapes a tab and Clang writes it as is, and neither
/// separates words with one.
fn depfile_prerequisites(content: &[u8]) -> (prerequisites: Vec<Vec<u8>>)
    ensures
        paths(prerequisites@) == remaining(content@, Seq::empty(), 0, false),
        grammar::recovers(content@, paths(prerequisites@)),
{
    let mut prerequisites = Vec::new();
    let mut after_target = false;
    let mut word = Vec::new();
    let mut run = 0;
    let mut i = 0;
    assert(content@.skip(0) =~= content@);
    assert(paths(prerequisites@) =~= Seq::<Seq<u8>>::empty());
    while i < content.len()
        invariant
            i <= content.len(),
            word.len() + run <= i,
            paths(prerequisites@)
                + remaining(content@.skip(i as int), word@, run as nat, after_target)
                == remaining(content@, Seq::empty(), 0, false),
        decreases content.len() - i,
    {
        let ghost bytes = content@.skip(i as int);
        let ghost start = word@;
        let ghost n = run as nat;
        let byte = content[i];
        i += 1;
        assert(bytes.skip(1) =~= content@.skip(i as int));
        if byte == b'\\' {
            run += 1;
            continue;
        }

        // NUL and EOF have the same effect on ':' and neither can
        // finish a CRLF continuation or an escaped dollar.
        let next = if i < content.len() { content[i] } else { 0 };
        let quoted_space = matches!(byte, b' ' | b'\t') && run % 2 == 1;
        let continued = run > 0 && (byte == b'\n' || (byte == b'\r' && next == b'\n'));
        if run > 0 {
            let kept = match byte {
                _ if quoted_space => run / 2,
                b'#' => run - 1,
                b':' if !matches!(next, 0 | b' ' | b'\t' | b'\r' | b'\n') => run - 1,
                _ if continued => run - 1,
                _ => run,
            };
            append_slashes(&mut word, kept);
            assert(start + slashes((n - 1) as nat) =~= (start + slashes(n)).drop_last());
            run = 0;
        } else {
            assert(start + slashes(n) =~= start);
        }
        if (byte == b'$' && next == b'$') || (continued && byte == b'\r') {
            i += 1;
            assert(bytes.skip(1).skip(1) =~= content@.skip(i as int));
        }
        if matches!(byte, b' ' | b'\r' | b'\n') && !quoted_space {
            let after = end_word(&mut prerequisites, word, after_target);
            after_target = after && (byte != b'\n' || continued);
            word = Vec::new();
        } else {
            word.push(byte);
        }
    }
    append_slashes(&mut word, run);
    end_word(&mut prerequisites, word, after_target);
    proof {
        grammar::lemma_recovers(content@);
    }
    prerequisites
}

} // verus!

#[cfg(verus_only)]
pub mod grammar;

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(content: &str) -> Vec<String> {
        depfile_prerequisites(content.as_bytes())
            .into_iter()
            .map(|p| String::from_utf8(p).unwrap())
            .collect()
    }

    #[test]
    fn a_missing_depfile_is_no_empty_list() {
        let dir = assert_fs::TempDir::new().unwrap();
        let missing = read_prerequisites(&dir.path().join("scan.d")).unwrap_err();
        assert_eq!(missing.kind(), std::io::ErrorKind::NotFound);
    }

    #[cfg(unix)]
    #[test]
    fn a_traversable_parent_preserves_the_depfile() {
        let dir = assert_fs::TempDir::new().unwrap();
        let sub = dir.join("sub");
        std::fs::create_dir(&sub).unwrap();
        let path = sub
            .join("../header.h")
            .into_os_string()
            .into_encoded_bytes();
        let inputs = vec![path];
        assert_eq!(for_ninja(inputs.clone()).unwrap(), inputs);
        std::fs::remove_dir(sub).unwrap();
        assert!(for_ninja(inputs).is_err());
    }

    #[test]
    fn only_a_final_colon_on_an_input_needs_the_fallback() {
        let colon = b"x.o: src.c value:\n";
        assert!(gcc_depfile_fallback(colon).is_some());
        assert_eq!(
            msvc_deps_report(colon),
            b"cabin-depfile: src.c\ncabin-depfile: value:\n"
        );
        assert!(gcc_depfile_fallback(b"x.o: src.c \\\r\n value: next.h").is_some());
        assert!(
            gcc_depfile_fallback(b"x.o: C:/src.c dir:a/h.h\nC:/src.c:\ndir:a/h.h:\n").is_none()
        );
    }

    #[test]
    fn keeps_the_bytes_ninja_would_split_on() {
        // GCC 16 output for headers whose directory names carry the bytes
        // Ninja's depfile lexer ends a path at; GCC escapes none of them.
        let gcc = r#"/b/main.o: /p/main.c \
 /p/semi;c/h.h \
 /p/apo's/h.h \
 /p/dq"x/h.h \
 /p/pi|pe/h.h \
 /p/amp&x/h.h /p/q?x/h.h \
 /p/st*x/h.h /p/lt<x/h.h /p/gt>x/h.h /p/car^x/h.h /p/bt`x/h.h
"#;
        assert_eq!(
            parse(gcc),
            [
                "/p/main.c",
                "/p/semi;c/h.h",
                "/p/apo's/h.h",
                "/p/dq\"x/h.h",
                "/p/pi|pe/h.h",
                "/p/amp&x/h.h",
                "/p/q?x/h.h",
                "/p/st*x/h.h",
                "/p/lt<x/h.h",
                "/p/gt>x/h.h",
                "/p/car^x/h.h",
                "/p/bt`x/h.h",
            ]
        );
    }

    #[test]
    fn undoes_gcc_and_clang_escapes() {
        // Spellings GCC 16 and Clang 23 write for a space, a tab, `#`, `$`,
        // and backslashes before and away from a space.
        let depfile = "/b/x.o: /p/sp\\ ace/h.h /p/tab\\\tx/h.h /p/ha\\#sh/h.h \
                       /p/do$$lr/h.h /p/bs\\x/h.h /p/bs\\\\\\ sp/h.h /p/co:lon/h.h \
                       C:\\src\\a.c\n";
        assert_eq!(
            parse(depfile),
            [
                "/p/sp ace/h.h",
                "/p/tab\tx/h.h",
                "/p/ha#sh/h.h",
                "/p/do$lr/h.h",
                "/p/bs\\x/h.h",
                "/p/bs\\ sp/h.h",
                "/p/co:lon/h.h",
                "C:\\src\\a.c",
            ]
        );
    }

    #[test]
    fn keeps_repeated_prerequisites_and_finishes_the_last_word_at_eof() {
        assert_eq!(
            parse("one two: a a\\\r\n b:\nno rule\nthree: x\\ y tail\\"),
            ["a", "a", "b:", "x y", "tail\\"]
        );
    }

    #[test]
    fn reads_a_raw_tab_as_part_of_a_path() {
        // Clang 23 writes a tab in a path as is.
        let depfile = "/b/x.o: /p/ta\tb/x.c \\\n  /p/ta\tb/h.h\n";
        assert_eq!(parse(depfile), ["/p/ta\tb/x.c", "/p/ta\tb/h.h"]);
    }

    #[test]
    fn reads_escaped_colons_and_keeps_other_control_bytes() {
        // ccache escapes the colons of the depfiles it rewrites, as Ninja
        // reads them; a form feed is part of a name, not a separator.
        let depfile = "/b/x.o: D\\:/sdk/api.h /p/ff\x0cdir/h.h\n";
        assert_eq!(parse(depfile), ["D:/sdk/api.h", "/p/ff\x0cdir/h.h"]);
    }

    #[test]
    fn skips_every_target_and_reads_continued_lines() {
        let depfile = "/b/x.o /b/y.o: \\\r\n  /p/a.h \\\n  /p/b.h\n/p/a.h:\n";
        assert_eq!(parse(depfile), ["/p/a.h", "/p/b.h"]);
        assert!(parse("").is_empty());
    }

    #[test]
    fn reports_a_missing_path_when_ninja_would_drop_a_dependency() {
        let report =
            |content: &str| String::from_utf8(msvc_deps_report(content.as_bytes())).unwrap();
        for empty in ["", "/b/x.o:\n"] {
            assert_eq!(report(empty), "cabin-depfile: cabin-untracked-dependency\n");
        }
        assert_eq!(
            report("/b/x.o: /p/a;b/x.c /p/a;b/x.h\n"),
            "cabin-depfile: /p/a;b/x.c\ncabin-depfile: /p/a;b/x.h\n"
        );
        assert_eq!(
            report("/b/x.o: /p/a;b/x.c C:/Program\\ Files/sdk/api.h\n"),
            "cabin-depfile: /p/a;b/x.c\ncabin-depfile: cabin-untracked-dependency\n"
        );
        let long = format!("/b/x.o: /p/a;b/x.c /p/{}.h\n", "d".repeat(300));
        assert_eq!(
            report(&long),
            if cfg!(windows) {
                "cabin-depfile: /p/a;b/x.c\ncabin-depfile: cabin-untracked-dependency\n".to_owned()
            } else {
                format!(
                    "cabin-depfile: /p/a;b/x.c\ncabin-depfile: /p/{}.h\n",
                    "d".repeat(300)
                )
            }
        );
    }

    #[test]
    fn one_fallback_follows_all_kept_paths_in_order() {
        let content =
            b"x.o: \xff.h a/prOGRam\\ FilEs/sdk.h y.h \xff.h miCROsoft\\ Visual\\ Studio/z.h\n";
        assert_eq!(
            msvc_deps_report(content),
            b"cabin-depfile: \xff.h\ncabin-depfile: y.h\ncabin-depfile: \xff.h\ncabin-depfile: cabin-untracked-dependency\n"
        );
    }

    #[test]
    fn windows_limit_counts_bytes_and_keeps_the_boundary() {
        let paths = [vec![b'a'; 260], vec![b'b'; 261]];
        let prefix = DEPFILE_DEPS_PREFIX.as_bytes();
        let at_limit = format!("cabin-depfile: {}\n", "a".repeat(260));
        assert_eq!(
            report_paths(&paths, prefix, true),
            format!("{at_limit}cabin-depfile: cabin-untracked-dependency\n").as_bytes(),
        );
        assert_eq!(
            report_paths(&paths, prefix, false),
            format!("{at_limit}cabin-depfile: {}\n", "b".repeat(261)).as_bytes(),
        );
    }

    #[test]
    fn arbitrary_bytes_read_into_no_more_bytes() {
        // Seeded xorshift, so a failure reproduces.
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        // Weighted toward the bytes the reader branches on.
        let special = b"\\ \t\r\n:#$";
        for _ in 0..2000 {
            let len = usize::try_from(next() % 512).unwrap();
            let content: Vec<u8> = (0..len)
                .map(|_| match next() % 4 {
                    0 => special[usize::from(next().to_le_bytes()[0]) % special.len()],
                    _ => next().to_le_bytes()[0],
                })
                .collect();
            let read: usize = depfile_prerequisites(&content).iter().map(Vec::len).sum();
            assert!(read <= content.len(), "{content:?}");
        }
    }
}
