//! Credentials written into a URL: refusing them and hiding them.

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
