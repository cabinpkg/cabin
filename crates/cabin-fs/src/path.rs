//! Lexical path-safety predicates used before joining user- or
//! archive-provided relative paths under a trusted root.
//!
//! These helpers do not touch the filesystem and do not
//! canonicalize.  They reason only about the lexical components of
//! the input, so they are safe to call on paths that do not yet
//! exist.  Archive- or context-specific policy (skipping GNU/PAX
//! metadata, matching a declared `strip_prefix`, enforcing byte caps)
//! stays with the caller.

use std::path::{Component, Path};
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::string::StringSliceAdditionalSpecFns;

#[verus_verify]
mod portable;
#[cfg(verus_only)]
pub use portable::{
    above, components, joined, lemma_joined, lemma_longer, lemma_no_slash, lemma_walk, portable,
    reported, views, violates,
};
pub use portable::{
    component_portability, is_portable_file_path, leading_paths, relative_path_portability,
    split as path_components,
};

/// Returns true when `path` is relative and every component is
/// `Normal` or `CurDir`.
///
/// Rejects absolute paths, `..` components, root components, and
/// Windows path prefixes.  The empty path is accepted: a path that
/// has decayed to nothing (for example, an archive entry whose only
/// component was a `strip_prefix` and is now empty) is lexically
/// safe to skip, and callers that distinguish "empty" from "unsafe"
/// can do so explicitly.
pub fn is_safe_relative_path(path: &Path) -> bool {
    if path.is_absolute() {
        return false;
    }
    path.components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

verus! {

pub open spec fn single_component(value: Seq<char>) -> bool {
    &&& value.len() > 0
    &&& value != "."@
    &&& value != ".."@
    &&& !value.contains('/')
    &&& !value.contains('\\')
}

/// Returns true when `value` is a single, non-empty path component
/// suitable for matching against one segment of a relative path.
///
/// Rejects the empty string, `.`, `..`, and any value containing a
/// `/` or `\`.  Intended for fields like an archive `strip_prefix`
/// that must name exactly one directory level.
pub fn is_safe_single_component(value: &str) -> (safe: bool)
    ensures safe == single_component(value@),
{
    if value.is_empty() || value == "." || value == ".." {
        return false;
    }
    for ch in chars: value.chars()
        invariant
            chars.seq() == value@,
            forall|i: int| 0 <= i < chars.index() ==> value@[i] != '/' && value@[i] != '\\',
    {
        if ch == '/' || ch == '\\' {
            assert(value@[chars.index()] == ch);
            return false;
        }
    }
    true
}

/// `b` is the ASCII letter `lower` in either case.
pub open spec fn letter(b: u8, lower: u8) -> bool {
    b == lower || b == lower - 32
}

pub open spec fn git_dir_name(name: Seq<u8>) -> bool {
    &&& name.len() == 4 || name.len() == 5
    &&& name.len() == 4 ==> name[0] == b'.' && letter(name[1], b'g') && letter(name[2], b'i')
        && letter(name[3], b't')
    &&& name.len() == 5 ==> letter(name[0], b'g') && letter(name[1], b'i') && letter(name[2], b't')
        && name[3] == b'~' && name[4] == b'1'
}

/// Returns true when `name` is `.git`, or its 8.3 short name `git~1`,
/// in any ASCII letter case.
pub fn is_git_dir_name(name: &str) -> (found: bool)
    ensures found == git_dir_name(name.spec_bytes()),
{
    let b = name.as_bytes();
    if b.len() == 4 {
        b[0] == b'.' && (b[1] == b'g' || b[1] == b'G') && (b[2] == b'i' || b[2] == b'I')
            && (b[3] == b't' || b[3] == b'T')
    } else {
        b.len() == 5 && (b[0] == b'g' || b[0] == b'G') && (b[1] == b'i' || b[1] == b'I')
            && (b[2] == b't' || b[2] == b'T') && b[3] == b'~' && b[4] == b'1'
    }
}

/// The last `.` of `name` is at `d`.
pub open spec fn last_dot(name: Seq<u8>, d: int) -> bool {
    &&& 0 <= d < name.len() && name[d] == b'.'
    &&& forall|k: int| d < k < name.len() ==> #[trigger] name[k] != b'.'
}

/// From `at` on, spaces and non-ASCII bytes aside, `name` spells the letters of `gch` that
/// follow the first `matched`.
pub open spec fn gch_from(name: Seq<u8>, at: int, matched: int) -> bool
    decreases name.len() - at,
{
    if matched >= 3 {
        true
    } else if at < 0 || at >= name.len() {
        false
    } else if name[at] == b' ' || name[at] >= 0x80 {
        gch_from(name, at + 1, matched)
    } else {
        &&& letter(name[at], if matched == 0 { b'g' } else if matched == 1 { b'c' } else { b'h' })
        &&& gch_from(name, at + 1, matched + 1)
    }
}

pub open spec fn precompiled_header_name(name: Seq<u8>) -> bool {
    exists|d: int| #[trigger] last_dot(name, d) && gch_from(name, d + 1, 0)
}

/// Returns true when the last extension of `name`, spaces and
/// non-ASCII characters aside, starts with `gch` in any ASCII letter
/// case: the name of a precompiled header, or a longer one whose 8.3
/// short name may end in `.GCH`, since generating it drops spaces and
/// may drop non-ASCII characters.
pub fn is_precompiled_header_name(name: &str) -> (found: bool)
    ensures found == precompiled_header_name(name.spec_bytes()),
{
    let b = name.as_bytes();
    let n = b.len();
    let mut i = n;
    while i > 0
        invariant
            b@ == name.spec_bytes(),
            i <= n == b@.len(),
            forall|k: int| i <= k < n ==> #[trigger] b@[k] != b'.',
        decreases i,
    {
        i -= 1;
        if b[i] == b'.' {
            proof {
                lemma_one_last_dot(b@, i as int);
            }
            let mut at = i + 1;
            let mut matched: u8 = 0;
            while matched < 3 && at < n
                invariant
                    b@ == name.spec_bytes(),
                    at <= n == b@.len(),
                    matched <= 3,
                    precompiled_header_name(b@) == gch_from(b@, at as int, matched as int),
                decreases n - at,
            {
                if b[at] != b' ' && b[at] < 0x80 {
                    let lower = if matched == 0 {
                        b'g'
                    } else if matched == 1 {
                        b'c'
                    } else {
                        b'h'
                    };
                    if b[at] != lower && b[at] != lower - 32 {
                        return false;
                    }
                    matched += 1;
                }
                at += 1;
            }
            return matched == 3;
        }
    }
    proof {
        assert forall|d: int| !#[trigger] last_dot(b@, d) by {
            if last_dot(b@, d) {
                assert(b@[d] != b'.');
            }
        }
    }
    false
}

proof fn lemma_one_last_dot(name: Seq<u8>, i: int)
    requires last_dot(name, i),
    ensures precompiled_header_name(name) == gch_from(name, i + 1, 0),
{
    assert forall|d: int| #[trigger] last_dot(name, d) implies d == i by {
        if d < i {
            assert(name[i] != b'.');
        }
        if d > i {
            assert(name[d] != b'.');
        }
    }
}

/// The first `end` characters of `s` finish in `~` and one or more
/// ASCII digits.
pub open spec fn numeric_tail(s: Seq<char>, end: int) -> bool {
    exists|t: int|
        0 <= t && t + 2 <= end && #[trigger] s[t] == '~' && forall|k: int|
            t < k < end ==> '0' <= #[trigger] s[k] <= '9'
}

/// `s` splits at `end` into an 8.3 base carrying a numeric tail and an
/// optional extension.
pub open spec fn short_name_split(s: Seq<char>, end: int) -> bool {
    &&& 0 <= end <= s.len() && end <= 8
    &&& numeric_tail(s, end)
    &&& forall|k: int| 0 <= k < end ==> #[trigger] s[k] != '.'
    &&& end < s.len() ==> s[end] == '.' && s.len() - end <= 4 && forall|k: int|
        end < k < s.len() ==> #[trigger] s[k] != '.'
}

pub open spec fn generated_short_name(s: Seq<char>) -> bool {
    exists|end: int| short_name_split(s, end)
}

/// Returns true when `name` has the form of a generated 8.3 short name,
/// such as `CABIN~1.TOM`.
fn is_generated_short_name(name: &str) -> (found: bool)
    ensures found == generated_short_name(name@),
{
    // The longest form is eight characters, a `.`, and three more.
    let mut seen: usize = 0;
    let mut dot: Option<usize> = None;
    // 1: the last character is `~`; 2: `~` and digits end the text.
    let mut tail: u8 = 0;
    for ch in chars: name.chars()
        invariant
            chars.seq() == name@,
            seen == chars.index() <= 12,
            tail == 1 <==> (seen > 0 && name@[seen - 1] == '~'),
            tail == 2 <==> numeric_tail(name@, seen as int),
            tail <= 2,
            dot is None ==> forall|k: int| 0 <= k < seen ==> #[trigger] name@[k] != '.',
            dot matches Some(end) ==> {
                &&& end < seen && end <= 8 && name@[end as int] == '.'
                &&& numeric_tail(name@, end as int)
                &&& forall|k: int| 0 <= k < end ==> #[trigger] name@[k] != '.'
                &&& forall|k: int| end < k < seen ==> #[trigger] name@[k] != '.'
            },
    {
        proof {
            lemma_numeric_tail_step(name@, seen as int);
        }
        if seen == 12 {
            return false;
        }
        if ch == '.' {
            if dot.is_some() || tail != 2 || seen > 8 {
                return false;
            }
            dot = Some(seen);
        }
        tail = if ch == '~' {
            1
        } else if ch.is_ascii_digit() && tail != 0 {
            2
        } else {
            0
        };
        seen += 1;
    }
    match dot {
        None => {
            let found = tail == 2 && seen <= 8;
            proof {
                if found {
                    assert(short_name_split(name@, seen as int));
                }
            }
            found
        },
        Some(end) => {
            let found = seen - end <= 4;
            proof {
                if found {
                    assert(short_name_split(name@, end as int));
                }
            }
            found
        },
    }
}

proof fn lemma_numeric_tail_step(s: Seq<char>, n: int)
    requires 0 <= n < s.len(),
    ensures
        numeric_tail(s, n + 1) <==> '0' <= s[n] <= '9' && (numeric_tail(s, n) || (n > 0 && s[n - 1]
            == '~')),
{
    if numeric_tail(s, n + 1) {
        let t = choose|t: int|
            0 <= t && t + 2 <= n + 1 && #[trigger] s[t] == '~' && forall|k: int|
                t < k < n + 1 ==> '0' <= #[trigger] s[k] <= '9';
        if t + 2 <= n {
            assert(numeric_tail(s, n));
        }
    }
    if '0' <= s[n] <= '9' {
        if numeric_tail(s, n) {
            let t = choose|t: int|
                0 <= t && t + 2 <= n && #[trigger] s[t] == '~' && forall|k: int|
                    t < k < n ==> '0' <= #[trigger] s[k] <= '9';
            assert(s[t] == '~');
        }
        if n > 0 && s[n - 1] == '~' {
            assert(s[n - 1] == '~');
        }
    }
}

} // verus!

verus! {

pub open spec fn separator(c: char) -> bool {
    c == '/' || c == '\\'
}

/// Two separators in front, or the NT object prefix `\??\`.
pub open spec fn network_or_device(path: Seq<char>) -> bool {
    &&& path.len() >= 2
    &&& separator(path[0])
    &&& separator(path[1]) || (path.len() >= 4 && path[1] == '?' && path[2] == '?' && separator(
        path[3],
    ))
}

/// Whether `path`, as Windows reads it, names a place on the network or
/// a device rather than a file below a drive or the current directory:
/// `//server/share`, `\\server\share`, `\\?\UNC\...`, `\\.\...`, and
/// `\??\...`, in either separator.
pub fn is_network_or_device_path(path: &str) -> (found: bool)
    ensures
        found == network_or_device(path@),
{
    let len = path.unicode_len();
    if len < 2 {
        return false;
    }
    let first = path.get_char(0);
    let second = path.get_char(1);
    if first != '/' && first != '\\' {
        return false;
    }
    if second == '/' || second == '\\' {
        return true;
    }
    if len < 4 || second != '?' || path.get_char(2) != '?' {
        return false;
    }
    let fourth = path.get_char(3);
    fourth == '/' || fourth == '\\'
}

} // verus!

/// Whether a path a project's files declare is refused on this host:
/// [`is_network_or_device_path`], on Windows, where a project's files may
/// not name one.  Ask before any filesystem call on the path.
pub fn refused_project_path(path: &str) -> bool {
    cfg!(windows) && is_network_or_device_path(path)
}

/// A way a single path component names a different file on some
/// platform Cabin targets than it does lexically here.
///
/// These are the shapes that pass [`is_safe_relative_path`] (they stay
/// inside the destination root) yet alias to a different Win32
/// destination, route to a device, or cannot be materialized on a
/// common filesystem.  Enforcing them on every platform lets `cabin
/// package`, the client extractor, and the hosted-registry verifier
/// judge portability from one definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[verus_verify]
pub enum PortabilityViolation {
    /// Contains `\`, a Windows path separator.
    Backslash,
    /// Contains `:`, an NTFS alternate-data-stream or drive separator.
    Colon,
    /// Contains a control character (`U+0000`..=`U+001F` or `U+007F`).
    ControlCharacter,
    /// Contains one of the Win32-forbidden characters `< > " | ? *`.
    WindowsForbiddenCharacter,
    /// Ends with `.`, which Win32 strips (so `a.` and `a` collide).
    TrailingDot,
    /// Ends with a space, which Win32 strips (so `a ` and `a` collide).
    TrailingSpace,
    /// Begins with a space.  Win32 keeps a leading space (it strips
    /// only trailing dots and spaces), so this does not alias; the
    /// portability set refuses it anyway.
    LeadingSpace,
    /// Stem matches a reserved DOS device name (`CON`, `NUL`, `COM1`, …).
    WindowsDeviceName,
    /// Contains a code point that HFS+ ignores when it compares names.
    IgnorableCodePoint,
    /// Names a Git directory (see [`is_git_dir_name`]).
    GitDirectory,
    /// Names a precompiled header (see [`is_precompiled_header_name`]).
    PrecompiledHeader,
    /// Has the form of a generated 8.3 short name (`CABIN~1.TOM`), the
    /// second name a FAT or NTFS volume may give a file.
    WindowsShortName,
}

verus! {

/// The text for `rule`.
pub open spec fn worded(rule: PortabilityViolation) -> &'static str {
    match rule {
        PortabilityViolation::Backslash => "backslash",
        PortabilityViolation::Colon => "colon",
        PortabilityViolation::ControlCharacter => "control character",
        PortabilityViolation::WindowsForbiddenCharacter => "windows-forbidden character",
        PortabilityViolation::TrailingDot => "trailing dot",
        PortabilityViolation::TrailingSpace => "trailing space",
        PortabilityViolation::LeadingSpace => "leading space",
        PortabilityViolation::WindowsDeviceName => "windows device name",
        PortabilityViolation::IgnorableCodePoint => "ignorable code point",
        PortabilityViolation::GitDirectory => "git directory name",
        PortabilityViolation::PrecompiledHeader => "precompiled header name",
        PortabilityViolation::WindowsShortName => "windows short name",
    }
}

} // verus!

#[verus_verify]
impl PortabilityViolation {
    /// Short, lower-case, fixed diagnostic text naming the violated
    /// rule.  Callers surface it verbatim - `cabin package` in a
    /// pack-time error, the registry verifier as the parenthesized
    /// reason detail - so the wording is a stable contract.
    #[verus_spec(text => ensures text == worded(*self))]
    pub fn detail(&self) -> &'static str {
        match self {
            PortabilityViolation::Backslash => "backslash",
            PortabilityViolation::Colon => "colon",
            PortabilityViolation::ControlCharacter => "control character",
            PortabilityViolation::WindowsForbiddenCharacter => "windows-forbidden character",
            PortabilityViolation::TrailingDot => "trailing dot",
            PortabilityViolation::TrailingSpace => "trailing space",
            PortabilityViolation::LeadingSpace => "leading space",
            PortabilityViolation::WindowsDeviceName => "windows device name",
            PortabilityViolation::IgnorableCodePoint => "ignorable code point",
            PortabilityViolation::GitDirectory => "git directory name",
            PortabilityViolation::PrecompiledHeader => "precompiled header name",
            PortabilityViolation::WindowsShortName => "windows short name",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_and_device_spellings_are_told_from_local_paths() {
        for path in [
            "//server/share",
            r"\\server\share\dep",
            r"/\server\share",
            r"\\?\UNC\server\share",
            r"\\?\C:\dep",
            r"\\.\pipe\name",
            r"\??\UNC\server\share",
        ] {
            assert!(is_network_or_device_path(path), "{path}");
        }
        for path in [
            "",
            "/",
            "/usr/lib",
            r"\dep",
            r"C:\dep",
            "C:/dep",
            "../dep",
            r"..\..\dep",
            "dep//nested",
            "/??",
        ] {
            assert!(!is_network_or_device_path(path), "{path}");
        }
    }

    #[test]
    fn safe_relative_path_accepts_simple_name() {
        assert!(is_safe_relative_path(Path::new("foo")));
    }

    #[test]
    fn safe_relative_path_accepts_nested_name() {
        assert!(is_safe_relative_path(Path::new("foo/bar")));
    }

    #[test]
    fn safe_relative_path_accepts_leading_curdir() {
        assert!(is_safe_relative_path(Path::new("./foo")));
    }

    #[test]
    fn safe_relative_path_accepts_empty_path() {
        assert!(is_safe_relative_path(Path::new("")));
    }

    #[test]
    fn safe_relative_path_rejects_unix_absolute() {
        assert!(!is_safe_relative_path(Path::new("/etc/passwd")));
    }

    #[test]
    fn safe_relative_path_rejects_parent_component() {
        assert!(!is_safe_relative_path(Path::new("../escape")));
    }

    #[test]
    fn safe_relative_path_rejects_embedded_parent_component() {
        assert!(!is_safe_relative_path(Path::new("foo/../escape")));
    }

    #[cfg(windows)]
    #[test]
    fn safe_relative_path_rejects_windows_drive_prefix() {
        assert!(!is_safe_relative_path(Path::new(r"C:\foo")));
    }

    #[cfg(windows)]
    #[test]
    fn safe_relative_path_rejects_windows_unc_prefix() {
        assert!(!is_safe_relative_path(Path::new(r"\\server\share\foo")));
    }

    #[test]
    fn safe_single_component_accepts_simple_name() {
        assert!(is_safe_single_component("prefix"));
    }

    #[test]
    fn safe_single_component_accepts_name_with_dashes_and_digits() {
        assert!(is_safe_single_component("zlib-1.3.1"));
    }

    #[test]
    fn safe_single_component_rejects_empty() {
        assert!(!is_safe_single_component(""));
    }

    #[test]
    fn safe_single_component_rejects_curdir() {
        assert!(!is_safe_single_component("."));
    }

    #[test]
    fn safe_single_component_rejects_parent() {
        assert!(!is_safe_single_component(".."));
    }

    #[test]
    fn safe_single_component_rejects_forward_slash() {
        assert!(!is_safe_single_component("a/b"));
    }

    #[test]
    fn safe_single_component_rejects_backslash() {
        assert!(!is_safe_single_component(r"a\b"));
    }

    #[test]
    fn safe_single_component_rejects_trailing_slash() {
        assert!(!is_safe_single_component("prefix/"));
    }

    #[test]
    fn component_portability_accepts_ordinary_names() {
        for ok in [
            "main.cc",
            "example.h",
            "zlib-1.3.1",
            "a.b.c",
            "CONcept",
            "COMET",
        ] {
            assert_eq!(component_portability(ok), None, "{ok} should be portable");
        }
    }

    #[test]
    fn component_portability_flags_backslash() {
        assert_eq!(
            component_portability(r"a\b"),
            Some(PortabilityViolation::Backslash)
        );
    }

    #[test]
    fn component_portability_flags_colon() {
        assert_eq!(
            component_portability("a:b.h"),
            Some(PortabilityViolation::Colon)
        );
    }

    #[test]
    fn component_portability_flags_control_characters() {
        // NUL, unit separator (0x1F), and DEL (0x7F) all count; a
        // sample of the range stands in for the whole set.
        for ctrl in ['\u{0}', '\u{9}', '\u{1f}', '\u{7f}'] {
            let name = format!("a{ctrl}b");
            assert_eq!(
                component_portability(&name),
                Some(PortabilityViolation::ControlCharacter),
                "{:#x} should be rejected",
                ctrl as u32
            );
        }
    }

    #[test]
    fn component_portability_flags_windows_forbidden_characters() {
        for ch in ['<', '>', '"', '|', '?', '*'] {
            let name = format!("a{ch}b");
            assert_eq!(
                component_portability(&name),
                Some(PortabilityViolation::WindowsForbiddenCharacter),
                "{ch} should be rejected"
            );
        }
    }

    #[test]
    fn component_portability_flags_trailing_dot_and_spaces() {
        assert_eq!(
            component_portability("file."),
            Some(PortabilityViolation::TrailingDot)
        );
        assert_eq!(
            component_portability("file "),
            Some(PortabilityViolation::TrailingSpace)
        );
        assert_eq!(
            component_portability(" file"),
            Some(PortabilityViolation::LeadingSpace)
        );
    }

    #[test]
    fn component_portability_refuses_tool_owned_and_short_names() {
        use PortabilityViolation::{GitDirectory, PrecompiledHeader, WindowsShortName};
        for (name, rule) in [
            (".git", GitDirectory),
            (".GiT", GitDirectory),
            ("git~1", GitDirectory),
            ("GIT~1", GitDirectory),
            ("a.h.gch", PrecompiledHeader),
            ("A.H.GCH", PrecompiledHeader),
            (".gch", PrecompiledHeader),
            ("x.gchx", PrecompiledHeader),
            ("x.h.GcH~", PrecompiledHeader),
            ("a.gchx", PrecompiledHeader),
            ("a.g ch", PrecompiledHeader),
            ("a. G C Hx", PrecompiledHeader),
            ("x.g\u{e9}ch", PrecompiledHeader),
            ("cabin~1.tom", WindowsShortName),
            ("CABIN~1.TOM", WindowsShortName),
            ("third_~1", WindowsShortName),
            ("ca1f3b~1.tom", WindowsShortName),
            ("abcde~10.h", WindowsShortName),
            ("~1", WindowsShortName),
            ("git~2", WindowsShortName),
            ("\u{e9}\u{e8}\u{ea}\u{eb}\u{e0}\u{e2}~1.c", WindowsShortName),
        ] {
            assert_eq!(component_portability(name), Some(rule), "{name}");
        }
        for name in [
            ".gitignore",
            ".github",
            ".gitmodules",
            "git",
            "a.gch.h",
            "a.gc",
            "a.gcov",
            "x.\u{e9}",
            "gch",
            "main.c~",
            "notes~",
            "a~b.c",
            "a~1b.c",
            "a~.c",
            "cabin~1.toml",
            "cabinets~1.tom",
            "a~1.b.c",
            ".a~1",
            "main.c~1",
            "main.c.~1~",
        ] {
            assert_eq!(component_portability(name), None, "{name}");
        }
    }

    #[test]
    fn component_portability_flags_ignorable_code_points() {
        for name in [
            ".g\u{200c}it",
            "cabin\u{200d}.toml",
            "a.h.g\u{202e}ch",
            "\u{206a}x",
            "x\u{feff}",
        ] {
            assert_eq!(
                component_portability(name),
                Some(PortabilityViolation::IgnorableCodePoint),
                "{name:?}"
            );
        }
        for name in ["a\u{200b}b", "a\u{2010}b"] {
            assert_eq!(component_portability(name), None, "{name:?}");
        }
    }

    #[test]
    fn component_portability_flags_reserved_device_names() {
        // Case-insensitive, with or without an extension, and the
        // superscript `COM`/`LPT` forms.
        for name in [
            "CON",
            "nul",
            "Com1.txt",
            "LPT9",
            "COM\u{b9}",
            "aux.h",
            "nul .txt",
            "COM1  .h",
            "CONIN$",
            "conout$",
            "ConOut$.log",
        ] {
            assert_eq!(
                component_portability(name),
                Some(PortabilityViolation::WindowsDeviceName),
                "{name} should be a reserved device name"
            );
        }
        // Digit 0 is no device number, and a device name is only
        // reserved as the whole stem.
        for name in [
            "COM0",
            "lpt0.txt",
            "Com0.h",
            "COM10",
            "console",
            "nul_check",
            "con-x",
            "CONIN",
            "CONIN$x",
        ] {
            assert_eq!(component_portability(name), None, "{name}");
        }
    }

    /// The device rule above matches what Windows does: the names it
    /// accepts are ordinary files and directories, while `NUL` is not.
    #[cfg(windows)]
    #[test]
    fn windows_creates_the_device_like_names_the_rule_accepts() {
        let dir = assert_fs::TempDir::new().unwrap();
        let accepted = ["COM0", "lpt0.txt", "Com0.h", "nul_check", "COM10"];
        for name in accepted {
            assert_eq!(component_portability(name), None, "{name}");
            std::fs::write(dir.path().join(name), name).unwrap();
        }
        std::fs::create_dir(dir.path().join("LPT0")).unwrap();
        std::fs::write(dir.path().join("LPT0").join("inner"), "inner").unwrap();
        // Written to the null device: no entry appears.
        std::fs::write(dir.path().join("NUL"), "device").unwrap();

        let mut listed: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        listed.sort();
        let mut expected: Vec<String> = accepted.iter().map(|name| (*name).to_owned()).collect();
        expected.push("LPT0".to_owned());
        expected.sort();
        assert_eq!(listed, expected);
        for name in accepted {
            assert_eq!(
                std::fs::read_to_string(dir.path().join(name)).unwrap(),
                name
            );
        }
        assert_eq!(
            std::fs::read_to_string(dir.path().join("LPT0").join("inner")).unwrap(),
            "inner"
        );
    }

    #[test]
    fn detail_texts_are_the_fixed_contract() {
        use PortabilityViolation::*;
        assert_eq!(Backslash.detail(), "backslash");
        assert_eq!(Colon.detail(), "colon");
        assert_eq!(ControlCharacter.detail(), "control character");
        assert_eq!(
            WindowsForbiddenCharacter.detail(),
            "windows-forbidden character"
        );
        assert_eq!(TrailingDot.detail(), "trailing dot");
        assert_eq!(TrailingSpace.detail(), "trailing space");
        assert_eq!(LeadingSpace.detail(), "leading space");
        assert_eq!(WindowsDeviceName.detail(), "windows device name");
    }

    #[test]
    fn relative_path_portability_checks_every_component() {
        assert_eq!(relative_path_portability("src/main.cc"), None);
        assert_eq!(
            relative_path_portability("src/a:b.h"),
            Some(PortabilityViolation::Colon)
        );
        // The first offending component wins.
        assert_eq!(
            relative_path_portability("ok/CON/x.h"),
            Some(PortabilityViolation::WindowsDeviceName)
        );
    }
}
