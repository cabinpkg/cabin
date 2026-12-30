use std::path::{Path, PathBuf};

use cabin_core::{Dependency, FeatureEntry, PackageName};
use cabin_package::{StagedPackage, stage_with_project};
use cabin_registry_file::{
    RegistryPublishOutcome, RegistryPublishRequest, publish_to_registry, validate_publish,
};
use vstd::prelude::*;

use crate::error::PublishError;

/// Inputs to [`publish_to_file_registry`] and
/// [`dry_run_against_file_registry`].
#[derive(Debug, Clone)]
pub struct RegistryPublishWorkflow<'a> {
    pub manifest_path: &'a Path,
    pub registry_dir: &'a Path,
    /// Pre-resolved `Package` from the workspace
    /// loader. `cabin` populates this when publishing a member
    /// of a workspace so that any `dep = { workspace = true }`
    /// entry is substituted with its concrete requirement before
    /// the package metadata is written.  Standalone callers leave
    /// it as `None`.
    pub resolved_project: Option<cabin_core::Package>,
    /// The `[workspace.dependencies]` entries, for archive
    /// normalization.  Standalone callers pass the empty default.
    pub workspace_dependencies: cabin_core::WorkspaceDependencies,
    /// The `--new-revision` opt-in, threaded to the file-registry
    /// writer: allow changed bytes for an already-published version
    /// to land as a new packaging revision.
    pub new_revision: bool,
}

/// What [`publish_to_file_registry`] / its dry-run sibling decided
/// happened.  Carries everything the CLI needs to render a human or
/// JSON report.
// Four independent report facts happen to be booleans; collapsing
// them into state enums would obscure, not clarify, a plain report.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone)]
pub struct RegistryPublishReport {
    pub name: PackageName,
    pub version: semver::Version,
    pub registry_dir: PathBuf,
    pub package_index_path: PathBuf,
    pub artifact_path: PathBuf,
    pub checksum: cabin_core::Checksum,
    pub source_path: String,
    pub registry_modified: bool,
    pub registry_initialized: bool,
    pub dry_run: bool,
    /// The packaging-revision id the archive published under (the
    /// checksum's leading hex prefix).
    pub revision: String,
    /// Whether the publish was a byte-identical republication that
    /// mapped onto the already-recorded revision.
    pub no_op: bool,
    /// Non-rejecting standard-compatibility lint messages (PL2, PL3)
    /// the CLI prints to stderr; the publish proceeded regardless.
    /// Deterministically ordered (by target, then `c` before `c++`).
    pub warnings: Vec<String>,
}

/// Stage the package, then write the result into the file registry.
///
/// # Errors
/// Returns [`PublishError::Package`] when staging the package fails
/// (propagated from `stage_with_project`),
/// [`PublishError::BarePackageName`] or
/// [`PublishError::InvalidDependencyName`] for an unscoped package
/// name or registry dependency key,
/// [`PublishError::MissingLicense`] when the manifest declares no
/// license, [`PublishError::UpstreamOutsidePorts`] when a package
/// outside the `cabin-ports` scope declares `[package.upstream]`,
/// [`PublishError::UnusableFeatureEntry`] for a `[features]` entry that
/// names no usable dependency,
/// [`PublishError::StandardCompatibility`] when a PL1 lint rejects
/// the package, or [`PublishError::Registry`] when reading the PL3
/// baseline or the registry write fails - the latter propagated from
/// `publish_to_registry` (a respin without the opt-in, registry
/// config/index problems, or I/O).
pub fn publish_to_file_registry(
    workflow: RegistryPublishWorkflow<'_>,
) -> Result<RegistryPublishReport, PublishError> {
    run_workflow(workflow, false)
}

/// Stage the package and run every pre-write check against the file
/// registry without mutating it.  Returns a report whose
/// `registry_modified` flag is `false`.
///
/// # Errors
/// Returns the same errors as [`publish_to_file_registry`], except
/// that [`PublishError::Registry`] comes from reading the PL3
/// baseline or from `validate_publish` (a respin without the opt-in,
/// or registry config/index problems).
pub fn dry_run_against_file_registry(
    workflow: RegistryPublishWorkflow<'_>,
) -> Result<RegistryPublishReport, PublishError> {
    run_workflow(workflow, true)
}

fn run_workflow(
    workflow: RegistryPublishWorkflow<'_>,
    dry_run: bool,
) -> Result<RegistryPublishReport, PublishError> {
    let staged = stage_for_publish(
        workflow.manifest_path,
        workflow.resolved_project,
        None,
        &workflow.workspace_dependencies,
    )?;
    publish_staged_to_file_registry(
        staged,
        workflow.registry_dir,
        workflow.new_revision,
        dry_run,
    )
}

/// Stage the package at `manifest_path` the way every publish
/// workflow does, and hold the result to the publish gates: a scoped
/// name, scoped registry dependency keys, a license,
/// `[package.upstream]` only in the `cabin-ports` scope, a metadata
/// document within the registry's size limits, and `[features]` entries
/// that name usable dependencies.
/// `output_dir`, when given, stays out of the archive.  Nothing is
/// linted, and no registry is read or written, so the candidate can be
/// verified before either.
///
/// # Errors
/// Returns [`PublishError::Package`] when staging fails, and the
/// error of the first gate that refuses the package.
pub fn stage_for_publish(
    manifest_path: &Path,
    resolved_project: Option<cabin_core::Package>,
    output_dir: Option<&Path>,
    workspace_dependencies: &cabin_core::WorkspaceDependencies,
) -> Result<StagedPackage, PublishError> {
    let staged = stage_with_project(
        manifest_path,
        resolved_project,
        output_dir,
        workspace_dependencies,
    )?;
    require_scoped_name(&staged.name, manifest_path)?;
    require_scoped_dependency_names(&staged.metadata, manifest_path)?;
    require_license(&staged.metadata, manifest_path)?;
    require_upstream_in_ports_scope(&staged.name, &staged.metadata, manifest_path)?;
    require_metadata_limits(&staged.metadata, manifest_path)?;
    require_usable_feature_entries(&staged.package, manifest_path)?;
    Ok(staged)
}

/// Lint `staged` against the file registry at `registry_dir`, then
/// write it there; with `dry_run`, run every pre-write check and
/// leave the registry untouched.
///
/// # Errors
/// Returns [`PublishError::StandardCompatibility`] when a PL1 lint
/// rejects the package, or [`PublishError::Registry`] when reading the
/// PL3 baseline, the validation, or the write fails.
pub fn publish_staged_to_file_registry(
    staged: StagedPackage,
    registry_dir: &Path,
    new_revision: bool,
    dry_run: bool,
) -> Result<RegistryPublishReport, PublishError> {
    // Reject on a PL1 error before touching the registry; a passing
    // check returns the PL2/PL3 warnings to surface.
    let warnings = evaluate_lints(&staged, registry_dir)?;
    let request = RegistryPublishRequest {
        registry_dir,
        staged: &staged,
        new_revision,
    };
    let outcome = if dry_run {
        validate_publish(&request)
    } else {
        publish_to_registry(&request)
    }?;
    Ok(into_report(staged, outcome, dry_run, warnings))
}

/// Write `staged` into the scratch file registry at `registry_dir`
/// that publish verification reads the candidates of a batch from.
/// No lint runs: the scratch registry is a carrier, and what the
/// batch may publish is the real publish's to decide.
///
/// # Errors
/// Returns [`PublishError::Registry`] when the write fails.
pub fn write_candidate(staged: &StagedPackage, registry_dir: &Path) -> Result<(), PublishError> {
    publish_to_registry(&RegistryPublishRequest {
        registry_dir,
        staged,
        new_revision: true,
    })?;
    Ok(())
}

/// The publish gate for bare names: registry packages are always
/// `<scope>/<name>`, so every publish workflow (file, staging
/// dry-run, and the CLI's remote flow) rejects a bare name right
/// after staging - before any lint, registry, or network work - with
/// the manifest line to change.  Local staging via `cabin package`
/// stays ungated.
///
/// # Errors
/// Returns [`PublishError::BarePackageName`] when `name` has no
/// scope.
pub fn require_scoped_name(
    name: &cabin_core::PackageName,
    manifest_path: &Path,
) -> Result<(), PublishError> {
    if !name.is_scoped() {
        return Err(PublishError::BarePackageName {
            name: name.as_str().to_owned(),
            manifest_path: manifest_path.display().to_string(),
        });
    }
    Ok(())
}

/// The publish gate for the license, fired beside
/// [`require_scoped_name`] in every publish workflow: a published
/// package always declares `[package] license`, so its registry index
/// entry always carries one.  Local packages, and local staging via
/// `cabin package`, may omit it.
///
/// # Errors
/// Returns [`PublishError::MissingLicense`] when the staged metadata
/// carries no license.
pub fn require_license(
    metadata: &cabin_package::metadata::PackageMetadata,
    manifest_path: &Path,
) -> Result<(), PublishError> {
    if metadata.license.is_none() {
        return Err(PublishError::MissingLicense {
            manifest_path: manifest_path.display().to_string(),
        });
    }
    Ok(())
}

/// The hosted registry's cap on the metadata document it is sent
/// (`api/src/publish.rs` mirrors it).
pub const MAX_METADATA_BYTES: usize = 256 * 1024;

/// The hosted registry's cap on the keys of each dependency table
/// (`api/src/publish.rs` mirrors it).
pub const MAX_DEPENDENCIES: usize = 256;

/// The publish gate for the document's size, fired in
/// [`stage_for_publish`]: what a registry would refuse is refused
/// before anything is built or uploaded.
///
/// # Errors
/// Returns [`PublishError::TooManyDependencies`] or
/// [`PublishError::MetadataTooLarge`], or [`PublishError::Package`]
/// when the document cannot be rendered.
pub fn require_metadata_limits(
    metadata: &cabin_package::metadata::PackageMetadata,
    manifest_path: &Path,
) -> Result<(), PublishError> {
    for (table, count) in [
        ("dependencies", metadata.dependencies.len()),
        ("dev-dependencies", metadata.dev_dependencies.len()),
        ("build-dependencies", metadata.build_dependencies.len()),
    ] {
        if count > MAX_DEPENDENCIES {
            return Err(PublishError::TooManyDependencies {
                table,
                count,
                manifest_path: manifest_path.display().to_string(),
            });
        }
    }
    let bytes = cabin_package::metadata::render_canonical_json(metadata)?.len();
    if bytes > MAX_METADATA_BYTES {
        return Err(PublishError::MetadataTooLarge {
            bytes,
            manifest_path: manifest_path.display().to_string(),
        });
    }
    Ok(())
}

/// The publish gate for foundation ports, fired beside
/// [`require_scoped_name`] in every publish workflow: only a package of
/// the `cabin-ports` scope may declare `[package.upstream]`, which
/// publishes it as the recipe for the upstream archive it pins.  The
/// scope is matched whole.  This authorizes nothing: the hosted registry
/// holds the same rule against whoever uploads (`api/src/publish.rs`).
/// Local staging via `cabin package` stays ungated.
///
/// # Errors
/// Returns [`PublishError::UpstreamOutsidePorts`] when another package
/// declares the table.
pub fn require_upstream_in_ports_scope(
    name: &cabin_core::PackageName,
    metadata: &cabin_package::metadata::PackageMetadata,
    manifest_path: &Path,
) -> Result<(), PublishError> {
    if !name.upstream_permitted(metadata.upstream.is_some()) {
        return Err(PublishError::UpstreamOutsidePorts {
            name: name.as_str().to_owned(),
            manifest_path: manifest_path.display().to_string(),
        });
    }
    Ok(())
}

/// The publish gate for bare dependency keys, fired beside
/// [`require_scoped_name`] in every publish workflow: the staged
/// metadata's `dependencies`, `dev-dependencies`, and
/// `build-dependencies` maps key on scoped `<scope>/<name>` registry
/// names.  The keys come from validated `PackageName`s, so only the
/// scope can be missing.  Dev- and build-dependency keys denote
/// registry packages too (they resolve when building the package's
/// own tests, or its build script), so one grammar covers the maps.
/// The hosted registry
/// enforces the same rule server-side (`api/src/publish.rs`), so
/// failing here is the local, pre-network version of the same `400`.
///
/// # Errors
/// Returns [`PublishError::InvalidDependencyName`] naming the first
/// offending table and key.
pub fn require_scoped_dependency_names(
    metadata: &cabin_package::metadata::PackageMetadata,
    manifest_path: &Path,
) -> Result<(), PublishError> {
    let tables = [
        ("dependencies", &metadata.dependencies),
        ("dev-dependencies", &metadata.dev_dependencies),
        ("build-dependencies", &metadata.build_dependencies),
    ];
    for (table, entries) in tables {
        if let Some(name) = entries.keys().find(|name| !name.contains('/')) {
            return Err(PublishError::InvalidDependencyName {
                table,
                name: name.clone(),
                manifest_path: manifest_path.display().to_string(),
            });
        }
    }
    Ok(())
}

/// The publish gate for `[features]`, fired beside
/// [`require_scoped_name`] in every publish workflow: an entry that
/// names a dependency must name one that a build of the published
/// package can use, whether or not anything enables its feature.
/// Whether that dependency declares the feature the entry requests is
/// left to resolution.  Local builds and `cabin package` stay ungated.
///
/// Verus proves which declarations an entry can use ([`entry_fault`]).
/// It has no model of [`FeatureEntry::parse`], so
/// `staging_refuses_feature_entries_without_a_usable_dependency` covers
/// that every entry of every feature is judged, by what it spells.
fn require_usable_feature_entries(
    package: &cabin_core::Package,
    manifest_path: &Path,
) -> Result<(), PublishError> {
    for (feature, entries) in &package.features.features {
        for entry in entries {
            let (dependency, enables) = match FeatureEntry::parse(entry) {
                Ok(FeatureEntry::OptionalDep(name)) => (name, true),
                Ok(FeatureEntry::DepFeature { dep, .. }) => (dep, false),
                // Loading the manifest checked these.
                Ok(FeatureEntry::Local(_)) | Err(_) => continue,
            };
            let manifest = manifest_path.display();
            let problem = match entry_fault(&package.dependencies, &dependency, enables) {
                None => continue,
                Some(EntryFault::Undeclared) => format!(
                    "{manifest} declares no normal or build dependency `{dependency}` (a dev dependency does not count); declare `<scope>/<name>`, with `optional = true` for a `dep:` entry, and write the entry as `dep:<scope>/<name>` or `<scope>/<name>/<feature>`, or remove it"
                ),
                Some(EntryFault::NotOptional) => format!(
                    "{manifest} does not declare `{dependency}` as optional; make it optional with `optional = true`, or, if every build needs it, remove the entry"
                ),
            };
            return Err(PublishError::UnusableFeatureEntry {
                package: package.name.as_str().to_owned(),
                feature: feature.clone(),
                entry: entry.clone(),
                problem,
            });
        }
    }
    Ok(())
}

verus! {

/// Why no build of a published package can follow a `[features]` entry
/// that names a dependency.
enum EntryFault {
    Undeclared,
    /// Only a `dep:<name>` entry needs an optional dependency.
    NotOptional,
}

/// `dep` declares the dependency `name` for builds of the published
/// package, on some platform.  Those have no dev dependencies.
spec fn usable(dep: Dependency, name: Seq<char>) -> bool {
    dep.name.spelling() == name && !(dep.kind is Dev)
}

/// Judge a `[features]` entry that names the dependency `name`, and with
/// `enables` is spelled `dep:<name>`.  One normal or build declaration
/// that fits is enough, for whatever platform and whatever the others
/// say, as when a command enables the feature.
fn entry_fault(dependencies: &[Dependency], name: &str, enables: bool) -> (fault: Option<EntryFault>)
    ensures
        fault is None <==> exists|i: int|
            0 <= i < dependencies@.len() && usable(#[trigger] dependencies@[i], name@) && (enables
                ==> dependencies@[i].optional),
        fault == Some(EntryFault::Undeclared) <==> forall|i: int|
            0 <= i < dependencies@.len() ==> !usable(#[trigger] dependencies@[i], name@),
{
    let mut declared = false;
    for dep in deps: dependencies
        invariant
            declared <==> exists|i: int|
                0 <= i < deps.index() && usable(#[trigger] dependencies@[i], name@),
            forall|i: int|
                0 <= i < deps.index() && usable(#[trigger] dependencies@[i], name@) ==> enables
                    && !dependencies@[i].optional,
    {
        if dep.kind.is_resolved_by_default() && dep.name.as_str() == name {
            if dep.optional || !enables {
                return None;
            }
            declared = true;
        }
    }
    Some(if declared { EntryFault::NotOptional } else { EntryFault::Undeclared })
}

} // verus!

/// Run the standard-compatibility lints against a staged package and
/// the registry it is being published into: PL1/PL2 from the resolved
/// manifest and PL3 against the registry's existing versions (its
/// baseline).  Returns the warnings to surface, or a
/// [`PublishError::StandardCompatibility`] when a PL1 error rejects the
/// publish before any write.
fn evaluate_lints(
    staged: &StagedPackage,
    registry_dir: &Path,
) -> Result<Vec<String>, PublishError> {
    let published = cabin_registry_file::read_published_standards(registry_dir, &staged.name)?;
    staged_lint_warnings(staged, &published)
}

/// The publish-time standard-compatibility lints over a staged
/// package and a caller-supplied baseline of already-published
/// versions: PL1/PL2 from the resolved manifest, PL3 against the
/// baseline.  The file-registry path reads its baseline with
/// `cabin_registry_file::read_published_standards`; the experimental
/// remote publish path feeds the versions fetched from the
/// registry's package index document, so both flows run the
/// identical checks.
///
/// # Errors
/// Returns [`PublishError::StandardCompatibility`] when a PL1 error
/// rejects the publish before any write.
pub fn staged_lint_warnings(
    staged: &StagedPackage,
    published: &[(semver::Version, cabin_core::StandardsMetadata)],
) -> Result<Vec<String>, PublishError> {
    let mut findings = crate::lints::manifest_findings(&staged.package);
    findings.extend(crate::lints::patch_release_findings(
        &staged.version,
        &staged.metadata.standards,
        published,
    ));
    crate::lints::split(findings).map_err(PublishError::StandardCompatibility)
}

fn into_report(
    staged: StagedPackage,
    outcome: RegistryPublishOutcome,
    dry_run: bool,
    warnings: Vec<String>,
) -> RegistryPublishReport {
    RegistryPublishReport {
        name: staged.name,
        version: staged.version,
        registry_dir: outcome.registry_dir,
        package_index_path: outcome.package_index_path,
        artifact_path: outcome.artifact_path,
        checksum: outcome.checksum,
        source_path: outcome.source_path,
        registry_modified: outcome.registry_modified,
        registry_initialized: outcome.registry_initialized,
        dry_run,
        revision: outcome.revision,
        no_op: outcome.no_op,
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use std::assert_matches;

    #[test]
    fn registry_publish_writes_layout() {
        let dir = TempDir::new().unwrap();
        let manifest = dir.child("cabin.toml");
        manifest
            .write_str(
                r#"[package]
name = "fmtlib/fmt"
version = "10.2.1"
license = "MIT"
"#,
            )
            .unwrap();
        let registry = dir.child("registry");
        let report = publish_to_file_registry(RegistryPublishWorkflow {
            manifest_path: manifest.path(),
            registry_dir: registry.path(),
            resolved_project: None,
            workspace_dependencies: cabin_core::WorkspaceDependencies::new(),
            new_revision: false,
        })
        .unwrap();
        assert_eq!(report.name.as_str(), "fmtlib/fmt");
        assert_eq!(report.version.to_string(), "10.2.1");
        assert!(report.registry_modified);
        assert!(report.registry_initialized);
        assert!(!report.dry_run);
        assert!(report.package_index_path.is_file());
        assert!(report.artifact_path.is_file());
        assert_eq!(report.revision, report.checksum.revision_id());
        assert_eq!(
            report.source_path,
            format!(
                "../../archives/fmtlib/fmt/fmtlib-fmt-10.2.1-{}.zip",
                report.revision
            )
        );
    }

    #[test]
    fn dry_run_against_registry_does_not_mutate() {
        let dir = TempDir::new().unwrap();
        let manifest = dir.child("cabin.toml");
        manifest
            .write_str(
                r#"[package]
name = "fmtlib/fmt"
version = "10.2.1"
license = "MIT"
"#,
            )
            .unwrap();
        let registry = dir.child("registry");
        let report = dry_run_against_file_registry(RegistryPublishWorkflow {
            manifest_path: manifest.path(),
            registry_dir: registry.path(),
            resolved_project: None,
            workspace_dependencies: cabin_core::WorkspaceDependencies::new(),
            new_revision: false,
        })
        .unwrap();
        assert!(!report.registry_modified);
        assert!(report.dry_run);
        // Dry-run does not initialize on disk.
        registry
            .child("config.json")
            .assert(predicates::path::missing());
    }

    /// Both file-registry workflows fire the bare-name gate right
    /// after staging: no lint runs and no registry is initialized.
    #[test]
    fn file_registry_workflows_reject_bare_names() {
        let dir = TempDir::new().unwrap();
        let manifest = dir.child("cabin.toml");
        manifest
            .write_str(
                r#"[package]
name = "fmt"
version = "10.2.1"
"#,
            )
            .unwrap();
        let registry = dir.child("registry");
        let workflow = || RegistryPublishWorkflow {
            manifest_path: manifest.path(),
            registry_dir: registry.path(),
            resolved_project: None,
            workspace_dependencies: cabin_core::WorkspaceDependencies::new(),
            new_revision: false,
        };
        let err = publish_to_file_registry(workflow()).unwrap_err();
        assert_matches!(err, PublishError::BarePackageName { .. });
        let err = dry_run_against_file_registry(workflow()).unwrap_err();
        assert_matches!(err, PublishError::BarePackageName { .. });
        registry
            .child("config.json")
            .assert(predicates::path::missing());
    }

    /// Both file-registry workflows refuse a package that declares no
    /// license, naming the manifest to edit.
    #[test]
    fn file_registry_workflows_reject_a_package_without_a_license() {
        let dir = TempDir::new().unwrap();
        let manifest = dir.child("cabin.toml");
        manifest
            .write_str(
                r#"[package]
name = "fmtlib/fmt"
version = "10.2.1"
"#,
            )
            .unwrap();
        let registry = dir.child("registry");
        let workflow = || RegistryPublishWorkflow {
            manifest_path: manifest.path(),
            registry_dir: registry.path(),
            resolved_project: None,
            workspace_dependencies: cabin_core::WorkspaceDependencies::new(),
            new_revision: false,
        };
        let err = publish_to_file_registry(workflow()).unwrap_err();
        assert_matches!(err, PublishError::MissingLicense { .. });
        assert!(
            err.to_string()
                .contains(&manifest.path().display().to_string()),
            "diagnostic must name the manifest, got: {err}"
        );
        let err = dry_run_against_file_registry(workflow()).unwrap_err();
        assert_matches!(err, PublishError::MissingLicense { .. });
        registry
            .child("config.json")
            .assert(predicates::path::missing());
    }

    /// Staging refuses a document over the registry's size limits.
    #[test]
    fn staging_refuses_metadata_over_the_registry_limits() {
        let dir = TempDir::new().unwrap();
        let manifest = dir.child("cabin.toml");
        let stage = |tables: &str| {
            manifest
                .write_str(&format!(
                    "[package]\nname = \"acme/demo\"\nversion = \"1.0.0\"\nlicense = \"MIT\"\n{tables}"
                ))
                .unwrap();
            let workspace = cabin_core::WorkspaceDependencies::new();
            stage_for_publish(manifest.path(), None, None, &workspace)
        };
        let lines: Vec<String> = (0..=MAX_DEPENDENCIES)
            .map(|i| format!("\"acme/p{i}\" = \"1\"\n"))
            .collect();
        let dependencies = lines.concat();
        assert_matches!(
            stage(&format!("[dependencies]\n{dependencies}")),
            Err(PublishError::TooManyDependencies { .. })
        );
        let feature = "f".repeat(MAX_METADATA_BYTES);
        assert_matches!(
            stage(&format!("[features]\n{feature} = []\n")),
            Err(PublishError::MetadataTooLarge { .. })
        );
    }

    /// An entry of any feature is refused unless a normal or build
    /// dependency fits it, on whatever platform and whatever the other
    /// declarations of that name say.
    /// Nothing enables the feature with the entry under test.  The
    /// entries that fit, around it and in the features before and after
    /// its own, must not hide it.
    #[test]
    fn staging_refuses_feature_entries_without_a_usable_dependency() {
        let dir = TempDir::new().unwrap();
        let manifest = dir.child("cabin.toml");
        let refusal = |entry: &str, dependencies: &str| {
            manifest
                .write_str(&format!(
                    r#"[package]
name = "acme/demo"
version = "1.0.0"
license = "MIT"

[features]
default = ["plain"]
extra = ["plain", "acme/ok/fast"]
later = ["acme/ok/fast", "{entry}", "plain"]
plain = ["acme/ok/fast"]

[target.'cfg(os = "linux")'.dependencies]
"acme/ok" = "1"

{dependencies}"#
                ))
                .unwrap();
            let workspace = cabin_core::WorkspaceDependencies::new();
            match stage_for_publish(manifest.path(), None, None, &workspace) {
                Ok(_) => None,
                Err(PublishError::UnusableFeatureEntry {
                    package,
                    feature,
                    entry: named,
                    problem,
                }) => {
                    assert_eq!(
                        [&*package, &*feature, &*named],
                        ["acme/demo", "later", entry]
                    );
                    Some(problem)
                }
                Err(err) => panic!("{entry} with {dependencies}: {err}"),
            }
        };
        let required = r#""acme/lib" = "1""#;
        let optional = r#""acme/lib" = { version = "1", optional = true }"#;
        let windows = "target.'cfg(os = \"windows\")'";
        let normal = format!("[dependencies]\n{required}");
        let normal_optional = format!("[dependencies]\n{optional}");
        let build = format!("[build-dependencies]\n{required}");
        let dev = format!("[dev-dependencies]\n{required}");

        let undeclared = "declares no normal or build dependency `acme/lib`";
        let not_optional = "does not declare `acme/lib` as optional";
        for (entry, dependencies, expected) in [
            ("dep:acme/lib", "", undeclared),
            ("acme/lib/json", "", undeclared),
            ("dep:acme/lib", &dev, undeclared),
            ("acme/lib/json", &dev, undeclared),
            // This is the feature `lib` of a dependency `acme`.
            ("acme/lib", &normal, "build dependency `acme`"),
            ("dep:acme/lib", &normal, not_optional),
            ("dep:acme/lib", &build, not_optional),
        ] {
            let problem = refusal(entry, dependencies);
            assert!(
                problem.as_ref().is_some_and(|it| it.contains(expected)),
                "{entry} with {dependencies}: {problem:?}"
            );
        }
        for (entry, dependencies) in [
            ("acme/lib/json", &normal),
            ("acme/lib/json", &build),
            ("dep:acme/lib", &normal_optional),
            ("acme/lib/json", &normal_optional),
            (
                "dep:acme/lib",
                &format!("[{windows}.dependencies]\n{optional}"),
            ),
            // One optional declaration is enough, beside a required one
            // for another platform and of another kind.
            (
                "dep:acme/lib",
                &format!("[{windows}.dependencies]\n{required}\n[build-dependencies]\n{optional}"),
            ),
            (
                "dep:acme/lib",
                &format!("[{windows}.dependencies]\n{optional}\n[build-dependencies]\n{required}"),
            ),
        ] {
            assert_eq!(
                refusal(entry, dependencies),
                None,
                "{entry} with {dependencies}"
            );
        }
    }

    /// The registry dependency maps key on canonical scoped names:
    /// both file workflows reject a bare key in every dependency
    /// table alike.
    #[test]
    fn file_registry_workflows_reject_non_canonical_dependency_names() {
        let dir = TempDir::new().unwrap();
        let registry = dir.child("registry");
        let manifest = dir.child("cabin.toml");
        let workflow = |manifest_body: &str| {
            manifest.write_str(manifest_body).unwrap();
            RegistryPublishWorkflow {
                manifest_path: manifest.path(),
                registry_dir: registry.path(),
                resolved_project: None,
                workspace_dependencies: cabin_core::WorkspaceDependencies::new(),
                new_revision: false,
            }
        };
        let body = r#"[package]
name = "fmtlib/fmt"
version = "10.2.1"
license = "MIT"
[dependencies]
zlib = "^1.3"
"#;
        let err = publish_to_file_registry(workflow(body)).unwrap_err();
        assert_matches!(
            &err,
            PublishError::InvalidDependencyName { table, name, .. }
                if *table == "dependencies" && name == "zlib",
            "err: {err}"
        );
        let err = dry_run_against_file_registry(workflow(body)).unwrap_err();
        assert_matches!(err, PublishError::InvalidDependencyName { .. });
        for table in ["dev-dependencies", "build-dependencies"] {
            let err = publish_to_file_registry(workflow(&format!(
                r#"[package]
name = "fmtlib/fmt"
version = "10.2.1"
license = "MIT"
[{table}]
catch2 = "^3"
"#
            )))
            .unwrap_err();
            assert_matches!(
                &err,
                PublishError::InvalidDependencyName { table: found, .. } if *found == table,
                "err: {err}"
            );
        }
        registry
            .child("config.json")
            .assert(predicates::path::missing());

        // A scoped registry dependency publishes fine.
        let report = publish_to_file_registry(workflow(
            r#"[package]
name = "fmtlib/fmt"
version = "10.2.1"
license = "MIT"
[dependencies]
"madler/zlib" = "^1.3"
"#,
        ))
        .unwrap();
        assert!(report.registry_modified);
    }
}
