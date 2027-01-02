use std::collections::BTreeMap;
use std::path::Path;

use cabin_core::{Dependency, FeatureEntry, PackageName};
use cabin_package::metadata::{PackageDependencyEntry, PackageMetadata};
use cabin_package::{StagedPackage, stage_with_project};
use cabin_registry_file::{
    RegistryPublishOutcome, RegistryPublishRequest, publish_to_registry, validate_publish,
};
use vstd::prelude::*;

use crate::error::PublishError;

/// What [`publish_staged_to_file_registry`] decided happened.
/// Carries everything the CLI needs to render a human or
/// JSON report.
#[derive(Debug, Clone)]
pub struct RegistryPublishReport {
    pub name: PackageName,
    pub version: semver::Version,
    pub dry_run: bool,
    pub outcome: RegistryPublishOutcome,
    /// Non-rejecting standard-compatibility lint messages (PL2, PL3)
    /// the CLI prints to stderr; the publish proceeded regardless.
    /// Deterministically ordered (by target, then `c` before `c++`).
    pub warnings: Vec<String>,
}

/// Stage the package at `manifest_path`, which no workspace resolves,
/// then write the result into the file registry.
///
/// # Errors
/// Returns the errors of [`stage_for_publish`] and
/// [`publish_staged_to_file_registry`]; the latter refuses to add a
/// revision to a published version.
pub fn publish_to_file_registry(
    manifest_path: &Path,
    registry_dir: &Path,
) -> Result<RegistryPublishReport, PublishError> {
    let workspace = cabin_core::WorkspaceDependencies::new();
    let staged = stage_for_publish(manifest_path, None, None, &workspace)?;
    publish_staged_to_file_registry(staged, registry_dir, false, false)
}

/// Stage the package at `manifest_path` and hold the result to the
/// publish gates, in this order: a scoped name, scoped registry
/// dependency keys, a license, `[package.upstream]` only in the
/// `cabin-ports` scope, a metadata document within the registry's size
/// limits, and `[features]` entries that name usable dependencies.
///
/// Every publish workflow stages here: to a file registry, to a remote
/// one, and `--dry-run`.  `cabin package` does not, so a package for
/// local use may break these rules.
///
/// `output_dir`, when given, stays out of the archive, except that a
/// recipe holds every patch it declares, one below `output_dir`
/// included.  Nothing is linted, and no registry is read or written, so
/// the candidate can be verified before either.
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
    Ok(RegistryPublishReport {
        name: staged.name,
        version: staged.version,
        dry_run,
        outcome,
        warnings,
    })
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

/// Cabin publishes only packages named `<scope>/<name>`.
fn require_scoped_name(name: &PackageName, manifest_path: &Path) -> Result<(), PublishError> {
    if !name.is_scoped() {
        return Err(PublishError::BarePackageName {
            name: name.as_str().to_owned(),
            manifest_path: manifest_path.display().to_string(),
        });
    }
    Ok(())
}

/// A published package always declares `[package] license`, so its
/// registry index entry always carries one.
fn require_license(metadata: &PackageMetadata, manifest_path: &Path) -> Result<(), PublishError> {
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

/// The dependency tables of `metadata`, each with its name in a
/// manifest.
fn dependency_tables(
    metadata: &PackageMetadata,
) -> [(&'static str, &BTreeMap<String, PackageDependencyEntry>); 3] {
    [
        ("dependencies", &metadata.dependencies),
        ("dev-dependencies", &metadata.dev_dependencies),
        ("build-dependencies", &metadata.build_dependencies),
    ]
}

/// A document that a registry would refuse for its size is refused
/// before anything is built or uploaded.
fn require_metadata_limits(
    metadata: &PackageMetadata,
    manifest_path: &Path,
) -> Result<(), PublishError> {
    for (table, entries) in dependency_tables(metadata) {
        let count = entries.len();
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

/// Only a package of the `cabin-ports` scope may declare
/// `[package.upstream]`, which publishes it as the recipe for the
/// upstream archive it pins.  The scope is matched whole.  This
/// authorizes nothing: the hosted registry holds the same rule against
/// whoever uploads (`api/src/publish.rs`).
fn require_upstream_in_ports_scope(
    name: &PackageName,
    metadata: &PackageMetadata,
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

/// Cabin publishes only packages whose dependency tables all key on
/// `<scope>/<name>`: dev and build dependencies are registry packages
/// too, which resolve when building the package's own tests, or its
/// build script.  The keys come from validated `PackageName`s, so only
/// the scope can be missing.  The hosted registry refuses a key without
/// one too (`api/src/publish.rs`).
fn require_scoped_dependency_names(
    metadata: &PackageMetadata,
    manifest_path: &Path,
) -> Result<(), PublishError> {
    for (table, entries) in dependency_tables(metadata) {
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

/// An entry of `[features]` that names a dependency must be one that a
/// build of the published package can follow ([`EntryFault`] has the
/// reasons against it), whether or not anything enables its feature.
/// Whether that dependency declares the feature the entry requests is
/// left to resolution.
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
/// baseline; the warnings are ordered by target name, C before C++.
/// The file-registry path reads its baseline with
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
    // `c` sorts before `c++`.
    //
    // Outside Verus, which has no order for strings: the specification of
    // `slice::sort_by` needs a proof that the order is total.
    // `warnings_are_listed_by_target_then_c_before_cxx` covers it.
    findings.sort_by(|a, b| (&a.target, a.language).cmp(&(&b.target, b.language)));
    crate::lints::split(findings).map_err(PublishError::StandardCompatibility)
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use std::assert_matches;

    const UPSTREAM: &str = r#"[package.upstream]
url = "https://upstream.invalid/lib-1.0.tar.gz"
checksum = "sha256:9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23"
format = "tar.gz"
"#;

    /// Stage a package of this `cabin.toml` alone for a publish.
    fn stage(manifest: &str) -> Result<StagedPackage, PublishError> {
        let dir = TempDir::new().unwrap();
        let path = dir.child("cabin.toml");
        path.write_str(manifest).unwrap();
        let workspace = cabin_core::WorkspaceDependencies::new();
        stage_for_publish(path.path(), None, None, &workspace)
    }

    /// One dependency more than a table may hold.
    fn too_many_dependencies() -> String {
        let lines: Vec<String> = (0..=MAX_DEPENDENCIES)
            .map(|i| format!("\"acme/p{i}\" = \"1\"\n"))
            .collect();
        lines.concat()
    }

    /// [`publish_to_file_registry`] without the write.
    fn dry_run_against_file_registry(
        manifest: &Path,
        registry: &Path,
    ) -> Result<RegistryPublishReport, PublishError> {
        let workspace = cabin_core::WorkspaceDependencies::new();
        let staged = stage_for_publish(manifest, None, None, &workspace)?;
        publish_staged_to_file_registry(staged, registry, false, true)
    }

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

[dependencies]
"madler/zlib" = "^1.3"
"#,
            )
            .unwrap();
        let registry = dir.child("registry");
        let report = publish_to_file_registry(manifest.path(), registry.path()).unwrap();
        assert_eq!(report.name.as_str(), "fmtlib/fmt");
        assert_eq!(report.version.to_string(), "10.2.1");
        assert!(!report.dry_run);
        assert!(report.outcome.registry_modified);
        assert!(report.outcome.package_index_path.is_file());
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
        let report = dry_run_against_file_registry(manifest.path(), registry.path()).unwrap();
        assert!(!report.outcome.registry_modified);
        assert!(report.dry_run);
        // Dry-run does not initialize on disk.
        registry
            .child("config.json")
            .assert(predicates::path::missing());
    }

    /// The undeclared interfaces are found before the narrowed ones.  Each
    /// target has one of both, in another language than the other target.
    #[test]
    fn warnings_are_listed_by_target_then_c_before_cxx() {
        let dir = TempDir::new().unwrap();
        let manifest = dir.child("package/cabin.toml");
        let registry = dir.child("registry");
        let publish = |version: &str, year: &str| {
            manifest
                .write_str(&format!(
                    r#"[package]
name = "acme/demo"
version = "{version}"
license = "MIT"

[target.first]
type = "header-only"
c-standard = "c17"
cxx-standard = "c++17"
interface-c-standard = "c{year}"

[target.second]
type = "header-only"
c-standard = "c17"
cxx-standard = "c++17"
interface-cxx-standard = "c++{year}"
"#
                ))
                .unwrap();
            publish_to_file_registry(manifest.path(), registry.path())
                .unwrap()
                .warnings
        };
        publish("1.0.0", "11");
        let warnings = publish("1.0.1", "17");
        let expected = [
            ("first", "c11"),
            ("first", "`interface-cxx-standard`"),
            ("second", "`interface-c-standard`"),
            ("second", "c++11"),
        ];
        assert_eq!(warnings.len(), expected.len(), "{warnings:#?}");
        for (warning, (target, about)) in warnings.iter().zip(expected) {
            assert!(
                warning.contains(target) && warning.contains(about),
                "{warnings:#?}"
            );
        }
    }

    /// Every local workflow refuses before it writes, and the message shows
    /// what to change.
    #[test]
    fn a_refused_package_leaves_no_file_behind() {
        let dir = TempDir::new().unwrap();
        let manifest = dir.child("cabin.toml");
        let registry = dir.child("registry");
        let dist = dir.child("dist");
        dir.child("LICENSE").write_str("Custom terms").unwrap();
        for (package, expected) in [
            (
                "name = \"fmt\"",
                &["name = \"fmt\"", "name = \"<scope>/fmt\""][..],
            ),
            ("name = \"fmtlib/fmt\"", &["must declare a license"]),
            (
                "name = \"fmtlib/fmt\"\nlicense-file = \"LICENSE\"",
                &["must declare a license"],
            ),
            (
                r#"name = "fmtlib/fmt"
license = "MIT"
[dependencies]
zlib = "^1.3""#,
                &["`zlib` in [dependencies]"],
            ),
            (
                r#"name = "fmtlib/fmt"
license = "MIT"
[dev-dependencies]
catch2 = "^3""#,
                &["`catch2` in [dev-dependencies]"],
            ),
            (
                r#"name = "fmtlib/fmt"
license = "MIT"
[build-dependencies]
catch2 = "^3""#,
                &["`catch2` in [build-dependencies]"],
            ),
            (
                &format!("name = \"fmtlib/fmt\"\nlicense = \"MIT\"\n{UPSTREAM}"),
                &["`fmtlib/fmt`", "declares `[package.upstream]`"],
            ),
        ] {
            manifest
                .write_str(&format!("[package]\nversion = \"10.2.1\"\n{package}\n"))
                .unwrap();
            let workspace = cabin_core::WorkspaceDependencies::new();
            for refused in [
                publish_to_file_registry(manifest.path(), registry.path()).unwrap_err(),
                dry_run_against_file_registry(manifest.path(), registry.path()).unwrap_err(),
                stage_for_publish(manifest.path(), None, Some(dist.path()), &workspace)
                    .and_then(|staged| crate::write_dry_run(&staged, dist.path()))
                    .unwrap_err(),
            ] {
                let message = refused.to_string();
                for part in expected {
                    assert!(message.contains(part), "{message}");
                }
            }
            registry.assert(predicates::path::missing());
            dist.assert(predicates::path::missing());
        }
    }

    /// A package that breaks every rule is refused for the first one,
    /// and, with that repaired, for the next.
    #[test]
    fn the_gates_refuse_in_a_fixed_order() {
        let many = too_many_dependencies();
        let mut manifest = format!(
            r#"[package]
name = "demo"
version = "1.0.0"
{UPSTREAM}
[features]
extra = ["dep:acme/missing"]

[dependencies]
zlib = "1"
{many}"#
        );
        let mut refusals = Vec::new();
        for (broken, repaired) in [
            ("name = \"demo\"\n", "name = \"acme/demo\"\n"),
            ("zlib = \"1\"\n", ""),
            (UPSTREAM, &format!("license = \"MIT\"\n{UPSTREAM}")),
            (UPSTREAM, ""),
            (&many, ""),
            ("\"dep:acme/missing\"", ""),
        ] {
            refusals.push(stage(&manifest).unwrap_err());
            manifest = manifest.replace(broken, repaired);
        }
        assert_matches!(
            &refusals[..],
            [
                PublishError::BarePackageName { .. },
                PublishError::InvalidDependencyName { .. },
                PublishError::MissingLicense { .. },
                PublishError::UpstreamOutsidePorts { .. },
                PublishError::TooManyDependencies { .. },
                PublishError::UnusableFeatureEntry { .. },
            ]
        );
        stage(&manifest).unwrap();
    }

    /// `license-file` does not stand in for `license`, and the message
    /// names the manifest to edit.
    #[test]
    fn staging_refuses_a_package_without_a_license() {
        let dir = TempDir::new().unwrap();
        dir.child("LICENSE").write_str("Custom terms").unwrap();
        let manifest = dir.child("cabin.toml");
        for license_file in ["", "license-file = \"LICENSE\"\n"] {
            manifest
                .write_str(&format!(
                    r#"[package]
name = "fmtlib/fmt"
version = "10.2.1"
{license_file}"#
                ))
                .unwrap();
            let workspace = cabin_core::WorkspaceDependencies::new();
            let err = stage_for_publish(manifest.path(), None, None, &workspace).unwrap_err();
            assert_matches!(err, PublishError::MissingLicense { .. });
            assert!(
                err.to_string()
                    .contains(&manifest.path().display().to_string()),
                "{err}"
            );
        }
    }

    /// Only a `cabin-ports` package may declare upstream, and it need
    /// not; the scope is matched whole.
    #[test]
    fn staging_holds_upstream_to_the_ports_scope() {
        let run = |name: &str, upstream: &str| {
            stage(&format!(
                r#"[package]
name = "{name}"
version = "1.0.0"
license = "MIT"
{upstream}"#
            ))
            .map(|staged| staged.name.as_str().to_owned())
        };
        assert_eq!(run("cabin-ports/lib", UPSTREAM).unwrap(), "cabin-ports/lib");
        for name in ["cabin-ports/lib", "fmtlib/lib"] {
            assert_eq!(run(name, "").unwrap(), name);
        }
        for name in ["fmtlib/lib", "cabin-ports-extra/lib"] {
            let err = run(name, UPSTREAM).unwrap_err();
            assert_matches!(
                &err,
                PublishError::UpstreamOutsidePorts { name: refused, .. } if refused == name
            );
        }
    }

    /// Staging refuses a document over the registry's size limits.
    #[test]
    fn staging_refuses_metadata_over_the_registry_limits() {
        assert_matches!(
            staged_with(&format!("[dependencies]\n{}", too_many_dependencies())),
            Err(PublishError::TooManyDependencies { .. })
        );
        let feature = "f".repeat(MAX_METADATA_BYTES);
        assert_matches!(
            staged_with(&format!("[features]\n{feature} = []\n")),
            Err(PublishError::MetadataTooLarge { .. })
        );
    }

    /// A package with `tables`, staged from its manifest.
    fn staged_with(tables: &str) -> Result<StagedPackage, PublishError> {
        stage(&format!(
            "[package]\nname = \"acme/demo\"\nversion = \"1.0.0\"\nlicense = \"MIT\"\n{tables}"
        ))
    }

    #[test]
    fn each_dependency_table_may_hold_as_many_as_a_registry_takes() {
        let table = |name: &str, count: usize| {
            let lines = (0..count).map(|i| format!("\"acme/{name}-{i}\" = \"1\"\n"));
            format!("[{name}]\n{}", lines.collect::<String>())
        };
        let names = ["dependencies", "dev-dependencies", "build-dependencies"];
        let full = names.map(|name| table(name, 256));
        staged_with(&full.concat()).unwrap();
        for (over, name) in names.into_iter().enumerate() {
            let mut tables = full.clone();
            tables[over] = table(name, 257);
            match staged_with(&tables.concat()) {
                Err(PublishError::TooManyDependencies { table, count, .. }) => {
                    assert_eq!((table, count), (name, 257));
                }
                other => panic!("{name}: {other:?}"),
            }
        }
    }

    /// The registry counts the bytes that it receives, so a letter of two
    /// bytes counts twice.
    #[test]
    fn the_document_may_have_as_many_bytes_as_a_registry_takes() {
        let with_feature = |length: usize| {
            let (text, feature) = ("\u{e9}".repeat(100), "f".repeat(length));
            staged_with(&format!(
                "description = \"{text}\"\n[features]\n{feature} = []\n"
            ))
        };
        let document = |staged: StagedPackage| {
            cabin_package::metadata::render_canonical_json(&staged.metadata).unwrap()
        };
        let most = 256 * 1024;
        let longest = most - (document(with_feature(1).unwrap()).len() - 1);
        assert_eq!(document(with_feature(longest).unwrap()).len(), most);
        match with_feature(longest + 1) {
            Err(PublishError::MetadataTooLarge { bytes, .. }) => {
                assert_eq!(bytes, most + 1);
            }
            other => panic!("{other:?}"),
        }
    }

    /// An entry of any feature is refused unless a normal or build
    /// dependency fits it, on whatever platform and whatever the other
    /// declarations of that name say.
    /// Nothing enables the feature with the entry under test.  The
    /// entries that fit, around it and in the features before and after
    /// its own, must not hide it.
    #[test]
    fn staging_refuses_feature_entries_without_a_usable_dependency() {
        let refusal = |entry: &str, dependencies: &str| {
            let staged = stage(&format!(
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
            ));
            match staged {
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

    /// Every dependency table must key on canonical scoped names, and the
    /// first table that does not is named.
    #[test]
    fn staging_refuses_non_canonical_dependency_names() {
        let mut tables = String::new();
        for table in ["build-dependencies", "dev-dependencies", "dependencies"] {
            tables = format!("[{table}]\nzlib = \"^1.3\"\n{tables}");
            let err = stage(&format!(
                r#"[package]
name = "fmtlib/fmt"
version = "10.2.1"
license = "MIT"
{tables}"#
            ))
            .unwrap_err();
            assert_matches!(
                &err,
                PublishError::InvalidDependencyName { table: found, name, .. }
                    if *found == table && name == "zlib",
                "err: {err}"
            );
        }
    }
}
