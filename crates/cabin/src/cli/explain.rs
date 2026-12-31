//! Glue layer for `cabin explain`.
//!
//! Package, target, source, and feature subcommands map onto
//! the typed explanation model in `cabin-explain`.  The
//! orchestration layer here is responsible for loading the
//! workspace + lockfile + active patches + source-replacement
//! table + (for `build-config`) the full profile / toolchain /
//! build-config preamble, then handing typed inputs to the
//! owning crates.

use std::path::PathBuf;

use anyhow::Result;
use clap::{Args, Subcommand};

use crate::cli::{
    ConfigSelectionArgs, ResolveFormat, ToolchainSelectionArgs, WorkspaceSelectionArgs,
    build_selection_request, build_workspace_selection, compiler_wrapper_override_from_args,
    compute_feature_resolution, lockfile_path_for, read_optional_lockfile, resolve_invocation,
    workspace_compiler_wrapper_settings,
};

#[derive(Debug, Args)]
pub(crate) struct ExplainArgs {
    /// Path to the cabin.toml manifest.
    #[arg(short = 'm', long, value_name = "PATH")]
    pub manifest_path: Option<PathBuf>,

    /// Output format. `human` is a concise summary (the
    /// default); `json` is a structured document for tooling.
    #[arg(long, value_name = "FORMAT", default_value = "human", global = true)]
    pub format: ResolveFormat,

    /// Profile to evaluate, when the explanation depends on the
    /// build configuration (`build-config`).  Defaults to the
    /// config `build.profile`, else `dev`.
    #[arg(long, value_name = "NAME", global = true)]
    pub profile: Option<String>,

    /// Toolchain-selection flags.  Same precedence rules as
    /// `cabin build`.
    #[command(flatten)]
    pub toolchain: ToolchainSelectionArgs,

    /// Feature selection flags.
    #[command(flatten)]
    pub selection: ConfigSelectionArgs,

    /// Workspace package-selection flags.  Restrict the closure
    /// the explanation considers (the same `--package` /
    /// `--workspace` flags `cabin metadata` accepts).
    #[command(flatten)]
    pub workspace_selection: WorkspaceSelectionArgs,

    /// Disable every active patch / source-replacement entry.
    #[arg(long, global = true)]
    pub no_patches: bool,

    #[command(subcommand)]
    pub command: ExplainCommand,
}

#[derive(Debug, Subcommand)]
pub(crate) enum ExplainCommand {
    /// Explain why a package is selected and which selected root
    /// pulls it in.
    Package {
        /// Package name to explain.
        #[arg(value_parser = crate::cli::parse_package_name)]
        name: String,
    },
    /// Explain a target's owning package, kind, deps, and
    /// language summary.
    Target {
        /// Target name to explain.
        name: String,
    },
    /// Explain where a package's source bytes come from.
    Source {
        /// Package name to explain.
        #[arg(value_parser = crate::cli::parse_package_name)]
        name: String,
    },
    /// Explain a feature's enablement on the named package.
    Feature {
        /// Query in the form `package/feature`.
        query: String,
    },
    /// Explain the resolved build configuration for a package
    /// (profile, language standards, fingerprint; with `--format
    /// json` also features, toolchain, and flags).
    BuildConfig {
        /// Package name to explain.
        #[arg(value_parser = crate::cli::parse_package_name)]
        name: String,
    },
}

pub(crate) fn explain(
    args: &ExplainArgs,
    reporter: crate::cli::term_verbosity::Reporter,
) -> Result<()> {
    let invocation = resolve_invocation(args.manifest_path.as_deref())?;
    let explain_selection =
        invocation.scope(build_workspace_selection(&args.workspace_selection))?;
    let manifest_path = invocation.manifest_path;
    let crate::cli::workspace_prep::WorkspacePrep {
        effective_config,
        active_patches,
        graph,
    } = crate::cli::workspace_prep::load_workspace_and_patches(
        &manifest_path,
        args.no_patches,
        reporter,
    )?;

    let lockfile_path = lockfile_path_for(&manifest_path);
    let lockfile = read_optional_lockfile(&lockfile_path)?;

    let request = build_selection_request(
        &args.selection.features,
        args.selection.all_features,
        args.selection.no_default_features,
    );
    let resolved_selection =
        cabin_workspace::resolve_package_selection(&graph, &explain_selection)?;
    let platform = args.toolchain.platform();
    let feature_resolution = compute_feature_resolution(
        &graph,
        &resolved_selection,
        &request,
        Some(&platform),
        &std::collections::BTreeSet::new(),
    )?;
    let build_machine = cabin_core::TargetPlatform::current();
    let build_features = cabin_feature::resolve_build_context_features(
        &graph,
        &feature_resolution,
        Some(&platform),
        Some(&build_machine),
    )?;
    crate::cli::patch::validate_patch_versions(
        &graph,
        &active_patches,
        feature_resolution.included.union(&build_features.included),
    )?;

    let explanation = match &args.command {
        ExplainCommand::Package { name } => {
            let enabled_optional_deps = crate::cli::enabled_optional_deps_by_package;
            let (target, build) = (
                enabled_optional_deps(&feature_resolution),
                enabled_optional_deps(&build_features),
            );
            let exp = cabin_explain::explain_package(
                &graph,
                &resolved_selection.packages,
                name,
                Some(&active_patches),
                lockfile.as_ref(),
                Some(cabin_explain::PathScope {
                    target: cabin_explain::PathContext {
                        platform: &platform,
                        enabled_optional_deps: &target,
                    },
                    build: cabin_explain::PathContext {
                        platform: &build_machine,
                        enabled_optional_deps: &build,
                    },
                }),
            )?;
            cabin_explain::Explanation::Package(exp)
        }
        ExplainCommand::Target { name } => {
            let exp = cabin_explain::explain_target(&graph, &resolved_selection.packages, name)?;
            cabin_explain::Explanation::Target(exp)
        }
        ExplainCommand::Source { name } => {
            let exp = cabin_explain::explain_source(
                &graph,
                name,
                Some(&active_patches),
                lockfile.as_ref(),
                &effective_config.source_replacements,
            )?;
            cabin_explain::Explanation::Source(exp)
        }
        ExplainCommand::Feature { query } => {
            let query = &super::names_without_credentials(query).into_owned();
            // Split on the last `/` to mirror `explain_feature`:
            // the package part of the query may itself be scoped.
            let pkg_name = query
                .rsplit_once('/')
                .map_or_else(|| query.clone(), |(p, _)| p.to_owned());
            let view = if let Some(idx) = graph.index_of(&pkg_name) {
                // A package only build dependencies reach has the
                // features of its build for the build machine.
                let features = if feature_resolution.included.contains(&idx) {
                    &feature_resolution
                } else {
                    &build_features
                };
                let enabled = features.for_package(idx).enabled_features.clone();
                Some(cabin_explain::cabin_feature_per_package_view::FeatureView { enabled })
            } else {
                None
            };
            let exp = cabin_explain::explain_feature(&graph, view.as_ref(), query)?;
            cabin_explain::Explanation::Feature(exp)
        }
        ExplainCommand::BuildConfig { name } => {
            let inspection = crate::cli::build_prep::resolve_inspection_prep(
                &graph,
                args.profile.as_deref(),
                &args.toolchain,
                &platform,
                &effective_config,
                reporter,
            )?;
            let manifest_compiler_wrapper = workspace_compiler_wrapper_settings(&graph);
            let cli_compiler_wrapper = compiler_wrapper_override_from_args(&args.toolchain)?;
            let prep = crate::cli::build_prep::resolve_build_prep(
                crate::cli::build_prep::BuildConfigInputs {
                    graph: &graph,
                    platform: &platform,
                    target: args.toolchain.target.as_ref().map(|t| t.target.as_str()),
                    sysroot: inspection
                        .sysroot
                        .as_ref()
                        .and_then(|choice| choice.written.as_deref()),
                    toolchain: &inspection.toolchain,
                    detection: inspection.detection.as_ref(),
                    cli_compiler_wrapper,
                    manifest_compiler_wrapper: manifest_compiler_wrapper.as_ref(),
                    effective_config: &effective_config,
                    profile: &inspection.profile,
                    feature_resolution: &feature_resolution,
                    reporter,
                },
            )?;
            // Only the package asked about needs the build context's answer.
            let build_machine_only = graph
                .index_of(name)
                .filter(|idx| {
                    build_features.included.contains(idx)
                        && !feature_resolution.included.contains(idx)
                })
                .into_iter()
                .collect();
            let (_, configurations) = crate::cli::build_prep::resolve_inspection_configurations(
                &crate::cli::build_prep::InspectionConfigInputs {
                    graph: &graph,
                    effective_config: &effective_config,
                    features: &feature_resolution,
                    build_features: &build_features,
                    build_machine_only: &build_machine_only,
                    build_machine: &build_machine,
                    cross: args.toolchain.target.is_some(),
                    profile: &inspection.profile,
                    toolchain: &inspection.toolchain,
                    detection: inspection.detection.as_ref(),
                    toolchain_summary: &prep.toolchain_summary,
                    compiler_wrapper: prep.compiler_wrapper.as_ref(),
                    no_pch: args.toolchain.no_pch,
                    reporter,
                },
                prep.build_flags,
            )?;
            let config = cabin_explain::explain_build_config(&configurations, &graph, name)?;
            // Rendered outside `Explanation` so the JSON matches
            // the `configuration` blocks of `cabin metadata`.
            return render_build_config(args.format, name, config);
        }
    };

    match args.format {
        ResolveFormat::Human => {
            // Plain text quoting registry and manifest values; its line
            // breaks are layout.
            let rendered = cabin_explain::render_explanation_human(&explanation);
            crate::print_stdout(format_args!(
                "{}",
                cabin_core::escape_control_chars_keeping_lines(&rendered)
            ))?;
        }
        ResolveFormat::Json => {
            crate::print_pretty_json(&explanation, "failed to serialize explanation as JSON")?;
        }
    }
    Ok(())
}

fn render_build_config(
    format: ResolveFormat,
    name: &str,
    config: &cabin_core::BuildConfiguration,
) -> Result<()> {
    match format {
        ResolveFormat::Json => {
            let mut map = serde_json::Map::new();
            map.insert(
                "kind".to_owned(),
                serde_json::Value::String("build-config".to_owned()),
            );
            map.insert(
                "package".to_owned(),
                serde_json::Value::String(name.to_owned()),
            );
            map.insert("configuration".to_owned(), config.as_json());
            crate::print_pretty_json(
                &serde_json::Value::Object(map),
                "failed to serialize build-config explanation",
            )?;
        }
        ResolveFormat::Human => {
            outln!("package: {name}")?;
            outln!("profile: {}", config.profile.name)?;
            if let Some(c) = &config.language.c {
                outln!("c standard: {} ({})", c.standard, c.source.as_key())?;
            }
            if let Some(cxx) = &config.language.cxx {
                outln!("cxx standard: {} ({})", cxx.standard, cxx.source.as_key())?;
            }
            outln!("fingerprint: {}", config.fingerprint)?;
            // Stay terse - JSON is the contract for tooling.
        }
    }
    Ok(())
}
