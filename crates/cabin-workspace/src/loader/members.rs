use crate::error::WorkspaceError;
use cabin_core::{
    DependencySource, LanguageStandardSettings, StandardDeclaration, WorkspaceStandardDefaults,
};
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use vstd::prelude::*;

use super::canonicalize;
use super::own_workspace::SharedTables;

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
    // Two directories can link to one manifest.  Verus has no model of
    // `canonicalize` or `dedup`;
    // `directories_that_share_a_manifest_are_one_member` covers this.
    out.dedup();
    let excluded_paths: Vec<PathBuf> = excluded.into_iter().collect();
    Ok(WorkspaceMembers {
        included: out,
        excluded: excluded_paths,
    })
}

/// Resolve every `DependencySource::Workspace` entry on
/// `package` by looking it up in `[workspace.dependencies]`, and
/// add the entry's features to those the package asks for.
/// Returns a `Package` whose dependencies are entirely `Path` or
/// `Version`.  A reference that has no workspace entry is an error
/// naming the section that made it.
pub(super) fn resolve_workspace_dependencies(
    mut package: cabin_core::Package,
    shared: &SharedTables,
) -> Result<cabin_core::Package, WorkspaceError> {
    for dep in &mut package.dependencies {
        let DependencySource::Workspace { default_features } = dep.source else {
            continue;
        };
        let entry = shared.dependencies.get(&dep.name).ok_or_else(|| {
            WorkspaceError::UnresolvedWorkspaceDependency {
                dep_name: dep.name.as_str().to_owned(),
                parent: package.name.as_str().to_owned(),
                table: dep.kind.manifest_table(dep.condition.as_ref()),
                root: shared.manifest_path.clone(),
            }
        })?;
        dep.source = entry.source.clone();
        dep.features = entry.features_with(&dep.features);
        dep.default_features = entry.default_features_with(default_features);
    }
    Ok(package)
}

/// Resolve every `{ workspace = true }` standard-field marker on
/// `package` against its workspace root's `[workspace]` defaults.
/// Mirrors [`resolve_workspace_dependencies`]: runs on every
/// locally loaded manifest before any other consumer sees it, and
/// surfaces a clear field-naming error when the root declares no
/// matching value.
pub(super) fn resolve_workspace_standards(
    mut package: cabin_core::Package,
    shared: &SharedTables,
    manifest_path: &Path,
) -> Result<cabin_core::Package, WorkspaceError> {
    package.language = inherit_standards(package.language, shared.standards).map_err(|field| {
        WorkspaceError::UnresolvedWorkspaceStandard {
            package: package.name.as_str().to_owned(),
            field,
            path: manifest_path.to_path_buf(),
            root: shared.manifest_path.clone(),
        }
    })?;
    Ok(package)
}

/// Fill in the `[package]` fields that `package` leaves to the
/// workspace root's `[workspace.package]`.
pub(super) fn resolve_workspace_package(
    mut package: cabin_core::Package,
    shared: &SharedTables,
    manifest_path: &Path,
) -> Result<cabin_core::Package, WorkspaceError> {
    let root = &shared.manifest_path;
    let shared = &shared.package;
    let inherited = std::mem::take(&mut package.inherited);
    let missing = |field| WorkspaceError::UnresolvedWorkspacePackageField {
        package: package.name.as_str().to_owned(),
        field,
        path: manifest_path.to_path_buf(),
        root: root.clone(),
    };
    package.version = shared_or_own(
        inherited.version,
        shared.version.clone(),
        package.version,
        "version",
    )
    .map_err(missing)?;
    package.license = shared_or_own(
        inherited.license,
        shared.license.clone().map(Some),
        package.license,
        "license",
    )
    .map_err(missing)?;
    let own = &mut package.display;
    for (inherited, own, shared, name) in [
        (
            inherited.description,
            &mut own.description,
            &shared.display.description,
            "description",
        ),
        (
            inherited.repository,
            &mut own.repository,
            &shared.display.repository,
            "repository",
        ),
        (
            inherited.homepage,
            &mut own.homepage,
            &shared.display.homepage,
            "homepage",
        ),
        (
            inherited.documentation,
            &mut own.documentation,
            &shared.display.documentation,
            "documentation",
        ),
    ] {
        *own = shared_or_own(inherited, shared.clone().map(Some), own.take(), name)
            .map_err(missing)?;
    }
    own.keywords = shared_or_own(
        inherited.keywords,
        (shared.spelling.contains_key("keywords")).then(|| shared.display.keywords.clone()),
        std::mem::take(&mut own.keywords),
        "keywords",
    )
    .map_err(missing)?;
    if inherited != cabin_core::InheritedPackageFields::default() {
        package.shared_spelling.clone_from(&shared.spelling);
    }
    Ok(package)
}

verus! {

/// Only an explicit opt-in takes the shared value. A shared value the
/// package does not ask for changes nothing.
fn shared_or_own<T>(
    inherited: bool,
    shared: Option<T>,
    own: T,
    name: &'static str,
) -> (result: Result<T, &'static str>)
    ensures
        result is Err <==> inherited && shared is None,
        result matches Err(key) ==> key@ == name@,
        result matches Ok(value) ==> if inherited { shared == Some(value) } else { value == own },
{
    if inherited {
        shared.ok_or(name)
    } else {
        Ok(own)
    }
}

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
            &&& s.import_std == settings.import_std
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
        ..settings
    })
}

} // verus!

/// Reject workspace patterns that escape the workspace
/// root or that use absolute paths.  Applied to every `members`,
/// `exclude`, and `default-members` entry so an unsafe pattern
/// fails fast with a clear error before any filesystem walk.
///
/// The rule rests on how [`std::path`] splits a pattern on each
/// platform, which Verus has no model of.  The `member_pattern_with_*`
/// tests cover it.
fn validate_workspace_pattern(
    root: &Path,
    field: &'static str,
    pattern: &str,
) -> Result<(), WorkspaceError> {
    if pattern.is_empty() {
        return Err(WorkspaceError::UnsupportedWorkspacePattern {
            field,
            pattern: pattern.to_owned(),
            root: root.to_path_buf(),
        });
    }
    // Each component is pushed on its own, and on Windows one such as
    // `C:` would then replace the path, wherever it stands.
    let escapes = |component: Component| {
        component == Component::ParentDir
            || matches!(
                Path::new(component.as_os_str()).components().next(),
                Some(Component::Prefix(_) | Component::RootDir)
            )
    };
    if Path::new(pattern).components().any(escapes) {
        return Err(WorkspaceError::WorkspacePatternEscapesRoot {
            field,
            pattern: pattern.to_owned(),
            root: root.to_path_buf(),
        });
    }
    Ok(())
}

verus! {

/// What one component of a member pattern stands for.
enum PatternComponent {
    Name,
    All,
    Glob,
    Unsupported,
}

spec fn glob_char(ch: char) -> bool {
    ch == '*' || ch == '?' || ch == '['
}

/// `**`, or the braces that `globset` would read as alternatives.
spec fn unsupported_at(name: Seq<char>, i: int) -> bool {
    name[i] == '{' || name[i] == '}' || (i > 0 && name[i - 1] == '*' && name[i] == '*')
}

/// Braces mean something only beside a glob character, so a directory
/// can still have them in its name.
fn classify_component(name: &str) -> (kind: PatternComponent)
    ensures
        ({
            let glob = exists|i: int| 0 <= i < name@.len() && glob_char(#[trigger] name@[i]);
            let unsupported = exists|i: int|
                0 <= i < name@.len() && #[trigger] unsupported_at(name@, i);
            kind == if !glob {
                PatternComponent::Name
            } else if unsupported {
                PatternComponent::Unsupported
            } else if name@ == "*"@ {
                PatternComponent::All
            } else {
                PatternComponent::Glob
            }
        }),
{
    let mut glob = false;
    let mut unsupported = false;
    let mut after_star = false;
    for ch in iter: name.chars()
        invariant
            iter.seq() == name@,
            glob == exists|i: int| 0 <= i < iter.index() && glob_char(#[trigger] name@[i]),
            unsupported == exists|i: int|
                0 <= i < iter.index() && #[trigger] unsupported_at(name@, i),
            after_star == (iter.index() > 0 && name@[iter.index() - 1] == '*'),
    {
        let ghost at = iter.index() as int;
        assert(name@[at] == ch);
        assert(unsupported_at(name@, at) == (ch == '{' || ch == '}' || (after_star && ch == '*')));
        glob = glob || matches!(ch, '*' | '?' | '[');
        unsupported = unsupported || matches!(ch, '{' | '}') || (after_star && ch == '*');
        after_star = ch == '*';
    }
    if !glob {
        PatternComponent::Name
    } else if unsupported {
        PatternComponent::Unsupported
    } else if name == "*" {
        PatternComponent::All
    } else {
        PatternComponent::Glob
    }
}

}

/// Resolve a `[workspace]` `members`, `exclude`, or `default-members`
/// pattern to a sorted list of candidate paths.  Each component of the
/// pattern is a name, or a glob of `*`, `?` and `[...]` that stands for
/// the matching directories at its level.  `**` is refused, because it
/// would take in every package vendored or generated below a member.
///
/// A glob that matches nothing expands to nothing.  The caller requires
/// each member pattern to hit a manifest and each exclude or default
/// member pattern to hit at least one declared member.
///
/// Listing directories and matching with [`globset`] have no Verus
/// model; `member_globs_match_one_level_per_component` covers them.
pub(super) fn expand_pattern(
    workspace_dir: &Path,
    pattern: &str,
    field: &'static str,
) -> Result<Vec<PathBuf>, WorkspaceError> {
    validate_workspace_pattern(workspace_dir, field, pattern)?;
    let unsupported = || WorkspaceError::UnsupportedWorkspacePattern {
        field,
        pattern: pattern.to_owned(),
        root: workspace_dir.to_path_buf(),
    };

    let mut paths = vec![workspace_dir.to_path_buf()];
    for component in Path::new(pattern).components() {
        let name = component.as_os_str().to_str().ok_or_else(unsupported)?;
        let glob = match classify_component(name) {
            PatternComponent::Name => {
                for path in &mut paths {
                    path.push(name);
                }
                continue;
            }
            PatternComponent::Unsupported => return Err(unsupported()),
            // A whole `*` component matches every file name at this level.
            // Only the directory check remains.
            PatternComponent::All => None,
            PatternComponent::Glob => Some(
                globset::Glob::new(name)
                    .map_err(|_| unsupported())?
                    .compile_matcher(),
            ),
        };
        let mut matched = Vec::new();
        for dir in paths.iter().filter(|dir| dir.is_dir()) {
            let io_error = |source| WorkspaceError::Io {
                path: dir.clone(),
                source,
            };
            for entry in std::fs::read_dir(dir).map_err(io_error)? {
                let entry = entry.map_err(io_error)?;
                let path = entry.path();
                if glob
                    .as_ref()
                    .is_none_or(|glob| glob.is_match(entry.file_name()))
                    && path.is_dir()
                {
                    matched.push(path);
                }
            }
        }
        paths = matched;
    }
    paths.sort();
    Ok(paths)
}
