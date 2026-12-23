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

#[verus_verify]
mod portable;
pub use portable::{component_portability, is_portable_file_path, relative_path_portability};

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
}

impl PortabilityViolation {
    /// Short, lower-case, fixed diagnostic text naming the violated
    /// rule.  Callers surface it verbatim - `cabin package` in a
    /// pack-time error, the registry verifier as the parenthesized
    /// reason detail - so the wording is a stable contract.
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
