//! Local source-archive layer for Cabin.
//!
//! The artifact layer turns a resolved registry package set into
//! on-disk source trees.  The crate owns:
//!
//! - cache layout ([`cache`]),
//! - SHA-256 verification and archive extraction ([`mod@fetch`], [`extract`]),
//! - byte-exact unified-diff application for declared upstream
//!   patches ([`mod@patch`]),
//! - the one upstream-provenance materialization pipeline
//!   ([`materialize`]),
//! - rebuilding a package's source tree from its recipe ([`recipe`]).
//!
//! Crate boundaries:
//! - this crate must not run the resolver, write Ninja, or invoke
//!   compilers;
//! - it must not implement networking, publishing, or any server
//!   functionality;
//! - extraction is fail-closed: archive entries that escape the
//!   destination, declare absolute paths, contain `..` components, or
//!   use unsupported entry types are rejected.

pub mod cache;
pub mod error;
pub mod extract;
pub mod fetch;
pub mod materialize;
pub mod patch;
pub mod recipe;

pub use cache::ArtifactCache;
pub use error::ArtifactError;
pub use extract::{SafeExtractOptions, safe_extract_tar_gz, safe_extract_zip};
pub use fetch::{
    DownloadUpstream, FetchEntry, FetchOptions, FetchPlan, FetchResult, FetchSource,
    FetchedPackage, PinnedUpstream, UpstreamArchive, UpstreamFetch, UpstreamOutcome, fetch,
    fetch_upstreams,
};
pub use materialize::{MaterializeDefect, MaterializeError, PatchFetch, materialize_upstream};
pub use patch::{
    PatchError, PatchInput, apply_unified_patches, create_would_conflict, path_is_case_exact,
};
