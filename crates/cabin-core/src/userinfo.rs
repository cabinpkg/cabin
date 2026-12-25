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

/// `text`, a TOML file or an error that quotes its lines, with `*` for the
/// `user:password` of its URLs and for its registry tokens.  Each byte is
/// replaced by one, so byte offsets stay right.
///
/// The text need not be valid TOML, and a quote or a `#` in the password can
/// be the mistake.  So nothing here relies on where a string or a URL ends:
/// from a line's first URL to its last `@`, everything is hidden.
#[must_use]
pub fn hide_credentials(text: &str) -> String {
    hide(text, &['\n'], userinfo_in_line)
}

/// `message` with `*` for the same as in [`hide_credentials`], but no more
/// than that: a message can name a URL and, after it, `name@version`.
///
/// Every error and warning passes here, since any of them can repeat a value,
/// and a URL can stand where another value belongs.
#[must_use]
pub fn hide_credentials_in_message(message: &str) -> String {
    hide(message, &[' ', '\t', '\n'], userinfo_in_word)
}

/// `text` with `*` for the tokens and the `userinfo` of its pieces, which
/// `separators`, each of one byte, divide.
///
/// Outside Verus, like the functions it calls: the `str` searches have no
/// specification.  The tests below cover the mistakes.
fn hide<I: IntoIterator<Item = Range<usize>>>(
    text: &str,
    separators: &[char],
    userinfo: fn(&str) -> I,
) -> String {
    let mut shown = text.as_bytes().to_vec();
    let mut start = 0;
    for piece in text.split(separators) {
        for hidden in userinfo(piece).into_iter().chain(tokens(piece)) {
            shown[start + hidden.start..start + hidden.end].fill(b'*');
        }
        start += piece.len() + 1;
    }
    // Whole characters became ASCII, so this loses nothing.
    String::from_utf8_lossy(&shown).into_owned()
}

/// Where `line` can have `user:password`: after a colon or two slashes.  A
/// colon before a space is not a URL's: the parser's messages have those.  Nor
/// is that of `C:\`, since an escape in a Windows path is a common mistake.
fn userinfo_in_line(line: &str) -> Option<Range<usize>> {
    let end = line.rfind('@')?;
    let (at, _) = line[..end].match_indices([':', '/']).find(|(at, mark)| {
        let next = line.as_bytes()[at + 1];
        if *mark == ":" {
            let drive = scheme_before(line, *at).len() == 1 && matches!(next, b'/' | b'\\');
            next != b' ' && !drive
        } else {
            next == b'/'
        }
    })?;
    let userinfo = line[at + 1..end].trim_start_matches(['/', '\\']);
    Some(end - userinfo.len()..end)
}

/// The letters and digits before the colon at `colon`.
fn scheme_before(text: &str, colon: usize) -> &str {
    let before = &text[..colon];
    &before[before
        .trim_end_matches(|c: char| c.is_ascii_alphanumeric())
        .len()..]
}

/// Where `word` has the `user:password` of a URL.  More can stand before a
/// URL, such as a directory that it was joined to.
///
/// One pass, since a hostile file can put a long value into a message: the
/// search goes on where an authority ends, or at the colon before that end,
/// which can be the next URL's.
fn userinfo_in_word(word: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = word[from..].find(':') {
        let colon = from + at;
        from = colon + 1;
        let scheme = scheme_before(word, colon);
        let authority = word[from..].trim_start_matches(['/', '\\']);
        let start = word.len() - authority.len();
        // `url` reads these without a slash too.
        let special = ["https", "http", "ftp", "wss", "ws"]
            .iter()
            .any(|special| scheme.eq_ignore_ascii_case(special));
        // One letter is a Windows drive.
        if scheme.len() < 2 || start == from && !special {
            continue;
        }
        let mut end = authority
            .find(['/', '?', '#'])
            .map_or(word.len(), |at| start + at);
        if !Url::parse(&word[colon - scheme.len()..end]).is_ok_and(|url| url.has_host()) {
            // The mistake can be in the password, so any `@` may end it.
            end = word.len();
        }
        let authority = &word[start..end];
        found.extend(authority.rfind('@').map(|at| start..start + at));
        from = end - usize::from(authority.ends_with(':'));
    }
    found
}

/// Where `text` has the secret part of a registry token.  A name can start
/// like one, so only a long part counts; every issued token's is longer.
fn tokens(text: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find("cabin_") {
        let start = from + at + "cabin_".len();
        let rest = &text[start..];
        let minted = rest.starts_with("ses_") || rest.starts_with("tp_");
        let after = rest.trim_start_matches(|c: char| {
            c.is_ascii_alphanumeric() || minted && matches!(c, '-' | '_')
        });
        let end = text.len() - after.len();
        if end - start >= 32 {
            found.push(start..end);
        }
        // Only a minted token can hold the next `cabin_`.
        from = if minted { end } else { start };
    }
    found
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
            // Other spellings of `://`.
            (
                r"https:/u:pw@h https:\u:pw@h HTTP:u:pw@h",
                r"https:/****@h https:\****@h HTTP:****@h",
            ),
            (
                "ftp:u:pw@h ws:u:pw@h wss:u:pw@h",
                "ftp:****@h ws:****@h wss:****@h",
            ),
            // Hiding twice changes nothing.
            ("https://****@h/i", "https://****@h/i"),
        ] {
            assert_eq!(hide_credentials_in_message(message), shown);
        }
        for message in [
            "no https://example.com/a@1.0/c.zip (https://example.com/@b), a/b@1.0",
            r"no C:\work\@scope\lib\cabin.toml: a@b",
            "no b@https://example.com/b.zip (git@example.com:a/b), a@://",
            "no `cabin_manifest_integration_tests_for_windows`, cabin_tp_utils",
        ] {
            assert_eq!(hide_credentials_in_message(message), message);
        }
    }

    /// These would take minutes if every match read on to the end.
    #[test]
    fn a_long_message_is_searched_once() {
        for part in ["aa:/", "https://", "https://a@", "cabin_ses_"] {
            let message = part.repeat(100_000);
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
