use std::collections::BTreeMap;

use cabin_core::{
    CompilerWrapperRequest, Condition, Dependency, DependencyKind, DependencySource, Features,
    LanguageStandardSettings, Package, ProfileDefinition, ProfileName, ProfileSettings,
    StandardsMetadata, ToolchainSettings,
};
use serde::Serialize;

use crate::error::PackageError;

/// Schema version emitted by [`canonical_metadata`].  Bumping this
/// requires a coordinated change to package-index readers and the
/// file-registry writer.
pub const PACKAGE_METADATA_SCHEMA: u32 = 1;

/// Canonical per-version metadata document.  Mirrors what a
/// file-registry insertion path writes into a `<package>.json`
/// version entry, and what `dist/` contains during a publish
/// dry-run.
///
/// Fields serialize in declaration order, so the declaration order is
/// the on-disk JSON key order.  Optional fields are omitted when
/// empty, so a document that does not use a field stays byte-identical
/// to one written before the field existed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PackageMetadata {
    pub schema: u32,
    pub name: String,
    pub version: String,
    /// Normal-kind versioned registry dependencies from
    /// `[dependencies]`, keyed by name; see [`PackageDependencyEntry`]
    /// for the entry shape.  Packaging rejects path / workspace deps.
    pub dependencies: BTreeMap<String, PackageDependencyEntry>,
    /// Versioned `[dev-dependencies]`.  Omitted when empty.
    #[serde(
        rename = "dev-dependencies",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub dev_dependencies: BTreeMap<String, PackageDependencyEntry>,
    /// Versioned `[build-dependencies]`.  Omitted when empty.
    #[serde(
        rename = "build-dependencies",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub build_dependencies: BTreeMap<String, PackageDependencyEntry>,
    /// Declared `[features]`.  Omitted when the package has none.
    #[serde(skip_serializing_if = "is_empty_features")]
    pub features: Features,
    /// Manifest-declared `[profile.<name>]` tables.  They apply to a
    /// build whose root is the package, and have no effect in a
    /// dependency.  Omitted when empty.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<ProfileName, ProfileDefinition>,
    /// Manifest-declared `[toolchain]` plus any
    /// `[target.'cfg(...)'.toolchain]` tables.  Preserved so a
    /// consumer who rebuilds from source can see what tools the
    /// package author requested.  Environment- or CLI-derived
    /// selections are not written here.  Omitted when the manifest
    /// declares no toolchain table.
    #[serde(skip_serializing_if = "ToolchainSettings::is_empty")]
    pub toolchain: ToolchainSettings,
    /// Manifest-declared `[profile]` plus any general
    /// `[target.'cfg(...)'.profile]` and named
    /// `[target.'cfg(...)'.profile.<name>]` tables.  Preserved so a consumer can
    /// reproduce the package author's defines / include directories / extra
    /// args.  Omitted when empty.
    ///
    /// When this metadata describes a registry dependency, the
    /// consumer drops the raw `cflags` / `cxxflags` / `ldflags`
    /// arrays during flag resolution (they are honored only for
    /// local packages); `defines` / `include_dirs` are still applied.
    #[serde(skip_serializing_if = "ProfileSettings::is_empty")]
    pub build: ProfileSettings,
    /// Manifest-declared `[build] compiler-wrapper`. Omitted when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compiler_wrapper: Option<CompilerWrapperRequest>,
    /// Manifest-declared `[package]`-level `c-standard` /
    /// `cxx-standard` / `interface-c-standard` /
    /// `interface-cxx-standard` fields.  Preserved round-trip only;
    /// the resolver reads the typed `standards` table below instead.
    /// pkg-config-style local build state never lands here.  Omitted
    /// when the manifest declares none.
    #[serde(skip_serializing_if = "LanguageStandardSettings::is_empty")]
    pub language: LanguageStandardSettings,
    /// Declared per-target standard-compatibility table (D9
    /// `ReqOf`, header-only inference applied), mirroring the index
    /// entry's `standards` field so file-registry publish can splice
    /// it in without re-deriving.  Omitted when the package has no
    /// library-like targets (absence = unconstrained).  See
    /// [`cabin_core::StandardsMetadata`] and
    /// `docs/package-index.md`.
    #[serde(skip_serializing_if = "StandardsMetadata::is_empty")]
    pub standards: StandardsMetadata,
    /// Declared per-target native-library identity claims
    /// (`[target.<name>] links = "z"`), keyed by target name, so the
    /// post-resolution uniqueness check can read a version's claims
    /// from the index without downloading its archive.  Only
    /// `library` and `shared-library` targets may claim (manifest
    /// validation), so keys are a subset of the `standards` table's
    /// rows.  Omitted when
    /// no target declares one (absence = no claims).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub links: BTreeMap<String, String>,
    /// Manifest-declared `[package.upstream]` provenance (the URL in
    /// its normalized `url`-crate serialization): the archive the
    /// package's recipe is rebuilt from.  Omitted when the manifest
    /// declares none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream: Option<cabin_core::UpstreamProvenance>,
    /// Manifest-declared `[package] license` SPDX expression, exactly
    /// as written, so registry consumers can read a version's
    /// declared license without downloading its archive.
    ///
    /// Omitted when the manifest declares none, which only local
    /// staging (`cabin package`) allows: every publish workflow
    /// refuses a package without one (`cabin_publish::stage_for_publish`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license: Option<cabin_core::LicenseExpression>,
    #[serde(flatten)]
    pub display: cabin_core::PackageDisplay,
    /// The build script in the archive's root, `build.c` or
    /// `build.cpp`.  A build runs the script of a registry package
    /// only when the package's index entry carries this key.  Omitted
    /// when the archive holds none.
    #[serde(rename = "build-script", skip_serializing_if = "Option::is_none")]
    pub build_script: Option<&'static str>,
    pub yanked: bool,
    pub checksum: cabin_core::Checksum,
    pub source: SourceMetadata,
}

/// On-disk shape of one Cabin package dependency entry inside
/// `dependencies` / `dev-dependencies` / `build-dependencies` of the
/// canonical metadata document.
///
/// The simplest case - a bare version requirement with no
/// optional / features / default-features / target overrides -
/// serializes as a string, and has to keep doing so: the registry
/// verifier derives the document again and compares it with the stored
/// one.  Anything that needs the richer fields serializes as a table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum PackageDependencyEntry {
    Bare(String),
    Rich(PackageDependencyTable),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PackageDependencyTable {
    pub version: String,
    /// Whether this dependency is optional (only included when
    /// enabled by a feature).  Omitted when `false`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    /// Per-edge feature requests.  Omitted when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
    /// Whether this edge requests the dependency's `default`
    /// feature.  Defaults to `true`; the field is omitted when
    /// `true` so the on-disk shape stays compact.
    #[serde(rename = "default-features", skip_serializing_if = "is_true")]
    pub default_features: bool,
    /// Canonical inner-expression form of an optional `cfg(...)`
    /// predicate (e.g. `os = "linux"`).  Serialized through
    /// `Condition`'s string serde.  Omitted when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<Condition>,
}

// `serde(skip_serializing_if = "...")` calls the predicate with a
// reference to the field, so it must take `&bool` even though a
// `bool` is cheap to copy.
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_true(value: &bool) -> bool {
    *value
}

impl PackageDependencyEntry {
    /// Build the metadata shape for a typed [`Dependency`].
    /// Returns `Some` for versioned dependencies (the only kind
    /// that round-trips through canonical metadata) and `None`
    /// otherwise.
    pub fn from_dependency(dep: &Dependency) -> Option<Self> {
        let DependencySource::Version(req) = &dep.source else {
            return None;
        };
        let version = req.to_string();
        if !dep.optional
            && dep.features.is_empty()
            && dep.default_features
            && dep.condition.is_none()
        {
            return Some(PackageDependencyEntry::Bare(version));
        }
        Some(PackageDependencyEntry::Rich(PackageDependencyTable {
            version,
            optional: dep.optional,
            features: dep.features.clone(),
            default_features: dep.default_features,
            target: dep.condition.clone(),
        }))
    }
}

fn is_empty_features(f: &Features) -> bool {
    f.default.is_empty() && f.features.is_empty()
}

/// Companion to [`PackageMetadata::source`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SourceMetadata {
    #[serde(rename = "type")]
    pub kind: String,
    pub path: String,
    pub format: String,
}

/// Build the canonical [`PackageMetadata`] document for `package`,
/// referring to its fresh archive by `checksum`, with
/// `build_script` as [`crate::archive::build_script`] finds it in that
/// archive.  The archive is a `recipe` exactly when the package
/// declares `[package.upstream]`.
///
/// `source.path` is the file-registry relative reference
/// (`../archives/<name>/<name>-<version>-<revision>.zip`, the
/// packaging revision being the checksum's leading hex prefix).
/// Dry-run staging records the same shape as a package-index
/// `source` block, without publishing that path, so registry publish
/// can reuse the metadata without re-deriving it.
pub fn canonical_metadata(
    package: &Package,
    checksum: &cabin_core::Checksum,
    build_script: Option<&'static str>,
) -> PackageMetadata {
    let mut dependencies: BTreeMap<String, PackageDependencyEntry> = BTreeMap::new();
    let mut dev_dependencies: BTreeMap<String, PackageDependencyEntry> = BTreeMap::new();
    let mut build_dependencies: BTreeMap<String, PackageDependencyEntry> = BTreeMap::new();
    for dep in &package.dependencies {
        let Some(entry) = PackageDependencyEntry::from_dependency(dep) else {
            // Path / workspace deps are rejected during
            // validation, so they never reach this point.
            continue;
        };
        let target = match dep.kind {
            DependencyKind::Normal => &mut dependencies,
            DependencyKind::Dev => &mut dev_dependencies,
            DependencyKind::Build => &mut build_dependencies,
        };
        target.insert(dep.name.as_str().to_owned(), entry);
    }

    let name = package.name.as_str().to_owned();
    let version = package.version.to_string();
    let revision = checksum.revision_id();
    // Canonical relative link from the package's index document to
    // its artifact.  A bare index doc lives at `packages/<name>.json`
    // (one level up to the root), a scoped one at
    // `packages/<scope>/<name>.json` (two levels), and the artifact
    // filename embeds the scope and the packaging revision.  The
    // scoped shape must byte-match the hosted registry's canonical
    // source path (`api/src/publish.rs`) - it is validated
    // verbatim at publish time.
    let source_path = match package.name.scope() {
        Some(scope) => format!(
            "../../archives/{scope}/{base}/{stem}-{version}-{revision}.zip",
            base = package.name.base_name(),
            stem = package.name.artifact_stem(),
        ),
        None => format!("../archives/{name}/{name}-{version}-{revision}.zip"),
    };

    PackageMetadata {
        schema: PACKAGE_METADATA_SCHEMA,
        name,
        version,
        dependencies,
        dev_dependencies,
        build_dependencies,
        features: package.features.clone(),
        profiles: package.profiles.clone(),
        toolchain: package.toolchain.clone(),
        build: package.build.clone(),
        compiler_wrapper: package.compiler_wrapper.clone(),
        language: package.language,
        standards: StandardsMetadata::from_package(package),
        links: links_from_package(package),
        upstream: package.upstream.clone(),
        license: package.license.clone(),
        display: package.display.clone(),
        build_script,
        yanked: false,
        checksum: checksum.clone(),
        source: SourceMetadata {
            // What `stage_with_project` archives for the package.
            kind: if package.upstream.is_some() {
                "recipe"
            } else {
                "archive"
            }
            .to_owned(),
            path: source_path,
            format: "zip".to_owned(),
        },
    }
}

/// The `links` table of the canonical document: target name ->
/// declared native-library identity, for every target that claims
/// one.  A pure projection of the validated manifest so the
/// verifier's re-derivation matches byte-for-byte.
fn links_from_package(package: &Package) -> BTreeMap<String, String> {
    package
        .targets
        .iter()
        .filter_map(|target| {
            target
                .links
                .clone()
                .map(|links| (target.name.as_str().to_owned(), links))
        })
        .collect()
}

/// Render the metadata document as deterministic, pretty-printed
/// JSON with a trailing newline, suitable for direct on-disk writes.
///
/// # Errors
/// Returns [`PackageError::Metadata`] if `serde_json` fails to
/// serialize the metadata document.
pub fn render_canonical_json(metadata: &PackageMetadata) -> Result<String, PackageError> {
    let mut body = serde_json::to_string_pretty(metadata)?;
    body.push('\n');
    Ok(body)
}

#[cfg(test)]
mod tests {
    /// A digest-shaped checksum so `canonical_metadata` can derive
    /// the packaging revision (`0011223344556677`).
    const TEST_CHECKSUM: &str =
        "sha256:00112233445566778899aabbccddeeff8899aabbccddeeff8899aabbccddeeff";

    fn test_checksum() -> cabin_core::Checksum {
        cabin_core::Checksum::parse(TEST_CHECKSUM).unwrap()
    }

    use super::*;
    use cabin_core::{
        CompilerWrapperRequest, Dependency, DependencySource, Package, PackageName, ToolSpec,
    };
    use camino::Utf8PathBuf;

    fn pkg(name: &str) -> PackageName {
        PackageName::new(name).unwrap()
    }

    fn ver(s: &str) -> semver::Version {
        semver::Version::parse(s).unwrap()
    }

    fn version_dep(name: &str, req: &str) -> Dependency {
        Dependency {
            name: pkg(name),
            source: DependencySource::Version(semver::VersionReq::parse(req).unwrap()),
            kind: cabin_core::DependencyKind::Normal,
            optional: false,
            features: Vec::new(),
            default_features: true,
            condition: None,
            ignore_interface_standard: false,
            targets: std::collections::BTreeSet::new(),
        }
    }

    fn path_dep(name: &str, path: &str) -> Dependency {
        Dependency {
            name: pkg(name),
            source: DependencySource::Path(Utf8PathBuf::from(path)),
            kind: cabin_core::DependencyKind::Normal,
            optional: false,
            features: Vec::new(),
            default_features: true,
            condition: None,
            ignore_interface_standard: false,
            targets: std::collections::BTreeSet::new(),
        }
    }

    fn package(name: &str, version: &str, deps: Vec<Dependency>) -> Package {
        Package::new(pkg(name), ver(version), Vec::new(), deps).unwrap()
    }

    #[test]
    fn metadata_carries_schema_name_version_and_checksum() {
        let proj = package("fmt", "10.2.1", Vec::new());
        let meta = canonical_metadata(&proj, &test_checksum(), None);
        assert_eq!(meta.schema, 1);
        assert_eq!(meta.name, "fmt");
        assert_eq!(meta.version, "10.2.1");
        assert!(!meta.yanked);
        assert_eq!(meta.checksum.as_str(), TEST_CHECKSUM);
    }

    #[test]
    fn metadata_preserves_compiler_conditioned_profile_flags() {
        let mut proj = package("fmt", "10.2.1", Vec::new());
        proj.build
            .conditional
            .push(cabin_core::ConditionalProfileFlags {
                condition: cabin_core::Condition::parse_cfg(
                    r#"cfg(all(cxx = "clang", cxx_version = ">=18"))"#,
                )
                .unwrap(),
                profile: Some(ProfileName::new("release").unwrap()),
                flags: cabin_core::ProfileFlags {
                    cxxflags: vec!["-stdlib=libc++".into()],
                    ..Default::default()
                },
            });
        proj.build
            .conditional
            .push(cabin_core::ConditionalProfileFlags {
                condition: cabin_core::Condition::parse_cfg(r#"cfg(os = "linux")"#).unwrap(),
                profile: None,
                flags: cabin_core::ProfileFlags {
                    ldflags: vec!["-Wl,--as-needed".into()],
                    ..Default::default()
                },
            });
        let meta = canonical_metadata(&proj, &test_checksum(), None);
        let json = serde_json::to_string(&meta).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            value["build"]["conditional"][0]["condition"],
            r#"all(cxx = "clang", cxx_version = ">=18")"#
        );
        assert_eq!(value["build"]["conditional"][0]["profile"], "release");
        assert_eq!(
            value["build"]["conditional"][0]["cxxflags"][0],
            "-stdlib=libc++"
        );
        assert!(
            value["build"]["conditional"][1].get("profile").is_none(),
            "general conditional layers keep their JSON shape",
        );
    }

    #[test]
    fn metadata_includes_versioned_dependencies() {
        let proj = package(
            "spdlog",
            "1.13.0",
            vec![version_dep("fmt", ">=10.0.0, <11.0.0")],
        );
        let meta = canonical_metadata(&proj, &test_checksum(), None);
        assert_eq!(meta.dependencies.len(), 1);
        assert!(meta.dependencies.contains_key("fmt"));
    }

    #[test]
    fn metadata_excludes_path_dependencies() {
        let proj = package(
            "demo",
            "0.1.0",
            vec![path_dep("local", "../local"), version_dep("fmt", "^10")],
        );
        let meta = canonical_metadata(&proj, &test_checksum(), None);
        assert_eq!(meta.dependencies.len(), 1);
        assert!(meta.dependencies.contains_key("fmt"));
        assert!(!meta.dependencies.contains_key("local"));
    }

    #[test]
    fn metadata_source_path_is_file_registry_relative() {
        let proj = package("fmt", "10.2.1", Vec::new());
        let meta = canonical_metadata(&proj, &test_checksum(), None);
        assert_eq!(meta.source.kind, "archive");
        assert_eq!(meta.source.format, "zip");
        assert_eq!(
            meta.source.path,
            "../archives/fmt/fmt-10.2.1-0011223344556677.zip"
        );
    }

    #[test]
    fn scoped_metadata_source_path_embeds_the_scope_twice() {
        let proj = package("fmtlib/fmt", "1.0.0", Vec::new());
        let meta = canonical_metadata(&proj, &test_checksum(), None);
        assert_eq!(meta.name, "fmtlib/fmt");
        assert_eq!(
            meta.source.path,
            "../../archives/fmtlib/fmt/fmtlib-fmt-1.0.0-0011223344556677.zip"
        );
    }

    #[test]
    fn metadata_preserves_manifest_compiler_wrapper_settings() {
        let mut proj = package("fmt", "10.2.1", Vec::new());
        proj.compiler_wrapper = Some(CompilerWrapperRequest::Use {
            wrapper: ToolSpec::Name("ccache".into()),
        });
        let meta = canonical_metadata(&proj, &test_checksum(), None);
        let body = render_canonical_json(&meta).unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            value["compiler_wrapper"],
            serde_json::json!({"kind": "use", "wrapper": "ccache"})
        );
    }

    #[test]
    fn render_is_deterministic() {
        let proj = package(
            "spdlog",
            "1.13.0",
            vec![version_dep("fmt", ">=10.0.0, <11.0.0")],
        );
        let meta = canonical_metadata(&proj, &test_checksum(), None);
        let a = render_canonical_json(&meta).unwrap();
        let b = render_canonical_json(&meta).unwrap();
        assert_eq!(a, b);
        let s_pos = a.find("\"schema\"").unwrap();
        let n_pos = a.find("\"name\"").unwrap();
        let v_pos = a.find("\"version\"").unwrap();
        let d_pos = a.find("\"dependencies\"").unwrap();
        let c_pos = a.find("\"checksum\"").unwrap();
        let src_pos = a.find("\"source\"").unwrap();
        assert!(s_pos < n_pos);
        assert!(n_pos < v_pos);
        assert!(v_pos < d_pos);
        assert!(d_pos < c_pos);
        assert!(c_pos < src_pos);
    }

    #[test]
    fn render_ends_with_newline() {
        let proj = package("fmt", "10.2.1", Vec::new());
        let meta = canonical_metadata(&proj, &test_checksum(), None);
        let body = render_canonical_json(&meta).unwrap();
        assert!(body.ends_with('\n'));
    }

    #[test]
    fn metadata_carries_upstream_provenance() {
        let checksum = "sha256:9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23";
        let upstream = cabin_core::UpstreamProvenance::new(
            "https://example.com/fmt-10.2.1.tar.gz",
            checksum,
            "tar.gz",
            Some("fmt-10.2.1".to_owned()),
            vec![
                cabin_core::UpstreamCopy::new("support/config.h.in".into(), "config.h".into())
                    .unwrap(),
            ],
            Vec::new(),
        )
        .unwrap();
        let mut proj = package("fmt", "10.2.1", Vec::new());
        proj.upstream = Some(upstream);
        let body =
            render_canonical_json(&canonical_metadata(&proj, &test_checksum(), None)).unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            value["upstream"],
            serde_json::json!({
                "url": "https://example.com/fmt-10.2.1.tar.gz",
                "checksum": checksum,
                "format": "tar.gz",
                "strip-prefix": "fmt-10.2.1",
                "copy": [{"from": "support/config.h.in", "to": "config.h"}],
            })
        );
        let u_pos = body.find("\"upstream\"").unwrap();
        assert!(u_pos < body.find("\"yanked\"").unwrap());
    }

    /// `empty-files` renders as declared between `patches` and
    /// `copy`; the test above pins its omission when empty, which keeps
    /// every earlier package's document byte-identical.
    #[test]
    fn metadata_carries_declared_empty_files_between_patches_and_copy() {
        let upstream = cabin_core::UpstreamProvenance::new(
            "https://example.com/fmt-10.2.1.tar.gz",
            "sha256:9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23",
            "tar.gz",
            None,
            vec![cabin_core::UpstreamCopy::new("a".into(), "b".into()).unwrap()],
            vec!["patches/0001-fix.patch".into()],
        )
        .unwrap()
        .with_empty_files(vec!["fmt_export.h".into(), "cabin/config.h".into()])
        .unwrap();
        let mut proj = package("fmt", "10.2.1", Vec::new());
        proj.upstream = Some(upstream);
        let body =
            render_canonical_json(&canonical_metadata(&proj, &test_checksum(), None)).unwrap();
        assert!(
            body.contains(
                r#"
    "patches": [
      "patches/0001-fix.patch"
    ],
    "empty-files": [
      "fmt_export.h",
      "cabin/config.h"
    ],
    "copy": [
"#
            ),
            "{body}"
        );
    }

    #[test]
    fn metadata_carries_the_declared_license_and_omits_an_absent_one() {
        let license = "Apache-2.0 AND (GPL-3.0-or-later WITH GCC-exception-3.1)";
        let mut proj = package("fmt", "10.2.1", Vec::new());
        proj.license = Some(cabin_core::LicenseExpression::new(license).unwrap());
        let body =
            render_canonical_json(&canonical_metadata(&proj, &test_checksum(), None)).unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["license"], license);

        let bare = package("fmt", "10.2.1", Vec::new());
        let body =
            render_canonical_json(&canonical_metadata(&bare, &test_checksum(), None)).unwrap();
        assert!(!body.contains("\"license\""));
    }

    #[test]
    fn metadata_omits_empty_declarations() {
        let proj = package("fmt", "10.2.1", Vec::new());
        let body =
            render_canonical_json(&canonical_metadata(&proj, &test_checksum(), None)).unwrap();
        assert!(!body.contains("\"features\""));
        assert!(!body.contains("\"build-dependencies\""));
        assert!(!body.contains("\"upstream\""));
    }

    #[test]
    fn metadata_keeps_named_features_without_defaults() {
        let mut proj = package("demo", "0.1.0", Vec::new());
        proj.features.features.insert("simd".to_owned(), Vec::new());
        let body =
            render_canonical_json(&canonical_metadata(&proj, &test_checksum(), None)).unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            value["features"],
            serde_json::json!({"features": {"simd": []}})
        );
    }

    #[test]
    fn metadata_keeps_build_dependencies_in_their_own_table() {
        let build = Dependency {
            kind: cabin_core::DependencyKind::Build,
            ..version_dep("acme/gen", "^1")
        };
        let proj = package("demo", "0.1.0", vec![version_dep("fmt", "^10"), build]);
        let meta = canonical_metadata(&proj, &test_checksum(), None);
        assert_eq!(meta.dependencies.keys().collect::<Vec<_>>(), ["fmt"]);
        assert_eq!(
            meta.build_dependencies.keys().collect::<Vec<_>>(),
            ["acme/gen"]
        );
        let body = render_canonical_json(&meta).unwrap();
        assert!(body.contains("\"build-dependencies\""), "{body}");
    }

    /// The keys that `docs/package-index.md` lists, each only where it says
    /// something else than its default.
    #[test]
    fn a_dependency_records_what_differs_from_the_defaults() {
        let dep = || version_dep("fmt", "^10");
        for (dep, expected) in [
            (dep(), serde_json::json!("^10")),
            (
                Dependency {
                    optional: true,
                    ..dep()
                },
                serde_json::json!({"version": "^10", "optional": true}),
            ),
            (
                Dependency {
                    default_features: false,
                    ..dep()
                },
                serde_json::json!({"version": "^10", "default-features": false}),
            ),
            (
                Dependency {
                    features: vec!["simd".to_owned()],
                    ..dep()
                },
                serde_json::json!({"version": "^10", "features": ["simd"]}),
            ),
            (
                Dependency {
                    condition: Some(
                        cabin_core::Condition::parse_cfg(r#"cfg(os = "linux")"#).unwrap(),
                    ),
                    ..dep()
                },
                serde_json::json!({"version": "^10", "target": r#"os = "linux""#}),
            ),
        ] {
            let package = package("demo", "0.1.0", vec![dep]);
            let metadata = canonical_metadata(&package, &test_checksum(), None);
            let value: serde_json::Value =
                serde_json::from_str(&render_canonical_json(&metadata).unwrap()).unwrap();
            assert_eq!(value["dependencies"], serde_json::json!({"fmt": expected}));
        }
    }

    #[test]
    fn metadata_carries_target_links_and_omits_when_absent() {
        use cabin_core::{LanguageStandardSettings, Target, TargetKind, TargetName};
        let target = |name: &str, links: Option<&str>| Target {
            name: TargetName::new(name).unwrap(),
            kind: TargetKind::Library,
            sources: vec![Utf8PathBuf::from(format!("src/{name}.c"))],
            include_dirs: Vec::new(),
            defines: Vec::new(),
            deps: Vec::new(),
            required_features: Vec::new(),
            language: LanguageStandardSettings::default(),
            links: links.map(str::to_owned),
            interface_defines: Vec::new(),
            conditional_sources: Vec::new(),
            conditional_interface_defines: Vec::new(),
            instruction_sets: BTreeMap::new(),
            fp_contract: None,
            float_store: false,
            strict_aliasing: true,
            wrapv: false,
            objc_arc: false,
            header_units: BTreeMap::new(),
            pch: cabin_core::PrecompiledHeaders::default(),
        };
        let proj = Package::new(
            pkg("zlib"),
            ver("1.3.1"),
            vec![target("z", Some("z")), target("extras", None)],
            Vec::new(),
        )
        .unwrap();
        let meta = canonical_metadata(&proj, &test_checksum(), None);
        let body = render_canonical_json(&meta).unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["links"], serde_json::json!({ "z": "z" }));

        let bare = package("fmt", "10.2.1", Vec::new());
        let body =
            render_canonical_json(&canonical_metadata(&bare, &test_checksum(), None)).unwrap();
        assert!(!body.contains("\"links\""));
    }

    #[test]
    fn metadata_includes_declared_features() {
        use std::collections::BTreeMap;
        let mut fmap: BTreeMap<String, Vec<String>> = BTreeMap::new();
        fmap.insert("simd".into(), vec![]);
        fmap.insert("ssl".into(), vec![]);
        let features = cabin_core::Features {
            default: vec!["simd".into()],
            features: fmap,
        };
        let package = Package::with_config(cabin_core::PackageConfigInput {
            name: pkg("demo"),
            version: ver("1.0.0"),
            targets: Vec::new(),
            dependencies: Vec::new(),
            features,
        })
        .unwrap();
        let meta = canonical_metadata(&package, &test_checksum(), None);
        let body = render_canonical_json(&meta).unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["features"]["default"][0], "simd");
        assert_eq!(value["features"]["features"]["simd"], serde_json::json!([]));
    }
}
