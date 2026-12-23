//! Shared helpers for the source-tooling commands.
//!
//! `cabin fmt` and `cabin tidy` each translate a
//! CLI flag bundle into typed inputs for `cabin-source-discovery`
//! and a downstream runner.  Their selection plumbing, exclude
//! handling, and reporter-side rendering are identical; this
//! module owns the shared pieces so the glue files can stay
//! focused on the parts that differ per command.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use cabin_source_discovery::{SourceDiscoveryRequest, discover_sources};
use cabin_workspace::{PackageGraph, PackageSelection, SelectionMode};

/// Translate the standard `--workspace` / `--package` /
/// `--default-members` trio into a [`PackageSelection`].  Both
/// source-tooling commands expose the same trio with the same
/// precedence; `--exclude` on each is a *path*
/// exclusion handled by source discovery, so the typed selection
/// carries an empty package-name exclude list.
pub(crate) fn package_selection_from_flags(
    workspace: bool,
    packages: &[String],
    default_members: bool,
) -> PackageSelection {
    let mode = if workspace {
        SelectionMode::WholeWorkspace
    } else if !packages.is_empty() {
        SelectionMode::ExplicitPackages(packages.to_vec())
    } else if default_members {
        SelectionMode::DefaultMembers
    } else {
        SelectionMode::CurrentPackage
    };
    PackageSelection {
        mode,
        exclude: Vec::new(),
    }
}

/// Refuse to modify the package of `manifest_path` when it really lies
/// outside the directory holding `invocation`, the manifest the
/// command was run on: a member, or the manifest itself, can be a
/// symlink to elsewhere.  Both sides are resolved here, since the
/// loaded graph's root already followed a symlinked manifest.
pub(crate) fn ensure_inside_workspace(
    invocation: &Path,
    manifest_path: &Path,
) -> anyhow::Result<()> {
    let resolve = |path: &Path| {
        cabin_fs::canonicalize(path)
            .with_context(|| format!("failed to resolve {}", path.display()))
    };
    let root = match invocation.parent() {
        Some(parent) => resolve(parent)?,
        None => return Ok(()),
    };
    let manifest = resolve(manifest_path)?;
    if !manifest.starts_with(&root) {
        anyhow::bail!(
            "refusing to modify the package of `{}`, which is outside the workspace at `{}`; \
             run the command in that package's directory instead",
            manifest.display(),
            root.display()
        );
    }
    Ok(())
}

/// The C/C++ files of the selected packages.  Each package is
/// walked from its own manifest directory, and the walk stops at
/// an unselected package below it, so selecting A never reaches
/// into B.  The unselected packages are pruned per root: one that
/// holds a selected package must not hide it, yet must stay out
/// of a walk that starts above both.
///
/// Only local packages have meaningful manifest dirs on the
/// host filesystem.  Extracted-registry entries live in the
/// artifact cache and the walker never reaches them anyway.
pub(crate) fn discover_selected_sources(
    graph: &PackageGraph,
    selected: &BTreeSet<usize>,
    build_dir: &Path,
    excluded_paths: &[PathBuf],
    respect_vcs_ignore: bool,
) -> anyhow::Result<Vec<PathBuf>> {
    // Compared as the walker compares them, by canonical spelling.
    let dirs: Vec<PathBuf> = graph
        .packages
        .iter()
        .map(|pkg| cabin_fs::canonicalize_or_input(&pkg.manifest_dir))
        .collect();
    let mut files = BTreeSet::new();
    for &root in selected {
        let mut excluded_directories: Vec<PathBuf> = dirs
            .iter()
            .enumerate()
            .filter(|&(idx, dir)| !selected.contains(&idx) && dir.starts_with(&dirs[root]))
            .map(|(_, dir)| dir.clone())
            .collect();
        excluded_directories.push(build_dir.to_path_buf());
        let request = SourceDiscoveryRequest {
            roots: vec![graph.packages[root].manifest_dir.clone()],
            excluded_paths: excluded_paths.to_vec(),
            excluded_directories,
            respect_vcs_ignore,
        };
        let discovered = discover_sources(&request)?;
        files.extend(discovered.into_iter().map(|file| file.absolute_path));
    }
    Ok(files.into_iter().collect())
}

/// Render a list of package names for reporter status / verbose
/// output.  Single-package selections emit `package `name``;
/// multi-package selections emit `packages `a`, `b`, `c``.
pub(crate) fn describe_packages(names: &[String]) -> String {
    match names.len() {
        0 => "<no package selected>".to_owned(),
        1 => format!("package `{}`", names[0]),
        _ => {
            let joined = names
                .iter()
                .map(|n| format!("`{n}`"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("packages {joined}")
        }
    }
}

/// Resolve `path` against `base` when relative; leave absolute
/// paths untouched.
pub(crate) fn absolutize(base: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

/// Render `path` relative to the workspace root for reporter
/// output, falling back to the absolute path when it is not a
/// descendant of the workspace.
pub(crate) fn display_workspace_relative(workspace_root: &Path, path: &Path) -> String {
    path.strip_prefix(workspace_root).map_or_else(
        |_| path.to_string_lossy().into_owned(),
        |rel| rel.to_string_lossy().into_owned(),
    )
}
