//! Sparse HTTP index client for Cabin.
//!
//! Read-only client that consumes a static HTTP serving of the
//! file-registry layout produced by `cabin-registry-file`:
//!
//! ```text
//! <base>/
//! config.json
//! packages/<name>.json                                     (bare name)
//! packages/<scope>/<name>.json                             (scoped name)
//! archives/<name>/<name>-<version>-<revision>.zip                 (bare name)
//! archives/<scope>/<name>/<scope>-<name>-<version>-<revision>.zip (scoped name)
//! ```
//!
//! The crate is intentionally narrow:
//!
//! - it issues `GET` requests for `config.json`, `packages/<name>.json`,
//!   (when the CLI calls [`HttpClient::download_stream`]) artifact URLs, and
//!   (for [`HttpIndex::search`]) the search route of the registry's API;
//! - it downloads a `[package.upstream]` archive from the URL a
//!   manifest pins ([`upstream::fetch`]), on an agent of its own that
//!   holds no credential, retrying a failure that may pass;
//! - it never POSTs, PUTs, or otherwise mutates a remote registry;
//! - it attaches `Authorization: Bearer <token>` only when the caller
//!   supplies a credential ([`HttpClient::with_auth`]), only to the
//!   exact origin the credential is scoped to and, for a search, the
//!   `api` origin its registry declares, and never over cleartext
//!   `http` beyond loopback hosts;
//! - it never honors redirects to alternate registries;
//! - it saves the documents it reads below the cache when asked to
//!   ([`HttpIndex::open_saving`]), and reads them back only for a run
//!   without the network ([`HttpIndex::open_saved`]);
//! - it produces the same [`cabin_index::IndexEntry`] / [`cabin_index::PackageIndex`]
//!   shape as the local file index, so the resolver and lockfile
//!   layers stay HTTP-free.
//!
//! HTTP publish, server-side functionality, OCI / GHCR, package
//! upload, login, and ownership are out of scope.

pub mod client;
pub mod error;
mod saved;
pub mod search;
pub mod source;
pub mod upstream;

pub use client::{HttpClient, RegistryAuth};
pub use error::IndexHttpError;
pub use source::HttpIndex;
