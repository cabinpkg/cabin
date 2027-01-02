use std::path::Path;

use cabin_package::{PackagedArtifact, write_staged};

use crate::error::PublishError;

/// Result of a publish dry run.
#[derive(Debug, Clone)]
pub struct DryRunReport {
    pub artifact: PackagedArtifact,
    /// Non-rejecting standard-compatibility lint messages (PL2) the
    /// CLI prints to stderr.  A staging-only dry-run runs PL1/PL2 only.
    pub warnings: Vec<String>,
    /// `true` when the patch-release requirement check (PL3) was
    /// skipped because this staging-only dry-run has no registry to
    /// compare against, and the package has a `standards` table that
    /// check would otherwise apply to.  The CLI says so in its output
    /// rather than letting a patch release look silently clean.
    pub standards_check_skipped: bool,
}

/// Run the PL1/PL2 lints on a package that [`crate::stage_for_publish`]
/// staged with the same `output_dir`, and write its archive and
/// canonical metadata there.
///
/// The lints need only the resolved manifest; a PL1 error rejects the
/// dry-run before any output is written.  PL3 is registry-backed, so a
/// staging-only dry-run has no baseline to compare against and skips it,
/// flagging the skip in the report.
///
/// # Errors
/// Returns [`PublishError::StandardCompatibility`] when a PL1 lint
/// rejects the package and [`PublishError::Package`] when writing the
/// artifacts fails.
pub fn write_dry_run(
    staged: &cabin_package::StagedPackage,
    output_dir: &Path,
) -> Result<DryRunReport, PublishError> {
    // Reject on a PL1 error before writing any staging output.
    let warnings = crate::lints::split(crate::lints::manifest_findings(&staged.package))
        .map_err(PublishError::StandardCompatibility)?;
    let standards_check_skipped = !staged.metadata.standards.is_empty();
    let artifact = write_staged(staged, output_dir)?;
    Ok(DryRunReport {
        artifact,
        warnings,
        standards_check_skipped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;

    /// Stage the package and write the result, as `cabin publish
    /// --dry-run` does.
    fn dry_run(manifest: &Path, output_dir: &Path) -> Result<DryRunReport, PublishError> {
        let workspace = cabin_core::WorkspaceDependencies::new();
        let staged = crate::stage_for_publish(manifest, None, Some(output_dir), &workspace)?;
        write_dry_run(&staged, output_dir)
    }

    #[test]
    fn dry_run_produces_archive_and_metadata() {
        let dir = TempDir::new().unwrap();
        let manifest = dir.child("cabin.toml");
        manifest
            .write_str(
                r#"[package]
name = "fmtlib/fmt"
version = "10.2.1"
license = "MIT"
"#,
            )
            .unwrap();
        let out = dir.child("dist");
        let report = dry_run(manifest.path(), out.path()).unwrap();
        let artifact = report.artifact;
        assert_eq!(artifact.name.as_str(), "fmtlib/fmt");
        assert_eq!(artifact.version.to_string(), "10.2.1");
        assert!(artifact.archive_path.is_file());
        assert!(artifact.metadata_path.is_file());
        assert!(artifact.checksum.as_str().starts_with("sha256:"));
    }

    #[test]
    fn dry_run_is_idempotent_for_same_input() {
        let dir = TempDir::new().unwrap();
        let manifest = dir.child("cabin.toml");
        manifest
            .write_str(
                r#"[package]
name = "fmtlib/fmt"
version = "10.2.1"
license = "MIT"
"#,
            )
            .unwrap();
        let out = dir.child("dist");
        let first = dry_run(manifest.path(), out.path()).unwrap();
        let second = dry_run(manifest.path(), out.path()).unwrap();
        assert_eq!(first.artifact.checksum, second.artifact.checksum);
    }
}
