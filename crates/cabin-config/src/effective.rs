//! Merge a stack of [`crate::LoadedConfigFile`]s into a typed
//! [`EffectiveConfig`].
//!
//! Caller orders files lowest-priority first; the merger walks the
//! list once and lets later (higher-priority) files override
//! earlier ones field-by-field.  Every effective value records
//! which file it ultimately came from so `cabin metadata` can
//! report provenance.

use std::collections::BTreeMap;

use camino::{Utf8Path, Utf8PathBuf};

use cabin_core::{
    ColorChoice, CompilerWrapperRequest, IncompatibleStandards, PackageName, PatchSource,
    SourceLocator, SourceReplacementEntry, SourceReplacementSettings, ToolSpec, Verbosity,
};

use crate::parse::{ParsedGc, ParsedRegistry};
use crate::source::{ConfigSource, LoadedConfigFile, SourcedValue};

/// Fully merged config consumed by the rest of the workspace.
///
/// Every leaf setting records which config file it came from.  An
/// absent setting (`None`, or a missing map key) means no config file
/// declared it; the other layers (CLI, env, manifest, built-in
/// defaults) then apply through each setting's precedence chain.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct EffectiveConfig {
    pub registry: EffectiveRegistry,
    pub paths: EffectivePaths,
    pub build: EffectiveBuild,
    pub resolver: EffectiveResolver,
    pub gc: EffectiveGc,
    pub toolchain: EffectiveToolchain,
    pub compiler_wrapper: Option<EffectiveCompilerWrapper>,
    pub term: EffectiveTerm,
    /// `[trust] projects` from every loaded file; discovery admits
    /// the table only in the user config file and `CABIN_CONFIG`.
    pub trusted_projects: Vec<Utf8PathBuf>,
    /// `[upstream] mirrors` from the highest-priority file that sets
    /// it, which replaces a lower file's list.
    pub upstream_mirrors: Option<SourcedValue<Vec<String>>>,
    /// Active config-derived patches keyed by package name.
    /// Higher-priority files override lower files on overlap.
    pub patches: BTreeMap<PackageName, EffectivePatch>,
    /// Active config-derived source replacements keyed by the
    /// original [`cabin_core::SourceLocator`].
    pub source_replacements: SourceReplacementSettings,
    /// `[runner]` entries keyed by target triple.  Higher-priority
    /// files override lower files on overlap.
    pub runners: BTreeMap<String, SourcedValue<Vec<String>>>,
    /// `[sysroot]` entries keyed by target triple.  Higher-priority
    /// files override lower files on overlap.
    pub sysroots: BTreeMap<String, EffectivePathSetting>,
    pub loaded_files: Vec<LoadedConfigFile>,
}

impl EffectiveConfig {
    /// Whether the user trusts the project rooted at `root`: it is at or
    /// below a `[trust] projects` directory.  Both sides are
    /// canonicalized, so another spelling of the same directory (a
    /// symlink, or a case difference on a case-insensitive file system)
    /// matches, and an entry that does not exist trusts nothing.
    pub fn trusts_project(&self, root: &std::path::Path) -> bool {
        let Ok(root) = std::fs::canonicalize(root) else {
            return false;
        };
        self.trusted_projects
            .iter()
            .any(|dir| std::fs::canonicalize(dir).is_ok_and(|dir| root.starts_with(dir)))
    }

    /// The root of the project whose own `.cabin/config.toml` loaded,
    /// if one did.
    pub fn project_root(&self) -> Option<&Utf8Path> {
        self.loaded_files
            .iter()
            .find(|file| matches!(file.source, ConfigSource::Workspace | ConfigSource::Package))
            .and_then(|file| file.path.parent()?.parent())
    }

    /// Whether the project at `root` may have its own config point Cabin
    /// at `index`.  An index inside the project, such as a vendor
    /// directory, serves only bytes the checkout already holds; any
    /// other index, a URL above all, is a registry origin the project
    /// would be choosing for the user, so it needs the project trusted.
    /// A path must lie under `root` as written, so the check never opens
    /// one named elsewhere, such as a network share, and again once both are
    /// canonicalized, so neither `..` nor a symlink in the checkout leads
    /// outside it.  A path that does not resolve is not inside: one that
    /// fails now could still be read later.  Entries beneath an inside
    /// index are not checked: the project already chooses their bytes, and
    /// a symlink out of it adds nothing a committed file could not.
    pub fn project_may_use_index(&self, root: &std::path::Path, index: &SourceLocator) -> bool {
        let inside = match index {
            SourceLocator::IndexPath { path } => {
                path.as_std_path().starts_with(root)
                    && matches!(
                        (std::fs::canonicalize(path), std::fs::canonicalize(root)),
                        (Ok(path), Ok(root)) if path.starts_with(&root)
                    )
            }
            SourceLocator::IndexUrl { .. } => false,
        };
        inside || self.trusts_project(root)
    }

    /// The directory to use for `dir`, a `cache-dir` that the config of
    /// the project at `root` chose: `dir` when the user trusts the
    /// project, else `dir` without its `..` components when that lies
    /// under `root` and below it runs through no symlink and only
    /// portable names, and `None` otherwise.  `root` is canonical.
    ///
    /// Outside Verus: the answer rests on what `symlink_metadata` says,
    /// and [`component_portability`](cabin_fs::path::component_portability)
    /// holds the name rule, the spellings of git's directory included.
    pub fn project_cache_dir(
        &self,
        root: &std::path::Path,
        dir: &std::path::Path,
    ) -> Option<std::path::PathBuf> {
        if self.trusts_project(root) {
            return Some(dir.to_path_buf());
        }
        let plain = cabin_fs::without_dot_dots(dir);
        let portable = plain.strip_prefix(root).ok()?.components().all(|part| {
            part.as_os_str()
                .to_str()
                .is_some_and(|name| cabin_fs::path::component_portability(name).is_none())
        });
        (portable && matches!(cabin_fs::first_symlink_below(root, &plain), Ok(None)))
            .then_some(plain)
    }
}

/// `[term]` view, after merging.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct EffectiveTerm {
    pub color: Option<EffectiveColor>,
    pub verbosity: Option<EffectiveVerbosity>,
}

/// One resolved `term.color` value plus the file it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveColor {
    pub choice: ColorChoice,
    pub source: ConfigSource,
}

/// One resolved `term.verbose` / `term.quiet` pair plus the file
/// it came from.  The boolean pair is folded into a single
/// [`Verbosity`] at parse time; the merger only attaches the
/// source attribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveVerbosity {
    pub level: Verbosity,
    pub source: ConfigSource,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct EffectiveRegistry {
    pub source: Option<EffectiveRegistrySource>,
}

/// Resolved registry source.  Mirrors the crate-internal
/// `ParsedRegistry` but adds source-attribution so consumers can
/// tell which file the value came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectiveRegistrySource {
    Path(SourcedValue<Utf8PathBuf>),
    Url(SourcedValue<String>),
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct EffectivePaths {
    pub cache_dir: Option<EffectivePathSetting>,
    pub build_dir: Option<EffectivePathSetting>,
}

/// One path setting from a config file.  `value` is the path as
/// written; [`EffectivePathSetting::absolute`] resolves a relative one
/// against `base`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectivePathSetting {
    pub value: Utf8PathBuf,
    pub source: ConfigSource,
    /// Directory the config file lived in.  Relative `value`s
    /// resolve against this directory.
    pub base: Utf8PathBuf,
}

impl EffectivePathSetting {
    /// Concrete absolute (or root-relative) path.  Relative
    /// `value`s join with `base`; absolute paths pass through.
    pub fn absolute(&self) -> Utf8PathBuf {
        resolve_relative(&self.base, &self.value)
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct EffectiveBuild {
    pub profile: Option<EffectiveProfile>,
    pub jobs: Option<EffectiveBuildJobs>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveProfile {
    pub name: String,
    pub source: ConfigSource,
}

/// `[resolver]` view, after merging.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct EffectiveResolver {
    /// Resolved `[resolver] incompatible-standards` value plus the
    /// file it came from.  `None` means no config file declared it, so
    /// the env var / built-in default (`fallback`) takes over.
    pub incompatible_standards: Option<SourcedValue<IncompatibleStandards>>,
}

/// `[gc]` view, after merging; `None` keys take the built-in default.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct EffectiveGc {
    pub auto: Option<SourcedValue<bool>>,
    pub max_age: Option<SourcedValue<std::num::NonZeroU32>>,
    pub max_size: Option<SourcedValue<u64>>,
}

/// Resolved `[build] jobs` value plus the file it came from.
/// The typed [`cabin_core::BuildJobs`] inner value rules out a
/// zero / negative count at the merge boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveBuildJobs {
    pub value: cabin_core::BuildJobs,
    pub source: ConfigSource,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct EffectiveToolchain {
    pub cc: Option<EffectiveTool>,
    pub cxx: Option<EffectiveTool>,
    pub ar: Option<EffectiveTool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveTool {
    pub spec: ToolSpec,
    pub source: ConfigSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveCompilerWrapper {
    pub request: CompilerWrapperRequest,
    pub source: ConfigSource,
}

/// One config-derived patch entry, ready for the orchestration
/// layer to consume.  Carries the source value as the user wrote
/// it plus the path of the config file that declared it, against
/// whose directory callers resolve relative paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectivePatch {
    pub spec: PatchSource,
    pub source: ConfigSource,
    /// Path of the config file that declared this patch.  Relative
    /// `path = "..."` values resolve against its directory.
    pub declared_in: Utf8PathBuf,
}

/// Merge the supplied loaded files in order.  Caller is
/// responsible for ordering (lowest priority first).
pub fn merge_loaded_files(loaded: Vec<LoadedConfigFile>) -> EffectiveConfig {
    let mut effective = EffectiveConfig::default();
    for file in &loaded {
        apply_file(&mut effective, file);
    }
    effective.loaded_files = loaded;
    effective
}

fn apply_gc(gc: &mut EffectiveGc, parsed: &ParsedGc, source: ConfigSource) {
    if let Some(auto) = parsed.auto {
        gc.auto = Some(SourcedValue::new(auto, source));
    }
    if let Some(max_age) = parsed.max_age {
        gc.max_age = Some(SourcedValue::new(max_age, source));
    }
    if let Some(max_size) = parsed.max_size {
        gc.max_size = Some(SourcedValue::new(max_size, source));
    }
}

#[allow(clippy::too_many_lines)] // one independent merge per config table
fn apply_file(effective: &mut EffectiveConfig, file: &LoadedConfigFile) {
    let base = file.path.parent().unwrap_or(Utf8Path::new(""));
    let (source, parsed) = (file.source, &file.parsed);
    if let Some(reg) = &parsed.registry {
        effective.registry.source = Some(match reg {
            ParsedRegistry::Path(path) => EffectiveRegistrySource::Path(SourcedValue::new(
                resolve_relative(base, path),
                source,
            )),
            ParsedRegistry::Url(url) => {
                EffectiveRegistrySource::Url(SourcedValue::new(url.clone(), source))
            }
        });
    }
    if let Some(cache) = &parsed.paths.cache_dir {
        effective.paths.cache_dir = Some(EffectivePathSetting {
            value: cache.clone(),
            source,
            base: base.to_path_buf(),
        });
    }
    if let Some(build) = &parsed.paths.build_dir {
        effective.paths.build_dir = Some(EffectivePathSetting {
            value: build.clone(),
            source,
            base: base.to_path_buf(),
        });
    }
    if let Some(profile) = &parsed.build.profile {
        effective.build.profile = Some(EffectiveProfile {
            name: profile.clone(),
            source,
        });
    }
    if let Some(jobs) = parsed.build.jobs {
        effective.build.jobs = Some(EffectiveBuildJobs {
            value: jobs,
            source,
        });
    }
    apply_gc(&mut effective.gc, &parsed.gc, source);
    if let Some(incompatible_standards) = parsed.resolver.incompatible_standards {
        effective.resolver.incompatible_standards =
            Some(SourcedValue::new(incompatible_standards, source));
    }
    if let Some(wrapper) = &parsed.build.compiler_wrapper {
        effective.compiler_wrapper = Some(EffectiveCompilerWrapper {
            request: wrapper.clone(),
            source,
        });
    }
    if let Some(spec) = &parsed.toolchain.cc {
        effective.toolchain.cc = Some(EffectiveTool {
            spec: spec.clone(),
            source,
        });
    }
    if let Some(spec) = &parsed.toolchain.cxx {
        effective.toolchain.cxx = Some(EffectiveTool {
            spec: spec.clone(),
            source,
        });
    }
    if let Some(spec) = &parsed.toolchain.ar {
        effective.toolchain.ar = Some(EffectiveTool {
            spec: spec.clone(),
            source,
        });
    }
    effective
        .trusted_projects
        .extend(parsed.trusted_projects.iter().flatten().cloned());
    if let Some(mirrors) = &parsed.upstream_mirrors {
        effective.upstream_mirrors = Some(SourcedValue::new(mirrors.clone(), source));
    }
    if let Some(term) = &parsed.term {
        if let Some(choice) = term.color {
            effective.term.color = Some(EffectiveColor { choice, source });
        }
        if let Some(level) = term.verbosity {
            effective.term.verbosity = Some(EffectiveVerbosity { level, source });
        }
    }
    for (package, spec) in &parsed.patches {
        effective.patches.insert(
            package.clone(),
            EffectivePatch {
                spec: spec.clone(),
                source,
                declared_in: file.path.clone(),
            },
        );
    }
    for (original, replacement) in &parsed.source_replacements {
        effective.source_replacements.entries.insert(
            original.clone(),
            SourceReplacementEntry {
                original: original.clone(),
                replacement: replacement.clone(),
                provenance: source_to_value(source),
                base: base.to_path_buf(),
            },
        );
    }
    for (triple, runner) in &parsed.runners {
        effective
            .runners
            .insert(triple.clone(), SourcedValue::new(runner.clone(), source));
    }
    for (triple, sysroot) in &parsed.sysroots {
        effective.sysroots.insert(
            triple.clone(),
            EffectivePathSetting {
                value: sysroot.clone(),
                source,
                base: base.to_path_buf(),
            },
        );
    }
}

fn source_to_value(source: ConfigSource) -> cabin_core::ConfigValueSource {
    match source {
        ConfigSource::User => cabin_core::ConfigValueSource::UserConfig,
        ConfigSource::Workspace => cabin_core::ConfigValueSource::WorkspaceConfig,
        ConfigSource::Package => cabin_core::ConfigValueSource::PackageConfig,
        ConfigSource::Explicit => cabin_core::ConfigValueSource::ExplicitConfig,
    }
}

fn resolve_relative(base: &Utf8Path, value: &Utf8Path) -> Utf8PathBuf {
    if value.is_absolute() {
        value.to_path_buf()
    } else {
        base.join(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::{ParsedBuild, ParsedConfig, ParsedPaths, ParsedToolchain};

    fn loaded(source: ConfigSource, path: &str, parsed: ParsedConfig) -> LoadedConfigFile {
        LoadedConfigFile {
            source,
            path: Utf8PathBuf::from(path),
            parsed,
        }
    }

    #[test]
    fn empty_input_yields_empty_effective_config() {
        let effective = merge_loaded_files(Vec::new());
        assert_eq!(effective, EffectiveConfig::default());
    }

    #[test]
    fn workspace_overrides_user_for_overlapping_keys() {
        let user = ParsedConfig {
            build: ParsedBuild {
                profile: Some("dev".into()),
                ..Default::default()
            },
            paths: ParsedPaths {
                cache_dir: Some(Utf8PathBuf::from("user-cache")),
                ..Default::default()
            },
            ..Default::default()
        };
        let workspace = ParsedConfig {
            build: ParsedBuild {
                profile: Some("release".into()),
                ..Default::default()
            },
            paths: ParsedPaths {
                build_dir: Some(Utf8PathBuf::from("ws-build")),
                ..Default::default()
            },
            ..Default::default()
        };
        let effective = merge_loaded_files(vec![
            loaded(ConfigSource::User, "/u/.config/cabin/config.toml", user),
            loaded(ConfigSource::Workspace, "/ws/.cabin/config.toml", workspace),
        ]);
        assert_eq!(
            effective.build.profile,
            Some(EffectiveProfile {
                name: "release".into(),
                source: ConfigSource::Workspace,
            })
        );
        let cache = effective.paths.cache_dir.expect("user cache-dir kept");
        assert_eq!(cache.source, ConfigSource::User);
        assert_eq!(cache.value, Utf8PathBuf::from("user-cache"));
        let build_dir = effective.paths.build_dir.expect("workspace build-dir kept");
        assert_eq!(build_dir.source, ConfigSource::Workspace);
    }

    #[test]
    fn an_untrusted_project_keeps_its_cache_dir_inside_itself() {
        let tmp = assert_fs::TempDir::new().unwrap();
        let root = cabin_fs::canonicalize(tmp.path()).unwrap().join("ws");
        std::fs::create_dir_all(root.join(".cabin")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(tmp.path(), root.join("link")).unwrap();
        let untrusted = EffectiveConfig::default();
        let cache = |dir: &str| untrusted.project_cache_dir(&root, &root.join(dir));

        assert_eq!(cache(".cabin/cache"), Some(root.join(".cabin/cache")));
        assert_eq!(cache(".cabin/../cache"), Some(root.join("cache")));
        assert_eq!(cache(".cabin/../../cache"), None);
        assert_eq!(cache("../cache"), None);
        assert_eq!(cache(".cabin/../.git/modules"), None);
        assert_eq!(cache(".GIT/x"), None);
        assert_eq!(cache("GIT~1/x"), None);
        #[cfg(unix)]
        {
            assert_eq!(cache("link"), None);
            assert_eq!(cache("link/cache"), None);
            assert_eq!(cache("new/../link"), None);
        }

        let trusted = EffectiveConfig {
            trusted_projects: vec![Utf8PathBuf::from_path_buf(root.clone()).unwrap()],
            ..EffectiveConfig::default()
        };
        assert_eq!(
            trusted.project_cache_dir(&root, &root.join("../cache")),
            Some(root.join("../cache"))
        );
    }

    #[test]
    fn relative_sysroot_resolves_against_config_directory() {
        let parsed = ParsedConfig {
            sysroots: BTreeMap::from([(
                "aarch64-unknown-linux-gnu".to_owned(),
                Utf8PathBuf::from("sysroots/arm64"),
            )]),
            ..Default::default()
        };
        let effective = merge_loaded_files(vec![loaded(
            ConfigSource::Workspace,
            "/ws/.cabin/config.toml",
            parsed,
        )]);
        let sysroot = &effective.sysroots["aarch64-unknown-linux-gnu"];
        assert_eq!(sysroot.absolute(), "/ws/.cabin/sysroots/arm64");
        assert_eq!(sysroot.source, ConfigSource::Workspace);
    }

    #[test]
    fn relative_index_path_resolves_against_config_directory() {
        let parsed = ParsedConfig {
            registry: Some(ParsedRegistry::Path(Utf8PathBuf::from("registry"))),
            ..Default::default()
        };
        let effective = merge_loaded_files(vec![loaded(
            ConfigSource::Workspace,
            "/abs/ws/.cabin/config.toml",
            parsed,
        )]);
        match effective.registry.source {
            Some(EffectiveRegistrySource::Path(SourcedValue { value, source })) => {
                assert_eq!(value, Utf8PathBuf::from("/abs/ws/.cabin/registry"));
                assert_eq!(source, ConfigSource::Workspace);
            }
            other => panic!("expected resolved Path, got {other:?}"),
        }
    }

    #[test]
    fn absolute_index_path_passes_through_unmodified() {
        let parsed = ParsedConfig {
            registry: Some(ParsedRegistry::Path(Utf8PathBuf::from("/abs/registry"))),
            ..Default::default()
        };
        let effective = merge_loaded_files(vec![loaded(
            ConfigSource::User,
            "/u/.config/cabin/config.toml",
            parsed,
        )]);
        match effective.registry.source {
            Some(EffectiveRegistrySource::Path(SourcedValue { value, .. })) => {
                assert_eq!(value, Utf8PathBuf::from("/abs/registry"));
            }
            other => panic!("expected absolute Path, got {other:?}"),
        }
    }

    #[test]
    fn workspace_url_overrides_user_path_completely() {
        let user = ParsedConfig {
            registry: Some(ParsedRegistry::Path(Utf8PathBuf::from("user-index"))),
            ..Default::default()
        };
        let workspace = ParsedConfig {
            registry: Some(ParsedRegistry::Url("https://w.example.com/index".into())),
            ..Default::default()
        };
        let effective = merge_loaded_files(vec![
            loaded(ConfigSource::User, "/u/.config/cabin/config.toml", user),
            loaded(ConfigSource::Workspace, "/ws/.cabin/config.toml", workspace),
        ]);
        match effective.registry.source {
            Some(EffectiveRegistrySource::Url(SourcedValue { value, source })) => {
                assert_eq!(value, "https://w.example.com/index");
                assert_eq!(source, ConfigSource::Workspace);
            }
            other => panic!("expected Url override from workspace, got {other:?}"),
        }
    }

    #[test]
    fn toolchain_fields_track_per_field_source() {
        let user = ParsedConfig {
            toolchain: ParsedToolchain {
                cxx: Some(ToolSpec::Name("clang++".into())),
                ar: Some(ToolSpec::Name("ar".into())),
                ..Default::default()
            },
            ..Default::default()
        };
        let workspace = ParsedConfig {
            toolchain: ParsedToolchain {
                ar: Some(ToolSpec::Name("llvm-ar".into())),
                ..Default::default()
            },
            ..Default::default()
        };
        let effective = merge_loaded_files(vec![
            loaded(ConfigSource::User, "/u/.config/cabin/config.toml", user),
            loaded(ConfigSource::Workspace, "/ws/.cabin/config.toml", workspace),
        ]);
        let cxx = effective.toolchain.cxx.expect("user cxx kept");
        assert_eq!(cxx.source, ConfigSource::User);
        assert_eq!(cxx.spec, ToolSpec::Name("clang++".into()));
        let ar = effective.toolchain.ar.expect("workspace ar wins");
        assert_eq!(ar.source, ConfigSource::Workspace);
        assert_eq!(ar.spec, ToolSpec::Name("llvm-ar".into()));
    }

    #[test]
    fn compiler_wrapper_override_keeps_winning_source() {
        let user = ParsedConfig {
            build: ParsedBuild {
                compiler_wrapper: Some(CompilerWrapperRequest::Use {
                    wrapper: ToolSpec::Name("ccache".into()),
                }),
                ..Default::default()
            },
            ..Default::default()
        };
        let workspace = ParsedConfig {
            build: ParsedBuild {
                compiler_wrapper: Some(CompilerWrapperRequest::Disabled),
                ..Default::default()
            },
            ..Default::default()
        };
        let effective = merge_loaded_files(vec![
            loaded(ConfigSource::User, "/u/.config/cabin/config.toml", user),
            loaded(ConfigSource::Workspace, "/ws/.cabin/config.toml", workspace),
        ]);
        let wrapper = effective.compiler_wrapper.expect("workspace wins");
        assert_eq!(wrapper.request, CompilerWrapperRequest::Disabled);
        assert_eq!(wrapper.source, ConfigSource::Workspace);
    }

    #[test]
    fn resolver_incompatible_standards_workspace_overrides_user() {
        use crate::parse::ParsedResolver;
        let user = ParsedConfig {
            resolver: ParsedResolver {
                incompatible_standards: Some(cabin_core::IncompatibleStandards::Allow),
            },
            ..Default::default()
        };
        let workspace = ParsedConfig {
            resolver: ParsedResolver {
                incompatible_standards: Some(cabin_core::IncompatibleStandards::Fallback),
            },
            ..Default::default()
        };
        let effective = merge_loaded_files(vec![
            loaded(ConfigSource::User, "/u/.config/cabin/config.toml", user),
            loaded(ConfigSource::Workspace, "/ws/.cabin/config.toml", workspace),
        ]);
        let resolver = effective
            .resolver
            .incompatible_standards
            .expect("merged resolver setting present");
        assert_eq!(resolver.value, cabin_core::IncompatibleStandards::Fallback);
        assert_eq!(resolver.source, ConfigSource::Workspace);
    }

    #[test]
    fn resolver_incompatible_standards_user_kept_when_workspace_silent() {
        use crate::parse::ParsedResolver;
        let user = ParsedConfig {
            resolver: ParsedResolver {
                incompatible_standards: Some(cabin_core::IncompatibleStandards::Allow),
            },
            ..Default::default()
        };
        let effective = merge_loaded_files(vec![
            loaded(ConfigSource::User, "/u/.config/cabin/config.toml", user),
            loaded(
                ConfigSource::Workspace,
                "/ws/.cabin/config.toml",
                ParsedConfig::default(),
            ),
        ]);
        let resolver = effective
            .resolver
            .incompatible_standards
            .expect("user resolver setting survives");
        assert_eq!(resolver.value, cabin_core::IncompatibleStandards::Allow);
        assert_eq!(resolver.source, ConfigSource::User);
    }

    #[test]
    fn term_color_user_kept_when_workspace_silent() {
        use crate::parse::ParsedTerm;
        let user = ParsedConfig {
            term: Some(ParsedTerm {
                color: Some(ColorChoice::Never),
                verbosity: None,
            }),
            ..Default::default()
        };
        let workspace = ParsedConfig::default();
        let effective = merge_loaded_files(vec![
            loaded(ConfigSource::User, "/u/.config/cabin/config.toml", user),
            loaded(ConfigSource::Workspace, "/ws/.cabin/config.toml", workspace),
        ]);
        let term = effective.term.color.expect("user color survives");
        assert_eq!(term.choice, ColorChoice::Never);
        assert_eq!(term.source, ConfigSource::User);
    }

    #[test]
    fn effective_path_setting_resolves_relative_to_base() {
        let setting = EffectivePathSetting {
            value: Utf8PathBuf::from("artifacts"),
            source: ConfigSource::Workspace,
            base: Utf8PathBuf::from("/abs/ws/.cabin"),
        };
        assert_eq!(
            setting.absolute(),
            Utf8PathBuf::from("/abs/ws/.cabin/artifacts")
        );
    }

    #[test]
    fn effective_path_setting_passes_absolute_through() {
        let setting = EffectivePathSetting {
            value: Utf8PathBuf::from("/abs/cache"),
            source: ConfigSource::User,
            base: Utf8PathBuf::from("/u/.config/cabin"),
        };
        assert_eq!(setting.absolute(), Utf8PathBuf::from("/abs/cache"));
    }

    /// An index the checkout holds is the project's to use; one beside
    /// it, reached by `..` or through a symlink in the checkout, one that
    /// does not exist, or any URL, needs the project trusted.
    #[test]
    fn a_project_may_use_only_an_index_inside_it_unless_trusted() {
        let dir = assert_fs::TempDir::new().unwrap();
        let root = dir.path().join("app");
        std::fs::create_dir_all(root.join("vendor")).unwrap();
        std::fs::create_dir_all(dir.path().join("mirror")).unwrap();
        let path = |rel: &str| SourceLocator::IndexPath {
            path: Utf8PathBuf::from_path_buf(root.join(rel)).unwrap(),
        };
        let url = SourceLocator::IndexUrl {
            url: "https://example.com/index".to_owned(),
        };
        let mut config = EffectiveConfig::default();
        assert!(config.project_may_use_index(&root, &path("vendor")));
        assert!(!config.project_may_use_index(&root, &path("missing")));
        assert!(!config.project_may_use_index(&root, &path("../mirror")));
        let beside = SourceLocator::IndexPath {
            path: Utf8PathBuf::from_path_buf(dir.path().join("mirror")).unwrap(),
        };
        assert!(!config.project_may_use_index(&root, &beside));
        assert!(!config.project_may_use_index(&root, &url));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("mirror"), root.join("link")).unwrap();
            assert!(!config.project_may_use_index(&root, &path("link")));
        }

        config
            .trusted_projects
            .push(Utf8PathBuf::from_path_buf(root.clone()).unwrap());
        assert!(config.project_may_use_index(&root, &path("../mirror")));
        assert!(config.project_may_use_index(&root, &url));
    }

    fn parsed(source: ConfigSource, path: &str, text: &str) -> LoadedConfigFile {
        loaded(source, path, crate::parse::parse_config_str(text).unwrap())
    }

    /// Two files that share some of their keys and entries.
    fn user_and_workspace() -> Vec<LoadedConfigFile> {
        let user = parsed(
            ConfigSource::User,
            "/u/config.toml",
            r#"
            [gc]
            auto = false
            max-age = 7
            [toolchain]
            cc = "user-cc"
            cxx = "user-cxx"
            [patch]
            both = { path = "both" }
            kept = { path = "kept" }
            [source-replacement]
            "https://both.example.com" = { index-path = "both" }
            "https://kept.example.com" = { index-path = "kept" }
            [sysroot]
            aarch64-unknown-linux-gnu = "both"
            riscv64gc-unknown-linux-gnu = "kept"
            "#,
        );
        let workspace = parsed(
            ConfigSource::Workspace,
            "/ws/.cabin/config.toml",
            r#"
            [gc]
            max-age = 3
            max-size = "5"
            [toolchain]
            cc = "ws-cc"
            [patch]
            both = { path = "ours" }
            new = { path = "new" }
            [source-replacement]
            "https://both.example.com" = { index-path = "ours" }
            "https://new.example.com" = { index-path = "new" }
            [sysroot]
            aarch64-unknown-linux-gnu = "ours"
            powerpc64le-unknown-linux-gnu = "new"
            "#,
        );
        vec![user, workspace]
    }

    /// Each key and each entry by itself: a file replaces what it sets, and
    /// what only the lower file sets stays, with its source and directory.
    #[test]
    fn a_higher_file_replaces_only_the_keys_that_it_has() {
        let files = user_and_workspace();
        let config = merge_loaded_files(files.clone());
        assert_eq!(config.loaded_files, files);

        let gc = &config.gc;
        assert_eq!(gc.auto, Some(SourcedValue::new(false, ConfigSource::User)));
        let age = std::num::NonZeroU32::new(3).unwrap();
        assert_eq!(
            gc.max_age,
            Some(SourcedValue::new(age, ConfigSource::Workspace))
        );
        assert_eq!(
            gc.max_size,
            Some(SourcedValue::new(5, ConfigSource::Workspace))
        );

        let tool = |name: &str, source| {
            let spec = ToolSpec::Name(name.to_owned());
            Some(EffectiveTool { spec, source })
        };
        assert_eq!(config.toolchain.cc, tool("ws-cc", ConfigSource::Workspace));
        assert_eq!(config.toolchain.cxx, tool("user-cxx", ConfigSource::User));
    }

    #[test]
    fn a_higher_file_replaces_only_the_entries_that_it_has() {
        use cabin_core::ConfigValueSource::{UserConfig, WorkspaceConfig};
        let config = merge_loaded_files(user_and_workspace());
        let (ours, theirs) = (
            (ConfigSource::Workspace, "/ws/.cabin/config.toml"),
            (ConfigSource::User, "/u/config.toml"),
        );
        let patches = config.patches.iter().map(|(name, patch)| {
            let PatchSource::Path { path } = &patch.spec;
            let declared = (patch.source, patch.declared_in.as_str());
            (name.as_str(), (path.as_str(), declared))
        });
        assert_eq!(
            patches.collect::<BTreeMap<_, _>>(),
            BTreeMap::from([
                ("both", ("ours", ours)),
                ("kept", ("kept", theirs)),
                ("new", ("new", ours)),
            ])
        );

        let replacements = config.source_replacements.entries;
        assert_eq!(replacements.len(), 3);
        for (original, path, base, provenance) in [
            (
                "https://both.example.com",
                "ours",
                "/ws/.cabin",
                WorkspaceConfig,
            ),
            ("https://kept.example.com", "kept", "/u", UserConfig),
            (
                "https://new.example.com",
                "new",
                "/ws/.cabin",
                WorkspaceConfig,
            ),
        ] {
            let original = SourceLocator::IndexUrl {
                url: original.to_owned(),
            };
            let entry = &replacements[&original];
            assert_eq!(entry.original, original);
            let replacement = SourceLocator::IndexPath { path: path.into() };
            assert_eq!(entry.replacement, replacement);
            assert_eq!((entry.base.as_str(), entry.provenance), (base, provenance));
        }

        let sysroots = config
            .sysroots
            .iter()
            .map(|(triple, sysroot)| (triple.as_str(), (sysroot.absolute(), sysroot.source)));
        assert_eq!(
            sysroots.collect::<BTreeMap<_, _>>(),
            BTreeMap::from([
                (
                    "aarch64-unknown-linux-gnu",
                    ("/ws/.cabin/ours".into(), ConfigSource::Workspace)
                ),
                (
                    "powerpc64le-unknown-linux-gnu",
                    ("/ws/.cabin/new".into(), ConfigSource::Workspace)
                ),
                (
                    "riscv64gc-unknown-linux-gnu",
                    ("/u/kept".into(), ConfigSource::User)
                ),
            ])
        );
    }

    /// The names that `cabin metadata` reports, of a file and of a value
    /// from it.
    #[test]
    fn each_file_has_its_name_and_so_have_its_values() {
        for (source, file, value) in [
            (ConfigSource::User, "user", "user-config"),
            (ConfigSource::Workspace, "workspace", "workspace-config"),
            (ConfigSource::Package, "package", "package-config"),
            (ConfigSource::Explicit, "explicit", "explicit-config"),
        ] {
            assert_eq!(source.as_key(), file);
            let text = "[source-replacement]\n\"/a\" = { index-path = \"b\" }\n";
            let config = merge_loaded_files(vec![parsed(source, "/c/config.toml", text)]);
            let entry = config.source_replacements.entries.values().next().unwrap();
            assert_eq!(entry.provenance.as_key(), value);
        }
    }

    #[test]
    fn a_project_is_the_one_whose_own_file_loaded() {
        let root = |files: &[(ConfigSource, &str)]| {
            let files = files.iter().map(|(source, path)| parsed(*source, path, ""));
            let config = merge_loaded_files(files.collect());
            config.project_root().map(ToOwned::to_owned)
        };
        let user = (ConfigSource::User, "/u/cabin/config.toml");
        let explicit = (ConfigSource::Explicit, "/e/cabin/config.toml");
        let project_file = "/ws/.cabin/config.toml";
        for source in [ConfigSource::Workspace, ConfigSource::Package] {
            let project = (source, project_file);
            assert_eq!(root(&[user, project]), Some("/ws".into()));
            assert_eq!(root(&[project]), Some("/ws".into()));
        }
        assert_eq!(root(&[user]), None);
        assert_eq!(root(&[explicit]), None);
        // `CABIN_CONFIG` can name a project's file.
        assert_eq!(root(&[(ConfigSource::Explicit, project_file)]), None);
        assert_eq!(root(&[]), None);
    }

    #[test]
    fn trust_covers_a_directory_and_what_is_below_it() {
        let dir = assert_fs::TempDir::new().unwrap();
        let path = |name: &str| Utf8PathBuf::from_path_buf(dir.path().join(name)).unwrap();
        for name in ["trusted/group/app", "trusted-not"] {
            std::fs::create_dir_all(path(name)).unwrap();
        }
        let config = EffectiveConfig {
            trusted_projects: vec![
                path("missing"),
                path("trusted-not/../trusted"),
                path("absent"),
            ],
            ..EffectiveConfig::default()
        };
        let trusts = |name: &str| config.trusts_project(path(name).as_std_path());
        assert!(trusts("trusted"));
        assert!(trusts("trusted/group/app"));
        assert!(!trusts("trusted-not"));
        assert!(!trusts("."));
        assert!(!trusts("missing"));
    }

    /// The `..` counts from where the link leads, not from where it lies.
    #[cfg(unix)]
    #[test]
    fn trust_follows_the_links_of_its_entry() {
        let dir = assert_fs::TempDir::new().unwrap();
        let path = |name: &str| Utf8PathBuf::from_path_buf(dir.path().join(name)).unwrap();
        for name in ["trusted/group", "other"] {
            std::fs::create_dir_all(path(name)).unwrap();
        }
        std::os::unix::fs::symlink(path("trusted/group"), path("link")).unwrap();
        let config = EffectiveConfig {
            trusted_projects: vec![path("link/..")],
            ..EffectiveConfig::default()
        };
        let trusts = |name: &str| config.trusts_project(path(name).as_std_path());
        assert!(trusts("trusted"));
        assert!(trusts("link"));
        assert!(!trusts("other"));
    }
}
