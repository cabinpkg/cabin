use std::path::{Path, PathBuf};

use cabin_core::PackageName;
use cabin_package::write_staged;

use crate::error::PublishError;

/// Inputs to [`dry_run`].
#[derive(Debug, Clone)]
pub struct DryRunRequest<'a> {
    pub manifest_path: &'a Path,
    pub output_dir: &'a Path,
    /// Pre-resolved `Package` from the workspace
    /// loader.  See the corresponding field on
    /// `RegistryPublishWorkflow`.  Standalone callers leave it
    /// `None`.
    pub resolved_project: Option<cabin_core::Package>,
    /// Raw `[workspace.<kind>-dependencies]` strings for archive
    /// normalization.  Standalone callers pass the empty default.
    pub workspace_dep_requirements: cabin_core::WorkspaceDepRequirements,
}

/// Result of a publish dry run.
///
/// `registry_modified` is always `false`; it exists so the JSON report
/// carries the same `registry_modified` key as the file-registry
/// publish report.
#[derive(Debug, Clone)]
pub struct DryRunReport {
    pub name: PackageName,
    pub version: semver::Version,
    pub archive_path: PathBuf,
    pub metadata_path: PathBuf,
    pub checksum: cabin_core::Checksum,
    pub registry_modified: bool,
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

/// Run the publish dry-run pipeline: validate the package,
/// build a deterministic source archive, generate canonical
/// per-version metadata, write both into the output directory, and
/// return a [`DryRunReport`].
///
/// PL1/PL2 run here too (they need only the resolved manifest); a PL1
/// error rejects the dry-run before any staging output is written.
/// PL3 is registry-backed, so a staging-only dry-run has no baseline
/// to compare against and skips it, flagging the skip in the report.
///
/// # Errors
/// Returns [`PublishError::BarePackageName`] or
/// [`PublishError::InvalidDependencyName`] for an unscoped package
/// name or registry dependency key,
/// [`PublishError::MissingLicense`] when the manifest declares no
/// license, [`PublishError::PortWithoutUpstream`] or
/// [`PublishError::UpstreamOutsidePorts`] when the scope and
/// `[package.upstream]` disagree,
/// [`PublishError::StandardCompatibility`] when a PL1 lint
/// rejects the package, and [`PublishError::Package`] when staging,
/// archiving, or writing the artifacts fails - it propagates every
/// `cabin_package::PackageError` raised by `stage_with_project` /
/// `write_staged` (manifest validation, unresolved workspace
/// dependencies, I/O, or a conflicting non-identical file already
/// present in `output_dir`).
pub fn dry_run(request: DryRunRequest<'_>) -> Result<DryRunReport, PublishError> {
    // A dry-run rehearses a publish, so the publish gates fire here
    // too.
    let staged = crate::registry::stage_for_publish(
        request.manifest_path,
        request.resolved_project,
        Some(request.output_dir),
        &request.workspace_dep_requirements,
    )?;
    write_dry_run(&staged, request.output_dir)
}

/// The second half of [`dry_run`], for a package
/// [`crate::stage_for_publish`] staged with the same `output_dir`:
/// run the PL1/PL2 lints and write the archive and metadata.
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
        name: artifact.name,
        version: artifact.version,
        archive_path: artifact.archive_path,
        metadata_path: artifact.metadata_path,
        checksum: artifact.checksum,
        registry_modified: false,
        warnings,
        standards_check_skipped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use std::assert_matches;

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
        let report = dry_run(DryRunRequest {
            manifest_path: manifest.path(),
            output_dir: out.path(),
            resolved_project: None,
            workspace_dep_requirements: cabin_core::WorkspaceDepRequirements::default(),
        })
        .unwrap();
        assert_eq!(report.name.as_str(), "fmtlib/fmt");
        assert_eq!(report.version.to_string(), "10.2.1");
        assert!(report.archive_path.is_file());
        assert!(report.metadata_path.is_file());
        assert!(report.checksum.as_str().starts_with("sha256:"));
        assert!(!report.registry_modified);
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
        let first = dry_run(DryRunRequest {
            manifest_path: manifest.path(),
            output_dir: out.path(),
            resolved_project: None,
            workspace_dep_requirements: cabin_core::WorkspaceDepRequirements::default(),
        })
        .unwrap();
        let second = dry_run(DryRunRequest {
            manifest_path: manifest.path(),
            output_dir: out.path(),
            resolved_project: None,
            workspace_dep_requirements: cabin_core::WorkspaceDepRequirements::default(),
        })
        .unwrap();
        assert_eq!(first.checksum, second.checksum);
    }

    /// The staging dry-run rehearses a publish, so a bare name fails
    /// with the actionable rename diagnostic before anything is
    /// written.
    #[test]
    fn dry_run_rejects_bare_names_before_writing() {
        let dir = TempDir::new().unwrap();
        let manifest = dir.child("cabin.toml");
        manifest
            .write_str(
                r#"[package]
name = "fmt"
version = "10.2.1"
"#,
            )
            .unwrap();
        let out = dir.child("dist");
        let err = dry_run(DryRunRequest {
            manifest_path: manifest.path(),
            output_dir: out.path(),
            resolved_project: None,
            workspace_dep_requirements: cabin_core::WorkspaceDepRequirements::default(),
        })
        .unwrap_err();
        match &err {
            PublishError::BarePackageName { name, .. } => assert_eq!(name, "fmt"),
            other => panic!("expected BarePackageName, got {other:?}"),
        }
        let message = err.to_string();
        assert!(
            message.contains("name = \"fmt\"") && message.contains("name = \"<scope>/fmt\""),
            "diagnostic must show the exact manifest line to change, got: {message}"
        );
        out.assert(predicates::path::missing());
    }

    /// The staging dry-run rehearses a publish, so it refuses a
    /// package without a license as a publish would.
    #[test]
    fn dry_run_rejects_a_package_without_a_license() {
        let dir = TempDir::new().unwrap();
        dir.child("LICENSE").write_str("Custom terms").unwrap();
        let manifest = dir.child("cabin.toml");
        manifest
            .write_str(
                r#"[package]
name = "fmtlib/fmt"
version = "10.2.1"
license-file = "LICENSE"
"#,
            )
            .unwrap();
        let out = dir.child("dist");
        let err = dry_run(DryRunRequest {
            manifest_path: manifest.path(),
            output_dir: out.path(),
            resolved_project: None,
            workspace_dep_requirements: cabin_core::WorkspaceDepRequirements::default(),
        })
        .unwrap_err();
        assert_matches!(
            err,
            PublishError::MissingLicense { .. },
            "expected MissingLicense, got {err:?}"
        );
        out.assert(predicates::path::missing());
    }

    /// A foundation port is a `cabin-ports` package that declares
    /// upstream: either without the other is refused, and the scope is
    /// matched whole.
    #[test]
    fn dry_run_holds_upstream_to_the_ports_scope() {
        let upstream = r#"
[package.upstream]
url = "https://upstream.invalid/lib-1.0.tar.gz"
checksum = "sha256:9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23"
format = "tar.gz"
"#;
        let run = |name: &str, upstream: &str| {
            let dir = TempDir::new().unwrap();
            let manifest = dir.child("cabin.toml");
            manifest
                .write_str(&format!(
                    r#"[package]
name = "{name}"
version = "1.0.0"
license = "MIT"
{upstream}"#
                ))
                .unwrap();
            dry_run(DryRunRequest {
                manifest_path: manifest.path(),
                output_dir: dir.child("dist").path(),
                resolved_project: None,
                workspace_dep_requirements: cabin_core::WorkspaceDepRequirements::default(),
            })
            .map(|report| report.name.as_str().to_owned())
        };
        assert_eq!(run("cabin-ports/lib", upstream).unwrap(), "cabin-ports/lib");
        assert_eq!(run("fmtlib/lib", "").unwrap(), "fmtlib/lib");
        let err = run("cabin-ports/lib", "").unwrap_err();
        assert_matches!(
            &err,
            PublishError::PortWithoutUpstream { name, .. } if name == "cabin-ports/lib"
        );
        for name in ["fmtlib/lib", "cabin-ports-extra/lib"] {
            let err = run(name, upstream).unwrap_err();
            assert_matches!(
                &err,
                PublishError::UpstreamOutsidePorts { name: refused, .. } if refused == name
            );
        }
    }

    /// The dependency-key gate fires in the staging dry-run too, for
    /// the same reason as the bare-name gate above.
    #[test]
    fn dry_run_rejects_non_canonical_dependency_names_before_writing() {
        let dir = TempDir::new().unwrap();
        let manifest = dir.child("cabin.toml");
        manifest
            .write_str(
                r#"[package]
name = "fmtlib/fmt"
version = "10.2.1"
license = "MIT"
[dependencies]
zlib = "^1.3"
"#,
            )
            .unwrap();
        let out = dir.child("dist");
        let err = dry_run(DryRunRequest {
            manifest_path: manifest.path(),
            output_dir: out.path(),
            resolved_project: None,
            workspace_dep_requirements: cabin_core::WorkspaceDepRequirements::default(),
        })
        .unwrap_err();
        match &err {
            PublishError::InvalidDependencyName { table, name, .. } => {
                assert_eq!(*table, "dependencies");
                assert_eq!(name, "zlib");
            }
            other => panic!("expected InvalidDependencyName, got {other:?}"),
        }
        out.assert(predicates::path::missing());
    }
}
