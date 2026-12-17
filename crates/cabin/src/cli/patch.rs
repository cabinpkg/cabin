//! Glue between [`cabin_config::EffectiveConfig`],
//! [`cabin_workspace::patch::load_patch_manifests`], and the rest of
//! the CLI's command pipeline.
//!
//! Discovery, parsing, and merging live in `cabin-config` and
//! `cabin-workspace`.  This module owns the small amount of
//! *orchestration* the CLI needs:
//!
//! - convert the merged effective config into a typed input for
//!   [`cabin_workspace::patch::load_patch_manifests`];
//! - resolve the source-replacement chain (with cycle detection)
//!   for whichever index source the CLI / config picked;
//! - build the lockfile records that capture active patch and
//!   source-replacement state for stale-detection;
//! - render a deterministic JSON block for `cabin metadata`.

use std::collections::BTreeMap;

use anyhow::{Result, anyhow, bail};
use cabin_config::EffectiveConfig;
use cabin_core::{
    ConfigValueSource, PackageName, PatchProvenance, SourceLocator, SourceReplacementResolution,
    SourceReplacementSettings,
};
use cabin_lockfile::{LockedPatch, LockedSourceLocatorKind, LockedSourceReplacement};
use cabin_workspace::patch::load_patch_manifests;
use cabin_workspace::{ActivePatchSet, ConfigPatchInput, PackageGraph, PatchResolutionInputs};

/// Load manifest and config patches. `--no-patches` yields an empty set.
pub(crate) fn load_active_patches(
    graph: &PackageGraph,
    effective_config: &EffectiveConfig,
    no_patches: bool,
) -> Result<ActivePatchSet> {
    if no_patches {
        return Ok(ActivePatchSet::default());
    }
    let manifest_patches = graph.root_settings.patches.clone();
    let mut config_patches: BTreeMap<PackageName, ConfigPatchInput> = BTreeMap::new();
    for (name, entry) in &effective_config.patches {
        config_patches.insert(
            name.clone(),
            ConfigPatchInput {
                source: entry.spec.clone(),
                provenance: PatchProvenance::Config(super::config::config_value_source(
                    entry.source,
                )),
                declared_in: entry.declared_in.as_std_path().to_path_buf(),
            },
        );
    }
    let inputs = PatchResolutionInputs {
        graph,
        manifest_patches: &manifest_patches,
        config_patches: &config_patches,
    };
    load_patch_manifests(&inputs).map_err(|err| anyhow!(err.to_string()))
}

/// Check local declarations individually. Registry declarations use the
/// resolver's combined requirements instead.
pub(crate) fn validate_patch_versions<'a>(
    graph: &PackageGraph,
    patches: &ActivePatchSet,
    included: impl IntoIterator<Item = &'a usize>,
) -> Result<()> {
    let packages = included
        .into_iter()
        .map(|&idx| &graph.packages[idx])
        .filter(|pkg| pkg.kind == cabin_workspace::PackageKind::Local)
        .map(|pkg| &pkg.package);
    patches
        .validate_versions(packages)
        .map_err(|err| anyhow!(err.to_string()))
}

/// Apply the source-replacement chain to `initial`.  Returns the
/// terminal source plus the hops walked to reach it.
/// `--no-patches` disables the entire local-policy layer, including
/// source replacement.
///
/// The checked-out project's own config chose the terminal source when
/// it named `initial` (`initial_from_project`) or declared any hop
/// walked.  Cabin then uses that source only if
/// [`EffectiveConfig::project_may_use_index`] allows it, so a project
/// cannot silently point resolution, or a publish, at a registry the
/// user never chose, including by replacing an origin the user did.
pub(crate) fn apply_source_replacement(
    initial: SourceLocator,
    initial_from_project: bool,
    effective_config: &EffectiveConfig,
    no_patches: bool,
) -> Result<SourceReplacementResolution> {
    let resolution = if no_patches {
        SourceReplacementResolution {
            resolved: initial,
            hops: Vec::new(),
        }
    } else {
        effective_config
            .source_replacements
            .resolve(&initial)
            .map_err(|err| anyhow!(err.to_string()))?
    };
    let replacements = &effective_config.source_replacements.entries;
    let from_project = initial_from_project
        || resolution.hops.iter().any(|hop| {
            matches!(
                replacements[hop].provenance,
                ConfigValueSource::WorkspaceConfig | ConfigValueSource::PackageConfig
            )
        });
    if from_project
        && let Some(root) = effective_config.project_root()
        && !effective_config.project_may_use_index(root.as_std_path(), &resolution.resolved)
    {
        bail!(
            "the project's `.cabin/config.toml` points the package index at `{index}`, which Cabin \
             uses only for a project you trust unless it is an existing directory inside the project; add {root:?} to \
             `projects` in the `[trust]` table of your user config file, or choose the index \
             yourself with `--index-path` or `--index-url`",
            index = resolution.resolved,
        );
    }
    Ok(resolution)
}

pub(crate) fn lockfile_patches(set: &ActivePatchSet) -> Vec<LockedPatch> {
    let mut out: Vec<LockedPatch> = set
        .iter()
        .map(|entry| LockedPatch {
            package: entry.name.clone(),
            version: entry.package.version.clone(),
            provenance: entry.provenance.as_key(),
            path: entry.declared_path.clone(),
        })
        .collect();
    out.sort_by(|a, b| {
        a.package
            .as_str()
            .cmp(b.package.as_str())
            .then_with(|| a.version.cmp(&b.version))
    });
    out
}

pub(crate) fn lockfile_source_replacements(
    settings: &SourceReplacementSettings,
    no_patches: bool,
) -> Vec<LockedSourceReplacement> {
    if no_patches {
        return Vec::new();
    }
    let mut out: Vec<LockedSourceReplacement> = settings
        .entries
        .values()
        .map(|entry| LockedSourceReplacement {
            original: entry.original.display(),
            original_kind: locator_to_lock_kind(&entry.original),
            replacement: entry.replacement.display(),
            replacement_kind: locator_to_lock_kind(&entry.replacement),
            provenance: entry.provenance.as_key().to_owned(),
        })
        .collect();
    out.sort_by(|a, b| a.original.cmp(&b.original));
    out
}

fn locator_to_lock_kind(locator: &SourceLocator) -> LockedSourceLocatorKind {
    match locator {
        SourceLocator::IndexPath { .. } => LockedSourceLocatorKind::IndexPath,
        SourceLocator::IndexUrl { .. } => LockedSourceLocatorKind::IndexUrl,
    }
}

/// JSON view of the active patch set.  Returned as a sorted
/// array so consumers can rely on stable ordering.
pub(crate) fn patch_view_json(set: &ActivePatchSet) -> serde_json::Value {
    let entries: Vec<serde_json::Value> = set
        .iter()
        .map(|entry| {
            serde_json::json!({
                "package": entry.name.as_str(),
                "version": entry.package.version.to_string(),
                "kind": entry.source.kind().as_key(),
                "path": entry.declared_path.as_str(),
                "provenance": entry.provenance.as_key(),
            })
        })
        .collect();
    serde_json::Value::Array(entries)
}

/// JSON view of the active source-replacement entries.
pub(crate) fn source_replacement_view_json(
    settings: &SourceReplacementSettings,
    no_patches: bool,
) -> serde_json::Value {
    if no_patches {
        return serde_json::Value::Array(Vec::new());
    }
    let entries: Vec<serde_json::Value> = settings
        .entries
        .values()
        .map(|entry| {
            serde_json::json!({
                "original": entry.original.display(),
                "original_kind": entry.original.kind_key(),
                "replacement": entry.replacement.display(),
                "replacement_kind": entry.replacement.kind_key(),
                "provenance": entry.provenance.as_key(),
            })
        })
        .collect();
    serde_json::Value::Array(entries)
}
