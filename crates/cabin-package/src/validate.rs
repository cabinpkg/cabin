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
    /// markers - `[package]` fields or dependency entries - that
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
/// the package metadata.  With `Some`, the on-disk manifest is still
/// parsed, to detect the `{ workspace = true }` markers archive
/// staging must rewrite, but the override drives validation and
/// metadata generation.
///
/// Without an override the manifest must contain a `[package]` table
/// (workspace-only roots are rejected).  The package must pass
/// [`validate_publishable`].  Include directories that escape the
/// package root are refused earlier, at manifest load.
///
/// # Errors
/// Returns a [`PackageError`]: [`PackageError::Manifest`] if the
/// manifest fails to load, [`PackageError::WorkspaceRootHasNoProject`]
/// when no override is given and the manifest has no `[package]`
/// table, [`PackageError::SharedPathOutsidePackage`] for a workspace
/// root whose `[workspace.dependencies]` has a path that leads outside
/// it, [`PackageError::Io`] if canonicalizing the manifest path
/// fails, and [`PackageError::ManifestNotAtRoot`] if it resolves to a
/// file not named `cabin.toml`.  Validation additionally yields every
/// error of [`validate_publishable`].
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
            && !is_within_root(path.as_std_path())
        {
            return Err(PackageError::SharedPathOutsidePackage {
                name: name.as_str().to_owned(),
            });
        }
    }
    let manifest_has_workspace_markers = parsed
        .package
        .as_ref()
        .is_some_and(|package| package.workspace_marker().is_some());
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
    let package_root = match manifest_path.parent() {
        Some(root) if manifest_path.file_name() == Some(OsStr::new(ROOT_MANIFEST_NAME)) => {
            root.to_path_buf()
        }
        _ => {
            return Err(PackageError::ManifestNotAtRoot {
                path: manifest_path,
            });
        }
    };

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
/// workspace dependency, unresolved workspace `[package]` marker,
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
            DependencySource::Workspace { .. } => {
                return Err(PackageError::UnresolvedWorkspaceDependency {
                    name: dep.name.as_str().to_owned(),
                });
            }
            DependencySource::Version(_) => {}
        }
    }

    // A marker on the effective package means it was loaded without
    // workspace resolution (mirrors UnresolvedWorkspaceDependency).
    if let Some(field) = package.workspace_marker_field() {
        return Err(PackageError::UnresolvedWorkspaceField { field });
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
        for source in target.declared_inputs() {
            if !is_within_root(source.as_std_path()) {
                return Err(PackageError::SourceEscapesPackageRoot {
                    target: target.name.as_str().to_owned(),
                    path: source.as_std_path().to_path_buf(),
                });
            }
        }
    }

    Ok(())
}

/// Whether a manifest-relative path stays inside the package root,
/// lexically.  Symlinks and special files are rejected later, during
/// archive enumeration.
///
/// Outside Verus, which has no specification of [`Path::components`];
/// `rejects_target_source_outside_root` and
/// `rejects_absolute_target_source` cover it.
fn is_within_root(candidate: &Path) -> bool {
    let mut depth = 0;
    candidate.components().all(|component| {
        match component {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir => depth -= 1,
            Component::RootDir | Component::Prefix(_) => return false,
        }
        depth >= 0
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use cabin_core::{CStandard, CxxStandard, InterfaceStandardContradiction, LanguageStandard};
    use std::assert_matches;

    fn load_and_validate(manifest_path: &Path) -> Result<ValidatedPackage, PackageError> {
        load_and_validate_with_project(manifest_path, None)
    }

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

    /// The path itself stays in the package, not only what it leads to.
    #[test]
    fn rejects_target_source_outside_root() {
        let dir = TempDir::new().unwrap();
        for source in ["outside.cc", "app/main.cc", "app/src/other.cc"] {
            dir.child(source).touch().unwrap();
        }
        for source in [
            "../missing.cc",
            "absent/../../missing.cc",
            "../outside.cc",
            "src/../../app/main.cc",
        ] {
            dir.child("app/cabin.toml")
                .write_str(&format!(
                    r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[target.app]
type = "executable"
sources = ["{source}"]
"#
                ))
                .unwrap();
            let err = load_and_validate(&dir.path().join("app/cabin.toml")).unwrap_err();
            assert_matches!(
                err,
                PackageError::SourceEscapesPackageRoot { .. },
                "{source}"
            );
        }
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
        for (key, standard, minimum, source, named) in [
            (
                "cxx-standard",
                "c++17",
                "c++20",
                "src/app.cc",
                [CxxStandard::Cxx20, CxxStandard::Cxx17].map(LanguageStandard::Cxx),
            ),
            (
                "c-standard",
                "c11",
                "c23",
                "src/app.c",
                [CStandard::C23, CStandard::C11].map(LanguageStandard::C),
            ),
        ] {
            dir.child("cabin.toml")
                .write_str(&format!(
                    r#"[package]
name = "app"
version = "0.1.0"
{key} = "{standard}"

[target.app]
type = "library"
sources = ["{source}"]
interface-{key} = "{minimum}"
"#
                ))
                .unwrap();
            let err = load_and_validate(&dir.path().join("cabin.toml")).unwrap_err();
            assert_matches!(
                &err,
                PackageError::InterfaceStandardContradiction(
                    InterfaceStandardContradiction::MinAboveImplementation {
                        interface_min,
                        implementation,
                        ..
                    }
                ) if [*interface_min, *implementation] == named,
                "got {err:?}"
            );
            assert!(
                err.to_string()
                    .contains("could not include its own public headers"),
                "unexpected message: {err}"
            );
        }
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
