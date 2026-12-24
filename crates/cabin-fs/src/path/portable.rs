//! Which file names mean the same file on every platform.

use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::char::{is_ascii_control, to_ascii_uppercase};

use super::PortabilityViolation;

verus! {

/// `name` breaks this rule.
pub open spec fn violates(name: Seq<char>, rule: PortabilityViolation) -> bool {
    match rule {
        PortabilityViolation::Backslash => name.contains('\\'),
        PortabilityViolation::Colon => name.contains(':'),
        PortabilityViolation::ControlCharacter => exists|i: int| 0 <= i < name.len() && is_ascii_control(#[trigger] name[i]),
        PortabilityViolation::WindowsForbiddenCharacter => exists|i: int| 0 <= i < name.len() && windows_forbids(#[trigger] name[i]),
        PortabilityViolation::TrailingDot => name.len() > 0 && name.last() == '.',
        PortabilityViolation::TrailingSpace => name.len() > 0 && name.last() == ' ',
        PortabilityViolation::LeadingSpace => name.len() > 0 && name[0] == ' ',
        PortabilityViolation::WindowsDeviceName => names_device(stem(name)),
    }
}

pub open spec fn windows_forbids(c: char) -> bool {
    c == '<' || c == '>' || c == '"' || c == '|' || c == '?' || c == '*'
}

/// The rule this character breaks wherever it stands.
pub open spec fn broken_by(c: char) -> Option<PortabilityViolation> {
    if c == '\\' {
        Some(PortabilityViolation::Backslash)
    } else if c == ':' {
        Some(PortabilityViolation::Colon)
    } else if is_ascii_control(c) {
        Some(PortabilityViolation::ControlCharacter)
    } else if windows_forbids(c) {
        Some(PortabilityViolation::WindowsForbiddenCharacter)
    } else {
        None
    }
}

/// Of the rules `name` breaks, the one reported: that of the first
/// character that breaks one, or else the first of the others in the
/// order [`PortabilityViolation`] lists them.
pub open spec fn reported(name: Seq<char>, rule: PortabilityViolation) -> bool {
    &&& violates(name, rule)
    &&& match rule {
        PortabilityViolation::TrailingDot => plain(name),
        PortabilityViolation::TrailingSpace => plain(name),
        PortabilityViolation::LeadingSpace => plain(name) && !violates(name, PortabilityViolation::TrailingDot)
            && !violates(name, PortabilityViolation::TrailingSpace),
        PortabilityViolation::WindowsDeviceName => forall|other: PortabilityViolation|
            other != rule ==> !#[trigger] violates(name, other),
        _ => exists|i: int| 0 <= i < name.len() && broken_by(#[trigger] name[i]) == Some(rule) && plain(name.take(i)),
    }
}

/// No character of `name` breaks a rule by itself.
pub open spec fn plain(name: Seq<char>) -> bool {
    forall|i: int| 0 <= i < name.len() ==> broken_by(#[trigger] name[i]) is None
}

/// The text before the first dot, without the spaces at its end: what
/// Windows compares with its device names (`nul .txt` is `NUL`).
pub open spec fn stem(name: Seq<char>) -> Seq<char> {
    without_end_spaces(match name.index_of_first('.') {
        Some(dot) => name.take(dot),
        None => name,
    })
}

pub open spec fn without_end_spaces(text: Seq<char>) -> Seq<char>
    decreases text.len(),
{
    if text.len() > 0 && text.last() == ' ' { without_end_spaces(text.drop_last()) } else { text }
}

/// Windows opens a device under this name, whatever the ASCII case, with
/// or without an extension: an entry named `NUL` writes to the null device
/// instead of materializing a regular file.
///
/// `COM0` and `LPT0` are ordinary names: Win32 path parsing takes only
/// the digits 1-9 (and the superscripts) as a device number, and
/// Microsoft's "Naming Files, Paths, and Namespaces" dropped the two
/// from its reserved list in 2025 for that reason.  `OneDrive` refuses
/// them as a sync-service rule, not a filesystem one.
///
/// `CONIN$` and `CONOUT$` are absent from that page, but `CreateFile`
/// documents both as names that open the console.  Windows Server 2022
/// resolves them in any directory, with or without an extension, as it
/// does `CON`; Windows Server 2025 creates an ordinary file.
pub open spec fn names_device(stem: Seq<char>) -> bool {
    let name = upper(stem);
    ||| name == "CON"@ || name == "PRN"@ || name == "AUX"@ || name == "NUL"@ || name == "CONIN$"@ || name == "CONOUT$"@
    ||| name.len() == 4 && (name.take(3) == "COM"@ || name.take(3) == "LPT"@) && port_digit(name[3])
}

/// The digits 1 to 9 and the superscripts of 1 to 3 number a port.
pub open spec fn port_digit(c: char) -> bool {
    '1' <= c <= '9' || c == '\u{b9}' || c == '\u{b2}' || c == '\u{b3}'
}

pub open spec fn upper(text: Seq<char>) -> Seq<char> {
    text.map_values(|c: char| to_ascii_uppercase(c))
}

/// Whether the first `len` of `stem`, already in upper case, are `name`.
fn starts_as(stem: &[char], name: &str, len: usize) -> (same: bool)
    requires len <= stem.len(),
    ensures same == (stem@.take(len as int) == name@),
{
    let mut at = 0;
    for ch in seen: name.chars()
        invariant
            seen.seq() == name@,
            at == seen.index(),
            at <= len <= stem.len(),
            stem@.take(at as int) == name@.take(at as int),
    {
        if at == len || stem[at] != ch {
            assert(name@[at as int] == ch);
            assert(stem@.take(len as int) != name@) by {
                if stem@.take(len as int) == name@ { assert(stem@.take(len as int)[at as int] == ch); }
            }
            return false;
        }
        assert(stem@.take(at as int + 1) =~= stem@.take(at as int).push(ch));
        assert(name@.take(at as int + 1) =~= name@.take(at as int).push(ch));
        at += 1;
    }
    assert(name@.take(name@.len() as int) =~= name@);
    assert(at == len ==> stem@.take(len as int) == name@);
    at == len
}

/// `stem` is in upper case.
fn is_device(stem: &[char]) -> (device: bool)
    ensures device == {
        ||| stem@ == "CON"@ || stem@ == "PRN"@ || stem@ == "AUX"@ || stem@ == "NUL"@ || stem@ == "CONIN$"@ || stem@ == "CONOUT$"@
        ||| stem.len() == 4 && (stem@.take(3) == "COM"@ || stem@.take(3) == "LPT"@) && port_digit(stem@[3])
    },
{
    assert(stem@.take(stem@.len() as int) =~= stem@);
    let whole = stem.len();
    starts_as(stem, "CON", whole)
        || starts_as(stem, "PRN", whole)
        || starts_as(stem, "AUX", whole)
        || starts_as(stem, "NUL", whole)
        || starts_as(stem, "CONIN$", whole)
        || starts_as(stem, "CONOUT$", whole)
        || whole == 4
            && (starts_as(stem, "COM", 3) || starts_as(stem, "LPT", 3))
            && matches!(stem[3], '1'..='9' | '\u{b9}' | '\u{b2}' | '\u{b3}')
}

/// Returns the way `component` names a different file across the
/// platforms Cabin targets, or `None` when it is portable.
///
/// `component` must be a single path segment (no `/` separators): the
/// caller has already split the relative path.  This judges only
/// cross-platform aliasing and reserved names; emptiness, `.`, `..`,
/// separators, and absoluteness stay the caller's concern (see
/// [`is_safe_relative_path`](super::is_safe_relative_path)).
pub fn component_portability(component: &str) -> (violation: Option<PortabilityViolation>)
    ensures
        match violation {
            Some(rule) => reported(component@, rule),
            None => forall|rule: PortabilityViolation| !#[trigger] violates(component@, rule),
        },
{
    let (mut first, mut last) = (None, None);
    // Before the first dot, in upper case.
    let mut stem: Vec<char> = Vec::new();
    let mut dotted = false;
    for ch in seen: component.chars()
        invariant
            seen.seq() == component@,
            forall|i: int| 0 <= i < seen.index() ==> (#[trigger] component@[i]) != '\\' && component@[i] != ':'
                && !is_ascii_control(component@[i]) && !windows_forbids(component@[i]),
            first == if seen.index() == 0 { None } else { Some(component@[0]) },
            last == if seen.index() == 0 { None } else { Some(component@[seen.index() - 1]) },
            stem.len() <= seen.index(),
            stem@ == upper(component@.take(stem.len() as int)),
            forall|i: int| 0 <= i < stem.len() ==> (#[trigger] component@[i]) != '.',
            dotted ==> stem.len() < seen.index() && component@[stem.len() as int] == '.',
            !dotted ==> stem.len() == seen.index(),
    {
        assert(component@[seen.index()] == ch);
        if ch == '\\' {
            return Some(PortabilityViolation::Backslash);
        }
        if ch == ':' {
            return Some(PortabilityViolation::Colon);
        }
        // `U+0000`..=`U+001F` and `U+007F`.
        if ch.is_ascii_control() {
            return Some(PortabilityViolation::ControlCharacter);
        }
        if matches!(ch, '<' | '>' | '"' | '|' | '?' | '*') {
            assert(windows_forbids(component@[seen.index()]));
            return Some(PortabilityViolation::WindowsForbiddenCharacter);
        }
        if first.is_none() {
            first = Some(ch);
        }
        last = Some(ch);
        dotted = dotted || ch == '.';
        if !dotted {
            assert(upper(component@.take(stem.len() + 1)) =~= stem@.push(to_ascii_uppercase(ch)));
            stem.push(ch.to_ascii_uppercase());
        }
    }
    if last == Some('.') {
        return Some(PortabilityViolation::TrailingDot);
    }
    if last == Some(' ') {
        return Some(PortabilityViolation::TrailingSpace);
    }
    if first == Some(' ') {
        return Some(PortabilityViolation::LeadingSpace);
    }
    let ghost before = component@.take(stem.len() as int);
    proof {
        component@.index_of_first_ensures('.');
        assert(component@.take(component@.len() as int) =~= component@);
        assert(before.take(before.len() as int) =~= before);
    }
    while stem.last() == Some(&' ')
        invariant
            stem.len() <= before.len(),
            stem@ == upper(before.take(stem.len() as int)),
            without_end_spaces(before.take(stem.len() as int)) == without_end_spaces(before),
        ensures
            stem.len() == 0 || stem@.last() != ' ',
        decreases stem.len(),
    {
        assert(before.take(stem.len() as int).drop_last() =~= before.take(stem.len() - 1));
        stem.pop();
        assert(stem@ =~= upper(before.take(stem.len() as int)));
    }
    assert(stem@ == upper(crate::path::portable::stem(component@)));
    if is_device(&stem) {
        return Some(PortabilityViolation::WindowsDeviceName);
    }
    None
}

} // verus!
