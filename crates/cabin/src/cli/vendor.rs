//! Orchestration glue for `cabin vendor`.
//!
//! The command resolves the selected external registry
//! dependency closure through the existing artifact pipeline
//! (workspace load → patch / source-replacement → resolver →
//! fetch into the artifact cache), then asks `cabin-vendor` to
//! materialize a deterministic file-registry directory at
//! `--vendor-dir`.
//!
//! The output is a Cabin file registry whose layout the rest of
//! the read path already understands.  To consume it offline,
//! point any subsequent command at the directory:
//!
//! ```text
//! cabin vendor # populate ./vendor
//! cabin build --offline --index-path ./vendor
//! ```
//!
//! Use `cabin vendor --include-dev` before testing offline to
//! include the selected packages' dev dependencies.
//!
//! This module is orchestration only.  Resolution lives in
//! `cabin-resolver`, the artifact pipeline lives in `cabin`'s
//! existing `run_artifact_pipeline` helper, and the deterministic
//! write is owned by `cabin-vendor`.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::Args;

use cabin_artifact::FetchedPackage;
use cabin_vendor::{
    DEFAULT_VENDOR_DIRNAME, VendorEntry, VendorOptions, VendorPlan, VendorUpstream,
    materialize as vendor_materialize,
};

use crate::cli::seed::{ResolutionSeed, SeedInputs};
use crate::cli::{
    ArtifactPipelineRequest, LockPolicy, WorkspaceSelectionArgs, absolutise,
    build_selection_request, build_workspace_selection, enforce_locked_patch_state,
    resolve_invocation_manifest, run_artifact_pipeline,
};
use crate::plural;

/// `cabin vendor` arguments.  Mirrors the flag surface of
/// `cabin fetch` because the two commands share the workspace /
/// patch / index / cache preamble.
#[derive(Debug, Args)]
pub(crate) struct VendorArgs {
    /// Path to the cabin.toml manifest.
    #[arg(long, value_name = "PATH")]
    pub manifest_path: Option<PathBuf>,

    /// Output directory for the vendored file registry.
    /// Defaults to `vendor` next to the workspace root.
    #[arg(long, value_name = "PATH")]
    pub vendor_dir: Option<PathBuf>,

    /// Path to a directory containing the local JSON package
    /// index.  Required when the manifest declares any versioned
    /// dependencies. `cabin vendor` reads per-package metadata
    /// directly off disk to build a byte-stable vendor directory,
    /// so the index source must be local.
    #[arg(long, value_name = "PATH")]
    pub index_path: Option<PathBuf>,

    /// Override the default artifact cache directory.
    #[arg(long, value_name = "PATH")]
    pub cache_dir: Option<PathBuf>,

    #[arg(long, conflicts_with = "frozen", help = super::LOCKED_HELP)]
    pub locked: bool,

    /// Like `--locked`, but also rejects state-writing side
    /// effects on the lockfile and the artifact cache.  The
    /// vendor directory is the explicit user-requested output
    /// of the command and is still written under `--frozen`.
    #[arg(long)]
    pub frozen: bool,

    /// Forbid network access. A local index can populate the artifact
    /// cache unless `--frozen` is also set.
    #[arg(long)]
    pub offline: bool,

    /// Workspace package-selection flags.
    #[command(flatten)]
    pub workspace_selection: WorkspaceSelectionArgs,

    /// Include dev dependencies of the selected packages, as for `cabin test`.
    #[arg(long)]
    pub include_dev: bool,

    /// Enable named features for the selected packages.
    #[arg(long, value_name = "FEATURES")]
    pub features: Vec<String>,

    /// Enable every declared feature on selected packages.
    #[arg(long)]
    pub all_features: bool,

    /// Disable each selected package's default features.
    #[arg(long)]
    pub no_default_features: bool,

    /// Disable every active patch and source-replacement entry
    /// for this invocation.
    #[arg(long)]
    pub no_patches: bool,
}

/// Run `cabin vendor`: resolve the selected external registry
/// dependency closure, fetch its archives into the artifact
/// cache, then materialize a deterministic file-registry
/// directory at `--vendor-dir`.
pub(crate) fn vendor(
    args: &VendorArgs,
    reporter: crate::cli::term_verbosity::Reporter,
) -> Result<()> {
    let manifest_path = resolve_invocation_manifest(args.manifest_path.as_deref())?;
    // Read before the workspace load: `CABIN_NET_OFFLINE` is validated
    // by reading it, and a malformed value must fail ahead of any
    // manifest diagnosis - and ahead of the empty-plan arm below,
    // which returns before ever reaching the artifact pipeline.
    let offline = crate::cli::config::effective_offline(args.offline)?;
    let crate::cli::workspace_prep::WorkspacePrep {
        effective_config,
        active_patches,
        graph: initial_graph,
        ..
    } = crate::cli::workspace_prep::load_workspace_and_patches(&manifest_path, args.no_patches)?;
    let patched_names = active_patches.owned_patched_names();

    // The seed scopes the index requirement to the user's chosen
    // packages, exactly like `cabin fetch` does, and validates local
    // claims, including activated patch forks', before the
    // empty-plan arm below can short-circuit without ever reaching
    // the artifact pipeline.
    let workspace_selection = build_workspace_selection(&args.workspace_selection);
    let selection_request =
        build_selection_request(&args.features, args.all_features, args.no_default_features);
    let (initial_graph, dev_for) = super::workspace_prep::probe_workspace(
        &manifest_path,
        initial_graph,
        &workspace_selection,
        &active_patches.workspace_sources(),
        args.include_dev,
    )?;
    let seed = ResolutionSeed::compute(&SeedInputs {
        graph: &initial_graph,
        selection: &workspace_selection,
        request: &selection_request,
        patched_names: &patched_names,
        active_patches: &active_patches,
        dev_for: &dev_for,
    })?;
    let has_versioned = seed.has_versioned_deps();

    let vendor_dir = resolve_vendor_dir(args, &manifest_path)?;

    if !has_versioned {
        enforce_locked_patch_state(
            &manifest_path,
            &LockPolicy::from_flags(args.locked, args.frozen),
            &active_patches,
            &effective_config.source_replacements,
            args.no_patches,
        )?;
        // Empty plan: still write the file-registry skeleton
        // and the summary so a follow-up `cabin build
        // --offline --index-path ./vendor` has a valid target.
        let plan = VendorPlan::default();
        let report = vendor_materialize(
            &plan,
            &vendor_dir,
            &VendorOptions {
                frozen: args.frozen,
                explicit_vendor_dir: args.vendor_dir.is_some(),
            },
        )
        .map_err(vendor_error)?;
        emit_vendor_summary(&report, reporter);
        return Ok(());
    }

    let resolved_index_source = crate::cli::config::resolve_index_source(
        args.index_path.as_deref(),
        None,
        &effective_config,
    )?;
    crate::cli::config::enforce_offline_index_source(offline, resolved_index_source.as_ref())?;
    let resolved_cache_dir =
        crate::cli::config::resolve_cache_dir(args.cache_dir.as_deref(), &effective_config);
    let Some(index_source) = resolved_index_source.as_ref() else {
        bail!(
            "versioned dependencies require --index-path or a `[registry] index-path` config setting"
        );
    };
    let inputs = crate::cli::config::resolve_pipeline_inputs(
        Some(index_source),
        &effective_config,
        resolved_cache_dir.as_ref(),
        offline,
        args.locked,
        args.frozen,
        args.no_patches,
        true,
    )?;

    let pipeline = run_artifact_pipeline(&ArtifactPipelineRequest {
        manifest_path: &manifest_path,
        initial_graph: &initial_graph,
        index_source: &inputs.index_source,
        index_user_chosen: inputs.index_user_chosen,
        policy: inputs.policy,
        offline,
        upstream_archives: true,
        upstream_mirrors: effective_config
            .upstream_mirrors
            .as_ref()
            .map_or(&[], |mirrors| mirrors.value.as_slice()),
        cache_dir: &inputs.cache_dir,
        reporter,
        seed: &seed,
        patched_names: &patched_names,
        active_patches: &active_patches,
        source_replacements: &effective_config.source_replacements,
        incompatible_standards: crate::cli::config::resolve_incompatible_standards(
            &effective_config,
        )?,
        no_patches: args.no_patches,
        dev_for: &dev_for,
        candidates: None,
    })?;

    // `resolve_pipeline_inputs` already rejected a URL left by
    // source replacement (`enforce_vendor_local_index_post_replacement`),
    // so the `IndexUrl` arm is unreachable.
    let index_dir = match &inputs.index_source {
        cabin_core::SourceLocator::IndexPath { path } => path.as_std_path().to_path_buf(),
        cabin_core::SourceLocator::IndexUrl { .. } => bail!(
            "`cabin vendor` requires a local index source so per-package metadata can be copied verbatim into the vendor directory"
        ),
    };

    let plan = build_vendor_plan(&pipeline.fetched, &index_dir)?;
    let report = vendor_materialize(
        &plan,
        &vendor_dir,
        &VendorOptions {
            frozen: args.frozen,
            explicit_vendor_dir: args.vendor_dir.is_some(),
        },
    )
    .map_err(vendor_error)?;
    emit_vendor_summary(&report, reporter);
    Ok(())
}

fn resolve_vendor_dir(args: &VendorArgs, manifest_path: &std::path::Path) -> Result<PathBuf> {
    let candidate = match args.vendor_dir.as_deref() {
        Some(p) => p.to_path_buf(),
        None => manifest_path.parent().map_or_else(
            || PathBuf::from(DEFAULT_VENDOR_DIRNAME),
            |p| p.join(DEFAULT_VENDOR_DIRNAME),
        ),
    };
    absolutise(&candidate)
        .with_context(|| format!("failed to resolve vendor dir {}", candidate.display()))
}

/// Flatten to text so the code-bearing `VendorError` wrapper stays uncoded;
/// a registry error keeps its chain so the cause is rendered once.
fn vendor_error(err: cabin_vendor::VendorError) -> anyhow::Error {
    match err {
        cabin_vendor::VendorError::Registry(err) => anyhow::Error::new(err),
        err => anyhow::anyhow!(err.to_string()),
    }
}

/// Build a [`VendorPlan`] from the pipeline's fetched packages
/// plus the source index's per-package JSON files.  The function
/// reads each package's document once, from wherever the index's
/// layout places it ([`cabin_index::FileIndex`]), picks the
/// resolved version's entry, and pairs it with the verified
/// archive in the cache.
fn build_vendor_plan(
    fetched: &[FetchedPackage],
    index_dir: &std::path::Path,
) -> Result<VendorPlan> {
    let index = cabin_index::FileIndex::open(index_dir)?;
    let mut entries: Vec<VendorEntry> = Vec::with_capacity(fetched.len());
    // Cache index reads so a workspace that resolves multiple
    // versions of the same name does not re-parse the same file.
    let mut by_name: std::collections::BTreeMap<String, serde_json::Value> =
        std::collections::BTreeMap::new();
    for pkg in fetched {
        let name = pkg.name.as_str().to_owned();
        let parsed = if let Some(v) = by_name.get(&name) {
            v.clone()
        } else {
            let path = index.package_path(&pkg.name);
            let body = std::fs::read_to_string(&path).with_context(|| {
                format!(
                    "vendoring requires the source index to expose `{name}`'s metadata at `{}`",
                    path.display()
                )
            })?;
            let parsed: serde_json::Value = serde_json::from_str(&body)
                .with_context(|| format!("failed to parse {}", path.display()))?;
            by_name.insert(name.clone(), parsed.clone());
            parsed
        };
        let version_entry = parsed
            .get("versions")
            .and_then(|v| v.get(pkg.version.to_string()))
            .cloned()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "source index has no `{name}` version `{}` to vendor; the index file may be stale",
                    pkg.version
                )
            })?;
        // Publishing refuses a package without a license, so only a
        // hand-made registry can hold such an archive.
        let license = pkg.license.clone().ok_or_else(|| {
            anyhow::anyhow!(
                "cannot vendor `{name} {}`: its archived manifest declares no `[package] license`",
                pkg.version
            )
        })?;
        entries.push(VendorEntry {
            name: pkg.name.clone(),
            version: pkg.version.clone(),
            checksum: pkg.checksum.clone(),
            archive_source: pkg.archive_path.clone(),
            index_entry: version_entry,
            upstream: pkg
                .upstream_archive
                .as_ref()
                .map(|upstream| VendorUpstream {
                    source: upstream.path.clone(),
                    relative: upstream.relative.clone(),
                    hex: upstream.hex.clone(),
                }),
            license,
        });
    }
    VendorPlan::new(entries).map_err(|err| anyhow::anyhow!(err.to_string()))
}

fn emit_vendor_summary(
    report: &cabin_vendor::VendorReport,
    reporter: crate::cli::term_verbosity::Reporter,
) {
    if report.written.is_empty() {
        reporter.status(
            "Vendored",
            format_args!(
                "no versioned dependencies in the selected closure (skeleton at {})",
                report.vendor_dir.display()
            ),
        );
    } else {
        reporter.status(
            "Vendored",
            format_args!(
                "{} package{} to {}",
                report.written.len(),
                plural(report.written.len()),
                report.vendor_dir.display()
            ),
        );
        for entry in &report.written {
            let action = if entry.artifact_was_written {
                "wrote"
            } else {
                "verified"
            };
            reporter.verbose(format_args!(
                "  {action} {} {} -> {}",
                entry.name.as_str(),
                entry.version,
                entry.artifact_relative_path
            ));
        }
    }
    // Like `cargo vendor`'s ready-to-paste config snippet: an
    // instruction on plain stdout, not a banner.
    reporter.note(format_args!(
        "To build offline, run: cabin build --offline --index-path {}",
        report.vendor_dir.display()
    ));
    if report.frozen {
        reporter.verbose(format_args!(
            "cabin: --frozen: lockfile and artifact cache were not modified"
        ));
    }
}
