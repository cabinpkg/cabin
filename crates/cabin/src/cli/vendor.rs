//! Orchestration glue for `cabin vendor`.
//!
//! The command resolves the selected external registry
//! dependency closure through the existing artifact pipeline
//! (workspace load → patch / source-replacement → resolver →
//! fetch into the artifact cache), then asks `cabin-vendor` to
//! materialize a deterministic file-registry directory.  The
//! package metadata written there comes from the documents
//! resolution read, whether from a local index or an HTTP one.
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

use anyhow::{Context, Result};
use clap::Args;

use cabin_vendor::{
    DEFAULT_VENDOR_DIRNAME, VendorEntry, VendorOptions, VendorPlan, VendorUpstream,
    materialize as vendor_materialize,
};

use crate::cli::seed::{ResolutionSeed, SeedInputs};
use crate::cli::{
    ArtifactPipeline, ArtifactPipelineRequest, LockPolicy, WorkspaceSelectionArgs, absolutise,
    build_selection_request, build_workspace_selection, enforce_locked_patch_state,
    resolve_invocation_manifest, run_artifact_pipeline,
};
use crate::plural;

/// `cabin vendor` arguments.  Mirrors the flag surface of
/// `cabin fetch` because the two commands share the workspace /
/// patch / index / cache preamble.
#[derive(Debug, Args)]
pub(crate) struct VendorArgs {
    /// Output directory for the vendored file registry.
    /// Defaults to `vendor` next to the project manifest.
    #[arg(value_name = "PATH")]
    pub path: Option<PathBuf>,

    /// Path to the cabin.toml manifest.
    #[arg(long, value_name = "PATH")]
    pub manifest_path: Option<PathBuf>,

    /// Also vendor what the project of this cabin.toml needs, by its
    /// own lockfile and config.  Repeat the flag for more projects.
    /// The lock, index, cache, and selection flags apply to each.
    #[arg(
        long,
        value_name = "PATH",
        conflicts_with_all = ["package", "exclude", "features"]
    )]
    pub sync: Vec<PathBuf>,

    /// Path to a directory containing the local JSON package index.
    /// Overrides the `[registry]` config setting and the default
    /// registry.  Mutually exclusive with `--index-url`.
    #[arg(long, value_name = "PATH")]
    pub index_path: Option<PathBuf>,

    /// Sparse HTTP index URL to read package metadata from.
    /// Mutually exclusive with `--index-path`.
    #[arg(long, value_name = "URL")]
    pub index_url: Option<String>,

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

    /// Forbid network access.  Cabin refuses to use an HTTP index
    /// URL (`--index-url`, a `[registry] index-url` config setting,
    /// or the default registry).  A local index can populate the
    /// artifact cache unless `--frozen` is also set.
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
/// dependency closure of each project, fetch the archives into the
/// artifact cache, then materialize one deterministic file-registry
/// directory.
pub(crate) fn vendor(
    args: &VendorArgs,
    reporter: crate::cli::term_verbosity::Reporter,
) -> Result<()> {
    let manifest_path = resolve_invocation_manifest(args.manifest_path.as_deref())?;
    // Read before the workspace load: `CABIN_NET_OFFLINE` is validated
    // by reading it, and a malformed value must fail ahead of any
    // manifest diagnosis - and for a project with nothing to vendor,
    // which never reaches the artifact pipeline.
    let offline = crate::cli::config::effective_offline(args.offline)?;
    let mut projects = vec![manifest_path];
    for synced in &args.sync {
        projects.push(resolve_invocation_manifest(Some(synced))?);
    }
    let mut entries = Vec::new();
    for project in &projects {
        let found = vendor_entries(args, project, offline, reporter);
        entries.extend(if args.sync.is_empty() {
            found?
        } else {
            found.map_err(|error| in_project(project, error, reporter))?
        });
    }

    // An empty plan still writes the file-registry skeleton and the
    // summary, so a follow-up `cabin build --offline --index-path
    // ./vendor` has a valid target.
    let plan = VendorPlan::new(entries).map_err(vendor_error)?;
    let report = vendor_materialize(
        &plan,
        &resolve_vendor_dir(args, &projects[0])?,
        &VendorOptions {
            frozen: args.frozen,
            explicit_vendor_dir: args.path.is_some(),
        },
    )
    .map_err(vendor_error)?;
    emit_vendor_summary(&report, reporter);
    Ok(())
}

/// `error`, with the project it is about.  A typed diagnostic is shown
/// without the context around it, so a line before it names the project.
fn in_project(
    manifest_path: &std::path::Path,
    error: anyhow::Error,
    reporter: crate::cli::term_verbosity::Reporter,
) -> anyhow::Error {
    let what = format!("failed to vendor what `{}` needs", manifest_path.display());
    if crate::error_rendering::shows_only_a_diagnostic(&error) {
        reporter.warning(format_args!("{what}"));
    }
    error.context(what)
}

/// Resolve and fetch what the project at `manifest_path` needs, and
/// pair each package with its index entry.
fn vendor_entries(
    args: &VendorArgs,
    manifest_path: &std::path::Path,
    offline: bool,
    reporter: crate::cli::term_verbosity::Reporter,
) -> Result<Vec<VendorEntry>> {
    let crate::cli::workspace_prep::WorkspacePrep {
        effective_config,
        active_patches,
        graph: initial_graph,
        ..
    } = crate::cli::workspace_prep::load_workspace_and_patches(manifest_path, args.no_patches)?;
    let patched_names = active_patches.owned_patched_names();

    // The seed scopes the index requirement to the user's chosen
    // packages, exactly like `cabin fetch` does, and validates local
    // claims, including activated patch forks', even when nothing is
    // versioned and the artifact pipeline is never reached.
    let workspace_selection = build_workspace_selection(&args.workspace_selection);
    let selection_request =
        build_selection_request(&args.features, args.all_features, args.no_default_features);
    let (initial_graph, dev_for) = super::workspace_prep::probe_workspace(
        manifest_path,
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
    if !seed.has_versioned_deps() {
        enforce_locked_patch_state(
            manifest_path,
            &LockPolicy::from_flags(args.locked, args.frozen),
            &active_patches,
            &effective_config.source_replacements,
            args.no_patches,
        )?;
        return Ok(Vec::new());
    }

    let resolved_index_source = crate::cli::config::resolve_index_source(
        args.index_path.as_deref(),
        args.index_url.as_deref(),
        &effective_config,
    )?;
    crate::cli::config::enforce_offline_index_source(offline, resolved_index_source.as_ref())?;
    let resolved_cache_dir =
        crate::cli::config::resolve_cache_dir(args.cache_dir.as_deref(), &effective_config);
    let inputs = crate::cli::config::resolve_pipeline_inputs(
        resolved_index_source.as_ref(),
        &effective_config,
        resolved_cache_dir.as_ref(),
        &initial_graph.root_dir,
        offline,
        args.locked,
        args.frozen,
        args.no_patches,
    )?;

    let pipeline = run_artifact_pipeline(&ArtifactPipelineRequest {
        manifest_path,
        initial_graph: &initial_graph,
        index_source: &inputs.index_source,
        index_user_chosen: inputs.index_user_chosen,
        policy: inputs.policy,
        offline,
        vendor: true,
        upstream_mirrors: effective_config
            .upstream_mirrors
            .as_ref()
            .map_or(&[], |mirrors| mirrors.value.as_slice()),
        cache: &inputs.cache,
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

    pair_with_index_entries(&pipeline)
}

fn resolve_vendor_dir(args: &VendorArgs, manifest_path: &std::path::Path) -> Result<PathBuf> {
    let candidate = match args.path.as_deref() {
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

/// Pair each fetched package's verified archive in the cache with its
/// version's entry in the index document the pipeline resolved it from.
fn pair_with_index_entries(pipeline: &ArtifactPipeline) -> Result<Vec<VendorEntry>> {
    let mut entries: Vec<VendorEntry> = Vec::with_capacity(pipeline.fetched.len());
    for pkg in &pipeline.fetched {
        let mut document: serde_json::Value = serde_json::from_str(&pipeline.documents[&pkg.name])
            .with_context(|| format!("failed to parse the index entry of `{}`", pkg.name))?;
        // Publishing refuses a package without a license, so only a
        // hand-made registry can hold such an archive.
        let license = pkg.license.clone().ok_or_else(|| {
            anyhow::anyhow!(
                "cannot vendor `{} {}`: its archived manifest declares no `[package] license`",
                pkg.name,
                pkg.version
            )
        })?;
        entries.push(VendorEntry {
            name: pkg.name.clone(),
            version: pkg.version.clone(),
            checksum: pkg.checksum.clone(),
            archive_source: pkg.archive_path.clone(),
            index_entry: document["versions"][pkg.version.to_string()].take(),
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
    Ok(entries)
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
