//! Publish-workflow orchestration for Cabin.
//!
//! Two paths share a single staging step:
//!
//! - [`dry_run()`] / [`DryRunRequest`] stage the package and write
//!   the archive + canonical metadata to an output directory
//!   without touching any registry.
//! - [`publish_to_file_registry`] /
//!   [`dry_run_against_file_registry`] call into
//!   `cabin-registry-file` to mutate (or validate without
//!   mutating) a local file registry.
//!
//! [`upstream`] publishes a committed package that declares
//! `[package.upstream]` into a file registry as its recipe, beside
//! the upstream archive the recipe pins; it does not rebuild the
//! package's source tree.
//!
//! [`consumer`] plans the consumer publish verification generates to
//! test a port through, and [`record`] is what a verification leaves
//! for an upload that does not verify.
//!
//! [`order`] decides the order a `--keep-going` verification takes the
//! packages of a batch in, and which of them each one waits for.
//! [`queue`] decides which of them starts, or is skipped, next.
//!
//! Crate boundaries:
//! - this crate must not implement HTTP / sparse / OCI publish; its
//!   only network access is [`upstream`]'s pinned-archive download
//!   through `cabin-index-http`;
//! - it must not implement server-side functionality;
//! - file-registry layout, atomic-ish writes, and the lock file all
//!   live in `cabin-registry-file`;
//! - this crate is the layer where staging meets writing.  Nothing
//!   higher-level (CLI flag handling, output formatting) belongs
//!   here.

pub mod consumer;
pub mod dry_run;
pub mod error;
pub mod lints;
#[vstd::prelude::verus_verify]
pub mod order;
#[vstd::prelude::verus_verify]
pub mod queue;
pub mod record;
pub mod registry;
pub mod upstream;

pub use consumer::{GENERATED_CONSUMER, GeneratedConsumer, generated_consumer};
pub use dry_run::{DryRunReport, DryRunRequest, dry_run, write_dry_run};
pub use error::PublishError;
pub use lints::{LintFinding, LintSeverity, manifest_findings, patch_release_findings};
pub use record::{Built, CiRun, VerificationRecord, VerifiedPackage, record_key, tree_digest};
pub use registry::{
    MAX_DEPENDENCIES, MAX_METADATA_BYTES, RegistryPublishReport, RegistryPublishWorkflow,
    dry_run_against_file_registry, publish_staged_to_file_registry, publish_to_file_registry,
    require_license, require_metadata_limits, require_scoped_dependency_names, require_scoped_name,
    require_upstream_in_ports_scope, stage_for_publish, staged_lint_warnings, write_candidate,
};
