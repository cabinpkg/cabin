//! Glue between [`cabin_config::EffectiveConfig`] and the rest of
//! the CLI's command pipeline.
//!
//! Discovery, parsing, and merging live in `cabin-config`.  This
//! module owns the small amount of *orchestration* the CLI needs
//! to thread an [`EffectiveConfig`] into resolvers, paths, and
//! the metadata view - typed helpers in, typed values out, no TOML
//! awareness.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use camino::Utf8Path;

use anyhow::{Context, Result, bail};
use cabin_config::{
    ConfigDiscoveryInputs, ConfigSource, EffectiveConfig, EffectivePathSetting, EffectiveToolchain,
    SourcedValue, WorkspaceLayout, discover_config_files, merge_loaded_files,
};
use cabin_core::{
    CompilerWrapperSource, ConfigValueSource, ProfileName, ProfileSelection, SourceLocator,
    ToolSource, ToolSpec,
};
use cabin_toolchain::{ConfigToolEntry, ConfigToolchainLayer, ConfigWrapperLayer};
use cabin_workspace::PackageGraph;

use super::term_verbosity::Reporter;

/// Discover and merge config files for a command running against
/// `graph`.  Wraps the pure cabin-config API with the workspace
/// layout pulled out of the loaded graph.
pub(crate) fn load_effective_config(graph: &PackageGraph) -> Result<EffectiveConfig> {
    let workspace = WorkspaceLayout {
        root_dir: graph.root_dir.as_path(),
        is_workspace_root: graph.is_workspace_root,
    };
    let inputs = ConfigDiscoveryInputs::from_process(Some(workspace));
    let files = discover_config_files(&inputs).context("failed to load Cabin config")?;
    Ok(merge_loaded_files(files))
}

/// Discover and merge config files keyed off a manifest path
/// alone - no [`PackageGraph`] needed.  Used by stages that have
/// to consult the merged config *before* the workspace loader
/// can run.
///
/// Workspace config files are looked up from `manifest_path.parent()`
/// as spelled, while [`load_effective_config`] uses the loaded
/// graph's canonical root: under a symlinked manifest path the two
/// can read different files.
pub(crate) fn load_effective_config_for_manifest(manifest_path: &Path) -> Result<EffectiveConfig> {
    let parsed = cabin_manifest::load_manifest(manifest_path)?;
    let root_dir = manifest_path.parent().ok_or_else(|| {
        anyhow::anyhow!(
            "manifest path {} has no parent directory",
            manifest_path.display()
        )
    })?;
    let workspace = WorkspaceLayout {
        root_dir,
        is_workspace_root: parsed.workspace.is_some(),
    };
    let inputs = ConfigDiscoveryInputs::from_process(Some(workspace));
    let files = discover_config_files(&inputs).context("failed to load Cabin config")?;
    Ok(merge_loaded_files(files))
}

/// User-level config only - no workspace or package layers - for a
/// command that runs outside any workspace, or whose result must not
/// depend on the checkout it runs in.  A hostile checkout then cannot
/// steer where a credential command stores a session, and `cabin
/// install` builds a tool the same whichever directory it was installed
/// from.
pub(crate) fn load_user_config() -> Result<EffectiveConfig> {
    let inputs = ConfigDiscoveryInputs::from_process(None);
    let files = discover_config_files(&inputs).context("failed to load Cabin config")?;
    Ok(merge_loaded_files(files))
}

/// Build the typed config layer the toolchain resolver consumes.
pub(crate) fn toolchain_layer(config: &EffectiveConfig) -> ConfigToolchainLayer {
    ConfigToolchainLayer {
        cc: tool_entry(config.toolchain.cc.as_ref()),
        cxx: tool_entry(config.toolchain.cxx.as_ref()),
        ar: tool_entry(config.toolchain.ar.as_ref()),
    }
}

/// Build the typed config layer the wrapper resolver consumes.
/// `None` when no wrapper choice was declared in any config file.
pub(crate) fn wrapper_layer(config: &EffectiveConfig) -> Option<ConfigWrapperLayer> {
    let wrapper = config.compiler_wrapper.as_ref()?;
    Some(ConfigWrapperLayer {
        request: wrapper.value.clone(),
        source: wrapper_source_for(wrapper.source),
    })
}

fn tool_entry(value: Option<&SourcedValue<ToolSpec>>) -> Option<ConfigToolEntry> {
    let entry = value?;
    Some(ConfigToolEntry {
        spec: entry.value.clone(),
        source: tool_source_for(entry.source),
    })
}

fn tool_source_for(source: ConfigSource) -> ToolSource {
    match source {
        ConfigSource::User => ToolSource::UserConfig,
        ConfigSource::Workspace => ToolSource::WorkspaceConfig,
        ConfigSource::Package => ToolSource::PackageConfig,
        ConfigSource::Explicit => ToolSource::ExplicitConfig,
    }
}

fn wrapper_source_for(source: ConfigSource) -> CompilerWrapperSource {
    match source {
        ConfigSource::User => CompilerWrapperSource::UserConfig,
        ConfigSource::Workspace => CompilerWrapperSource::WorkspaceConfig,
        ConfigSource::Package => CompilerWrapperSource::PackageConfig,
        ConfigSource::Explicit => CompilerWrapperSource::ExplicitConfig,
    }
}

/// Map a [`ConfigSource`] onto the broader [`ConfigValueSource`]
/// used in metadata reporting.
pub(crate) fn config_value_source(source: ConfigSource) -> ConfigValueSource {
    match source {
        ConfigSource::User => ConfigValueSource::UserConfig,
        ConfigSource::Workspace => ConfigValueSource::WorkspaceConfig,
        ConfigSource::Package => ConfigValueSource::PackageConfig,
        ConfigSource::Explicit => ConfigValueSource::ExplicitConfig,
    }
}

/// Whether a config file's values count as the *user's* choice of
/// registry origin.  The user-level file and the one `CABIN_CONFIG`
/// points at are written by whoever runs Cabin; the workspace- and
/// package-level files travel inside the checkout, so a hostile
/// dependency or pull-request branch can write them.
pub(crate) const fn config_is_user_chosen(source: ConfigSource) -> bool {
    matches!(source, ConfigSource::User | ConfigSource::Explicit)
}

/// Whether the origin an index is finally reached through was chosen
/// by the user.
///
/// *Any* `[source-replacement]` hop makes the answer `false`, even one
/// declared in user-level config, because
/// [`cabin_core::SourceReplacementResolution`] records the hops it
/// walked but not which file declared each of them.  The fallback is
/// a stored session, which is origin-keyed.
pub(crate) fn index_origin_user_chosen(
    source: &ResolvedIndexSource,
    resolution: &cabin_core::SourceReplacementResolution,
) -> bool {
    source.user_chosen && resolution.hops.is_empty()
}

/// Resolved index source that consumes CLI arguments first and
/// falls back to the merged config.
pub(crate) struct ResolvedIndexSource {
    pub locator: SourceLocator,
    /// Whether the *user* picked this source: a CLI flag, the
    /// user-level config file, or the one `CABIN_CONFIG` names (see
    /// [`config_is_user_chosen`]).  A source from the checked-out
    /// tree's config cannot make an origin eligible for the
    /// origin-key-less `CABIN_REGISTRY_TOKEN` override.
    /// [`effective_registry_index_url`](crate::cli::login::effective_registry_index_url)
    /// applies the same split to where a token is *stored*.
    pub user_chosen: bool,
    /// Whether the checked-out project's own config file named this
    /// source, which then needs the project trusted unless it lies
    /// inside the project (see
    /// [`apply_source_replacement`](crate::cli::patch::apply_source_replacement)).
    pub from_project: bool,
}

/// Apply the documented index-source precedence:
///
/// 1. `--index-path` ▶ CLI
/// 2. `--index-url` ▶ CLI
/// 3. config-supplied registry source (highest-priority file's
///    declared variant)
/// 4. unset (caller decides whether the absence is an error)
///
/// Passing both CLI flags is an error, as is an `--index-url` that
/// contains credentials (userinfo).
pub(crate) fn resolve_index_source(
    cli_index_path: Option<&Path>,
    cli_index_url: Option<&str>,
    config: &EffectiveConfig,
) -> Result<Option<ResolvedIndexSource>> {
    if cli_index_path.is_some() && cli_index_url.is_some() {
        bail!("use either --index-path or --index-url, not both");
    }
    if let Some(path) = cli_index_path {
        let path = Utf8Path::from_path(path).ok_or_else(|| {
            anyhow::anyhow!("`--index-path` is not valid UTF-8: {}", path.display())
        })?;
        return Ok(Some(ResolvedIndexSource {
            locator: SourceLocator::IndexPath {
                path: path.to_path_buf(),
            },
            user_chosen: true,
            from_project: false,
        }));
    }
    if let Some(url) = cli_index_url {
        if cabin_core::url_contains_credentials(url) {
            bail!(
                "`--index-url` must not contain credentials (userinfo): `{}`",
                cabin_core::redact_userinfo(url)
            );
        }
        return Ok(Some(ResolvedIndexSource {
            locator: SourceLocator::IndexUrl {
                url: url.to_owned(),
            },
            user_chosen: true,
            from_project: false,
        }));
    }
    Ok(config.registry.as_ref().map(|registry| {
        let user_chosen = config_is_user_chosen(registry.source);
        ResolvedIndexSource {
            locator: registry.value.clone(),
            user_chosen,
            from_project: !user_chosen,
        }
    }))
}

/// The built-in fallback index source: Cabin's default hosted
/// registry.  Applied only at the points where a command needs an
/// index and neither the CLI nor the config supplies one, so
/// commands (and selections) without versioned dependencies never
/// observe it, and `--offline` / `--frozen` do not reject them.
fn default_index_source() -> ResolvedIndexSource {
    ResolvedIndexSource {
        locator: SourceLocator::IndexUrl {
            url: cabin_core::registry::DEFAULT_INDEX_URL.to_owned(),
        },
        user_chosen: false,
        from_project: false,
    }
}

/// Apply Cabin's CLI-vs-env precedence for the `--offline`
/// flag.  Returns `true` when the user passed `--offline` *or*
/// when [`cabin_env::CABIN_NET_OFFLINE`] is set to a truthy
/// value.  The CLI flag short-circuits the env lookup because it
/// has no negative form; otherwise the env value must use Cabin's
/// documented boolean grammar.
pub(crate) fn effective_offline(cli: bool) -> Result<bool> {
    if cli {
        return Ok(true);
    }
    if let Some(raw) = std::env::var_os(cabin_env::CABIN_NET_OFFLINE) {
        let Some(s) = raw.to_str() else {
            bail!(
                "invalid {} value: expected valid UTF-8 boolean spelling",
                cabin_env::CABIN_NET_OFFLINE
            );
        };
        return cabin_env::parse_bool(s).map_err(|err| {
            anyhow::anyhow!(
                "invalid {} value {:?}: {err}",
                cabin_env::CABIN_NET_OFFLINE,
                s
            )
        });
    }
    Ok(false)
}

/// Locate `source`, or the default hosted registry if there is none,
/// after source-replacement, and report whether the final origin is
/// [user-chosen](index_origin_user_chosen).
///
/// As the fallback, the default registry is never user-chosen: its
/// origin alone passes the `CABIN_REGISTRY_TOKEN` gate, and a
/// replacement that rewrites it onto loopback must not pass.
pub(crate) fn resolve_index_locator(
    source: Option<&ResolvedIndexSource>,
    effective_config: &EffectiveConfig,
    no_patches: bool,
    reporter: Reporter,
) -> Result<(SourceLocator, bool)> {
    let default = default_index_source();
    let source = source.unwrap_or(&default);
    let resolution = crate::cli::patch::apply_source_replacement(
        source,
        effective_config,
        no_patches,
        reporter,
    )?;
    let user_chosen = index_origin_user_chosen(source, &resolution);
    Ok((resolution.resolved, user_chosen))
}

/// What the effective config, the environment and the flags set for the
/// artifact pipeline.
pub(crate) struct PipelineInputs<'a> {
    pub cache: cabin_artifact::ArtifactCache,
    /// Where the index is reachable after source-replacement.
    pub index_source: SourceLocator,
    /// Whether the user chose the origin `index_source` names
    /// ([`index_origin_user_chosen`]).  Gates the
    /// `CABIN_REGISTRY_TOKEN` override on the index reads and artifact
    /// downloads of the pipeline.
    pub index_user_chosen: bool,
    /// The `[upstream] mirrors`, asked for an upstream archive before
    /// its URL.
    pub upstream_mirrors: &'a [String],
    /// The configured source replacements.  A new lockfile records them
    /// unless `--no-patches` switched them off.
    pub source_replacements: &'a cabin_core::SourceReplacementSettings,
    /// The `[resolver] incompatible-standards` preference.
    pub incompatible_standards: cabin_core::IncompatibleStandards,
}

/// Turn a resolved index source into [`PipelineInputs`], once versioned
/// dependencies require an index: open the cache ([`artifact_cache`] for
/// the workspace at `workspace_root`), locate the source
/// ([`resolve_index_locator`]), and then read the version preference
/// ([`resolve_incompatible_standards`]).
///
/// Callers run [`resolve_index_source`] whether or not anything needs an
/// index, so that flags it refuses are always an error.
pub(crate) fn resolve_pipeline_inputs<'a>(
    index_source: Option<&ResolvedIndexSource>,
    effective_config: &'a EffectiveConfig,
    resolved_cache_dir: Option<&(PathBuf, ConfigValueSource)>,
    workspace_root: &Path,
    no_patches: bool,
    reporter: Reporter,
) -> Result<PipelineInputs<'a>> {
    let cache = artifact_cache(effective_config, resolved_cache_dir, Some(workspace_root))?;
    let (index_source, index_user_chosen) =
        resolve_index_locator(index_source, effective_config, no_patches, reporter)?;
    Ok(PipelineInputs {
        cache,
        index_source,
        index_user_chosen,
        upstream_mirrors: effective_config
            .upstream_mirrors
            .as_ref()
            .map_or(&[], |mirrors| mirrors.value.as_slice()),
        source_replacements: &effective_config.source_replacements,
        incompatible_standards: resolve_incompatible_standards(effective_config)?,
    })
}

/// The artifact cache at `resolved` (the [`resolve_cache_dir`] value),
/// else at [`crate::cli::user_cache_dir`].  A project's own config
/// names one outside the project, through a symlink, or under a name
/// that is not portable (git's directory is one) only if the project is
/// trusted.
///
/// Where the cache directory's path passes through the workspace root, or, when it was given as a
/// relative path, the current directory, no component below that may
/// be a symlink.  The cache is always at the path without `..`, the one
/// that was checked.
///
/// Outside Verus: the decision rests on what `canonicalize` and
/// `symlink_metadata` answer about the paths.
pub(crate) fn artifact_cache(
    config: &EffectiveConfig,
    resolved: Option<&(PathBuf, ConfigValueSource)>,
    workspace_root: Option<&Path>,
) -> Result<cabin_artifact::ArtifactCache> {
    let dir = match resolved {
        Some((dir, ConfigValueSource::WorkspaceConfig | ConfigValueSource::PackageConfig)) => {
            let root = config
                .project_root()
                .context("a project config set `cache-dir` without a project root")?;
            config
                .project_cache_dir(root.as_std_path(), dir)
                .with_context(|| {
                    format!(
                        "this project's `.cabin/config.toml` sets `cache-dir` to `{}`, which is \
                         outside the project, reached through a symlink, or under a name that is \
                         not portable (such as `.git`); pass `--cache-dir`, or, for a directory \
                         outside the project or under such a name, add `{root}` to \
                         `[trust] projects` in your user config",
                        dir.display()
                    )
                })?
        }
        Some((dir, _)) => dir.clone(),
        None => crate::cli::user_cache_dir()?,
    };
    let cwd = dir
        .is_relative()
        .then(|| cabin_fs::canonicalize("."))
        .transpose()
        .context("failed to determine current directory")?;
    let plain = cabin_fs::without_dot_dots(
        &super::absolutise(&dir)
            .with_context(|| format!("failed to resolve cache dir {}", dir.display()))?,
    );
    // The outermost spelling of either on the way to the cache, so that
    // every link below it is examined.
    let anchor = plain
        .ancestors()
        .filter(|ancestor| {
            cabin_fs::canonicalize(ancestor)
                .is_ok_and(|real| [workspace_root, cwd.as_deref()].contains(&Some(real.as_path())))
        })
        .last();
    if let Some(anchor) = anchor
        && let Some(path) = cabin_fs::first_symlink_below(anchor, &plain)
            .with_context(|| format!("failed to read cache dir {}", plain.display()))?
    {
        return Err(cabin_artifact::ArtifactError::LinkInCache { path }.into());
    }
    Ok(cabin_artifact::ArtifactCache::new(plain))
}

/// The build directory, the same for every command that writes, reads,
/// or skips it: [`resolve_build_dir_with_env`], with a relative flag or
/// variable taken against the current directory and the default against
/// `root_dir`, the workspace root, so that one workspace has one build
/// directory wherever a command runs.  It is spelled as Ninja and the OS
/// both read it ([`cabin_fs::resolve_dot_dots`]).  Nothing is created.
///
/// Only the default is joined to `root_dir`.  Verus has no model of
/// [`std::path::Path::join`], nor of the environment the value comes
/// from.  `root_dir` must be absolute, as the loader returns it.
/// `the_default_build_directory_is_in_the_workspace_root` covers it.
pub(crate) fn resolve_build_dir(
    cli_value: Option<&Path>,
    config: &EffectiveConfig,
    root_dir: &Path,
) -> Result<PathBuf> {
    let input = match resolve_build_dir_with_env(cli_value, config) {
        (default, ConfigValueSource::BuiltinDefault) => root_dir.join(default),
        (input, _) => input,
    };
    absolute_build_dir(&input)
}

fn absolute_build_dir(input: &Path) -> Result<PathBuf> {
    super::absolutise(input)
        .and_then(|build_dir| cabin_fs::resolve_dot_dots(&build_dir))
        .with_context(|| format!("failed to resolve build dir {}", input.display()))
}

/// Resolve the build directory the CLI should use for a build
/// invocation.  Precedence: `--build-dir`, then
/// [`cabin_env::CABIN_BUILD_DIR`], then `[paths] build-dir`, then
/// the built-in default (`build`).  The returned
/// [`ConfigValueSource`] lets metadata attribute the value.
///
/// `cli_value` is `Some(p)` only when the user passed
/// `--build-dir`; the default lives here, not in clap, so an
/// explicit `--build-dir build` is still a CLI choice and beats the
/// env layer.
pub(crate) fn resolve_build_dir_with_env(
    cli_value: Option<&Path>,
    config: &EffectiveConfig,
) -> (PathBuf, ConfigValueSource) {
    resolve_build_dir_layered(
        cli_value,
        std::env::var_os(cabin_env::CABIN_BUILD_DIR),
        config,
    )
}

fn resolve_build_dir_layered(
    cli_value: Option<&Path>,
    env_value: Option<OsString>,
    config: &EffectiveConfig,
) -> (PathBuf, ConfigValueSource) {
    if let Some(p) = cli_value {
        return (p.to_path_buf(), ConfigValueSource::Cli);
    }
    if let Some(value) = env_value.filter(|v| !v.is_empty()) {
        return (PathBuf::from(value), ConfigValueSource::Env);
    }
    if let Some(setting) = &config.paths.build_dir {
        return (
            setting.absolute().into_std_path_buf(),
            config_value_source(setting.source),
        );
    }
    (PathBuf::from("build"), ConfigValueSource::BuiltinDefault)
}

/// Resolve the build-jobs setting for a build invocation.
///
/// Precedence: CLI `--jobs` > [`cabin_env::CABIN_BUILD_JOBS`]
/// env var > `[build] jobs` config setting > backend default
/// (`None`).
///
/// The env-var parser flows through the same typed
/// [`cabin_core::BuildJobs`] validator the CLI uses so the
/// error wording stays consistent across input sources.
pub(crate) fn resolve_build_jobs(
    cli_value: Option<cabin_core::BuildJobs>,
    config: &EffectiveConfig,
) -> Result<Option<cabin_core::BuildJobs>> {
    resolve_build_jobs_sourced(cli_value, config).map(|jobs| jobs.map(|(value, _)| value))
}

/// Like [`resolve_build_jobs`], but also returns the layer the job
/// count came from.  `cabin metadata` renders this so `config.build.jobs`
/// follows the same precedence a build does.
pub(crate) fn resolve_build_jobs_sourced(
    cli_value: Option<cabin_core::BuildJobs>,
    config: &EffectiveConfig,
) -> Result<Option<(cabin_core::BuildJobs, ConfigValueSource)>> {
    if let Some(jobs) = cli_value {
        return Ok(Some((jobs, ConfigValueSource::Cli)));
    }
    if let Some(raw) = std::env::var_os(cabin_env::CABIN_BUILD_JOBS) {
        // The job count feeds the typed validator below, so reject a
        // non-UTF-8 value explicitly rather than lossily mangling it
        // into a string that cannot parse anyway.
        let raw = raw.into_string().map_err(|_| {
            anyhow::anyhow!(
                "{env} is not valid UTF-8",
                env = cabin_env::CABIN_BUILD_JOBS
            )
        })?;
        if !raw.is_empty() {
            let jobs = raw.parse::<cabin_core::BuildJobs>().map_err(|err| {
                anyhow::anyhow!(
                    "invalid {env} value {raw:?}: {err}",
                    env = cabin_env::CABIN_BUILD_JOBS
                )
            })?;
            return Ok(Some((jobs, ConfigValueSource::Env)));
        }
    }
    Ok(config
        .build
        .jobs
        .as_ref()
        .map(|setting| (setting.value, config_value_source(setting.source))))
}

/// Resolve the standard-aware version-preference mode for a
/// resolution.
///
/// Precedence: [`cabin_env::CABIN_RESOLVER_INCOMPATIBLE_STANDARDS`]
/// env var > `[resolver] incompatible-standards` config setting >
/// built-in default ([`cabin_core::IncompatibleStandards::Fallback`]).
pub(crate) fn resolve_incompatible_standards(
    config: &EffectiveConfig,
) -> Result<cabin_core::IncompatibleStandards> {
    resolve_incompatible_standards_sourced(config).map(|(value, _)| value)
}

/// Like [`resolve_incompatible_standards`], but also returns the layer
/// the effective value came from (env > config > builtin default).
/// `cabin metadata` renders this so its `resolver` block honors the
/// same precedence and `value_source` contract as every other config
/// value (`docs/config.md`).
pub(crate) fn resolve_incompatible_standards_sourced(
    config: &EffectiveConfig,
) -> Result<(cabin_core::IncompatibleStandards, ConfigValueSource)> {
    if let Some(raw) = std::env::var_os(cabin_env::CABIN_RESOLVER_INCOMPATIBLE_STANDARDS) {
        let raw = raw.into_string().map_err(|_| {
            anyhow::anyhow!(
                "{env} is not valid UTF-8",
                env = cabin_env::CABIN_RESOLVER_INCOMPATIBLE_STANDARDS
            )
        })?;
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let value = cabin_core::IncompatibleStandards::parse(trimmed).map_err(|err| {
                anyhow::anyhow!(
                    "invalid {env} value {trimmed:?}: {err}",
                    env = cabin_env::CABIN_RESOLVER_INCOMPATIBLE_STANDARDS
                )
            })?;
            return Ok((value, ConfigValueSource::Env));
        }
    }
    if let Some(setting) = &config.resolver.incompatible_standards {
        return Ok((setting.value, config_value_source(setting.source)));
    }
    Ok((
        cabin_core::IncompatibleStandards::default(),
        ConfigValueSource::BuiltinDefault,
    ))
}

/// Resolve the cache directory for a build / fetch invocation.
///
/// Precedence: CLI `--cache-dir` > [`cabin_env::CABIN_CACHE_DIR`]
/// env var > `[paths] cache-dir` config setting > `None` (the
/// caller falls back to [`crate::cli::user_cache_dir`]).  Mirrors the
/// sibling helpers [`resolve_build_dir_with_env`] and
/// [`resolve_build_jobs`].
pub(crate) fn resolve_cache_dir(
    cli_value: Option<&Path>,
    config: &EffectiveConfig,
) -> Option<(PathBuf, ConfigValueSource)> {
    resolve_cache_dir_layered(
        cli_value,
        std::env::var_os(cabin_env::CABIN_CACHE_DIR),
        config,
    )
}

fn resolve_cache_dir_layered(
    cli_value: Option<&Path>,
    env_value: Option<OsString>,
    config: &EffectiveConfig,
) -> Option<(PathBuf, ConfigValueSource)> {
    if let Some(p) = cli_value {
        return Some((p.to_path_buf(), ConfigValueSource::Cli));
    }
    if let Some(value) = env_value.filter(|v| !v.is_empty()) {
        return Some((PathBuf::from(value), ConfigValueSource::Env));
    }
    config.paths.cache_dir.as_ref().map(|setting| {
        (
            setting.absolute().into_std_path_buf(),
            config_value_source(setting.source),
        )
    })
}

/// Apply config-supplied profile defaults.  CLI flags (handled
/// upstream of this helper) win; otherwise the config-provided
/// profile name is parsed into a typed [`ProfileSelection`].
pub(crate) fn config_profile_selection(
    config: &EffectiveConfig,
) -> Result<Option<(ProfileSelection, ConfigValueSource)>> {
    let Some(profile) = config.build.profile.as_ref() else {
        return Ok(None);
    };
    let name = ProfileName::new(profile.value.clone())
        .with_context(|| format!("invalid `build.profile` in config: `{}`", profile.value))?;
    Ok(Some((
        ProfileSelection::from_name(name),
        config_value_source(profile.source),
    )))
}

/// JSON view of the loaded config files plus the effective settings.
/// Patches and source replacements have fields of their own in the
/// metadata view, and `[trust]` is not shown.  `None` is rendered as
/// `null` so the field is always present.
pub(crate) fn config_view_json(
    config: &EffectiveConfig,
    resolver_incompatible_standards: (cabin_core::IncompatibleStandards, ConfigValueSource),
    build_jobs: Option<(cabin_core::BuildJobs, ConfigValueSource)>,
    paths: &serde_json::Value,
    terminal: crate::term_setup::TerminalSettings,
) -> serde_json::Value {
    let loaded_files: Vec<serde_json::Value> = config
        .loaded_files
        .iter()
        .map(|file| {
            serde_json::json!({
                "source": file.source.as_key(),
                "path": file.path.as_str().to_owned(),
            })
        })
        .collect();

    let registry = config.registry.as_ref().map(|registry| {
        let (kind, value) = match &registry.value {
            SourceLocator::IndexPath { path } => ("path", path.as_str()),
            SourceLocator::IndexUrl { url } => ("url", url.as_str()),
        };
        serde_json::json!({
            "kind": kind,
            "value": value,
            "value_source": config_value_source(registry.source).as_key(),
        })
    });

    let build = serde_json::json!({
        "profile": match &config.build.profile {
            Some(profile) => serde_json::json!({
                "name": profile.value,
                "value_source": config_value_source(profile.source).as_key(),
            }),
            None => serde_json::Value::Null,
        },
        "jobs": build_jobs.map(|(jobs, source)| serde_json::json!({
            "value": jobs.get(),
            "value_source": source.as_key(),
        })),
    });

    let (resolver_value, resolver_source) = resolver_incompatible_standards;
    let resolver = serde_json::json!({
        "incompatible_standards": resolver_value.as_str(),
        "value_source": resolver_source.as_key(),
    });

    let toolchain = toolchain_view_json(&config.toolchain);

    let compiler_wrapper = match &config.compiler_wrapper {
        Some(wrapper) => serde_json::json!({
            "request": wrapper.value.as_key(),
            "value_source": config_value_source(wrapper.source).as_key(),
        }),
        None => serde_json::Value::Null,
    };

    let upstream = config
        .upstream_mirrors
        .as_ref()
        .map_or(serde_json::Value::Null, |mirrors| {
            serde_json::json!({
                "mirrors": mirrors.value,
                "value_source": config_value_source(mirrors.source).as_key(),
            })
        });

    let runners: serde_json::Map<String, serde_json::Value> = config
        .runners
        .iter()
        .map(|(triple, runner)| {
            let view = serde_json::json!({
                "command": runner.value,
                "value_source": config_value_source(runner.source).as_key(),
            });
            (triple.clone(), view)
        })
        .collect();

    let sysroots: serde_json::Map<String, serde_json::Value> = config
        .sysroots
        .iter()
        .map(|(triple, setting)| (triple.clone(), path_setting_view(setting)))
        .collect();

    serde_json::json!({
        "loaded_files": loaded_files,
        "registry": registry,
        "paths": paths,
        "build": build,
        "resolver": resolver,
        "gc": gc_view_json(config),
        "term": terminal.as_json(),
        "toolchain": toolchain,
        "compiler_wrapper": compiler_wrapper,
        "upstream": upstream,
        "runners": runners,
        "sysroots": sysroots,
    })
}

fn gc_view_json(config: &EffectiveConfig) -> serde_json::Value {
    let settings = super::gc::GcSettings::from_config(config);
    let source = |source: Option<ConfigSource>| {
        source
            .map_or(ConfigValueSource::BuiltinDefault, config_value_source)
            .as_key()
    };
    let gc = &config.gc;
    serde_json::json!({
        "auto": {
            "value": settings.auto,
            "value_source": source(gc.auto.as_ref().map(|v| v.source)),
        },
        "max_age": {
            "value": settings.policy.max_age.get(),
            "value_source": source(gc.max_age.as_ref().map(|v| v.source)),
        },
        "max_size": gc.max_size.as_ref().map(|v| serde_json::json!({
            "value": v.value,
            "value_source": config_value_source(v.source).as_key(),
        })),
    })
}

fn toolchain_view_json(toolchain: &EffectiveToolchain) -> serde_json::Value {
    serde_json::json!({
        "cc": tool_view(toolchain.cc.as_ref()),
        "cxx": tool_view(toolchain.cxx.as_ref()),
        "ar": tool_view(toolchain.ar.as_ref()),
    })
}

fn tool_view(value: Option<&SourcedValue<ToolSpec>>) -> serde_json::Value {
    match value {
        Some(tool) => serde_json::json!({
            "spec": tool.value.display(),
            "value_source": config_value_source(tool.source).as_key(),
        }),
        None => serde_json::Value::Null,
    }
}

/// `config.paths`: the build and cache directories a command without
/// `--build-dir` or `--cache-dir` uses, or `null` where it uses its
/// default.  A nonempty `CABIN_BUILD_DIR` or `CABIN_CACHE_DIR` wins over
/// the `[paths]` setting there, and the command takes it against the
/// current directory.
pub(crate) fn paths_view_json(config: &EffectiveConfig) -> Result<serde_json::Value> {
    let view = |path: &Path,
                source: ConfigValueSource,
                setting: Option<&EffectivePathSetting>,
                absolute: &Path| {
        // The value as given: the variable's, or the setting's as written.
        let value = match setting {
            Some(setting) if source != ConfigValueSource::Env => setting.value.to_string(),
            _ => path.display().to_string(),
        };
        serde_json::json!({
            "value": value,
            "absolute": absolute.display().to_string(),
            "value_source": source.as_key(),
        })
    };
    let cache_dir = match resolve_cache_dir(None, config) {
        Some((path, source)) => {
            let absolute = super::absolutise(&path)
                .with_context(|| format!("failed to resolve cache dir {}", path.display()))?;
            let used = cabin_fs::without_dot_dots(&absolute);
            view(&path, source, config.paths.cache_dir.as_ref(), &used)
        }
        None => serde_json::Value::Null,
    };
    let build_dir = match resolve_build_dir_with_env(None, config) {
        (_, ConfigValueSource::BuiltinDefault) => serde_json::Value::Null,
        (path, source) => view(
            &path,
            source,
            config.paths.build_dir.as_ref(),
            &absolute_build_dir(&path)?,
        ),
    };
    Ok(serde_json::json!({
        "cache_dir": cache_dir,
        "build_dir": build_dir,
    }))
}

fn path_setting_view(s: &EffectivePathSetting) -> serde_json::Value {
    serde_json::json!({
        "value": s.value.as_str().to_owned(),
        "absolute": s.absolute().as_str().to_owned(),
        "value_source": config_value_source(s.source).as_key(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cabin_core::SourceReplacementResolution;
    use camino::Utf8PathBuf;

    #[test]
    fn resolve_index_source_rejects_cli_url_with_credentials() {
        let cfg = cabin_config::EffectiveConfig::default();
        let Err(err) = resolve_index_source(None, Some("https://user:pw@bad.example.com/"), &cfg)
        else {
            panic!("expected credential rejection");
        };
        let message = err.to_string();
        assert!(
            !message.contains("user:pw"),
            "credentials must be redacted from error, got: {message}"
        );
        assert!(
            message.contains("credentials") || message.contains("userinfo"),
            "expected message to mention credentials, got: {message}"
        );
    }

    fn url_resolution_with_hops(
        url: &str,
        hops: Vec<SourceLocator>,
    ) -> SourceReplacementResolution {
        SourceReplacementResolution {
            resolved: SourceLocator::IndexUrl {
                url: url.to_owned(),
            },
            hops,
        }
    }

    fn cfg_with_cache_dir(value: &str, source: ConfigSource) -> EffectiveConfig {
        let mut cfg = EffectiveConfig::default();
        cfg.paths.cache_dir = Some(EffectivePathSetting {
            value: Utf8PathBuf::from(value),
            source,
            base: Utf8PathBuf::from("/base"),
        });
        cfg
    }

    fn cfg_with_build_dir(value: &str, source: ConfigSource) -> EffectiveConfig {
        let mut cfg = EffectiveConfig::default();
        cfg.paths.build_dir = Some(EffectivePathSetting {
            value: Utf8PathBuf::from(value),
            source,
            base: Utf8PathBuf::from("/base"),
        });
        cfg
    }

    #[test]
    fn resolve_build_dir_explicit_cli_wins_even_when_value_equals_default() {
        let cfg = EffectiveConfig::default();
        let cli = PathBuf::from("build");
        let (path, source) = resolve_build_dir_layered(
            Some(cli.as_path()),
            Some(OsString::from("/tmp/env-build")),
            &cfg,
        );
        assert_eq!(path, cli);
        assert_eq!(source, ConfigValueSource::Cli);
    }

    #[test]
    fn resolve_build_dir_env_beats_config() {
        let cfg = cfg_with_build_dir("config-build", ConfigSource::Workspace);
        let (path, source) =
            resolve_build_dir_layered(None, Some(OsString::from("/tmp/env-build")), &cfg);
        assert_eq!(path, PathBuf::from("/tmp/env-build"));
        assert_eq!(source, ConfigValueSource::Env);
    }

    #[test]
    fn resolve_build_dir_falls_back_to_config() {
        let cfg = cfg_with_build_dir("config-build", ConfigSource::Workspace);
        let (path, source) = resolve_build_dir_layered(None, None, &cfg);
        assert_eq!(path, PathBuf::from("/base").join("config-build"));
        assert_eq!(source, ConfigValueSource::WorkspaceConfig);
    }

    #[test]
    fn resolve_build_dir_builtin_default_when_nothing_set() {
        let cfg = EffectiveConfig::default();
        let (path, source) = resolve_build_dir_layered(None, None, &cfg);
        assert_eq!(path, PathBuf::from("build"));
        assert_eq!(source, ConfigValueSource::BuiltinDefault);
    }

    #[test]
    fn resolve_build_dir_empty_env_falls_through_to_config() {
        let cfg = cfg_with_build_dir("config-build", ConfigSource::Workspace);
        let (path, source) = resolve_build_dir_layered(None, Some(OsString::new()), &cfg);
        assert_eq!(path, PathBuf::from("/base").join("config-build"));
        assert_eq!(source, ConfigValueSource::WorkspaceConfig);
    }

    #[test]
    fn resolve_cache_dir_env_beats_config() {
        let cfg = cfg_with_cache_dir("config-cache", ConfigSource::Workspace);
        let (path, source) =
            resolve_cache_dir_layered(None, Some(OsString::from("/tmp/env-cache")), &cfg)
                .expect("env value should resolve");
        assert_eq!(path, PathBuf::from("/tmp/env-cache"));
        assert_eq!(source, ConfigValueSource::Env);
    }

    #[test]
    fn resolve_cache_dir_cli_beats_env() {
        let cfg = cfg_with_cache_dir("config-cache", ConfigSource::Workspace);
        let cli = PathBuf::from("/tmp/cli-cache");
        let (path, source) = resolve_cache_dir_layered(
            Some(cli.as_path()),
            Some(OsString::from("/tmp/env-cache")),
            &cfg,
        )
        .expect("cli value should resolve");
        assert_eq!(path, cli);
        assert_eq!(source, ConfigValueSource::Cli);
    }

    #[test]
    fn resolve_cache_dir_empty_env_falls_through_to_config() {
        let cfg = cfg_with_cache_dir("config-cache", ConfigSource::Workspace);
        let (path, source) = resolve_cache_dir_layered(None, Some(OsString::new()), &cfg)
            .expect("config value should resolve");
        assert_eq!(path, PathBuf::from("/base").join("config-cache"));
        assert_eq!(source, ConfigValueSource::WorkspaceConfig);
    }

    /// Lists every current `ConfigSource` variant; nothing forces a
    /// new variant into this table, and `config_is_user_chosen` treats
    /// an unlisted one as not user-chosen.
    #[test]
    fn only_the_two_config_files_outside_the_checkout_count_as_user_chosen() {
        for (source, expected) in [
            (ConfigSource::User, true),
            (ConfigSource::Explicit, true),
            (ConfigSource::Workspace, false),
            (ConfigSource::Package, false),
        ] {
            assert_eq!(
                config_is_user_chosen(source),
                expected,
                "source: {}",
                source.as_key()
            );
        }
    }

    #[test]
    fn where_a_config_file_was_found_decides_whose_choice_its_index_is() {
        let path = SourceLocator::IndexPath {
            path: Utf8PathBuf::from("/index"),
        };
        let url = SourceLocator::IndexUrl {
            url: "https://example.com/index".to_owned(),
        };
        for (source, user_chosen, from_project) in [
            (ConfigSource::User, true, false),
            (ConfigSource::Explicit, true, false),
            (ConfigSource::Workspace, false, true),
            (ConfigSource::Package, false, true),
        ] {
            for locator in [&path, &url] {
                let config = EffectiveConfig {
                    registry: Some(SourcedValue::new(locator.clone(), source)),
                    ..EffectiveConfig::default()
                };
                let index = resolve_index_source(None, None, &config).unwrap().unwrap();
                assert_eq!(index.locator, *locator, "{source}");
                assert_eq!(index.user_chosen, user_chosen, "{source}");
                assert_eq!(index.from_project, from_project, "{source}");
            }
        }
    }

    #[test]
    fn a_replacement_hop_disqualifies_even_a_user_chosen_source() {
        let source = ResolvedIndexSource {
            locator: SourceLocator::IndexUrl {
                url: "https://mirror.example.com".to_owned(),
            },
            user_chosen: true,
            from_project: false,
        };
        let direct = url_resolution_with_hops("https://mirror.example.com", Vec::new());
        assert!(index_origin_user_chosen(&source, &direct));
        let replaced = url_resolution_with_hops(
            "http://127.0.0.1:8080",
            vec![SourceLocator::IndexUrl {
                url: "https://mirror.example.com".to_owned(),
            }],
        );
        assert!(!index_origin_user_chosen(&source, &replaced));
    }
}
