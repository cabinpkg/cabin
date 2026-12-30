use crate::error::ManifestError;
use crate::raw::{
    RawDependency, RawInheritable, RawManifest, RawPackage, RawStandardField, RawTarget,
};
#[cfg(verus_only)]
use cabin_core::condition::{mentions, platform_only};
use cabin_core::table::Table;
use cabin_core::{Dependency, DependencyKind, Package, PackageName};
use serde::Serialize;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use vstd::prelude::*;

mod build;
mod dependency;
mod profile;
mod target;
#[cfg(test)]
mod tests;

use self::build::compiler_wrapper_request_from_raw;
use self::dependency::{package_dependency_from_raw, workspace_dependency_from_raw};
use self::profile::{
    build_flags_decl_from_raw_ref, features_from_raw, patch_settings_from_raw, profiles_from_raw,
    toolchain_decl_from_raw_ref,
};
use self::target::{
    RawConditionalTarget, attach_conditional_lists, is_cfg_expression,
    parse_conditional_target_entry, parse_target_table, target_from_raw,
};

verus! {

/// The longest `cabin.toml` this crate parses.
pub const MAX_MANIFEST_BYTES: usize = 1024 * 1024;

/// The most condition text the entries under `[target.'cfg(...)']`
/// tables may repeat: the parsed package holds one copy of a table's
/// condition per entry.
const MAX_REPEATED_CONDITION_BYTES: usize = 1024 * 1024;

fn manifest_size_allowed(len: usize) -> (allowed: bool)
    ensures allowed == (len <= MAX_MANIFEST_BYTES),
{
    len <= MAX_MANIFEST_BYTES
}

/// Sum of `condition length * entries` over `(length, entries)` pairs.
spec fn repeated_bytes(tables: Seq<(usize, usize)>) -> nat
    decreases tables.len(),
{
    if tables.len() == 0 {
        0
    } else {
        repeated_bytes(tables.drop_last()) + (tables.last().0 * tables.last().1) as nat
    }
}

proof fn lemma_repeated_bytes_prefix(tables: Seq<(usize, usize)>, n: int)
    requires 0 <= n <= tables.len(),
    ensures repeated_bytes(tables.take(n)) <= repeated_bytes(tables),
    decreases tables.len(),
{
    if n == tables.len() {
        assert(tables.take(n) =~= tables);
    } else {
        lemma_repeated_bytes_prefix(tables.drop_last(), n);
        assert(tables.drop_last().take(n) =~= tables.take(n));
    }
}

fn repeated_conditions_allowed(tables: &[(usize, usize)]) -> (allowed: bool)
    ensures allowed == (repeated_bytes(tables@) <= MAX_REPEATED_CONDITION_BYTES),
{
    let mut left = MAX_REPEATED_CONDITION_BYTES;
    for table in iter: tables
        invariant left + repeated_bytes(tables@.take(iter.index())) == MAX_REPEATED_CONDITION_BYTES,
    {
        proof {
            let i = iter.index();
            assert(tables@.take(i + 1).drop_last() =~= tables@.take(i));
            lemma_repeated_bytes_prefix(tables@, i + 1);
        }
        assert(table.0 * table.1 >= 0) by (nonlinear_arith);
        match table.0.checked_mul(table.1) {
            Some(bytes) if bytes <= left => left -= bytes,
            _ => return false,
        }
    }
    assert(tables@.take(tables@.len() as int) =~= tables@);
    true
}

} // verus!

/// [`repeated_conditions_allowed`] over the parsed tables, before
/// anything copies a condition.  Unverified: the length is that of the
/// condition's `Display` text.
fn check_repeated_conditions(
    conditional_targets: &[RawConditionalTarget],
) -> Result<(), ManifestError> {
    let tables: Vec<(usize, usize)> = conditional_targets
        .iter()
        .map(|table| {
            // No `..`: a new table has to be counted here.
            let RawConditionalTarget {
                condition,
                deps,
                dev_deps,
                build_deps,
                toolchain,
                profile,
                named_profiles,
                sources,
                interface_defines,
            } = table;
            let entries = deps.len()
                + dev_deps.len()
                + build_deps.len()
                + sources.len()
                + interface_defines.len()
                + named_profiles.len()
                + usize::from(profile.is_some())
                + usize::from(toolchain.is_some());
            (condition.to_string().len(), entries)
        })
        .collect();
    if repeated_conditions_allowed(&tables) {
        Ok(())
    } else {
        Err(ManifestError::RepeatedConditionsTooLarge {
            limit: MAX_REPEATED_CONDITION_BYTES,
        })
    }
}

/// Reject a `cabin.toml` of `len` bytes that [`parse_manifest_str`]
/// would not parse.
///
/// # Errors
/// [`ManifestError::TooLarge`] for more than [`MAX_MANIFEST_BYTES`].
pub fn check_manifest_size(len: usize) -> Result<(), ManifestError> {
    if manifest_size_allowed(len) {
        Ok(())
    } else {
        Err(ManifestError::TooLarge {
            limit: MAX_MANIFEST_BYTES,
        })
    }
}

/// A `cabin.toml` after parsing.
///
/// Either or both of `package` and `workspace` may be present:
/// - a regular package manifest has `package = Some(...)`, `workspace = None`;
/// - a pure workspace root has `package = None`, `workspace = Some(...)`;
/// - a workspace root that is also a package has both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ParsedManifest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package: Option<Package>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<WorkspaceTable>,
    #[serde(default, skip_serializing_if = "RootSettings::is_empty")]
    pub root_settings: RootSettings,
}

/// Root-manifest policy settings that apply even when the root
/// manifest is a pure `[workspace]` manifest with no `[package]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RootSettings {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<cabin_core::ProfileName, cabin_core::ProfileDefinition>,
    #[serde(
        default,
        skip_serializing_if = "cabin_core::ToolchainSettings::is_empty"
    )]
    pub toolchain: cabin_core::ToolchainSettings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compiler_wrapper: Option<cabin_core::CompilerWrapperRequest>,
    #[serde(
        default,
        skip_serializing_if = "cabin_core::PatchManifestSettings::is_empty"
    )]
    pub patches: cabin_core::PatchManifestSettings,
    /// `[standard-header-shadowing] allow`: registry packages whose
    /// include dirs may hold files named like standard headers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_standard_header_shadowing: Vec<PackageName>,
}

impl RootSettings {
    pub(crate) fn is_empty(&self) -> bool {
        self.profiles.is_empty()
            && self.toolchain.is_empty()
            && self.compiler_wrapper.is_none()
            && self.patches.is_empty()
            && self.allow_standard_header_shadowing.is_empty()
    }
}

/// `[workspace]` table contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkspaceTable {
    /// Member patterns as written in the manifest.  Resolution against the
    /// filesystem (including glob expansion) is `cabin-workspace`'s job.
    pub members: Vec<String>,
    /// Paths or globs that are *not* workspace
    /// members even when `members` would otherwise match them.
    /// Filesystem resolution lives in `cabin-workspace`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
    /// Subset of `members` operated on by default when the
    /// user passes no package-selection flags at the workspace root.
    /// Each entry must match a member after `members`/`exclude`
    /// expansion - `cabin-workspace` enforces this.
    #[serde(
        default,
        rename = "default-members",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub default_members: Vec<String>,
    /// Shared `[workspace.dependencies]` entries that members may opt
    /// into via `dep = { workspace = true }`; the section the member
    /// writes that in decides the dependency kind.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dependencies: cabin_core::WorkspaceDependencies,
    /// Shared `[workspace]`-level language-standard defaults that
    /// members opt into per field with
    /// `<field> = { workspace = true }` on `[package]`.
    #[serde(skip_serializing_if = "cabin_core::WorkspaceStandardDefaults::is_empty")]
    pub standards: cabin_core::WorkspaceStandardDefaults,
    /// Shared `[workspace.package]` values that a member's `[package]`
    /// takes per field with `<field> = { workspace = true }`.
    pub package: cabin_core::WorkspacePackage,
}

/// Read and parse `cabin.toml` from `path`.
///
/// Verus has no model of the parser's errors, by which a failure becomes
/// [`ManifestError::TomlAt`] or [`ManifestError::Invalid`].  The CLI's
/// `invalid_toml_manifest_renders_source_snippet` covers the first,
/// `the_removed_system_key_stops_a_root_and_a_member_manifest` the second.
///
/// # Errors
/// Returns [`ManifestError::Io`] when `path` cannot be read,
/// [`ManifestError::TomlAt`] (the source-annotated form) where
/// [`parse_manifest_str`] returns [`ManifestError::Toml`], and
/// [`ManifestError::Invalid`] around its other errors.  Those include
/// [`ManifestError::TooLarge`] for a file over [`MAX_MANIFEST_BYTES`],
/// of which no more than one byte past the limit is read.
#[tracing::instrument(level = "debug", skip_all)]
pub fn load_manifest(path: impl AsRef<Path>) -> Result<ParsedManifest, ManifestError> {
    let path = path.as_ref();
    let io_error = |source| ManifestError::Io {
        path: path.to_path_buf(),
        source,
    };
    let invalid = |error| ManifestError::Invalid {
        path: path.to_path_buf(),
        error: Box::new(error),
    };
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| {
            file.take(MAX_MANIFEST_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(io_error)?;
    check_manifest_size(bytes.len()).map_err(invalid)?;
    let text = String::from_utf8(bytes)
        .map_err(|source| io_error(std::io::Error::new(std::io::ErrorKind::InvalidData, source)))?;
    parse_manifest_str(&text).map_err(|err| match err {
        ManifestError::Toml(source) => ManifestError::TomlAt(Box::new(
            crate::error::ManifestParseError::from_toml(path.to_path_buf(), &text, source),
        )),
        other => invalid(other),
    })
}

/// Parse the contents of a `cabin.toml` from an in-memory string.
///
/// # Errors
/// Returns [`ManifestError::TooLarge`] for more than
/// [`MAX_MANIFEST_BYTES`], [`ManifestError::Toml`] when `input` is not valid TOML
/// or fails deserialization into the raw manifest schema, and
/// propagates the validation variants of [`ManifestError`] raised
/// while converting the raw manifest (e.g.
/// [`ManifestError::EmptyManifest`] when neither `[package]` nor
/// `[workspace]` is present, plus the dependency, target, profile,
/// toolchain, and patch validation errors).
pub fn parse_manifest_str(input: &str) -> Result<ParsedManifest, ManifestError> {
    check_manifest_size(input.len())?;
    let raw: RawManifest = toml::from_str(input)?;
    parsed_from_raw(raw, input)
}

/// Split the `[profile]` table into `(base flags, named profiles)`.
/// The base-flag fields live directly on `[profile]`; named profiles
/// live in [`crate::raw::RawProfileTable::variants`].
fn split_profile_table(
    table: Option<crate::raw::RawProfileTable>,
) -> (
    crate::raw::RawProfileFlags,
    BTreeMap<String, Table<crate::raw::RawProfile>>,
) {
    let Some(t) = table else {
        return (crate::raw::RawProfileFlags::default(), BTreeMap::new());
    };
    let base = crate::raw::RawProfileFlags {
        defines: t.defines,
        include_dirs: t.include_dirs,
        cflags: t.cflags,
        cxxflags: t.cxxflags,
        ldflags: t.ldflags,
        link_libs: t.link_libs,
        frameworks: t.frameworks,
        weak_frameworks: t.weak_frameworks,
    };
    (base, t.variants)
}

#[allow(clippy::too_many_lines)] // one independent conversion per manifest table
fn parsed_from_raw(raw: RawManifest, input: &str) -> Result<ParsedManifest, ManifestError> {
    let RawManifest {
        package,
        target,
        dependencies,
        dev_dependencies,
        build_dependencies,
        workspace,
        features,
        profile,
        build,
        toolchain,
        patch,
        system_provided,
        standard_header_shadowing,
    } = raw;
    let (profile_flags, profile) = split_profile_table(profile);
    let patches = patch_settings_from_raw(patch)?;
    if system_provided.is_some() {
        return Err(ManifestError::SystemProvidedRemoved);
    }
    let profiles = profiles_from_raw(profile)?;
    let toolchain_decl = toolchain
        .as_ref()
        .map(toolchain_decl_from_raw_ref)
        .transpose()?
        .unwrap_or_default();
    let compiler_wrapper = compiler_wrapper_request_from_raw(build)?;
    let build_decl = build_flags_decl_from_raw_ref(&profile_flags)?;

    if package.is_none() && workspace.is_none() {
        return Err(ManifestError::EmptyManifest);
    }

    // Split `[target.*]` entries into two groups:
    //
    // 1. Conditional tables - entry name is a `cfg(...)`
    //    expression.  Their values may hold `dependencies`,
    //    `dev-dependencies`, `build-dependencies`, `toolchain`,
    //    `profile`, `sources`, and `interface-defines`; anything else
    //    is rejected.
    // 2. Buildable C/C++ targets - entry name is a target
    //    identifier and the value is a `RawTarget`-shaped table.
    //    A dependency sub-table there is rejected with
    //    `TargetSpecificDependenciesNotSupported`.
    let mut conditional_targets: Vec<RawConditionalTarget> = Vec::new();
    let mut buildable_targets: BTreeMap<String, toml::Value> = BTreeMap::new();
    for (raw_target_name, raw_value) in target {
        if is_cfg_expression(&raw_target_name) {
            conditional_targets.push(parse_conditional_target_entry(&raw_target_name, raw_value)?);
        } else {
            if let Some(table) = raw_value.as_table() {
                for forbidden in ["dependencies", "dev-dependencies", "build-dependencies"] {
                    if table.contains_key(forbidden) {
                        return Err(ManifestError::TargetSpecificDependenciesNotSupported {
                            section: format!("[target.{raw_target_name}.{forbidden}]"),
                        });
                    }
                }
            }
            buildable_targets.insert(raw_target_name, raw_value);
        }
    }
    let target = parse_target_table(buildable_targets)?;

    // Runs before the package / workspace-root split: both paths
    // capture conditional toolchain settings, and a pure workspace
    // root never reaches `project_from_raw`.
    reject_unsupported_target_conditions(&conditional_targets)?;
    check_repeated_conditions(&conditional_targets)?;

    let toolchain_settings = cabin_core::ToolchainSettings {
        general: toolchain_decl,
        conditional: conditional_toolchains_from_raw(&conditional_targets)?,
    };
    let root_settings = RootSettings {
        profiles: profiles.clone(),
        toolchain: toolchain_settings.clone(),
        compiler_wrapper: compiler_wrapper.clone(),
        patches: patches.clone(),
        allow_standard_header_shadowing: standard_header_shadowing
            .map_or_default(|table| table.allow),
    };

    let package = if let Some(raw_project) = package {
        Some(project_from_raw(ProjectFromRawInput {
            package: raw_project,
            targets: target,
            dependency_tables: [
                (DependencyKind::Normal, dependencies),
                (DependencyKind::Dev, dev_dependencies),
                (DependencyKind::Build, build_dependencies),
            ],
            conditional_targets,
            raw_features: features,
            profiles,
            toolchain: toolchain_settings,
            build_general: build_decl,
            compiler_wrapper,
            patches,
        })?)
    } else {
        // No [package]: a buildable [target.*] table has no package to belong to.
        if !target.is_empty() {
            return Err(ManifestError::EmptyManifest);
        }
        reject_package_tables_without_package(
            &build_decl,
            &conditional_targets,
            [&dependencies, &dev_dependencies, &build_dependencies],
            &features,
        )?;
        // Named profiles, toolchain, and build tables flow through
        // `root_settings` as root policy, and the [workspace.*] tables
        // below still flow through.
        None
    };

    let workspace = workspace
        .map(|workspace| workspace_table_from_raw(workspace, input))
        .transpose()?;

    Ok(ParsedManifest {
        package,
        workspace,
        root_settings,
    })
}

/// Reject package-level tables on a manifest without `[package]`:
/// they apply only to the manifest's own package, so on a pure
/// workspace root they would silently do nothing.  `dependency_tables`
/// are `[dependencies]`, `[dev-dependencies]`, and
/// `[build-dependencies]`, in that order.
fn reject_package_tables_without_package(
    profile_flags: &cabin_core::ProfileFlags,
    conditional_targets: &[RawConditionalTarget],
    dependency_tables: [&BTreeMap<String, RawDependency>; 3],
    features: &BTreeMap<String, Vec<String>>,
) -> Result<(), ManifestError> {
    if !profile_flags.is_empty() {
        return Err(ManifestError::ProfileFlagsWithoutPackage {
            table: "[profile]".to_owned(),
        });
    }
    for cond_target in conditional_targets {
        let table = |kind: &str| format!("[target.'cfg({})'.{kind}]", cond_target.condition);
        if cond_target.profile.is_some() || !cond_target.named_profiles.is_empty() {
            return Err(ManifestError::ProfileFlagsWithoutPackage {
                table: table("profile"),
            });
        }
        for (kind, empty) in [
            ("dependencies", cond_target.deps.is_empty()),
            ("dev-dependencies", cond_target.dev_deps.is_empty()),
            ("build-dependencies", cond_target.build_deps.is_empty()),
            ("sources", cond_target.sources.is_empty()),
            (
                "interface-defines",
                cond_target.interface_defines.is_empty(),
            ),
        ] {
            if !empty {
                return Err(ManifestError::PackageTableWithoutPackage { table: table(kind) });
            }
        }
    }
    let plain_tables = [
        ("[dependencies]", dependency_tables[0].is_empty()),
        ("[dev-dependencies]", dependency_tables[1].is_empty()),
        ("[build-dependencies]", dependency_tables[2].is_empty()),
        ("[features]", features.is_empty()),
    ];
    if let Some((table, _)) = plain_tables.into_iter().find(|(_, empty)| !empty) {
        return Err(ManifestError::PackageTableWithoutPackage {
            table: table.to_owned(),
        });
    }
    Ok(())
}

/// Reject `cfg(feature = ...)` and compiler conditions on conditional
/// tables that cannot honor them.  Feature and compiler conditions
/// are only meaningful on flag (`.profile`) tables: feature
/// resolution walks the dependency graph, so a feature gating a
/// dependency would be circular; compiler identity comes from
/// toolchain detection, which has not run when dependencies or the
/// toolchain itself are selected (and gating the toolchain on the
/// detected compiler would be circular outright).
fn reject_unsupported_target_conditions(
    conditional_targets: &[RawConditionalTarget],
) -> Result<(), ManifestError> {
    check_target_conditions(conditional_targets).map_err(|(condition, issue)| {
        let condition = condition.to_string();
        match issue {
            ConditionIssue::TargetList(table) => {
                ManifestError::ConditionalSourcesNotPlatformOnly { condition, table }
            }
            ConditionIssue::Feature(table) => {
                ManifestError::FeatureConditionNotAllowedHere { condition, table }
            }
            ConditionIssue::Compiler(table) => {
                ManifestError::CompilerConditionNotAllowedHere { condition, table }
            }
        }
    })
}

verus! {

enum ConditionIssue {
    TargetList(&'static str),
    Feature(&'static str),
    Compiler(&'static str),
}

/// Only profile flags can depend on a feature or compiler, even when
/// they share a condition with other tables.
spec fn allowed<D>(row: RawConditionalTarget<D>) -> bool {
    ||| platform_only(row.condition)
    ||| row.sources@.is_empty() && row.interface_defines@.is_empty()
        && row.deps@.is_empty() && row.dev_deps@.is_empty() && row.build_deps@.is_empty()
        && row.toolchain is None
}

spec fn identifies<D>(row: RawConditionalTarget<D>, issue: ConditionIssue) -> bool {
    if !row.sources@.is_empty() {
        issue matches ConditionIssue::TargetList(table) && table@ == "sources"@
    } else if !row.interface_defines@.is_empty() {
        issue matches ConditionIssue::TargetList(table) && table@ == "interface-defines"@
    } else {
        let expected = if !row.deps@.is_empty() {
            "dependencies"@
        } else if !row.dev_deps@.is_empty() {
            "dev-dependencies"@
        } else if !row.build_deps@.is_empty() {
            "build-dependencies"@
        } else {
            "toolchain"@
        };
        match issue {
            ConditionIssue::TargetList(_) => false,
            ConditionIssue::Feature(table) => mentions(row.condition, true) && table@ == expected,
            ConditionIssue::Compiler(table) => !mentions(row.condition, true)
                && mentions(row.condition, false) && table@ == expected,
        }
    }
}

fn check_target_conditions<D>(
    rows: &[RawConditionalTarget<D>],
) -> (result: Result<(), (&cabin_core::Condition, ConditionIssue)>)
    ensures
        result.is_ok() == (forall|i: int| 0 <= i < rows.len() ==> allowed(#[trigger] rows@[i])),
        result matches Err((condition, issue)) ==> exists|i: int| {
            &&& 0 <= i < rows.len()
            &&& !allowed(#[trigger] rows@[i])
            &&& *condition == rows@[i].condition
            &&& identifies(rows@[i], issue)
            &&& forall|j: int| 0 <= j < i ==> allowed(#[trigger] rows@[j])
        },
{
    for row in iter: rows
        invariant
            forall|i: int| 0 <= i < iter.index() ==> allowed(#[trigger] rows@[i]),
    {
        let feature = row.condition.references_feature();
        if !feature && !row.condition.references_compiler() {
            continue;
        }
        let issue = if !row.sources.is_empty() {
            ConditionIssue::TargetList("sources")
        } else if !row.interface_defines.is_empty() {
            ConditionIssue::TargetList("interface-defines")
        } else {
            let table = if !row.deps.is_empty() {
                "dependencies"
            } else if !row.dev_deps.is_empty() {
                "dev-dependencies"
            } else if !row.build_deps.is_empty() {
                "build-dependencies"
            } else if row.toolchain.is_some() {
                "toolchain"
            } else {
                continue;
            };
            if feature {
                ConditionIssue::Feature(table)
            } else {
                ConditionIssue::Compiler(table)
            }
        };
        return Err((&row.condition, issue));
    }
    Ok(())
}

} // verus!

fn conditional_toolchains_from_raw(
    conditional_targets: &[RawConditionalTarget],
) -> Result<Vec<cabin_core::ConditionalToolchainDecl>, ManifestError> {
    let mut conditional_toolchains: Vec<cabin_core::ConditionalToolchainDecl> = Vec::new();
    for cond_target in conditional_targets {
        if let Some(raw_tool) = &cond_target.toolchain {
            let decl = toolchain_decl_from_raw_ref(raw_tool)?;
            if !decl.is_empty() {
                conditional_toolchains.push(cabin_core::ConditionalToolchainDecl {
                    condition: cond_target.condition.clone(),
                    toolchain: decl,
                });
            }
        }
    }
    Ok(conditional_toolchains)
}

/// Bundled inputs for [`project_from_raw`].
struct ProjectFromRawInput {
    package: RawPackage,
    targets: BTreeMap<String, RawTarget>,
    dependency_tables: [(DependencyKind, BTreeMap<String, RawDependency>); 3],
    conditional_targets: Vec<RawConditionalTarget>,
    raw_features: BTreeMap<String, Vec<String>>,
    profiles: BTreeMap<cabin_core::ProfileName, cabin_core::ProfileDefinition>,
    toolchain: cabin_core::ToolchainSettings,
    build_general: cabin_core::ProfileFlags,
    compiler_wrapper: Option<cabin_core::CompilerWrapperRequest>,
    patches: cabin_core::PatchManifestSettings,
}

#[allow(clippy::too_many_lines)] // one independent validation per `[package]` field
fn project_from_raw(input: ProjectFromRawInput) -> Result<Package, ManifestError> {
    let ProjectFromRawInput {
        package,
        targets,
        dependency_tables,
        mut conditional_targets,
        raw_features,
        profiles,
        toolchain,
        build_general,
        compiler_wrapper,
        patches,
    } = input;
    let RawPackage {
        name,
        version,
        c_standard,
        cxx_standard,
        interface_c_standard,
        interface_cxx_standard,
        gnu_extensions,
        upstream,
        license,
        include,
        description,
        repository,
        homepage,
        documentation,
        readme,
        license_file,
        keywords,
    } = package;

    let package_name = PackageName::new(name)?;
    let mut inherited = cabin_core::InheritedPackageFields::default();
    let parsed_version = match version {
        RawInheritable::Value(version) => parse_package_version("package", version)?,
        RawInheritable::Workspace => {
            inherited.version = true;
            semver::Version::new(0, 0, 0)
        }
    };
    let language = language_settings_from_raw(
        c_standard.as_ref(),
        cxx_standard.as_ref(),
        interface_c_standard.as_ref(),
        interface_cxx_standard.as_ref(),
        gnu_extensions,
    )?;

    let mut target_models = Vec::with_capacity(targets.len());
    for (target_name, raw_target) in targets {
        target_models.push(target_from_raw(target_name, raw_target)?);
    }
    attach_conditional_lists(&mut target_models, &mut conditional_targets)?;
    validate_language_standard_coverage(&target_models, language)?;

    let dep_models = collect_dependency_models(dependency_tables, &conditional_targets)?;

    let features = features_from_raw(raw_features);
    // The decision is `Condition::undeclared_feature`'s.  Verus does not
    // reach the walk over the parsed tables and the lookup, which
    // `a_condition_can_test_declared_features_only` covers.
    let listed = |name: &str| features.features.contains_key(name);
    for cond_target in &conditional_targets {
        if let Some(feature) = cond_target.condition.undeclared_feature(&listed) {
            return Err(ManifestError::UndeclaredFeatureCondition {
                condition: cond_target.condition.to_string(),
                feature: feature.to_owned(),
            });
        }
    }

    // `[target.'cfg(...)'.profile]` base flags and
    // `[target.'cfg(...)'.profile.<name>]` overlays.
    let mut conditional_build_flags: Vec<cabin_core::ConditionalProfileFlags> = Vec::new();
    for cond_target in &conditional_targets {
        if let Some(raw_profile) = &cond_target.profile {
            let decl = build_flags_decl_from_raw_ref(raw_profile)?;
            if !decl.is_empty() {
                conditional_build_flags.push(cabin_core::ConditionalProfileFlags {
                    condition: cond_target.condition.clone(),
                    profile: None,
                    flags: decl,
                });
            }
        }
        for (profile, raw_flags) in &cond_target.named_profiles {
            let flags = build_flags_decl_from_raw_ref(raw_flags)?;
            if !flags.is_empty() {
                conditional_build_flags.push(cabin_core::ConditionalProfileFlags {
                    condition: cond_target.condition.clone(),
                    profile: Some(profile.clone()),
                    flags,
                });
            }
        }
    }

    let build_settings = cabin_core::ProfileSettings {
        general: build_general,
        conditional: conditional_build_flags,
    };
    let upstream_model = upstream_from_raw(upstream)?;
    let license = own_value(license, &mut inherited.license)
        .map(|license| parse_license("package", license))
        .transpose()?;
    // The same canonical relative spelling archive entries use, so an
    // entry compares against walked paths byte for byte.
    if let Some(value) = include
        .iter()
        .find(|value| !cabin_core::upstream::is_safe_archive_path(value))
    {
        return Err(ManifestError::InvalidInclude {
            value: value.clone(),
        });
    }
    let display = cabin_core::PackageDisplay {
        description: own_value(description, &mut inherited.description),
        repository: own_value(repository, &mut inherited.repository),
        homepage: own_value(homepage, &mut inherited.homepage),
        documentation: own_value(documentation, &mut inherited.documentation),
        readme,
        license_file,
        keywords: own_value(keywords, &mut inherited.keywords).unwrap_or_default(),
    }
    .checked()?;
    Ok(Package::with_config(cabin_core::PackageConfigInput {
        name: package_name,
        version: parsed_version,
        targets: target_models,
        dependencies: dep_models,
        features,
    })?
    .with_profiles(profiles)
    .with_toolchain(toolchain)
    .with_build(build_settings)
    .with_language(language)
    .with_compiler_wrapper(compiler_wrapper)
    .with_patches(patches)
    .with_upstream(upstream_model)
    .with_license(license)
    .with_display(display)
    .with_inherited(inherited)
    .with_include(include.into_iter().map(camino::Utf8PathBuf::from).collect()))
}

/// The value `[package]` gives a field itself.  `inherited` records
/// that the field is left to the workspace.
#[verus_spec(value =>
    ensures
        value == match field {
            Some(RawInheritable::Value(own)) => Some(own),
            _ => None,
        },
        *final(inherited) == (*old(inherited) || field == Some(RawInheritable::Workspace)),
)]
fn own_value<T>(field: Option<RawInheritable<T>>, inherited: &mut bool) -> Option<T> {
    match field? {
        RawInheritable::Value(value) => Some(value),
        RawInheritable::Workspace => {
            *inherited = true;
            None
        }
    }
}

fn parse_package_version(
    table: &'static str,
    value: String,
) -> Result<semver::Version, ManifestError> {
    semver::Version::parse(&value).map_err(|source| ManifestError::Version {
        table,
        value,
        source,
    })
}

fn parse_license(
    table: &'static str,
    value: String,
) -> Result<cabin_core::LicenseExpression, ManifestError> {
    cabin_core::LicenseExpression::new(value)
        .map_err(|source| ManifestError::License { table, source })
}

/// Validate an optional `[package.upstream]` table into the typed
/// `cabin_core` model.
fn upstream_from_raw(
    raw: Option<crate::raw::RawUpstream>,
) -> Result<Option<cabin_core::UpstreamProvenance>, ManifestError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let copies = raw
        .copy
        .into_iter()
        .map(|step| {
            let copy = cabin_core::UpstreamCopy::new(step.from, step.to)?;
            match step.fill {
                Some(fill) => copy.with_fill(fill),
                None => Ok(copy),
            }
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| ManifestError::Upstream { source })?;
    cabin_core::UpstreamProvenance::new(
        &raw.url,
        &raw.checksum,
        &raw.format,
        raw.strip_prefix,
        copies,
        raw.patches,
    )
    .and_then(|upstream| upstream.with_empty_files(raw.empty_files))
    .map(Some)
    .map_err(|source| ManifestError::Upstream { source })
}

/// Every compiled language needs an effective implementation
/// standard, and a header-only target must declare at least one
/// interface standard - Cabin has no built-in defaults.  Field
/// presence is the test: a `{ workspace = true }` marker counts as
/// declaring (the workspace loader resolves it or rejects a marker
/// with no workspace value).
fn validate_language_standard_coverage(
    targets: &[cabin_core::Target],
    package: cabin_core::LanguageStandardSettings,
) -> Result<(), ManifestError> {
    use cabin_core::SourceLanguage;
    for target in targets {
        let checks = [
            (
                SourceLanguage::C,
                "c-standard",
                target.language.c_standard.is_some() || package.c_standard.is_some(),
            ),
            (
                SourceLanguage::Cxx,
                "cxx-standard",
                target.language.cxx_standard.is_some() || package.cxx_standard.is_some(),
            ),
        ];
        for (language, field, declared) in checks {
            let compiles = target
                .declared_sources()
                .any(|source| cabin_core::classify_source(source) == Some(language));
            if compiles && !declared {
                return Err(ManifestError::MissingLanguageStandard {
                    target: target.name.as_str().to_owned(),
                    language: language.human_label(),
                    field,
                });
            }
        }
        let has_interface = target.language.interface_c_standard.is_some()
            || target.language.interface_cxx_standard.is_some()
            || package.interface_c_standard.is_some()
            || package.interface_cxx_standard.is_some();
        if target.kind.is_header_only() && !has_interface {
            return Err(ManifestError::HeaderOnlyMissingInterfaceStandard {
                target: target.name.as_str().to_owned(),
            });
        }
    }
    Ok(())
}

/// Convert one raw standard field (literal string or
/// `{ workspace = true }` marker) into a typed declaration.
fn standard_field_from_raw<S>(
    raw: Option<&RawStandardField>,
    field: &'static str,
    parse: impl Fn(&str) -> Result<S, ManifestError>,
) -> Result<Option<cabin_core::StandardDeclaration<S>>, ManifestError> {
    match raw {
        None => Ok(None),
        Some(RawStandardField::Value(value)) => Ok(Some(
            cabin_core::StandardDeclaration::Declared(parse(value)?),
        )),
        Some(RawStandardField::Marker(marker)) if marker.workspace => {
            Ok(Some(cabin_core::StandardDeclaration::Workspace))
        }
        Some(RawStandardField::Marker(_)) => {
            Err(ManifestError::WorkspaceStandardExplicitlyDisabled { field })
        }
        Some(RawStandardField::Range(_)) => {
            Err(ManifestError::RangeOnImplementationStandard { field })
        }
    }
}

/// Like [`standard_field_from_raw`], for the interface fields: the
/// `{ min, max }` range table is additionally accepted and
/// validated (`min` required, `min <= max`).
fn interface_field_from_raw<S: cabin_core::StandardLevel>(
    raw: Option<&RawStandardField>,
    field: &'static str,
    parse_level: impl Fn(&str) -> Result<S, ManifestError>,
    parse_value: impl Fn(&str) -> Result<cabin_core::InterfaceRequirement<S>, ManifestError>,
) -> Result<
    Option<cabin_core::StandardDeclaration<cabin_core::InterfaceRequirement<S>>>,
    ManifestError,
> {
    match raw {
        None => Ok(None),
        Some(RawStandardField::Value(value)) => Ok(Some(
            cabin_core::StandardDeclaration::Declared(parse_value(value)?),
        )),
        Some(RawStandardField::Marker(marker)) if marker.workspace => {
            Ok(Some(cabin_core::StandardDeclaration::Workspace))
        }
        Some(RawStandardField::Marker(_)) => {
            Err(ManifestError::WorkspaceStandardExplicitlyDisabled { field })
        }
        Some(RawStandardField::Range(range)) => {
            Ok(Some(cabin_core::StandardDeclaration::Declared(
                cabin_core::InterfaceRequirement::Requirement(interface_range_from_raw(
                    range,
                    field,
                    parse_level,
                )?),
            )))
        }
    }
}

/// Validate one `{ min, max }` range table into a typed
/// requirement.
fn interface_range_from_raw<S: cabin_core::StandardLevel>(
    range: &crate::raw::RawStandardRange,
    field: &'static str,
    parse_level: impl Fn(&str) -> Result<S, ManifestError>,
) -> Result<cabin_core::StandardRequirement<S>, ManifestError> {
    let Some(min) = range.min.as_deref() else {
        return Err(ManifestError::RangeMissingMin { field });
    };
    let min = parse_level(min)?;
    let max = range.max.as_deref().map(&parse_level).transpose()?;
    cabin_core::StandardRequirement::bounded(min, max)
        .map_err(ManifestError::InvalidLanguageStandard)
}

/// Parse a literal C-standard value into the typed enum.
fn parse_c_standard(value: &str) -> Result<cabin_core::CStandard, ManifestError> {
    cabin_core::CStandard::parse(value).map_err(ManifestError::InvalidLanguageStandard)
}

/// Parse a literal C++-standard value into the typed enum.
fn parse_cxx_standard(value: &str) -> Result<cabin_core::CxxStandard, ManifestError> {
    cabin_core::CxxStandard::parse(value).map_err(ManifestError::InvalidLanguageStandard)
}

/// Parse a literal `interface-c-standard` value (`none` or a single
/// C standard) into the typed requirement.
fn parse_interface_c(
    value: &str,
) -> Result<cabin_core::InterfaceRequirement<cabin_core::CStandard>, ManifestError> {
    cabin_core::parse_interface_c(value).map_err(ManifestError::InvalidLanguageStandard)
}

/// Parse a literal `interface-cxx-standard` value (`none` or a
/// single C++ standard) into the typed requirement.
fn parse_interface_cxx(
    value: &str,
) -> Result<cabin_core::InterfaceRequirement<cabin_core::CxxStandard>, ManifestError> {
    cabin_core::parse_interface_cxx(value).map_err(ManifestError::InvalidLanguageStandard)
}

/// Validate the raw language fields shared by `[package]` and
/// `[target.<name>]` into the typed settings.  Target-level markers
/// are rejected by the caller before this runs (`target_from_raw`).
pub(crate) fn language_settings_from_raw(
    c_standard: Option<&RawStandardField>,
    cxx_standard: Option<&RawStandardField>,
    interface_c_standard: Option<&RawStandardField>,
    interface_cxx_standard: Option<&RawStandardField>,
    gnu_extensions: Option<cabin_core::GnuExtensions>,
) -> Result<cabin_core::LanguageStandardSettings, ManifestError> {
    Ok(cabin_core::LanguageStandardSettings {
        c_standard: standard_field_from_raw(c_standard, "c-standard", parse_c_standard)?,
        cxx_standard: standard_field_from_raw(cxx_standard, "cxx-standard", parse_cxx_standard)?,
        interface_c_standard: interface_field_from_raw(
            interface_c_standard,
            "interface-c-standard",
            parse_c_standard,
            parse_interface_c,
        )?,
        interface_cxx_standard: interface_field_from_raw(
            interface_cxx_standard,
            "interface-cxx-standard",
            parse_cxx_standard,
            parse_interface_cxx,
        )?,
        gnu_extensions,
        import_std: false,
    })
}

/// Convert the raw `[workspace]` table into the public
/// [`WorkspaceTable`], validating the optional standard fields.
fn workspace_table_from_raw(
    raw: crate::raw::RawWorkspace,
    input: &str,
) -> Result<WorkspaceTable, ManifestError> {
    /// The value of `field`, whose source goes into `spelling`.
    fn read<T>(
        name: &'static str,
        field: Option<toml::Spanned<T>>,
        input: &str,
        spelling: &mut BTreeMap<&'static str, String>,
    ) -> Option<T> {
        let field = field?;
        spelling.insert(name, input[field.span()].to_owned());
        Some(field.into_inner())
    }

    let standards = workspace_standards_from_raw(&raw)?;
    let mut spelling = BTreeMap::new();
    let mut text = |name, field| read(name, field, input, &mut spelling);
    let version = text("version", raw.package.version);
    let license = text("license", raw.package.license);
    let display = cabin_core::PackageDisplay {
        description: text("description", raw.package.description),
        repository: text("repository", raw.package.repository),
        homepage: text("homepage", raw.package.homepage),
        documentation: text("documentation", raw.package.documentation),
        keywords: read("keywords", raw.package.keywords, input, &mut spelling).unwrap_or_default(),
        ..Default::default()
    };
    Ok(WorkspaceTable {
        members: raw.members,
        exclude: raw.exclude,
        default_members: raw.default_members,
        dependencies: raw
            .dependencies
            .into_iter()
            .map(|(name, dep)| workspace_dependency_from_raw(name, dep))
            .collect::<Result<_, _>>()
            .map_err(|source| ManifestError::InvalidWorkspaceDependency(Box::new(source)))?,
        standards,
        package: cabin_core::WorkspacePackage {
            version: version
                .map(|version| parse_package_version("workspace.package", version))
                .transpose()?,
            license: license
                .map(|license| parse_license("workspace.package", license))
                .transpose()?,
            display: display
                .checked()
                .map_err(|err| ManifestError::WorkspaceDisplay { field: err.field() })?,
            spelling,
        },
    })
}

/// Validate the optional `[workspace]`-level standard fields into
/// typed literal defaults.  Interface fields accept the same string
/// and `{ min, max }` forms as their `[package]` counterparts; the
/// `{ workspace = true }` marker is rejected (this table declares
/// the defaults members opt into).
fn workspace_standards_from_raw(
    raw: &crate::raw::RawWorkspace,
) -> Result<cabin_core::WorkspaceStandardDefaults, ManifestError> {
    fn workspace_interface<S: cabin_core::StandardLevel>(
        raw: Option<&RawStandardField>,
        field: &'static str,
        parse_level: impl Fn(&str) -> Result<S, ManifestError>,
        parse_value: impl Fn(&str) -> Result<cabin_core::InterfaceRequirement<S>, ManifestError>,
    ) -> Result<Option<cabin_core::InterfaceRequirement<S>>, ManifestError> {
        match raw {
            None => Ok(None),
            Some(RawStandardField::Value(value)) => Ok(Some(parse_value(value)?)),
            Some(RawStandardField::Marker(_)) => {
                Err(ManifestError::WorkspaceMarkerOnWorkspaceTable { field })
            }
            Some(RawStandardField::Range(range)) => {
                Ok(Some(cabin_core::InterfaceRequirement::Requirement(
                    interface_range_from_raw(range, field, parse_level)?,
                )))
            }
        }
    }

    Ok(cabin_core::WorkspaceStandardDefaults {
        c_standard: raw
            .c_standard
            .as_deref()
            .map(parse_c_standard)
            .transpose()?,
        cxx_standard: raw
            .cxx_standard
            .as_deref()
            .map(parse_cxx_standard)
            .transpose()?,
        interface_c_standard: workspace_interface(
            raw.interface_c_standard.as_ref(),
            "interface-c-standard",
            parse_c_standard,
            parse_interface_c,
        )?,
        interface_cxx_standard: workspace_interface(
            raw.interface_cxx_standard.as_ref(),
            "interface-cxx-standard",
            parse_cxx_standard,
            parse_interface_cxx,
        )?,
    })
}

/// Collect kinded package dependencies.  Iteration is sorted
/// by (kind, name) so callers see deterministic output.
/// Unconditional dependency tables come first, then each
/// conditional `[target.'cfg(...)'.<kind>]` block in
/// declaration order - but each conditional dep carries its
/// own `Condition`, so consumers filter at iteration time.
fn collect_dependency_models(
    dependency_tables: [(DependencyKind, BTreeMap<String, RawDependency>); 3],
    conditional_targets: &[RawConditionalTarget],
) -> Result<Vec<Dependency>, ManifestError> {
    let unconditional_capacity: usize = dependency_tables.iter().map(|(_, t)| t.len()).sum();
    let conditional_capacity: usize = conditional_targets
        .iter()
        .map(|t| t.deps.len() + t.dev_deps.len() + t.build_deps.len())
        .sum();
    let mut dep_models: Vec<Dependency> =
        Vec::with_capacity(unconditional_capacity + conditional_capacity);
    for (kind, raw_table) in dependency_tables {
        for (dep_name, raw_dep) in raw_table {
            dep_models.push(package_dependency_from_raw(dep_name, raw_dep, kind, None)?);
        }
    }
    for cond_target in conditional_targets {
        let condition = Some(cond_target.condition.clone());
        for (kind, raw_table) in [
            (DependencyKind::Normal, &cond_target.deps),
            (DependencyKind::Dev, &cond_target.dev_deps),
            (DependencyKind::Build, &cond_target.build_deps),
        ] {
            for (dep_name, raw_dep) in raw_table {
                dep_models.push(package_dependency_from_raw(
                    dep_name.clone(),
                    raw_dep.clone(),
                    kind,
                    condition.clone(),
                )?);
            }
        }
    }
    Ok(dep_models)
}
