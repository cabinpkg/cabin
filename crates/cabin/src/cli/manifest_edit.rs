//! Shared manifest-document I/O for the manifest-editing commands
//! (`cabin add` / `cabin remove`): read a `cabin.toml` into a
//! format-preserving document and write the edited document back
//! atomically.  Both commands report read / parse / write failures
//! through the same context strings, so the wording lives here.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use cabin_manifest::edit::{self, DepTable, DocumentMut, Place};

/// The manifest `cabin add` / `cabin remove` edits: the one `selection`
/// picks, else the current package's.
///
/// The choice rests on which files exist and on what the manifest loader
/// reads, which Verus has no model of.
/// `add_and_remove_edit_the_current_workspace_package` covers it.
pub(crate) fn selected_manifest(
    manifest_path: Option<&Path>,
    selection: &super::WorkspaceSelectionArgs,
    command: &'static str,
) -> Result<PathBuf> {
    let invocation = super::resolve_invocation(manifest_path)?;
    if selection.is_empty() {
        let current = invocation.current_manifest();
        let parsed = cabin_manifest::load_manifest(current)
            .with_context(|| format!("failed to load manifest at {}", current.display()))?;
        if parsed.package.is_some() {
            return Ok(current.to_path_buf());
        }
    }
    let selected = super::select_single_package_manifest(&invocation, selection, command)?;
    // A standalone manifest is written as named: replacing a symlink
    // there leaves its target alone.
    if selected.resolved_project.is_some() {
        super::source_tooling::ensure_inside_workspace(
            &invocation.manifest_path,
            &selected.manifest_path,
        )?;
    }
    Ok(selected.manifest_path)
}

/// The table of `doc` that `--dev`, `--build` and `--platform` pick.
/// `DepTable::from_flags` and `Place::on_platform` make the decisions.
pub(crate) fn place(
    doc: &DocumentMut,
    dev: bool,
    build: bool,
    platform: Option<&str>,
) -> Result<Place> {
    let table = DepTable::from_flags(dev, build);
    Ok(match platform {
        Some(condition) => Place::on_platform(table, condition, doc)?,
        None => table.into(),
    })
}

/// Read and parse `manifest_path` into a format-preserving TOML
/// document ready for editing.
pub(crate) fn read_document(manifest_path: &Path) -> Result<DocumentMut> {
    let text = std::fs::read_to_string(manifest_path)
        .with_context(|| format!("failed to read manifest at {}", manifest_path.display()))?;
    edit::parse_document(&text)
        .with_context(|| format!("failed to parse manifest at {}", manifest_path.display()))
}

/// Atomically write the edited document back to `manifest_path`.
pub(crate) fn write_document(manifest_path: &Path, doc: &DocumentMut) -> Result<()> {
    cabin_fs::write_atomic(manifest_path, doc.to_string())
        .with_context(|| format!("failed to write manifest at {}", manifest_path.display()))
}
