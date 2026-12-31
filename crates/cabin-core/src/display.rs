//! Optional per-version information for the package catalog.

use std::cell::Cell;

use serde::Serialize;
use thiserror::Error;
use url::{Position, Url};
use vstd::prelude::*;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(remote = "PackageDisplay", rename_all = "kebab-case")]
#[verus_verify]
pub struct PackageDisplay {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub documentation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub readme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license_file: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
}

crate::impl_serde!(Serialize for PackageDisplay);

#[derive(Debug, Error)]
pub enum DisplayError {
    #[error(
        "invalid `[package] description`: expected a nonblank line of plain text up to 512 bytes"
    )]
    Description,
    #[error(
        "invalid `[package] {field}`: expected an absolute HTTPS URL up to 2048 bytes without credentials, whitespace or unencoded special characters"
    )]
    Url { field: &'static str },
    #[error("invalid `[package] {field}`: expected a portable package-relative file path")]
    File { field: &'static str },
    #[error(
        "invalid `[package] keywords`: expected at most five words of 1 to 20 ASCII letters, digits, '-', '_' or '+', starting with a letter or digit"
    )]
    Keywords,
}

impl DisplayError {
    /// The `[package]` field that is invalid.
    #[must_use]
    pub fn field(&self) -> &'static str {
        match self {
            Self::Description => "description",
            Self::Url { field } | Self::File { field } => field,
            Self::Keywords => "keywords",
        }
    }
}

impl PackageDisplay {
    /// Normalize public links and check the declarations. File paths follow
    /// the rules of `[package] include`. Archive membership is checked later.
    ///
    /// # Errors
    /// Returns the first invalid field without quoting potentially private input.
    pub fn checked(mut self) -> Result<Self, DisplayError> {
        if let Some(text) = &self.description
            && !valid_description(
                text,
                text.trim(),
                &crate::escape_control_chars(text),
                text.contains(['\u{2028}', '\u{2029}']),
            )
        {
            return Err(DisplayError::Description);
        }
        for (field, link) in [
            ("repository", &mut self.repository),
            ("homepage", &mut self.homepage),
            ("documentation", &mut self.documentation),
        ] {
            if let Some(value) = link {
                let violation = Cell::new(false);
                let url = Url::options()
                    .syntax_violation_callback(Some(&|_| violation.set(true)))
                    .parse(value)
                    .map_err(|_| DisplayError::Url { field })?;
                if !valid_link(
                    url.as_str(),
                    url.scheme(),
                    url.has_host(),
                    &url[Position::BeforeUsername..Position::BeforeHost],
                    violation.get(),
                    value.chars().any(char::is_whitespace),
                ) {
                    return Err(DisplayError::Url { field });
                }
                *value = url.into();
            }
        }
        self.check_files(|path| crate::upstream::is_safe_archive_path(path))
            .map_err(|(field, _)| DisplayError::File { field })?;
        if !valid_keywords(&self.keywords) {
            return Err(DisplayError::Keywords);
        }
        Ok(self)
    }
}

verus! {

// The caller supplies the standard library's Unicode trim and line separator
// check and Cabin's control/bidi escaping of the same input.
fn valid_description(text: &str, trimmed: &str, escaped: &str, separator: bool) -> (ok: bool)
    ensures ok == (text.len() <= 512 && trimmed@.len() > 0
        && text@ == escaped@ && !separator),
{
    text.len() <= 512 && !trimmed.is_empty() && text == escaped && !separator
}

// The parser supplies the normalized URL and the entire userinfo span
// before the host. An @ in a path or query falls outside that span.
fn valid_link(
    url: &str, scheme: &str, host: bool, userinfo: &str,
    violation: bool, whitespace: bool,
) -> (ok: bool)
    ensures ok == (url.len() <= 2048 && scheme@ == "https"@ && host
        && userinfo@.len() == 0 && !violation && !whitespace),
{
    url.len() <= 2048 && scheme == "https" && host && userinfo.is_empty()
        && !violation && !whitespace
}

spec fn keyword(bytes: Seq<u8>) -> bool {
    &&& 1 <= bytes.len() <= 20
    &&& forall|i: int| 0 <= i < bytes.len() ==> {
        let b = #[trigger] bytes[i];
        crate::model::package_alphanumeric(b) || b'A' <= b <= b'Z'
            || (i > 0 && (b == b'-' || b == b'_' || b == b'+'))
    }
}

fn valid_keyword(bytes: &[u8]) -> (ok: bool)
    ensures ok == keyword(bytes@),
{
    if bytes.is_empty() || bytes.len() > 20 || matches!(bytes[0], b'-' | b'_' | b'+') {
        return false;
    }
    bytes.iter().all(|b: &u8| -> (valid: bool)
        ensures valid == (crate::model::package_alphanumeric(*b) || b'A' <= *b <= b'Z'
            || *b == b'-' || *b == b'_' || *b == b'+'),
    {
        matches!(*b, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'+')
    })
}

fn valid_keywords(words: &[String]) -> (ok: bool)
    ensures ok == (words.len() <= 5 && forall|i: int| 0 <= i < words.len() ==>
        keyword(vstd::utf8::encode_utf8(#[trigger] words@[i]@))),
{
    words.len() <= 5 && words.iter().all(|word: &String| -> (valid: bool)
        ensures valid == keyword(vstd::utf8::encode_utf8(word@)),
    {
        valid_keyword(word.as_str().as_bytes())
    })
}

impl PackageDisplay {
    /// Apply a total path predicate to the declared file references only.
    /// For archive checks the caller must test exact, case-sensitive file names.
    ///
    /// # Errors
    /// Returns the failing field and its declared path.
    #[allow(clippy::collapsible_if, reason = "Verus does not support let chains")]
    pub fn check_files<F: Fn(&String) -> bool>(&self, check: F) -> (result: Result<(), (&'static str, &String)>)
        requires forall|path: &String| #[trigger] check.requires((path,)),
        ensures
            match result {
                Ok(()) => {
                    &&& self.readme matches Some(path) ==> check.ensures((&path,), true)
                    &&& self.license_file matches Some(path) ==> check.ensures((&path,), true)
                },
                Err((field, path)) => {
                    &&& check.ensures((path,), false)
                    &&& (field@ == "readme"@ && self.readme == Some(*path))
                        || (field@ == "license-file"@ && self.license_file == Some(*path))
                },
            },
    {
        if let Some(path) = &self.readme {
            if !check(path) {
                return Err(("readme", path));
            }
        }
        if let Some(path) = &self.license_file {
            if !check(path) {
                return Err(("license-file", path));
            }
        }
        Ok(())
    }
}

} // verus!
