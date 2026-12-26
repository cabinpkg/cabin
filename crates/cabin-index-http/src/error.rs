use cabin_core::escape_control_chars;
use thiserror::Error;
use vstd::prelude::*;

/// Append the registry's `Retry-After` seconds to the over-budget
/// message when the response carried a usable value, mirroring the
/// publish-side rendering in `cabin-registry-api`.
fn with_retry(base: &str, retry_after_secs: Option<u64>) -> String {
    match retry_after_secs {
        Some(1) => format!("{base}; try again in 1 second"),
        Some(secs) => format!("{base}; try again in {secs} seconds"),
        None => format!("{base}; try again later"),
    }
}

/// The advice to log in to the registry at `index_url`, continued by
/// `rest`, or that this is not possible.
fn login_advice(index_url: &str, rest: &str) -> String {
    cabin_credentials::login_command(index_url).map_or_else(
        || "; `cabin login` does not serve this registry".to_owned(),
        |command| format!("; run `{command}`{rest}"),
    )
}

/// Errors produced by the sparse HTTP index client.
#[derive(Debug, Error)]
pub enum IndexHttpError {
    #[error("invalid index URL `{url}`: {message}")]
    InvalidUrl { url: String, message: String },

    #[error("`{name}` was not found in the HTTP index")]
    PackageNotFound { name: String },

    #[error("HTTP request failed for `{name}`: server returned {status}")]
    ServerError { name: String, status: u16 },

    #[error(
        "authentication required by registry `{origin}`{}",
        login_advice(
            origin,
            " to store a token, or unlock the system keychain if it holds one"
        )
    )]
    AuthRequired { origin: String },

    #[error(
        "registry `{origin}` rejected the token (revoked or expired){}",
        login_advice(origin, ", or replace `CABIN_REGISTRY_TOKEN` if it is set")
    )]
    TokenRejected { origin: String },

    #[error(
        "registry `{origin}` refused access: the hosted Cabin registry is in private alpha and is \
         currently restricted to its maintainer, so foundation ports are not available to the \
         public through it yet; local builds and local file registries (`--index-path`) keep \
         working"
    )]
    PrivateAlpha { origin: String },

    #[error("registry `{origin}` refused the request (403). The token may lack the required scope")]
    MissingScope { origin: String },

    #[error("{}", with_retry(
        "the registry temporarily refuses requests like this one to stay within its \
         infrastructure budget",
        *.retry_after_secs,
    ))]
    RegistryOverBudget { retry_after_secs: Option<u64> },

    #[error("{}", with_retry(
        "the registry rate limited this request; the daily per-caller read allowance resets",
        *.retry_after_secs,
    ))]
    ReadRateLimited { retry_after_secs: Option<u64> },

    #[error(
        "registry `{origin}` names the API `{api}`, but the stored session was made for \
         `{}`, so its token was not sent there{}",
        escape_control_chars(minted_for),
        login_advice(origin, " for a new session if the registry has moved")
    )]
    ApiChanged {
        origin: String,
        api: String,
        minted_for: String,
    },

    #[error("the registry `{origin}` cannot search its packages right now; try again later")]
    SearchUnavailable { origin: String },

    #[error(
        "the registry `{origin}` answered the search with a reply Cabin cannot read: {}",
        escape_control_chars(message)
    )]
    InvalidSearchReply { origin: String, message: String },

    // The `message` of the three variants below can quote bytes the
    // queried registry chose, so each escapes it - see
    // [`escape_control_chars`].  `Transport` usually carries a local
    // failure instead; escaping it costs nothing either way.
    #[error("HTTP transport error fetching `{name}`: {detail}", detail = escape_control_chars(message))]
    Transport { name: String, message: String },

    #[error(
        "invalid package metadata from HTTP index for `{name}`: {detail}",
        detail = escape_control_chars(message),
    )]
    InvalidMetadata { name: String, message: String },

    #[error("invalid file registry at `{base_url}`: {detail}", detail = escape_control_chars(message))]
    InvalidConfig { base_url: String, message: String },

    #[error(
        "loopback registry `{index}` declares the non-loopback API origin `{api}`, which must not \
         receive a credential - a loopback index (which project config or `[source-replacement]` \
         can select) may only name a loopback API",
        api = escape_control_chars(api),
    )]
    LoopbackIndexRemoteApi { index: String, api: String },

    #[error(
        "this run may not use the network, and `{document}` of the index `{url}` was not saved; \
         run this command once with the network, or use a local index (e.g. a `cabin vendor` \
         output)"
    )]
    NotSaved { url: String, document: String },

    #[error(
        "this run may not use the network, and the saved index document {} cannot be used \
         ({detail}); run this command once with the network to save it again",
        path.display(),
        detail = escape_control_chars(message),
    )]
    UnusableSave {
        path: std::path::PathBuf,
        message: String,
    },

    #[error(transparent)]
    Index(#[from] cabin_index::IndexError),

    #[error(
        "package name `{name}` cannot be fetched from a remote registry; a name is either bare or `<scope>/<name>` (exactly one `/`), and each part must consist only of ASCII letters, ASCII digits, `_`, `-`, and `.`, must be non-empty, must not start with `.` or `-`, and must not be `.` or `..`"
    )]
    UnsafePackageName { name: String },
}

impl IndexHttpError {
    /// Extra guidance for errors from [`crate::HttpClient::download_stream`].
    /// A block can precede authentication. A credentialed 403 without an
    /// admission code maps to `MissingScope` even when a block caused it.
    /// Verus cannot inspect this enum's unrelated `PathBuf` and `IndexError`
    /// payloads. The CLI exercises plain and coded refusals on the wire.
    #[must_use]
    pub fn archive_advice(&self) -> Option<&'static str> {
        let status = match self {
            Self::ServerError { status, .. } => Some(*status),
            _ => None,
        };
        archive_advice(status, matches!(self, Self::MissingScope { .. }))
    }
}

verus! {

const CHECK_REVISION: &str = "check whether this archive revision is blocked. Keep any pinned checksum until you verify a replacement";

fn archive_advice(status: Option<u16>, missing_scope: bool) -> (advice: Option<&'static str>)
    ensures
        advice == if missing_scope || status == Some(403) { Some(CHECK_REVISION) } else { None },
{
    if missing_scope || matches!(status, Some(403)) {
        Some(CHECK_REVISION)
    } else {
        None
    }
}

} // verus!
