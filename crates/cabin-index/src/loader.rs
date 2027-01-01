use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use cabin_core::registry::{
    REGISTRY_CONFIG_SCHEMA, REGISTRY_KIND, api_url_error, present_field, relative_subdir_is_safe,
};
use cabin_core::{Condition, PackageName};
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::error::IndexError;
use crate::model::{
    BuildScript, IndexEntry, IndexPackageDependency, PackageIndex, ResolutionMetadata,
    RevisionMetadata, SourceKind, SourceLocation, UnreadableVersion, VersionMetadata,
};
use crate::walk::walk_dependencies;

/// How to interpret a `source.path` value when parsing one
/// `<name>.json` file.
///
/// `cabin-index`'s file loader uses [`SourceContext::LocalDir`] (the
/// package file's parent directory) to resolve relative paths into
/// absolute filesystem paths. `cabin-index-http` uses
/// [`SourceContext::HttpUrl`] (the package metadata URL) to resolve
/// against an HTTP base.  Both feed [`parse_package_entry`].
pub enum SourceContext<'a> {
    /// Resolve relative `source.path` values against this filesystem
    /// directory; produce [`SourceLocation::LocalPath`].
    LocalDir(&'a Path),
    /// Caller-supplied resolver.  Used by the HTTP loader to convert
    /// `source.path` strings into absolute URLs without coupling
    /// `cabin-index` to a URL parser.
    HttpUrl(&'a dyn Fn(&str) -> Result<String, IndexError>),
}

impl std::fmt::Debug for SourceContext<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SourceContext::LocalDir(path) => f
                .debug_tuple("SourceContext::LocalDir")
                .field(path)
                .finish(),
            SourceContext::HttpUrl(_) => f.write_str("SourceContext::HttpUrl(<resolver>)"),
        }
    }
}

/// A file index opened for reading package documents by name, so a
/// resolution reads the documents it needs rather than the whole
/// registry.
///
/// Two on-disk shapes are accepted:
///
/// 1. **Registry-root layout**.  When `<root>/config.json` exists it
///    must be a valid Cabin file-registry config; package documents
///    are read from `<root>/<config.packages>/`.  Source paths
///    recorded in those documents resolve relative to the document's
///    parent directory, so the published
///    `"../archives/<name>/<name>-<version>-<revision>.zip"` form
///    lands at `<root>/archives/<name>/<name>-<version>-<revision>.zip`.
///    The `config.archives` field is accepted for schema
///    compatibility but is not consulted during resolution.
/// 2. **Flat layout**.  Used by hand-written fixtures that drop
///    `<name>.json` directly under `<root>` with no `config.json`.
///    Source paths resolve relative to `<root>`.
///
/// In both shapes a scoped package `<scope>/<name>` nests exactly one
/// level deeper as `<scope>/<name>.json`; its source paths resolve
/// relative to the scope directory (matching the published
/// `"../../<archives>/<scope>/<name>/..."` form), and the declared
/// `name` must equal `<scope>/<name>`.
#[derive(Debug, Clone)]
pub struct FileIndex {
    root: PathBuf,
    packages_dir: PathBuf,
    keep_documents: bool,
}

impl FileIndex {
    /// Open the index at `path`, validating its `config.json` when it
    /// has one.  No package document is read.
    ///
    /// # Errors
    /// Returns [`IndexError::NotADirectory`] when `path` or the
    /// resolved packages directory is not a directory, and propagates
    /// the registry-root `config.json` errors (`Io` / `Json` /
    /// [`IndexError::InvalidRegistryConfig`]).
    pub fn open(path: impl AsRef<Path>) -> Result<Self, IndexError> {
        let path = path.as_ref();
        if !path.is_dir() {
            return Err(IndexError::NotADirectory {
                path: path.to_path_buf(),
            });
        }
        let packages_dir = if path.join("config.json").is_file() {
            load_registry_config(path)?
        } else {
            path.to_path_buf()
        };
        if !packages_dir.is_dir() {
            return Err(IndexError::NotADirectory { path: packages_dir });
        }
        Ok(Self {
            root: path.to_path_buf(),
            packages_dir,
            keep_documents: false,
        })
    }

    /// Whether each entry read keeps its [`IndexEntry::document`].
    #[must_use]
    pub fn keep_documents(mut self, keep: bool) -> Self {
        self.keep_documents = keep;
        self
    }

    /// The directory the index was opened at.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where `name`'s document lives: `<name>.json` or
    /// `<scope>/<name>.json` under the packages directory.
    fn package_path(&self, name: &PackageName) -> PathBuf {
        let mut path = self.packages_dir.clone();
        path.extend(name.scope());
        path.push(format!("{}.json", name.base_name()));
        path
    }

    /// Read and validate `name`'s document, `<name>.json` or
    /// `<scope>/<name>.json` under the packages directory, or `None`
    /// when there is no such file.
    ///
    /// # Errors
    /// Returns [`IndexError::Io`] when the file exists but cannot be
    /// read, and every error of [`parse_package_entry`].
    pub fn read_package(&self, name: &PackageName) -> Result<Option<IndexEntry>, IndexError> {
        let (scope, base) = match name.as_str().split_once('/') {
            Some((scope, base)) => (Some(scope), base),
            None => (None, name.as_str()),
        };
        // `packages = "."` puts the registry's own `config.json` beside
        // the package documents; it never names a package.
        if scope.is_none() && base == "config" && self.packages_dir == self.root {
            return Ok(None);
        }
        match load_package_file(&self.package_path(name), scope, self.keep_documents) {
            Err(IndexError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
                Ok(None)
            }
            result => result.map(Some),
        }
    }

    /// Read `roots` and every package they reach through non-optional
    /// edges, skipping the names in `known`; see
    /// [`walk_dependencies`].  The returned index holds the newly read
    /// entries only.
    ///
    /// # Errors
    /// Propagates the first error of [`FileIndex::read_package`].
    #[tracing::instrument(name = "load_file_index", level = "info", skip_all, fields(roots = roots.len(), loaded = tracing::field::Empty))]
    pub fn load_package_index(
        &self,
        roots: &[PackageName],
        known: &BTreeSet<PackageName>,
    ) -> Result<PackageIndex, IndexError> {
        let packages = walk_dependencies(roots, known, false, |names| {
            names.iter().map(|name| self.read_package(name)).collect()
        })?;
        tracing::Span::current().record("loaded", packages.len());
        Ok(PackageIndex {
            root: self.root.clone(),
            packages,
        })
    }
}

/// Read and validate `<root>/config.json` (file-registry
/// layout) and return the directory where package index files live
/// (`<root>/<config.packages>`).
fn load_registry_config(root: &Path) -> Result<PathBuf, IndexError> {
    let config_path = root.join("config.json");
    let body = std::fs::read_to_string(&config_path).map_err(|source| IndexError::Io {
        path: config_path.clone(),
        source,
    })?;
    let raw: RawRegistryConfig = serde_json::from_str(&body).map_err(|error| IndexError::Json {
        path: config_path.clone(),
        error,
    })?;
    if raw.schema != REGISTRY_CONFIG_SCHEMA {
        return Err(IndexError::InvalidRegistryConfig {
            path: config_path,
            message: format!("unsupported schema version {}", raw.schema),
        });
    }
    if raw.kind != REGISTRY_KIND {
        return Err(IndexError::InvalidRegistryConfig {
            path: config_path,
            message: format!("unsupported kind {:?}", raw.kind),
        });
    }
    if raw.packages.is_empty() {
        return Err(IndexError::InvalidRegistryConfig {
            path: config_path,
            message: "`packages` must be a non-empty relative directory".to_owned(),
        });
    }
    if !relative_subdir_is_safe(&raw.packages) {
        return Err(IndexError::InvalidRegistryConfig {
            path: config_path,
            message: format!(
                "`packages` must be a relative subdirectory, got {:?}",
                raw.packages
            ),
        });
    }
    if let Some(api) = raw.api.as_deref()
        && let Some(message) = api_url_error(api)
    {
        return Err(IndexError::InvalidRegistryConfig {
            path: config_path,
            message,
        });
    }
    Ok(root.join(raw.packages))
}

fn load_package_file(
    path: &Path,
    scope: Option<&str>,
    keep_document: bool,
) -> Result<IndexEntry, IndexError> {
    let body = std::fs::read_to_string(path).map_err(|source| IndexError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    // The expected full name reconstructs the on-disk location:
    // `<scope>/<stem>` for a nested file, the bare stem otherwise.
    // The declared JSON `name` must match it exactly.
    let hint = match scope {
        Some(scope) => format!("{scope}/{stem}"),
        None => stem.to_owned(),
    };
    // Relative `source.path` values resolve against the file's own
    // parent (the scope directory for a scoped package) - which is
    // exactly what the published `../../<archives>/...` form
    // expects.
    let parent_dir = path
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let mut entry = parse_package_entry(
        &body,
        Some(&hint),
        &SourceContext::LocalDir(&parent_dir),
        Some(path),
    )?;
    entry.document = keep_document.then_some(body);
    Ok(entry)
}

/// Parse one `<name>.json` package-index document.
///
/// Both the local file loader and `cabin-index-http`'s package fetcher
/// land here; `context` decides how each entry's `source.path` becomes
/// a [`SourceLocation`] and `name_hint` (when supplied) is checked
/// against the JSON's `name` field for the same name-mismatch error
/// the file loader emits.
///
/// `error_path` is purely informational: when the caller is reading a
/// file on disk it carries that path so [`IndexError`] variants
/// surface useful context.  HTTP callers may pass `None`.
///
/// Every rule holds for a version entry as a whole: an entry that breaks
/// one, by a field or a value of a later release for example, is not
/// read in part.  It becomes an [`UnreadableVersion`] instead of an
/// error, so a registry can publish what this Cabin does not know
/// without taking the package's other versions from it.  A superseded
/// packaging revision is held to the same rules by itself, in
/// [`VersionMetadata::unreadable_revisions`].
///
/// # Errors
/// Returns [`IndexError::Json`] on malformed JSON or an unknown field
/// beside `versions`, [`IndexError::UnsupportedSchema`] when `schema`
/// is neither `1` nor `2`, [`IndexError::NameMismatch`] when
/// `name_hint` disagrees with the declared `name`,
/// [`IndexError::InvalidPackageName`] for an invalid package name,
/// [`IndexError::InvalidVersion`] for a non-SemVer version, and
/// [`IndexError::VersionBuildMetadata`] for a version carrying build
/// metadata.
#[tracing::instrument(level = "debug", skip_all, fields(bytes = body.len()))]
pub fn parse_package_entry(
    body: &str,
    name_hint: Option<&str>,
    context: &SourceContext<'_>,
    error_path: Option<&Path>,
) -> Result<IndexEntry, IndexError> {
    let raw: RawIndexFile<'_> = serde_json::from_str(body).map_err(|error| IndexError::Json {
        path: error_path.map_or_default(Path::to_path_buf),
        error,
    })?;

    // Schema 2 marks a document whose revisions may carry their own
    // `resolution`, which a schema-1 reader must refuse rather than
    // resolve against the current revision's metadata.
    if !matches!(raw.schema, 1 | 2) {
        return Err(IndexError::UnsupportedSchema {
            path: error_path.map_or_default(Path::to_path_buf),
            schema: raw.schema,
        });
    }

    if let Some(stem) = name_hint
        && raw.name != stem
    {
        return Err(IndexError::NameMismatch {
            path: error_path.map_or_default(Path::to_path_buf),
            declared: raw.name,
            expected: stem.to_owned(),
        });
    }

    let package_name = validated_package_name(&raw.name)?;

    let mut versions = BTreeMap::new();
    let mut unreadable = BTreeMap::new();
    for (ver_str, raw_ver) in raw.versions {
        let version =
            semver::Version::parse(&ver_str).map_err(|source| IndexError::InvalidVersion {
                package: raw.name.clone(),
                value: ver_str.clone(),
                source,
            })?;
        // Registry versions are plain upstream versions; the packaging
        // axis lives in `revisions`, never in the version string.
        if !version.build.is_empty() {
            return Err(IndexError::VersionBuildMetadata {
                package: raw.name.clone(),
                value: ver_str,
            });
        }
        let entry = EntryContext {
            package: &raw.name,
            version: &ver_str,
            schema: raw.schema,
            source: context,
        };
        // What `serde` and the rules of an entry refuse decides here, which
        // Verus has no model of;
        // `an_unreadable_version_leaves_the_others_as_they_are` covers it.
        match entry.parse(raw_ver) {
            Ok(meta) => {
                versions.insert(version, meta);
            }
            Err(error) => {
                unreadable.insert(version, entry.unreadable(raw_ver, &error));
            }
        }
    }

    Ok(IndexEntry {
        name: package_name,
        versions,
        unreadable,
        document: None,
    })
}

/// Why a version or revision is unreadable, without the document's path
/// and a position in it: the reader is told which version it is.
fn reason(error: &IndexError) -> String {
    let reason = if let IndexError::Json { error, .. } = error {
        let position = format!(" at line {} column {}", error.line(), error.column());
        error.to_string().replace(&position, "")
    } else if let Some(cause) = std::error::Error::source(error) {
        format!("{error}: {cause}")
    } else {
        error.to_string()
    };
    cabin_core::escape_control_chars(&reason)
}

/// The readable packaging revisions of a version by id, and why each
/// other one is unreadable.
type Revisions = (BTreeMap<String, RevisionMetadata>, BTreeMap<String, String>);

/// Where a version entry stands, for its rules and their errors.
struct EntryContext<'a> {
    package: &'a str,
    version: &'a str,
    schema: u32,
    source: &'a SourceContext<'a>,
}

impl EntryContext<'_> {
    fn parse(&self, raw: &RawValue) -> Result<VersionMetadata, IndexError> {
        let raw: RawVersion<'_> = from_raw(raw)?;
        let dependencies = parse_kinded_dependencies(self.package, self.version, raw.dependencies)?;
        let build_dependencies =
            parse_kinded_dependencies(self.package, self.version, raw.build_dependencies)?;
        let dev_dependencies =
            parse_kinded_dependencies(self.package, self.version, raw.dev_dependencies)?;
        let (revisions, unreadable_revisions) =
            self.revisions(raw.revision.as_deref(), &raw.revisions)?;
        let current = raw.revision.as_ref().and_then(|id| revisions.get(id));
        let checksum = current.map(|rev| rev.checksum.clone());
        let source = current.map(|rev| rev.source.clone());
        validate_links(self.package, self.version, &raw.links, &raw.standards)?;
        self.validate_features(&raw.features)?;
        Ok(VersionMetadata {
            dependencies,
            build_dependencies,
            dev_dependencies,
            system_dependencies: raw.system_dependencies.into_keys().collect(),
            yanked: raw.yanked,
            revision: raw.revision,
            revisions,
            unreadable_revisions,
            checksum,
            source,
            features: raw.features,
            profiles: raw.profiles,
            toolchain: raw.toolchain,
            build: raw.build,
            compiler_wrapper: raw.compiler_wrapper,
            language: raw.language,
            standards: raw.standards,
            links: raw.links,
            upstream: raw.upstream,
            license: raw.license,
            build_script: raw.build_script,
        })
    }

    /// What can be said of an entry that [`Self::parse`] refused for
    /// `error`.  The version-level fields, `yanked` apart, describe the
    /// current revision (`docs/package-index.md`, "Packaging
    /// revisions"), so nothing in them bears on a superseded revision
    /// that carries its own `resolution`.  One without resolves as the
    /// current revision does and is unreadable with it.  None is known to
    /// be superseded when `revision` names none that is listed.
    ///
    /// The one it names may be in a form that only a later Cabin reads, its
    /// id included.  That trusts the registry with nothing new: it states
    /// the `resolution` of the others in an entry this Cabin reads as well.
    ///
    /// What decides is whether `serde` reads a value, whether the text of
    /// `yanked` is `false`, and whether a map has a key.  Verus has no
    /// model of `serde` and its values;
    /// `a_pinned_revision_outlives_an_unreadable_respin` covers all three.
    fn unreadable(&self, raw: &RawValue, error: &IndexError) -> UnreadableVersion {
        let shell: RawVersionShell<'_> = from_raw(raw).unwrap_or_default();
        let yanked = shell.yanked.is_some_and(|raw| raw.get() != "false");
        let revisions: BTreeMap<String, &RawValue> = shell
            .revisions
            .and_then(|raw| from_raw(raw).ok())
            .unwrap_or_default();
        let current: Option<String> = shell.revision.and_then(|raw| from_raw(raw).ok());
        let current = current.filter(|id| revisions.contains_key(id));
        let superseded = revisions.iter().filter_map(|(id, raw)| {
            let mut revision = self.revision(id, raw, id == current.as_ref()?).ok()?;
            let resolution = revision.resolution.take()?;
            Some(VersionMetadata {
                dependencies: resolution.dependencies,
                build_dependencies: resolution.build_dependencies,
                build_script: resolution.build_script,
                features: resolution.features,
                standards: resolution.standards,
                links: resolution.links,
                yanked,
                // The entry's is the current revision's.
                license: String::new(),
                revision: Some(id.clone()),
                checksum: Some(revision.checksum.clone()),
                source: Some(revision.source.clone()),
                revisions: BTreeMap::from([(id.clone(), revision)]),
                ..VersionMetadata::default()
            })
        });
        UnreadableVersion {
            reason: reason(error),
            superseded: superseded.collect(),
            yanked,
        }
    }

    fn validate_features(&self, features: &cabin_core::Features) -> Result<(), IndexError> {
        features
            .validate()
            .map_err(|err| IndexError::InvalidFeatures {
                package: self.package.to_owned(),
                version: self.version.to_owned(),
                message: err.to_string(),
            })
    }

    fn invalid_revision(&self, message: String) -> IndexError {
        IndexError::InvalidRevision {
            package: self.package.to_owned(),
            version: self.version.to_owned(),
            message,
        }
    }

    /// Parse and validate the packaging-revision axis: the `revision`
    /// pointer plus the `revisions` map.  Both are absent together (a
    /// resolver-only fixture that cannot be materialized) or present
    /// together.  An unreadable superseded revision is set apart with
    /// its reason; an unreadable current one makes the version so.
    ///
    /// That split hangs on whether `serde` reads a value, which Verus has
    /// no model of; `revision_resolution_loads_and_selects` covers it.
    fn revisions(
        &self,
        current: Option<&str>,
        raw: &BTreeMap<String, &RawValue>,
    ) -> Result<Revisions, IndexError> {
        let mut revisions = BTreeMap::new();
        let mut unreadable = BTreeMap::new();
        let Some(current) = current else {
            if raw.is_empty() {
                return Ok((revisions, unreadable));
            }
            return Err(self.invalid_revision(
                "`revisions` requires a `revision` field naming the current entry".to_owned(),
            ));
        };
        if !raw.contains_key(current) {
            return Err(self.invalid_revision(format!(
                "`revision` {current:?} does not name an entry in `revisions`"
            )));
        }
        for (id, raw) in raw {
            match self.revision(id, raw, id == current) {
                Ok(revision) => {
                    revisions.insert(id.clone(), revision);
                }
                Err(error) if id == current => return Err(error),
                Err(error) => {
                    unreadable.insert(id.clone(), reason(&error));
                }
            }
        }
        Ok((revisions, unreadable))
    }

    /// Parse one packaging revision.  Its id must be the leading hex
    /// prefix of its own `sha256:<hex>` checksum, so an id and the bytes
    /// it names can never disagree in a loaded index.
    fn revision(
        &self,
        id: &str,
        raw: &RawValue,
        current: bool,
    ) -> Result<RevisionMetadata, IndexError> {
        let raw: RawRevision = from_raw(raw)?;
        if !cabin_core::registry::is_valid_packaging_revision(id) {
            return Err(self.invalid_revision(format!(
                "revision id {id:?} is not {len} lowercase hex characters",
                len = cabin_core::registry::PACKAGING_REVISION_HEX_LEN
            )));
        }
        let checksum = cabin_core::Checksum::parse(&raw.checksum)
            .map_err(|err| self.invalid_revision(format!("revision {id:?}: {err}")))?;
        if checksum.revision_id() != id {
            return Err(self.invalid_revision(format!(
                "revision id {id:?} is not the prefix of its checksum {checksum:?}",
                checksum = raw.checksum
            )));
        }
        if raw.published_at.is_empty() {
            return Err(
                self.invalid_revision(format!("revision {id:?} has an empty `published-at`"))
            );
        }
        let (kind, source) =
            parse_source_location(raw.source, self.package, self.version, self.source)?;
        // The current revision's metadata is the version's, and only a
        // schema-2 document may carry another revision's.
        let resolution = match raw.resolution {
            None => None,
            Some(_) if self.schema == 1 => {
                return Err(self.invalid_revision(format!(
                    "revision {id:?} carries `resolution`, which requires `\"schema\": 2`"
                )));
            }
            Some(_) if current => {
                return Err(self.invalid_revision(format!(
                    "current revision {id:?} carries `resolution`; its metadata is the version's"
                )));
            }
            Some(resolution) => Some(Box::new(self.resolution(resolution)?)),
        };
        Ok(RevisionMetadata {
            checksum,
            published_at: raw.published_at,
            source,
            kind,
            resolution,
        })
    }

    /// Parse a revision's own resolution metadata under the rules its
    /// version-level counterparts follow.
    fn resolution(&self, raw: RawResolution) -> Result<ResolutionMetadata, IndexError> {
        let dependencies = parse_kinded_dependencies(self.package, self.version, raw.dependencies)?;
        let build_dependencies =
            parse_kinded_dependencies(self.package, self.version, raw.build_dependencies)?;
        validate_links(self.package, self.version, &raw.links, &raw.standards)?;
        self.validate_features(&raw.features)?;
        Ok(ResolutionMetadata {
            dependencies,
            build_dependencies,
            build_script: raw.build_script,
            features: raw.features,
            standards: raw.standards,
            links: raw.links,
        })
    }
}

fn from_raw<'a, T: Deserialize<'a>>(raw: &'a RawValue) -> Result<T, IndexError> {
    serde_json::from_str(raw.get()).map_err(|error| IndexError::Json {
        path: PathBuf::new(),
        error,
    })
}

/// Re-validate a published `links` table like the typed `standards`
/// and `upstream` fields: index documents are an external trust
/// boundary, so target keys must satisfy the target-name grammar,
/// identity values the links grammar, each identity may be claimed
/// at most once, and every claim must name a non-header-only
/// `standards` row - publish writes a row for every library-like
/// target, so a missing row (or its `header-only` flag) marks a
/// claim the manifest's library-only rule would have rejected.
/// These are the same rules the manifest parser and the hosted
/// registry's publish validation enforce.
fn validate_links(
    package: &str,
    version: &str,
    links: &BTreeMap<String, String>,
    standards: &cabin_core::StandardsMetadata,
) -> Result<(), IndexError> {
    let mut seen: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    for (target, identity) in links {
        cabin_core::TargetName::new(target.clone()).map_err(|err| IndexError::InvalidLinks {
            package: package.to_owned(),
            version: version.to_owned(),
            message: err.to_string(),
        })?;
        cabin_core::validate_links_identity(identity).map_err(|err| IndexError::InvalidLinks {
            package: package.to_owned(),
            version: version.to_owned(),
            message: err.to_string(),
        })?;
        if !seen.insert(identity) {
            return Err(IndexError::InvalidLinks {
                package: package.to_owned(),
                version: version.to_owned(),
                message: format!("identity {identity:?} is claimed by more than one target"),
            });
        }
    }
    // Cross-table pass, after the table's self-contained rules so a
    // table that violates both reports the grammar/uniqueness error.
    for target in links.keys() {
        match standards.targets.get(target) {
            Some(row) if !row.header_only => {}
            Some(_) => {
                return Err(IndexError::InvalidLinks {
                    package: package.to_owned(),
                    version: version.to_owned(),
                    message: format!(
                        "target {target:?} is header-only; only `library` and `shared-library` \
                         targets produce a linkable artifact that can embody a native-library \
                         identity"
                    ),
                });
            }
            None => {
                return Err(IndexError::InvalidLinks {
                    package: package.to_owned(),
                    version: version.to_owned(),
                    message: format!(
                        "target {target:?} has no `standards` row; a `links` claim must name a \
                         published `library` target"
                    ),
                });
            }
        }
    }
    Ok(())
}

/// Validate `name` as a [`PackageName`], mapping failure to
/// [`IndexError::InvalidPackageName`].
fn validated_package_name(name: &str) -> Result<PackageName, IndexError> {
    PackageName::new(name).map_err(|err| IndexError::InvalidPackageName {
        package: name.to_owned(),
        message: err.to_string(),
    })
}

/// Parse a normal, build, or development dependency table.
/// `package` and `version` only feed the error context.
fn parse_kinded_dependencies(
    package: &str,
    version: &str,
    raw_table: BTreeMap<String, RawIndexPackageDep>,
) -> Result<BTreeMap<PackageName, IndexPackageDependency>, IndexError> {
    let mut deps: BTreeMap<PackageName, IndexPackageDependency> = BTreeMap::new();
    for (dep_name, raw_dep) in raw_table {
        let dep_name_validated = validated_package_name(&dep_name)?;
        let (req_input, optional, features, default_features, condition) = match raw_dep {
            RawIndexPackageDep::Bare(s) => (s, false, Vec::new(), true, None),
            RawIndexPackageDep::Rich(t) => (
                t.version,
                t.optional,
                t.features,
                t.default_features,
                t.target,
            ),
        };
        let req = cabin_core::version_req::parse_lenient(&req_input).map_err(|source| {
            IndexError::InvalidRequirement {
                package: package.to_owned(),
                version: version.to_owned(),
                dep: dep_name.clone(),
                requirement: req_input.clone(),
                source,
            }
        })?;
        validate_dependency_condition(package, version, &dep_name, condition.as_ref())?;
        deps.insert(
            dep_name_validated,
            IndexPackageDependency {
                req,
                optional,
                features,
                default_features,
                condition,
            },
        );
    }
    Ok(deps)
}

/// Resolution ignores these gates, but the index must describe a
/// dependency condition the manifest can express.
fn validate_dependency_condition(
    package: &str,
    version: &str,
    dep: &str,
    condition: Option<&Condition>,
) -> Result<(), IndexError> {
    let Some(condition) = condition else {
        return Ok(());
    };
    if condition.references_compiler() {
        return Err(IndexError::CompilerConditionedDependency {
            package: package.to_owned(),
            version: version.to_owned(),
            dep: dep.to_owned(),
            condition: condition.to_string(),
        });
    }
    if condition.references_feature() {
        return Err(IndexError::FeatureConditionedDependency {
            package: package.to_owned(),
            version: version.to_owned(),
            dep: dep.to_owned(),
            condition: condition.to_string(),
        });
    }
    Ok(())
}

/// Parse and resolve a `source` block on an index version entry.
///
/// Validates `type` (`archive` or `recipe`) and `format` (`zip` only),
/// then hands the raw `path` value to `context` to decide whether it
/// becomes a [`SourceLocation::LocalPath`] or a
/// [`SourceLocation::HttpUrl`].
fn parse_source_location(
    raw: RawSourceArtifact,
    package: &str,
    version: &str,
    context: &SourceContext<'_>,
) -> Result<(SourceKind, SourceLocation), IndexError> {
    let RawSourceArtifact { kind, path, format } = raw;
    let kind = match kind.as_str() {
        "archive" => SourceKind::Archive,
        "recipe" => SourceKind::Recipe,
        _ => {
            return Err(IndexError::UnsupportedSourceType {
                package: package.to_owned(),
                version: version.to_owned(),
                value: kind,
            });
        }
    };
    if format != "zip" {
        return Err(IndexError::UnsupportedSourceFormat {
            package: package.to_owned(),
            version: version.to_owned(),
            value: format,
        });
    }
    if path.is_empty() {
        return Err(IndexError::MissingSourcePath {
            package: package.to_owned(),
            version: version.to_owned(),
        });
    }

    let location = match context {
        SourceContext::LocalDir(parent_dir) => {
            if cabin_fs::path::refused_project_path(&path) {
                return Err(IndexError::NetworkSourcePath {
                    package: package.to_owned(),
                    version: version.to_owned(),
                    path,
                });
            }
            let raw_path = PathBuf::from(&path);
            let resolved = if raw_path.is_absolute() {
                raw_path
            } else {
                parent_dir.join(raw_path)
            };
            SourceLocation::LocalPath(resolved)
        }
        SourceContext::HttpUrl(resolver) => SourceLocation::HttpUrl(resolver(&path)?),
    };
    Ok((kind, location))
}

// ---------------------------------------------------------------------------
// raw serde-shaped types - kept private to this crate.
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawIndexFile<'a> {
    schema: u32,
    name: String,
    /// Each a [`RawVersion`], parsed on its own.
    #[serde(borrow, default)]
    versions: BTreeMap<String, &'a RawValue>,
}

/// What an unreadable [`RawVersion`] still has to say about its
/// superseded revisions.  Accepts unknown fields and any value: the entry
/// has already been refused, and these are no part of a superseded
/// revision.  Each field is read apart, so that one in a later form does
/// not take the others along.
#[derive(Debug, Default, Deserialize)]
struct RawVersionShell<'a> {
    /// Anything but the `false` that offers a version to new selections
    /// is a yank, an explicit `null` too.
    #[serde(borrow, default, deserialize_with = "present_field")]
    yanked: Option<&'a RawValue>,
    #[serde(borrow, default)]
    revision: Option<&'a RawValue>,
    #[serde(borrow, default)]
    revisions: Option<&'a RawValue>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawVersion<'a> {
    /// Normal-kind dependencies.
    #[serde(default)]
    dependencies: BTreeMap<String, RawIndexPackageDep>,
    #[serde(default, rename = "build-dependencies")]
    build_dependencies: BTreeMap<String, RawIndexPackageDep>,
    #[serde(default, rename = "dev-dependencies")]
    dev_dependencies: BTreeMap<String, RawIndexPackageDep>,
    /// `system-dependencies` of a version published while Cabin read
    /// `system = true`.  Only the names are kept; see
    /// [`VersionMetadata::system_dependencies`].
    #[serde(default, rename = "system-dependencies")]
    #[allow(clippy::zero_sized_map_values)] // a JSON object's keys, whatever its values
    system_dependencies: BTreeMap<String, serde::de::IgnoredAny>,
    #[serde(default)]
    yanked: bool,
    /// Current packaging-revision id; must name a `revisions` key.
    /// Absent (with an empty `revisions`) only in resolver-only
    /// fixtures.
    #[serde(default)]
    revision: Option<String>,
    /// Current and superseded packaging revisions, keyed by revision
    /// id: each a [`RawRevision`], parsed on its own.
    #[serde(borrow, default)]
    revisions: BTreeMap<String, &'a RawValue>,
    /// Declared `[features]`.  Optional; older registry
    /// entries that omit the field continue to load.
    #[serde(default)]
    features: cabin_core::Features,
    /// Declared `[profile.*]` tables.  Optional; older registries
    /// that omit the field continue to load.  The loader does not
    /// validate the inner shape - the file-registry writer
    /// already produced it from a typed Cabin model.
    #[serde(default)]
    profiles: Option<serde_json::Value>,
    /// Declared `[toolchain]` block.  Optional; older registries
    /// that omit the field continue to load.
    #[serde(default)]
    toolchain: Option<serde_json::Value>,
    /// Declared `[profile]` block.  Optional; older registries
    /// that omit the field continue to load.
    #[serde(default)]
    build: Option<serde_json::Value>,
    /// Declared `[build] compiler-wrapper`. Optional; older registries
    /// that omit the field continue to load.
    #[serde(default)]
    compiler_wrapper: Option<serde_json::Value>,
    /// Declared `[package]`-level language standard fields.
    /// Optional; older registries that omit the field continue to
    /// load.
    #[serde(default)]
    language: Option<serde_json::Value>,
    /// Declared per-target standard-compatibility table.  Optional;
    /// absence (all pre-`standards` entries) is an empty table, i.e.
    /// unconstrained.  Parsed into the typed
    /// [`cabin_core::StandardsMetadata`], which rejects an empty
    /// `min` / `max` range and a bare standard-string cell.
    #[serde(default)]
    standards: cabin_core::StandardsMetadata,
    /// Declared per-target `links` identity claims.  Optional;
    /// absence (all pre-`links` entries) means the version claims
    /// nothing.
    #[serde(default)]
    links: BTreeMap<String, String>,
    /// Declared `[package.upstream]` provenance.  Optional; older
    /// registries that omit the field continue to load.  Parsed into
    /// the typed [`cabin_core::UpstreamProvenance`], whose
    /// deserializer re-validates the declaration (HTTPS, hex digest,
    /// supported format, safe paths).
    #[serde(default)]
    upstream: Option<cabin_core::UpstreamProvenance>,
    /// Declared `[package] license`, required: publishing refuses a
    /// package without one.  Carried as written and not validated:
    /// the publishing Cabin validated it, and this reader's SPDX
    /// lists may predate one of its identifiers.
    license: String,
    /// Declared build script, `build.c` or `build.cpp`.  Optional;
    /// a version without one runs no build script.
    #[serde(default, rename = "build-script")]
    build_script: Option<BuildScript>,
}

/// On-disk shape of one packaging revision inside a version entry's
/// `revisions` map.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRevision {
    checksum: String,
    #[serde(rename = "published-at")]
    published_at: String,
    source: RawSourceArtifact,
    /// Schema 2: this revision's resolution metadata, present when it
    /// differs from the version's.
    #[serde(default)]
    resolution: Option<RawResolution>,
}

/// On-disk shape of a revision's `resolution` block: the version
/// entry's resolution fields, with the same defaults.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawResolution {
    #[serde(default)]
    dependencies: BTreeMap<String, RawIndexPackageDep>,
    #[serde(default, rename = "build-dependencies")]
    build_dependencies: BTreeMap<String, RawIndexPackageDep>,
    #[serde(default, rename = "build-script")]
    build_script: Option<BuildScript>,
    #[serde(default)]
    features: cabin_core::Features,
    #[serde(default)]
    standards: cabin_core::StandardsMetadata,
    #[serde(default)]
    links: BTreeMap<String, String>,
}

/// On-disk shape of one Cabin package dependency entry inside an
/// index version document.  Either a bare requirement string
/// (oldest shape) or a table that records
/// `optional` / `features` / `default-features` / `target`.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawIndexPackageDep {
    Bare(String),
    Rich(RawIndexPackageDepTable),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawIndexPackageDepTable {
    version: String,
    #[serde(default)]
    optional: bool,
    #[serde(default)]
    features: Vec<String>,
    #[serde(default = "default_true_for_index", rename = "default-features")]
    default_features: bool,
    /// Canonical inner-expression form of a `cfg(...)` predicate
    /// (`os = "linux"`, `all(os = "linux", arch = "x86_64")`, …),
    /// round-tripped via `Condition`'s string serde.  Optional so
    /// older metadata that omits this field continues to parse.
    #[serde(default)]
    target: Option<Condition>,
}

fn default_true_for_index() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSourceArtifact {
    #[serde(rename = "type")]
    kind: String,
    path: String,
    format: String,
}

/// The whole shape of a registry's `config.json`, as `layout.rs` of
/// `cabin-registry-file` reads it.  It is stated again here so that
/// `cabin-index`, which only reads, does not depend on the crate that
/// changes registries.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRegistryConfig {
    schema: u32,
    kind: String,
    packages: String,
    #[serde(default, rename = "archives")]
    _archives: String,
    /// `auth-required`: every request to this registry except
    /// `config.json` must carry `Authorization: Bearer <token>`.
    /// Accepted for schema compatibility (an explicit `null` is still
    /// rejected) but unused on the local read path, like `archives`.
    #[serde(default, rename = "auth-required", deserialize_with = "present_field")]
    _auth_required: Option<bool>,
    /// `api`: absolute base URL of the registry web/API origin.
    /// Validated (http(s), no userinfo) but unused on the local read
    /// path.
    #[serde(default, deserialize_with = "present_field")]
    api: Option<String>,
    /// `dl`: base URL of the host serving the archives over HTTP.
    /// Accepted so a mirrored copy of such a registry loads; a local
    /// index reads its archives from the directory.
    #[serde(default, rename = "dl", deserialize_with = "present_field")]
    _dl: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use std::assert_matches;

    /// Load `names`, and what they reach, the way resolution reads the
    /// index.
    fn load(dir: &Path, names: &[&str]) -> Result<PackageIndex, IndexError> {
        let roots: Vec<_> = names
            .iter()
            .map(|name| PackageName::new(*name).unwrap())
            .collect();
        FileIndex::open(dir)?.load_package_index(&roots, &BTreeSet::new())
    }

    /// Why this Cabin cannot read the one version `body` lists.
    fn refusal(body: &str) -> String {
        let context = SourceContext::LocalDir(Path::new("/registry/packages"));
        let entry = parse_package_entry(body, None, &context, None).unwrap();
        assert!(entry.versions.is_empty(), "{:?}", entry.versions);
        let [unreadable] = Vec::from_iter(entry.unreadable.into_values())
            .try_into()
            .unwrap();
        unreadable.reason
    }

    /// [`refusal`] of the version in `dir`'s document of `name`.
    fn refusal_in(dir: &TempDir, name: &str) -> String {
        refusal(&std::fs::read_to_string(dir.path().join(format!("{name}.json"))).unwrap())
    }

    const REV_A: &str = "aaaaaaaaaaaaaaaa";
    const REV_B: &str = "bbbbbbbbbbbbbbbb";

    /// A packaging revision whose id is `digit` sixteen times.
    fn revision(digit: &str, resolution: Option<serde_json::Value>) -> serde_json::Value {
        let mut revision = serde_json::json!({
            "checksum": format!("sha256:{}", digit.repeat(64)),
            "published-at": "2026-01-01T00:00:00Z",
            "source": { "type": "archive", "path": format!("{digit}.zip"), "format": "zip" }
        });
        if let Some(resolution) = resolution {
            revision["resolution"] = resolution;
        }
        revision
    }

    fn parse(document: &serde_json::Value) -> Result<IndexEntry, IndexError> {
        let context = SourceContext::LocalDir(Path::new("/registry/packages"));
        parse_package_entry(&document.to_string(), None, &context, None)
    }

    /// What a later Cabin publishes costs a package the version that
    /// uses it, whole, and nothing else: the others load as they do from
    /// a document without that version.
    #[test]
    fn an_unreadable_version_leaves_the_others_as_they_are() {
        let old = serde_json::json!({
            "license": "MIT",
            "dependencies": { "acme/dep": "^1" },
            "revision": REV_A,
            "revisions": { REV_A: revision("a", None) }
        });
        let document = |new: Option<&serde_json::Value>| {
            let mut document =
                serde_json::json!({ "schema": 2, "name": "fmt", "versions": { "1.0.0": old } });
            if let Some(new) = new {
                document["versions"]["1.1.0"] = new.clone();
            }
            document
        };
        let alone = parse(&document(None)).unwrap();
        assert!(alone.unreadable.is_empty());

        let mut later = Vec::new();
        for (pointer, field) in [
            ("", "min-cabin"),
            ("/features", "conditional-defaults"),
            ("/revisions/bbbbbbbbbbbbbbbb", "signature"),
        ] {
            let mut new = serde_json::json!({
                "license": "MIT",
                "yanked": pointer.is_empty(),
                "features": { "features": { "simd": [] } },
                "revision": REV_B,
                "revisions": { REV_B: revision("b", None) }
            });
            assert_eq!(parse(&document(Some(&new))).unwrap().versions.len(), 2);
            new.pointer_mut(pointer).unwrap()[field] = "x".into();
            later.push((new, field));
        }
        for (new, field) in later {
            let entry = parse(&document(Some(&new))).unwrap();
            assert_eq!(entry.versions, alone.versions);
            let unreadable = &entry.unreadable[&semver::Version::new(1, 1, 0)];
            assert!(
                unreadable
                    .reason
                    .starts_with(&format!("unknown field `{field}`"))
            );
            assert!(unreadable.superseded.is_empty());
            assert_eq!(unreadable.yanked, field == "min-cabin");
        }

        // What the registry wrote cannot act on a terminal.
        let new = serde_json::json!({ "license": "MIT", "\u{1b}[2J": 1 });
        let entry = parse(&document(Some(&new))).unwrap();
        let unreadable = &entry.unreadable[&semver::Version::new(1, 1, 0)];
        assert!(!unreadable.reason.contains('\u{1b}'));

        // Beside `versions` a field speaks for the whole document.
        let mut document = document(None);
        document["min-cabin"] = "1.0.0".into();
        assert_matches!(parse(&document), Err(IndexError::Json { .. }));
    }

    /// A pin outlives a respin this Cabin cannot read if its revision
    /// says itself how it resolves.  The version-level fields belong to
    /// the respin, so without `resolution` they are the pin's too.
    #[test]
    fn a_pinned_revision_outlives_an_unreadable_respin() {
        let resolution = serde_json::json!({ "dependencies": { "acme/old": "^1" } });
        let version = semver::Version::new(1, 0, 0);
        let checksum = |digit: &str| {
            cabin_core::Checksum::parse(&format!("sha256:{}", digit.repeat(64))).unwrap()
        };
        let document = |old: &serde_json::Value| {
            serde_json::json!({ "schema": 2, "name": "fmt", "versions": { "1.0.0": {
                "license": "MIT",
                "dependencies": { "acme/new": "^2" },
                "min-cabin": "1.0.0",
                "revision": REV_B,
                "revisions": { REV_A: old, REV_B: revision("b", None) }
            } } })
        };
        let selected_in = |document: &serde_json::Value, digit: &str| {
            let mut entry = parse(document).unwrap();
            assert!(entry.versions.is_empty() && entry.unreadable.contains_key(&version));
            entry.select_revision(&version, &checksum(digit));
            assert_ne!(entry.versions.is_empty(), entry.unreadable.is_empty());
            entry.versions.remove(&version)
        };
        let selected = |old: &serde_json::Value, digit: &str| selected_in(&document(old), digit);

        let old = revision("a", Some(resolution.clone()));
        let pinned = selected(&old, "a").unwrap();
        // What the document said while the pinned revision was current,
        // but for the license.
        let before = serde_json::json!({ "schema": 1, "name": "fmt", "versions": { "1.0.0": {
            "license": "MIT",
            "dependencies": resolution["dependencies"],
            "revision": REV_A,
            "revisions": { REV_A: revision("a", None) }
        } } });
        let mut before = parse(&before).unwrap().versions.remove(&version).unwrap();
        before.license.clear();
        assert_eq!(pinned, before);

        // Nothing at the version level bears on it, whatever its form.
        let mut later = document(&old);
        later["versions"]["1.0.0"]["license"] = serde_json::json!({ "spdx": "MIT" });
        for (said, yanked) in [
            ("false", false),
            ("null", true),
            (r#"{"reason": "x"}"#, true),
        ] {
            later["versions"]["1.0.0"]["yanked"] = serde_json::from_str(said).unwrap();
            assert_eq!(
                selected_in(&later, "a").unwrap(),
                VersionMetadata {
                    yanked,
                    ..pinned.clone()
                }
            );
        }

        // A later form of the revisions leaves the yank.
        later["versions"]["1.0.0"]["revisions"] = serde_json::json!([]);
        assert!(parse(&later).unwrap().unreadable[&version].yanked);

        // Nothing is superseded without a current revision.
        for current in [
            serde_json::Value::Null,
            REV_B.repeat(2).into(),
            serde_json::json!([REV_B]),
        ] {
            let mut later = document(&old);
            later["versions"]["1.0.0"]["revision"] = current;
            assert_eq!(selected_in(&later, "a"), None);
        }

        // The current one can be in a later form, its id included.
        let id = REV_B.repeat(2);
        let mut later = document(&old);
        later["versions"]["1.0.0"]["revision"] = id.as_str().into();
        later["versions"]["1.0.0"]["revisions"] =
            serde_json::json!({ REV_A: old, id: { "signature": "x" } });
        assert_eq!(selected_in(&later, "a"), Some(pinned.clone()));

        // Refused for its `resolution`, so not to be had by a pin either.
        let mut current = document(&old);
        current["versions"]["1.0.0"]["revision"] = REV_A.into();
        assert_eq!(selected_in(&current, "a"), None);

        assert_eq!(selected(&old, "b"), None);
        assert_eq!(selected(&old, "c"), None);
        assert_eq!(selected(&revision("a", None), "a"), None);
        let mut old = old;
        old["signature"] = "x".into();
        assert_eq!(selected(&old, "a"), None);
    }

    /// A local index names no network location on Windows.
    #[test]
    fn a_network_source_path_in_a_local_index_is_refused_on_windows() {
        let raw = RawSourceArtifact {
            kind: "archive".to_owned(),
            path: "//server/share/a.zip".to_owned(),
            format: "zip".to_owned(),
        };
        let context = SourceContext::LocalDir(Path::new("/registry/packages"));
        let refused = matches!(
            parse_source_location(raw, "acme/a", "1.0.0", &context),
            Err(IndexError::NetworkSourcePath { .. })
        );
        assert_eq!(refused, cfg!(windows));
    }

    /// A schema-2 revision's own `resolution` loads under the
    /// version-level rules, and selecting that revision gives the
    /// version its metadata; selecting the current revision does not.
    #[test]
    fn revision_resolution_loads_and_selects() {
        let doc = |schema: u32, current: &str, dep_req: &str| {
            format!(
                r#"{{
                "schema": {schema},
                "name": "fmt",
                "versions": {{
                    "10.2.1": {{
                        "license": "MIT",
                        "dependencies": {{ "acme/b": "^1" }},
                        "build-dependencies": {{ "acme/t": "^1" }},
                        "build-script": "build.cpp",
                        "revision": "{current}",
                        "revisions": {{
                            "aaaaaaaaaaaaaaaa": {{
                                "checksum": "sha256:{a}",
                                "published-at": "2026-01-01T00:00:00Z",
                                "source": {{ "type": "archive", "path": "a.zip", "format": "zip" }},
                                "resolution": {{
                                    "dependencies": {{ "acme/c": "^2" }},
                                    "build-dependencies": {{ "acme/u": "{dep_req}" }}
                                }}
                            }},
                            "bbbbbbbbbbbbbbbb": {{
                                "checksum": "sha256:{b}",
                                "published-at": "2026-02-01T00:00:00Z",
                                "source": {{ "type": "archive", "path": "b.zip", "format": "zip" }}
                            }}
                        }}
                    }}
                }}
            }}"#,
                a = "a".repeat(64),
                b = "b".repeat(64),
            )
        };
        let context = SourceContext::LocalDir(Path::new("/registry/packages"));
        let (rev_a, rev_b) = ("aaaaaaaaaaaaaaaa", "bbbbbbbbbbbbbbbb");
        let entry = parse_package_entry(&doc(2, rev_b, "^2"), None, &context, None).unwrap();
        let meta = &entry.versions[&semver::Version::new(10, 2, 1)];
        let names = |deps: &BTreeMap<PackageName, IndexPackageDependency>| {
            deps.keys()
                .map(PackageName::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let mut current = meta.clone();
        current.select_revision(meta.checksum.as_ref().unwrap());
        assert_eq!(names(&current.dependencies), ["acme/b"]);
        assert_eq!(names(&current.build_dependencies), ["acme/t"]);
        assert_eq!(current.build_script, Some(BuildScript::Cpp));
        let mut pinned = meta.clone();
        pinned.select_revision(&meta.revisions[rev_a].checksum);
        assert_eq!(names(&pinned.dependencies), ["acme/c"]);
        assert_eq!(names(&pinned.build_dependencies), ["acme/u"]);
        assert_eq!(pinned.build_script, None);
        // Only the two names are build scripts.
        let aliased = doc(2, rev_b, "^2").replace("build.cpp", "build.cc");
        assert_eq!(
            refusal(&aliased),
            "unknown variant `build.cc`, expected `build.c` or `build.cpp`"
        );
        // A schema-1 document cannot carry `resolution`, and neither can
        // the current revision, whose metadata the version fields hold.
        assert!(refusal(&doc(2, rev_a, "^2")).contains("carries `resolution`"));
        for (bad, reason) in [
            (
                doc(2, rev_b, "not a requirement"),
                "has invalid requirement",
            ),
            (doc(1, rev_b, "^2"), "requires `\"schema\": 2`"),
        ] {
            let entry = parse_package_entry(&bad, None, &context, None).unwrap();
            let meta = &entry.versions[&semver::Version::new(10, 2, 1)];
            assert_eq!(Vec::from_iter(meta.revisions.keys()), [rev_b]);
            assert!(meta.unreadable_revisions[rev_a].contains(reason));
        }
    }

    #[test]
    fn loads_simple_package_index() {
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "fmt",
                "versions": {
                    "10.2.1": {
                        "license": "MIT",
                        "dependencies": {},
                        "yanked": false,
                        "revision": "aaaaaaaaaaaaaaaa",
                        "revisions": {
                            "aaaaaaaaaaaaaaaa": {
                                "checksum": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                                "published-at": "2026-01-01T00:00:00Z",
                                "source": {
                                    "type": "archive",
                                    "path": "../archives/fmt/fmt-10.2.1-aaaaaaaaaaaaaaaa.zip",
                                    "format": "zip"
                                }
                            }
                        }
                    }
                }
            }"#,
            )
            .unwrap();
        let index = load(dir.path(), &["fmt"]).unwrap();
        assert_eq!(index.packages.len(), 1);
        let entry = index
            .package(&PackageName::new("fmt").unwrap())
            .expect("fmt entry");
        assert_eq!(entry.versions.len(), 1);
        let (ver, meta) = entry.versions.iter().next().unwrap();
        assert_eq!(ver, &semver::Version::parse("10.2.1").unwrap());
        assert!(!meta.yanked);
        assert_eq!(
            meta.checksum.as_ref().map(cabin_core::Checksum::as_str),
            Some("sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
        assert_eq!(meta.revision.as_deref(), Some("aaaaaaaaaaaaaaaa"));
    }

    /// A scoped package nests one level (`packages/<scope>/<name>.json`),
    /// its declared name is the full `<scope>/<name>`, and its
    /// relative `source.path` resolves against the scope directory -
    /// so the published `../../archives/...` form lands at the
    /// registry root.
    #[test]
    fn loads_scoped_package_from_scope_directory() {
        let dir = TempDir::new().unwrap();
        dir.child("config.json")
            .write_str(
                r#"{"schema":2,"kind":"file-registry","packages":"packages","archives":"archives"}"#,
            )
            .unwrap();
        dir.child("packages/fmtlib/fmt.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "fmtlib/fmt",
                "versions": {
                    "1.0.0": {
                        "license": "MIT",
                        "dependencies": {},
                        "revision": "aaaaaaaaaaaaaaaa",
                        "revisions": {
                            "aaaaaaaaaaaaaaaa": {
                                "checksum": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                                "published-at": "2026-01-01T00:00:00Z",
                                "source": {
                                    "type": "archive",
                                    "path": "../../archives/fmtlib/fmt/fmtlib-fmt-1.0.0-aaaaaaaaaaaaaaaa.zip",
                                    "format": "zip"
                                }
                            }
                        }
                    }
                }
            }"#,
            )
            .unwrap();
        let index = load(dir.path(), &["fmtlib/fmt"]).unwrap();
        let entry = index
            .package(&PackageName::new("fmtlib/fmt").unwrap())
            .expect("scoped entry");
        let (_, meta) = entry.versions.iter().next().unwrap();
        let source = meta.source.as_ref().expect("source artifact");
        match source {
            SourceLocation::LocalPath(p) => assert_eq!(
                p,
                &dir.path()
                    .join("packages/fmtlib/../../archives/fmtlib/fmt/fmtlib-fmt-1.0.0-aaaaaaaaaaaaaaaa.zip")
            ),
            other @ SourceLocation::HttpUrl(_) => panic!("expected LocalPath, got {other:?}"),
        }
    }

    /// A scoped index document in the wrong location (its scope dir
    /// disagreeing with its declared name) is a hard error, not a
    /// silent re-homing.
    #[test]
    fn scoped_package_in_wrong_scope_dir_is_a_name_mismatch() {
        let dir = TempDir::new().unwrap();
        dir.child("other/fmt.json")
            .write_str(r#"{"schema":1,"name":"fmtlib/fmt","versions":{}}"#)
            .unwrap();
        let err = load(dir.path(), &["other/fmt"]).unwrap_err();
        match err {
            IndexError::NameMismatch {
                declared, expected, ..
            } => {
                assert_eq!(declared, "fmtlib/fmt");
                assert_eq!(expected, "other/fmt");
            }
            other => panic!("expected NameMismatch, got {other:?}"),
        }
    }

    #[test]
    fn loads_multiple_versions_and_yanked() {
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "fmt",
                "versions": {
                    "10.2.1": { "license": "MIT", "dependencies": {}, "yanked": true },
                    "10.1.0": { "license": "MIT", "dependencies": {} }
                }
            }"#,
            )
            .unwrap();
        let index = load(dir.path(), &["fmt"]).unwrap();
        let entry = index.package(&PackageName::new("fmt").unwrap()).unwrap();
        assert_eq!(entry.versions.len(), 2);
        let yanked = entry
            .versions
            .get(&semver::Version::parse("10.2.1").unwrap())
            .unwrap();
        assert!(yanked.yanked);
        let stable = entry
            .versions
            .get(&semver::Version::parse("10.1.0").unwrap())
            .unwrap();
        assert!(!stable.yanked);
    }

    #[test]
    fn loads_package_with_dependencies() {
        let dir = TempDir::new().unwrap();
        dir.child("spdlog.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "spdlog",
                "versions": {
                    "1.13.0": {
                        "license": "MIT",
                        "dependencies": { "fmt": ">=10.0.0 <11.0.0" },
                        "yanked": false
                    }
                }
            }"#,
            )
            .unwrap();
        let index = load(dir.path(), &["spdlog"]).unwrap();
        let entry = index.package(&PackageName::new("spdlog").unwrap()).unwrap();
        let meta = entry
            .versions
            .get(&semver::Version::parse("1.13.0").unwrap())
            .unwrap();
        let entry = meta
            .dependencies
            .get(&PackageName::new("fmt").unwrap())
            .unwrap();
        assert!(
            entry
                .req
                .matches(&semver::Version::parse("10.5.0").unwrap())
        );
        assert!(
            !entry
                .req
                .matches(&semver::Version::parse("11.0.0").unwrap())
        );
    }

    /// A version published while Cabin read `system = true` lists the
    /// libraries it expected of the system.  Its document still loads,
    /// so the package's other versions stay usable, and the version
    /// keeps the names for the error that refuses it.
    #[test]
    fn a_versions_legacy_system_dependencies_load_as_names() {
        let dir = TempDir::new().unwrap();
        dir.child("demo.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "demo",
                "versions": {
                    "0.1.0": {
                        "license": "MIT",
                        "dependencies": {},
                        "system-dependencies": {
                            "openssl": { "version": ">=3", "dependency_kind": "dev" },
                            "glib-2.0": { "version": ">=2", "target": "cc = \"unknown\"" }
                        }
                    },
                    "0.2.0": { "license": "MIT", "dependencies": {} }
                }
            }"#,
            )
            .unwrap();
        let index = load(dir.path(), &["demo"]).unwrap();
        let entry = index.package(&PackageName::new("demo").unwrap()).unwrap();
        let listed = |version: &str| {
            &entry.versions[&semver::Version::parse(version).unwrap()].system_dependencies
        };
        assert_eq!(listed("0.1.0"), &["glib-2.0", "openssl"]);
        assert!(listed("0.2.0").is_empty());
    }

    #[test]
    fn a_dependency_can_request_features_but_not_test_them() {
        let doc = |target: &str| {
            let doc = serde_json::json!({
                "schema": 1, "name": "demo",
                "versions": {"1.0.0": {
                    "license": "MIT",
                    "build-dependencies": {
                        "tool": {"version": "^1", "features": ["simd"], "target": target}
                    }
                }}
            });
            doc.to_string()
        };
        let context = SourceContext::LocalDir(Path::new("."));
        let platform = r#"any(os = "linux", not(arch = "aarch64"))"#;
        let entry = parse_package_entry(&doc(platform), None, &context, None).unwrap();
        let version = &entry.versions[&semver::Version::new(1, 0, 0)];
        let tool = &version.build_dependencies[&PackageName::new("tool").unwrap()];
        assert_eq!(tool.features, ["simd"]);
        assert_eq!(tool.condition.as_ref().unwrap().to_string(), platform);

        let target = r#"any(os = "linux", not(feature = "simd"))"#;
        assert!(refusal(&doc(target)).contains(&format!(
            r#"dependency "tool" tests a feature in `target` ({target:?})"#
        )));

        // An entry that tests a platform key this Cabin lacks is refused.
        let known = parse_package_entry(&doc(r#"endian = "big""#), None, &context, None);
        assert_eq!(known.unwrap().versions.len(), 1);
        assert_eq!(
            refusal(&doc(r#"host_endian = "big""#)),
            "data did not match any variant of untagged enum RawIndexPackageDep"
        );
    }

    #[test]
    fn compiler_conditioned_dependency_target_is_rejected() {
        let dir = TempDir::new().unwrap();
        dir.child("spdlog.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "spdlog",
                "versions": {
                    "1.0.0": {
                        "license": "MIT",
                        "dependencies": {
                            "epoll": { "version": "^1", "target": "os = \"linux\"" },
                            "fmt": { "version": "^10", "target": "not(cxx = \"gcc\")" }
                        }
                    }
                }
            }"#,
            )
            .unwrap();
        assert!(refusal_in(&dir, "spdlog").contains(
            r#"package "spdlog" version 1.0.0: dependency "fmt" declares a compiler-conditioned `target` ("not(cxx = \"gcc\")")"#
        ));
    }

    #[test]
    fn name_filename_mismatch_errors() {
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(r#"{ "schema": 1, "name": "different", "versions": {} }"#)
            .unwrap();
        let err = load(dir.path(), &["fmt"]).unwrap_err();
        match err {
            IndexError::NameMismatch {
                declared, expected, ..
            } => {
                assert_eq!(declared, "different");
                assert_eq!(expected, "fmt");
            }
            other => panic!("expected NameMismatch, got {other:?}"),
        }
    }

    #[test]
    fn invalid_schema_errors() {
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(r#"{ "schema": 99, "name": "fmt", "versions": {} }"#)
            .unwrap();
        let err = load(dir.path(), &["fmt"]).unwrap_err();
        assert_matches!(err, IndexError::UnsupportedSchema { schema: 99, .. });
    }

    #[test]
    fn invalid_version_errors() {
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "fmt",
                "versions": { "abc": { "license": "MIT", "dependencies": {} } }
            }"#,
            )
            .unwrap();
        let err = load(dir.path(), &["fmt"]).unwrap_err();
        match err {
            IndexError::InvalidVersion { package, value, .. } => {
                assert_eq!(package, "fmt");
                assert_eq!(value, "abc");
            }
            other => panic!("expected InvalidVersion, got {other:?}"),
        }
    }

    #[test]
    fn invalid_requirement_errors() {
        let dir = TempDir::new().unwrap();
        dir.child("spdlog.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "spdlog",
                "versions": {
                    "1.0.0": { "license": "MIT", "dependencies": { "fmt": ">>>" } }
                }
            }"#,
            )
            .unwrap();
        // The cause is part of the reason, which has no other place for it.
        let cause = semver::VersionReq::parse(">>>").unwrap_err();
        assert_eq!(
            refusal_in(&dir, "spdlog"),
            format!(
                r#"invalid index entry for package "spdlog" version 1.0.0: dependency "fmt" has invalid requirement ">>>": {cause}"#
            )
        );
    }

    #[test]
    fn unknown_field_errors() {
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "fmt",
                "versions": {},
                "extra": "nope"
            }"#,
            )
            .unwrap();
        let err = load(dir.path(), &["fmt"]).unwrap_err();
        assert_matches!(err, IndexError::Json { .. });
    }

    #[test]
    fn missing_directory_errors() {
        let dir = TempDir::new().unwrap();
        let err = load(&dir.path().join("does-not-exist"), &[]).unwrap_err();
        assert_matches!(err, IndexError::NotADirectory { .. });
    }

    // -------------------------------------------------------------------
    // source artifact metadata
    // -------------------------------------------------------------------

    #[test]
    fn loads_source_artifact_with_relative_path() {
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "fmt",
                "versions": {
                    "10.2.1": {
                        "license": "MIT",
                        "dependencies": {},
                        "yanked": false,
                        "revision": "aaaaaaaaaaaaaaaa",
                        "revisions": {
                            "aaaaaaaaaaaaaaaa": {
                                "checksum": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                                "published-at": "2026-01-01T00:00:00Z",
                                "source": {
                                    "type": "archive",
                                    "path": "../archives/fmt-10.2.1-aaaaaaaaaaaaaaaa.zip",
                                    "format": "zip"
                                }
                            }
                        }
                    }
                }
            }"#,
            )
            .unwrap();
        let index = load(dir.path(), &["fmt"]).unwrap();
        let entry = index.package(&PackageName::new("fmt").unwrap()).unwrap();
        let meta = entry
            .versions
            .get(&semver::Version::parse("10.2.1").unwrap())
            .unwrap();
        let source = meta.source.as_ref().expect("source must be parsed");
        // Relative path resolved against the index file's directory.
        match source {
            SourceLocation::LocalPath(p) => {
                assert_eq!(
                    p,
                    &dir.path()
                        .join("../archives/fmt-10.2.1-aaaaaaaaaaaaaaaa.zip")
                );
            }
            SourceLocation::HttpUrl(_) => panic!("expected LocalPath, got {source:?}"),
        }
    }

    #[test]
    fn loads_source_artifact_with_absolute_path() {
        let dir = TempDir::new().unwrap();
        let abs = if cfg!(windows) {
            "C:/archives/fmt-10.2.1.zip".to_string()
        } else {
            "/var/archives/fmt-10.2.1.zip".to_string()
        };
        let body = format!(
            r#"{{
                "schema": 1,
                "name": "fmt",
                "versions": {{
                    "10.2.1": {{
                        "license": "MIT",
                        "dependencies": {{}},
                        "yanked": false,
                        "revision": "aaaaaaaaaaaaaaaa",
                        "revisions": {{
                            "aaaaaaaaaaaaaaaa": {{
                                "checksum": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                                "published-at": "2026-01-01T00:00:00Z",
                                "source": {{ "type": "archive", "path": "{abs}", "format": "zip" }}
                            }}
                        }}
                    }}
                }}
            }}"#
        );
        dir.child("fmt.json").write_str(&body).unwrap();
        let index = load(dir.path(), &["fmt"]).unwrap();
        let entry = index.package(&PackageName::new("fmt").unwrap()).unwrap();
        let meta = entry
            .versions
            .get(&semver::Version::parse("10.2.1").unwrap())
            .unwrap();
        let source = meta.source.as_ref().unwrap();
        match source {
            SourceLocation::LocalPath(p) => assert_eq!(p, &std::path::PathBuf::from(abs)),
            SourceLocation::HttpUrl(_) => panic!("expected LocalPath, got {source:?}"),
        }
    }

    /// One version with an `archive` revision and a `recipe` one: each
    /// keeps the kind its `source` names.
    #[test]
    fn a_revision_carries_its_source_kind() {
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "fmt",
                "versions": {
                    "10.2.1": {
                        "license": "MIT",
                        "revision": "bbbbbbbbbbbbbbbb",
                        "revisions": {
                            "aaaaaaaaaaaaaaaa": {
                                "checksum": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                                "published-at": "2026-01-01T00:00:00Z",
                                "source": { "type": "archive", "path": "a.zip", "format": "zip" }
                            },
                            "bbbbbbbbbbbbbbbb": {
                                "checksum": "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                                "published-at": "2026-01-02T00:00:00Z",
                                "source": { "type": "recipe", "path": "b.zip", "format": "zip" }
                            }
                        }
                    }
                }
            }"#,
            )
            .unwrap();
        let index = load(dir.path(), &["fmt"]).unwrap();
        let entry = index.package(&PackageName::new("fmt").unwrap()).unwrap();
        let revisions = &entry.versions[&semver::Version::parse("10.2.1").unwrap()].revisions;
        assert_eq!(revisions["aaaaaaaaaaaaaaaa"].kind, SourceKind::Archive);
        assert_eq!(revisions["bbbbbbbbbbbbbbbb"].kind, SourceKind::Recipe);
    }

    #[test]
    fn unsupported_source_type_errors() {
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "fmt",
                "versions": {
                    "10.2.1": {
                        "license": "MIT",
                        "revision": "aaaaaaaaaaaaaaaa",
                        "revisions": {
                            "aaaaaaaaaaaaaaaa": {
                                "checksum": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                                "published-at": "2026-01-01T00:00:00Z",
                                "source": { "type": "http", "path": "x", "format": "zip" }
                            }
                        }
                    }
                }
            }"#,
            )
            .unwrap();
        assert!(
            refusal_in(&dir, "fmt")
                .starts_with(r#"unsupported source type "http" for package "fmt" version 10.2.1"#)
        );
    }

    #[test]
    fn unsupported_source_format_errors() {
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "fmt",
                "versions": {
                    "10.2.1": {
                        "license": "MIT",
                        "revision": "aaaaaaaaaaaaaaaa",
                        "revisions": {
                            "aaaaaaaaaaaaaaaa": {
                                "checksum": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                                "published-at": "2026-01-01T00:00:00Z",
                                "source": { "type": "archive", "path": "x", "format": "tar.zst" }
                            }
                        }
                    }
                }
            }"#,
            )
            .unwrap();
        assert!(refusal_in(&dir, "fmt").starts_with(r#"unsupported source format "tar.zst""#));
    }

    #[test]
    fn missing_source_path_errors() {
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "fmt",
                "versions": {
                    "10.2.1": {
                        "license": "MIT",
                        "revision": "aaaaaaaaaaaaaaaa",
                        "revisions": {
                            "aaaaaaaaaaaaaaaa": {
                                "checksum": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                                "published-at": "2026-01-01T00:00:00Z",
                                "source": { "type": "archive", "path": "", "format": "zip" }
                            }
                        }
                    }
                }
            }"#,
            )
            .unwrap();
        assert!(refusal_in(&dir, "fmt").starts_with("missing `source.path`"));
    }

    // -------------------------------------------------------------------
    // packaging revisions
    // -------------------------------------------------------------------

    fn single_version(version_body: &str) -> String {
        format!(
            r#"{{
                "schema": 1,
                "name": "fmt",
                "versions": {{ "10.2.1": {version_body} }}
            }}"#
        )
    }

    fn load_single_version_entry(version_body: &str) -> Result<PackageIndex, IndexError> {
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(&single_version(version_body))
            .unwrap();
        load(dir.path(), &["fmt"])
    }

    fn refused_entry(version_body: &str) -> String {
        refusal(&single_version(version_body))
    }

    /// Registry versions are plain upstream versions: a version key
    /// carrying build metadata (the removed `+cabin.N` shape) fails
    /// ordinary validation.
    #[test]
    fn version_key_with_build_metadata_is_rejected() {
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "fmt",
                "versions": { "10.2.1+cabin.1": { "license": "MIT", "dependencies": {} } }
            }"#,
            )
            .unwrap();
        let err = load(dir.path(), &["fmt"]).unwrap_err();
        assert_matches!(
            &err,
            IndexError::VersionBuildMetadata { value, .. } if value == "10.2.1+cabin.1",
            "{err}"
        );
    }

    /// The previous release's version-entry shape - top-level
    /// `checksum` / `source` instead of the `revision` / `revisions`
    /// fields - fails ordinary unknown-field validation.  Deliberate,
    /// per the pre-1.0 convention: no compatibility shim and no
    /// migration diagnostic; such a registry is republished with a
    /// current cabin, not translated on read.
    #[test]
    fn previous_release_version_entries_are_rejected() {
        let err = refused_entry(
            r#"{
                "license": "MIT",
                "dependencies": {},
                "checksum": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "source": { "type": "archive", "path": "a.zip", "format": "zip" }
            }"#,
        );
        assert!(err.starts_with("unknown field `checksum`"), "{err}");
    }

    #[test]
    fn revisions_without_a_current_pointer_are_rejected() {
        let err = refused_entry(
            r#"{
                "license": "MIT",
                "revisions": {
                    "aaaaaaaaaaaaaaaa": {
                        "checksum": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                        "published-at": "2026-01-01T00:00:00Z",
                        "source": { "type": "archive", "path": "a.zip", "format": "zip" }
                    }
                }
            }"#,
        );
        assert!(err.contains("requires a `revision`"), "{err}");
    }

    #[test]
    fn current_pointer_must_name_a_listed_revision() {
        let err = refused_entry(r#"{ "license": "MIT", "revision": "aaaaaaaaaaaaaaaa" }"#);
        assert!(err.contains("does not name an entry"), "{err}");
    }

    /// A revision id must be the leading hex prefix of its own
    /// checksum - an id that names different bytes is corrupt, not
    /// loadable.
    #[test]
    fn revision_id_must_prefix_its_checksum() {
        let err = refused_entry(
            r#"{
                "license": "MIT",
                "revision": "bbbbbbbbbbbbbbbb",
                "revisions": {
                    "bbbbbbbbbbbbbbbb": {
                        "checksum": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                        "published-at": "2026-01-01T00:00:00Z",
                        "source": { "type": "archive", "path": "a.zip", "format": "zip" }
                    }
                }
            }"#,
        );
        assert!(err.contains("not the prefix"), "{err}");
    }

    #[test]
    fn malformed_revision_ids_and_publish_stamps_are_rejected() {
        // Uppercase / short ids fail the grammar.
        let err = refused_entry(
            r#"{
                "license": "MIT",
                "revision": "AAAAAAAAAAAAAAAA",
                "revisions": {
                    "AAAAAAAAAAAAAAAA": {
                        "checksum": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                        "published-at": "2026-01-01T00:00:00Z",
                        "source": { "type": "archive", "path": "a.zip", "format": "zip" }
                    }
                }
            }"#,
        );
        assert!(err.contains("lowercase hex"), "{err}");

        let err = refused_entry(
            r#"{
                "license": "MIT",
                "revision": "aaaaaaaaaaaaaaaa",
                "revisions": {
                    "aaaaaaaaaaaaaaaa": {
                        "checksum": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                        "published-at": "",
                        "source": { "type": "archive", "path": "a.zip", "format": "zip" }
                    }
                }
            }"#,
        );
        assert!(err.contains("published-at"), "{err}");
    }

    /// Every revision checksum is parsed through the strict
    /// `sha256:<64 lowercase hex>` grammar at the load boundary: a
    /// bare digest, uppercase hex, or a truncated body never
    /// produces a loaded index.
    #[test]
    fn malformed_revision_checksums_are_rejected() {
        for checksum in [
            // The bare pre-prefix spelling carries no algorithm.
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "sha256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "sha256:aaaaaaaaaaaaaaaa",
            "sha512:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "",
        ] {
            let err = refused_entry(&format!(
                r#"{{
                    "license": "MIT",
                    "revision": "aaaaaaaaaaaaaaaa",
                    "revisions": {{
                        "aaaaaaaaaaaaaaaa": {{
                            "checksum": "{checksum}",
                            "published-at": "2026-01-01T00:00:00Z",
                            "source": {{ "type": "archive", "path": "a.zip", "format": "zip" }}
                        }}
                    }}
                }}"#,
            ));
            assert!(
                err.contains("64 lowercase hexadecimal"),
                "{checksum:?}: {err}"
            );
        }
    }

    /// Superseded revisions load alongside the current one, and the
    /// version-level checksum / source conveniences mirror the entry
    /// the `revision` pointer names.
    #[test]
    fn superseded_revisions_load_beside_the_current_one() {
        let index = load_single_version_entry(
            r#"{
                "license": "MIT",
                "revision": "bbbbbbbbbbbbbbbb",
                "revisions": {
                    "aaaaaaaaaaaaaaaa": {
                        "checksum": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                        "published-at": "2026-01-01T00:00:00Z",
                        "source": { "type": "archive", "path": "old.zip", "format": "zip" }
                    },
                    "bbbbbbbbbbbbbbbb": {
                        "checksum": "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                        "published-at": "2026-02-01T00:00:00Z",
                        "source": { "type": "archive", "path": "new.zip", "format": "zip" }
                    }
                }
            }"#,
        )
        .unwrap();
        let entry = index.package(&PackageName::new("fmt").unwrap()).unwrap();
        let (_, meta) = entry.versions.iter().next().unwrap();
        assert_eq!(meta.revisions.len(), 2);
        assert_eq!(meta.revision.as_deref(), Some("bbbbbbbbbbbbbbbb"));
        assert_eq!(
            meta.checksum.as_ref().map(cabin_core::Checksum::as_str),
            Some("sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
        );
        match meta.source.as_ref().unwrap() {
            SourceLocation::LocalPath(p) => assert!(p.ends_with("new.zip"), "{p:?}"),
            other @ SourceLocation::HttpUrl(_) => panic!("expected LocalPath, got {other:?}"),
        }
        let superseded = meta.revisions.get("aaaaaaaaaaaaaaaa").unwrap();
        assert_eq!(
            superseded.checksum.as_str(),
            "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );
        assert_eq!(superseded.published_at, "2026-01-01T00:00:00Z");
    }

    // -------------------------------------------------------------------
    // registry-root layout
    // -------------------------------------------------------------------

    #[test]
    fn loads_registry_root_layout() {
        let dir = TempDir::new().unwrap();
        dir.child("config.json")
            .write_str(
                r#"{
                "schema": 2,
                "kind": "file-registry",
                "packages": "packages",
                "archives": "archives"
            }"#,
            )
            .unwrap();
        dir.child("packages/fmt.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "fmt",
                "versions": {
                    "10.2.1": {
                        "license": "MIT",
                        "dependencies": {},
                        "yanked": false,
                        "revision": "aaaaaaaaaaaaaaaa",
                        "revisions": {
                            "aaaaaaaaaaaaaaaa": {
                                "checksum": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                                "published-at": "2026-01-01T00:00:00Z",
                                "source": {
                                    "type": "archive",
                                    "path": "../archives/fmt/fmt-10.2.1-aaaaaaaaaaaaaaaa.zip",
                                    "format": "zip"
                                }
                            }
                        }
                    }
                }
            }"#,
            )
            .unwrap();
        let index = load(dir.path(), &["fmt"]).unwrap();
        let entry = index.package(&PackageName::new("fmt").unwrap()).unwrap();
        let meta = entry
            .versions
            .get(&semver::Version::parse("10.2.1").unwrap())
            .unwrap();
        let source = meta.source.as_ref().unwrap();
        // `../archives/...` resolves against `packages/` to the
        // registry's archives directory.
        let expected = dir
            .path()
            .join("packages/../archives/fmt/fmt-10.2.1-aaaaaaaaaaaaaaaa.zip");
        match source {
            SourceLocation::LocalPath(p) => assert_eq!(p, &expected),
            SourceLocation::HttpUrl(_) => panic!("expected LocalPath, got {source:?}"),
        }
    }

    #[test]
    fn registry_root_layout_rejects_invalid_kind() {
        let dir = TempDir::new().unwrap();
        dir.child("config.json")
            .write_str(
                r#"{
                "schema": 2,
                "kind": "http-registry",
                "packages": "packages",
                "archives": "archives"
            }"#,
            )
            .unwrap();
        let err = load(dir.path(), &[]).unwrap_err();
        match err {
            IndexError::InvalidRegistryConfig { message, .. } => {
                assert!(message.contains("http-registry"));
            }
            other => panic!("expected InvalidRegistryConfig, got {other:?}"),
        }
    }

    #[test]
    fn registry_root_layout_rejects_traversal_in_packages_dir() {
        let dir = TempDir::new().unwrap();
        dir.child("config.json")
            .write_str(
                r#"{
                "schema": 2,
                "kind": "file-registry",
                "packages": "../escape",
                "archives": "archives"
            }"#,
            )
            .unwrap();
        let err = load(dir.path(), &[]).unwrap_err();
        assert_matches!(err, IndexError::InvalidRegistryConfig { .. });
    }

    #[test]
    fn flat_layout_with_config_named_file_is_treated_as_registry() {
        // A flat layout that happens to contain a top-level
        // `config.json` is interpreted as a registry root, not as a
        // package called "config".  This keeps the rule deterministic
        // without ever silently parsing a config as a package.
        let dir = TempDir::new().unwrap();
        dir.child("config.json")
            .write_str(
                r#"{
                "schema": 2,
                "kind": "file-registry",
                "packages": "packages",
                "archives": "archives"
            }"#,
            )
            .unwrap();
        // The flat-style fmt.json sitting at the root must NOT be
        // loaded once we've decided this is registry layout.
        dir.child("fmt.json")
            .write_str(r#"{ "schema": 1, "name": "fmt", "versions": {} }"#)
            .unwrap();
        // The registry's packages dir is empty.
        dir.child("packages").create_dir_all().unwrap();
        let fmt = PackageName::new("fmt").unwrap();
        let index = FileIndex::open(dir.path()).unwrap();
        assert!(index.read_package(&fmt).unwrap().is_none());
    }

    // -------------------------------------------------------------------
    // registry config fields (`auth-required` / `api`)
    // -------------------------------------------------------------------

    /// Write a registry root whose `config.json` carries the given
    /// extra JSON fields (after the four base fields) and an empty
    /// packages directory.
    fn write_registry_with_config_fields(dir: &TempDir, extra: &str) {
        dir.child("config.json")
            .write_str(&format!(
                r#"{{
                "schema": 2,
                "kind": "file-registry",
                "packages": "packages",
                "archives": "archives"{extra}
            }}"#
            ))
            .unwrap();
        dir.child("packages").create_dir_all().unwrap();
    }

    /// The hosted-registry fields (`auth-required` / `api` / `dl`) are
    /// ordinary config: a local mirror or vendored copy of a hosted
    /// registry loads without any experimental flag.
    #[test]
    fn auth_required_and_api_fields_load() {
        let dir = TempDir::new().unwrap();
        write_registry_with_config_fields(
            &dir,
            r#", "auth-required": true, "api": "https://registry.cabinpkg.com", "dl": "https://static.cabinpkg.com""#,
        );
        let index = load(dir.path(), &[]).unwrap();
        assert!(index.packages.is_empty());

        write_registry_with_config_fields(&dir, r#", "auth-required": false"#);
        let index = load(dir.path(), &[]).unwrap();
        assert!(index.packages.is_empty());
    }

    #[test]
    fn invalid_api_url_is_rejected() {
        let dir = TempDir::new().unwrap();
        for (api, expected) in [
            (r#""ftp://registry.example.com""#, "unsupported URL scheme"),
            (r#""https://user:pw@example.com""#, "userinfo"),
            (r#""registry.example.com""#, "absolute"),
        ] {
            write_registry_with_config_fields(&dir, &format!(r#", "api": {api}"#));
            let err = load(dir.path(), &[]).unwrap_err();
            match err {
                IndexError::InvalidRegistryConfig { message, .. } => {
                    assert!(message.contains(expected), "{api}: {message}");
                    assert!(
                        !message.contains("user:pw"),
                        "credentials must not leak: {message}"
                    );
                }
                other => panic!("expected InvalidRegistryConfig for {api}, got {other:?}"),
            }
        }
    }

    /// An explicit `null` is not a valid value for `auth-required` /
    /// `api`: it is rejected as a type error rather than silently
    /// reading as absent.
    #[test]
    fn null_registry_auth_field_is_rejected() {
        let dir = TempDir::new().unwrap();
        for extra in [r#", "auth-required": null"#, r#", "api": null"#] {
            write_registry_with_config_fields(&dir, extra);
            assert_matches!(
                load(dir.path(), &[]).unwrap_err(),
                IndexError::Json { .. },
                "{extra}"
            );
        }
    }

    /// `deny_unknown_fields` still holds around the two recognized
    /// registry-auth fields.
    #[test]
    fn unknown_config_field_is_still_rejected() {
        let dir = TempDir::new().unwrap();
        write_registry_with_config_fields(&dir, r#", "auth": true"#);
        assert_matches!(load(dir.path(), &[]).unwrap_err(), IndexError::Json { .. });
    }

    // -----------------------------------------------------------------
    // feature fields are optional and round-trip.
    // -----------------------------------------------------------------

    #[test]
    fn index_loads_without_feature_fields() {
        // Index entries that predate the `features` field must still
        // parse.
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "fmt",
                "versions": {
                    "10.2.1": {
                        "license": "MIT",
                        "dependencies": {},
                        "yanked": false,
                        "revision": "aaaaaaaaaaaaaaaa",
                        "revisions": {
                            "aaaaaaaaaaaaaaaa": {
                                "checksum": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                                "published-at": "2026-01-01T00:00:00Z",
                                "source": {
                                    "type": "archive",
                                    "path": "../archives/fmt/fmt-10.2.1-aaaaaaaaaaaaaaaa.zip",
                                    "format": "zip"
                                }
                            }
                        }
                    }
                }
            }"#,
            )
            .unwrap();
        let index = load(dir.path(), &["fmt"]).unwrap();
        let entry = index
            .package(&PackageName::new("fmt").unwrap())
            .expect("fmt entry");
        let (_, meta) = entry.versions.iter().next().unwrap();
        assert_eq!(meta.features, cabin_core::Features::default());
    }

    #[test]
    fn index_preserves_feature_field() {
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "fmt",
                "versions": {
                    "10.2.1": {
                        "license": "MIT",
                        "dependencies": {},
                        "yanked": false,
                        "features": { "default": ["simd"], "features": { "simd": [], "ssl": [] } }
                    }
                }
            }"#,
            )
            .unwrap();
        let index = load(dir.path(), &["fmt"]).unwrap();
        let entry = index
            .package(&PackageName::new("fmt").unwrap())
            .expect("fmt entry");
        let (_, meta) = entry.versions.iter().next().unwrap();
        assert_eq!(meta.features.default, vec!["simd".to_owned()]);
        assert_eq!(meta.features.features["ssl"], Vec::<String>::new());
    }

    #[test]
    fn index_rejects_features_naming_an_undeclared_default() {
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "fmt",
                "versions": {
                    "10.2.1": {
                        "license": "MIT",
                        "features": { "default": ["simd"], "features": {} }
                    }
                }
            }"#,
            )
            .unwrap();
        assert!(refusal_in(&dir, "fmt").starts_with("invalid `features`"));
    }

    /// A registry can publish any implication chain; validating one
    /// must not exhaust the stack.
    #[test]
    fn index_accepts_a_long_feature_implication_chain() {
        let chain: Vec<String> = (0..50_000)
            .map(|i| format!(r#""f{i}": ["f{}"]"#, i + 1))
            .chain(std::iter::once(r#""f50000": []"#.to_owned()))
            .collect();
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(&format!(
                r#"{{"schema": 1, "name": "fmt", "versions": {{"10.2.1": {{"license": "MIT", "features": {{"features": {{{}}}}}}}}}}}"#,
                chain.join(", ")
            ))
            .unwrap();
        let index = load(dir.path(), &["fmt"]).unwrap();
        let entry = index
            .package(&PackageName::new("fmt").unwrap())
            .expect("fmt entry");
        let (_, meta) = entry.versions.iter().next().unwrap();
        assert_eq!(meta.features.features.len(), 50_001);
    }

    #[test]
    fn index_preserves_compiler_wrapper_field() {
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "fmt",
                "versions": {
                    "10.2.1": {
                        "license": "MIT",
                        "dependencies": {},
                        "yanked": false,
                        "compiler_wrapper": {
                            "general": { "kind": "use", "wrapper": "ccache" }
                        }
                    }
                }
            }"#,
            )
            .unwrap();
        let index = load(dir.path(), &["fmt"]).unwrap();
        let entry = index
            .package(&PackageName::new("fmt").unwrap())
            .expect("fmt entry");
        let (_, meta) = entry.versions.iter().next().unwrap();
        assert_eq!(
            meta.compiler_wrapper.as_ref().unwrap()["general"],
            serde_json::json!({"kind": "use", "wrapper": "ccache"})
        );
    }

    // -----------------------------------------------------------------
    // standard-compatibility table
    // -----------------------------------------------------------------

    /// A published `standards` table parses into the typed per-target
    /// requirements and flags: `"none"` -> forbidden, `{min}` ->
    /// minimum, an omitted language key -> unconstrained, and the two
    /// per-target flags survive.
    #[test]
    fn loads_standards_table() {
        use cabin_core::{CStandard, CxxStandard, GnuExtensions, Requirement};
        let dir = TempDir::new().unwrap();
        dir.child("mixed.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "mixed",
                "versions": {
                    "1.0.0": {
                        "license": "MIT",
                        "dependencies": {},
                        "standards": {
                            "targets": {
                                "cxxlib": { "interface": { "c": "none", "c++": { "min": "c++17" } } },
                                "hdr": {
                                    "header-only": true,
                                    "interface": { "c": "none", "c++": { "min": "c++20" } }
                                },
                                "clib": {
                                    "gnu-extensions": true,
                                    "interface": { "c": { "min": "c11" } }
                                },
                                "portable": { "gnu-extensions": "if-available" }
                            }
                        }
                    }
                }
            }"#,
            )
            .unwrap();
        let index = load(dir.path(), &["mixed"]).unwrap();
        let entry = index.package(&PackageName::new("mixed").unwrap()).unwrap();
        let meta = entry
            .versions
            .get(&semver::Version::parse("1.0.0").unwrap())
            .unwrap();

        let cxxlib = &meta.standards.targets["cxxlib"];
        assert_eq!(cxxlib.interface_c, Requirement::Forbidden);
        assert_eq!(cxxlib.interface_cxx, Requirement::Min(CxxStandard::Cxx17));
        assert!(!cxxlib.header_only);
        assert_eq!(cxxlib.gnu_extensions, GnuExtensions::Off);

        let hdr = &meta.standards.targets["hdr"];
        assert!(hdr.header_only);
        assert_eq!(hdr.interface_cxx, Requirement::Min(CxxStandard::Cxx20));

        let clib = &meta.standards.targets["clib"];
        assert_eq!(clib.gnu_extensions, GnuExtensions::On);
        assert_eq!(clib.interface_c, Requirement::Min(CStandard::C11));
        // Omitted `c++` key means unconstrained for that language.
        assert_eq!(clib.interface_cxx, Requirement::Unconstrained);

        assert_eq!(
            meta.standards.targets["portable"].gnu_extensions,
            GnuExtensions::IfAvailable
        );
    }

    /// A published `links` table parses into the typed per-target
    /// claim map; entries without the field load with no claims.
    #[test]
    fn loads_links_table() {
        let dir = TempDir::new().unwrap();
        dir.child("zlib.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "zlib",
                "versions": {
                    "1.3.1": {
                        "license": "MIT",
                        "dependencies": {},
                        "standards": { "targets": { "z": {}, "zng": {} } },
                        "links": { "z": "z", "zng": "z-ng" }
                    },
                    "1.3.0": {
                        "license": "MIT",
                        "dependencies": {}
                    }
                }
            }"#,
            )
            .unwrap();
        let index = load(dir.path(), &["zlib"]).unwrap();
        let entry = index.package(&PackageName::new("zlib").unwrap()).unwrap();
        let meta = entry
            .versions
            .get(&semver::Version::parse("1.3.1").unwrap())
            .unwrap();
        assert_eq!(meta.links.len(), 2);
        assert_eq!(meta.links["z"], "z");
        assert_eq!(meta.links["zng"], "z-ng");
        let older = entry
            .versions
            .get(&semver::Version::parse("1.3.0").unwrap())
            .unwrap();
        assert!(older.links.is_empty());
    }

    /// Index documents are an external trust boundary: a `links`
    /// table with a malformed target key or identity value fails to
    /// load, like malformed `standards` cells.  A claim naming a
    /// target with no `standards` row, or a header-only one, fails
    /// too - the manifest's library-only rule, re-checked against
    /// the one per-target table the entry publishes.
    #[test]
    fn malformed_links_entries_are_rejected() {
        for (standards, links, reason) in [
            // The name check takes precedence over the missing row.
            (
                r#"{ "targets": {} }"#,
                r#"{ "..": "z" }"#,
                r#"target name "..""#,
            ),
            (
                r#"{ "targets": { "z": {} } }"#,
                r#"{ "z": "lib z" }"#,
                "invalid `links` value",
            ),
            (
                r#"{ "targets": { "z": {} } }"#,
                r#"{ "z": "" }"#,
                "invalid `links` value",
            ),
            (
                r#"{ "targets": { "a": {}, "b": {} } }"#,
                r#"{ "a": "z", "b": "z" }"#,
                "more than one target",
            ),
            (
                r#"{ "targets": {} }"#,
                r#"{ "z": "z" }"#,
                "no `standards` row",
            ),
            (
                r#"{ "targets": { "z": { "header-only": true } } }"#,
                r#"{ "z": "z" }"#,
                "header-only",
            ),
        ] {
            let dir = TempDir::new().unwrap();
            dir.child("zlib.json")
                .write_str(&format!(
                    r#"{{
                    "schema": 1,
                    "name": "zlib",
                    "versions": {{
                        "1.3.1": {{
                            "license": "MIT",
                            "dependencies": {{}},
                            "standards": {standards},
                            "links": {links}
                        }}
                    }}
                }}"#
                ))
                .unwrap();
            let refusal = refusal_in(&dir, "zlib");
            assert!(
                refusal.starts_with(r#"invalid `links` entry for package "zlib" version 1.3.1"#)
                    && refusal.contains(reason),
                "{links}: expected {reason}, got {refusal}"
            );
        }
    }

    /// An entry with no `standards` field (every pre-`standards`
    /// entry) loads with an empty, all-unconstrained table.
    #[test]
    fn index_without_standards_is_unconstrained() {
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "fmt",
                "versions": { "10.2.1": { "license": "MIT", "dependencies": {} } }
            }"#,
            )
            .unwrap();
        let index = load(dir.path(), &["fmt"]).unwrap();
        let entry = index.package(&PackageName::new("fmt").unwrap()).unwrap();
        let (_, meta) = entry.versions.iter().next().unwrap();
        assert!(meta.standards.is_empty());
    }

    /// A published `upstream` block parses into the typed
    /// provenance model; entries without one load as `None`.
    #[test]
    fn loads_upstream_provenance() {
        let sha = "9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23";
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(&format!(
                r#"{{
                "schema": 1,
                "name": "fmt",
                "versions": {{ "10.2.1": {{
                    "license": "MIT",
                    "dependencies": {{}},
                    "upstream": {{
                        "url": "https://example.com/fmt-10.2.1.tar.gz",
                        "checksum": "sha256:{sha}",
                        "format": "tar.gz",
                        "strip-prefix": "fmt-10.2.1",
                        "empty-files": ["fmt_export.h", "cabin/config.h"],
                        "copy": [{{"from": "support/a", "to": "a"}}]
                    }}
                }} }}
            }}"#
            ))
            .unwrap();
        let index = load(dir.path(), &["fmt"]).unwrap();
        let entry = index.package(&PackageName::new("fmt").unwrap()).unwrap();
        let (_, meta) = entry.versions.iter().next().unwrap();
        let upstream = meta.upstream.as_ref().expect("upstream loaded");
        assert_eq!(
            upstream.url().as_str(),
            "https://example.com/fmt-10.2.1.tar.gz"
        );
        assert_eq!(upstream.checksum().as_str(), format!("sha256:{sha}"));
        assert_eq!(upstream.checksum().hex(), sha);
        assert_eq!(upstream.format(), cabin_core::UpstreamFormat::TarGz);
        assert_eq!(upstream.strip_prefix(), Some("fmt-10.2.1"));
        assert_eq!(upstream.copies().len(), 1);
        assert_eq!(upstream.empty_files(), ["fmt_export.h", "cabin/config.h"]);
    }

    #[test]
    fn index_without_upstream_loads_none() {
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "fmt",
                "versions": { "10.2.1": { "license": "MIT", "dependencies": {} } }
            }"#,
            )
            .unwrap();
        let index = load(dir.path(), &["fmt"]).unwrap();
        let entry = index.package(&PackageName::new("fmt").unwrap()).unwrap();
        let (_, meta) = entry.versions.iter().next().unwrap();
        assert!(meta.upstream.is_none());
    }

    /// The typed deserializer re-validates the declaration, so a
    /// tampered index entry (non-HTTPS URL) is a parse error, not a
    /// value.
    #[test]
    fn rejects_invalid_upstream_in_index() {
        let sha = "9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23";
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(&format!(
                r#"{{
                "schema": 1,
                "name": "fmt",
                "versions": {{ "10.2.1": {{
                    "license": "MIT",
                    "dependencies": {{}},
                    "upstream": {{
                        "url": "http://example.com/fmt.tar.gz",
                        "checksum": "sha256:{sha}",
                        "format": "tar.gz"
                    }}
                }} }}
            }}"#
            ))
            .unwrap();
        assert!(refusal_in(&dir, "fmt").contains("https"));
    }

    /// A published `license` loads as written, and an entry without
    /// one is refused.  The reader does not validate the value: an
    /// identifier newer than this build's SPDX lists must not make the
    /// package unresolvable.
    #[test]
    fn loads_the_declared_license_without_validating_it() {
        for license in [
            "Apache-2.0 AND (GPL-3.0-or-later WITH GCC-exception-3.1)",
            "Not-Yet-Listed-1.0",
        ] {
            let index =
                load_single_version_entry(&format!(r#"{{ "license": "{license}" }}"#)).unwrap();
            let entry = index.package(&PackageName::new("fmt").unwrap()).unwrap();
            assert_eq!(entry.versions.values().next().unwrap().license, license);
        }
        assert_eq!(refused_entry("{}"), "missing field `license`");
    }

    /// A populated `max` loads as a bounded requirement; an empty
    /// range (`max < min`) is rejected as a JSON error.
    #[test]
    fn bounded_max_loads_and_empty_ranges_are_rejected() {
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "fmt",
                "versions": {
                    "1.0.0": {
                        "license": "MIT",
                        "dependencies": {},
                        "standards": {
                            "targets": {
                                "lib": { "interface": { "c++": { "min": "c++17", "max": "c++20" } } }
                            }
                        }
                    }
                }
            }"#,
            )
            .unwrap();
        let index = load(dir.path(), &["fmt"]).unwrap();
        let entry = index.package(&PackageName::new("fmt").unwrap()).unwrap();
        let (_, meta) = entry.versions.iter().next().unwrap();
        assert_eq!(
            meta.standards.targets["lib"].interface_cxx,
            cabin_core::Requirement::bounded(
                cabin_core::CxxStandard::Cxx17,
                cabin_core::CxxStandard::Cxx20
            )
            .unwrap()
        );

        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "fmt",
                "versions": {
                    "1.0.0": {
                        "license": "MIT",
                        "dependencies": {},
                        "standards": {
                            "targets": {
                                "lib": { "interface": { "c++": { "min": "c++20", "max": "c++11" } } }
                            }
                        }
                    }
                }
            }"#,
            )
            .unwrap();
        assert!(refusal_in(&dir, "fmt").contains("empty C++ interface requirement"));
    }

    /// A bare standard string is not a valid cell.
    #[test]
    fn rejects_bare_standard_cell_in_standards() {
        let dir = TempDir::new().unwrap();
        dir.child("fmt.json")
            .write_str(
                r#"{
                "schema": 1,
                "name": "fmt",
                "versions": {
                    "1.0.0": {
                        "license": "MIT",
                        "dependencies": {},
                        "standards": { "targets": { "lib": { "interface": { "c++": "c++17" } } } }
                    }
                }
            }"#,
            )
            .unwrap();
        assert!(
            refusal_in(&dir, "fmt")
                .contains("a bare standard string is not a valid requirement cell")
        );
    }

    /// One version of `name` depending on `deps`, each `(name,
    /// optional)` at `^1`.
    fn doc(name: &str, deps: &[(&str, bool)], yanked: bool) -> String {
        let deps = deps
            .iter()
            .map(|(dep, optional)| {
                format!(r#""{dep}": {{ "version": "^1", "optional": {optional} }}"#)
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            r#"{{ "schema": 1, "name": "{name}", "versions": {{ "1.0.0": {{ "license": "MIT", "dependencies": {{ {deps} }}, "yanked": {yanked} }} }} }}"#
        )
    }

    fn names(index: &PackageIndex) -> Vec<&str> {
        index.packages.keys().map(PackageName::as_str).collect()
    }

    /// A resolution reads what its roots reach through non-optional
    /// edges of non-yanked versions, and nothing else: an unrelated
    /// package's document is never opened, so its damage does not
    /// fail the load.  A name the index lacks reads as an entry
    /// without versions, and a `known` name is never read.
    #[test]
    fn file_index_reads_only_what_the_roots_reach() {
        let dir = TempDir::new().unwrap();
        let write = |path: &str, body: &str| dir.child(path).write_str(body).unwrap();
        write(
            "app.json",
            &doc("app", &[("acme/lib", false), ("opt", true)], false),
        );
        write(
            "acme/lib.json",
            &doc("acme/lib", &[("missing", false), ("local", false)], false),
        );
        write("opt.json", &doc("opt", &[], false));
        write("old.json", &doc("old", &[("unrelated", false)], true));
        write("unrelated.json", "{ not json");

        let index = FileIndex::open(dir.path()).unwrap();
        let roots = [
            PackageName::new("app").unwrap(),
            PackageName::new("old").unwrap(),
        ];
        let known = BTreeSet::from([PackageName::new("local").unwrap()]);
        let loaded = index.load_package_index(&roots, &known).unwrap();
        assert_eq!(names(&loaded), ["acme/lib", "app", "missing", "old"]);
        assert!(
            loaded.packages[&PackageName::new("missing").unwrap()]
                .versions
                .is_empty()
        );
    }

    /// A document reached through a dependency edge is validated like
    /// a root's.
    #[test]
    fn file_index_rejects_a_damaged_document_it_reads() {
        let dir = TempDir::new().unwrap();
        dir.child("app.json")
            .write_str(&doc("app", &[("lib", false)], false))
            .unwrap();
        dir.child("lib.json")
            .write_str(&doc("other", &[], false))
            .unwrap();
        let err = FileIndex::open(dir.path())
            .unwrap()
            .load_package_index(&[PackageName::new("app").unwrap()], &BTreeSet::new())
            .unwrap_err();
        assert_matches!(err, IndexError::NameMismatch { .. });
    }
}
