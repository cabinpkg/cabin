//! Shared manifest-document I/O for the manifest-editing commands
//! (`cabin add` / `cabin remove`): read a `cabin.toml` into a
//! format-preserving document and write the edited document back
//! atomically.  Both commands report read / parse / write failures
//! through the same context strings, so the wording lives here.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use cabin_manifest::edit::{self, DepTable, DocumentMut, Place};

/// The manifest `cabin add` / `cabin remove` edits: that of `package`,
/// else the current package's.
///
/// The choice rests on which files exist and on what the manifest loader
/// reads, which Verus has no model of.
/// `add_and_remove_edit_the_current_workspace_package` covers it.
pub(crate) fn selected_manifest(
    manifest_path: Option<&Path>,
    package: Option<&str>,
    command: &'static str,
) -> Result<PathBuf> {
    let invocation = super::resolve_invocation(manifest_path)?;
    if package.is_none() {
        let current = invocation.current_manifest();
        let parsed = cabin_manifest::load_manifest(current)
            .with_context(|| format!("failed to load manifest at {}", current.display()))?;
        if parsed.package.is_some() {
            return Ok(current.to_path_buf());
        }
    }
    let selected = super::select_single_package_manifest(&invocation, package, command)?;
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

/// Read the document and its CRLF preference from the same bytes.
pub(crate) fn read_document(manifest_path: &Path) -> Result<(DocumentMut, bool)> {
    let text = std::fs::read_to_string(manifest_path)
        .with_context(|| format!("failed to read manifest at {}", manifest_path.display()))?;
    let doc = edit::parse_document(&text)
        .with_context(|| format!("failed to parse manifest at {}", manifest_path.display()))?;
    Ok((doc, edit::uses_crlf(text.as_bytes())))
}

/// Pass the CRLF preference from `read_document`. Verus does not model
/// `toml_edit`'s LF output, the replacement or the atomic write.
/// `add_and_remove_preserve_manifest_line_endings` checks the resulting
/// bytes. `a_dry_run_of_add_or_remove_leaves_the_manifest_alone` checks
/// that neither command writes the manifest elsewhere.
pub(crate) fn finish_edit(
    manifest_path: &Path,
    doc: &DocumentMut,
    crlf: bool,
    dry_run: bool,
) -> Result<()> {
    edit::check_condition_order(doc)?;
    let mut text = doc.to_string();
    if crlf {
        text = text.replace('\n', "\r\n");
    }
    // Check what the next load will parse, even for a dry run. A short
    // file can still exceed the limit on repeated condition text.
    cabin_manifest::parse_manifest_str(&text)?;
    if !dry_run {
        write_document(manifest_path, &text)?;
    }
    Ok(())
}

pub(crate) fn write_document(manifest_path: &Path, text: &str) -> Result<()> {
    cabin_fs::write_atomic(manifest_path, text)
        .with_context(|| format!("failed to write manifest at {}", manifest_path.display()))
}
