//! Shared manifest-document I/O for the manifest-editing commands
//! (`cabin add` / `cabin remove`): read a `cabin.toml` into a
//! format-preserving document and write the edited document back
//! atomically.  Both commands report read / parse / write failures
//! through the same context strings, so the wording lives here.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use cabin_manifest::edit::{self, DocumentMut};

/// The manifest `cabin add` / `cabin remove` edits: the one `selection`
/// picks, else the current package's.  That is the package whose
/// manifest `manifest_path` names, or the nearest one from the current
/// directory up to the workspace root.
///
/// The choice rests on which files exist and on what the manifest loader
/// reads, which Verus has no model of, and assumes that discovery
/// returned the workspace root's manifest.
/// `add_and_remove_edit_the_current_workspace_package` covers it.
pub(crate) fn selected_manifest(
    manifest_path: Option<&Path>,
    selection: &super::WorkspaceSelectionArgs,
    command: &'static str,
) -> Result<PathBuf> {
    let invocation = super::resolve_invocation_manifest(manifest_path)?;
    let nearest = match manifest_path {
        Some(_) => None,
        None => std::env::current_dir()?
            .ancestors()
            .take_while(|dir| {
                invocation
                    .parent()
                    .is_some_and(|root| dir.starts_with(root))
            })
            .map(|dir| dir.join(super::MANIFEST_FILENAME))
            .find(|manifest| manifest.is_file()),
    };
    let current = nearest.unwrap_or_else(|| invocation.clone());
    if selection.is_empty() {
        let parsed = cabin_manifest::load_manifest(&current)
            .with_context(|| format!("failed to load manifest at {}", current.display()))?;
        if parsed.package.is_some() {
            return Ok(current);
        }
    }
    Ok(super::select_single_package_manifest(&invocation, selection, command)?.manifest_path)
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
