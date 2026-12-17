//! Guarding and translating the Makefile depfiles GCC and Clang write for `-MD`.

use crate::writer::DEPFILE_DEPS_PREFIX;
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::char::to_ascii_lowercase;

verus! {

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

/// A header name can introduce a delimiter absent from the command.
/// An empty slice also covers a wrapper that omitted the file.
/// Ninja's gcc dependency reader uses the prerequisites, ignoring the
/// target. While this relative name stays absent the edge stays dirty.
#[must_use]
pub fn gcc_depfile_fallback(content: &[u8]) -> (fallback: Option<&'static [u8]>)
    ensures
        fallback.is_some() == (content.len() == 0 || exists|i: int| 0 <= i < content.len()
            && !path_byte(#[trigger] content@[i]) && content@[i] != b'\r' && content@[i] != b'\n'),
        fallback matches Some(bytes) ==> bytes@ == b"cabin: cabin-untracked-dependency\n"@,
{
    if content.is_empty() {
        return Some(b"cabin: cabin-untracked-dependency\n");
    }
    for byte in iter: content
        invariant
            forall|j: int| 0 <= j < iter.index() ==> path_byte(#[trigger] content@[j])
                || content@[j] == b'\r' || content@[j] == b'\n',
    {
        let b = *byte;
        if b != b'\r' && b != b'\n' && splits_path(b) {
            return Some(b"cabin: cabin-untracked-dependency\n");
        }
    }
    None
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

/// What `cabin depfile` prints for Ninja's `deps = msvc`: a line of
/// [`DEPFILE_DEPS_PREFIX`] and the path for each prerequisite of the
/// depfile `content`.
///
/// Ninja drops a dependency whose path contains `program files` or
/// `microsoft visual studio` as a system header, and on Windows rejects
/// one longer than 260 bytes.  Such a path is left out and the report
/// names a file Cabin never creates. A report with no prerequisites
/// names the same file. While it is absent, the compile reruns on
/// every build.
#[must_use]
pub fn msvc_deps_report(content: &[u8]) -> Vec<u8> {
    report_paths(
        &depfile_prerequisites(content),
        DEPFILE_DEPS_PREFIX.as_bytes(),
        cfg!(windows),
    )
}

/// The prerequisites a GCC/Clang `-MD` depfile names, in order.
///
/// Undoes the compilers' escaping: a space or tab preceded by 2N+1
/// backslashes is N backslashes and that character, `\#` and `\:` are
/// `#` and `:` (unless the `:` ends a target), and `$$` is `$`.  An
/// unescaped space, carriage return, or newline and a backslash before a
/// newline separate words, an unescaped newline ends a rule, and the
/// words of a rule up to one ending in `:` are its targets.  Unlike
/// Ninja, which ends a path at `;`, `|`, a tab, and similar bytes and
/// keeps the backslash of an escaped tab, every other byte is part of
/// the path: GCC escapes a tab and Clang writes it as is, and neither
/// separates words with one.
fn depfile_prerequisites(content: &[u8]) -> Vec<Vec<u8>> {
    let mut prerequisites = Vec::new();
    let mut rule: Vec<Vec<u8>> = Vec::new();
    let mut word = Vec::new();
    let mut i = 0;
    while i < content.len() {
        let byte = content[i];
        i += 1;
        match byte {
            b'\\' => {
                let run = 1 + content[i..].iter().take_while(|&&b| b == b'\\').count();
                i += run - 1;
                let (kept, escaped) = match content.get(i) {
                    Some(&c @ (b' ' | b'\t')) if run % 2 == 1 => (run / 2, Some(c)),
                    Some(b'#') => (run - 1, Some(b'#')),
                    Some(b':')
                        if !matches!(
                            content.get(i + 1),
                            None | Some(0 | b' ' | b'\t' | b'\r' | b'\n')
                        ) =>
                    {
                        (run - 1, Some(b':'))
                    }
                    Some(b'\n') => (run - 1, None),
                    Some(b'\r') if content.get(i + 1) == Some(&b'\n') => {
                        i += 1;
                        (run - 1, None)
                    }
                    _ => (run, None),
                };
                word.extend(std::iter::repeat_n(b'\\', kept));
                match escaped {
                    Some(c) => {
                        word.push(c);
                        i += 1;
                    }
                    // A line continuation separates words.
                    None if kept < run => {
                        i += 1;
                        rule.extend((!word.is_empty()).then(|| std::mem::take(&mut word)));
                    }
                    None => {}
                }
            }
            b'$' if content.get(i) == Some(&b'$') => {
                word.push(b'$');
                i += 1;
            }
            b' ' | b'\r' | b'\n' => {
                rule.extend((!word.is_empty()).then(|| std::mem::take(&mut word)));
                if byte == b'\n' {
                    end_rule(&mut rule, &mut prerequisites);
                }
            }
            _ => word.push(byte),
        }
    }
    rule.extend((!word.is_empty()).then_some(word));
    end_rule(&mut rule, &mut prerequisites);
    prerequisites
}

/// Move the words of `rule` after its targets into `prerequisites`.
fn end_rule(rule: &mut Vec<Vec<u8>>, prerequisites: &mut Vec<Vec<u8>>) {
    if let Some(colon) = rule.iter().position(|word| word.ends_with(b":")) {
        prerequisites.extend(rule.drain(colon + 1..));
    }
    rule.clear();
}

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
