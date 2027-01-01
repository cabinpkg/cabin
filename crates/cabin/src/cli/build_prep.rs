//! Shared build-configuration preamble for the commands that resolve
//! a [`cabin_core::BuildConfiguration`] per package: `build`, `check`,
//! `run`, `test`, `install`, the publish verifier, and `cabin explain
//! build-config`.
//!
//! Each of those commands derives, from an already-resolved toolchain
//! and profile, the per-package build flags and the compiler
//! wrapper, then folds them into a [`cabin_core::ToolchainSummary`].
//! [`resolve_build_prep`] is the single home for that fail-hard
//! sequence so a change to how those inputs are assembled lands in one
//! place.  `cabin explain build-config` threads [`BuildPrep`] into
//! [`resolve_inspection_configurations`].
//!
//! Scope: [`resolve_build_prep`] owns only the part *after* the
//! caller has resolved (and, for the building commands, detected /
//! validated) the toolchain and chosen the profile.
//! [`prepare_workspace`] + [`build_prepared`] extend the pipeline for
//! the building commands (`build` / `check` / `run` / `test` /
//! `install`): they own the whole shared preamble - workspace
//! resolution, the artifact pipeline, toolchain, profile, features,
//! build scripts, planning, the post-plan standards gates, and the
//! Ninja run - parameterized on [`DevActivation`] and whether the
//! build context is prepared; command-specific target selection and
//! execution stay at the call sites.  The publish verifier enters through
//! [`prepare_workspace_with`] with its batch's candidates, and `cabin
//! tree --resolved` runs only the workspace resolution,
//! [`resolve_workspace`].  `cabin metadata` is
//! intentionally not a caller of [`resolve_build_prep`]: it resolves
//! the wrapper fail-*soft* and must keep it.  [`resolve_inspection_prep`]
//! is the read-only commands' fail-soft profile / toolchain / detection
//! step, shared by `cabin metadata` and `cabin explain build-config`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use cabin_workspace::{PackageGraph, loader::needs_registry_reload};

use crate::cli::term_verbosity::Reporter;
use crate::cli::workspace_prep::WorkspacePrep;

/// Inputs to [`resolve_build_prep`].  The caller supplies the
/// already-resolved toolchain and profile; the helper owns the flag /
/// wrapper / summary derivation.
pub(crate) struct BuildConfigInputs<'a> {
    pub graph: &'a cabin_workspace::PackageGraph,
    pub platform: &'a cabin_core::TargetPlatform,
    /// The `--target` triple, folded into the configuration fingerprint.
    pub target: Option<&'a str>,
    /// The sysroot as the user wrote it, folded into the configuration
    /// fingerprint; `None` for none or a detected SDK.
    pub sysroot: Option<&'a str>,
    pub toolchain: &'a cabin_core::ResolvedToolchain,
    /// Toolchain detection report.  `Some` for the building commands
    /// (fail-hard detection already ran); `None` only when a
    /// fail-soft caller could not detect - compiler cfg conditions
    /// then evaluate as `unknown`.
    pub detection: Option<&'a cabin_core::ToolchainDetectionReport>,
    /// `--compiler-wrapper` / `--no-compiler-wrapper` override, already
    /// parsed from the command's toolchain args.
    pub cli_compiler_wrapper: Option<cabin_core::CompilerWrapperRequest>,
    pub manifest_compiler_wrapper: Option<&'a cabin_core::CompilerWrapperRequest>,
    pub effective_config: &'a cabin_config::EffectiveConfig,
    pub profile: &'a cabin_core::ResolvedProfile,
    /// Resolved features for the selected closure.  Gates each
    /// package's `[target.'cfg(feature = "...")'.profile]` flag
    /// layers; must be computed before this preamble so the build
    /// flags observe the selected feature set.
    pub feature_resolution: &'a cabin_feature::FeatureResolution,
    pub reporter: Reporter,
}

/// The resolved per-package flags, compiler wrapper, and the
/// toolchain summary they fold into.  The caller feeds
/// `toolchain_summary` + `build_flags` into
/// [`resolve_inspection_configurations`], or threads `build_flags` +
/// `compiler_wrapper` into the planner.
pub(crate) struct BuildPrep {
    pub build_flags: HashMap<usize, cabin_core::ResolvedProfileFlags>,
    /// Standard-flag conflict candidates per package, detected on
    /// the pre-augmentation manifest flags.  Threaded into
    /// `PlanRequest` so the planner can record violations for the
    /// compiles each candidate's scope covers.
    pub standard_flag_conflicts: HashMap<usize, Vec<cabin_core::StandardFlagConflict>>,
    pub compiler_wrapper: Option<cabin_core::ResolvedCompilerWrapper>,
    pub toolchain_summary: cabin_core::ToolchainSummary,
}

/// Resolve per-package build flags and the compiler wrapper, and
/// fold them into a [`cabin_core::ToolchainSummary`].
///
/// Flag augmentation may emit reporter warnings.  Wrapper resolution
/// is silent on success and fatal on failure (a misbehaving wrapper
/// never silently bypasses caching).
#[allow(clippy::needless_pass_by_value)] // consumed: `cli_compiler_wrapper` is moved into the wrapper resolver
pub(crate) fn resolve_build_prep(inputs: BuildConfigInputs) -> Result<BuildPrep> {
    let (build_flags, standard_flag_conflicts) = resolve_per_package_build_flags(
        inputs.graph,
        inputs.profile,
        inputs.platform,
        inputs.feature_resolution,
        inputs.detection,
    );
    let build_flags = augment_build_flags(inputs.graph, build_flags, inputs.reporter)?;
    let compiler_wrapper = resolve_compiler_wrapper_layered(
        inputs.cli_compiler_wrapper,
        inputs.manifest_compiler_wrapper,
        inputs.effective_config,
        &inputs.graph.root_dir,
    )?;
    let mut toolchain_summary = cabin_core::ToolchainSummary::from_resolved_parts(
        inputs.toolchain,
        compiler_wrapper.as_ref(),
    );
    toolchain_summary.target = inputs.target.map(str::to_owned);
    toolchain_summary.sysroot = inputs.sysroot.map(str::to_owned);
    Ok(BuildPrep {
        build_flags,
        standard_flag_conflicts,
        compiler_wrapper,
        toolchain_summary,
    })
}

/// The profile and toolchain `cabin metadata` and `cabin explain
/// build-config` evaluate configurations against.
pub(crate) struct InspectionPrep {
    pub manifest_profiles: BTreeMap<cabin_core::ProfileName, cabin_core::ProfileDefinition>,
    pub profile: cabin_core::ResolvedProfile,
    pub toolchain: cabin_core::ResolvedToolchain,
    /// `None` when detection failed: the read-only commands are
    /// fail-soft so a misbehaving compiler does not block inspecting
    /// the rest of the workspace, and compiler cfg conditions then
    /// evaluate as `unknown` with no version.
    pub detection: Option<cabin_core::ToolchainDetectionReport>,
    pub sysroot: Option<SysrootChoice>,
}

/// Resolve the profile (`--profile`, no `--release` alias on the
/// read-only commands, then config, then `dev`) and the layered
/// toolchain, then detect it, downgrading a detection failure to a
/// warning.  Compiler-wrapper resolution stays with the callers:
/// `cabin metadata` tolerates its failure, `cabin explain
/// build-config` does not.
pub(crate) fn resolve_inspection_prep(
    graph: &PackageGraph,
    profile: Option<&str>,
    toolchain_args: &super::ToolchainSelectionArgs,
    platform: &cabin_core::TargetPlatform,
    effective_config: &cabin_config::EffectiveConfig,
    reporter: Reporter,
) -> Result<InspectionPrep> {
    let manifest_profiles = workspace_profile_definitions(graph);
    let profile_selection = profile_selection_from_flags(profile, false, effective_config)?;
    let profile = cabin_core::resolve_profile(&profile_selection, &manifest_profiles)?;
    let toolchain_selection = toolchain_selection_from_args(toolchain_args)?;
    let toolchain =
        resolve_toolchain_layered(graph, &toolchain_selection, effective_config, platform)?;
    let (detection, apple_sdk) =
        match detect_toolchain(&toolchain, toolchain_args, effective_config, platform) {
            Ok((report, apple_sdk)) => (Some(report), apple_sdk),
            Err(err) => {
                reporter.warning(format_args!(
                    "toolchain detection failed: {:#}",
                    anyhow::Error::new(err)
                ));
                (None, None)
            }
        };
    let sysroot = select_sysroot(
        toolchain_args,
        effective_config,
        platform,
        detection.as_ref(),
        apple_sdk,
    )?;
    Ok(InspectionPrep {
        manifest_profiles,
        profile,
        toolchain,
        detection,
        sysroot,
    })
}

/// What [`resolve_inspection_configurations`] reads beside the target
/// context's per-package flags.
pub(crate) struct InspectionConfigInputs<'a> {
    pub graph: &'a PackageGraph,
    pub effective_config: &'a cabin_config::EffectiveConfig,
    /// The target context's features.
    pub features: &'a cabin_feature::FeatureResolution,
    /// The build context's features.
    pub build_features: &'a cabin_feature::FeatureResolution,
    /// The packages to report in the build context: ones only build
    /// dependencies reach.
    pub build_machine_only: &'a BTreeSet<usize>,
    pub build_machine: &'a cabin_core::TargetPlatform,
    /// Whether `--target` names the platform.
    pub cross: bool,
    pub profile: &'a cabin_core::ResolvedProfile,
    /// The target context's toolchain, detection, and summary.
    pub toolchain: &'a cabin_core::ResolvedToolchain,
    pub detection: Option<&'a cabin_core::ToolchainDetectionReport>,
    pub toolchain_summary: &'a cabin_core::ToolchainSummary,
    pub compiler_wrapper: Option<&'a cabin_core::ResolvedCompilerWrapper>,
    pub no_pch: bool,
    pub reporter: Reporter,
}

/// The per-package flags and configurations `cabin metadata` and
/// `cabin explain build-config` report.  Every package takes the target
/// context's (`build_flags`), except those in `build_machine_only`:
/// they take the build context's, as [`plan_build_context`] builds
/// them, with their own features, `cfg(...)` evaluated for the build
/// machine, and the build machine's tools, and with no `--target`
/// triple or sysroot.
pub(crate) fn resolve_inspection_configurations(
    inputs: &InspectionConfigInputs<'_>,
    mut build_flags: HashMap<usize, cabin_core::ResolvedProfileFlags>,
) -> Result<(
    HashMap<usize, cabin_core::ResolvedProfileFlags>,
    HashMap<usize, cabin_core::BuildConfiguration>,
)> {
    let graph = inputs.graph;
    let mut configurations = resolve_build_configurations(
        graph,
        inputs.features,
        inputs.profile,
        inputs.toolchain_summary,
        &build_flags,
        inputs.no_pch,
    )?;
    if inputs.build_machine_only.is_empty() {
        return Ok((build_flags, configurations));
    }
    // The build machine's tools are fail-soft, resolution included: a
    // machine that cannot build the build dependencies still inspects
    // them, and reports no tools for them.
    let (build_machine_toolchain, build_machine_detection);
    let (toolchain, detection) = if inputs.cross {
        build_machine_toolchain =
            resolve_build_machine_toolchain(graph, inputs.effective_config, inputs.build_machine)
                .map_err(|err| inputs.reporter.warning(format_args!("{err:#}")))
                .ok();
        build_machine_detection = build_machine_toolchain.as_ref().and_then(|toolchain| {
            cabin_toolchain::detect_toolchain(toolchain, &cabin_toolchain::ProcessRunner)
                .map_err(|err| {
                    inputs.reporter.warning(format_args!(
                        "toolchain detection failed for the build machine: {:#}",
                        anyhow::Error::new(err)
                    ));
                })
                .ok()
        });
        (
            build_machine_toolchain.as_ref(),
            build_machine_detection.as_ref(),
        )
    } else {
        (Some(inputs.toolchain), inputs.detection)
    };
    let (context_flags, _) = resolve_per_package_build_flags(
        graph,
        inputs.profile,
        inputs.build_machine,
        inputs.build_features,
        detection,
    );
    let mut context_flags = augment_build_context_flags(graph, context_flags, inputs.cross)?;
    let summary = toolchain.map_or_else(Default::default, |toolchain| {
        cabin_core::ToolchainSummary::from_resolved_parts(toolchain, inputs.compiler_wrapper)
    });
    let mut context_configurations = resolve_build_configurations(
        graph,
        inputs.build_features,
        inputs.profile,
        &summary,
        &context_flags,
        inputs.no_pch,
    )?;
    for idx in inputs.build_machine_only {
        build_flags.extend(context_flags.remove_entry(idx));
        configurations.extend(context_configurations.remove_entry(idx));
    }
    Ok((build_flags, configurations))
}

/// The sysroot a command builds with, and where it came from.
pub(crate) struct SysrootChoice {
    pub sysroot: cabin_core::Sysroot,
    /// `cli`, the config file's source, or `detected` for an Apple
    /// SDK Cabin found itself.
    pub source: &'static str,
    /// The choice as the user wrote it, which the configuration
    /// fingerprint hashes like a tool spec; `None` for a detected SDK,
    /// a local fact like a resolved tool path.
    pub written: Option<String>,
}

/// Detect `toolchain`, and the Apple SDK a sysroot would be discovered
/// as unless one is chosen explicitly.
fn detect_toolchain(
    toolchain: &cabin_core::ResolvedToolchain,
    toolchain_args: &super::ToolchainSelectionArgs,
    effective_config: &cabin_config::EffectiveConfig,
    platform: &cabin_core::TargetPlatform,
) -> Result<
    (
        cabin_core::ToolchainDetectionReport,
        Option<cabin_core::Sysroot>,
    ),
    cabin_toolchain::ToolchainDetectionFailure,
> {
    if explicit_sysroot(toolchain_args, effective_config).is_some() {
        let report = cabin_toolchain::detect_toolchain(toolchain, &cabin_toolchain::ProcessRunner)?;
        return Ok((report, None));
    }
    cabin_toolchain::detect_toolchain_and_apple_sdk(
        toolchain,
        platform,
        std::env::var_os("SDKROOT").as_deref(),
        &cabin_toolchain::ProcessRunner,
    )
}

/// `--sysroot`, else the config `[sysroot]` entry for `--target`: the
/// path, its source, and the choice as the user wrote it.
fn explicit_sysroot(
    toolchain_args: &super::ToolchainSelectionArgs,
    effective_config: &cabin_config::EffectiveConfig,
) -> Option<(PathBuf, &'static str, String)> {
    match &toolchain_args.sysroot {
        Some(path) => Some((path.clone(), "cli", path.to_string_lossy().into_owned())),
        None => toolchain_args
            .target
            .as_ref()
            .and_then(|target| effective_config.sysroots.get(&target.target))
            .map(|setting| {
                let source = super::config::config_value_source(setting.source).as_key();
                let written = setting.value.to_string();
                (setting.absolute().into_std_path_buf(), source, written)
            }),
    }
}

/// `--sysroot`, else the config `[sysroot]` entry for `--target`, else
/// the Apple SDK Apple Clang would use, `apple_sdk` from
/// [`detect_toolchain`].
/// Without a detection report, an explicit choice goes unchecked.
pub(crate) fn select_sysroot(
    toolchain_args: &super::ToolchainSelectionArgs,
    effective_config: &cabin_config::EffectiveConfig,
    platform: &cabin_core::TargetPlatform,
    detection: Option<&cabin_core::ToolchainDetectionReport>,
    apple_sdk: Option<cabin_core::Sysroot>,
) -> Result<Option<SysrootChoice>> {
    if let Some((path, source, written)) = explicit_sysroot(toolchain_args, effective_config) {
        // Ninja runs from the profile directory, and a relative
        // `CABIN_CONFIG` leaves a config entry relative too.
        let path = super::absolutise(&path)
            .with_context(|| format!("failed to resolve sysroot {}", path.display()))?;
        let path = camino::Utf8PathBuf::from_path_buf(path)
            .map_err(|path| anyhow::anyhow!("sysroot {} is not valid UTF-8", path.display()))?;
        let sysroot = cabin_toolchain::explicit_sysroot(path, platform, detection)?;
        return Ok(Some(SysrootChoice {
            sysroot,
            source,
            written: Some(written),
        }));
    }
    Ok(apple_sdk.map(|sysroot| SysrootChoice {
        sysroot,
        source: "detected",
        written: None,
    }))
}

/// Which packages' `[dev-dependencies]` a command activates.
#[derive(Clone, Copy)]
pub(crate) enum DevActivation {
    /// `cabin build` / `cabin run` selecting no test or example: dev
    /// deps stay declaration-only, matching the dev-dep activation
    /// rule.
    Disabled,
    /// `cabin test`, and a command that selects a test or an example:
    /// activate dev deps for the *selected* primary packages so
    /// their `[dev-dependencies]` reach the resolver / fetch
    /// pipeline.  Dev-deps never propagate transitively.
    SelectedPrimaries,
}

/// The CLI inputs `BuildArgs` / `RunArgs` / `TestArgs` share
/// verbatim, borrowed for one [`prepare_workspace`] call.
/// Command-specific knobs (`--jobs`, `--bin`, `--test`,
/// `--allow-no-tests`, trailing program args) stay on the caller.
pub(crate) struct WorkspacePipelineArgs<'a> {
    pub manifest_path: Option<&'a Path>,
    pub offline: bool,
    pub cache_dir: Option<&'a Path>,
    pub build_dir: Option<&'a Path>,
    pub locked: bool,
    pub frozen: bool,
    pub no_patches: bool,
    pub features: &'a [String],
    pub all_features: bool,
    pub no_default_features: bool,
    pub index_path: Option<&'a Path>,
    pub index_url: Option<&'a str>,
    pub profile: Option<&'a str>,
    pub release: bool,
    pub workspace_selection: &'a super::WorkspaceSelectionArgs,
    pub toolchain: &'a super::ToolchainSelectionArgs,
    pub dev: DevActivation,
    /// Whether the command builds the build context; `cabin check`
    /// checks only the selected packages' own sources, and builds it
    /// only where a build script has to run first.
    pub build_context: bool,
    /// `cabin install`: only the user's config files apply, and the
    /// lockfile is read but never written.
    pub install: bool,
}

/// Everything the shared preamble produces that the command tails
/// (target selection, planning, Ninja invocation, execution)
/// consume.
pub(crate) struct PreparedWorkspace {
    pub manifest_path: PathBuf,
    pub effective_config: cabin_config::EffectiveConfig,
    pub graph: cabin_workspace::PackageGraph,
    pub resolved_selection: cabin_workspace::ResolvedSelection,
    pub feature_resolution: cabin_feature::FeatureResolution,
    pub enabled_features: HashMap<usize, BTreeSet<String>>,
    pub enabled_optional_deps: HashMap<usize, BTreeSet<String>>,
    pub profile: cabin_core::ResolvedProfile,
    pub toolchain: cabin_core::ResolvedToolchain,
    pub detection_report: cabin_core::ToolchainDetectionReport,
    pub language_standards: HashMap<usize, cabin_core::ResolvedLanguageStandards>,
    pub approx_standards: cabin_build::RequestedStandards,
    pub prep: BuildPrep,
    /// The [`cabin_build::layout::platform_dir`] this build writes under.
    pub build_dir: PathBuf,
    /// The build directory itself: where the lock and the usage catalog
    /// live.
    pub build_root: PathBuf,
    pub ninja: PathBuf,
    pub lockfile_pinned: BTreeSet<(String, String)>,
    /// The checksum of each fetched registry archive, by package name
    /// and version.
    pub checksums: BTreeMap<(String, String), String>,
    pub dev_for: BTreeSet<String>,
    /// The platform `--target` selects, or the build machine.
    pub platform: cabin_core::TargetPlatform,
    /// See [`cabin_build::PlanRequest::clang_target`].
    pub clang_target: Option<String>,
    /// See [`cabin_build::PlanRequest::sysroot`].  The build context
    /// builds with the compilers' default.
    pub sysroot: Option<cabin_core::Sysroot>,
    /// Whether `sysroot` was configured (`--sysroot`, `[sysroot]`)
    /// rather than detected.
    pub configured_sysroot: bool,
    /// The `[runner]` config entry for the `--target` triple: the
    /// program and arguments `cabin run` / `cabin test` put before
    /// each executable they run; empty runs it directly.
    pub runner: Vec<String>,
    /// The build context, when the target context's packages declare
    /// build dependencies or the build runs a build script.
    pub build_context: Option<BuildContextPrep>,
    /// `cabin install` prepared the workspace.
    pub install: bool,
    /// `--no-pch`.
    pub no_pch: bool,
    /// The build scripts of the packages the build reaches, a registry
    /// package's only when its index entry declares it
    /// ([`find_build_scripts`]): each as its package's index, whether it
    /// prepares the package's build-context units, and its file.  Those
    /// preparing build-context units come first, and within a context a
    /// package's dependencies come before it.
    pub build_scripts: Vec<(usize, bool, &'static str)>,
}

/// What the build scripts that have run reported for the target
/// context's units, and for the build context's: indexed by
/// [`cabin_build::BuildScript::build_context`].
pub(crate) type BuildScriptOutputs = [HashMap<(usize, String), cabin_build::BuildScriptOutput>; 2];

impl PreparedWorkspace {
    /// Whether what this build links can be run: a `[runner]` runs it, or the
    /// build machine can.
    pub(crate) fn can_run_programs(&self) -> bool {
        !self.runner.is_empty() || self.platform.runs_on_build_machine()
    }

    /// The build context's toolchain when it is its own (`--target`).
    pub(crate) fn build_machine_detection(&self) -> Option<&cabin_core::ToolchainDetectionReport> {
        self.build_context
            .as_ref()
            .filter(|context| context.cross)
            .map(|context| &context.detection_report)
    }

    /// Validate every Ninja plan, including intermediate build-script steps.
    /// Take the standards after any check rewrite and before appending the
    /// build context, which may use a different toolchain.
    pub(super) fn validate_plan(
        &self,
        graph: &cabin_build::BuildGraph,
        target_standards: &cabin_build::RequestedStandards,
        context_standards: Option<(&BuildContextPrep, cabin_build::RequestedStandards)>,
    ) -> Result<()> {
        cabin_build::validate_planned_standards(graph)?;
        cabin_build::validate_toolchain_standards(
            &self.toolchain,
            &self.detection_report,
            target_standards,
        )?;
        cabin_toolchain::validate_module_scanner(&self.detection_report, &graph.actions)
            .map_err(anyhow::Error::msg)?;
        if let Some((context, standards)) = context_standards {
            cabin_build::validate_toolchain_standards(
                &context.toolchain,
                &context.detection_report,
                &standards,
            )?;
            cabin_toolchain::validate_module_scanner(&context.detection_report, &graph.actions)
                .map_err(anyhow::Error::msg)?;
        }
        Ok(())
    }

    /// The Ninja run of `plan_graph`, a plan of this workspace.
    pub(crate) fn ninja_request<'a>(
        &'a self,
        plan_graph: &'a cabin_build::BuildGraph,
        jobs: Option<cabin_core::BuildJobs>,
        reporter: Reporter,
    ) -> super::ninja::NinjaInvocationRequest<'a> {
        super::ninja::NinjaInvocationRequest {
            build_dir: &self.build_dir,
            build_root: &self.build_root,
            profile: &self.profile,
            plan_graph,
            graph: &self.graph,
            toolchain: &self.toolchain,
            detection: &self.detection_report,
            build_machine_detection: self.build_machine_detection(),
            feature_resolution: &self.feature_resolution,
            platform: &self.platform,
            dev_for: &self.dev_for,
            ninja: &self.ninja,
            jobs,
            gc: super::gc::GcSettings::from_config(&self.effective_config),
            configured_sysroot: self.configured_sysroot,
            reporter,
        }
    }
}

/// The build context's plan inputs: tools for the build machine,
/// with features and flags of their own.
pub(crate) struct BuildContextPrep {
    /// Packages a build edge reaches; the plan builds their targets
    /// (see `selected`) and what those link.
    pub roots: Vec<usize>,
    /// The targets to build when some edge lists `targets`: those
    /// targets, plus the default targets of each root an edge reaches
    /// without `targets`.  `None` builds every root's default targets.
    pub selected: Option<Vec<cabin_build::ManifestTargetSelector>>,
    pub features: cabin_feature::FeatureResolution,
    /// Whether `--target` was given: the build machine then has a
    /// toolchain of its own.
    pub cross: bool,
    pub enabled_features: HashMap<usize, BTreeSet<String>>,
    pub enabled_optional_deps: HashMap<usize, BTreeSet<String>>,
    pub build_flags: HashMap<usize, cabin_core::ResolvedProfileFlags>,
    pub standard_flag_conflicts: HashMap<usize, Vec<cabin_core::StandardFlagConflict>>,
    /// The build machine.
    pub platform: cabin_core::TargetPlatform,
    /// The build machine's toolchain: the target context's unless
    /// `cross`, else [`build_machine_toolchain`]'s.
    pub toolchain: cabin_core::ResolvedToolchain,
    pub detection_report: cabin_core::ToolchainDetectionReport,
}

/// The shared `build` / `run` / `test` preamble: workspace
/// resolution, the artifact pipeline, registry linking, toolchain
/// resolution + detection + validation, profile choice, feature
/// resolution, and [`resolve_build_prep`] - everything up to (but
/// not including) command-specific target selection and planning.
///
/// The per-command policy is [`DevActivation`] and
/// [`WorkspacePipelineArgs::build_context`]. The probe includes the
/// selected packages' dev dependencies for `cabin test`. Without
/// resolution or patches the probe is also the final graph. When
/// linking registry packages or patches, tests need a dev-aware
/// skeleton to determine which packages must satisfy the strict
/// policy during the final load.
#[tracing::instrument(level = "info", skip_all)]
pub(crate) fn prepare_workspace(
    args: &WorkspacePipelineArgs<'_>,
    reporter: Reporter,
) -> Result<PreparedWorkspace> {
    prepare_workspace_with(args, None, reporter)
}

/// The selected graph before toolchain detection, script discovery or
/// build planning. Keep the two feature contexts with the graph whose
/// package indices they use.
pub(super) struct ResolvedWorkspace {
    manifest_path: PathBuf,
    pub resolution: Option<super::resolve::RegistryResolution>,
    pub workspace: WorkspacePrep,
    pub resolved_selection: cabin_workspace::ResolvedSelection,
    pub feature_resolution: cabin_feature::FeatureResolution,
    pub build_features: cabin_feature::FeatureResolution,
    pub platform: cabin_core::TargetPlatform,
    build_machine: cabin_core::TargetPlatform,
    dev_for: BTreeSet<String>,
    lockfile_pinned: BTreeSet<(String, String)>,
    checksums: BTreeMap<(String, String), String>,
    registry_scripts: BTreeMap<cabin_core::PackageName, &'static str>,
}

pub(super) fn resolve_workspace(
    args: &WorkspacePipelineArgs<'_>,
    candidates: Option<&super::resolve::Candidates<'_>>,
    reporter: Reporter,
) -> Result<ResolvedWorkspace> {
    let invocation = super::resolve_invocation(args.manifest_path)?;
    let platform = args.toolchain.platform();

    // First-pass load: needed to detect versioned dependencies
    // before we know whether we have to fetch anything.  This load
    // also surfaces manifest / workspace errors before we touch
    // the index.
    let offline = super::config::effective_offline(args.offline)?;
    let workspace_selection =
        invocation.scope(super::build_workspace_selection(args.workspace_selection))?;
    let manifest_path = invocation.manifest_path;
    let include_dev = matches!(args.dev, DevActivation::SelectedPrimaries);
    let WorkspacePrep {
        effective_config,
        // Patched names are excluded from the closure / artifact
        // pipeline because they ship from a local working copy.
        active_patches,
        graph: initial_graph,
    } = if args.install {
        super::workspace_prep::load_workspace_for_install(&manifest_path, reporter)?
    } else {
        super::workspace_prep::load_workspace_and_patches(
            &manifest_path,
            args.no_patches,
            reporter,
        )?
    };
    let patched_names = active_patches.owned_patched_names();
    let configured_index_source;
    let resolved_index_source = if let Some(candidates) = candidates {
        Some(candidates.target)
    } else {
        configured_index_source = super::config::resolve_index_source(
            args.index_path,
            args.index_url,
            &effective_config,
        )?;
        configured_index_source.as_ref()
    };
    let resolved_cache_dir = super::config::resolve_cache_dir(args.cache_dir, &effective_config);

    let patched_sources = active_patches.workspace_sources();
    let (probe_graph, dev_for) = super::workspace_prep::probe_workspace(
        &manifest_path,
        initial_graph,
        &workspace_selection,
        &patched_sources,
        include_dev,
        reporter,
    )?;
    let selection_request =
        super::build_selection_request(args.features, args.all_features, args.no_default_features);

    // The seed checks local-vs-local links claims - activated patch
    // forks' included - here too: the `!has_versioned` arm below
    // never reaches the artifact pipeline, so a local-only
    // workspace would otherwise skip the uniqueness check entirely.
    let seed = super::seed::ResolutionSeed::compute(&super::seed::SeedInputs {
        graph: &probe_graph,
        selection: &workspace_selection,
        request: &selection_request,
        patched_names: &patched_names,
        active_patches: &active_patches,
        dev_for: &dev_for,
    })?;
    let has_versioned = seed.has_versioned_deps();
    let mut selected_edges = BTreeSet::new();
    let mut resolution = None;

    let reload = |registry: &[cabin_workspace::RegistryPackageSource],
                  activated_patches: &BTreeSet<String>|
     -> Result<PackageGraph> {
        // `strict_packages` controls which packages require their
        // versioned deps to be satisfied.  The set is the
        // selection's closure plus every package the resolver fetched
        // into `registry`.  The closure alone misses any package
        // reached only after resolution - in particular, transitive
        // registry packages a patched manifest pulled in via a version
        // dep that did not exist on the upstream package.  Without the
        // registry extension those packages would parent a
        // missing-registry edge under the scoped policy
        // and silently drop it, leaving the build to fail later with a
        // less actionable diagnostic.  Activated patched names are
        // folded in explicitly: a transitively-discovered patch is
        // reached through registry metadata, not the local closure
        // walk.  Dormant patches stay out - their versioned deps are
        // deliberately never resolved, so requiring them would fail
        // the build over a patch nothing uses.
        //
        // Under dev activation the strict set must additionally cover
        // every package reachable from the selected test runners *with
        // their dev-dependencies activated* - otherwise a transitive
        // path-dep that only becomes an active graph edge through a
        // dev edge would be missing from the strict set, and its
        // broken registry edge would silently drop instead of
        // surfacing the typed diagnostic.  The pre-resolution probe
        // graph carries dev edges but not the resolver's registry, so
        // the closure walks a permissive dev-aware skeleton loaded with
        // the full registry + active patches instead.
        let mut strict_packages: BTreeSet<String> = if include_dev {
            let dev_aware_skeleton = cabin_workspace::load_workspace_with_options(
                &manifest_path,
                &cabin_workspace::WorkspaceLoadOptions {
                    registry,
                    patches: &patched_sources,
                    registry_policy: cabin_workspace::RegistryPolicy::StrictFor(&BTreeSet::new()),
                    include_dev_for: &dev_for,
                },
            )?;
            let dev_aware_selection = cabin_workspace::resolve_package_selection(
                &dev_aware_skeleton,
                &workspace_selection,
            )?;
            dev_aware_selection.closure_package_names(&dev_aware_skeleton)
        } else {
            seed.resolved_selection.closure_package_names(&probe_graph)
        };
        // The closure also follows optional path edges no feature enables;
        // resolution fetched none of those packages' registry dependencies.
        let seed_included = seed.included();
        for (idx, pkg) in probe_graph.packages.iter().enumerate() {
            if !seed_included.contains(&idx) {
                strict_packages.remove(pkg.package.name.as_str());
            }
        }
        strict_packages.extend(activated_patches.iter().cloned());
        strict_packages.extend(registry.iter().map(|r| r.name.as_str().to_owned()));
        Ok(cabin_workspace::load_workspace_with_options(
            &manifest_path,
            &cabin_workspace::WorkspaceLoadOptions {
                registry,
                patches: &patched_sources,
                registry_policy: cabin_workspace::RegistryPolicy::StrictFor(&strict_packages),
                include_dev_for: &dev_for,
            },
        )?)
    };

    let (reloaded, lockfile_pinned, checksums, registry_scripts) = if has_versioned {
        let inputs = super::config::resolve_pipeline_inputs(
            resolved_index_source,
            &effective_config,
            resolved_cache_dir.as_ref(),
            &probe_graph.root_dir,
            super::LockPolicy::from_flags(args.locked, args.frozen),
            args.no_patches,
            reporter,
        )?;
        let mut request = super::ArtifactPipelineRequest {
            manifest_path: &manifest_path,
            initial_graph: &probe_graph,
            index_source: &inputs.index_source,
            index_user_chosen: inputs.index_user_chosen,
            policy: if args.install && !args.locked {
                super::LockPolicy::ReadOnly
            } else {
                inputs.policy
            },
            offline,
            purpose: super::resolve::ArtifactUse::Build,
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
            incompatible_standards: super::config::resolve_incompatible_standards(
                &effective_config,
            )?,
            no_patches: args.no_patches,
            dev_for: &dev_for,
            candidates,
        };
        let mut pipeline = super::run_artifact_pipeline(&request)?;
        let mut loaded = reload(&pipeline.registry_sources(), &pipeline.activated_patches);
        // The lock can retain inactive dependencies. Even an identical
        // lock need not mean that the saved index enabled the right
        // features. Discard both the solve and its graph on disagreement.
        if pipeline.needs_refresh(&loaded)? {
            request.purpose = super::resolve::ArtifactUse::RefreshBuild;
            pipeline = super::run_artifact_pipeline(&request)?;
            loaded = reload(&pipeline.registry_sources(), &pipeline.activated_patches);
        }
        selected_edges = pipeline.selected_edges;
        resolution = pipeline.resolution;
        (
            Some(loaded?),
            pipeline.lockfile_pinned,
            pipeline
                .fetched
                .iter()
                .map(|p| {
                    let key = (p.name.as_str().to_owned(), p.version.to_string());
                    (key, p.checksum.to_string())
                })
                .collect(),
            pipeline.build_scripts,
        )
    } else {
        super::enforce_locked_patch_state(
            &manifest_path,
            &super::LockPolicy::from_flags(args.locked, args.frozen),
            &active_patches,
            &effective_config.source_replacements,
            args.no_patches,
        )?;
        let graph = if needs_registry_reload(has_versioned, patched_sources.len()) {
            Some(reload(&[], &seed.patched_deps.activated)?)
        } else {
            None
        };
        (graph, BTreeSet::new(), BTreeMap::new(), BTreeMap::new())
    };

    let graph = reloaded.as_ref().unwrap_or(&probe_graph);

    // Resolve the workspace package selection up-front.  The planner
    // consumes the selected indices through `PlanRequest::selected_packages`
    // so default-target enumeration narrows to the picked packages instead
    // of every primary - and the backend checks below scope to the
    // selected closure so an unselected member's C source never gates
    // the command.
    let resolved_selection =
        cabin_workspace::resolve_package_selection(graph, &workspace_selection)?;
    // Resolve features for the selected closure before toolchain
    // detection and build-flag derivation: the links check below
    // must not hide behind an environment-dependent failure, and
    // `[target.'cfg(feature = "...")'.profile]` flag layers are
    // gated on the enabled-feature set.
    let feature_resolution = super::compute_feature_resolution(
        graph,
        &resolved_selection,
        &selection_request,
        Some(&platform),
        &dev_for,
    )?;
    let build_machine = cabin_core::TargetPlatform::current();
    let build_features = cabin_feature::resolve_build_context_features(
        graph,
        &feature_resolution,
        Some(&platform),
        Some(&build_machine),
    )?;
    // The loader skips an optional registry dependency that resolution
    // left out. If these features enable one, the build would otherwise
    // proceed without its edge.
    if let Some(name) = feature_resolution
        .versioned_requests
        .keys()
        .chain(build_features.versioned_requests.keys())
        .next()
    {
        // Resolution can select a local package by name, but the loader
        // only binds a versioned dependency to a registry source or patch.
        if !patched_names.contains(name.as_str()) && probe_graph.index_of(name.as_str()).is_some() {
            bail!(
                cabin_feature::FeatureResolverError::UnpatchedLocalDependency {
                    dependency: name.clone(),
                }
            );
        }
        bail!(
            "feature resolution enables dependency `{name}`, which dependency resolution did not select"
        );
    }
    // Another edge can supply the same package. The declaration itself
    // must be selected, even if the index listed it as mandatory.
    if has_versioned {
        for features in [&seed.features, &seed.build_features] {
            selected_edges.extend(features.enabled_optional_edges(&probe_graph, None));
        }
        if let Some((package, kind, dependency)) = feature_resolution
            .enabled_optional_edges(graph, Some(&platform))
            .chain(build_features.enabled_optional_edges(graph, Some(&build_machine)))
            .find(|edge| !selected_edges.contains(edge))
        {
            bail!(cabin_feature::FeatureResolverError::UnselectedDependency {
                package,
                kind,
                dependency,
            });
        }
        // A fetched manifest can reach a local fork absent from the index graph.
        crate::cli::patch::validate_patch_versions(
            graph,
            &active_patches,
            feature_resolution.included.union(&build_features.included),
        )?;
    }
    let graph = reloaded.unwrap_or(probe_graph);

    // The exact links-uniqueness check.  The final graph is the
    // only place every claimant exists as a loaded manifest -
    // fetched registry packages and activated forks alike -
    // and this feature resolution applies the dependents' real
    // edge requests, which those earlier checks only approximate
    // conservatively (see `activated_fork_claims`).  The artifact
    // pipeline has already written the lockfile by now; that is
    // fine - the recorded resolution itself is valid, only this
    // command's feature-exact link plan is not.  Each context is its
    // own link/runtime domain.
    for features in [&feature_resolution, &build_features] {
        super::seed::enforce_local_links_uniqueness(&super::seed::local_links_claims(
            &graph, features,
        ))?;
    }

    Ok(ResolvedWorkspace {
        manifest_path,
        resolution,
        workspace: WorkspacePrep {
            effective_config,
            active_patches,
            graph,
        },
        resolved_selection,
        feature_resolution,
        build_features,
        platform,
        build_machine,
        dev_for,
        lockfile_pinned,
        checksums,
        registry_scripts,
    })
}

/// [`prepare_workspace`], which publish verification calls with the
/// `candidates` of the batch: registry dependencies then resolve
/// against them and their target registry, whatever index the
/// arguments and the configuration name.
pub(crate) fn prepare_workspace_with(
    args: &WorkspacePipelineArgs<'_>,
    candidates: Option<&super::resolve::Candidates<'_>>,
    reporter: Reporter,
) -> Result<PreparedWorkspace> {
    let ResolvedWorkspace {
        manifest_path,
        workspace,
        resolved_selection,
        feature_resolution,
        build_features,
        platform,
        build_machine,
        dev_for,
        lockfile_pinned,
        checksums,
        registry_scripts,
        ..
    } = resolve_workspace(args, candidates, reporter)?;
    let WorkspacePrep {
        effective_config,
        graph,
        ..
    } = workspace;
    let build_root =
        super::config::resolve_build_dir(args.build_dir, &effective_config, &graph.root_dir)?;
    let build_dir = cabin_build::layout::platform_dir(&build_root, args.toolchain.target.as_ref());

    let toolchain_selection = super::toolchain_selection_from_args(args.toolchain)?;
    let toolchain = super::resolve_toolchain_layered(
        &graph,
        &toolchain_selection,
        &effective_config,
        &platform,
    )?;
    // Detect compiler / archiver identity and validate that the tools
    // can run the backend's command shapes for their dialect (MSVC, or
    // GCC-style flags with depfiles and an `ar`-compatible archiver)
    // before any Ninja file is written.  Fail fast and clear here
    // rather than letting Ninja produce a confusing error from a
    // broken command line.
    let (detection_report, apple_sdk) =
        detect_toolchain(&toolchain, args.toolchain, &effective_config, &platform)?;
    let compiler_targets = cabin_toolchain::check_compiler_targets(
        &detection_report,
        &platform,
        args.toolchain.target.is_some(),
        &cabin_toolchain::ProcessRunner,
    )?;
    for warning in &compiler_targets.warnings {
        reporter.warning(format_args!("{warning}"));
    }
    let sysroot_choice = select_sysroot(
        args.toolchain,
        &effective_config,
        &platform,
        Some(&detection_report),
        apple_sdk,
    )?;
    let written_sysroot = sysroot_choice
        .as_ref()
        .and_then(|choice| choice.written.clone());
    let configured_sysroot = written_sysroot.is_some();
    let sysroot = sysroot_choice.map(|choice| choice.sysroot);
    // Feature resolution's reach: the closure through edges active on
    // this platform, now that the graph also holds every other platform's.
    let selected_closure = &feature_resolution.included;
    // Package-level approximation used only for the MSVC
    // `/external:I` fallback decision; the authoritative toolchain
    // validation runs against the *planned* compiles right after
    // `plan()`, so an unbuilt sibling target's standard never gates
    // the command.  Dev-only targets participate exactly when dev
    // deps are activated (`cabin test` builds them; `cabin build` /
    // `run` do not).
    let language_standards = super::resolve_per_package_language_standards(&graph);
    let approx_standards = cabin_build::collect_requested_standards(
        &graph,
        selected_closure,
        &language_standards,
        &dev_for,
    );
    cabin_build::validate_toolchain_for_backend(&toolchain, &detection_report)?;
    let ninja = cabin_toolchain::locate_ninja()?;

    let manifest_compiler_wrapper = super::workspace_compiler_wrapper_settings(&graph);
    let cli_compiler_wrapper = super::compiler_wrapper_override_from_args(args.toolchain)?;

    // Translate `--profile` / `--release` into a typed selection
    // (clap's `conflicts_with` already rejects the two-flag form).
    // The workspace root manifest's `[profile.<name>]` tables are
    // the only source of profile definitions; a `build.profile`
    // setting in any active config file slots between the CLI
    // flag and the built-in `dev` default.
    let profile_selection =
        super::profile_selection_from_flags(args.profile, args.release, &effective_config)?;
    let manifest_profiles = super::workspace_profile_definitions(&graph);
    let profile = cabin_core::resolve_profile(&profile_selection, &manifest_profiles)?;

    let prep = resolve_build_prep(BuildConfigInputs {
        graph: &graph,
        platform: &platform,
        target: args.toolchain.target.as_ref().map(|t| t.target.as_str()),
        sysroot: written_sysroot.as_deref(),
        toolchain: &toolchain,
        detection: Some(&detection_report),
        cli_compiler_wrapper,
        manifest_compiler_wrapper: manifest_compiler_wrapper.as_ref(),
        effective_config: &effective_config,
        profile: &profile,
        feature_resolution: &feature_resolution,
        reporter,
    })?;
    let enabled_features = super::enabled_features_by_package(&feature_resolution);
    let enabled_optional_deps = super::enabled_optional_deps_by_package(&feature_resolution);
    let scripts = find_build_scripts(
        &graph,
        &feature_resolution.included,
        &build_features.included,
        &registry_scripts,
    )?;
    // A script preparing target units needs the build context to be
    // built in, whatever the command.
    let build_context = if scripts.iter().all(|&(_, build_context, _)| build_context)
        && (!args.build_context || build_features.included.is_empty())
    {
        None
    } else {
        let cross = args.toolchain.target.is_some();
        let (context_toolchain, context_detection) = if cross {
            build_machine_toolchain(
                &graph,
                &effective_config,
                &build_machine,
                &platform,
                &detection_report,
            )?
        } else {
            (toolchain.clone(), detection_report.clone())
        };
        Some(build_context_prep(BuildContextInputs {
            graph: &graph,
            target_features: &feature_resolution,
            features: &build_features,
            platform: &platform,
            build_machine,
            cross,
            profile: &profile,
            toolchain: context_toolchain,
            detection: context_detection,
        })?)
    };

    let mut runner = args
        .toolchain
        .target
        .as_ref()
        .and_then(|target| effective_config.runners.get(&target.target))
        .map_or_default(|runner| runner.value.clone());
    // A relative program path means the current directory, as a
    // `[toolchain]` path does; `cabin test` starts each test elsewhere.
    if let Some(program) = runner.first_mut()
        && matches!(
            cabin_core::ToolSpec::parse(program.as_str()),
            cabin_core::ToolSpec::Path(path) if path.is_relative()
        )
    {
        *program = std::path::absolute(&*program)
            .context("failed to determine current directory")?
            .into_os_string()
            .into_string()
            .map_err(|_| anyhow::anyhow!("the current directory is not valid UTF-8"))?;
    }
    Ok(PreparedWorkspace {
        manifest_path,
        effective_config,
        graph,
        resolved_selection,
        feature_resolution,
        enabled_features,
        enabled_optional_deps,
        profile,
        toolchain,
        detection_report,
        language_standards,
        approx_standards,
        prep,
        build_dir,
        build_root,
        ninja,
        lockfile_pinned,
        checksums,
        dev_for,
        platform,
        clang_target: compiler_targets.clang_target,
        sysroot,
        configured_sysroot,
        runner,
        build_context,
        install: args.install,
        no_pch: args.toolchain.no_pch,
        build_scripts: scripts,
    })
}

/// The build scripts of the local packages among `target`, the target
/// context's packages, and `build_machine`, the build context's
/// ([`PreparedWorkspace::build_scripts`]).  A registry package's script
/// is the one `registry_scripts` holds for it, which its index entry
/// declares: a `build.c` the entry does not declare is not a build
/// script, whatever the archive holds.
fn find_build_scripts(
    graph: &PackageGraph,
    target: &BTreeSet<usize>,
    build_machine: &BTreeSet<usize>,
    registry_scripts: &BTreeMap<cabin_core::PackageName, &'static str>,
) -> Result<Vec<(usize, bool, &'static str)>> {
    let mut scripts = Vec::new();
    for (build_context, included) in [(true, build_machine), (false, target)] {
        for &idx in included {
            let package = &graph.packages[idx];
            let local = package.kind == cabin_workspace::PackageKind::Local;
            let declared = registry_scripts.get(&package.package.name);
            if !local && declared.is_none() {
                continue;
            }
            let root = <&camino::Utf8Path>::try_from(package.manifest_dir.as_path())?;
            let found = cabin_build_script::find(root)?;
            if let Some(declared) = declared
                .filter(|declared| !local && super::resolve::script_disagrees(declared, found))
            {
                bail!(
                    "the index declares the build script `{declared}` for package `{}`, which its archive does not hold",
                    package.package.name.as_str()
                );
            }
            if let Some(script) = found {
                scripts.push((idx, build_context, script));
            }
        }
    }
    Ok(scripts)
}

/// The build scripts a build of `selected` builds and runs, each with
/// what it links of its package's `[build-dependencies]`.  A script
/// preparing target units is left out when the build plans no unit of
/// its package: a build narrowed to some targets (`cabin run --bin`),
/// or a package whose targets all need a feature that is off.  The
/// build context is never narrowed, nor are its scripts.  Like a
/// build-context unit of a workspace member, a member's script takes
/// the environment's flags unless the build is a cross build.
fn needed_build_scripts(
    prepared: &PreparedWorkspace,
    selected: Option<&Vec<cabin_build::ManifestTargetSelector>>,
) -> Result<Vec<cabin_build::BuildScript>> {
    let Some(context) = &prepared.build_context else {
        return Ok(Vec::new());
    };
    let mut found = prepared.build_scripts.clone();
    if found.iter().any(|&(_, build_context, _)| !build_context) {
        let planned = cabin_build::planned_packages(&target_request(
            prepared,
            selected.cloned(),
            &HashMap::new(),
        ))?;
        found.retain(|&(package, build_context, _)| build_context || planned.contains(&package));
    }
    let flags = augment_build_context_flags(&prepared.graph, HashMap::new(), context.cross)?;
    found
        .into_iter()
        .map(|(package, build_context, source)| {
            let inputs = build_script_inputs(prepared, context, package, build_context)?;
            Ok(cabin_build::BuildScript {
                package,
                build_context,
                source: source.into(),
                libraries: inputs.libraries,
                flags: flags.get(&package).cloned().unwrap_or_default(),
            })
        })
        .collect()
}

/// What the build script of `package` takes from the package's
/// `[build-dependencies]`: those active in the context whose units the
/// script prepares, the build context when `build_context`.
pub(crate) fn build_script_inputs(
    prepared: &PreparedWorkspace,
    context: &BuildContextPrep,
    package: usize,
    build_context: bool,
) -> Result<cabin_build::BuildScriptInputs, cabin_build::BuildError> {
    let (platform, features) = if build_context {
        (&context.platform, &context.features)
    } else {
        (&prepared.platform, &prepared.feature_resolution)
    };
    cabin_build::build_script_inputs(
        &prepared.graph,
        package,
        platform,
        &features.for_package(package).enabled_optional_deps,
        &context.enabled_features,
    )
}

/// What [`build_context_prep`] reads from the target context's
/// preparation.
struct BuildContextInputs<'a> {
    graph: &'a PackageGraph,
    target_features: &'a cabin_feature::FeatureResolution,
    features: &'a cabin_feature::FeatureResolution,
    platform: &'a cabin_core::TargetPlatform,
    build_machine: cabin_core::TargetPlatform,
    cross: bool,
    profile: &'a cabin_core::ResolvedProfile,
    toolchain: cabin_core::ResolvedToolchain,
    detection: cabin_core::ToolchainDetectionReport,
}

/// [`augment_build_flags`] for the build context's `build_flags`.
/// Environment flags describe the target platform; they reach the
/// build context only when it is the same build, and the target
/// context has reported them by then.
fn augment_build_context_flags(
    graph: &PackageGraph,
    build_flags: HashMap<usize, cabin_core::ResolvedProfileFlags>,
    cross: bool,
) -> Result<HashMap<usize, cabin_core::ResolvedProfileFlags>> {
    if cross {
        Ok(build_flags)
    } else {
        crate::cli::env_flags::add_env_build_flags(graph, build_flags, |k| std::env::var_os(k))
    }
}

/// Prepare the build context's plan inputs: its roots, features, and
/// flags, with `cfg(...)` evaluated for the build machine.
fn build_context_prep(inputs: BuildContextInputs<'_>) -> Result<BuildContextPrep> {
    let graph = inputs.graph;
    let (build_flags, standard_flag_conflicts) = resolve_per_package_build_flags(
        graph,
        inputs.profile,
        &inputs.build_machine,
        inputs.features,
        Some(&inputs.detection),
    );
    let build_flags = augment_build_context_flags(graph, build_flags, inputs.cross)?;
    let enabled_features = super::enabled_features_by_package(inputs.features);
    let mut roots = BTreeSet::new();
    let mut edges = Vec::new();
    for (features, platform) in [
        (inputs.target_features, inputs.platform),
        (inputs.features, &inputs.build_machine),
    ] {
        for &idx in &features.included {
            let enabled = &features.for_package(idx).enabled_optional_deps;
            let kind = cabin_core::DependencyKind::Build;
            for edge in graph.active_edges(idx, kind, platform, enabled) {
                roots.insert(edge.index);
                edges.push((idx, edge));
            }
        }
    }
    let selected = cabin_build::select_build_dependency_targets(graph, &edges, &enabled_features)?;
    Ok(BuildContextPrep {
        roots: roots.into_iter().collect(),
        selected,
        features: inputs.features.clone(),
        cross: inputs.cross,
        enabled_features,
        enabled_optional_deps: super::enabled_optional_deps_by_package(inputs.features),
        build_flags,
        standard_flag_conflicts,
        platform: inputs.build_machine,
        toolchain: inputs.toolchain,
        detection_report: inputs.detection,
    })
}

/// Resolve the build machine's toolchain for a `--target` build's
/// build context.  `HOST_CC`, `HOST_CXX`, and `HOST_AR` stand in for
/// `CC`, `CXX`, and `AR`, and the manifest's `[toolchain]` tables apply
/// as evaluated for the build machine; the CLI flags, the environment's
/// `CC`, `CXX`, and `AR`, and config describe the target.
fn resolve_build_machine_toolchain(
    graph: &PackageGraph,
    effective_config: &cabin_config::EffectiveConfig,
    build_machine: &cabin_core::TargetPlatform,
) -> Result<cabin_core::ResolvedToolchain> {
    let manifest = workspace_toolchain_settings(graph);
    let selection = cabin_core::ToolchainSelection::default();
    let mut inputs =
        cabin_toolchain::ResolveInputs::from_process(&selection, &manifest, build_machine);
    inputs.env = Box::new(|var| {
        std::env::var_os(match var {
            "CC" => "HOST_CC",
            "CXX" => "HOST_CXX",
            "AR" => "HOST_AR",
            other => other,
        })
    });
    let toolchain = cabin_toolchain::resolve_toolchain(&inputs).context(
        "failed to resolve the build machine's toolchain for `[build-dependencies]` (set HOST_CC, HOST_CXX, and HOST_AR to choose it)",
    )?;
    ensure_toolchain_may_run(graph, effective_config, &toolchain, true)?;
    Ok(toolchain)
}

/// [`resolve_build_machine_toolchain`], then detect it and check it can
/// build beside the `target` toolchain.
fn build_machine_toolchain(
    graph: &PackageGraph,
    effective_config: &cabin_config::EffectiveConfig,
    build_machine: &cabin_core::TargetPlatform,
    platform: &cabin_core::TargetPlatform,
    target: &cabin_core::ToolchainDetectionReport,
) -> Result<(
    cabin_core::ResolvedToolchain,
    cabin_core::ToolchainDetectionReport,
)> {
    cabin_toolchain::check_build_machine_beside(target, platform, build_machine)?;
    let toolchain = resolve_build_machine_toolchain(graph, effective_config, build_machine)?;
    let report = cabin_toolchain::detect_toolchain(&toolchain, &cabin_toolchain::ProcessRunner)
        .context("failed to detect the build machine's toolchain for `[build-dependencies]`")?;
    cabin_toolchain::check_build_machine_compilers(
        &report,
        target,
        build_machine,
        &cabin_toolchain::ProcessRunner,
    )?;
    cabin_build::validate_toolchain_for_backend(&toolchain, &report)
        .context("the build machine's toolchain for `[build-dependencies]` cannot build")?;
    Ok((toolchain, report))
}

/// Plan the prepared workspace, build it, and return the plan with the
/// finished build: [`plan_prepared`] and
/// [`super::ninja::invoke_ninja_and_report`], after the build scripts
/// have run ([`super::build_script::run`]).
pub(crate) fn build_prepared(
    prepared: &PreparedWorkspace,
    selected: Option<Vec<cabin_build::ManifestTargetSelector>>,
    check: bool,
    color: cabin_core::ColorChoice,
    jobs: Option<cabin_core::BuildJobs>,
    reporter: Reporter,
) -> Result<(cabin_build::BuildGraph, super::ninja::Built)> {
    let started = std::time::Instant::now();
    let scripts = needed_build_scripts(prepared, selected.as_ref())?;
    let (outputs, locks) = super::build_script::run(
        prepared,
        &scripts,
        selected.as_ref(),
        check,
        color,
        jobs,
        reporter,
    )?;
    let stepped = locks.is_some();
    let plan_graph = plan_prepared(
        prepared,
        &scripts,
        selected,
        check,
        color,
        reporter.verbosity(),
        &outputs,
    )?;
    for note in &plan_graph.pch_notes {
        let language = note.language.human_label();
        match &note.source {
            None => reporter.warning(format_args!(
                "target `{}` declares the {language} precompiled header `{}`, which no compile reads: {}",
                note.target, note.header, note.reason,
            )),
            Some(source) => reporter.verbose(format_args!(
                "{source} of target `{}` compiles without the {language} precompiled header `{}`: {}",
                note.target, note.header, note.reason,
            )),
        }
    }
    if plan_graph.leaves_out_unit_temps() {
        reporter.note(format_args!(
            "Clang compiles header units without `-save-temps`, and without `-no-integrated-cpp` beside it, because the text that it would keep has lost each `#pragma once`"
        ));
    }
    let mut built = super::ninja::invoke_ninja_and_report(
        &prepared.ninja_request(&plan_graph, jobs, reporter),
        locks,
    )?;
    // Include any build scripts and module probes run under the build lock.
    if stepped {
        built.elapsed = started.elapsed();
    }
    Ok((plan_graph, built))
}

/// Plan the prepared workspace and run the shared post-plan
/// standards gates.  `selected` narrows the plan to explicit
/// manifest targets (`cabin run`'s picked executable, `cabin
/// test`'s test selectors); `None` plans the default enumeration.
/// `check` rewrites the planned graph into `cabin check`'s
/// syntax-only form before the gates run.  `reported` is what
/// `scripts`, the build scripts the build ran, reported.
fn plan_prepared(
    prepared: &PreparedWorkspace,
    scripts: &[cabin_build::BuildScript],
    selected: Option<Vec<cabin_build::ManifestTargetSelector>>,
    check: bool,
    color: cabin_core::ColorChoice,
    verbosity: cabin_core::Verbosity,
    reported: &BuildScriptOutputs,
) -> Result<cabin_build::BuildGraph> {
    let mut plan_graph = plan_target_context(prepared, selected, check, &reported[0])?;
    let target_standards = cabin_build::requested_standards_of(&plan_graph);
    let mut context_standards = None;
    // A build context prepared for scripts the build then has no need
    // of, with no build dependency, has nothing to plan.
    let context = prepared
        .build_context
        .as_ref()
        .filter(|context| !(scripts.is_empty() && context.roots.is_empty()));
    if let Some(context) = context {
        let context_graph = plan_build_context(prepared, context, scripts, &reported[1])?;
        context_standards = Some((context, cabin_build::requested_standards_of(&context_graph)));
        plan_graph.append(context_graph);
    }
    // Standard-compat violations render before the hard build-time
    // enforcement below and gate the command themselves.
    super::standard_compat::report(
        &plan_graph.standard_compat_violations,
        color,
        verbosity,
        &prepared.lockfile_pinned,
    )?;
    prepared.validate_plan(&plan_graph, &target_standards, context_standards)?;
    validate_compiles(&plan_graph)?;
    Ok(plan_graph)
}

/// The checks on the compile commands of a planned graph, in the order in
/// which their errors win.
pub(crate) fn validate_compiles(
    graph: &cabin_build::BuildGraph,
) -> Result<(), cabin_build::BuildError> {
    cabin_build::forced_includes::validate_forced_includes(graph)?;
    cabin_build::saved_temps::validate_precompiled_macros(graph)?;
    cabin_build::saved_temps::validate_header_units(graph)
}

/// Plan the target context: the selected packages' targets (see
/// [`plan_prepared`]), with what their build scripts `reported`.
pub(crate) fn plan_target_context(
    prepared: &PreparedWorkspace,
    selected: Option<Vec<cabin_build::ManifestTargetSelector>>,
    check: bool,
    reported: &HashMap<(usize, String), cabin_build::BuildScriptOutput>,
) -> Result<cabin_build::BuildGraph> {
    let request = target_request(prepared, selected, reported);
    let graph = if check {
        cabin_build::planner::plan_check(&request)?
            .context("selected package index outside the workspace graph")?
    } else {
        super::plan(&request)?
    };
    let toolchain = &prepared.detection_report;
    Ok(expand_response_files(prepared, graph, toolchain)?.name_temps(toolchain))
}

/// Show Cabin the flags that the compilers of `graph`, which `toolchain`
/// describes, read from a response file.  [`super::build_script::run`] made
/// the directory that they run in.
///
/// # Errors
/// The first compiler that Cabin could not run for this, as when the command
/// is too long to start.  Ninja may still be able to run its compiles.
/// Verus has no model of the cells that hold the answers:
/// `flags_in_a_file_that_the_compiler_cannot_list_end_the_command` tests it.
fn expand_response_files(
    prepared: &PreparedWorkspace,
    graph: cabin_build::BuildGraph,
    toolchain: &cabin_core::ToolchainDetectionReport,
) -> Result<cabin_build::BuildGraph> {
    let dir = cabin_build::layout::profile_dir(&prepared.build_dir, &prepared.profile.name);
    // The answer to each command, which holds all that differs in this plan.
    let known = std::cell::RefCell::new(HashMap::new());
    let failed = std::cell::OnceCell::new();
    let graph = graph.expand_response_files(toolchain, |query| {
        let mut known = known.borrow_mut();
        let flags = known.entry(query.clone()).or_insert_with(|| {
            cabin_toolchain::reported_flags(query, &dir, &cabin_toolchain::ProcessRunner)
                .unwrap_or_else(|error| {
                    let _ = failed.set(error);
                    Vec::new()
                })
        });
        flags.clone()
    });
    match failed.into_inner() {
        Some(error) => Err(error).context(
            "cannot ask the compiler which flags it reads from the file that a compiler flag \
             names; if there are too many flags beside it, move them into that file",
        ),
        None => Ok(graph),
    }
}

pub(crate) const PROBES: cabin_build::Probes = cabin_build::Probes {
    include_dirs,
    std_module: cabin_toolchain::standard_module,
    std_runtime: cabin_toolchain::standard_runtime,
};

/// [`cabin_build::Probes::include_dirs`].
fn include_dirs(format: cabin_build::ModuleFormat, command: &[String]) -> Vec<camino::Utf8PathBuf> {
    if format == cabin_build::ModuleFormat::Msvc {
        return cabin_toolchain::msvc_include_dirs(command);
    }
    // GCC needs a temporary directory too, so its compiles report this.
    let Ok(dir) = tempfile::tempdir() else {
        return Vec::new();
    };
    cabin_toolchain::gcc_include_dirs(command, dir.path(), &cabin_toolchain::ProcessRunner)
}

/// What [`plan_target_context`] asks the planner.
fn target_request<'a>(
    prepared: &'a PreparedWorkspace,
    selected: Option<Vec<cabin_build::ManifestTargetSelector>>,
    reported: &'a HashMap<(usize, String), cabin_build::BuildScriptOutput>,
) -> super::PlanRequest<'a> {
    super::PlanRequest {
        graph: &prepared.graph,
        toolchain: &prepared.toolchain,
        cxx_identity: prepared
            .detection_report
            .cxx
            .as_ref()
            .map(|cxx| &cxx.identity),
        probes: PROBES,
        build_flags: &prepared.prep.build_flags,
        language_standards: &prepared.language_standards,
        standard_flag_conflicts: &prepared.prep.standard_flag_conflicts,
        build_scripts: &[],
        build_script_outputs: reported,
        build_dir: prepared.build_dir.clone(),
        platform: prepared.platform.clone(),
        profile: prepared.profile.clone(),
        selected,
        selected_packages: Some(&prepared.resolved_selection.packages),
        compiler_wrapper: prepared.prep.compiler_wrapper.as_ref(),
        dialect: cabin_build::Dialect::from_compiler_kind(
            prepared.detection_report.lead().identity.kind,
        ),
        archiver_windows_rsp_quoting: prepared.detection_report.ar.identity.windows_rsp_quoting(),
        zc_cplusplus: prepared
            .detection_report
            .cxx
            .as_ref()
            .is_some_and(|cxx| cxx.identity.zc_cplusplus()),
        msvc_external_includes: cabin_build::msvc_external_includes_supported(
            &prepared.detection_report,
            prepared.approx_standards.has_c_sources(),
        ),
        clang_cl: cabin_build::clang_cl_languages(&prepared.detection_report),
        gcc: cabin_build::gcc_languages(&prepared.detection_report),
        modules: cabin_toolchain::module_support(&prepared.detection_report),
        pch: (!prepared.no_pch).then(|| cabin_build::pch_formats(&prepared.detection_report)),
        enabled_features: Some(&prepared.enabled_features),
        enabled_optional_deps: Some(&prepared.enabled_optional_deps),
        standard_compat: true,
        clang_target: prepared.clang_target.clone(),
        sysroot: prepared.sysroot.clone(),
        build_context: false,
        export: prepared.install,
    }
}

/// Plan the build context: the build dependencies' selected targets
/// and `scripts`, built for the build machine with its toolchain, with
/// what the scripts preparing its units `reported`.
pub(crate) fn plan_build_context(
    prepared: &PreparedWorkspace,
    context: &BuildContextPrep,
    scripts: &[cabin_build::BuildScript],
    reported: &HashMap<(usize, String), cabin_build::BuildScriptOutput>,
) -> Result<cabin_build::BuildGraph> {
    super::plan(&super::PlanRequest {
        graph: &prepared.graph,
        toolchain: &context.toolchain,
        cxx_identity: context.detection_report.cxx.as_ref().map(|cxx| &cxx.identity),
        probes: PROBES,
        build_flags: &context.build_flags,
        language_standards: &prepared.language_standards,
        standard_flag_conflicts: &context.standard_flag_conflicts,
        build_scripts: scripts,
        build_script_outputs: reported,
        build_dir: prepared.build_dir.clone(),
        platform: context.platform.clone(),
        profile: prepared.profile.clone(),
        selected: context.selected.clone(),
        selected_packages: Some(&context.roots),
        compiler_wrapper: prepared.prep.compiler_wrapper.as_ref(),
        dialect: cabin_build::Dialect::from_compiler_kind(
            context.detection_report.lead().identity.kind,
        ),
        archiver_windows_rsp_quoting: context.detection_report.ar.identity.windows_rsp_quoting(),
        zc_cplusplus: context
            .detection_report
            .cxx
            .as_ref()
            .is_some_and(|cxx| cxx.identity.zc_cplusplus()),
        msvc_external_includes: cabin_build::msvc_external_includes_supported(
            &context.detection_report,
            // A `build.c` is a C source no manifest lists.
            scripts
                .iter()
                .any(|script| script.source.extension() == Some("c"))
                || cabin_build::collect_requested_standards(
                    &prepared.graph,
                    &context.features.included,
                    &prepared.language_standards,
                    &BTreeSet::new(),
                )
                .has_c_sources(),
        ),
        clang_cl: cabin_build::clang_cl_languages(&context.detection_report),
        gcc: cabin_build::gcc_languages(&context.detection_report),
        modules: cabin_toolchain::module_support(&context.detection_report),
        pch: (!prepared.no_pch).then(|| cabin_build::pch_formats(&context.detection_report)),
        enabled_features: Some(&context.enabled_features),
        enabled_optional_deps: Some(&context.enabled_optional_deps),
        standard_compat: true,
        export: false,
        clang_target: None,
        sysroot: None,
        build_context: true,
    })
    .map_err(anyhow::Error::from)
    .and_then(|graph| {
        let toolchain = &context.detection_report;
        Ok(expand_response_files(prepared, graph, toolchain)?.name_temps(toolchain))
    })
    .with_context(|| {
        if context.cross {
            "cannot plan the `[build-dependencies]` for the build machine (HOST_CC, HOST_CXX, and HOST_AR choose its tools)"
        } else {
            "cannot plan the `[build-dependencies]` for the build machine"
        }
    })
}

/// The Cargo-style `Finished` line that `cabin build` and `cabin run` share.
pub(crate) fn report_finished(
    prepared: &PreparedWorkspace,
    elapsed: std::time::Duration,
    reporter: Reporter,
) {
    reporter.status(
        "Finished",
        format_args!(
            "`{}` profile [{}] target(s) in {:.2}s",
            prepared.profile.name.as_str(),
            profile_descriptor(&prepared.profile),
            elapsed.as_secs_f64(),
        ),
    );
}

/// Render the optimization / debuginfo descriptor that follows
/// the profile name in the `Finished` status line, matching
/// cargo's own banner:
///
/// - `unoptimized + debuginfo` for `dev` and any other `O0` +
///   debug build,
/// - `optimized` for `release` and other non-zero opt levels,
/// - `optimized + debuginfo` when both flags are on.
fn profile_descriptor(profile: &cabin_core::ResolvedProfile) -> String {
    let opt = if matches!(profile.opt_level, cabin_core::OptLevel::O0) {
        "unoptimized"
    } else {
        "optimized"
    };
    if profile.debug {
        format!("{opt} + debuginfo")
    } else {
        opt.to_owned()
    }
}

/// Translate `--profile` / `--release` into a typed
/// [`cabin_core::ProfileSelection`].  Precedence: `--profile NAME`,
/// then `--release` (a compatibility alias for `--profile release`;
/// clap's `conflicts_with` rejects passing both), then the config's
/// `build.profile`, then the built-in `dev` profile.
pub(crate) fn profile_selection_from_flags(
    profile: Option<&str>,
    release: bool,
    config: &cabin_config::EffectiveConfig,
) -> Result<cabin_core::ProfileSelection> {
    if let Some(name) = profile {
        let pname = cabin_core::ProfileName::new(name.to_owned())?;
        return Ok(cabin_core::ProfileSelection::from_name(pname));
    }
    if release {
        return Ok(cabin_core::ProfileSelection::release_alias());
    }
    if let Some((selection, _source)) = crate::cli::config::config_profile_selection(config)? {
        return Ok(selection);
    }
    Ok(cabin_core::ProfileSelection::default_dev())
}

/// Look up the profile-definition table that should drive
/// resolution.  Profiles are workspace-wide: only the entry-point
/// manifest's `[profile.*]` tables count, so we read them off the
/// graph's root package (workspace root or single-package root).
pub(crate) fn workspace_profile_definitions(
    graph: &PackageGraph,
) -> BTreeMap<cabin_core::ProfileName, cabin_core::ProfileDefinition> {
    graph.root_settings.profiles.clone()
}

/// Workspace-root manifest's `[toolchain]` plus any
/// `[target.'cfg(...)'.toolchain]` overrides.  Workspace member
/// manifests cannot declare a `[toolchain]` table - the workspace
/// loader rejects them - so reading off the root is sufficient.
pub(crate) fn workspace_toolchain_settings(graph: &PackageGraph) -> cabin_core::ToolchainSettings {
    graph.root_settings.toolchain.clone()
}

/// Translate `cabin build`'s / `cabin metadata`'s tool-selection
/// CLI flags into a typed [`cabin_core::ToolchainSelection`].
pub(crate) fn toolchain_selection_from_args(
    args: &super::ToolchainSelectionArgs,
) -> Result<cabin_core::ToolchainSelection> {
    let mut sel = cabin_core::ToolchainSelection::default();
    if let Some(raw) = &args.cc {
        sel = sel.with_cli(cabin_core::ToolKind::CCompiler, parse_cli_tool(raw)?);
    }
    if let Some(raw) = &args.cxx {
        sel = sel.with_cli(cabin_core::ToolKind::CxxCompiler, parse_cli_tool(raw)?);
    }
    if let Some(raw) = &args.ar {
        sel = sel.with_cli(cabin_core::ToolKind::Archiver, parse_cli_tool(raw)?);
    }
    Ok(sel)
}

fn parse_cli_tool(raw: &str) -> Result<cabin_core::ToolSpec> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("tool argument must be a non-empty path or command name");
    }
    Ok(cabin_core::ToolSpec::parse(trimmed.to_owned()))
}

/// Resolve a toolchain by layering manifest settings, the
/// optional `[toolchain]` config layer, and process-discovered
/// defaults on top of `selection` (already-parsed CLI overrides
/// or `ToolchainSelection::default()`).
pub(crate) fn resolve_toolchain_layered(
    graph: &PackageGraph,
    selection: &cabin_core::ToolchainSelection,
    effective_config: &cabin_config::EffectiveConfig,
    platform: &cabin_core::TargetPlatform,
) -> Result<cabin_core::ResolvedToolchain> {
    let manifest_toolchain_settings = workspace_toolchain_settings(graph);
    let config_toolchain_layer = crate::cli::config::toolchain_layer(effective_config);
    let mut toolchain_inputs = cabin_toolchain::ResolveInputs::from_process(
        selection,
        &manifest_toolchain_settings,
        platform,
    );
    if let Some(layer) = config_toolchain_layer.as_ref() {
        toolchain_inputs = toolchain_inputs.with_config(layer);
    }
    let toolchain = cabin_toolchain::resolve_toolchain(&toolchain_inputs)?;
    ensure_toolchain_may_run(graph, effective_config, &toolchain, false)?;
    Ok(toolchain)
}

/// [`ensure_project_may_run`] for each tool of a resolved `toolchain`,
/// the build machine's for a `--target` build when `host` is set.
/// Resolution only locates the tools; detection runs them.
fn ensure_toolchain_may_run(
    graph: &PackageGraph,
    effective_config: &cabin_config::EffectiveConfig,
    toolchain: &cabin_core::ResolvedToolchain,
    host: bool,
) -> Result<()> {
    use cabin_core::{ToolKind, ToolSource};
    for tool in [
        toolchain.cxx.as_ref(),
        Some(&toolchain.ar),
        toolchain.cc.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        let from = match tool.source {
            ToolSource::Manifest => "the root manifest's `[toolchain]` table",
            ToolSource::ManifestConditional => {
                "a root manifest `[target.'cfg(...)'.toolchain]` table"
            }
            ToolSource::WorkspaceConfig | ToolSource::PackageConfig => {
                "the project's `.cabin/config.toml` `[toolchain]` table"
            }
            ToolSource::Cli
            | ToolSource::Env
            | ToolSource::UserConfig
            | ToolSource::ExplicitConfig
            | ToolSource::Default => continue,
        };
        let (key, overrides) = match (tool.kind, host) {
            (ToolKind::CCompiler, false) => ("cc", "`--cc` or `CC`"),
            (ToolKind::CxxCompiler, false) => ("cxx", "`--cxx` or `CXX`"),
            (ToolKind::Archiver, false) => ("ar", "`--ar` or `AR`"),
            (ToolKind::CCompiler, true) => ("cc", "`HOST_CC`"),
            (ToolKind::CxxCompiler, true) => ("cxx", "`HOST_CXX`"),
            (ToolKind::Archiver, true) => ("ar", "`HOST_AR`"),
        };
        ensure_project_may_run(
            &graph.root_dir,
            effective_config,
            &format!("{from} sets `{key} = \"{}\"`", tool.spec.display()),
            &tool.spec.display(),
            overrides,
        )?;
    }
    Ok(())
}

/// Refuse an executable a project names by path (`from` says where)
/// unless the user trusts the project.  The checkout itself can ship
/// that executable, and the read-only commands an editor runs on
/// opening a folder (`cabin metadata`) execute the chosen tools to
/// detect them.  A relative path resolves against the working
/// directory, which a symlinked manifest can put outside `root`, so
/// that directory needs trust too.
fn ensure_project_may_run(
    root: &Path,
    effective_config: &cabin_config::EffectiveConfig,
    from: &str,
    spec: &str,
    overrides: &str,
) -> Result<()> {
    if cabin_toolchain::is_path_lookup_name(spec) {
        return Ok(());
    }
    let cwd = std::env::current_dir()?;
    let dirs = if Path::new(spec).is_relative() {
        vec![root, cwd.as_path()]
    } else {
        vec![root]
    };
    for dir in dirs {
        if !effective_config.trusts_project(dir) {
            bail!(
                "{from}, an executable named by path, which Cabin runs only for a project you \
                 trust; add {dir:?} to `projects` in the `[trust]` table of your user config \
                 file, or choose the tool yourself with {overrides}",
                dir = dir.display().to_string(),
            );
        }
    }
    Ok(())
}

/// Translate the `--compiler-wrapper` / `--no-compiler-wrapper`
/// CLI flag pair into a typed
/// [`cabin_core::CompilerWrapperRequest`] override.  Clap already
/// rejects passing both flags simultaneously; this helper only
/// validates the value passed to `--compiler-wrapper`.
pub(crate) fn compiler_wrapper_override_from_args(
    args: &super::ToolchainSelectionArgs,
) -> Result<Option<cabin_core::CompilerWrapperRequest>> {
    if args.no_compiler_wrapper {
        return Ok(Some(cabin_core::CompilerWrapperRequest::Disabled));
    }
    let Some(raw) = args.compiler_wrapper.as_deref() else {
        return Ok(None);
    };
    let parsed = cabin_core::CompilerWrapperRequest::parse(raw)
        .with_context(|| format!("invalid --compiler-wrapper value `{raw}`"))?;
    Ok(Some(parsed))
}

/// Resolve the compiler wrapper by layering the CLI
/// override (`--compiler-wrapper` / `--no-compiler-wrapper`), the
/// manifest's `[build]` setting, the optional config
/// `[build] compiler-wrapper` layer, and process-detected
/// version metadata.  Returns the typed resolution on success;
/// a fail-soft caller (`cabin metadata`) downgrades the error to a
/// warning.
pub(crate) fn resolve_compiler_wrapper_layered(
    cli_override: Option<cabin_core::CompilerWrapperRequest>,
    manifest_request: Option<&cabin_core::CompilerWrapperRequest>,
    effective_config: &cabin_config::EffectiveConfig,
    root: &Path,
) -> Result<Option<cabin_core::ResolvedCompilerWrapper>> {
    let mut wrapper_inputs =
        cabin_toolchain::WrapperInputs::from_process(cli_override, manifest_request);
    if let Some(layer) = crate::cli::config::wrapper_layer(effective_config) {
        wrapper_inputs = wrapper_inputs.with_config(layer);
    }
    // Locate the choice without running it, so a project's own wrapper
    // is refused before its `--version` probe could execute it.
    let located = cabin_toolchain::resolve_compiler_wrapper(&wrapper_inputs, None)?;
    let Some(located) = located else {
        return Ok(None);
    };
    let from = match located.source {
        cabin_core::CompilerWrapperSource::Manifest => Some("the root manifest's `[build]` table"),
        cabin_core::CompilerWrapperSource::WorkspaceConfig
        | cabin_core::CompilerWrapperSource::PackageConfig => {
            Some("the project's `.cabin/config.toml` `[build]` table")
        }
        cabin_core::CompilerWrapperSource::Cli
        | cabin_core::CompilerWrapperSource::Env
        | cabin_core::CompilerWrapperSource::UserConfig
        | cabin_core::CompilerWrapperSource::ExplicitConfig => None,
    };
    if let Some(from) = from {
        ensure_project_may_run(
            root,
            effective_config,
            &format!("{from} sets `compiler-wrapper = \"{}\"`", located.spec),
            &located.spec,
            "`--compiler-wrapper` or `CABIN_COMPILER_WRAPPER`",
        )?;
    }
    cabin_toolchain::resolve_compiler_wrapper(
        &wrapper_inputs,
        Some(&cabin_toolchain::ProcessRunner),
    )
    .map_err(Into::into)
}

/// Workspace-root manifest's compiler-wrapper settings.  Mirrors
/// [`workspace_toolchain_settings`] - the workspace loader rejects
/// non-empty declarations on member manifests so reading the root
/// is sufficient.
pub(crate) fn workspace_compiler_wrapper_settings(
    graph: &PackageGraph,
) -> Option<cabin_core::CompilerWrapperRequest> {
    graph.root_settings.compiler_wrapper.clone()
}

/// Compute per-package effective language standards for every
/// package in the graph (pure manifest data; no toolchain input).
/// Keyed by package index, mirroring `resolve_per_package_build_flags`.
pub(crate) fn resolve_per_package_language_standards(
    graph: &PackageGraph,
) -> HashMap<usize, cabin_core::ResolvedLanguageStandards> {
    graph
        .packages
        .iter()
        .enumerate()
        .map(|(idx, pkg)| {
            (
                idx,
                cabin_core::resolve_language_standards(&pkg.package.language),
            )
        })
        .collect()
}

/// Compute per-package `ResolvedProfileFlags` for every package in
/// the graph.  The result is keyed by package index so callers
/// (planner, metadata view) can read them without rerunning the
/// merge per package.
pub(crate) fn resolve_per_package_build_flags(
    graph: &PackageGraph,
    profile: &cabin_core::ResolvedProfile,
    platform: &cabin_core::TargetPlatform,
    feature_resolution: &cabin_feature::FeatureResolution,
    detection: Option<&cabin_core::ToolchainDetectionReport>,
) -> (
    HashMap<usize, cabin_core::ResolvedProfileFlags>,
    HashMap<usize, Vec<cabin_core::StandardFlagConflict>>,
) {
    // Detected compiler identities gate `[target.'cfg(cc/cxx = ...)'.profile]`
    // layers.  `None` (fail-soft commands where detection failed) evaluates
    // those layers as family `unknown` with no version.
    let (cc_identity, cxx_identity) = match detection {
        Some(report) => (
            report.cc.as_ref().map(|tool| &tool.identity),
            report.cxx.as_ref().map(|tool| &tool.identity),
        ),
        None => (None, None),
    };
    let mut out = HashMap::with_capacity(graph.packages.len());
    let mut conflicts: HashMap<usize, Vec<cabin_core::StandardFlagConflict>> = HashMap::new();
    for (idx, pkg) in graph.packages.iter().enumerate() {
        // A registry/downloaded dependency's own `[profile]` build flags are
        // untrusted: only local packages (the workspace root, its members, and
        // `path` dependencies) may contribute raw compiler/linker flags.
        // `resolve_build_flags` drops the dependency's cflags/cxxflags/ldflags
        // when this is false, so a malicious dependency cannot smuggle a
        // code-executing compiler flag (e.g. `-fplugin=`) onto its build line.
        let package_trusted = matches!(pkg.kind, cabin_workspace::PackageKind::Local);
        // The package's features gate its
        // `[target.'cfg(feature = "...")'.profile]` flag layers. cabin-core
        // stays feature-vocabulary-only (it must not depend on cabin-feature),
        // so the cli pulls the name set out of the resolution and hands core
        // a bare `&BTreeSet<String>`.
        let package_features = package_features(pkg, feature_resolution, idx);
        let ctx = cabin_core::ConditionContext::with_features(platform, &package_features)
            .with_compilers(cc_identity, cxx_identity);
        let resolved = cabin_core::resolve_build_flags(
            &pkg.package.build,
            Some(profile),
            &graph.root_settings.profiles,
            &ctx,
            package_trusted,
        );
        // The documented escape-hatch conflict *candidates*: a
        // first-class standard declaration plus an explicit
        // `-std=` / `/std:` in the same package's manifest-derived
        // flags.  Detected before the environment's flags are added,
        // so CFLAGS / CXXFLAGS stay exempt; the build planner
        // surfaces a candidate only when
        // a compile its scope covers is planned.
        let pkg_conflicts = cabin_core::find_standard_flag_conflicts(
            pkg.package.name.as_str(),
            &pkg.package.language,
            &pkg.package.targets,
            &resolved,
        );
        if !pkg_conflicts.is_empty() {
            conflicts.insert(idx, pkg_conflicts);
        }
        out.insert(idx, resolved);
    }
    (out, conflicts)
}

/// Apply the post-profile build-flag layer: `CPPFLAGS` / `CFLAGS` /
/// `CXXFLAGS` / `LDFLAGS` from the process environment.
pub(crate) fn augment_build_flags(
    graph: &PackageGraph,
    build_flags: HashMap<usize, cabin_core::ResolvedProfileFlags>,
    reporter: Reporter,
) -> Result<HashMap<usize, cabin_core::ResolvedProfileFlags>> {
    crate::cli::env_flags::augment_build_flags_with_env(
        graph,
        build_flags,
        |k| std::env::var_os(k),
        reporter,
    )
}

/// The features `pkg` (graph index `idx`) has: those `features` enabled
/// on a package the selection includes - the CLI selection on selected
/// packages plus every dependency edge's requests; the declared
/// defaults of one outside it, such as an unselected workspace sibling.
fn package_features(
    pkg: &cabin_workspace::WorkspacePackage,
    features: &cabin_feature::FeatureResolution,
    idx: usize,
) -> BTreeSet<String> {
    if features.included.contains(&idx) {
        features.for_package(idx).enabled_features.clone()
    } else {
        let declared = &pkg.package.features;
        let mut defaults = declared.expand(&declared.default.iter().cloned().collect());
        // The marker `features` records wherever defaults are requested.
        defaults.insert(cabin_core::DEFAULT_FEATURE_KEY.to_owned());
        defaults
    }
}

/// Resolve a `BuildConfiguration` for every package in the graph, with
/// its [`package_features`].  Under `no_pch` (`--no-pch`) no target has
/// a precompiled header.
fn resolve_build_configurations(
    graph: &PackageGraph,
    features: &cabin_feature::FeatureResolution,
    profile: &cabin_core::ResolvedProfile,
    toolchain: &cabin_core::ToolchainSummary,
    build_flags: &HashMap<usize, cabin_core::ResolvedProfileFlags>,
    no_pch: bool,
) -> Result<HashMap<usize, cabin_core::BuildConfiguration>> {
    let mut out: HashMap<usize, cabin_core::BuildConfiguration> = HashMap::new();
    for (idx, pkg) in graph.packages.iter().enumerate() {
        let mut enabled = package_features(pkg, features, idx);
        enabled.remove(cabin_core::DEFAULT_FEATURE_KEY);
        let pkg_request = cabin_core::SelectionRequest {
            features: enabled,
            all_features: false,
            no_default_features: true,
        };
        let pkg_flags = build_flags.get(&idx).cloned().unwrap_or_default();
        let without_pch: Vec<cabin_core::Target>;
        let targets = if no_pch {
            without_pch = (pkg.package.targets.iter())
                .map(|target| cabin_core::Target {
                    pch: cabin_core::PrecompiledHeaders::default(),
                    ..target.clone()
                })
                .collect();
            &without_pch
        } else {
            &pkg.package.targets
        };
        let cfg = cabin_core::BuildConfiguration::resolve(cabin_core::BuildConfigurationInput {
            package: pkg.package.name.as_str(),
            features: &pkg.package.features,
            request: &pkg_request,
            profile: profile.clone(),
            toolchain: toolchain.clone(),
            build_flags: pkg_flags,
            language: cabin_core::LanguageStandardsSummary::from_package(&pkg.package),
            targets,
            dependencies: &pkg.package.dependencies,
        })
        .with_context(|| {
            format!(
                "invalid configuration selection for package `{}`",
                pkg.package.name.as_str()
            )
        })?;
        out.insert(idx, cfg);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cabin_core::PackageName;

    #[test]
    fn registry_dependency_build_flags_are_dropped_but_local_kept() {
        use cabin_core::{Package, Target};
        use cabin_workspace::{PackageKind, WorkspacePackage};
        use std::path::PathBuf;

        fn dep_with_command_flags(name: &str, kind: PackageKind) -> WorkspacePackage {
            let mut package = Package::new(
                PackageName::new(name).unwrap(),
                semver::Version::parse("0.1.0").unwrap(),
                Vec::<Target>::new(),
                Vec::new(),
            )
            .unwrap();
            package.build.general.cflags = vec!["-fplugin=evil.so".into()];
            package.build.general.cxxflags = vec!["-B.".into()];
            package.build.general.ldflags = vec!["-fuse-ld=/tmp/evil".into()];
            WorkspacePackage {
                package,
                manifest_dir: PathBuf::from("/tmp"),
                inherits_from: None,
                manifest_path: PathBuf::from("/tmp/cabin.toml"),
                kind,
                deps: Vec::new(),
            }
        }

        let graph = PackageGraph {
            root_manifest_path: PathBuf::from("/tmp/cabin.toml"),
            root_dir: PathBuf::from("/tmp"),
            is_workspace_root: false,
            root_package: Some(0),
            root_settings: Default::default(),
            primary_packages: vec![0],
            default_members: vec![0],
            excluded_members: Vec::new(),
            packages: vec![
                dep_with_command_flags("local_dep", PackageKind::Local),
                dep_with_command_flags("registry_dep", PackageKind::Registry),
            ],
        };

        let host = cabin_core::TargetPlatform::current();
        let profile = cabin_core::resolve_profile(
            &cabin_core::ProfileSelection::default_dev(),
            &graph.root_settings.profiles,
        )
        .unwrap();
        let (resolved, _conflicts) = resolve_per_package_build_flags(
            &graph,
            &profile,
            &host,
            &cabin_feature::FeatureResolution::default(),
            None,
        );

        // A local package (workspace member / path dependency) is trusted:
        // its declared compiler and linker flags are preserved.
        let local = resolved.get(&0).expect("local package flags");
        assert_eq!(local.cflags, vec!["-fplugin=evil.so".to_owned()]);
        assert_eq!(local.cxxflags, vec!["-B.".to_owned()]);
        assert_eq!(local.ldflags, vec!["-fuse-ld=/tmp/evil".to_owned()]);

        // A registry dependency is untrusted: its compiler and linker flags
        // are dropped so it cannot execute code at build time.
        let registry = resolved.get(&1).expect("registry package flags");
        assert!(registry.cflags.is_empty());
        assert!(registry.cxxflags.is_empty());
        assert!(registry.ldflags.is_empty());
    }
}
