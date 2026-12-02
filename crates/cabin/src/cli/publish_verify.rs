//! Publish verification: before `cabin publish` writes or uploads
//! anything, each package of the batch is built from the archive that
//! would be published.
//!
//! The archive is extracted into a temporary directory and built there
//! as `cabin build` builds a package, so a file the archive lacks
//! fails the build however complete the checkout is.  Registry
//! dependencies resolve through the usual pipeline against the
//! registry the publish targets, with one substitution
//! ([`Candidates`]): the names of the batch's own packages are read
//! from a scratch file registry that holds exactly the staged
//! candidates.  No `[patch]` or `[source-replacement]` applies, so
//! nothing local stands in for what the registry serves.  No test
//! target is built or run.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result};
use cabin_package::StagedPackage;
use camino::Utf8Path;

use super::build_prep::{
    DevActivation, WorkspacePipelineArgs, build_prepared, prepare_workspace_with,
};
use super::config::{IndexSourceKind, ResolvedIndexSource};
use super::resolve::Candidates;
use super::{Reporter, ToolchainSelectionArgs, WorkspaceSelectionArgs};

/// The file registry at `dir` as the source of a build's registry
/// dependencies.
pub(super) fn file_registry(dir: &Path) -> Result<ResolvedIndexSource> {
    let dir = Utf8Path::from_path(dir)
        .with_context(|| format!("registry path {} is not valid UTF-8", dir.display()))?;
    Ok(ResolvedIndexSource {
        kind: IndexSourceKind::Path(dir.to_path_buf()),
        user_chosen: true,
        from_project: false,
    })
}

/// Build every package of `batch` from its staged archive.  Each
/// comes with the registry its dependencies are read from, `None`
/// when there is none to read and the batch is its own only source.
/// `token` is the credential for those registries when it is not a
/// stored one.
pub(super) fn verify(
    batch: &[(&StagedPackage, Option<ResolvedIndexSource>)],
    token: Option<&cabin_credentials::Token>,
    reporter: Reporter,
    color: cabin_core::ColorChoice,
) -> Result<()> {
    // Dropped, and so deleted, after everything that holds a file in it.
    let scratch = tempfile::Builder::new()
        .prefix("cabin-publish-")
        .tempdir()
        .context("failed to create a temporary build directory")?;
    let registry = scratch.path().join("registry");
    let mut names = BTreeSet::new();
    for (staged, _) in batch {
        cabin_publish::write_candidate(staged, &registry)?;
        names.insert(staged.name.clone());
    }
    let candidates_alone = file_registry(&registry)?;
    for (number, (staged, target)) in batch.iter().enumerate() {
        // A recipe is not a source tree: there is nothing to build.
        if staged.metadata.upstream.is_some() {
            continue;
        }
        let target = target.as_ref().unwrap_or(&candidates_alone);
        reporter.status(
            "Verifying",
            format_args!("{} {}", staged.name.as_str(), staged.version),
        );
        let archive = scratch.path().join(format!("{number}.zip"));
        let package = scratch.path().join(format!("{number}"));
        build(
            staged,
            &archive,
            &package,
            &scratch.path().join(format!("{number}-build")),
            &Candidates {
                registry: &registry,
                names: &names,
                target,
                token,
            },
            reporter,
            color,
        )
        .with_context(|| {
            format!(
                "failed to verify `{} {}` by building its packaged archive",
                staged.name.as_str(),
                staged.version
            )
        })?;
    }
    Ok(())
}

fn build(
    staged: &StagedPackage,
    archive: &Path,
    package: &Path,
    build_dir: &Path,
    candidates: &Candidates<'_>,
    reporter: Reporter,
    color: cabin_core::ColorChoice,
) -> Result<()> {
    std::fs::write(archive, &staged.archive_bytes)
        .with_context(|| format!("failed to write {}", archive.display()))?;
    cabin_artifact::safe_extract_zip(
        archive,
        package,
        cabin_artifact::SafeExtractOptions::default(),
    )?;
    // `no_patches`: the registry is read as it is.
    let prepared = prepare_workspace_with(
        &WorkspacePipelineArgs {
            manifest_path: Some(&package.join("cabin.toml")),
            offline: false,
            cache_dir: None,
            build_dir: Some(build_dir),
            locked: false,
            frozen: false,
            no_patches: true,
            features: &[],
            all_features: false,
            no_default_features: false,
            index_path: None,
            index_url: None,
            profile: None,
            release: false,
            // The archive of a workspace's root package is a workspace
            // with a default selection of its own.
            workspace_selection: &WorkspaceSelectionArgs {
                package: vec![staged.name.as_str().to_owned()],
                ..WorkspaceSelectionArgs::default()
            },
            toolchain: &ToolchainSelectionArgs::default(),
            dev: DevActivation::Disabled,
            build_context: true,
            install: false,
        },
        Some(candidates),
        reporter,
    )?;
    let jobs = super::config::resolve_build_jobs(None, &prepared.effective_config)?;
    build_prepared(&prepared, None, false, color, jobs, reporter)?;
    Ok(())
}
