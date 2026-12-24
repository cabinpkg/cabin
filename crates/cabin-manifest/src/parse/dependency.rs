use crate::error::ManifestError;
use crate::raw::{RawDependency, RawDependencyTable, RawWorkspaceDependencyTable};
use cabin_core::{
    Condition, Dependency, DependencyKind, DependencySource, PackageName, TargetName,
    WorkspaceDependency,
};
use camino::Utf8PathBuf;
use std::collections::BTreeSet;
use vstd::prelude::*;

/// Resolved dependency fields before assembling the final
/// `Dependency`.
struct ResolvedDep {
    source: DependencySource,
    optional: bool,
    features: Vec<String>,
    default_features: bool,
    ignore_interface_standard: bool,
    targets: BTreeSet<TargetName>,
}

pub(super) fn package_dependency_from_raw(
    name: String,
    raw: RawDependency,
    kind: DependencyKind,
    condition: Option<Condition>,
) -> Result<Dependency, ManifestError> {
    let raw_outcome: ResolvedDep = match raw {
        RawDependency::String(s) => ResolvedDep {
            source: DependencySource::Version(parse_version_req(&name, &s)?),
            optional: false,
            features: Vec::new(),
            default_features: true,
            ignore_interface_standard: false,
            targets: BTreeSet::new(),
        },
        RawDependency::Table(table) => {
            if table.system.is_some() {
                return Err(ManifestError::SystemDependencyRemoved {
                    name,
                    table: kind.manifest_table(condition.as_ref()),
                });
            }
            ordinary_dep_from_table(&name, table, kind)?
        }
    };
    let ResolvedDep {
        source,
        optional,
        features,
        default_features,
        ignore_interface_standard,
        targets,
    } = raw_outcome;
    let package_name = PackageName::new(name)?;
    Ok(Dependency {
        name: package_name,
        source,
        kind,
        optional,
        features,
        default_features,
        condition,
        ignore_interface_standard,
        targets,
    })
}

/// Resolve an ordinary dependency table whose source is one of
/// `path`, `version`, or `workspace = true`.
fn ordinary_dep_from_table(
    name: &str,
    table: RawDependencyTable,
    kind: DependencyKind,
) -> Result<ResolvedDep, ManifestError> {
    let RawDependencyTable {
        path,
        version,
        workspace,
        system: _,
        optional,
        features,
        default_features,
        ignore_interface_standard,
        targets,
    } = table;
    // `optional = true` is not supported for dev dependencies.
    let optional_flag = optional.unwrap_or(false);
    if optional_flag && kind == DependencyKind::Dev {
        return Err(ManifestError::OptionalNotSupportedForKind {
            name: name.to_owned(),
            kind,
        });
    }

    let features_vec = features.unwrap_or_default();
    check_feature_names(name, &features_vec)?;

    let targets = match targets {
        None => BTreeSet::new(),
        Some(_) if kind != DependencyKind::Build => {
            return Err(ManifestError::TargetsNotSupportedForKind {
                name: name.to_owned(),
                kind,
            });
        }
        Some(names) if names.is_empty() => {
            return Err(ManifestError::EmptyDependencyTargets {
                name: name.to_owned(),
            });
        }
        Some(names) => names
            .into_iter()
            .map(TargetName::new)
            .collect::<Result<_, _>>()?,
    };

    Ok(ResolvedDep {
        source: dependency_source(name, path, version.as_deref(), workspace, default_features)?,
        optional: optional_flag,
        features: features_vec,
        default_features: default_features.unwrap_or(true),
        ignore_interface_standard: ignore_interface_standard.unwrap_or(false),
        targets,
    })
}

fn check_feature_names(dependency: &str, features: &[String]) -> Result<(), ManifestError> {
    if features.iter().any(String::is_empty) {
        return Err(ManifestError::EmptyDependencyFeatureName {
            name: dependency.to_owned(),
        });
    }
    Ok(())
}

/// The one source a dependency table names.
fn dependency_source(
    name: &str,
    path: Option<String>,
    version: Option<&str>,
    workspace: Option<bool>,
    default_features: Option<bool>,
) -> Result<DependencySource, ManifestError> {
    if let Some(issue) = source_issue(path.is_some(), version.is_some(), workspace) {
        let name = name.to_owned();
        return Err(match issue {
            SourceIssue::WorkspaceDisabled => {
                ManifestError::WorkspaceDependencyExplicitlyDisabled { name }
            }
            SourceIssue::PathAndVersion => ManifestError::DependencyHasPathAndVersion { name },
            SourceIssue::WorkspaceAndOther => {
                ManifestError::WorkspaceDependencyHasOtherSource { name }
            }
            SourceIssue::Missing => ManifestError::DependencyMissingSource { name },
        });
    }
    Ok(match (path, version) {
        (Some(path), _) => {
            super::profile::local_path(&path)?;
            DependencySource::Path(Utf8PathBuf::from(path))
        }
        (None, Some(req)) => DependencySource::Version(parse_version_req(name, req)?),
        (None, None) => DependencySource::Workspace { default_features },
    })
}

verus! {

/// Why a dependency table does not name one source.
enum SourceIssue {
    WorkspaceDisabled,
    PathAndVersion,
    WorkspaceAndOther,
    Missing,
}

/// What is wrong with a dependency table, given whether it has a `path`
/// and a `version`, and its `workspace` field.  Without an issue it names
/// exactly one source.  `workspace = false` is refused beside a source
/// too: it would mean nothing there.
fn source_issue(path: bool, version: bool, workspace: Option<bool>) -> (issue: Option<SourceIssue>)
    ensures
        issue is None <==> match workspace {
            Some(true) => !path && !version,
            Some(false) => false,
            None => path != version,
        },
        issue is Some ==> match issue->0 {
            SourceIssue::WorkspaceDisabled => workspace == Some(false),
            SourceIssue::PathAndVersion => path && version,
            SourceIssue::WorkspaceAndOther => workspace == Some(true) && path != version,
            SourceIssue::Missing => !path && !version && workspace is None,
        },
        workspace == Some(false) ==> issue == Some(SourceIssue::WorkspaceDisabled),
{
    match (path, version, workspace) {
        (_, _, Some(false)) => Some(SourceIssue::WorkspaceDisabled),
        (true, true, _) => Some(SourceIssue::PathAndVersion),
        (true, _, Some(true)) | (_, true, Some(true)) => Some(SourceIssue::WorkspaceAndOther),
        (false, false, None) => Some(SourceIssue::Missing),
        _ => None,
    }
}

} // verus!

/// Parse one `[workspace.dependencies]` entry.
pub(super) fn workspace_dependency_from_raw(
    name: String,
    raw: RawDependency<RawWorkspaceDependencyTable>,
) -> Result<(PackageName, WorkspaceDependency), ManifestError> {
    let table = match raw {
        RawDependency::String(requirement) => RawWorkspaceDependencyTable {
            version: Some(requirement),
            ..Default::default()
        },
        RawDependency::Table(table) => table,
    };
    check_feature_names(&name, &table.features)?;
    let source = dependency_source(&name, table.path, table.version.as_deref(), None, None)?;
    let dependency = WorkspaceDependency {
        source,
        requirement: table.version,
        features: table.features,
        default_features: table.default_features.unwrap_or(true),
    };
    Ok((PackageName::new(name)?, dependency))
}

pub(super) fn parse_version_req(
    dep_name: &str,
    raw: &str,
) -> Result<semver::VersionReq, ManifestError> {
    cabin_core::version_req::parse_lenient(raw).map_err(|source| {
        ManifestError::InvalidDependencyRequirement {
            name: dep_name.to_owned(),
            requirement: raw.to_owned(),
            source,
        }
    })
}
