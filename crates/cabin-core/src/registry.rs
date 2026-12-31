//! Registry contract constants and predicates shared by Cabin's
//! registry clients and writers.
//!
//! The schema version, the `kind` discriminant, and the
//! relative-subdirectory safety rule for a file registry's
//! `config.json` live here so the readers (`cabin-index`,
//! `cabin-index-http`) and the writer (`cabin-registry-file`)
//! validate one contract, and so does what the clients read of a
//! refusal.
//! `cabin-core` carries no I/O - each crate keeps its own error type
//! and maps the shared predicates and message helpers into its own
//! diagnostic.

use std::path::Path;
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::string::StringSliceAdditionalSpecFns;

/// Supported `config.json` `schema` version.
pub const REGISTRY_CONFIG_SCHEMA: u32 = 2;

/// Length, in lowercase hex characters, of a packaging-revision
/// identifier: the leading prefix of the canonical archive's SHA-256.
/// Deriving the id from the archive bytes maps a byte-identical
/// republication onto the existing revision.  16 hex chars (64 bits)
/// keep filenames and display short; a same-version collision of
/// *different* archives is negligible, and writers reject it because
/// the full checksum stored next to the id disagrees.
#[verus_verify]
pub const PACKAGING_REVISION_HEX_LEN: usize = 16;

/// Whether `value` is a well-formed packaging-revision identifier
/// (exactly [`PACKAGING_REVISION_HEX_LEN`] lowercase hex characters).
#[must_use]
#[verus_spec(ok =>
    ensures ok == (value.spec_bytes().len() == 16 && crate::checksum::lower_hex(value.spec_bytes())),
)]
pub fn is_valid_packaging_revision(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == PACKAGING_REVISION_HEX_LEN && crate::checksum::is_lower_hex(bytes)
}

/// Required `config.json` `kind` discriminant for a file registry.
pub const REGISTRY_KIND: &str = "file-registry";

/// `User-Agent` of every HTTP request Cabin sends.  It labels traffic
/// for a registry's statistics and is not a credential.
pub const USER_AGENT: &str = concat!("cabin/", env!("CARGO_PKG_VERSION"));

/// Cap on how much of a response body the registry clients read while
/// looking for the error envelope (`docs/remote-registry.md`, "Error
/// envelope") or for a small success document.  Both are tiny; a longer
/// error body is a proxy's error page.
pub const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

/// The envelope `code` the registry's budget breaker sets.  It is what
/// separates a breaker refusal from every other `503` on the wire:
/// Cloudflare's edge and the Workers runtime emit bare `503`s of their
/// own.
pub const OVER_BUDGET_CODE: &str = "registry_over_budget";

/// The hosted registry's private-alpha refusal: its service status, not a
/// credential problem the user could fix by signing in.
pub const PRIVATE_ALPHA_CODE: &str = "registry_private_alpha";

/// Append the retry hint to a refusal: the server's `Retry-After` seconds
/// when the response carried a usable one, a plain "try again later"
/// otherwise.
pub fn with_retry(base: &str, retry_after_secs: Option<u64>) -> String {
    match retry_after_secs {
        Some(1) => format!("{base}; try again in 1 second"),
        Some(secs) => format!("{base}; try again in {secs} seconds"),
        None => format!("{base}; try again later"),
    }
}

/// Cabin's default hosted-registry index origin: the sparse HTTP
/// index a command falls back to when it needs an index and neither
/// the CLI (`--index-path` / `--index-url`) nor the config
/// (`[registry]`) names one.
#[verus_verify]
pub const DEFAULT_INDEX_URL: &str = "https://registry.cabinpkg.com";

/// Whether `cabin login` serves the registry at the normalized `origin`,
/// `None` for a URL that has none: only the hosted one, or one whose host
/// is `loopback`, since the login's GitHub grant goes to no other.
#[must_use]
#[verus_spec(serves =>
    ensures serves == (origin matches Some(origin)
        && (origin@ == DEFAULT_INDEX_URL@ || loopback)),
)]
pub fn login_serves(origin: Option<&str>, loopback: bool) -> bool {
    match origin {
        Some(origin) => loopback || origin == DEFAULT_INDEX_URL,
        None => false,
    }
}

/// Error message for a registry *mutation* surface (`cabin publish
/// --index-url` / `cabin yank`) used while the experimental
/// remote-registry client is disabled.  Shared so every gated
/// command rejects with identical wording.
#[must_use]
pub fn remote_registry_command_error(command: &str) -> String {
    format!(
        "`{command}` requires the experimental remote-registry client; run with `-Z remote-registry` \
         to enable it"
    )
}

/// Validate a registry config `api` value: the absolute `http(s)`
/// base URL of the registry's web/API origin.  Returns `None` when
/// valid and `Some(message)` naming what is wrong.  Applies the same
/// `url` parser as the sparse HTTP client's index-URL check
/// (`cabin-index-http`'s `parse_base_url`): `http` / `https` schemes
/// only, a well-formed host, and no `userinfo` credentials.  Plain
/// `http` beyond loopback is refused later, where a request would be
/// sent (`cabin-registry-api`'s `RegistryApi::new` and
/// `cabin-index-http`'s `HttpIndex::search`).  The message
/// never echoes the raw value (`url::ParseError` renders a static
/// description), so a credential-bearing URL cannot leak into logs.
#[must_use]
pub fn api_url_error(value: &str) -> Option<String> {
    let parsed = match url::Url::parse(value) {
        Ok(parsed) => parsed,
        Err(err) => return Some(format!("`api` is not a valid absolute URL: {err}")),
    };
    match parsed.scheme() {
        "http" | "https" => {}
        other => return Some(format!("`api` uses unsupported URL scheme {other:?}")),
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Some("`api` must not contain credentials (userinfo)".to_owned());
    }
    None
}

/// Deserialize a *present* optional `config.json` field as a required
/// `T`, so for a `T` that takes no `null` an explicit one is a type
/// error instead of silently reading as absent.  Combined with
/// `#[serde(default)]`, an omitted field still parses as `None`.
///
/// # Errors
/// Returns the deserializer's error when the value is not a `T`.
pub fn present_field<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// Whether `value` is a safe relative subdirectory for a registry
/// config field (`packages` / `archives`): non-empty, not absolute,
/// and composed only of normal path components (a leading / interior
/// `.` is tolerated).  Rejects `..`, absolute paths, and OS root /
/// prefix components so the value, joined onto the registry root,
/// stays lexically inside it.  This is a filesystem rule only:
/// `cabin-index-http` adds URL checks before joining it onto a URL.
pub fn relative_subdir_is_safe(value: &str) -> bool {
    !value.is_empty() && cabin_fs::path::is_safe_relative_path(Path::new(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The retry hint degrades to "later" without a usable
    /// `Retry-After` and pluralizes correctly ("in 1 second", not
    /// "1 seconds" - live-verified wording).
    #[test]
    fn retry_hints_degrade_and_pluralize() {
        assert_eq!(with_retry("x", None), "x; try again later");
        assert_eq!(with_retry("x", Some(1)), "x; try again in 1 second");
        assert_eq!(with_retry("x", Some(2)), "x; try again in 2 seconds");
    }

    #[test]
    fn packaging_revision_is_exactly_sixteen_lowercase_hex() {
        assert!(is_valid_packaging_revision("9a93b2b7dfdac77c"));
        assert!(!is_valid_packaging_revision("9a93b2b7dfdac77")); // 15 chars
        assert!(!is_valid_packaging_revision("9a93b2b7dfdac77cf")); // 17 chars
        assert!(!is_valid_packaging_revision("9A93B2B7DFDAC77C")); // uppercase
    }

    #[test]
    fn accepts_simple_relative_subdirs() {
        assert!(relative_subdir_is_safe("packages"));
        assert!(relative_subdir_is_safe("archives"));
        assert!(relative_subdir_is_safe("a/b"));
    }

    #[test]
    fn rejects_empty_absolute_and_traversal() {
        assert!(!relative_subdir_is_safe(""));
        assert!(!relative_subdir_is_safe("/abs"));
        assert!(!relative_subdir_is_safe("../escape"));
        assert!(!relative_subdir_is_safe("a/../b"));
    }

    #[test]
    fn gated_command_error_names_command_and_flag() {
        let message = remote_registry_command_error("cabin yank");
        assert!(message.contains("`cabin yank`"), "{message}");
        assert!(message.contains("-Z remote-registry"), "{message}");
    }

    #[test]
    fn api_url_accepts_http_and_https_origins() {
        for value in [
            "https://registry.cabinpkg.com",
            "http://localhost:8080",
            "HTTPS://example.com/base/",
        ] {
            assert_eq!(api_url_error(value), None, "{value}");
        }
    }

    #[test]
    fn api_url_rejects_relative_and_non_http_schemes() {
        let relative = api_url_error("registry.example.com").unwrap();
        assert!(relative.contains("absolute"), "{relative}");
        let scheme = api_url_error("file:///tmp/registry").unwrap();
        assert!(scheme.contains("\"file\""), "{scheme}");
        let hostless = api_url_error("https://:443").unwrap();
        assert!(hostless.contains("host"), "{hostless}");
    }

    /// A syntactically broken authority is rejected at load time
    /// instead of failing later when API routes are built: an empty
    /// host with a bare port, whitespace inside the host, and an
    /// unparsable port are all parse errors.
    #[test]
    fn api_url_rejects_malformed_hosts_and_ports() {
        for value in [
            "https://:443",
            "https://exa mple.com",
            "https://example.com:port",
        ] {
            assert!(api_url_error(value).is_some(), "{value} must be rejected");
        }
    }

    #[test]
    fn api_url_rejects_userinfo_without_echoing_it() {
        let message = api_url_error("https://user:pw@example.com").unwrap();
        assert!(message.contains("userinfo"), "{message}");
        assert!(
            !message.contains("user:pw"),
            "credentials must not leak into the message: {message}"
        );
    }

    /// Parse failures also never echo the raw value, so credentials
    /// in an unparsable URL cannot leak into the message either.
    #[test]
    fn api_url_parse_error_does_not_echo_the_value() {
        let message = api_url_error("https://user:pw@exa mple.com").unwrap();
        assert!(
            !message.contains("user:pw"),
            "credentials must not leak into the message: {message}"
        );
    }
}
