use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use cabin_core::PackageName;
use cabin_core::registry::{
    REGISTRY_CONFIG_SCHEMA, REGISTRY_KIND, api_url_error, present_field, relative_subdir_is_safe,
};
use serde::{Deserialize, Serialize};

use crate::atomic::atomically_write;
use crate::error::RegistryError;

/// Filename of the top-level registry config inside `<registry>/`.
pub const REGISTRY_CONFIG_FILENAME: &str = "config.json";

/// Default subdirectory names. `config.json` may override them, but
/// the defaults are the only shapes the file registry emits.
const DEFAULT_PACKAGES_DIR: &str = "packages";
const DEFAULT_ARCHIVES_DIR: &str = "archives";

/// Parsed and validated `<registry>/config.json`.  Schema-version `2`
/// only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegistryConfig {
    schema: u32,
    kind: String,
    packages: String,
    archives: String,
    /// This and the next two tell clients of an HTTP copy of this
    /// registry where and how to ask.  Unused here: read so that
    /// publishing into such a registry works.
    #[serde(
        default,
        deserialize_with = "present_field",
        skip_serializing_if = "Option::is_none"
    )]
    dl: Option<String>,
    #[serde(
        default,
        rename = "auth-required",
        deserialize_with = "present_field",
        skip_serializing_if = "Option::is_none"
    )]
    auth_required: Option<bool>,
    #[serde(
        default,
        deserialize_with = "present_field",
        skip_serializing_if = "Option::is_none"
    )]
    api: Option<String>,
}

impl RegistryConfig {
    /// Default config emitted when `cabin publish --registry-dir`
    /// initializes a fresh registry.
    fn fresh() -> Self {
        Self {
            schema: REGISTRY_CONFIG_SCHEMA,
            kind: REGISTRY_KIND.to_owned(),
            packages: DEFAULT_PACKAGES_DIR.to_owned(),
            archives: DEFAULT_ARCHIVES_DIR.to_owned(),
            dl: None,
            auth_required: None,
            api: None,
        }
    }

    fn validate(&self, path: &Path) -> Result<(), RegistryError> {
        if self.schema != REGISTRY_CONFIG_SCHEMA {
            return Err(RegistryError::InvalidConfig {
                path: path.to_path_buf(),
                message: format!(
                    "unsupported schema version {} (expected {REGISTRY_CONFIG_SCHEMA})",
                    self.schema
                ),
            });
        }
        if self.kind != REGISTRY_KIND {
            return Err(RegistryError::InvalidConfig {
                path: path.to_path_buf(),
                message: format!(
                    "unsupported kind {:?} (expected {REGISTRY_KIND:?})",
                    self.kind
                ),
            });
        }
        validate_subdir(path, "packages", &self.packages)?;
        validate_subdir(path, "archives", &self.archives)?;
        // All that decides here is `api_url_error`, through `url`'s
        // parser, which Verus has no model of.
        // `opens_the_config_of_a_registry_served_over_http` covers it.
        if let Some(api) = &self.api
            && let Some(message) = api_url_error(api)
        {
            return Err(RegistryError::InvalidConfig {
                path: path.to_path_buf(),
                message,
            });
        }
        Ok(())
    }
}

/// A file registry, or the one that [`FileRegistry::initialize`]
/// creates.  Keeps the on-disk root and parsed config together so the
/// publish flow can resolve every path through it.
#[derive(Debug, Clone)]
pub struct FileRegistry {
    root: PathBuf,
    config: RegistryConfig,
    /// `true` if there was no `config.json`, so this invocation creates
    /// it (or *would* create it in dry-run mode).
    initialized_now: bool,
}

impl FileRegistry {
    /// Open an existing registry at `root`.  Fails if `config.json` is
    /// missing or invalid.
    ///
    /// # Errors
    /// Returns [`RegistryError::InvalidConfig`] when `config.json` is
    /// absent or fails validation (unsupported schema/kind, or an
    /// empty/unsafe `packages`/`archives` subdir),
    /// [`RegistryError::Io`] when the file cannot be read, and
    /// [`RegistryError::ConfigJson`] when its contents are not valid
    /// config JSON (including unknown fields).
    pub fn open(root: &Path) -> Result<Self, RegistryError> {
        let root = root.to_path_buf();
        let config_path = root.join(REGISTRY_CONFIG_FILENAME);
        if !config_path.is_file() {
            return Err(RegistryError::InvalidConfig {
                path: root,
                message: format!("{REGISTRY_CONFIG_FILENAME} is missing or invalid"),
            });
        }
        let body = fs::read_to_string(&config_path).map_err(|source| RegistryError::Io {
            path: config_path.clone(),
            source,
        })?;
        let config: RegistryConfig =
            serde_json::from_str(&body).map_err(|error| RegistryError::ConfigJson {
                path: config_path.clone(),
                error,
            })?;
        config.validate(&config_path)?;
        Ok(Self {
            root,
            config,
            initialized_now: false,
        })
    }

    /// Open the registry at `root` without writing anything.  If it has
    /// no `config.json`, the result describes the layout that
    /// [`Self::initialize`] creates.
    ///
    /// # Errors
    /// Propagates the errors of [`Self::open`] when `config.json` is
    /// present; otherwise infallible.
    pub fn inspect(root: &Path) -> Result<Self, RegistryError> {
        if root.join(REGISTRY_CONFIG_FILENAME).is_file() {
            return Self::open(root);
        }
        Ok(Self {
            root: root.to_path_buf(),
            config: RegistryConfig::fresh(),
            initialized_now: true,
        })
    }

    /// Create `config.json` and the layout directories if
    /// [`Self::inspect`] found no `config.json`.
    ///
    /// Outside Verus: the only decision is what `Path::is_file`, which has
    /// no specification, answered in [`Self::inspect`].  The answer must
    /// still hold here: this replaces a `config.json` that was written in
    /// between.  `initialize_creates_layout` and
    /// `initialize_leaves_an_existing_registry_alone` cover both answers.
    ///
    /// # Errors
    /// Returns [`RegistryError::Io`] if creating a directory or writing
    /// `config.json` fails, or [`RegistryError::Json`] if serializing
    /// the default config fails.
    pub fn initialize(&self) -> Result<(), RegistryError> {
        if !self.initialized_now {
            return Ok(());
        }
        let create = |path: &Path| {
            fs::create_dir_all(path).map_err(|source| RegistryError::Io {
                path: path.to_path_buf(),
                source,
            })
        };
        create(&self.root)?;
        let mut body = serde_json::to_string_pretty(&self.config)?;
        body.push('\n');
        atomically_write(&self.root.join(REGISTRY_CONFIG_FILENAME), body.as_bytes())?;
        create(&self.packages_dir())?;
        create(&self.archives_dir())
    }

    /// Refuse a symlink at any existing component of `path` below the
    /// root.  The root may be a link: the user named it.
    pub(crate) fn refuse_symlinks_below(&self, path: &Path) -> Result<(), RegistryError> {
        match cabin_fs::first_symlink_below(&self.root, path) {
            Ok(None) => Ok(()),
            Ok(Some(path)) => Err(RegistryError::SymlinkInRegistry { path }),
            Err(source) => Err(RegistryError::Io {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Whether [`Self::inspect`] found no `config.json`.  Surfaced in
    /// the publish report so dry-run output can say "registry would be
    /// initialized".
    pub fn was_initialized_now(&self) -> bool {
        self.initialized_now
    }

    /// Directory containing per-package index files
    /// (`packages/<name>.json` for a bare name,
    /// `packages/<scope>/<name>.json` for a scoped one).
    pub fn packages_dir(&self) -> PathBuf {
        self.root.join(&self.config.packages)
    }

    /// Directory containing per-package artifact directories
    /// (`archives/<name>/` for a bare name,
    /// `archives/<scope>/<name>/` for a scoped one).
    pub fn archives_dir(&self) -> PathBuf {
        self.root.join(&self.config.archives)
    }

    /// Absolute path of the package index file for `name`.  A scoped
    /// name nests its `.json` under a scope directory; every path
    /// segment is one `path_components` element, never the full
    /// name string.
    pub fn package_index_path(&self, name: &PackageName) -> PathBuf {
        let mut path = self.packages_dir();
        if let Some(scope) = name.scope() {
            path.push(scope);
        }
        path.join(format!("{}.json", name.base_name()))
    }

    /// Absolute path of the per-package artifact directory for
    /// `name`.
    pub fn artifact_dir_for(&self, name: &PackageName) -> PathBuf {
        name.path_components()
            .fold(self.archives_dir(), |dir, c| dir.join(c))
    }

    /// Absolute path of the artifact for one immutable
    /// (name, version, revision) unit.  The filename flattens a
    /// scoped name to `<scope>-<name>` and embeds the packaging
    /// revision, so a downloaded archive stays self-identifying
    /// outside the registry tree and superseded revisions keep their
    /// own files - the same shape the hosted registry serves.
    pub fn artifact_path(
        &self,
        name: &PackageName,
        version: &semver::Version,
        revision: &str,
    ) -> PathBuf {
        self.artifact_dir_for(name)
            .join(format!("{}-{version}-{revision}.zip", name.artifact_stem()))
    }

    /// `source.path` value to embed in package index metadata for one
    /// `(name, version, revision)`.  The path is forward-slashed and
    /// relative to the package index file's parent directory so
    /// static sparse-HTTP serving sees consistent links.
    ///
    /// The climb back to the registry root is one `..` per *normal
    /// path component* of the configured `packages` subdir (which
    /// may be nested, e.g. `a/b`) plus one for a scoped name's scope
    /// directory; the descent then mirrors
    /// [`FileRegistry::artifact_path`].  Counting and rendering use
    /// the same `Path::components` semantics as the config
    /// validation, so legal-but-unnormalized values (`./packages`,
    /// `packages/`, platform separators) climb and render exactly
    /// where the index document really sits.  For the default config
    /// this yields `../archives/<name>/<name>-<version>-<revision>.zip`
    /// for a bare name and
    /// `../../archives/<scope>/<name>/<scope>-<name>-<version>-<revision>.zip`
    /// for a scoped one; only the scoped shape is one the hosted
    /// registry accepts.
    pub fn relative_source_path(
        &self,
        name: &PackageName,
        version: &semver::Version,
        revision: &str,
    ) -> String {
        let climb =
            subdir_normal_components(&self.config.packages).count() + usize::from(name.is_scoped());
        let mut out = String::new();
        for _ in 0..climb {
            out.push_str("../");
        }
        let descent: Vec<&str> = subdir_normal_components(&self.config.archives)
            .chain(name.path_components())
            .collect();
        out.push_str(&descent.join("/"));
        let _ = write!(out, "/{}-{version}-{revision}.zip", name.artifact_stem());
        out
    }
}

/// Normal path components of a config-declared subdirectory, under
/// the same path semantics [`validate_subdir`] accepts: `.` segments
/// are legal and contribute neither depth nor a rendered segment.
/// Non-UTF-8 components cannot occur (the value comes from JSON).
fn subdir_normal_components(value: &str) -> impl Iterator<Item = &str> {
    Path::new(value).components().filter_map(|c| match c {
        std::path::Component::Normal(part) => part.to_str(),
        _ => None,
    })
}

/// Reject `..`-bearing or absolute config-declared subdirectories;
/// the registry must stay self-contained.
fn validate_subdir(path: &Path, field: &str, value: &str) -> Result<(), RegistryError> {
    if value.is_empty() {
        return Err(RegistryError::InvalidConfig {
            path: path.to_path_buf(),
            message: format!("{field} is empty"),
        });
    }
    if !relative_subdir_is_safe(value) {
        return Err(RegistryError::InvalidConfig {
            path: path.to_path_buf(),
            message: format!("{field} must be a relative subdirectory, not {value:?}"),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use predicates::prelude::*;
    use std::assert_matches;

    /// The registry at `root`, created if there is none.
    fn initialized(root: &Path) -> FileRegistry {
        let registry = FileRegistry::inspect(root).unwrap();
        registry.initialize().unwrap();
        registry
    }

    #[test]
    fn initialize_creates_layout() {
        let dir = TempDir::new().unwrap();
        let registry = initialized(dir.path());
        assert!(registry.was_initialized_now());
        let config = dir.child(REGISTRY_CONFIG_FILENAME);
        config.assert(predicate::path::is_file());
        dir.child("packages").assert(predicate::path::is_dir());
        dir.child("archives").assert(predicate::path::is_dir());
        let body = fs::read_to_string(config.path()).unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["schema"], 2);
        assert_eq!(value["kind"], "file-registry");
    }

    #[test]
    fn initialize_leaves_an_existing_registry_alone() {
        let dir = TempDir::new().unwrap();
        let written = r#"{"schema":2,"kind":"file-registry","packages":"meta","archives":"blobs"}"#;
        let config = dir.child(REGISTRY_CONFIG_FILENAME);
        config.write_str(written).unwrap();
        assert!(!initialized(dir.path()).was_initialized_now());
        config.assert(written);
        dir.child("meta").assert(predicate::path::missing());
        dir.child("blobs").assert(predicate::path::missing());
    }

    #[test]
    fn open_existing_registry_succeeds() {
        let dir = TempDir::new().unwrap();
        initialized(dir.path());
        let opened = FileRegistry::open(dir.path()).unwrap();
        assert!(!opened.was_initialized_now());
    }

    #[test]
    fn open_rejects_missing_config() {
        let dir = TempDir::new().unwrap();
        let err = FileRegistry::open(dir.path()).unwrap_err();
        match err {
            RegistryError::InvalidConfig { message, .. } => {
                assert!(message.contains(REGISTRY_CONFIG_FILENAME));
            }
            other => panic!("expected InvalidConfig, got {other:?}"),
        }
    }

    /// A registry that is also served over HTTP can declare what its
    /// clients need, and publishing into it must still work.  What the
    /// local index loader refuses is refused here too.
    #[test]
    fn opens_the_config_of_a_registry_served_over_http() {
        let dir = TempDir::new().unwrap();
        let config = dir.child(REGISTRY_CONFIG_FILENAME);
        let open = |declared: &str| {
            let base = r#""schema":2,"kind":"file-registry","packages":"packages""#;
            config
                .write_str(&format!(r#"{{{base},"archives":"archives",{declared}}}"#))
                .unwrap();
            FileRegistry::open(dir.path())
        };
        for good in [
            r#""dl":"https://static.example.com""#,
            r#""auth-required":true"#,
            r#""api":"https://api.example.com""#,
        ] {
            open(good).unwrap();
        }
        for bad in [
            r#""dl":null"#,
            r#""auth-required":null"#,
            r#""api":null"#,
            r#""api":"""#,
            r#""api":"ftp://api.example.com""#,
        ] {
            open(bad).unwrap_err();
        }
    }

    #[test]
    fn rejects_invalid_schema() {
        let dir = TempDir::new().unwrap();
        dir.child(REGISTRY_CONFIG_FILENAME)
            .write_str(
                r#"{"schema":99,"kind":"file-registry","packages":"packages","archives":"archives"}"#,
            )
            .unwrap();
        let err = FileRegistry::open(dir.path()).unwrap_err();
        match err {
            RegistryError::InvalidConfig { message, .. } => {
                assert!(message.contains("99"));
            }
            other => panic!("expected InvalidConfig, got {other:?}"),
        }
    }

    #[test]
    fn rejects_invalid_kind() {
        let dir = TempDir::new().unwrap();
        dir.child(REGISTRY_CONFIG_FILENAME)
            .write_str(
                r#"{"schema":2,"kind":"http-registry","packages":"packages","archives":"archives"}"#,
            )
            .unwrap();
        let err = FileRegistry::open(dir.path()).unwrap_err();
        assert_matches!(err, RegistryError::InvalidConfig { .. });
    }

    #[test]
    fn rejects_unknown_config_field() {
        let dir = TempDir::new().unwrap();
        dir.child(REGISTRY_CONFIG_FILENAME)
            .write_str(
                r#"{"schema":2,"kind":"file-registry","packages":"packages","archives":"archives","extra":"nope"}"#,
            )
            .unwrap();
        let err = FileRegistry::open(dir.path()).unwrap_err();
        assert_matches!(err, RegistryError::ConfigJson { .. });
    }

    /// Schema 1 named the directory field `artifacts`; it has no alias.
    #[test]
    fn rejects_a_schema_1_config() {
        let dir = TempDir::new().unwrap();
        dir.child(REGISTRY_CONFIG_FILENAME)
            .write_str(
                r#"{"schema":1,"kind":"file-registry","packages":"packages","artifacts":"artifacts"}"#,
            )
            .unwrap();
        let rendered = FileRegistry::open(dir.path()).unwrap_err().to_string();
        assert!(rendered.contains("`artifacts`"), "{rendered}");
    }

    /// serde quotes the unknown field back, so a registry directory can put
    /// arbitrary bytes into the message this error renders.
    #[test]
    fn config_parse_errors_cannot_smuggle_terminal_escapes() {
        let dir = TempDir::new().unwrap();
        dir.child(REGISTRY_CONFIG_FILENAME)
            .write_str(
                r#"{"schema":2,"kind":"file-registry","packages":"packages","archives":"archives","\u001b[2Khidden":"nope"}"#,
            )
            .unwrap();
        let rendered = FileRegistry::open(dir.path()).unwrap_err().to_string();
        assert!(
            rendered.contains(r"\u{1b}[2Khidden"),
            "not escaped: {rendered}"
        );
        assert!(!rendered.contains('\u{1b}'), "not escaped: {rendered}");
    }

    #[test]
    fn rejects_traversal_in_subdir() {
        let dir = TempDir::new().unwrap();
        dir.child(REGISTRY_CONFIG_FILENAME)
            .write_str(
                r#"{"schema":2,"kind":"file-registry","packages":"../escape","archives":"archives"}"#,
            )
            .unwrap();
        let err = FileRegistry::open(dir.path()).unwrap_err();
        match err {
            RegistryError::InvalidConfig { message, .. } => {
                assert!(message.contains("escape"));
            }
            other => panic!("expected InvalidConfig, got {other:?}"),
        }
    }

    #[test]
    fn paths_are_deterministic() {
        let dir = TempDir::new().unwrap();
        let registry = initialized(dir.path());
        let v = semver::Version::parse("10.2.1").unwrap();
        let fmt = PackageName::new("fmt").unwrap();
        assert_eq!(
            registry.package_index_path(&fmt),
            dir.path().join("packages/fmt.json")
        );
        assert_eq!(
            registry.artifact_path(&fmt, &v, "aaaaaaaaaaaaaaaa"),
            dir.path()
                .join("archives/fmt/fmt-10.2.1-aaaaaaaaaaaaaaaa.zip")
        );
        assert_eq!(
            registry.relative_source_path(&fmt, &v, "aaaaaaaaaaaaaaaa"),
            "../archives/fmt/fmt-10.2.1-aaaaaaaaaaaaaaaa.zip"
        );
    }

    /// A scoped name nests one directory per component in both trees
    /// and flattens to `<scope>-<name>` inside the artifact filename;
    /// the relative source link climbs one extra level because the
    /// index document sits inside the scope directory.  The shapes
    /// match what the hosted registry serves and validates.
    #[test]
    fn scoped_paths_nest_per_component() {
        let dir = TempDir::new().unwrap();
        let registry = initialized(dir.path());
        let v = semver::Version::parse("1.0.0").unwrap();
        let name = PackageName::new("fmtlib/fmt").unwrap();
        assert_eq!(
            registry.package_index_path(&name),
            dir.path().join("packages/fmtlib/fmt.json")
        );
        assert_eq!(
            registry.artifact_path(&name, &v, "aaaaaaaaaaaaaaaa"),
            dir.path()
                .join("archives/fmtlib/fmt/fmtlib-fmt-1.0.0-aaaaaaaaaaaaaaaa.zip")
        );
        assert_eq!(
            registry.relative_source_path(&name, &v, "aaaaaaaaaaaaaaaa"),
            "../../archives/fmtlib/fmt/fmtlib-fmt-1.0.0-aaaaaaaaaaaaaaaa.zip"
        );
    }

    /// The configured `packages` / `archives` subdirs may be nested
    /// (`a/b` is legal); the relative source link climbs one `..`
    /// per normal component of the packages subdir, so the emitted
    /// link resolves from the index document's real location.
    #[test]
    fn relative_source_path_climbs_nested_packages_subdirs() {
        let dir = TempDir::new().unwrap();
        dir.child("config.json")
            .write_str(
                r#"{"schema":2,"kind":"file-registry","packages":"meta/packages","archives":"blobs"}"#,
            )
            .unwrap();
        let registry = initialized(dir.path());
        let v = semver::Version::parse("1.0.0").unwrap();
        assert_eq!(
            registry.relative_source_path(
                &PackageName::new("fmt").unwrap(),
                &v,
                "aaaaaaaaaaaaaaaa"
            ),
            "../../blobs/fmt/fmt-1.0.0-aaaaaaaaaaaaaaaa.zip"
        );
        assert_eq!(
            registry.relative_source_path(
                &PackageName::new("fmtlib/fmt").unwrap(),
                &v,
                "aaaaaaaaaaaaaaaa"
            ),
            "../../../blobs/fmtlib/fmt/fmtlib-fmt-1.0.0-aaaaaaaaaaaaaaaa.zip"
        );
    }

    /// Legal-but-unnormalized subdir values (`./packages`, trailing
    /// separator, a bare `.`) contribute depth and rendered segments
    /// by their *normal* path components only - matching where the
    /// index document actually lands on disk.
    #[test]
    fn relative_source_path_normalizes_dot_and_trailing_separators() {
        let dir = TempDir::new().unwrap();
        dir.child("config.json")
            .write_str(
                r#"{"schema":2,"kind":"file-registry","packages":"./packages/","archives":"./blobs"}"#,
            )
            .unwrap();
        let registry = initialized(dir.path());
        let v = semver::Version::parse("1.0.0").unwrap();
        assert_eq!(
            registry.relative_source_path(
                &PackageName::new("fmt").unwrap(),
                &v,
                "aaaaaaaaaaaaaaaa"
            ),
            "../blobs/fmt/fmt-1.0.0-aaaaaaaaaaaaaaaa.zip"
        );

        let dir = TempDir::new().unwrap();
        dir.child("config.json")
            .write_str(r#"{"schema":2,"kind":"file-registry","packages":".","archives":"blobs"}"#)
            .unwrap();
        let registry = initialized(dir.path());
        // Index docs sit at the registry root: no climb at all for a
        // bare name, one level for a scoped one.
        assert_eq!(
            registry.relative_source_path(
                &PackageName::new("fmt").unwrap(),
                &v,
                "aaaaaaaaaaaaaaaa"
            ),
            "blobs/fmt/fmt-1.0.0-aaaaaaaaaaaaaaaa.zip"
        );
        assert_eq!(
            registry.relative_source_path(
                &PackageName::new("fmtlib/fmt").unwrap(),
                &v,
                "aaaaaaaaaaaaaaaa"
            ),
            "../blobs/fmtlib/fmt/fmtlib-fmt-1.0.0-aaaaaaaaaaaaaaaa.zip"
        );
    }

    #[test]
    fn inspect_does_not_create_layout() {
        let dir = TempDir::new().unwrap();
        let registry = FileRegistry::inspect(dir.path()).unwrap();
        assert!(registry.was_initialized_now());
        dir.child(REGISTRY_CONFIG_FILENAME)
            .assert(predicate::path::missing());
        dir.child("packages").assert(predicate::path::missing());
    }
}
