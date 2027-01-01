//! Which file names, and paths of them, a package or source tree may use.

use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::{
    std_specs::char::{is_ascii_control, to_ascii_uppercase},
    utf8::encode_utf8,
};

use super::{
    PortabilityViolation, is_generated_short_name, is_git_dir_name, is_precompiled_header_name,
};
#[cfg(verus_only)]
use super::{generated_short_name, git_dir_name, precompiled_header_name};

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
        PortabilityViolation::IgnorableCodePoint => exists|i: int| 0 <= i < name.len() && ignorable(#[trigger] name[i]),
        PortabilityViolation::GitDirectory => git_dir_name(encode_utf8(name)),
        PortabilityViolation::PrecompiledHeader => precompiled_header_name(encode_utf8(name)),
        PortabilityViolation::WindowsShortName => generated_short_name(name),
    }
}

pub open spec fn windows_forbids(c: char) -> bool {
    c == '<' || c == '>' || c == '"' || c == '|' || c == '?' || c == '*'
}

/// HFS+ ignores this code point when it compares names.
pub open spec fn ignorable(c: char) -> bool {
    '\u{200c}' <= c <= '\u{200f}' || '\u{202a}' <= c <= '\u{202e}' || '\u{206a}' <= c <= '\u{206f}' || c == '\u{feff}'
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
    } else if ignorable(c) {
        Some(PortabilityViolation::IgnorableCodePoint)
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
        PortabilityViolation::WindowsDeviceName => ends_plain(name),
        PortabilityViolation::GitDirectory => ends_plain(name)
            && !violates(name, PortabilityViolation::WindowsDeviceName),
        PortabilityViolation::PrecompiledHeader => ends_plain(name)
            && !violates(name, PortabilityViolation::WindowsDeviceName)
            && !violates(name, PortabilityViolation::GitDirectory),
        PortabilityViolation::WindowsShortName => forall|other: PortabilityViolation|
            other != rule ==> !#[trigger] violates(name, other),
        _ => exists|i: int| 0 <= i < name.len() && broken_by(#[trigger] name[i]) == Some(rule) && plain(name.take(i)),
    }
}

/// No character of `name` breaks a rule by itself.
pub open spec fn plain(name: Seq<char>) -> bool {
    forall|i: int| 0 <= i < name.len() ==> broken_by(#[trigger] name[i]) is None
}

/// [`plain`], and neither end of `name` breaks a rule.
pub open spec fn ends_plain(name: Seq<char>) -> bool {
    &&& plain(name)
    &&& !violates(name, PortabilityViolation::TrailingDot)
    &&& !violates(name, PortabilityViolation::TrailingSpace)
    &&& !violates(name, PortabilityViolation::LeadingSpace)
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

/// Returns why `component` is not allowed in a package or source tree:
/// it names a different file across the platforms Cabin targets, or a
/// file a tool treats as its own.  `None` when it is allowed.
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
                && !is_ascii_control(component@[i]) && !windows_forbids(component@[i]) && !ignorable(component@[i]),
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
        if matches!(ch, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}') {
            assert(ignorable(component@[seen.index()]));
            return Some(PortabilityViolation::IgnorableCodePoint);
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
    // Before the short-name form, which `git~1` also has.
    if is_git_dir_name(component) {
        return Some(PortabilityViolation::GitDirectory);
    }
    if is_precompiled_header_name(component) {
        return Some(PortabilityViolation::PrecompiledHeader);
    }
    if is_generated_short_name(component) {
        return Some(PortabilityViolation::WindowsShortName);
    }
    None
}

/// The parts of `path` between its slashes: one more than it has slashes.
pub open spec fn components(path: Seq<char>) -> Seq<Seq<char>>
    decreases path.len(),
{
    match path.index_of_last('/') {
        Some(slash) if 0 <= slash < path.len() => components(path.take(slash)).push(path.skip(slash + 1)),
        _ => seq![path],
    }
}

pub open spec fn views(parts: Seq<String>) -> Seq<Seq<char>> {
    parts.map_values(|part: String| part@)
}

pub open spec fn joined(parts: Seq<Seq<char>>) -> Seq<char>
    decreases parts.len(),
{
    if parts.len() == 0 {
        seq![]
    } else if parts.len() == 1 {
        parts[0]
    } else {
        joined(parts.drop_last()).push('/') + parts.last()
    }
}

/// `path` is a directory above the one that `parts` name.
pub open spec fn above(path: Seq<char>, parts: Seq<Seq<char>>) -> bool {
    exists|k: int| 0 < k < parts.len() && path == joined(#[trigger] parts.take(k))
}

/// One more part makes a longer path.
pub proof fn lemma_longer(parts: Seq<Seq<char>>, k: int, l: int)
    requires 0 < k < l <= parts.len(),
    ensures joined(parts.take(k)).len() < joined(parts.take(l)).len(),
    decreases l,
{
    assert(parts.take(l).drop_last() =~= parts.take(l - 1));
    if k < l - 1 {
        lemma_longer(parts, k, l - 1);
    }
}

/// The parts of `path` between its slashes.
pub fn split(path: &str) -> (parts: Vec<String>)
    ensures views(parts@) == components(path@),
{
    let mut parts: Vec<String> = Vec::new();
    let mut part = String::new();
    // Where `part` starts.
    let ghost mut from = 0int;
    for ch in seen: path.chars()
        invariant
            seen.seq() == path@,
            0 <= from <= seen.index(),
            part@ == path@.subrange(from, seen.index() as int),
            forall|i: int| from <= i < seen.index() ==> path@[i] != '/',
            parts@.map_values(|part: String| part@).push(part@) == components(path@.take(seen.index() as int)),
    {
        let ghost at = seen.index() as int;
        let ghost before = parts@.map_values(|part: String| part@);
        if ch == '/' {
            let whole = part;
            part = String::new();
            proof {
                lemma_slash(path@.take(at));
                assert(path@.take(at + 1) =~= path@.take(at).push('/'));
                assert(before.push(whole@).push(part@) =~= components(path@.take(at + 1)));
                from = at + 1;
            }
            parts.push(whole);
            assert(parts@.map_values(|part: String| part@) =~= before.push(whole@));
            assert(part@ =~= path@.subrange(from, at + 1));
        } else {
            part.push(ch);
            proof {
                lemma_more(path@.take(at), ch);
                assert(path@.take(at + 1) =~= path@.take(at).push(ch));
            }
            assert(part@ =~= path@.subrange(from, at + 1));
        }
    }
    let ghost before = parts@.map_values(|part: String| part@);
    assert(path@.take(path@.len() as int) =~= path@);
    let ghost last = part@;
    parts.push(part);
    assert(parts@.map_values(|part: String| part@) =~= before.push(last));
    parts
}

/// The path of the first part, of the first two parts and so on.
pub fn leading_paths(parts: &[String]) -> (paths: Vec<String>)
    ensures
        paths@.len() == parts@.len(),
        forall|k: int| 0 < k <= parts@.len() ==> (#[trigger] paths@[k - 1])@ == joined(views(parts@).take(k)),
{
    let ghost all = views(parts@);
    let mut paths: Vec<String> = Vec::new();
    let mut path = String::new();
    for part in seen: parts
        invariant
            all == views(parts@),
            paths@.len() == seen.index(),
            path@ == joined(all.take(seen.index() as int)),
            forall|k: int| 0 < k <= seen.index() ==> (#[trigger] paths@[k - 1])@ == joined(all.take(k)),
    {
        let ghost at = seen.index() as int;
        assert(all.take(at + 1).drop_last() =~= all.take(at));
        assert(all[at] == part@);
        if !paths.is_empty() {
            path.push('/');
        }
        path.push_str(part.as_str());
        assert(path@ =~= joined(all.take(at + 1)));
        paths.push(path.clone());
    }
    paths
}

/// No part has a slash.
pub proof fn lemma_no_slash(path: Seq<char>, i: int)
    requires 0 <= i < components(path).len(),
    ensures !components(path)[i].contains('/'),
    decreases path.len(),
{
    path.index_of_last_ensures('/');
    if let Some(slash) = path.index_of_last('/') {
        if i < components(path.take(slash)).len() {
            lemma_no_slash(path.take(slash), i);
        } else {
            assert(forall|at: int| 0 <= at < path.skip(slash + 1).len() ==> #[trigger] path.skip(slash + 1)[at] == path[slash + 1 + at]);
        }
    }
}

/// What character `at` adds to the parts before it.  A slash ends the path
/// of the first of them.
pub proof fn lemma_walk(path: Seq<char>, at: int)
    requires 0 <= at < path.len(),
    ensures
        ({
            let k = components(path.take(at)).len();
            &&& components(path.take(at + 1)).len() == if path[at] == '/' { k + 1 } else { k }
            &&& path[at] == '/' ==> 0 < k < components(path).len() && joined(components(path).take(k as int)) == path.take(at)
        }),
{
    assert(path.take(at + 1) =~= path.take(at).push(path[at]));
    if path[at] == '/' {
        lemma_slash(path.take(at));
        lemma_first_parts(path, at);
        lemma_joined(path.take(at));
    } else {
        lemma_more(path.take(at), path[at]);
    }
}

/// The parts before a slash are the first ones.
proof fn lemma_first_parts(path: Seq<char>, at: int)
    requires
        0 <= at < path.len(),
        path[at] == '/',
    ensures
        ({
            let first = components(path.take(at));
            0 < first.len() < components(path).len() && components(path).take(first.len() as int) == first
        }),
    decreases path.len(),
{
    path.index_of_last_ensures('/');
    let slash = path.index_of_last('/')->Some_0;
    let before = path.take(slash);
    if at < slash {
        lemma_first_parts(before, at);
        assert(before.take(at) =~= path.take(at));
    }
    let first = components(path.take(at));
    assert(components(path).take(first.len() as int) =~= first);
}

/// The parts make up the path again.
pub proof fn lemma_joined(path: Seq<char>)
    ensures joined(components(path)) == path && components(path).len() > 0,
    decreases path.len(),
{
    path.index_of_last_ensures('/');
    if let Some(slash) = path.index_of_last('/') {
        let parts = components(path);
        lemma_joined(path.take(slash));
        assert(parts.drop_last() =~= components(path.take(slash)));
        assert(joined(parts) =~= path);
    }
}

/// A slash starts a new, empty part.
proof fn lemma_slash(path: Seq<char>)
    ensures components(path.push('/')) == components(path).push(seq![]),
{
    let longer = path.push('/');
    longer.index_of_last_ensures('/');
    let slash = longer.index_of_last('/')->Some_0;
    assert(longer[path.len() as int] == '/');
    assert(slash == path.len());
    assert(longer.take(slash) =~= path);
    assert(longer.skip(slash + 1) =~= seq![]);
}

/// Any other character goes to the end of the last part.
proof fn lemma_more(path: Seq<char>, ch: char)
    requires ch != '/',
    ensures
        components(path.push(ch)) == components(path).drop_last().push(components(path).last().push(ch)),
        components(path).len() > 0,
{
    let longer = path.push(ch);
    path.index_of_last_ensures('/');
    longer.index_of_last_ensures('/');
    match path.index_of_last('/') {
        Some(slash) => {
            assert(longer[slash] == '/');
            assert(longer.index_of_last('/') == Some(slash));
            assert(longer.take(slash) =~= path.take(slash));
            assert(longer.skip(slash + 1) =~= path.skip(slash + 1).push(ch));
        },
        None => {
            assert(longer.index_of_last('/') is None) by {
                if longer.index_of_last('/') is Some {
                    let at = longer.index_of_last('/')->Some_0;
                    assert(path[at] == '/');
                }
            }
        },
    }
    assert(components(path.push(ch)) =~= components(path).drop_last().push(components(path).last().push(ch)));
}

/// No rule is broken.
pub open spec fn portable(name: Seq<char>) -> bool {
    forall|rule: PortabilityViolation| !#[trigger] violates(name, rule)
}

/// Returns the first portability violation among the `/`-separated
/// components of `path`, or `None` when every component is portable.
///
/// A convenience over [`component_portability`] for callers holding a
/// whole forward-slash relative path (an archive entry name).
/// Absoluteness and traversal stay the caller's concern: an empty
/// segment passes, and `.` and `..` report
/// [`PortabilityViolation::TrailingDot`].
pub fn relative_path_portability(path: &str) -> (violation: Option<PortabilityViolation>)
    ensures
        match violation {
            None => forall|i: int| 0 <= i < components(path@).len() ==> portable(#[trigger] components(path@)[i]),
            // That of the first component that breaks one.
            Some(rule) => exists|i: int| 0 <= i < components(path@).len() && reported(#[trigger] components(path@)[i], rule)
                && forall|j: int| 0 <= j < i ==> portable(#[trigger] components(path@)[j]),
        },
{
    let parts = split(path);
    let ghost all = components(path@);
    for part in seen: &parts
        invariant
            all == parts@.map_values(|part: String| part@),
            all == components(path@),
            forall|i: int| 0 <= i < seen.index() ==> portable(#[trigger] all[i]),
    {
        assert(all[seen.index() as int] == part@);
        if let Some(rule) = component_portability(part.as_str()) {
            return Some(rule);
        }
    }
    None
}

/// Every component is a name of its own, of at most `longest` bytes, that
/// means the same on every platform: none is empty, `.` or `..`.
pub open spec fn names_a_file(path: Seq<char>, longest: int) -> bool {
    forall|i: int| 0 <= i < components(path).len() ==> {
        let name = #[trigger] components(path)[i];
        &&& name.len() > 0 && name != "."@ && name != ".."@
        &&& vstd::utf8::encode_utf8(name).len() <= longest
        &&& portable(name)
    }
}

/// Whether `path` is the canonical forward-slash spelling of a file in a
/// tree: relative, without an empty, `.` or `..` component, and with
/// every component portable and of at most `longest` bytes.
pub fn is_portable_file_path(path: &str, longest: usize) -> (safe: bool)
    ensures safe == names_a_file(path@, longest as int),
{
    let parts = split(path);
    let ghost all = components(path@);
    for part in seen: &parts
        invariant
            all == parts@.map_values(|part: String| part@),
            all == components(path@),
            forall|i: int| 0 <= i < seen.index() ==> {
                let name = #[trigger] all[i];
                &&& name.len() > 0 && name != "."@ && name != ".."@
                &&& vstd::utf8::encode_utf8(name).len() <= longest
                &&& portable(name)
            },
    {
        let name = part.as_str();
        assert(all[seen.index() as int] == name@);
        let bytes = name.as_bytes();
        if name.is_empty() || name == "." || name == ".." || bytes.len() > longest
            || component_portability(name).is_some() {
            return false;
        }
    }
    true
}

} // verus!
