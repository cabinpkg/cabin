//! Human and JSON output rendering for `cabin fetch`.

use std::path::Path;

use anyhow::Result;
use cabin_artifact::FetchedPackage;

use crate::cli::{ResolveFormat, display_below};

pub(crate) fn emit_fetch_output(
    fetched: &[FetchedPackage],
    format: ResolveFormat,
    manifest_path: &Path,
) -> Result<()> {
    let root = manifest_path.parent().unwrap_or(manifest_path);
    match format {
        ResolveFormat::Human => print_fetch_human(fetched, root),
        ResolveFormat::Json => print_fetch_json(fetched, root),
    }
}

fn print_fetch_human(fetched: &[FetchedPackage], root: &Path) -> Result<()> {
    if fetched.is_empty() {
        outln!("Fetched artifacts:")?;
        outln!("  (no registry dependencies to fetch)")?;
        return Ok(());
    }
    outln!("Fetched artifacts:")?;
    for pkg in fetched {
        let source = display_below(root, &pkg.source_dir);
        outln!(
            "  {} {} -> {}",
            pkg.name.as_str(),
            pkg.version,
            cabin_core::escape_control_chars(&source)
        )?;
    }
    Ok(())
}

fn print_fetch_json(fetched: &[FetchedPackage], root: &Path) -> Result<()> {
    let packages: Vec<_> = fetched
        .iter()
        .map(|pkg| {
            let source_dir = display_below(root, &pkg.source_dir);
            serde_json::json!({
                "name": pkg.name.as_str(),
                "version": pkg.version.to_string(),
                "checksum": pkg.checksum,
                "source_dir": source_dir,
            })
        })
        .collect();
    crate::print_pretty_json(
        &serde_json::json!({ "packages": packages }),
        "failed to serialize fetch output as JSON",
    )
}
