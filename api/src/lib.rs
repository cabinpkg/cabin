//! Cabin's hosted registry service: the server side of the sparse HTTP file
//! registry contract in `docs/remote-registry.md` at the repository root.
//!
//! Domain logic (token hashing, route validation, document composition, the
//! error envelope, cookie signing, session-API JSON shapes) lives in modules
//! that compile and unit-test on the host target; the Cloudflare-specific
//! glue in [`glue`] and [`web_glue`] only compiles for wasm32.

pub mod alerts;
pub mod allowlist;
pub mod analytics;
pub mod auth;
pub mod breaker;
pub mod catalog_refresh;
pub mod checksum;
pub mod claim;
pub mod documents;
pub mod download_log;
pub mod error;
pub mod governor;
pub mod names;
pub mod notification_email;
pub mod notifications;
pub mod publication;
pub mod publish;
pub mod quota;
pub mod routes;
pub mod search;
pub mod session;
pub mod session_tokens;
pub mod signup;
pub mod source;
pub mod sql;
pub mod stats;
pub mod telemetry;
pub mod trustpub;
pub mod upload;
pub mod user_api;
pub mod verifier_dispatch;
pub mod verify;

#[cfg(test)]
mod test_db;
#[cfg(test)]
mod test_executor;

#[cfg(target_arch = "wasm32")]
mod glue;
#[cfg(target_arch = "wasm32")]
mod governor_client;
#[cfg(target_arch = "wasm32")]
mod governor_do;
#[cfg(target_arch = "wasm32")]
mod web_glue;
