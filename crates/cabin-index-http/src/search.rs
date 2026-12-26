//! Package search: `GET <api>/api/v1/packages`
//! (`docs/remote-registry.md`, "Search").  A result is for a person to
//! read: nothing here selects a version or a download.
//!
//! Outside Verus: what is decided here rests on the reply's HTTP status
//! (`ureq`) and on serde's reading of its body, and Verus has no model of
//! either.  `crates/cabin/tests/cli/search.rs` covers the outcomes, and a
//! unit test in `source.rs` the unusable `api`, which takes an `https`
//! index.

use cabin_core::PackageName;
use serde::Deserialize;

use crate::client::HttpClient;
use crate::error::IndexHttpError;
use crate::source::{HttpIndex, parse_base_url};

/// The most characters a registry takes as the text to search for.
pub const MAX_QUERY_CHARS: usize = 64;

/// The most results one request may ask for.
pub const MAX_RESULTS: u32 = 100;

#[derive(Debug, Deserialize)]
pub struct SearchResults {
    schema: u32,
    /// How many packages match, whatever the limit.
    pub total: u64,
    pub packages: Vec<SearchHit>,
}

#[derive(Debug, Deserialize)]
pub struct SearchHit {
    pub name: PackageName,
    pub version: semver::Version,
    /// The registry's text: escape it for display.
    pub description: Option<String>,
}

impl HttpIndex {
    /// The registry's packages that match `query`, best match first, or
    /// `None` when it has no search: no `api` origin, or a 404 there.
    ///
    /// `client` carries this index's credential, if there is one: the
    /// API asks for it even where the index does not, and
    /// [`HttpIndex::open`] keeps it only for an index that does.
    ///
    /// # Errors
    /// The errors of [`HttpIndex::api`] and
    /// [`crate::HttpClient::get_bytes`],
    /// [`IndexHttpError::InvalidConfig`] for an `api` over plain `http`
    /// beyond loopback, [`IndexHttpError::ApiChanged`] for one the
    /// credential was not minted for, [`IndexHttpError::SearchUnavailable`] for a 503
    /// without a code, and [`IndexHttpError::InvalidSearchReply`] for a
    /// reply that is not the documented one.
    pub fn search(
        &self,
        client: &HttpClient,
        query: &str,
        limit: u32,
    ) -> Result<Option<SearchResults>, IndexHttpError> {
        let Some(api) = self.api()? else {
            return Ok(None);
        };
        // The registry's setting, not the user's: name it, and leave its
        // text out.
        let unusable = |message: String| IndexHttpError::InvalidConfig {
            base_url: self.base_url().to_owned(),
            message: format!("`api` is not a usable URL: {message}"),
        };
        let base = parse_base_url(api).map_err(|err| match err {
            IndexHttpError::InvalidUrl { message, .. } => unusable(message),
            other => other,
        })?;
        // Joined below the base, which may have a path of its own.
        let mut url = base
            .join("api/v1/packages")
            .map_err(|err| unusable(err.to_string()))?;
        url.query_pairs_mut()
            .append_pair("q", query)
            .append_pair("limit", &limit.to_string());
        // `cabin login`, which two of these advise, takes the index's
        // whole URL: its origin alone may have another `config.json`.
        let origin = || self.base_url().to_owned();
        let body = match client
            .for_api(self.base_url(), api)?
            .get_bytes(url.as_str(), "search")
        {
            Ok(body) => body,
            Err(IndexHttpError::PackageNotFound { .. }) => return Ok(None),
            Err(err) => {
                return Err(match err {
                    IndexHttpError::AuthRequired { .. } => {
                        IndexHttpError::AuthRequired { origin: origin() }
                    }
                    IndexHttpError::TokenRejected { .. } => {
                        IndexHttpError::TokenRejected { origin: origin() }
                    }
                    IndexHttpError::ServerError { status: 503, .. } => {
                        IndexHttpError::SearchUnavailable { origin: origin() }
                    }
                    other => other,
                });
            }
        };
        let invalid = |message: String| IndexHttpError::InvalidSearchReply {
            origin: origin(),
            message,
        };
        let results: SearchResults =
            serde_json::from_slice(&body).map_err(|err| invalid(err.to_string()))?;
        if results.schema != 1 {
            return Err(invalid(format!("unsupported schema {}", results.schema)));
        }
        Ok(Some(results))
    }
}
