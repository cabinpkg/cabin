//! Orchestration for `cabin tidy`.
//!
//! Translates the CLI flag bundle into the typed inputs the
//! shared crates accept and routes their outcomes back to the
//! reporter.  Source discovery is reused verbatim from
//! `cabin-source-discovery`; build planning lives in `cabin-build`
//! and `cabin-ninja` writes the compile database; clang-tidy
//! invocation lives in `cabin-tidy`.  No source-walking,
//! compile-database generation, or `run-clang-tidy` command-line
//! construction lives in this file.
//!
//! `cabin tidy` is the only Cabin command that needs a
//! `compile_commands.json` to do its job, so this module is also
//! the only place that calls `cabin_build::plan` outside the
//! build / run / test pipeline.  The planner is run *without*
//! invoking Ninja: clang-tidy reads the JSON compilation database
//! directly and a build is unnecessary for analysis.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::Args;

use cabin_build::{PlanRequest, plan, select_all_targets};
use cabin_core::{DependencySource, SelectionRequest, TargetKind, TargetPlatform, Verbosity};
use cabin_tidy::{
    ExitStatusKind, TidyMode, TidyReport, TidyRequest, TidyVerbosity, resolve_tidy_executable,
    run_tidy,
};
use cabin_workspace::PackageGraph;

use crate::cli::source_tooling::{
    absolutize, describe_packages, discover_selected_sources, display_workspace_relative,
    ensure_inside_workspace, package_selection_from_flags,
};
use crate::cli::term_verbosity::Reporter;
use crate::plural;

/// `cabin tidy` argument bundle.
///
/// Field doc-comments are picked up by clap and rendered in
/// `cabin tidy --help`; keep them user-focused.
#[derive(Debug, Args)]
pub(crate) struct TidyArgs {
    /// Path to the cabin.toml manifest.  Same precedence rules
    /// as `cabin build`: when omitted, Cabin walks upward from
    /// the current directory to find the nearest manifest.
    #[arg(short = 'm', long, value_name = "PATH")]
    pub manifest_path: Option<PathBuf>,

    /// Build output directory for the generated compile database.
    /// Same precedence rules as `cabin build`: `--build-dir` >
    /// `CABIN_BUILD_DIR` > `[paths] build-dir` config setting >
    /// `build` in the workspace root.
    #[arg(long, value_name = "PATH")]
    pub build_dir: Option<PathBuf>,

    /// Apply the fixes clang-tidy suggests.  Off by default;
    /// Cabin never rewrites your sources unless this flag is
    /// passed explicitly.
    #[arg(long)]
    pub fix: bool,

    /// Exclude one file or directory from the analysis.  May be
    /// repeated.  Paths are resolved against the current working
    /// directory.
    #[arg(long, value_name = "PATH")]
    pub exclude: Vec<PathBuf>,

    /// Disable VCS ignore handling so files that are normally
    /// hidden by `.gitignore` are also analyzed.  Cabin's
    /// built-in build / cache / vendor exclusions still apply.
    #[arg(long)]
    pub no_ignore_vcs: bool,

    /// Analyze every workspace member.  Cannot be combined with
    /// `--package` or `--default-members`.
    #[arg(long, conflicts_with_all = &["package", "default_members"])]
    pub workspace: bool,

    /// Analyze the named workspace package.  Repeat the flag to
    /// select multiple packages.  Errors when a name is not a
    /// workspace member.
    #[arg(
        long = "package",
        short = 'p',
        value_name = "PACKAGE",
        value_parser = crate::cli::parse_package_name
    )]
    pub package: Vec<String>,

    /// Analyze `[workspace.default-members]`.  Errors when the
    /// workspace declares no default-members.
    #[arg(long, conflicts_with_all = &["workspace", "package"])]
    pub default_members: bool,

    /// Number of parallel `clang-tidy` instances to run.  Same
    /// precedence chain as `cabin build`: this flag wins over
    /// `CABIN_BUILD_JOBS`, then the `[build] jobs` config
    /// setting, then the backend's own default.
    #[arg(short = 'j', long = "jobs", value_name = "N")]
    pub jobs: Option<cabin_core::BuildJobs>,

    /// Analyze each source without its target's precompiled header
    /// ahead of it (`c-pch`, `cxx-pch`).
    #[arg(long)]
    pub no_pch: bool,
}

/// Entry point invoked by the top-level dispatcher.
pub(crate) fn tidy(args: &TidyArgs, reporter: Reporter) -> Result<ExitCode> {
    let invocation = crate::cli::resolve_invocation(args.manifest_path.as_deref())?;
    let workspace_selection = invocation.scope(package_selection_from_flags(
        args.workspace,
        &args.package,
        args.default_members,
    ))?;
    let manifest_path = invocation.manifest_path;
    let crate::cli::workspace_prep::WorkspacePrep {
        effective_config,
        graph,
        active_patches,
    } = crate::cli::workspace_prep::load_workspace_and_patches(&manifest_path, false)?;
    // Tidy analyzes test and example targets, so the selected packages'
    // dev dependencies are active as in `cabin test`.
    let (graph, dev_for) = crate::cli::workspace_prep::probe_workspace(
        &manifest_path,
        graph,
        &workspace_selection,
        &active_patches.workspace_sources(),
        true,
    )?;

    let resolved_selection =
        cabin_workspace::resolve_package_selection(&graph, &workspace_selection)?;
    if args.fix {
        for &idx in &resolved_selection.packages {
            ensure_inside_workspace(&manifest_path, &graph.packages[idx].manifest_path)?;
        }
    }
    let selection_request = SelectionRequest::default();
    let platform = TargetPlatform::current();
    let feature_resolution = crate::cli::compute_feature_resolution(
        &graph,
        &resolved_selection,
        &selection_request,
        Some(&platform),
        &dev_for,
    )?;
    if !active_patches.is_empty() {
        let included =
            crate::cli::included_in_either_context(&graph, &feature_resolution, &platform)?;
        crate::cli::patch::validate_patch_versions(&graph, &active_patches, &included)?;
    }

    // `cabin tidy` does not run the artifact pipeline or load
    // extracted registry manifests, so selected packages with
    // versioned dependencies cannot be planned accurately here.
    // Scope this check to the selected closure so an unrelated
    // workspace member does not block `cabin tidy -p <name>`.
    if let Some(name) =
        first_selected_versioned_dependency_package_name(&graph, &feature_resolution)
    {
        bail!(
            "package `{name}` declares versioned registry dependencies; `cabin tidy` does not run the artifact pipeline, so registry-backed selections are not supported"
        );
    }

    // Match `cabin build` / `cabin fmt`'s build-directory
    // resolution so the walker excludes whatever
    // directory `cabin build` would have written into.
    let build_dir = super::config::resolve_build_dir(
        args.build_dir.as_deref(),
        &effective_config,
        &graph.root_dir,
    )?;

    let cwd = std::env::current_dir().context("failed to determine current directory")?;
    let absolute_excludes: Vec<PathBuf> =
        args.exclude.iter().map(|p| absolutize(&cwd, p)).collect();

    let executable = resolve_tidy_executable(|key| std::env::var_os(key));
    let tidy_verbosity = match reporter.verbosity() {
        Verbosity::Quiet | Verbosity::Normal => TidyVerbosity::Normal,
        Verbosity::Verbose | Verbosity::VeryVerbose => TidyVerbosity::Verbose,
    };

    let mode = if args.fix {
        TidyMode::Fix
    } else {
        TidyMode::Check
    };

    // `--fix` needs no serialization: `run-clang-tidy` has each
    // clang-tidy instance export its fixes and applies them all once
    // every instance has finished.
    let jobs = crate::cli::config::resolve_build_jobs(args.jobs, &effective_config)?;

    // Short-circuit before asking the planner to do anything: a
    // workspace whose selected packages declare no C/C++ targets
    // has nothing to analyze, and `cabin_build::plan` would
    // otherwise bail with `EmptySelectedPackages`.  Mirrors the
    // "no files to check" path used by other source tools.
    let selected_indices: BTreeSet<usize> = resolved_selection.packages.iter().copied().collect();
    if !any_cpp_targets(&graph, &selected_indices) {
        reporter.status("Checked", format_args!("no C/C++ source files"));
        return Ok(ExitCode::SUCCESS);
    }

    let toolchain_selection = cabin_core::ToolchainSelection::default();
    let toolchain = crate::cli::resolve_toolchain_layered(
        &graph,
        &toolchain_selection,
        &effective_config,
        &platform,
    )?;

    let manifest_profiles = crate::cli::workspace_profile_definitions(&graph);
    let profile_selection = cabin_core::ProfileSelection::default_dev();
    let profile = cabin_core::resolve_profile(&profile_selection, &manifest_profiles)?;

    // Detect before resolving flags so `cfg(cc/cxx = ...)` profile
    // layers observe the same identities the build commands use, and
    // spell the compile database in the *resolved* compiler's dialect,
    // matching `cabin build` - otherwise a user-selected GNU toolchain
    // on Windows would get MSVC-flagged commands clang-tidy cannot
    // consume. `cabin tidy` drives clang-tidy, not the compiler, so
    // detection stays fail-soft: on failure the dialect falls back to
    // the host default and compiler cfg conditions evaluate as
    // `unknown`.
    let (detection_report, apple_sdk) = cabin_toolchain::detect_toolchain_and_apple_sdk(
        &toolchain,
        &platform,
        std::env::var_os("SDKROOT").as_deref(),
        &cabin_toolchain::ProcessRunner,
    )
    .map_or((None, None), |(report, apple_sdk)| {
        (Some(report), apple_sdk)
    });
    let dialect = detection_report
        .as_ref()
        .map_or_else(cabin_build::Dialect::host_default, |report| {
            cabin_build::Dialect::from_compiler_kind(report.lead().identity.kind)
        });

    let language_standards = crate::cli::resolve_per_package_language_standards(&graph);
    let (build_flags, standard_flag_conflicts) = crate::cli::resolve_per_package_build_flags(
        &graph,
        &profile,
        &platform,
        &feature_resolution,
        detection_report.as_ref(),
    );
    // Feature resolution's `included` set is the closure through edges
    // active on this platform; the graph also holds other platforms' edges.
    let selected_closure = &feature_resolution.included;
    let build_flags = crate::cli::augment_build_flags(&graph, build_flags, reporter)?;

    // The planner's default selection only emits compile commands
    // for default-buildable kinds (library, header-only, executable),
    // which excludes test and example sources that `cabin fmt` does
    // cover, so enumerate every target kind explicitly.
    // Feature-gated targets are skipped like the default build
    // enumeration skips them: tidy analyzes what would build under
    // the default feature set.
    let enabled_features = crate::cli::enabled_features_by_package(&feature_resolution);
    let (tidy_selectors, gated) =
        select_all_targets(&graph, &resolved_selection.packages, &enabled_features);
    // Every target gated off is a dead end, not a clean pass: an
    // empty explicit selection would plan an empty compile database
    // and end in a misleading "no C/C++ source files" success.
    if tidy_selectors.is_empty() && !gated.is_empty() {
        bail!(cabin_build::BuildError::AllTidyTargetsRequireFeatures { gated });
    }

    // No build script runs here.  A lookup that fails counts as no
    // script, and the planner refuses a library without a source when
    // the plan reaches it, as it does in a package without a script.
    let scripted: BTreeSet<usize> = selected_closure
        .iter()
        .copied()
        .filter(|&idx| {
            <&camino::Utf8Path>::try_from(graph.packages[idx].manifest_dir.as_path())
                .is_ok_and(|root| matches!(cabin_build_script::find(root), Ok(Some(_))))
        })
        .collect();
    let supplied = cabin_build::libraries_left_to_build_scripts(&graph, &scripted, &platform);

    let profile_build_root = cabin_build::layout::profile_dir(&build_dir, &profile.name);
    let locks = super::ninja::lock_for_probes(&graph, &build_dir, &profile_build_root, reporter)?;
    let plan_graph = plan(&PlanRequest {
        graph: &graph,
        toolchain: &toolchain,
        cxx_identity: detection_report
            .as_ref()
            .and_then(|r| r.cxx.as_ref())
            .map(|cxx| &cxx.identity),
        include_dirs: super::build_prep::include_dirs,
        build_flags: &build_flags,
        language_standards: &language_standards,
        standard_flag_conflicts: &standard_flag_conflicts,
        build_scripts: &[],
        build_script_outputs: &supplied,
        build_dir: build_dir.clone(),
        platform: TargetPlatform::current(),
        clang_target: None,
        // The compile database `cabin build` writes names the same SDK.
        sysroot: apple_sdk,
        build_context: false,
        profile: profile.clone(),
        selected: Some(tidy_selectors),
        selected_packages: Some(&resolved_selection.packages),
        compiler_wrapper: None,
        dialect,
        // Tidy writes no archive commands.
        archiver_windows_rsp_quoting: false,
        zc_cplusplus: detection_report
            .as_ref()
            .and_then(|report| report.cxx.as_ref())
            .is_some_and(|cxx| cxx.identity.zc_cplusplus()),
        // Mirrors the fail-soft dialect fallback above: without a
        // detection report tidy cannot know the `cl` version, so it
        // conservatively spells dependency includes as plain `/I`.
        msvc_external_includes: detection_report.as_ref().is_some_and(|report| {
            cabin_build::msvc_external_includes_supported(
                report,
                cabin_build::collect_requested_standards(
                    &graph,
                    selected_closure,
                    &language_standards,
                    &dev_for,
                )
                .has_c_sources(),
            )
        }),
        clang_cl: detection_report
            .as_ref()
            .map_or_default(cabin_build::clang_cl_languages),
        gcc: detection_report
            .as_ref()
            .map_or_default(cabin_build::gcc_languages),
        modules: match &detection_report {
            Some(report) => cabin_toolchain::module_support(report)
                .and_then(cabin_toolchain::tidy_module_support),
            None => Err("Cabin does not know its C++ compiler".to_owned()),
        },
        std_module: cabin_toolchain::standard_module,
        std_runtime: cabin_toolchain::standard_runtime,
        pch: (!args.no_pch).then(|| {
            detection_report
                .as_ref()
                .map_or_default(cabin_build::pch_formats)
        }),
        enabled_features: Some(&enabled_features),
        enabled_optional_deps: Some(&crate::cli::enabled_optional_deps_by_package(
            &feature_resolution,
        )),
        standard_compat: false,
        export: false,
    })?;
    cabin_build::validate_compile_standards(&plan_graph)?;
    if plan_graph.actions.iter().any(|action| {
        matches!(action, cabin_build::BuildAction::Compile(compile) if compile.header_map.is_some())
    }) {
        bail!(
            "clang-tidy cannot read the header units GCC and MSVC compile; set `CXX` to the LLVM Clang release of clang-tidy for both `cabin build` and `cabin tidy`"
        );
    }

    // Held until clang-tidy exits: a build of this profile meanwhile would
    // replace the compile database clang-tidy reads.
    let _locks = match locks {
        Some(locks) => locks,
        None => super::ninja::lock_directories(&graph, &build_dir, &profile_build_root, reporter)?,
    };
    let compile_db_path = profile_build_root.join("compile_commands.json");
    cabin_ninja::write_compile_commands(&compile_db_path, &plan_graph)?;

    // Keep the discovered sources that have an entry in the compile
    // database, spelled as that entry's `file`: `clang-tidy` cannot
    // analyze a file without a compile command, and `run-clang-tidy`
    // selects entries by that spelling, which canonicalization can
    // change (Windows' `\\?\` prefix, a `./` in a manifest source).
    let discovered = discover_selected_sources(
        &graph,
        &selected_indices,
        &build_dir,
        &absolute_excludes,
        !args.no_ignore_vcs,
    )?;
    let compile_db_files: BTreeMap<PathBuf, &Path> = plan_graph
        .compile_commands
        .iter()
        .map(|cc| {
            (
                canonicalize_or_self(cc.file.as_std_path()),
                cc.file.as_std_path(),
            )
        })
        .collect();
    let files: Vec<PathBuf> = discovered
        .into_iter()
        .filter_map(|file| compile_db_files.get(&canonicalize_or_self(&file)))
        .map(|file| file.to_path_buf())
        .collect();

    let mut selected_names: Vec<String> = resolved_selection
        .packages
        .iter()
        .map(|&idx| graph.packages[idx].package.name.as_str().to_owned())
        .collect();
    selected_names.sort();

    if files.is_empty() {
        reporter.status(
            "Checked",
            format_args!(
                "no C/C++ source files in {}",
                describe_packages(&selected_names)
            ),
        );
        return Ok(ExitCode::SUCCESS);
    }

    reporter.verbose(format_args!(
        "cabin: running clang-tidy for {}",
        describe_packages(&selected_names),
    ));
    reporter.verbose(format_args!(
        "cabin: tidying {} file{} across {}",
        files.len(),
        plural(files.len()),
        describe_packages(&selected_names),
    ));
    reporter.verbose(format_args!(
        "cabin: compile database = {}",
        compile_db_path.display(),
    ));
    if let Some(jobs) = jobs {
        reporter.verbose(format_args!("cabin: jobs = {}", jobs.get()));
    }
    reporter.very_verbose(format_args!(
        "cabin: running `{} -p {}{}{} <{} file{}>`",
        executable.to_string_lossy(),
        profile_build_root.display(),
        match mode {
            TidyMode::Fix => " -fix",
            TidyMode::Check => "",
        },
        match (tidy_verbosity, jobs) {
            (TidyVerbosity::Normal, Some(j)) => format!(" -quiet -j {}", j.get()),
            (TidyVerbosity::Normal, None) => " -quiet".to_owned(),
            (TidyVerbosity::Verbose, Some(j)) => format!(" -j {}", j.get()),
            (TidyVerbosity::Verbose, None) => String::new(),
        },
        files.len(),
        plural(files.len()),
    ));
    for file in &files {
        reporter.very_verbose(format_args!(
            "  {}",
            display_workspace_relative(&graph.root_dir, file),
        ));
    }

    let tidy_request = TidyRequest {
        executable,
        compile_database_dir: profile_build_root,
        files,
        mode,
        jobs,
        verbosity: tidy_verbosity,
    };

    match run_tidy(&tidy_request) {
        Ok(TidyReport::Tidied { files_processed }) => {
            reporter.status(
                "Checked",
                format_args!("{} file{}", files_processed, plural(files_processed)),
            );
            Ok(ExitCode::SUCCESS)
        }
        Ok(TidyReport::NoFiles) => {
            // Unreachable: `run_tidy` returns this only for an empty
            // file list, which returned above.
            Ok(ExitCode::SUCCESS)
        }
        Ok(TidyReport::TidyFailed {
            status,
            files_processed,
        }) => {
            reporter.status(
                "Failed",
                format_args!(
                    "clang-tidy on {} ({}, {} file{})",
                    describe_packages(&selected_names),
                    describe_status(&status),
                    files_processed,
                    plural(files_processed),
                ),
            );
            Ok(ExitCode::FAILURE)
        }
        Err(err) => bail!(err.to_string()),
    }
}

/// Best-effort path canonicalization.  When the file does not
/// exist or canonicalization otherwise fails, returns the input
/// unchanged so the caller still has a usable absolute path.
/// Source-discovery and the planner both produce absolute paths
/// already; this only normalizes symlink resolution so the
/// per-side comparison sees the same bytes.
fn canonicalize_or_self(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Whether any selected package declares a target (every
/// [`TargetKind`] is a C/C++ kind).
fn any_cpp_targets(graph: &PackageGraph, selected: &BTreeSet<usize>) -> bool {
    selected.iter().any(|&idx| {
        graph.packages[idx]
            .package
            .targets
            .iter()
            .any(|t| TargetKind::all().contains(&t.kind))
    })
}

/// Find the first package feature resolution includes that declares
/// an active versioned registry dependency.  Used to surface an
/// actionable error instead of letting `cabin_build::plan` fail with a
/// confusing downstream message.
fn first_selected_versioned_dependency_package_name(
    graph: &PackageGraph,
    features: &cabin_feature::FeatureResolution,
) -> Option<String> {
    let platform = TargetPlatform::current();
    let mut hits: BTreeSet<&str> = BTreeSet::new();
    for &idx in &features.included {
        let pkg = &graph.packages[idx];
        for dep in &pkg.package.dependencies {
            if dep.kind == cabin_core::DependencyKind::Normal
                && dep.matches_platform(&platform)
                && (!dep.optional || features.is_optional_dep_enabled(idx, dep.name.as_str()))
                && matches!(dep.source, DependencySource::Version(_))
            {
                hits.insert(pkg.package.name.as_str());
            }
        }
    }
    hits.into_iter().next().map(str::to_owned)
}

fn describe_status(status: &ExitStatusKind) -> String {
    match status {
        ExitStatusKind::Code(c) => format!("exit code {c}"),
        ExitStatusKind::Signal(s) => format!("signal {s}"),
        ExitStatusKind::Unknown => "unknown status".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use cabin_core::{Package, PackageName, Target, TargetName};
    use cabin_workspace::{PackageKind, WorkspacePackage};

    fn graph_with_single_target(kind: TargetKind) -> PackageGraph {
        let target = Target {
            name: TargetName::new("only").unwrap(),
            kind,
            sources: Vec::new(),
            include_dirs: Vec::new(),
            defines: Vec::new(),
            deps: Vec::new(),
            required_features: Vec::new(),
            language: Default::default(),
            links: None,
            interface_defines: Vec::new(),
            conditional_sources: Vec::new(),
            conditional_interface_defines: Vec::new(),
            instruction_sets: std::collections::BTreeMap::new(),
            fp_contract: None,
            float_store: false,
            strict_aliasing: true,
            wrapv: false,
            objc_arc: false,
            header_units: std::collections::BTreeMap::new(),
            pch: cabin_core::PrecompiledHeaders::default(),
        };
        let package = Package::new(
            PackageName::new("demo").unwrap(),
            semver::Version::parse("0.1.0").unwrap(),
            vec![target],
            Vec::new(),
        )
        .unwrap();
        PackageGraph {
            root_manifest_path: PathBuf::from("demo/cabin.toml"),
            root_dir: PathBuf::from("demo"),
            is_workspace_root: false,
            root_package: Some(0),
            root_settings: Default::default(),
            primary_packages: vec![0],
            default_members: vec![0],
            excluded_members: Vec::new(),
            packages: vec![WorkspacePackage {
                package,
                manifest_path: PathBuf::from("demo/cabin.toml"),
                manifest_dir: PathBuf::from("demo"),
                deps: Vec::new(),
                kind: PackageKind::Local,
            }],
        }
    }

    #[test]
    fn any_cpp_targets_detects_test_only_package() {
        let graph = graph_with_single_target(TargetKind::Test);
        let selected: BTreeSet<usize> = [0].into_iter().collect();
        assert!(
            any_cpp_targets(&graph, &selected),
            "test must count as a C/C++ target for `cabin tidy`",
        );
    }

    #[test]
    fn any_cpp_targets_detects_example_only_package() {
        let graph = graph_with_single_target(TargetKind::Example);
        let selected: BTreeSet<usize> = [0].into_iter().collect();
        assert!(
            any_cpp_targets(&graph, &selected),
            "example must count as a C/C++ target for `cabin tidy`",
        );
    }

    #[test]
    fn any_cpp_targets_still_detects_library() {
        let graph = graph_with_single_target(TargetKind::Library);
        let selected: BTreeSet<usize> = [0].into_iter().collect();
        assert!(any_cpp_targets(&graph, &selected));
    }
}
