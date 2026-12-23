use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use cabin_core::{DependencySource, Package};

use crate::archive::ROOT_MANIFEST_NAME;
use crate::error::PackageError;

/// Result of validating a package manifest plus its source-tree
/// metadata.  Every consumer in `cabin-package` works against this
/// shape.
#[derive(Debug, Clone)]
pub struct ValidatedPackage {
    pub package: Package,
    /// Canonical absolute path to the package's `cabin.toml`.
    pub manifest_path: PathBuf,
    /// Canonical absolute path to the directory containing
    /// `manifest_path`.  Used as the package root for archive
    /// enumeration.
    pub package_root: PathBuf,
    /// Whether the on-disk manifest carries `{ workspace = true }`
    /// markers - standard fields or dependency entries - that
    /// archive staging rewrites to resolved literals so the
    /// published manifest is self-contained.
    pub manifest_has_workspace_markers: bool,
}

/// Load a package manifest from `manifest_path` and run every
/// pre-archive validation.  The optional `project_override` lets the
/// CLI pass a `Package` whose `DependencySource::Workspace` entries
/// have already been resolved by `cabin-workspace`; standalone
/// invocations leave it `None` and trigger the workspace-dep error
/// path so a workspace-rooted dep is never silently dropped from
/// the package metadata.
///
/// The manifest must contain a `[package]` table (workspace-only
/// roots are rejected), and the package must pass
/// [`validate_publishable`].  Include directories that escape the
/// package root are refused earlier, at manifest load.
///
/// # Errors
/// Propagates every error from [`load_and_validate_with_project`],
/// which it calls with `project_override` set to `None`; notably,
/// a workspace-only root surfaces as
/// [`PackageError::WorkspaceRootHasNoProject`].
pub fn load_and_validate(manifest_path: &Path) -> Result<ValidatedPackage, PackageError> {
    load_and_validate_with_project(manifest_path, None)
}

/// Variant of [`load_and_validate`] that accepts a pre-resolved
/// `Package`.  The CLI uses it to inject a `Package` whose
/// `workspace = true` deps have been substituted by
/// `cabin-workspace::load_workspace`.  If `project_override` is
/// `Some`, the on-disk manifest is still parsed, to detect the
/// `{ workspace = true }` markers archive staging must rewrite, but
/// the override drives validation and metadata generation.
///
/// # Errors
/// Returns a [`PackageError`]: [`PackageError::Manifest`] if the
/// manifest fails to load, [`PackageError::WorkspaceRootHasNoProject`]
/// when no override is given and the manifest has no `[package]`
/// table, [`PackageError::SharedPathOutsidePackage`] for a workspace
/// root whose `[workspace.dependencies]` has a path that leads outside
/// it, [`PackageError::Io`] if canonicalizing the manifest path
/// fails, [`PackageError::ManifestNotAtRoot`] if it resolves to a
/// file not named `cabin.toml`, and
/// [`PackageError::ManifestPathHasNoParent`] if it has no parent
/// directory.  Validation additionally yields every error of
/// [`validate_publishable`].
pub fn load_and_validate_with_project(
    manifest_path: &Path,
    project_override: Option<cabin_core::Package>,
) -> Result<ValidatedPackage, PackageError> {
    let parsed =
        cabin_manifest::load_manifest(manifest_path).map_err(|source| PackageError::Manifest {
            path: manifest_path.to_path_buf(),
            source: Box::new(source),
        })?;
    // The archive of a package that is also a workspace root keeps the
    // `[workspace]` table.
    for (name, dep) in parsed.workspace.iter().flat_map(|w| &w.dependencies) {
        if let DependencySource::Path(path) = &dep.source
            && ensure_within_root(path.as_std_path()).is_err()
        {
            return Err(PackageError::SharedPathOutsidePackage {
                name: name.as_str().to_owned(),
            });
        }
    }
    let manifest_has_workspace_markers = parsed.package.as_ref().is_some_and(|p| {
        p.language.workspace_marker_field().is_some()
            || p.dependencies
                .iter()
                .any(|dep| matches!(dep.source, cabin_core::DependencySource::Workspace))
    });
    let package = match project_override {
        Some(p) => p,
        None => parsed
            .package
            .ok_or(PackageError::WorkspaceRootHasNoProject)?,
    };

    let manifest_path =
        std::fs::canonicalize(manifest_path).map_err(|source| PackageError::Io {
            path: manifest_path.to_path_buf(),
            source,
        })?;
    // The archive carries the root `cabin.toml`; metadata read from
    // any other file would describe a different package.
    if manifest_path.file_name() != Some(OsStr::new(ROOT_MANIFEST_NAME)) {
        return Err(PackageError::ManifestNotAtRoot {
            path: manifest_path,
        });
    }
    let package_root = manifest_path
        .parent()
        .ok_or_else(|| PackageError::ManifestPathHasNoParent {
            path: manifest_path.clone(),
        })?
        .to_path_buf();

    validate_publishable(&package)?;

    Ok(ValidatedPackage {
        package,
        manifest_path,
        package_root,
        manifest_has_workspace_markers,
    })
}

/// The pure publishability rules over a resolved [`Package`] - no
/// filesystem access.  [`load_and_validate_with_project`] applies
/// them before archiving, and the registry verifier
/// (`cabin-registry-verify`) applies the same rules to the manifest
/// embedded in a published archive, so the two cannot drift.
///
/// # Errors
///
/// Returns the [`PackageError`] naming the violated rule: version
/// build metadata, `[patch]` table, path / unresolved
/// workspace dependency, unresolved workspace standard marker,
/// interface-standard contradiction, or a target source path
/// escaping the package root.
pub fn validate_publishable(package: &Package) -> Result<(), PackageError> {
    // The name itself needs no re-validation: `PackageName` enforces
    // the per-component path-safe grammar at construction, and this
    // validator accepts both bare and scoped forms - the
    // bare-name-rejecting publish gate lives in `cabin-publish`, so
    // the registry verifier can keep re-running these checks on
    // already-published bare archives.

    // Registry versions are plain upstream versions: the packaging
    // axis is the revision id derived from the archive bytes, so a
    // version string carrying build metadata has no home in the
    // registry model and is refused before any bytes are staged.
    if !package.version.build.is_empty() {
        return Err(PackageError::VersionBuildMetadataNotPublishable {
            version: package.version.to_string(),
        });
    }

    // Patches are local development policy; a published `[patch]`
    // table would leak local override state into every consumer.
    if !package.patches.is_empty() {
        return Err(PackageError::PatchTableNotPublishable {
            name: package.name.as_str().to_owned(),
        });
    }

    for dep in &package.dependencies {
        match &dep.source {
            DependencySource::Path(_) => {
                return Err(PackageError::PathDependencyNotPublishable {
                    name: dep.name.as_str().to_owned(),
                });
            }
            DependencySource::Workspace => {
                return Err(PackageError::UnresolvedWorkspaceDependency {
                    name: dep.name.as_str().to_owned(),
                });
            }
            DependencySource::Version(_) => {}
        }
    }

    // A marker on the effective package means it was loaded without
    // workspace resolution (mirrors UnresolvedWorkspaceDependency).
    if let Some(field) = package.language.workspace_marker_field() {
        return Err(PackageError::UnresolvedWorkspaceStandard { field });
    }

    // Workspace loads reject interface/implementation contradictions
    // at load time, but the standalone `cabin package` / `publish`
    // path never runs that loader - repeat the check here so an
    // archive no consumer could load is never published.
    if let Some(contradiction) = cabin_core::find_interface_standard_contradictions(package)
        .into_iter()
        .next()
    {
        return Err(PackageError::from(contradiction));
    }

    for target in &package.targets {
        for source in target.declared_sources().chain(target.pch.headers()) {
            ensure_within_root(source.as_std_path()).map_err(|path| {
                PackageError::SourceEscapesPackageRoot {
                    target: target.name.as_str().to_owned(),
                    path,
                }
            })?;
        }
    }

    Ok(())
}

/// Verify that a manifest-relative path stays inside the package
/// root, lexically.  Symlinks and special files are rejected later,
/// during archive enumeration.
fn ensure_within_root(candidate: &Path) -> Result<(), PathBuf> {
    if candidate.is_absolute() {
        return Err(candidate.to_path_buf());
    }
    let mut depth: i32 = 0;
    for component in candidate.components() {
        match component {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir => {
                depth -= 1;
                if depth < 0 {
                    return Err(candidate.to_path_buf());
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(candidate.to_path_buf());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use std::assert_matches;

    #[test]
    fn accepts_simple_package() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[package]
name = "fmt"
version = "10.2.1"
"#,
            )
            .unwrap();
        let validated = load_and_validate(&dir.path().join("cabin.toml")).unwrap();
        assert_eq!(validated.package.name.as_str(), "fmt");
    }

    #[test]
    fn rejects_a_sibling_of_the_archived_manifest() {
        let dir = TempDir::new().unwrap();
        for (name, version) in [("cabin.toml", "1.0.0"), ("other.toml", "2.0.0")] {
            dir.child(name)
                .write_str(&format!(
                    "[package]\nname = \"demo\"\nversion = \"{version}\"\n"
                ))
                .unwrap();
        }
        let err = load_and_validate(&dir.path().join("other.toml")).unwrap_err();
        assert_matches!(err, PackageError::ManifestNotAtRoot { .. });
    }

    #[test]
    fn rejects_workspace_root_without_project() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[workspace]
members = ["packages/*"]
"#,
            )
            .unwrap();
        let err = load_and_validate(&dir.path().join("cabin.toml")).unwrap_err();
        assert_matches!(err, PackageError::WorkspaceRootHasNoProject);
    }

    #[test]
    fn rejects_path_dependency() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
local = { path = "../local" }
"#,
            )
            .unwrap();
        let err = load_and_validate(&dir.path().join("cabin.toml")).unwrap_err();
        match err {
            PackageError::PathDependencyNotPublishable { name } => assert_eq!(name, "local"),
            other => panic!("expected PathDependencyNotPublishable, got {other:?}"),
        }
    }

    #[test]
    fn accepts_versioned_dependency() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"
"#,
            )
            .unwrap();
        let validated = load_and_validate(&dir.path().join("cabin.toml")).unwrap();
        assert_eq!(validated.package.dependencies.len(), 1);
    }

    #[test]
    fn rejects_target_source_outside_root() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[target.app]
type = "executable"
sources = ["../outside.cc"]
"#,
            )
            .unwrap();
        let err = load_and_validate(&dir.path().join("cabin.toml")).unwrap_err();
        assert_matches!(err, PackageError::SourceEscapesPackageRoot { .. });
    }

    #[test]
    fn rejects_include_dir_outside_root() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[target.app]
type = "library"
sources = ["src/app.cc"]
include-dirs = ["../include"]
"#,
            )
            .unwrap();
        // Include dirs are refused at manifest load, for every
        // consumer and not just the publisher, so `cabin package`
        // never needs a check of its own - unlike `sources`, whose
        // only other guard lives in the planner.
        let err = load_and_validate(&dir.path().join("cabin.toml")).unwrap_err();
        let PackageError::Manifest { source, .. } = err else {
            panic!("expected a manifest refusal, got {err:?}");
        };
        let message = source.to_string();
        assert!(message.contains("must not contain `..`"), "{message}");
    }

    #[test]
    fn rejects_interface_minimum_above_implementation_standard() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[target.app]
type = "library"
sources = ["src/app.cc"]
interface-cxx-standard = "c++20"
"#,
            )
            .unwrap();
        let err = load_and_validate(&dir.path().join("cabin.toml")).unwrap_err();
        assert_matches!(
            err,
            PackageError::InterfaceStandardContradiction(_),
            "got {err:?}"
        );
        assert!(
            err.to_string()
                .contains("could not include its own public headers"),
            "unexpected message: {err}"
        );
    }

    #[test]
    fn rejects_absolute_target_source() {
        let dir = TempDir::new().unwrap();
        let abs = if cfg!(windows) {
            "C:/abs/main.cc"
        } else {
            "/abs/main.cc"
        };
        dir.child("cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[target.app]
type = "executable"
sources = ["{abs}"]
"#
            ))
            .unwrap();
        let err = load_and_validate(&dir.path().join("cabin.toml")).unwrap_err();
        assert_matches!(err, PackageError::SourceEscapesPackageRoot { .. });
    }
}
