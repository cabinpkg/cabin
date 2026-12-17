use crate::error::WorkspaceError;
use cabin_core::{
    DependencyKind, DependencySource, LanguageStandardSettings, StandardDeclaration,
    WorkspaceStandardDefaults,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use vstd::prelude::*;

use super::canonicalize;

/// Expansion result for `[workspace.members]` /
/// `[workspace.exclude]`. `included` is a sorted, deduplicated list
/// of canonical manifest paths. `excluded` is the list of relative
/// paths (under `workspace_dir`) the loader removed from the
/// candidate set, surfaced for metadata.
pub(crate) struct WorkspaceMembers {
    pub(crate) included: Vec<PathBuf>,
    pub(crate) excluded: Vec<PathBuf>,
}

pub(crate) fn expand_workspace_members(
    workspace_dir: &Path,
    members: &[String],
    exclude: &[String],
) -> Result<WorkspaceMembers, WorkspaceError> {
    // Expand member patterns.  Membership is tracked by canonicalized
    // directory path so two patterns matching the same dir collapse
    // to one entry.
    let mut included: BTreeSet<PathBuf> = BTreeSet::new();
    for pattern in members {
        let mut dirs = expand_pattern(workspace_dir, pattern, "workspace.members")?;
        dirs.retain(|dir| dir.join("cabin.toml").is_file());
        if dirs.is_empty() {
            return Err(WorkspaceError::WorkspaceMemberMissing {
                pattern: pattern.clone(),
                root: workspace_dir.to_path_buf(),
            });
        }
        for dir in dirs {
            included.insert(canonicalize(&dir)?);
        }
    }

    // Expand exclude patterns.  Globs are best-effort: an exclude
    // pattern need not match any directory that contains a cabin.toml
    // (a partial match such as `third_party/*` covering some
    // subdirectories without manifests is fine), but the pattern as a
    // whole must hit at least one entry already in the member set so
    // typos surface.
    let mut excluded: BTreeSet<PathBuf> = BTreeSet::new();
    let canonical_root = canonicalize(workspace_dir)?;
    for pattern in exclude {
        let dirs = expand_pattern(workspace_dir, pattern, "workspace.exclude")?;
        let mut hit_any = false;
        for dir in dirs {
            if !dir.is_dir() {
                continue;
            }
            let Ok(canonical_dir) = canonicalize(&dir) else {
                continue;
            };
            if included.remove(&canonical_dir) {
                hit_any = true;
                // A symlinked member canonicalizes outside the
                // workspace root; fall back to the matched path as
                // spelled under the root so `excluded_members`
                // stays relative, as its docs promise.
                let rel = canonical_dir
                    .strip_prefix(&canonical_root)
                    .or_else(|_| dir.strip_prefix(workspace_dir))
                    .map_or_else(|_| canonical_dir.clone(), Path::to_path_buf);
                excluded.insert(rel);
            }
        }
        if !hit_any {
            return Err(WorkspaceError::UnusedExcludePattern {
                pattern: pattern.clone(),
                root: workspace_dir.to_path_buf(),
            });
        }
    }

    let mut out: Vec<PathBuf> = Vec::with_capacity(included.len());
    for dir in &included {
        let manifest = dir.join("cabin.toml");
        out.push(canonicalize(&manifest)?);
    }
    out.sort();
    let excluded_paths: Vec<PathBuf> = excluded.into_iter().collect();
    Ok(WorkspaceMembers {
        included: out,
        excluded: excluded_paths,
    })
}

/// Resolve every `DependencySource::Workspace` entry on
/// `package` by looking it up in the workspace table that matches
/// each entry's [`DependencyKind`].  Returns a `Package` whose
/// dependencies are entirely `Path` or `Version`.  References that
/// have no matching workspace entry are surfaced as a clear
/// kind-aware error.
pub(super) fn resolve_workspace_dependencies(
    mut package: cabin_core::Package,
    workspace_deps: &BTreeMap<DependencyKind, BTreeMap<String, DependencySource>>,
) -> Result<cabin_core::Package, WorkspaceError> {
    for dep in &mut package.dependencies {
        if !matches!(dep.source, DependencySource::Workspace) {
            continue;
        }
        let table = workspace_deps.get(&dep.kind);
        let resolved = table
            .and_then(|t| t.get(dep.name.as_str()))
            .ok_or_else(|| WorkspaceError::UnresolvedWorkspaceDependency {
                dep_name: dep.name.as_str().to_owned(),
                parent: package.name.as_str().to_owned(),
                kind: dep.kind,
            })?;
        dep.source = resolved.clone();
    }
    Ok(package)
}

/// Resolve every `{ workspace = true }` standard-field marker on
/// `package` against the workspace root's `[workspace]` defaults.
/// Mirrors [`resolve_workspace_dependencies`]: runs on every
/// locally loaded manifest before any other consumer sees it, and
/// surfaces a clear field-naming error when the root declares no
/// matching value (including the no-workspace standalone case,
/// where the defaults are all `None`).
pub(super) fn resolve_workspace_standards(
    mut package: cabin_core::Package,
    defaults: WorkspaceStandardDefaults,
    manifest_path: &Path,
) -> Result<cabin_core::Package, WorkspaceError> {
    package.language = inherit_standards(package.language, defaults).map_err(|field| {
        WorkspaceError::UnresolvedWorkspaceStandard {
            package: package.name.as_str().to_owned(),
            field,
            path: manifest_path.to_path_buf(),
        }
    })?;
    Ok(package)
}

verus! {

spec fn missing<S>(field: Option<StandardDeclaration<S>>, default: Option<S>) -> bool {
    field matches Some(StandardDeclaration::Workspace) && default is None
}

/// Only explicit opt-ins pick up a value. A missing declaration stays
/// absent even where the corresponding default exists.
spec fn resolved<S>(
    field: Option<StandardDeclaration<S>>,
    default: Option<S>,
    result: Option<StandardDeclaration<S>>,
) -> bool {
    match field {
        Some(StandardDeclaration::Workspace) => default matches Some(value)
            && result == Some(StandardDeclaration::Inherited(value)),
        _ => result == field,
    }
}

fn resolve_field<S>(
    field: Option<StandardDeclaration<S>>,
    default: Option<S>,
    name: &'static str,
) -> (result: Result<Option<StandardDeclaration<S>>, &'static str>)
    ensures
        result is Err <==> missing(field, default),
        result matches Err(key) ==> key@ == name@,
        result matches Ok(value) ==> resolved(field, default, value),
{
    match field {
        Some(StandardDeclaration::Workspace) => Ok(Some(StandardDeclaration::Inherited(
            default.ok_or(name)?,
        ))),
        other => Ok(other),
    }
}

fn inherit_standards(
    settings: LanguageStandardSettings,
    defaults: WorkspaceStandardDefaults,
) -> (result: Result<LanguageStandardSettings, &'static str>)
    ensures
        result matches Ok(s) ==> {
            &&& resolved(settings.c_standard, defaults.c_standard, s.c_standard)
            &&& resolved(settings.cxx_standard, defaults.cxx_standard, s.cxx_standard)
            &&& resolved(settings.interface_c_standard, defaults.interface_c_standard, s.interface_c_standard)
            &&& resolved(settings.interface_cxx_standard, defaults.interface_cxx_standard, s.interface_cxx_standard)
            &&& s.gnu_extensions == settings.gnu_extensions
        },
        if missing(settings.c_standard, defaults.c_standard) {
            result matches Err(key) && key@ == "c-standard"@
        } else if missing(settings.cxx_standard, defaults.cxx_standard) {
            result matches Err(key) && key@ == "cxx-standard"@
        } else if missing(settings.interface_c_standard, defaults.interface_c_standard) {
            result matches Err(key) && key@ == "interface-c-standard"@
        } else if missing(settings.interface_cxx_standard, defaults.interface_cxx_standard) {
            result matches Err(key) && key@ == "interface-cxx-standard"@
        } else {
            result is Ok
        },
{
    Ok(LanguageStandardSettings {
        c_standard: resolve_field(settings.c_standard, defaults.c_standard, "c-standard")?,
        cxx_standard: resolve_field(settings.cxx_standard, defaults.cxx_standard, "cxx-standard")?,
        interface_c_standard: resolve_field(
            settings.interface_c_standard, defaults.interface_c_standard, "interface-c-standard",
        )?,
        interface_cxx_standard: resolve_field(
            settings.interface_cxx_standard, defaults.interface_cxx_standard, "interface-cxx-standard",
        )?,
        gnu_extensions: settings.gnu_extensions,
    })
}

} // verus!

/// Parse a `[workspace.<kind>-dependencies]` value into a
/// `DependencySource`.  Uses the existing manifest-side parser so
/// requirement-string handling stays a single source of truth.
pub(super) fn parse_workspace_dep_source(
    name: &str,
    req: &str,
) -> Result<DependencySource, WorkspaceError> {
    // The key is always quoted: a scoped name (`fmtlib/fmt`) is not a
    // legal bare TOML key, and the package-name grammar excludes quotes
    // and backslashes, so plain quoting is enough.
    let manifest = format!(
        r#"[package]
name = "workspace"
version = "0.0.0"
[dependencies]
"{name}" = "{}"
"#,
        req.replace('"', "\\\""),
    );
    let parsed = cabin_manifest::parse_manifest_str(&manifest).map_err(|source| {
        WorkspaceError::InvalidWorkspaceDependency {
            name: name.to_owned(),
            source: Box::new(source),
        }
    })?;
    let package = parsed
        .package
        .expect("inline manifest always has [package]");
    let dep = package
        .dependencies
        .into_iter()
        .next()
        .expect("inline manifest declared exactly one dependency");
    Ok(dep.source)
}

/// Reject workspace patterns that escape the workspace
/// root or that use absolute paths.  Applied to every `members`,
/// `exclude`, and `default-members` entry so an unsafe pattern
/// fails fast with a clear error before any filesystem walk.
pub(super) fn validate_workspace_pattern(
    field: &'static str,
    pattern: &str,
) -> Result<(), WorkspaceError> {
    if pattern.is_empty() {
        return Err(WorkspaceError::UnsupportedWorkspacePattern {
            pattern: pattern.to_owned(),
        });
    }
    let p = std::path::Path::new(pattern);
    if p.is_absolute() {
        return Err(WorkspaceError::WorkspacePatternEscapesRoot {
            field,
            pattern: pattern.to_owned(),
        });
    }
    for component in p.components() {
        if matches!(
            component,
            std::path::Component::ParentDir | std::path::Component::Prefix(_)
        ) {
            return Err(WorkspaceError::WorkspacePatternEscapesRoot {
                field,
                pattern: pattern.to_owned(),
            });
        }
    }
    Ok(())
}

/// Resolve a `[workspace.members]` or `[workspace.exclude]` pattern
/// to a sorted list of candidate paths.  The supported syntaxes are:
///
/// - exact relative path (`tools/hello`)
/// - single-`*` glob in the final component (`packages/*`)
///
/// A glob whose prefix directory is missing expands to nothing.  The
/// caller requires each member pattern to hit a manifest and each
/// exclude pattern to hit at least one declared member.
fn expand_pattern(
    workspace_dir: &Path,
    pattern: &str,
    field: &'static str,
) -> Result<Vec<PathBuf>, WorkspaceError> {
    validate_workspace_pattern(field, pattern)?;

    if !pattern.contains('*') {
        return Ok(vec![workspace_dir.join(pattern)]);
    }

    // Single trailing `/*` only.
    let Some(trimmed) = pattern.strip_suffix("/*") else {
        return Err(WorkspaceError::UnsupportedWorkspacePattern {
            pattern: pattern.to_owned(),
        });
    };
    if trimmed.contains('*') {
        return Err(WorkspaceError::UnsupportedWorkspacePattern {
            pattern: pattern.to_owned(),
        });
    }

    let prefix_dir = if trimmed.is_empty() {
        workspace_dir.to_path_buf()
    } else {
        workspace_dir.join(trimmed)
    };
    if !prefix_dir.is_dir() {
        return Ok(Vec::new());
    }

    let entries = std::fs::read_dir(&prefix_dir).map_err(|source| WorkspaceError::Io {
        path: prefix_dir.clone(),
        source,
    })?;
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| WorkspaceError::Io {
            path: prefix_dir.clone(),
            source,
        })?;
        let path = entry.path();
        if path.is_dir() {
            out.push(path);
        }
    }
    out.sort();
    Ok(out)
}
