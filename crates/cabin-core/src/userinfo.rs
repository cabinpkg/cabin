//! Credentials in a URL or a file: refusing them and hiding them.

use std::ops::Range;

use url::Url;
use vstd::prelude::*;

/// Whether `raw`, given as a URL, carries `user:password@`, or may do so if
/// it is mistyped.
///
/// A path with an `@` counts too, so do not ask about text that may be one.
#[must_use]
pub fn url_contains_credentials(raw: &str) -> bool {
    without_userinfo(raw).is_some()
}

/// Replace the `user:password` of `raw` with `***`, for messages.
///
/// Text that is not a URL with a host may lose more than that: too much is
/// better than a password.
#[must_use]
pub fn redact_userinfo(raw: &str) -> String {
    without_userinfo(raw).unwrap_or_else(|| raw.to_owned())
}

/// `raw` with `***` for its userinfo, if it has one.
///
/// This may find userinfo where the `url` crate reads a path, as in
/// `https://DOMAIN\user:password@host`, but not the other way round.
///
/// Outside Verus: where the authority starts, which repeats what `url` does,
/// and whether there is a host, which `url` answers. It has no specification.
/// The tests below cover the spellings.
fn without_userinfo(raw: &str) -> Option<String> {
    // `url` skips these.
    let text = raw
        .trim_matches(|c| c <= ' ')
        .replace(['\t', '\n', '\r'], "");
    // For `https` it takes any run of slashes and backslashes for the `//`.
    let after_scheme = match text.split_once(':') {
        Some((scheme, rest)) if !scheme.contains('@') && rest.starts_with(['/', '\\']) => rest,
        _ => &text,
    };
    let authority = after_scheme.trim_start_matches(['/', '\\']);
    let has_host = Url::parse(raw).is_ok_and(|url| url.has_host());
    let at = userinfo_end(authority.as_bytes(), has_host)?;
    Some(format!(
        "{}***{}",
        &text[..text.len() - authority.len()],
        &authority[at..]
    ))
}

/// `text`, such as a TOML file or an error that quotes its lines, with `*`
/// for the `user:password` of its URLs and for its registry tokens.  Each
/// byte is replaced by one, so byte offsets stay right.
///
/// The text need not be valid TOML, and a quote or a `#` in the password can
/// be the mistake.  So nothing here relies on where a string or a URL ends:
/// from a line's first URL to its last `@`, everything is hidden.
#[must_use]
pub fn hide_credentials(text: &str) -> String {
    hide(text, line_end, |line| {
        userinfo_in_line(line.as_bytes()).map(|(start, end)| start..end)
    })
}

/// `message` with `*` for the same as in [`hide_credentials`], but no more
/// than that: a message can name a URL and, after it, `name@version`.  So a
/// space ends a URL here, except in quotes.
///
/// Every error and warning passes here, since any of them can repeat a value,
/// and a URL can stand where another value belongs.
#[must_use]
pub fn hide_credentials_in_message(message: &str) -> String {
    hide(message, |text| word_end(text.as_bytes()), userinfo_in_word)
}

/// `value` with `*` for the credentials that [`hide_credentials_in_message`]
/// hides in it when it stands in quotes, for an error about a part of it.
#[must_use]
pub fn hide_credentials_in_value(value: &str) -> String {
    hide(value, str::len, userinfo_in_word)
}

/// `text` with `*` for the tokens and the `userinfo` of its pieces.
/// `piece_end` says where the first one ends, and one byte divides two.
///
/// Outside Verus, like the functions it calls up to [`tokens`]: the methods of
/// `str` that visit every piece, and `url`, have no specification.  What they
/// decide with is proved below, and the tests cover the whole.
fn hide<I: IntoIterator<Item = Range<usize>>>(
    text: &str,
    piece_end: fn(&str) -> usize,
    userinfo: fn(&str) -> I,
) -> String {
    let mut shown = text.as_bytes().to_vec();
    let mut start = 0;
    while start < text.len() {
        let end = start + piece_end(&text[start..]);
        let piece = &text[start..end];
        for hidden in userinfo(piece).into_iter().chain(tokens(piece)) {
            shown[start + hidden.start..start + hidden.end].fill(b'*');
        }
        start = end + 1;
    }
    // Whole characters became ASCII, so this loses nothing.
    String::from_utf8_lossy(&shown).into_owned()
}

fn line_end(text: &str) -> usize {
    text.find('\n').unwrap_or(text.len())
}

/// Where `word` has the `user:password` of a URL.  More can stand before a
/// URL, such as a directory that it was joined to.
///
/// One pass, since a hostile file can put a long value into a message.
fn userinfo_in_word(word: &str) -> Vec<Range<usize>> {
    let bytes = word.as_bytes();
    let mut found = Vec::new();
    let mut from = 0;
    while let Some((url, colon)) = next_url(bytes, from) {
        let start = after_slashes(bytes, colon + 1);
        let end = authority_end(bytes, start);
        let has_host = Url::parse(&word[url..end]).is_ok_and(|url| url.has_host());
        found.extend(userinfo_end(&bytes[start..], has_host).map(|at| start..start + at));
        if !has_host {
            // That was the last `@` of the word.
            break;
        }
        from = next_search(bytes, start, end);
    }
    // Before the first one can be a URL that lost its scheme.
    let before = &bytes[..next_url(bytes, 0).map_or(bytes.len(), |(url, _)| url)];
    if let Some((start, end)) = userinfo_in_line(before)
        && lost_scheme(before, start, end)
    {
        found.push(start..end);
    }
    found
}

/// Where `text` has the secret part of a registry token.
fn tokens(text: &str) -> impl Iterator<Item = Range<usize>> {
    text.match_indices("cabin_").filter_map(|(at, prefix)| {
        let start = at + prefix.len();
        token_len(&text.as_bytes()[start..]).map(|len| start..start + len)
    })
}

verus! {

spec fn ends_authority(byte: u8) -> bool {
    byte == b'/' || byte == b'?' || byte == b'#'
}

/// Whether the byte at `i` is an `@` that can end the userinfo. In a URL with
/// a host, one behind a `/`, `?` or `#` cannot. In other text it can, because
/// such a character in a password can be what makes the URL invalid.
spec fn ends_userinfo(text: Seq<u8>, has_host: bool, i: int) -> bool {
    &&& 0 <= i < text.len() && text[i] == b'@'
    &&& has_host ==> forall|j: int| 0 <= j < i ==> !ends_authority(#[trigger] text[j])
}

/// The last `@` that can end the userinfo.
fn userinfo_end(text: &[u8], has_host: bool) -> (at: Option<usize>)
    ensures
        match at {
            Some(at) => ends_userinfo(text@, has_host, at as int)
                && forall|i: int| #[trigger] ends_userinfo(text@, has_host, i) ==> i <= at,
            None => forall|i: int| !#[trigger] ends_userinfo(text@, has_host, i),
        },
{
    let mut at = None;
    for (i, byte) in iter: text.iter().enumerate()
        invariant
            has_host ==> forall|j: int| 0 <= j < iter.index() ==>
                !ends_authority(#[trigger] text@[j]),
            match at {
                Some(at) => at < iter.index() && ends_userinfo(text@, has_host, at as int)
                    && forall|j: int| #[trigger] ends_userinfo(text@, has_host, j)
                        && j < iter.index() ==> j <= at,
                None => forall|j: int| #[trigger] ends_userinfo(text@, has_host, j)
                    ==> j >= iter.index(),
            },
    {
        if has_host && matches!(*byte, b'/' | b'?' | b'#') {
            return at;
        }
        if *byte == b'@' {
            at = Some(i);
        }
    }
    at
}

spec fn is_name(byte: u8) -> bool {
    b'0' <= byte <= b'9' || b'A' <= byte <= b'Z' || b'a' <= byte <= b'z'
}

/// `url` takes either for the slashes of `://`.
spec fn is_slash(byte: u8) -> bool {
    byte == b'/' || byte == b'\\'
}

spec fn slashes(text: Seq<u8>, from: int, to: int) -> bool {
    forall|i: int| from <= i < to ==> is_slash(#[trigger] text[i])
}

/// `start` is where the letters and digits before `colon` start.
spec fn is_scheme(text: Seq<u8>, start: int, colon: int) -> bool {
    &&& 0 <= start <= colon <= text.len()
    &&& forall|i: int| start <= i < colon ==> is_name(#[trigger] text[i])
    &&& start > 0 ==> !is_name(text[start - 1])
}

spec fn is_letter(byte: u8, lower: u8) -> bool {
    byte == lower || byte == lower - 32
}

/// The schemes after which `url` needs no slash to read a host.
spec fn is_special(name: Seq<u8>) -> bool {
    ||| name.len() == 5 && is_letter(name[0], b'h') && is_letter(name[1], b't') && is_letter(
        name[2],
        b't',
    ) && is_letter(name[3], b'p') && is_letter(name[4], b's')
    ||| name.len() == 4 && is_letter(name[0], b'h') && is_letter(name[1], b't') && is_letter(
        name[2],
        b't',
    ) && is_letter(name[3], b'p')
    ||| name.len() == 3 && is_letter(name[0], b'f') && is_letter(name[1], b't') && is_letter(
        name[2],
        b'p',
    )
    ||| name.len() == 3 && is_letter(name[0], b'w') && is_letter(name[1], b's') && is_letter(
        name[2],
        b's',
    )
    ||| name.len() == 2 && is_letter(name[0], b'w') && is_letter(name[1], b's')
}

/// The scheme of a URL goes from `url` to the colon at `colon`. One letter is
/// a Windows drive.
spec fn is_url(text: Seq<u8>, url: int, colon: int) -> bool {
    &&& 0 <= colon < text.len() && text[colon] == b':'
    &&& is_scheme(text, url, colon) && colon - url >= 2
    &&& colon + 1 < text.len() && is_slash(text[colon + 1]) || is_special(
        text.subrange(url, colon),
    )
}

fn after_slashes(text: &[u8], from: usize) -> (at: usize)
    requires
        from <= text@.len(),
    ensures
        from <= at <= text@.len(),
        slashes(text@, from as int, at as int),
        at < text@.len() ==> !is_slash(text@[at as int]),
{
    let mut at = from;
    while at < text.len() && (text[at] == b'/' || text[at] == b'\\')
        invariant
            from <= at <= text@.len(),
            slashes(text@, from as int, at as int),
        decreases text@.len() - at,
    {
        at += 1;
    }
    at
}

fn letter(byte: u8, lower: u8) -> (is: bool)
    requires
        lower >= 32,
    ensures
        is == is_letter(byte, lower),
{
    byte == lower || byte == lower - 32
}

/// Where the scheme before `colon` starts, if it is a URL's.
fn url_start(text: &[u8], colon: usize) -> (url: Option<usize>)
    requires
        colon < text@.len(),
    ensures
        match url {
            Some(url) => is_url(text@, url as int, colon as int),
            None => forall|url: int| !#[trigger] is_url(text@, url, colon as int),
        },
{
    if text[colon] != b':' {
        return None;
    }
    let mut url = colon;
    while url > 0 && matches!(text[url - 1], b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z')
        invariant
            url <= colon < text@.len(),
            forall|i: int| url <= i < colon ==> is_name(#[trigger] text@[i]),
        decreases url,
    {
        url -= 1;
    }
    assert(forall|other: int| #[trigger] is_url(text@, other, colon as int) ==> other == url) by {
        assert forall|other: int| #[trigger] is_url(text@, other, colon as int) implies other
            == url by {
            if other < url {
                assert(is_name(text@[url - 1]));
            } else if other > url {
                assert(is_name(text@[other - 1]));
            }
        }
    }
    let len = colon - url;
    let ghost name = text@.subrange(url as int, colon as int);
    assert(forall|i: int| 0 <= i < len ==> #[trigger] name[i] == text@[url + i]);
    let slash = colon + 1 < text.len() && (text[colon + 1] == b'/' || text[colon + 1] == b'\\');
    let special = match len {
        5 => letter(text[url], b'h') && letter(text[url + 1], b't') && letter(text[url + 2], b't')
            && letter(text[url + 3], b'p') && letter(text[url + 4], b's'),
        4 => letter(text[url], b'h') && letter(text[url + 1], b't') && letter(text[url + 2], b't')
            && letter(text[url + 3], b'p'),
        3 => letter(text[url], b'f') && letter(text[url + 1], b't') && letter(text[url + 2], b'p')
            || letter(text[url], b'w') && letter(text[url + 1], b's') && letter(
            text[url + 2],
            b's',
        ),
        2 => letter(text[url], b'w') && letter(text[url + 1], b's'),
        _ => false,
    };
    assert(special == is_special(name));
    if len >= 2 && (slash || special) {
        Some(url)
    } else {
        None
    }
}

/// The first URL whose colon is not before `from`: its start and its colon.
fn next_url(text: &[u8], from: usize) -> (found: Option<(usize, usize)>)
    requires
        from <= text@.len(),
    ensures
        match found {
            Some((url, colon)) => {
                &&& from <= colon && is_url(text@, url as int, colon as int)
                &&& forall|url: int, other: int| #[trigger]
                    is_url(text@, url, other) && from <= other ==> colon <= other
            },
            None => forall|url: int, colon: int| #[trigger]
                is_url(text@, url, colon) ==> colon < from,
        },
{
    let mut colon = from;
    while colon < text.len()
        invariant
            from <= colon <= text@.len(),
            forall|url: int, other: int| #[trigger]
                is_url(text@, url, other) && from <= other ==> colon <= other,
        decreases text@.len() - colon,
    {
        if let Some(url) = url_start(text, colon) {
            return Some((url, colon));
        }
        colon += 1;
    }
    None
}

spec fn is_quote(byte: u8) -> bool {
    byte == b'`' || byte == b'"' || byte == b'\''
}

spec fn is_space(byte: u8) -> bool {
    byte == b' ' || byte == b'\t' || byte == b'\n'
}

/// The first white space of `text` from `from` on, or its end, is at `at`.
spec fn is_next_space(text: Seq<u8>, from: int, at: int) -> bool {
    &&& from <= at <= text.len()
    &&& at < text.len() ==> is_space(text[at])
    &&& forall|i: int| from <= i < at ==> !is_space(#[trigger] text[i])
}

fn next_space(text: &[u8], from: usize) -> (at: usize)
    requires
        from <= text@.len(),
    ensures
        is_next_space(text@, from as int, at as int),
{
    let mut at = from;
    while at < text.len() && !matches!(text[at], b' ' | b'\t' | b'\n')
        invariant
            from <= at <= text@.len(),
            forall|i: int| from <= i < at ==> !is_space(#[trigger] text@[i]),
        decreases text@.len() - at,
    {
        at += 1;
    }
    at
}

/// The first `quote` from `from` on is at `at`, on the same line.
spec fn closes(text: Seq<u8>, from: int, quote: u8, at: int) -> bool {
    &&& from <= at < text.len()
    &&& text[at] == quote
    &&& forall|i: int| from <= i < at ==> #[trigger] text[i] != quote && text[i] != b'\n'
}

fn close_quote(text: &[u8], from: usize, quote: u8) -> (close: Option<usize>)
    requires
        from <= text@.len(),
        is_quote(quote),
    ensures
        match close {
            Some(at) => closes(text@, from as int, quote, at as int),
            None => forall|at: int| !closes(text@, from as int, quote, at),
        },
{
    let mut at = from;
    while at < text.len() && text[at] != b'\n'
        invariant
            from <= at <= text@.len(),
            forall|i: int| from <= i < at ==> #[trigger] text@[i] != quote && text@[i] != b'\n',
        decreases text@.len() - at,
    {
        if text[at] == quote {
            return Some(at);
        }
        at += 1;
    }
    None
}

/// The first word of `text` ends at `end`.  Up to a quote that it opens and
/// that closes later on the line, all is one word, since a password can have a
/// space.
spec fn ends_word(text: Seq<u8>, end: int) -> bool {
    exists|space: int| #[trigger]
        is_next_space(text, 0, space) && match open_at_end(text.subrange(0, space)) {
            Some(quote) => {
                ||| exists|close: int| #[trigger]
                    closes(text, space, quote, close) && is_next_space(text, close, end)
                ||| (forall|close: int| !closes(text, space, quote, close)) && end == space
            },
            None => end == space,
        }
}

fn word_end(text: &[u8]) -> (end: usize)
    ensures
        ends_word(text@, end as int),
{
    let space = next_space(text, 0);
    let Some(quote) = open_quote(vstd::slice::slice_subrange(text, 0, space)) else {
        return space;
    };
    match close_quote(text, space, quote) {
        Some(close) => next_space(text, close),
        None => space,
    }
}

/// Whether a quote opens at `i`.  One after a letter or a digit is an
/// apostrophe or closes another one.
spec fn opens(word: Seq<u8>, i: int) -> bool {
    is_quote(word[i]) && (i == 0 || !is_name(word[i - 1]))
}

/// The quote that is open at the end of `word`.
spec fn open_at_end(word: Seq<u8>) -> Option<u8>
    decreases word.len(),
{
    if word.len() == 0 {
        None
    } else {
        let i = word.len() - 1;
        match open_at_end(word.drop_last()) {
            Some(quote) => if word[i] == quote { None } else { Some(quote) },
            None => if opens(word, i) { Some(word[i]) } else { None },
        }
    }
}

fn open_quote(word: &[u8]) -> (quote: Option<u8>)
    ensures
        quote == open_at_end(word@),
        quote matches Some(quote) ==> is_quote(quote),
{
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < word.len()
        invariant
            i <= word@.len(),
            quote == open_at_end(word@.take(i as int)),
            quote matches Some(quote) ==> is_quote(quote),
        decreases word@.len() - i,
    {
        let byte = word[i];
        assert(word@.take(i + 1).drop_last() =~= word@.take(i as int));
        quote = match quote {
            Some(open) if byte == open => None,
            Some(open) => Some(open),
            None if matches!(byte, b'`' | b'"' | b'\'')
                && (i == 0 || !matches!(word[i - 1], b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z')) => Some(byte),
            None => None,
        };
        i += 1;
    }
    assert(word@.take(i as int) =~= word@);
    quote
}

spec fn two_colons(word: Seq<u8>, i: int) -> bool {
    word[i] == b':' && word[i + 1] == b':'
}

/// Whether the userinfo at `start..end` is of a URL that lost its scheme.
/// C++ names have `::`, and a path can have `//`, but no colon after it.
fn lost_scheme(word: &[u8], start: usize, end: usize) -> (lost: bool)
    requires
        start <= end <= word@.len(),
    ensures
        lost <==> {
            &&& exists|i: int| 0 <= i < end && start <= i + 1 && #[trigger] word@[i] == b':'
            &&& forall|i: int| 0 <= i < end - 1 ==> !#[trigger] two_colons(word@, i)
        },
{
    let mut colon = false;
    let mut i = 0;
    while i < end
        invariant
            i <= end <= word@.len(),
            colon <==> exists|j: int| 0 <= j < i && start <= j + 1 && #[trigger] word@[j] == b':',
            forall|j: int| 0 <= j < i && j < end - 1 ==> !#[trigger] two_colons(word@, j),
        decreases end - i,
    {
        if word[i] == b':' {
            if i + 1 < end && word[i + 1] == b':' {
                assert(two_colons(word@, i as int));
                return false;
            }
            colon = colon || start <= i + 1;
        }
        i += 1;
    }
    colon
}

/// Where the authority that starts at `start` ends.
fn authority_end(text: &[u8], start: usize) -> (end: usize)
    requires
        start <= text@.len(),
    ensures
        start <= end <= text@.len(),
        forall|i: int| start <= i < end ==> !ends_authority(#[trigger] text@[i]),
        end < text@.len() ==> ends_authority(text@[end as int]),
{
    let mut end = start;
    while end < text.len() && !matches!(text[end], b'/' | b'?' | b'#')
        invariant
            start <= end <= text@.len(),
            forall|i: int| start <= i < end ==> !ends_authority(#[trigger] text@[i]),
        decreases text@.len() - end,
    {
        end += 1;
    }
    end
}

/// Where to look for the next URL behind an authority: at its end, or at the
/// colon of a URL that starts in it and whose slashes reach the end, as in
/// `https://https:`.  One whose authority starts in it is not looked at, since
/// an `@` there ends the userinfo of both.
fn next_search(text: &[u8], start: usize, end: usize) -> (from: usize)
    requires
        start <= end <= text@.len(),
    ensures
        start <= from <= end,
        from < end ==> text@[from as int] == b':' && slashes(text@, from + 1, end as int),
        forall|url: int, colon: int| #[trigger]
            is_url(text@, url, colon) && start <= colon < from ==> !slashes(
                text@,
                colon + 1,
                end as int,
            ),
{
    let mut before = end;
    while before > start && (text[before - 1] == b'/' || text[before - 1] == b'\\')
        invariant
            start <= before <= end <= text@.len(),
            slashes(text@, before as int, end as int),
        decreases before,
    {
        before -= 1;
    }
    let from = if before > start && text[before - 1] == b':' {
        before - 1
    } else {
        end
    };
    assert forall|url: int, colon: int| #[trigger]
        is_url(text@, url, colon) && start <= colon < from implies !slashes(
        text@,
        colon + 1,
        end as int,
    ) by {
        if slashes(text@, colon + 1, end as int) {
            assert(colon < before);
            assert(colon + 1 < before ==> is_slash(text@[before - 1]));
        }
    }
    from
}

/// `:` or `//` can stand before `user:password` at `i`.  A colon before a
/// space cannot: the parser's messages have those.  Nor can that of `C:\`,
/// since an escape in a Windows path is a common mistake.
spec fn opens_userinfo(line: Seq<u8>, i: int) -> bool {
    &&& 0 <= i && i + 1 < line.len()
    &&& if line[i] == b':' {
        line[i + 1] != b' ' && !(is_slash(line[i + 1]) && is_drive(line, i))
    } else {
        line[i] == b'/' && line[i + 1] == b'/'
    }
}

spec fn is_drive(line: Seq<u8>, colon: int) -> bool {
    &&& colon > 0 && is_name(line[colon - 1])
    &&& colon > 1 ==> !is_name(line[colon - 2])
}

/// Where `line` can have `user:password`: from behind the first `:` or `//`
/// that can stand before it to the last `@`.
fn userinfo_in_line(line: &[u8]) -> (found: Option<(usize, usize)>)
    ensures
        match found {
            Some((start, end)) => {
                &&& start <= end < line@.len() && line@[end as int] == b'@' && !is_slash(
                    line@[start as int],
                )
                &&& forall|i: int| end < i < line@.len() ==> #[trigger] line@[i] != b'@'
                &&& exists|open: int| #[trigger]
                    opens_userinfo(line@, open) && open < start && slashes(
                        line@,
                        open + 1,
                        start as int,
                    ) && forall|i: int| i < open ==> !#[trigger] opens_userinfo(line@, i)
            },
            None => forall|i: int, end: int| #[trigger]
                opens_userinfo(line@, i) && i < end < line@.len() ==> #[trigger] line@[end] != b'@',
        },
{
    let mut end = line.len();
    while end > 0 && line[end - 1] != b'@'
        invariant
            end <= line@.len(),
            forall|i: int| end <= i < line@.len() ==> #[trigger] line@[i] != b'@',
        decreases end,
    {
        end -= 1;
    }
    if end == 0 {
        return None;
    }
    let end = end - 1;
    let mut i = 0;
    while i < end
        invariant
            i <= end < line@.len(),
            line@[end as int] == b'@',
            forall|j: int| end < j < line@.len() ==> #[trigger] line@[j] != b'@',
            forall|j: int| j < i ==> !#[trigger] opens_userinfo(line@, j),
        decreases end - i,
    {
        let slash = line[i + 1] == b'/' || line[i + 1] == b'\\';
        let opens = match line[i] {
            b':' => line[i + 1] != b' ' && !(slash && drive(line, i)),
            b'/' => line[i + 1] == b'/',
            _ => false,
        };
        assert(opens == opens_userinfo(line@, i as int));
        if opens {
            let start = after_slashes(line, i + 1);
            assert(start > end ==> is_slash(line@[end as int]));
            return Some((start, end));
        }
        i += 1;
    }
    None
}

fn drive(line: &[u8], colon: usize) -> (is: bool)
    requires
        colon < line@.len(),
    ensures
        is == is_drive(line@, colon as int),
{
    colon > 0 && matches!(line[colon - 1], b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z') && !(colon > 1
        && matches!(line[colon - 2], b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z'))
}

/// Only the marked kinds of token have `-` and `_` in them.
spec fn in_token(text: Seq<u8>, i: int) -> bool {
    is_name(text[i]) || (text[i] == b'-' || text[i] == b'_') && {
        ||| text.len() > 3 && text[0] == b's' && text[1] == b'e' && text[2] == b's' && text[3]
            == b'_'
        ||| text.len() > 2 && text[0] == b't' && text[1] == b'p' && text[2] == b'_'
    }
}

/// The length of the token that `text`, what follows `cabin_`, starts with.  A
/// name can start like one, so only a long one counts; every issued token is
/// longer.  `cabin-credentials` takes none over 512.
fn token_len(text: &[u8]) -> (len: Option<usize>)
    ensures
        match len {
            Some(len) => {
                &&& 32 <= len <= 512 && len <= text@.len()
                &&& forall|i: int| 0 <= i < len ==> #[trigger] in_token(text@, i)
                &&& len < 512 && len < text@.len() ==> !in_token(text@, len as int)
            },
            None => text@.len() < 32 || exists|i: int| 0 <= i < 32 && !#[trigger] in_token(
                text@,
                i,
            ),
        },
{
    let marked = text.len() > 3 && text[0] == b's' && text[1] == b'e' && text[2] == b's' && text[3]
        == b'_' || text.len() > 2 && text[0] == b't' && text[1] == b'p' && text[2] == b'_';
    let mut len = 0;
    while len < text.len() && len < 512
        invariant_except_break
            len <= text@.len(),
            len <= 512,
            forall|i: int| 0 <= i < len ==> #[trigger] in_token(text@, i),
        invariant
            marked == {
                ||| text@.len() > 3 && text@[0] == b's' && text@[1] == b'e' && text@[2] == b's'
                    && text@[3] == b'_'
                ||| text@.len() > 2 && text@[0] == b't' && text@[1] == b'p' && text@[2] == b'_'
            },
        ensures
            len <= text@.len(),
            len <= 512,
            forall|i: int| 0 <= i < len ==> #[trigger] in_token(text@, i),
            len < 512 && len < text@.len() ==> !in_token(text@, len as int),
        decreases text@.len() - len,
    {
        let inside = match text[len] {
            b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' => true,
            b'-' | b'_' => marked,
            _ => false,
        };
        assert(inside == in_token(text@, len as int));
        if !inside {
            break;
        }
        len += 1;
    }
    if len >= 32 {
        Some(len)
    } else {
        None
    }
}

} // verus!

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn userinfo_is_refused_and_hidden() {
        for (raw, shown) in [
            ("https://user:pw@h/i", "https://***@h/i"),
            ("https://token@h:8080?q#f", "https://***@h:8080?q#f"),
            ("https://:pw@h/i", "https://***@h/i"),
            ("https://user:p@w@h/@scope", "https://***@h/@scope"),
            (r"https://DOMAIN\user:pw@h/i", "https://***@h/i"),
            ("https:/user:pw@h/i", "https:/***@h/i"),
            ("https:///user:pw@h/i", "https:///***@h/i"),
            (r"https:\\user:pw@h/i", r"https:\\***@h/i"),
            ("https:user:pw@h/i", "***@h/i"),
            (" https://user:pw@h/i", "https://***@h/i"),
            ("https:/\t/user:pw@h/i", "https://***@h/i"),
            // Not a URL with a host, but still somebody's password.
            ("https:/user:pw@not a host/i", "https:/***@not a host/i"),
            ("https://user:p/w@h/i", "https://***@h/i"),
            ("url=https://user:pw@h/i", "url=https://***@h/i"),
            ("url: https://user:pw@h/i", "***@h/i"),
            ("user:pw@h/i", "***@h/i"),
            ("//user:pw@h", "//***@h"),
            ("token@h:/i", "***@h:/i"),
        ] {
            assert!(url_contains_credentials(raw), "{raw}");
            assert_eq!(redact_userinfo(raw), shown);
        }
    }

    #[test]
    fn credentials_in_a_file_are_hidden_where_they_stand() {
        for (text, shown) in [
            ("u = https://user:pw@h/i", "u = https://*******@h/i"),
            (r#"u = "https:/user:pw@h/i"#, r#"u = "https:/*******@h/i"#),
            (r#"u = "https:user:pw@h/i""#, r#"u = "https:*******@h/i""#),
            (r#"u = "user:pw@h/i""#, r#"u = "user:**@h/i""#),
            (r#"u = "https://D\u:pw@h/i""#, r#"u = "https://******@h/i""#),
            // The password has a character that ends a string or a URL.
            (r#"u = "https://u:p"w@h/i""#, r#"u = "https://*****@h/i""#),
            (r#"u = "https://u:p",w@h/i""#, r#"u = "https://******@h/i""#),
            (
                r#"u = "https://u:#pw@h/i" x"#,
                r#"u = "https://*****@h/i" x"#,
            ),
            (r#"u = "https://u:p w@h/i""#, r#"u = "https://*****@h/i""#),
            // The mistake is in the scheme.
            ("u = https//pw@h/i", "u = https//**@h/i"),
            ("u = https: //pw@h/i", "u = https: //**@h/i"),
            (r"u = 'C:\https://u:pw@h'", r"u = 'C:\https://****@h'"),
            (
                "a = ['https://ü:pw@h']\nb = 'https://u:pw@h'",
                "a = ['https://*****@h']\nb = 'https://****@h'",
            ),
            (
                r#"invalid type: string "https://u:pw@h/i", expected a map"#,
                r#"invalid type: string "https://****@h/i", expected a map"#,
            ),
            (
                r#"token = "cabin_ses_0123456789abcdefghij-ABCDEFG_""#,
                r#"token = "cabin_*********************************""#,
            ),
            (
                "cabin_0123456789abcdefghijABCDEFGHIJ01",
                "cabin_********************************",
            ),
            (
                "cabin_cabin_tp_0123456789abcdefghij-ABCDEFGH_",
                "cabin_cabin_*********************************",
            ),
        ] {
            assert_eq!(hide_credentials(text), shown);
        }
    }

    #[test]
    fn a_file_without_credentials_is_shown_as_it_is() {
        for text in [
            r#"url = "https://example.com/a.zip""#,
            r#"authors = ["Me <me@example.com>"]"#,
            "git@example.com:a/b",
            r#"path = "C:\Users\Build Team\@scope""#,
            "[target.cabin_examples]",
            "invalid type: string \"a@b\", expected a map",
        ] {
            assert_eq!(hide_credentials(text), text);
        }
    }

    #[test]
    fn a_message_loses_only_the_credentials() {
        for (message, shown) in [
            (
                "no `https://u:pw@h/i` for a/b@1.0",
                "no `https://****@h/i` for a/b@1.0",
            ),
            (
                "no /home/me/https://u:pw@h/i",
                "no /home/me/https://****@h/i",
            ),
            (
                r#"bad "X=https://u:pw@h/i" (https://pw@h)"#,
                r#"bad "X=https://****@h/i" (https://**@h)"#,
            ),
            (
                "`cabin_0123456789abcdefghijABCDEFGHIJ01`",
                "`cabin_********************************`",
            ),
            // Quotes in the password, a second `@`, and a second URL.
            (r#"`https://u:p"w'@h/i`"#, "`https://******@h/i`"),
            ("me@x/https://u:pw@h/a@1.0", "me@x/https://****@h/a@1.0"),
            (
                "https://h/a@1,https://u:pw@h",
                "https://h/a@1,https://****@h",
            ),
            ("https://u:pw@https://u:pw@h", "https://****@https://****@h"),
            (r"https://ws:\/u:pw@h", r"https://ws:\/****@h"),
            // No host before the first `#` or `/`.
            ("https://#pw@h/i", "https://***@h/i"),
            ("abc:/u:p/w@h", "abc:/*****@h"),
            // Other spellings of `://`.
            (
                r"https:/u:pw@h https:\u:pw@h HTTP:u:pw@h",
                r"https:/****@h https:\****@h HTTP:****@h",
            ),
            (
                "ftp:u:pw@h ws:u:pw@h wss:u:pw@h",
                "ftp:****@h ws:****@h wss:****@h",
            ),
            // A space in quotes, whether the value starts with the URL or not.
            (
                r#"no 'a/b@https://u:p w@h' or "X=https://u:1 2 3@h/i" for a/b@1.0"#,
                r#"no 'a/b@https://*****@h' or "X=https://*******@h/i" for a/b@1.0"#,
            ),
            (
                "`cc --url=https://u:p w@h` and ' u:p w@h/i'",
                "`cc --url=https://*****@h` and ' u:***@h/i'",
            ),
            ("\"x https://u:p'w@h\"", "\"x https://*****@h\""),
            ("'x https://u:p'w@h' a/b@1.0", "'x https://*****@h' a/b@1.0"),
            ("`https://u:p w@h", "`https://u:p w@h"),
            // No scheme, or one that `url` does not take for one.
            ("no `u:p/w@h/i`, a/b@1.0", "no `u:***@h/i`, a/b@1.0"),
            ("//u:pw@h x:/u:pw@h", "//****@h x:/u:**@h"),
            ("u:pw@h/?to=https://h/", "u:**@h/?to=https://h/"),
            ("u:pw@[::1]:80", "u:**@[::1]:80"),
            // Hiding twice changes nothing.
            ("https://****@h/i", "https://****@h/i"),
        ] {
            assert_eq!(hide_credentials_in_message(message), shown);
        }
        for message in [
            "no https://example.com/a@1.0/c.zip (https://example.com/@b), a/b@1.0",
            r"no C:\work\@scope\lib\cabin.toml: a@b",
            "no b@https://example.com/b.zip (git@example.com:a/b), a@://",
            "no build//packages/fmt@10/cabin.toml",
            "no `cabin_manifest_integration_tests_for_windows`, cabin_tp_utils",
            "can't use `https://h/i` or 'https://h' for `a/b:c`, ns::name@1.0 or a/b@1.0",
        ] {
            assert_eq!(hide_credentials_in_message(message), message);
        }
    }

    #[test]
    fn a_value_is_hidden_as_in_quotes() {
        for value in [
            "https://u:p w@h/i",
            "a/b@https://u:p w@h",
            "u:p w@h/i",
            " my https://u:p w@h",
            "fmtlib::fmt@10",
            "https://github.com/fmtlib/fmt@10",
        ] {
            let hidden = hide_credentials_in_value(value);
            assert_eq!(
                hide_credentials_in_message(&format!("no '{value}' for a/b@1.0")),
                format!("no '{hidden}' for a/b@1.0")
            );
        }
    }

    /// These would take minutes if every match read on to the end.
    #[test]
    fn a_long_message_is_searched_once() {
        for part in [
            "aa:/",
            "https://",
            "https://a@",
            r",https:\\a",
            "cabin_ses_",
            "`https://h ",
            "'\"`https://h ",
        ] {
            let message = format!("https://h{}", part.repeat(100_000));
            assert_eq!(hide_credentials_in_message(&message).len(), message.len());
        }
    }

    #[test]
    fn an_at_sign_after_the_host_is_no_userinfo() {
        for raw in [
            "https://example.com/index",
            "https://example.com/@scope/index",
            "https://example.com?token=a@b",
            "https://example.com#a@b",
            "not a url",
        ] {
            assert!(!url_contains_credentials(raw), "{raw}");
            assert_eq!(redact_userinfo(raw), raw);
        }
    }
}
