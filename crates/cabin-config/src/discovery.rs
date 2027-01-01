//! Locate and read Cabin config files in deterministic precedence
//! order.
//!
//! Discovery rules:
//!
//! 1. If `CABIN_NO_CONFIG` is truthy, no config files load.
//! 2. If `CABIN_CONFIG=<path>` is set, exactly one explicit
//!    config file is loaded; missing or unreadable files are a
//!    hard error rather than a silent fallback.
//! 3. Otherwise the user config file (if any) loads first, then
//!    one *workspace-or-package* config file (depending on
//!    whether the start path lives inside a `[workspace]` root).
//!
//! Returned [`crate::LoadedConfigFile`]s are ordered
//! lowest-priority first (user, then workspace/package) so the
//! merger can apply them in a single forward pass.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use camino::Utf8PathBuf;
use etcetera::{BaseStrategy, choose_base_strategy};

use crate::error::ConfigError;
use crate::parse::parse_config_str;
use crate::source::{ConfigSource, LoadedConfigFile};

/// Workspace context discovery needs from the caller.  Cabin's
/// workspace loader provides the same data via
/// `cabin_workspace::PackageGraph` so the CLI builds this struct
/// once and threads it through.
#[derive(Debug, Clone)]
pub struct WorkspaceLayout<'a> {
    /// Directory the entry-point manifest lives in.  Either the
    /// workspace root or, for non-workspace projects, the package
    /// root.
    pub root_dir: &'a Path,
    /// Whether `root_dir` carries a `[workspace]` table.  This
    /// chooses whether the `<root>/.cabin/config.toml` file is
    /// labeled `Workspace` or `Package` in the loaded list.
    pub is_workspace_root: bool,
}

/// Environment lookup the discovery layer consults.  Production
/// callers wrap `std::env::var_os`; tests inject a hash-map-backed
/// closure so they can drive every branch without mutating the
/// process environment.
pub type EnvLookup<'a> = Box<dyn Fn(&str) -> Option<OsString> + 'a>;

/// Inputs the discovery layer takes.  Builders should use
/// [`ConfigDiscoveryInputs::from_process`] for production; tests
/// provide their own env lookup and explicit XDG-resolved path.
pub struct ConfigDiscoveryInputs<'a> {
    pub workspace: Option<WorkspaceLayout<'a>>,
    pub env: EnvLookup<'a>,
    /// Pre-resolved user config home for Cabin (already ending in
    /// the `cabin` component).  The fallback arm of
    /// [`discover_config_files`] reads `<this>/config.toml`.
    ///
    /// Production builds this via the `etcetera` crate (see
    /// [`ConfigDiscoveryInputs::from_process`]); tests pass an
    /// explicit path so they exercise the fallback chain without
    /// mutating the process environment.
    ///
    /// Ignored when `CABIN_NO_CONFIG`, `CABIN_CONFIG`, or
    /// `CABIN_CONFIG_HOME` takes effect.
    pub xdg_user_config_home: Option<PathBuf>,
}

impl<'a> ConfigDiscoveryInputs<'a> {
    /// Inputs that read environment variables from the running
    /// process and consult the supplied workspace layout (when
    /// any).  The user config home is the platform base config
    /// directory with a `cabin` suffix: `$XDG_CONFIG_HOME/cabin`
    /// (falling back to `$HOME/.config/cabin`) on Linux and macOS,
    /// and `%APPDATA%\cabin` on Windows.
    pub fn from_process(workspace: Option<WorkspaceLayout<'a>>) -> Self {
        Self {
            workspace,
            env: Box::new(|var| std::env::var_os(var)),
            xdg_user_config_home: user_config_home(),
        }
    }
}

/// The user-global Cabin config home: the platform base config
/// directory with a `cabin` suffix.  `None` only when no home
/// directory can be determined.  The discovery layer appends
/// `config.toml` to whatever this returns.
fn user_config_home() -> Option<PathBuf> {
    choose_base_strategy()
        .ok()
        .map(|dirs| dirs.config_dir().join("cabin"))
}

/// Discovery report: the loaded files, and whether a truthy
/// `CABIN_NO_CONFIG` short-circuited the search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigDiscovery {
    pub loaded_files: Vec<LoadedConfigFile>,
    pub disabled_by_env: bool,
}

/// Discover and read every applicable config file.  Files are
/// returned in lowest-priority-first order (user → workspace /
/// package); an explicit `CABIN_CONFIG` file is returned alone.
/// A missing discovered file is *not* an error; only files Cabin
/// found and could not read or parse surface a [`ConfigError`].
///
/// # Errors
/// Returns a [`ConfigError`] when a discovered file cannot be read
/// or parsed: [`ConfigError::ExplicitConfigRead`] when a
/// `CABIN_CONFIG` file is missing or unreadable,
/// [`ConfigError::ConfigRead`] when a located user or
/// workspace/package file exists but fails to read (errors other
/// than not-found), [`ConfigError::Parse`] when any read file
/// is not valid Cabin config TOML, [`ConfigError::NonUtf8Path`]
/// when a discovered config file path is not valid UTF-8,
/// [`ConfigError::TermOutsideUserConfig`] or
/// [`ConfigError::TrustOutsideUserConfig`] when a workspace or package
/// file that is not also the user config file declares `[term]` or
/// `[trust]`, and
/// [`ConfigError::InvalidBoolEnv`] when `CABIN_NO_CONFIG` is set
/// to a value outside the documented truthy / falsy spellings.
#[tracing::instrument(level = "debug", skip_all)]
pub fn discover_config_files(
    inputs: &ConfigDiscoveryInputs<'_>,
) -> Result<ConfigDiscovery, ConfigError> {
    if env_flag_is_truthy(&inputs.env, cabin_env::CABIN_NO_CONFIG)? {
        return Ok(ConfigDiscovery {
            loaded_files: Vec::new(),
            disabled_by_env: true,
        });
    }

    if let Some(value) = (inputs.env)(cabin_env::CABIN_CONFIG)
        && !value.is_empty()
    {
        let file = read_explicit(Path::new(&value))?;
        return Ok(ConfigDiscovery {
            loaded_files: vec![file],
            disabled_by_env: false,
        });
    }

    let mut files = Vec::new();
    let user = locate_user_config(&inputs.env, inputs.xdg_user_config_home.as_deref());
    if let Some(path) = &user
        && let Some(file) = read_optional(path, ConfigSource::User)?
    {
        files.push(file);
    }
    if let Some(workspace) = &inputs.workspace {
        let path = workspace.root_dir.join(".cabin").join("config.toml");
        let source = if workspace.is_workspace_root {
            ConfigSource::Workspace
        } else {
            ConfigSource::Package
        };
        if let Some(file) = read_optional(&path, source)? {
            // `CABIN_CONFIG_HOME` may name this project's `.cabin`, making
            // the file the user config too, whose `[term]` applies.
            if !user.as_deref().is_some_and(|user| same_file(user, &path)) {
                if file.parsed.term.is_some() {
                    return Err(ConfigError::TermOutsideUserConfig { path });
                }
                if file.parsed.trusted_projects.is_some() {
                    return Err(ConfigError::TrustOutsideUserConfig { path });
                }
                // Refused whether or not the project is trusted.
                if let Some(value) = file
                    .parsed
                    .declared_paths()
                    .find(|value| cabin_fs::path::refused_project_path(value))
                {
                    let value = value.to_owned();
                    return Err(ConfigError::NetworkPath { path, value });
                }
            }
            files.push(file);
        }
    }
    Ok(ConfigDiscovery {
        loaded_files: files,
        disabled_by_env: false,
    })
}

/// Promote a discovered config-file path into Cabin's UTF-8 model
/// path, made absolute: the file's relative settings resolve against
/// its directory, which a file found through a relative path (a
/// relative `CABIN_CONFIG`, `CABIN_CONFIG_HOME` or `HOME`) would
/// otherwise leave relative too.  A working directory that cannot be
/// read is a [`ConfigError::ConfigRead`], and a non-UTF-8 path a
/// [`ConfigError::NonUtf8Path`], never a lossy conversion or a panic.
fn utf8_config_path(path: &Path) -> Result<Utf8PathBuf, ConfigError> {
    let path = std::path::absolute(path).map_err(|source| ConfigError::ConfigRead {
        path: path.to_path_buf(),
        source,
    })?;
    Utf8PathBuf::from_path_buf(path).map_err(|path| ConfigError::NonUtf8Path { path })
}

fn read_explicit(path: &Path) -> Result<LoadedConfigFile, ConfigError> {
    let body = fs::read_to_string(path).map_err(|source| ConfigError::ExplicitConfigRead {
        path: path.to_path_buf(),
        source,
    })?;
    let parsed = parse_config_str(&body).map_err(|source| ConfigError::Parse {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(LoadedConfigFile {
        source: ConfigSource::Explicit,
        path: utf8_config_path(path)?,
        parsed,
    })
}

fn read_optional(
    path: &Path,
    source: ConfigSource,
) -> Result<Option<LoadedConfigFile>, ConfigError> {
    let body = match fs::read_to_string(path) {
        Ok(body) => body,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(ConfigError::ConfigRead {
                path: path.to_path_buf(),
                source: err,
            });
        }
    };
    let parsed = parse_config_str(&body).map_err(|source| ConfigError::Parse {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(Some(LoadedConfigFile {
        source,
        path: utf8_config_path(path)?,
        parsed,
    }))
}

/// Whether `a` and `b` resolve to one existing file, however spelled.
fn same_file(a: &Path, b: &Path) -> bool {
    matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

fn locate_user_config(env: &EnvLookup<'_>, xdg_user_config_home: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = env(cabin_env::CABIN_CONFIG_HOME)
        && !dir.is_empty()
    {
        return Some(PathBuf::from(dir).join("config.toml"));
    }
    xdg_user_config_home.map(|p| p.join("config.toml"))
}

fn env_flag_is_truthy(env: &EnvLookup<'_>, var: &'static str) -> Result<bool, ConfigError> {
    let Some(value) = env(var) else {
        return Ok(false);
    };
    let s = value.to_string_lossy();
    let trimmed = s.trim();
    cabin_env::parse_bool(trimmed).map_err(|source| ConfigError::InvalidBoolEnv {
        variable: var,
        value: trimmed.to_owned(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ConfigParseError;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use std::assert_matches;
    use std::collections::HashMap;
    use std::ffi::OsString;

    fn env_with(items: &[(&'static str, &str)]) -> EnvLookup<'static> {
        let mut map: HashMap<&'static str, OsString> = HashMap::new();
        for (k, v) in items {
            map.insert(*k, OsString::from(*v));
        }
        Box::new(move |k| map.get(k).cloned())
    }

    /// Only these variables name configuration.
    fn env_inputs(items: &[(&'static str, &str)]) -> ConfigDiscoveryInputs<'static> {
        ConfigDiscoveryInputs {
            workspace: None,
            env: env_with(items),
            xdg_user_config_home: None,
        }
    }

    /// Only the workspace at `root` names configuration.
    fn workspace_inputs(root: &Path) -> ConfigDiscoveryInputs<'_> {
        ConfigDiscoveryInputs {
            workspace: Some(WorkspaceLayout {
                root_dir: root,
                is_workspace_root: true,
            }),
            env: env_with(&[]),
            xdg_user_config_home: None,
        }
    }

    fn write_config(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join(".cabin").join("config.toml");
        assert_fs::fixture::ChildPath::new(&path)
            .write_str(body)
            .unwrap();
        path
    }

    fn write_user_config(home: &Path, body: &str) -> PathBuf {
        let path = home.join(".config").join("cabin").join("config.toml");
        assert_fs::fixture::ChildPath::new(&path)
            .write_str(body)
            .unwrap();
        path
    }

    /// The user config home (`<HOME>/.config/cabin`) Cabin resolves
    /// on Linux when `HOME` is `home` and `XDG_CONFIG_HOME` is unset.
    /// Tests inject this so they exercise the fallback chain without
    /// mutating the process environment.
    fn home_xdg_config_home(home: &Path) -> PathBuf {
        home.join(".config").join("cabin")
    }

    #[test]
    fn no_config_env_short_circuits_discovery() {
        let inputs = env_inputs(&[("CABIN_NO_CONFIG", "1")]);
        let report = discover_config_files(&inputs).unwrap();
        assert!(report.loaded_files.is_empty());
        assert!(report.disabled_by_env);
    }

    #[test]
    fn no_config_env_accepts_documented_spellings_case_insensitively() {
        for value in ["YES", "on", "True"] {
            let inputs = env_inputs(&[("CABIN_NO_CONFIG", value)]);
            let report = discover_config_files(&inputs).unwrap();
            assert!(report.disabled_by_env, "expected truthy: {value:?}");
        }
        for value in ["0", "FALSE", "no", ""] {
            let inputs = env_inputs(&[("CABIN_NO_CONFIG", value)]);
            let report = discover_config_files(&inputs).unwrap();
            assert!(!report.disabled_by_env, "expected falsy: {value:?}");
        }
    }

    #[test]
    fn no_config_env_rejects_unknown_spellings() {
        let inputs = env_inputs(&[("CABIN_NO_CONFIG", "maybe")]);
        let err = discover_config_files(&inputs).unwrap_err();
        match err {
            ConfigError::InvalidBoolEnv {
                variable, value, ..
            } => {
                assert_eq!(variable, "CABIN_NO_CONFIG");
                assert_eq!(value, "maybe");
            }
            other => panic!("expected InvalidBoolEnv, got {other:?}"),
        }
    }

    #[test]
    fn a_network_path_in_a_project_config_is_refused_on_windows() {
        for table in [
            "[registry]\nindex-path = '//server/share'",
            "[paths]\nbuild-dir = '//server/share'",
            "[paths]\ncache-dir = '//server/share'",
            "[toolchain]\ncc = '//server/share/cc'",
            "[build]\ncompiler-wrapper = '//server/share/wrapper'",
            "[patch]\ndep = { path = '//server/share' }",
            "[source-replacement]\n'https://example.com/index' = { index-path = '//server/share' }",
            "[source-replacement]\n'//server/share' = { index-path = 'mirror' }",
            "[runner]\nx86_64-unknown-linux-gnu = ['//server/share/run']",
            "[sysroot]\nx86_64-unknown-linux-gnu = '//server/share'",
        ] {
            let project = TempDir::new().unwrap();
            write_config(project.path(), table);
            let inputs = workspace_inputs(project.path());
            match discover_config_files(&inputs) {
                Err(ConfigError::NetworkPath { .. }) if cfg!(windows) => {}
                Ok(report) if !cfg!(windows) => assert_eq!(report.loaded_files.len(), 1),
                other => panic!("{table}: {other:?}"),
            }
        }
    }

    #[test]
    fn explicit_config_path_loads_a_single_file() {
        let dir = TempDir::new().unwrap();
        let config = dir.child("explicit.toml");
        config
            .write_str(
                r#"
            [build]
            profile = "release"
            "#,
            )
            .unwrap();
        let inputs = env_inputs(&[("CABIN_CONFIG", config.path().to_str().unwrap())]);
        let report = discover_config_files(&inputs).unwrap();
        assert!(!report.disabled_by_env);
        assert_eq!(report.loaded_files.len(), 1);
        let loaded = &report.loaded_files[0];
        assert_eq!(loaded.source, ConfigSource::Explicit);
        assert_eq!(loaded.path, config.to_path_buf());
        assert_eq!(loaded.parsed.build.profile.as_deref(), Some("release"));
    }

    #[test]
    fn explicit_config_path_missing_yields_clear_error() {
        let dir = TempDir::new().unwrap();
        let missing = dir.child("missing.toml").to_path_buf();
        let inputs = env_inputs(&[("CABIN_CONFIG", missing.to_str().unwrap())]);
        let err = discover_config_files(&inputs).unwrap_err();
        match err {
            ConfigError::ExplicitConfigRead {
                path: requested, ..
            } => assert_eq!(requested, missing),
            other => panic!("expected ExplicitConfigRead, got {other:?}"),
        }
    }

    #[test]
    fn user_config_is_loaded_via_cabin_config_home() {
        let home = TempDir::new().unwrap();
        let cabin_dir = home.child("cabin-conf");
        cabin_dir
            .child("config.toml")
            .write_str(
                r#"
            [registry]
            index-path = "registry"
            "#,
            )
            .unwrap();
        let inputs = env_inputs(&[("CABIN_CONFIG_HOME", cabin_dir.path().to_str().unwrap())]);
        let report = discover_config_files(&inputs).unwrap();
        assert_eq!(report.loaded_files.len(), 1);
        assert_eq!(report.loaded_files[0].source, ConfigSource::User);
    }

    #[test]
    fn user_config_is_loaded_via_xdg_config_home() {
        // The injected `xdg_user_config_home` represents the resolved
        // user config home (`<base config dir>/cabin`) given a
        // non-empty absolute `XDG_CONFIG_HOME` on Linux.
        let xdg = TempDir::new().unwrap();
        xdg.child("cabin/config.toml")
            .write_str(
                r#"
            [paths]
            cache-dir = "user-cache"
            "#,
            )
            .unwrap();
        let inputs = ConfigDiscoveryInputs {
            workspace: None,
            env: env_with(&[]),
            xdg_user_config_home: Some(xdg.path().join("cabin")),
        };
        let report = discover_config_files(&inputs).unwrap();
        assert_eq!(report.loaded_files.len(), 1);
        assert_eq!(report.loaded_files[0].source, ConfigSource::User);
        assert_eq!(
            report.loaded_files[0]
                .parsed
                .paths
                .cache_dir
                .as_deref()
                .map(|p| p.as_str().to_owned()),
            Some("user-cache".to_owned())
        );
    }

    #[test]
    fn home_fallback_locates_dot_config_cabin() {
        // When `XDG_CONFIG_HOME` is unset, `etcetera` falls back to
        // `$HOME/.config`; the injected path simulates that.
        let home = TempDir::new().unwrap();
        write_user_config(
            home.path(),
            r#"
            [build]
            profile = "release"
            "#,
        );
        let inputs = ConfigDiscoveryInputs {
            workspace: None,
            env: env_with(&[]),
            xdg_user_config_home: Some(home_xdg_config_home(home.path())),
        };
        let report = discover_config_files(&inputs).unwrap();
        assert_eq!(report.loaded_files.len(), 1);
        assert_eq!(report.loaded_files[0].source, ConfigSource::User);
    }

    #[test]
    fn cabin_config_home_overrides_xdg_user_config_home() {
        // `CABIN_CONFIG_HOME` is a Cabin-specific override and
        // wins over the xdg-resolved path.  It maps directly to
        // `<value>/config.toml` with no extra `cabin` component.
        let cabin = TempDir::new().unwrap();
        cabin
            .child("config.toml")
            .write_str(
                r#"
            [build]
            profile = "release"
            "#,
            )
            .unwrap();
        let stale_xdg = TempDir::new().unwrap();
        stale_xdg
            .child("cabin/config.toml")
            .write_str("[build]\nprofile = \"dev\"\n")
            .unwrap();
        let inputs = ConfigDiscoveryInputs {
            workspace: None,
            env: env_with(&[("CABIN_CONFIG_HOME", cabin.path().to_str().unwrap())]),
            xdg_user_config_home: Some(stale_xdg.path().join("cabin")),
        };
        let report = discover_config_files(&inputs).unwrap();
        assert_eq!(report.loaded_files.len(), 1);
        assert_eq!(report.loaded_files[0].source, ConfigSource::User);
        assert_eq!(
            report.loaded_files[0].parsed.build.profile.as_deref(),
            Some("release")
        );
    }

    #[test]
    fn workspace_layout_loads_workspace_label_when_root_declares_workspace() {
        let workspace = TempDir::new().unwrap();
        write_config(
            workspace.path(),
            r#"
            [build]
            profile = "release"
            "#,
        );
        let inputs = workspace_inputs(workspace.path());
        let report = discover_config_files(&inputs).unwrap();
        assert_eq!(report.loaded_files.len(), 1);
        assert_eq!(report.loaded_files[0].source, ConfigSource::Workspace);
    }

    #[test]
    fn workspace_layout_loads_project_label_when_root_is_single_package() {
        let package = TempDir::new().unwrap();
        write_config(
            package.path(),
            r#"
            [build]
            profile = "release"
            "#,
        );
        let inputs = ConfigDiscoveryInputs {
            workspace: Some(WorkspaceLayout {
                root_dir: package.path(),
                is_workspace_root: false,
            }),
            env: env_with(&[]),
            xdg_user_config_home: None,
        };
        let report = discover_config_files(&inputs).unwrap();
        assert_eq!(report.loaded_files.len(), 1);
        assert_eq!(report.loaded_files[0].source, ConfigSource::Package);
    }

    #[test]
    fn user_then_workspace_order_is_deterministic() {
        // The merger relies on the user config arriving *first* so
        // workspace overrides win on overlap.
        let home = TempDir::new().unwrap();
        write_user_config(
            home.path(),
            r#"
            [build]
            profile = "release"
            "#,
        );
        let workspace = TempDir::new().unwrap();
        write_config(
            workspace.path(),
            r#"
            [paths]
            cache-dir = "ws-cache"
            "#,
        );
        let inputs = ConfigDiscoveryInputs {
            workspace: Some(WorkspaceLayout {
                root_dir: workspace.path(),
                is_workspace_root: true,
            }),
            env: env_with(&[]),
            xdg_user_config_home: Some(home_xdg_config_home(home.path())),
        };
        let report = discover_config_files(&inputs).unwrap();
        assert_eq!(report.loaded_files.len(), 2);
        assert_eq!(report.loaded_files[0].source, ConfigSource::User);
        assert_eq!(report.loaded_files[1].source, ConfigSource::Workspace);
    }

    #[test]
    fn missing_user_or_workspace_files_are_not_an_error() {
        let inputs = ConfigDiscoveryInputs {
            workspace: None,
            env: env_with(&[]),
            xdg_user_config_home: None,
        };
        let report = discover_config_files(&inputs).unwrap();
        assert!(report.loaded_files.is_empty());
        assert!(!report.disabled_by_env);
    }

    #[test]
    fn parse_failure_includes_path_in_error() {
        let workspace = TempDir::new().unwrap();
        write_config(workspace.path(), "this is not toml = == ===");
        let inputs = workspace_inputs(workspace.path());
        let err = discover_config_files(&inputs).unwrap_err();
        let message = crate::error::error_chain(&err);
        assert!(
            message.contains(".cabin")
                && message.contains("config.toml")
                && message.contains("invalid TOML"),
            "expected parse error to include the file path and reason, got: {message}"
        );
    }

    #[test]
    fn empty_explicit_value_falls_back_to_normal_discovery() {
        let home = TempDir::new().unwrap();
        write_user_config(
            home.path(),
            r#"
            [build]
            profile = "release"
            "#,
        );
        let inputs = ConfigDiscoveryInputs {
            workspace: None,
            env: env_with(&[("CABIN_CONFIG", "")]),
            xdg_user_config_home: Some(home_xdg_config_home(home.path())),
        };
        let report = discover_config_files(&inputs).unwrap();
        assert_eq!(report.loaded_files.len(), 1);
        assert_eq!(report.loaded_files[0].source, ConfigSource::User);
    }

    #[test]
    fn target_conditioned_table_in_workspace_config_yields_clear_error() {
        let workspace = TempDir::new().unwrap();
        write_config(
            workspace.path(),
            r#"
            [target.'cfg(os = "linux")'.toolchain]
            cxx = "clang++"
            "#,
        );
        let inputs = workspace_inputs(workspace.path());
        let err = discover_config_files(&inputs).unwrap_err();
        let message = crate::error::error_chain(&err);
        assert!(
            message.contains("target-conditioned config tables are not supported"),
            "expected target-conditioned rejection, got: {message}"
        );
    }

    /// A project cannot trust itself, even with an empty list.
    #[test]
    fn trust_is_rejected_outside_the_user_config() {
        for populated in [true, false] {
            let project = TempDir::new().unwrap();
            let body = if populated {
                format!("[trust]\nprojects = [{:?}]\n", project.path())
            } else {
                "[trust]\n".to_owned()
            };
            let path = write_config(project.path(), &body);
            let inputs = workspace_inputs(project.path());
            let err = discover_config_files(&inputs).unwrap_err();
            assert_matches!(
                &err,
                ConfigError::TrustOutsideUserConfig { path: p } if *p == path,
                "{err}"
            );
        }
    }

    #[test]
    fn term_is_rejected_outside_the_user_and_explicit_config() {
        // An empty table too: it is as ineffective as a populated one.
        for (body, is_workspace_root) in [
            ("[term]\ncolor = \"never\"\n", true),
            ("[term]\nquiet = true\n", false),
            ("[term]\n", true),
        ] {
            let project = TempDir::new().unwrap();
            let path = write_config(project.path(), body);
            let inputs = ConfigDiscoveryInputs {
                workspace: Some(WorkspaceLayout {
                    root_dir: project.path(),
                    is_workspace_root,
                }),
                env: env_with(&[]),
                xdg_user_config_home: None,
            };
            let err = discover_config_files(&inputs).unwrap_err();
            assert_matches!(
                &err,
                ConfigError::TermOutsideUserConfig { path: p } if *p == path,
                "{err}"
            );
        }

        let home = TempDir::new().unwrap();
        write_user_config(home.path(), "[term]\ncolor = \"never\"\n");
        let explicit = home.path().join("explicit.toml");
        std::fs::write(&explicit, "[term]\nverbose = true\n").unwrap();
        let user = ConfigDiscoveryInputs {
            workspace: None,
            env: env_with(&[]),
            xdg_user_config_home: Some(home_xdg_config_home(home.path())),
        };
        assert_eq!(discover_config_files(&user).unwrap().loaded_files.len(), 1);
        let explicit = env_inputs(&[("CABIN_CONFIG", explicit.to_str().unwrap())]);
        assert_eq!(
            discover_config_files(&explicit).unwrap().loaded_files.len(),
            1
        );

        // A user config that is also the project's file keeps its `[term]`,
        // and still counts as project config for everything else.
        let project = TempDir::new().unwrap();
        write_config(project.path(), "[term]\ncolor = \"never\"\n");
        // Spelled apart from the workspace's path, as a relative or
        // symlinked `CABIN_CONFIG_HOME` would be.
        std::fs::create_dir(project.path().join("sub")).unwrap();
        let home = project.path().join("sub/../.cabin");
        let shared = ConfigDiscoveryInputs {
            workspace: Some(WorkspaceLayout {
                root_dir: project.path(),
                is_workspace_root: true,
            }),
            env: env_with(&[("CABIN_CONFIG_HOME", home.to_str().unwrap())]),
            xdg_user_config_home: None,
        };
        let loaded = discover_config_files(&shared).unwrap().loaded_files;
        assert_eq!(
            loaded.iter().map(|file| file.source).collect::<Vec<_>>(),
            [ConfigSource::User, ConfigSource::Workspace]
        );
    }

    #[test]
    fn unsupported_auth_table_in_workspace_config_yields_clear_error() {
        let workspace = TempDir::new().unwrap();
        write_config(
            workspace.path(),
            r#"
            [auth]
            token = "secret"
            "#,
        );
        let inputs = workspace_inputs(workspace.path());
        let err = discover_config_files(&inputs).unwrap_err();
        let message = crate::error::error_chain(&err);
        assert!(
            message.contains("does not handle credentials"),
            "expected auth rejection, got: {message}"
        );
    }

    #[test]
    fn a_disabled_configuration_reads_not_even_the_named_file() {
        let missing = TempDir::new().unwrap().path().join("missing.toml");
        let inputs = ConfigDiscoveryInputs {
            workspace: None,
            env: Box::new(move |name| match name {
                cabin_env::CABIN_NO_CONFIG => Some("1".into()),
                cabin_env::CABIN_CONFIG => Some(missing.clone().into_os_string()),
                _ => None,
            }),
            xdg_user_config_home: None,
        };
        let report = discover_config_files(&inputs).unwrap();
        assert!(report.disabled_by_env);
        assert_eq!(report.loaded_files, []);
    }

    /// Each way to name a file, with the source that it stands for.
    fn named(way: ConfigSource, dir: &Path) -> (PathBuf, ConfigDiscoveryInputs<'_>) {
        let (variable, file) = match way {
            ConfigSource::Explicit => (cabin_env::CABIN_CONFIG, dir.join("config.toml")),
            ConfigSource::User => (cabin_env::CABIN_CONFIG_HOME, dir.join("config.toml")),
            ConfigSource::Workspace | ConfigSource::Package => (
                cabin_env::CABIN_CONFIG_HOME,
                dir.join(".cabin").join("config.toml"),
            ),
        };
        let value = match way {
            ConfigSource::Explicit => file.clone(),
            ConfigSource::User => dir.to_path_buf(),
            ConfigSource::Workspace | ConfigSource::Package => PathBuf::new(),
        };
        let inputs = ConfigDiscoveryInputs {
            workspace: matches!(way, ConfigSource::Workspace | ConfigSource::Package).then_some(
                WorkspaceLayout {
                    root_dir: dir,
                    is_workspace_root: way == ConfigSource::Workspace,
                },
            ),
            env: Box::new(move |name| (name == variable).then(|| value.clone().into_os_string())),
            xdg_user_config_home: None,
        };
        (file, inputs)
    }

    const WAYS: [ConfigSource; 4] = [
        ConfigSource::Explicit,
        ConfigSource::User,
        ConfigSource::Workspace,
        ConfigSource::Package,
    ];

    /// Only a file that is not there is passed over, and not where
    /// `CABIN_CONFIG` names it.
    #[test]
    fn a_file_that_cannot_be_read_or_parsed_is_an_error_that_names_it() {
        for way in WAYS {
            let dir = TempDir::new().unwrap();
            let (file, inputs) = named(way, dir.path());
            if way != ConfigSource::Explicit {
                assert_eq!(discover_config_files(&inputs).unwrap().loaded_files, []);
            }
            // Not a file that can be read, whoever runs the test.
            fs::create_dir_all(&file).unwrap();
            match discover_config_files(&inputs).unwrap_err() {
                ConfigError::ExplicitConfigRead { path, source } => {
                    assert_eq!((way, &path), (ConfigSource::Explicit, &file));
                    assert_ne!(source.kind(), std::io::ErrorKind::NotFound);
                }
                ConfigError::ConfigRead { path, source } => {
                    assert_ne!(way, ConfigSource::Explicit);
                    assert_eq!(path, file);
                    assert_ne!(source.kind(), std::io::ErrorKind::NotFound);
                }
                other => panic!("{way:?}: {other:?}"),
            }

            fs::remove_dir(&file).unwrap();
            fs::write(&file, "[build]\njobs = 0\n").unwrap();
            match discover_config_files(&inputs).unwrap_err() {
                ConfigError::Parse { path, source } => {
                    assert_eq!(path, file, "{way:?}");
                    let value = "0".to_owned();
                    assert_eq!(source, ConfigParseError::InvalidBuildJobs { value });
                }
                other => panic!("{way:?}: {other:?}"),
            }

            fs::write(&file, "[build]\njobs = 1\n").unwrap();
            let loaded = discover_config_files(&inputs).unwrap().loaded_files;
            assert_eq!((loaded.len(), loaded[0].source), (1, way));
            assert_eq!(loaded[0].path.as_std_path(), file);
            let jobs = loaded[0].parsed.build.jobs.map(cabin_core::BuildJobs::get);
            assert_eq!(jobs, Some(1));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_file_below_a_name_that_is_not_utf8_is_refused() {
        use std::os::unix::ffi::OsStrExt as _;
        for way in WAYS {
            let dir = TempDir::new().unwrap();
            // Another name can be made here.
            dir.child("plain").create_dir_all().unwrap();
            let odd = dir.path().join(std::ffi::OsStr::from_bytes(b"odd-\xff"));
            let (file, inputs) = named(way, &odd);
            if fs::create_dir_all(file.parent().unwrap()).is_err() {
                eprintln!("skipping: this file system refuses names that are not UTF-8");
                return;
            }
            fs::write(&file, "").unwrap();
            match discover_config_files(&inputs).unwrap_err() {
                ConfigError::NonUtf8Path { path } => assert_eq!(path, file, "{way:?}"),
                other => panic!("{way:?}: {other:?}"),
            }
        }
    }

    #[test]
    fn an_empty_config_home_counts_as_unset() {
        let home = TempDir::new().unwrap();
        home.child("config.toml").write_str("").unwrap();
        let inputs = ConfigDiscoveryInputs {
            workspace: None,
            env: env_with(&[(cabin_env::CABIN_CONFIG_HOME, "")]),
            xdg_user_config_home: Some(home.path().to_path_buf()),
        };
        let loaded = discover_config_files(&inputs).unwrap().loaded_files;
        assert_eq!(loaded.len(), 1);
        assert_eq!(
            loaded[0].path.as_std_path(),
            home.path().join("config.toml")
        );
    }

    #[test]
    fn two_paths_are_one_file_only_if_both_exist() {
        let dir = TempDir::new().unwrap();
        dir.child("a/file").touch().unwrap();
        dir.child("b").touch().unwrap();
        let path = |name: &str| dir.path().join(name);
        assert!(same_file(&path("a/file"), &path("a/../a/file")));
        assert!(!same_file(&path("a/file"), &path("b")));
        assert!(!same_file(&path("a/file"), &path("missing")));
        assert!(!same_file(&path("missing"), &path("missing")));
    }
}
