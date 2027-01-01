//! The release-packaging steps of `.github/workflows/dist.yml`: the
//! packager, and the check that runs the binary in the archive it made.
//! Also the third-party notices in that archive, and the check for
//! copied code that they may have to name.
//!
//! The packager stages and archives what the run it was invoked from has
//! already built. [`build`] makes that binary as one [`build::Config`], for
//! an archive or for `cargo perf evaluate` to compare. The crate reads no
//! `GITHUB_*` context - that is `xtask-workflow-guard`'s reserved surface -
//! so every value from the run's environment arrives as an argument
//! instead, and it writes no `$GITHUB_ENV`: it prints what it made and
//! leaves the workflow to record it.

pub mod build;
pub mod check;
pub mod notices;
mod origins;
pub mod package;
