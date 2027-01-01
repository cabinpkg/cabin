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
    ConfigValueSource, PackageName, PatchProvenance, PatchSource, SourceLocator,
    SourceReplacementEntry, SourceReplacementResolution, SourceReplacementSettings,
};
use cabin_lockfile::{LockedPatch, LockedSourceLocatorKind, LockedSourceReplacement};
use cabin_workspace::patch::load_patch_manifests;
use cabin_workspace::{ActivePatchSet, ConfigPatchInput, PackageGraph, PatchResolutionInputs};
use vstd::prelude::*;

use super::config::ResolvedIndexSource;
use super::term_verbosity::Reporter;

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
    Ok(load_patch_manifests(&inputs)?)
}

/// Check the declarations of local packages.  The resolver checks those
/// of registry packages.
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
    patches.validate_versions(packages)?;
    Ok(())
}

/// Apply the source-replacement chain to `source`, and warn about keys
/// that look like mistakes ([`warn_unmatched_keys`]).  Returns the
/// terminal source plus the hops walked to reach it.
/// `--no-patches` disables the entire local-policy layer, including
/// source replacement.
///
/// The checked-out project's own config chose the terminal source when
/// it named `source` or declared any hop walked.  Cabin then uses that
/// source only if [`EffectiveConfig::project_may_use_index`] allows it,
/// so a project cannot silently point resolution, or a publish, at a
/// registry the user never chose, including by replacing an origin the
/// user did.
pub(crate) fn apply_source_replacement(
    source: &ResolvedIndexSource,
    effective_config: &EffectiveConfig,
    no_patches: bool,
    reporter: Reporter,
) -> Result<SourceReplacementResolution> {
    let replacements = &effective_config.source_replacements;
    let resolution = if no_patches {
        SourceReplacementResolution {
            resolved: source.locator.clone(),
            hops: Vec::new(),
        }
    } else {
        let resolution = replacements
            .resolve(&source.locator)
            .map_err(|err| anyhow!(err.to_string()))?;
        warn_unmatched_keys(source, replacements, &resolution, reporter);
        resolution
    };
    let mut hops = resolution.hops.iter();
    let from_project = source.from_project
        || hops.any(|hop| is_from_project(replacements.entries[hop].provenance));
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

verus! {

/// Whether to warn that nothing replaces the index although the project
/// has keys, all for `elsewhere`.  They are no mistake if the user chose
/// this index.
fn keys_miss_the_index(elsewhere: bool, user_chosen: bool, hops: usize) -> (warn: bool)
    ensures warn == (elsewhere && !user_chosen && hops == 0),
{
    elsewhere && !user_chosen && hops == 0
}

/// Whether a config file of this level belongs to the project.
fn is_from_project(level: ConfigValueSource) -> (project: bool)
    ensures project == (level is WorkspaceConfig || level is PackageConfig),
{
    matches!(level, ConfigValueSource::WorkspaceConfig | ConfigValueSource::PackageConfig)
}

} // verus!

/// Warn about each key that names a source of the chain in another
/// spelling, or that none of the project's matches the index in use
/// ([`keys_miss_the_index`]).  The user's config is shared, so its keys may
/// be for other projects.
///
/// Verus has no specification of the messages or of the order of the
/// map's keys;
/// `keys_that_match_no_source_are_warned_about` covers both.
fn warn_unmatched_keys(
    source: &ResolvedIndexSource,
    replacements: &SourceReplacementSettings,
    found: &SourceReplacementResolution,
    reporter: Reporter,
) {
    let spelling = |source: &SourceLocator, shown: &str, replaced| {
        if replaced {
            "as in the replacement that leads there"
        } else if shown == source.display() {
            "exactly like that"
        } else {
            "exactly as the command line or the config file gives it"
        }
    };
    for key in replacements.misspelled(found) {
        let original = without_private_parts(&key.entry.original);
        let (Some(original), Some(index)) = (original, without_private_parts(&key.source)) else {
            continue;
        };
        let compare = match key.source {
            SourceLocator::IndexUrl { .. } => {
                "; compare the scheme, the letter case, the port and a `/` at the end"
            }
            SourceLocator::IndexPath { .. } => "",
        };
        reporter.warning_once(&format!(
            "the `[source-replacement]` key `{original}` of the config file in `{}` does not apply: \
                 it names the index `{index}` but is not written {}{compare}",
            key.entry.base,
            spelling(&key.source, &index, key.replaced),
        ));
    }
    // A key that leads to the index in use has no mistake to correct.
    let leads_there = |entry: &SourceReplacementEntry| {
        let end = replacements.resolve(&entry.original);
        end.is_ok_and(|end| end.resolved == found.resolved)
    };
    let entries = replacements.entries.values();
    let project: Vec<_> = entries
        .filter(|entry| is_from_project(entry.provenance) && !leads_there(entry))
        .collect();
    let elsewhere = !project.is_empty() && !project.iter().any(|entry| found.is_named_by(entry));
    if keys_miss_the_index(elsewhere, source.user_chosen, found.hops.len())
        && let Some(index) = without_private_parts(&found.resolved)
    {
        reporter.warning_once(&format!(
            "no `[source-replacement]` key of the config file in `{}` matches the index `{index}`, \
                 so nothing replaces it; a key must be written {}",
            project[0].base,
            spelling(&found.resolved, &index, false),
        ));
    }
}

/// `locator` for a message: of a URL only the scheme, host and port, since
/// the rest can hold a secret, so two keys of one host can share a warning.
/// `None` for a URL that is invalid or has no host, and for one that was
/// given as a path, which the `:` of its scheme or port tells: that is the
/// mistake, whatever the keys are.  A real path with a `:` gets no warning
/// either.  Any other path appears whole, as in the errors about it.
///
/// Verus has no model of `Url` and of searches in a string;
/// `a_url_given_as_a_path_is_not_shown` covers paths, and
/// `keys_that_match_no_source_are_warned_about` the rest.
fn without_private_parts(locator: &SourceLocator) -> Option<String> {
    let url = match locator {
        SourceLocator::IndexPath { path } => {
            let path = path.as_str();
            // Only the `:` of a Windows drive comes as early as that.
            let is_url = path.contains("://") || path.rfind(':') > Some(1);
            return (!is_url).then(|| path.to_owned());
        }
        SourceLocator::IndexUrl { url } => url,
    };
    let parsed = url::Url::parse(url).ok()?;
    parsed.host()?;
    let host = &parsed[url::Position::BeforeHost..url::Position::BeforePath];
    let shown = format!("{}://{host}", parsed.scheme());
    // Compared as written: parsing drops what `..` cancels.
    Some(if url.trim_end_matches('/').eq_ignore_ascii_case(&shown) {
        url.clone()
    } else {
        shown + "/..."
    })
}

pub(crate) fn lockfile_patches(set: &ActivePatchSet) -> Vec<LockedPatch> {
    let mut out: Vec<LockedPatch> = set
        .iter()
        .map(|entry| {
            let PatchSource::Path { path } = &entry.source;
            LockedPatch {
                package: entry.name.clone(),
                version: entry.package.version.clone(),
                provenance: entry.provenance.as_key(),
                path: path.clone(),
            }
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
            let PatchSource::Path { path } = &entry.source;
            serde_json::json!({
                "package": entry.name.as_str(),
                "version": entry.package.version.to_string(),
                "kind": entry.source.kind_key(),
                "path": path.as_str(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_url_given_as_a_path_is_not_shown() {
        let shown =
            |path: &str| without_private_parts(&SourceLocator::IndexPath { path: path.into() });
        for path in ["/srv/index", "../index", "C:/index", r"C:\index"] {
            assert_eq!(shown(path).as_deref(), Some(path));
        }
        for path in [
            "/app/.cabin/https://example.com/s3cret",
            "/app/https:example.com/s3cret",
            r"C:\app\https:example.com/s3cret",
            "x://example.com/s3cret",
            "//example.com:8443/s3cret",
        ] {
            assert_eq!(shown(path), None, "{path}");
        }
    }
}
