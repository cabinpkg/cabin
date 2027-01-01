use std::collections::BTreeSet;
use std::path::Path;

use cabin_core::registry::{
    REGISTRY_CONFIG_SCHEMA, REGISTRY_KIND, api_url_error, present_field, relative_subdir_is_safe,
};
use cabin_core::{PackageName, redact_userinfo};
use cabin_credentials::normalize_origin;
use cabin_index::{IndexEntry, IndexError, PackageIndex, SourceContext};
use serde::Deserialize;
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::string::StringSliceAdditionalSpecFns;

use crate::client::{HttpClient, origin_for_error};
use crate::error::IndexHttpError;
use crate::saved::{NOT_FOUND, SavedIndex};

/// Package documents the dependency walk requests at once, so a wave
/// of `n` packages waits about `n / 4` round trips rather than `n`.
/// More connections would strand one in the loopback `tiny_http`
/// servers the tests and benchmarks use, whose four pool threads can
/// miss a fifth new keep-alive connection.
pub(crate) const PARALLEL_FETCHES: usize = 4;

/// What Cabin reads of a validated `<base>/config.json`.
/// `cabin_registry_file::RegistryConfig` has the whole shape; it is
/// stated again here so that `cabin-index-http` does not depend on
/// that crate.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HttpIndexConfig {
    /// URL of the `packages` directory, with a trailing `/`.
    packages_base: url::Url,
    archives: String,
    /// `auth-required`: every request to this registry except
    /// `config.json` itself must carry `Authorization: Bearer
    /// <token>`.  `config.json` stays public so `cabin login` can
    /// discover the `api` origin before any credential exists
    /// (`docs/remote-registry.md`, "Registry configuration").
    auth_required: bool,
    /// `api`: absolute base URL of the registry web/API origin.
    /// Validated (http(s), no userinfo).
    api: Option<String>,
    /// `dl`: base URL of the host that serves the `archives`
    /// directory, held to the index URL's own rules.
    dl: Option<url::Url>,
}

/// Where a registry that declares `dl` serves its archives: the
/// `archives` directory of the index, at the same path below `dl`.
#[derive(Debug, Clone)]
struct Download {
    /// The `dl` base URL, with a trailing `/`.
    base: url::Url,
    /// Path of the index base URL, which `dl` stands in for.
    index_path: String,
    /// Path of `<index base>/<config.archives>/`.  Only archives
    /// below it move to `dl`.
    archives_path: String,
}

impl Download {
    fn new(index_base: &url::Url, archives: &str, dl: url::Url) -> Result<Self, url::ParseError> {
        Ok(Self {
            base: dl,
            index_path: index_base.path().to_owned(),
            archives_path: index_base
                .join(&format!("{}/", archives.trim_end_matches('/')))?
                .path()
                .to_owned(),
        })
    }
}

/// HTTP-backed sparse index source.
///
/// Built from a base URL plus an [`HttpClient`]; calls into the
/// client to fetch `config.json` once, and subsequent
/// [`HttpIndex::fetch_package`] / [`HttpIndex::load_package_index`]
/// calls fetch per-package metadata.
#[derive(Debug, Clone)]
pub struct HttpIndex {
    /// Normalized base URL, always with a trailing `/`.
    base: url::Url,
    /// Pre-resolved `<base>/<config.packages>/`.  Used as the parent
    /// URL when resolving relative `source.path` values.
    packages_base: url::Url,
    /// The registry's `api` base URL from `config.json`, already
    /// validated (http(s), no userinfo) by
    /// [`HttpIndexConfig::from_raw`].  `None` when the registry
    /// declares no API origin.
    api: Option<String>,
    /// Set when the registry declares `dl`.
    download: Option<Download>,
    documents: Documents,
    keep_documents: bool,
}

/// Where an [`HttpIndex`] reads its documents.
#[derive(Debug, Clone)]
enum Documents {
    /// From the registry, saving each one that is good if asked to.
    Registry {
        client: HttpClient,
        saved: Option<SavedIndex>,
    },
    /// From what an earlier run saved.
    Saved(SavedIndex),
}

impl Documents {
    /// Read the document that is `relative` to a saved index and at
    /// `url` in the registry, and `parse` it.
    fn read<T>(
        &self,
        relative: &str,
        url: &url::Url,
        label: &str,
        parse: impl FnOnce(&[u8]) -> Result<T, IndexHttpError>,
    ) -> Result<T, IndexHttpError> {
        match self {
            Self::Registry { client, saved } => {
                let body = client.get_bytes(url.as_str(), label)?;
                let document = parse(&body)?;
                if let Some(saved) = saved {
                    saved.save(relative, &body);
                }
                Ok(document)
            }
            Self::Saved(saved) => {
                parse(&saved.read(relative, label)?).map_err(|err| saved.unusable(relative, &err))
            }
        }
    }
}

impl HttpIndex {
    /// Connect to the registry at `base_url`, fetch and validate
    /// `<base_url>/config.json`.  The base URL is normalized so a
    /// trailing slash is optional.
    ///
    /// `config.json` is public by the protocol and is read without
    /// `client`'s credential; the index keeps the credential for its
    /// later requests only when the registry declares `auth-required`,
    /// so a public registry's index origin never receives it.
    ///
    /// # Errors
    /// Returns [`IndexHttpError::InvalidUrl`] when `base_url` is
    /// malformed, uses a non-`http(s)` scheme, uses plain `http` for a
    /// host other than loopback, carries credentials, or fails to join
    /// the `config.json` path.  Returns
    /// [`IndexHttpError::InvalidConfig`] when `config.json` is not
    /// valid JSON or its `schema`/`kind`/`packages`/`archives`/
    /// `auth-required`/`api`/`dl` fields fail validation.  Propagates the
    /// fetch errors of [`HttpClient::get_bytes`].
    pub fn open(base_url: &str, client: HttpClient) -> Result<Self, IndexHttpError> {
        Self::open_with(base_url, |_| Documents::Registry {
            client,
            saved: None,
        })
    }

    /// [`HttpIndex::open`], and save each document read below the
    /// `cache` directory for [`HttpIndex::open_saved`].
    ///
    /// # Errors
    /// Those of [`HttpIndex::open`].
    pub fn open_saving(
        base_url: &str,
        client: HttpClient,
        cache: &Path,
    ) -> Result<Self, IndexHttpError> {
        Self::open_with(base_url, |base| Documents::Registry {
            client,
            saved: Some(SavedIndex::new(cache, base)),
        })
    }

    /// The index at `base_url` as [`HttpIndex::open_saving`] last saved
    /// it below `cache`, without the network.  Each document is held to
    /// the rules of a downloaded one.
    ///
    /// # Errors
    /// [`IndexHttpError::NotSaved`] or [`IndexHttpError::UnusableSave`]
    /// for a `config.json` that cannot be used, and
    /// [`IndexHttpError::InvalidUrl`] as for [`HttpIndex::open`].
    pub fn open_saved(base_url: &str, cache: &Path) -> Result<Self, IndexHttpError> {
        Self::open_with(base_url, |base| {
            Documents::Saved(SavedIndex::new(cache, base))
        })
    }

    #[tracing::instrument(name = "open_http_index", level = "info", skip_all)]
    fn open_with(
        base_url: &str,
        documents: impl FnOnce(&url::Url) -> Documents,
    ) -> Result<Self, IndexHttpError> {
        let base = parse_base_url(base_url)?;
        let mut documents = documents(&base);
        let config_url = base
            .join("config.json")
            .map_err(|err| IndexHttpError::InvalidUrl {
                url: base_url.to_owned(),
                message: format!("cannot append config.json: {err}"),
            })?;

        let auth = match &mut documents {
            Documents::Registry { client, .. } => client.take_auth(),
            Documents::Saved(_) => None,
        };
        let config = documents.read("config.json", &config_url, "config.json", |body| {
            let raw: RawRegistryConfig =
                serde_json::from_slice(body).map_err(|err| IndexHttpError::InvalidConfig {
                    base_url: base.to_string(),
                    message: format!("config.json is not valid JSON: {err}"),
                })?;
            HttpIndexConfig::from_raw(raw, &base)
        })?;
        if let Documents::Registry { client, .. } = &mut documents {
            *client = client.clone().for_registry(base.as_str());
            if let Some(auth) = auth.filter(|_| config.auth_required) {
                *client = client.clone().with_auth(auth);
            }
        }

        let download = config
            .dl
            .map(|dl| Download::new(&base, &config.archives, dl))
            .transpose()
            .map_err(|err| IndexHttpError::InvalidConfig {
                base_url: base.to_string(),
                message: format!("`archives` produces an invalid URL: {err}"),
            })?;

        Ok(Self {
            base,
            packages_base: config.packages_base,
            api: config.api,
            download,
            documents,
            keep_documents: false,
        })
    }

    /// Whether each entry fetched keeps its [`IndexEntry::document`].
    #[must_use]
    pub fn keep_documents(mut self, keep: bool) -> Self {
        self.keep_documents = keep;
        self
    }

    /// The URL of the index, which its documents are read below.
    pub(crate) fn base_url(&self) -> &str {
        self.base.as_str()
    }

    /// The client the index reads through, for the downloads that
    /// follow: its credential is the one [`HttpIndex::open`] kept.
    /// `None` for [`HttpIndex::open_saved`].
    #[must_use]
    pub fn client(&self) -> Option<&HttpClient> {
        match &self.documents {
            Documents::Registry { client, .. } => Some(client),
            Documents::Saved(_) => None,
        }
    }

    /// Why [`HttpIndex::open_saving`] could not save a document, if so.
    #[must_use]
    pub fn save_failure(&self) -> Option<&str> {
        match &self.documents {
            Documents::Registry { saved, .. } => saved.as_ref()?.failure(),
            Documents::Saved(_) => None,
        }
    }

    /// The registry's `api` base URL from `config.json`, when
    /// declared.  This is the origin the search route and the
    /// (experimental) publish / yank routes live on; the read routes
    /// never consult it.
    ///
    /// Every credential-bearing request (login's GitHub grant, the
    /// trusted-publishing OIDC JWT, search, publish and yank bearer
    /// tokens) goes to this origin, and a loopback index is user-selectable
    /// (project config, `[source-replacement]`) and may answer with
    /// any `config.json`.  So a loopback index may only name a
    /// loopback API; reads of such an index stay allowed.
    ///
    /// # Errors
    /// [`IndexHttpError::LoopbackIndexRemoteApi`] for a loopback index
    /// that declares a non-loopback `api`.
    pub fn api(&self) -> Result<Option<&str>, IndexHttpError> {
        match self.api.as_deref() {
            Some(api)
                if cabin_credentials::url_is_loopback(self.base.as_str())
                    && !cabin_credentials::url_is_loopback(api) =>
            {
                Err(IndexHttpError::LoopbackIndexRemoteApi {
                    index: self.base.to_string(),
                    api: api.to_owned(),
                })
            }
            api => Ok(api),
        }
    }

    /// [`HttpIndex::api`] for a token minted for the API `minted_for`,
    /// which may go to no other.  `None` for a token that records no
    /// API, or for no token.
    ///
    /// # Errors
    /// The errors of [`HttpIndex::api`], and [`IndexHttpError::ApiChanged`]
    /// when the registry names an API on another origin.
    pub fn api_for(&self, minted_for: Option<&str>) -> Result<Option<&str>, IndexHttpError> {
        let api = self.api()?;
        // Outside Verus: whether both are URLs of one origin is `url`'s
        // answer, of which Verus has no model;
        // `search_sends_a_session_only_to_the_api_it_was_made_for` and
        // `publish_and_yank_send_a_session_only_to_the_api_it_was_made_for`
        // cover it.
        if let (Some(api), Some(minted_for)) = (api, minted_for)
            && !normalize_origin(minted_for)
                .is_ok_and(|origin| normalize_origin(api).is_ok_and(|api| api == origin))
        {
            return Err(IndexHttpError::ApiChanged {
                origin: self.base_url().to_owned(),
                api: origin_for_error(api),
                minted_for: origin_for_error(minted_for),
            });
        }
        Ok(api)
    }

    /// `GET <base>/<config.packages>/<name>.json` and parse the
    /// document into an [`IndexEntry`].  Source-path resolution is
    /// performed inside this call so the returned entry's
    /// [`cabin_index::SourceLocation::HttpUrl`] is ready to download.
    ///
    /// # Errors
    /// Returns [`IndexHttpError::UnsafePackageName`] when `name` fails
    /// the path-safety gate, and [`IndexHttpError::InvalidUrl`] when
    /// building the package URL fails.  Returns
    /// [`IndexHttpError::InvalidMetadata`] when the body is not valid
    /// UTF-8, fails to parse, or declares a mismatched name;
    /// [`IndexHttpError::Index`] wraps any other parse error.
    /// Propagates the fetch errors of [`HttpClient::get_bytes`], or for
    /// [`HttpIndex::open_saved`] the errors reading a saved document.
    pub fn fetch_package(&self, name: &PackageName) -> Result<IndexEntry, IndexHttpError> {
        // Defense-in-depth at the URL boundary.
        // `PackageName::new` already rejects unsafe names, but
        // tooling that constructs a `PackageName` via private
        // means or skipped validation must not be able to escape
        // the configured packages directory through this fetch.
        ensure_path_safe(name.as_str())?;
        let package_url = self.package_url(name.as_str())?;
        let relative = format!("packages/{name}.json");
        let entry = self
            .documents
            .read(&relative, &package_url, name.as_str(), |body| {
                self.parse_package(name, &package_url, body)
            });
        if let Err(IndexHttpError::PackageNotFound { .. }) = &entry
            && let Documents::Registry {
                saved: Some(saved), ..
            } = &self.documents
        {
            saved.save(&relative, NOT_FOUND);
        }
        entry
    }

    fn parse_package(
        &self,
        name: &PackageName,
        package_url: &url::Url,
        body: &[u8],
    ) -> Result<IndexEntry, IndexHttpError> {
        let body = std::str::from_utf8(body).map_err(|err| IndexHttpError::InvalidMetadata {
            name: name.as_str().to_owned(),
            message: format!("response body is not valid UTF-8: {err}"),
        })?;

        let resolver = make_source_resolver(package_url.clone(), self.download.as_ref());
        let context = SourceContext::HttpUrl(&resolver);
        let url = Some(Path::new(package_url.as_str()));
        let mut entry = cabin_index::parse_package_entry(body, Some(name.as_str()), &context, url)
            .map_err(|err| match err {
                IndexError::Json { error, .. } => IndexHttpError::InvalidMetadata {
                    name: name.as_str().to_owned(),
                    message: error.to_string(),
                },
                IndexError::NameMismatch {
                    declared, expected, ..
                } => IndexHttpError::InvalidMetadata {
                    name: name.as_str().to_owned(),
                    message: format!(
                        "package metadata declares {declared:?} but `--index-url` was queried for {expected:?}"
                    ),
                },
                other => IndexHttpError::Index(other),
            })?;
        entry.document = self.keep_documents.then(|| body.to_owned());
        Ok(entry)
    }

    /// Fetch `roots` and every package they reach through non-optional
    /// edges, each `<name>.json` over HTTP, skipping the names in
    /// `known` (see [`cabin_index::walk_dependencies`]), and assemble a
    /// [`PackageIndex`] of the newly fetched entries.  A sparse registry
    /// can hold thousands of packages, but one resolution only reads the
    /// closure of its declared dependencies.  A name the registry
    /// answers with 404 is recorded as an entry without versions.
    ///
    /// # Errors
    /// Returns [`IndexHttpError::UnsafePackageName`] when any root or
    /// transitively referenced dependency name fails the path-safety
    /// gate.  Otherwise propagates every error but a 404 from
    /// [`HttpIndex::fetch_package`] encountered while walking the
    /// dependency closure.  With [`HttpIndex::open_saved`] only `roots`
    /// can fail, and what they reach and cannot be read is left out.
    #[tracing::instrument(name = "load_http_index", level = "info", skip_all, fields(roots = roots.len(), fetched = tracing::field::Empty))]
    pub fn load_package_index(
        &self,
        roots: &[PackageName],
        known: &BTreeSet<PackageName>,
    ) -> Result<PackageIndex, IndexHttpError> {
        // `fetch_package` vets every name at the URL-building boundary
        // before it requests anything.
        let saved = self.client().is_none();
        let packages =
            cabin_index::walk_dependencies(roots, known, saved, |names| self.fetch_wave(names))?;
        tracing::Span::current().record("fetched", packages.len());
        Ok(PackageIndex {
            // Use the base URL string as the displayable root.
            root: std::path::PathBuf::from(self.base.as_str()),
            packages,
        })
    }

    /// Fetch one wave of the dependency walk, `names` in order, over up
    /// to `PARALLEL_FETCHES` threads, this one included; a 404 is
    /// `None`.  The trace capture is scoped to this thread, so each
    /// helper is handed its dispatcher.
    ///
    /// # Errors
    /// Returns every error of [`HttpIndex::fetch_package`] but a 404.
    pub fn fetch_wave(
        &self,
        names: &[PackageName],
    ) -> Result<Vec<Option<IndexEntry>>, IndexHttpError> {
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let fetch = |chunk: &[PackageName]| {
            tracing::dispatcher::with_default(&dispatch, || {
                chunk
                    .iter()
                    .map(|name| match self.fetch_package(name) {
                        Err(IndexHttpError::PackageNotFound { .. }) => Ok(None),
                        result => result.map(Some),
                    })
                    .collect::<Result<Vec<_>, _>>()
            })
        };
        let mut chunks = names.chunks(names.len().div_ceil(PARALLEL_FETCHES).max(1));
        let first = chunks.next().unwrap_or_default();
        std::thread::scope(|scope| {
            let threads: Vec<_> = chunks
                .map(|chunk| scope.spawn(move || fetch(chunk)))
                .collect();
            let first = fetch(first);
            let rest: Vec<_> = threads
                .into_iter()
                .map(|thread| {
                    thread
                        .join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                })
                .collect();
            let mut entries = first?;
            for chunk in rest {
                entries.extend(chunk?);
            }
            Ok(entries)
        })
    }

    fn package_url(&self, name: &str) -> Result<url::Url, IndexHttpError> {
        // A scoped name's `/` nests the document one directory deeper
        // (`packages/<scope>/<name>.json`), mirroring the file-registry
        // layout; `ensure_path_safe` has already vetted each segment.
        let relative = format!("{name}.json");
        self.packages_base
            .join(&relative)
            .map_err(|err| IndexHttpError::InvalidUrl {
                url: format!("{}{relative}", self.packages_base),
                message: err.to_string(),
            })
    }
}

/// Shared path-safety gate at the sparse-HTTP fetch boundary.
/// Delegates to the `cabin-core` predicate so this crate cannot
/// drift on the rule; a scoped name is vetted one URL segment at a
/// time, so its `/` never smuggles an empty or traversal segment
/// into the URL builder.  Used both when the user supplies a package
/// name directly (`fetch_package`) and when the walker fetches a
/// transitive dependency name parsed from registry metadata
/// (`load_package_index`).
fn ensure_path_safe(name: &str) -> Result<(), IndexHttpError> {
    let mut components = name.split('/');
    let safe = components
        .by_ref()
        .take(2)
        .all(cabin_core::is_path_safe_name)
        && components.next().is_none();
    if !safe {
        return Err(IndexHttpError::UnsafePackageName {
            name: name.to_owned(),
        });
    }
    Ok(())
}

/// Normalize a base URL: accept the input with or without a trailing
/// slash, reject schemes other than `https` and loopback `http`, and
/// reject URLs that carry `userinfo` so credentials never reach the
/// wire or surface in transport errors.  This is a defense-in-depth:
/// the config layer rejects credential-bearing `index-url` values, but
/// the HTTP layer is also reachable from the CLI override
/// (`--index-url`), so the check is duplicated here so every entry
/// point fails closed.
///
/// Plain `http` is refused beyond loopback because the index decides
/// which bytes a fresh resolution pins: a network attacker able to
/// rewrite it chooses the dependencies.  An artifact URL shares the
/// index's origin or sits below a `dl` held to this check, so it
/// covers downloads too.
pub(crate) fn parse_base_url(input: &str) -> Result<url::Url, IndexHttpError> {
    let mut parsed = url::Url::parse(input).map_err(|err| IndexHttpError::InvalidUrl {
        url: redact_userinfo(input),
        message: err.to_string(),
    })?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(IndexHttpError::InvalidUrl {
            url: redact_userinfo(parsed.as_str()),
            message: "URL must not contain credentials (userinfo)".to_owned(),
        });
    }
    match parsed.scheme() {
        "https" => {}
        "http" if cabin_credentials::url_is_loopback(parsed.as_str()) => {}
        "http" => {
            return Err(IndexHttpError::InvalidUrl {
                url: input.to_owned(),
                message: "plain `http` is allowed only for a loopback host (`localhost`, \
                          `127.0.0.0/8`, `::1`); use `https`"
                    .to_owned(),
            });
        }
        other => {
            return Err(IndexHttpError::InvalidUrl {
                url: redact_userinfo(input),
                message: format!("unsupported URL scheme {other:?}"),
            });
        }
    }
    if !parsed.path().ends_with('/') {
        let new_path = format!("{}/", parsed.path());
        parsed.set_path(&new_path);
    }
    Ok(parsed)
}

verus! {

/// URL resolution removes dot segments. Both directory prefixes end in
/// a slash. Trimming trailing slashes on an absolute archives URL can
/// shorten the index prefix, so require both before replacing the index.
fn archive_file(
    path: &str,
    index: &str,
    archives: &str,
    query: Option<&str>,
    fragment: Option<&str>,
) -> (yes: bool)
    ensures yes == (
        index.spec_bytes().is_prefix_of(path.spec_bytes())
        && path.len() > index.len()
        && archives.spec_bytes().is_prefix_of(path.spec_bytes())
        && path.len() > archives.len()
        && path.spec_bytes().last() != b'/'
        && query is None && fragment is None
    ),
{
    let bytes = path.as_bytes();
    bytes.starts_with(index.as_bytes())
        && bytes.len() > index.len()
        && bytes.starts_with(archives.as_bytes())
        && bytes.len() > archives.len()
        && bytes[bytes.len() - 1] != b'/'
        && query.is_none() && fragment.is_none()
}

} // verus!

/// Resolve a `source.path` value against a package metadata URL.
///
/// Relative paths are joined to `package_url` using RFC 3986 rules -
/// `..` segments work as expected.  Absolute and scheme-relative URLs
/// are accepted only when their final resolved URL stays on the same
/// origin as the package metadata URL and carries no `userinfo`.
///
/// A registry that declares `dl` serves that URL from there instead:
/// the URL must sit in the index's `archives` directory, and its
/// path below the index base is appended to `dl` unchanged, so `dl`
/// names the root the directory hangs from, not the directory.
fn resolve_source_url(
    package_url: &url::Url,
    download: Option<&Download>,
    raw: &str,
) -> Result<String, IndexHttpError> {
    let resolved = package_url
        .join(raw)
        .map_err(|err| IndexHttpError::InvalidMetadata {
            name: "<source>".to_owned(),
            message: format!(
                "cannot resolve {:?} against {package_url}: {err}",
                redact_userinfo(raw),
            ),
        })?;
    validate_source_url(package_url, &resolved)?;
    let Some(download) = download else {
        return Ok(resolved.into());
    };
    if !archive_file(
        resolved.path(),
        &download.index_path,
        &download.archives_path,
        resolved.query(),
        resolved.fragment(),
    ) {
        return Err(IndexHttpError::InvalidMetadata {
            name: "<source>".to_owned(),
            message: format!(
                "source URL `{resolved}` is not a file in the registry's `archives` directory, \
                 which is all its `dl` host serves"
            ),
        });
    }
    // The exact index prefix ends on a UTF-8 boundary. Append the
    // suffix as text since `Url::join` would read a first segment
    // holding `:` as a scheme.
    let mut url = download.base.clone();
    url.set_path(&format!(
        "{}{}",
        download.base.path(),
        &resolved.path()[download.index_path.len()..]
    ));
    Ok(url.into())
}

fn validate_source_url(package_url: &url::Url, resolved: &url::Url) -> Result<(), IndexHttpError> {
    match resolved.scheme() {
        "http" | "https" => {}
        other => {
            return Err(IndexHttpError::InvalidMetadata {
                name: "<source>".to_owned(),
                message: format!("source URL uses unsupported scheme {other:?}"),
            });
        }
    }

    if !resolved.username().is_empty() || resolved.password().is_some() {
        return Err(IndexHttpError::InvalidMetadata {
            name: "<source>".to_owned(),
            message: format!(
                "source URL `{}` must not contain credentials (userinfo)",
                redact_userinfo(resolved.as_str())
            ),
        });
    }

    if !same_origin(package_url, resolved) {
        return Err(IndexHttpError::InvalidMetadata {
            name: "<source>".to_owned(),
            message: format!(
                "source URL `{resolved}` must have the same origin as package metadata URL \
                 `{package_url}`"
            ),
        });
    }

    Ok(())
}

fn same_origin(a: &url::Url, b: &url::Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Build a closure suitable for [`SourceContext::HttpUrl`].
fn make_source_resolver(
    package_url: url::Url,
    download: Option<&Download>,
) -> impl Fn(&str) -> Result<String, IndexError> {
    move |raw: &str| {
        resolve_source_url(&package_url, download, raw).map_err(|err| {
            IndexError::InvalidPackageName {
                // `IndexError` has no variant for a bad source URL; this
                // reuses `InvalidPackageName`, which `fetch_package`
                // surfaces wrapped as `IndexHttpError::Index`.
                package: "<source>".to_owned(),
                // `InvalidPackageName` renders `message` raw, so this
                // relies on `resolve_source_url` returning an
                // already-escaped `IndexHttpError`: keep that escape if
                // its variants are ever reworked.
                message: err.to_string(),
            }
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRegistryConfig {
    schema: u32,
    kind: String,
    packages: String,
    archives: String,
    #[serde(default, rename = "auth-required", deserialize_with = "present_field")]
    auth_required: Option<bool>,
    /// Absolute base URL of the registry web/API origin.
    #[serde(default, deserialize_with = "present_field")]
    api: Option<String>,
    /// Absolute base URL of the host serving the archives.
    #[serde(default, deserialize_with = "present_field")]
    dl: Option<String>,
}

impl HttpIndexConfig {
    fn from_raw(raw: RawRegistryConfig, base: &url::Url) -> Result<Self, IndexHttpError> {
        if raw.schema != REGISTRY_CONFIG_SCHEMA {
            return Err(IndexHttpError::InvalidConfig {
                base_url: base.to_string(),
                message: format!(
                    "unsupported schema version {} (expected {REGISTRY_CONFIG_SCHEMA})",
                    raw.schema
                ),
            });
        }
        if raw.kind != REGISTRY_KIND {
            return Err(IndexHttpError::InvalidConfig {
                base_url: base.to_string(),
                message: format!(
                    "unsupported kind {:?} (expected {REGISTRY_KIND:?})",
                    raw.kind
                ),
            });
        }
        // Trimmed first, so that what is checked is what is fetched.
        // Slashes alone leave nothing, which the check refuses.
        // Outside Verus, which has no model of `trim_end_matches`: it is
        // assumed to remove the trailing slashes and nothing else, and
        // `open_reads_a_packages_directory_written_with_a_trailing_slash`
        // and `slashes_alone_name_no_packages_directory` cover it.
        let packages_base = validate_subdir(base, "packages", raw.packages.trim_end_matches('/'))?;
        validate_subdir(base, "archives", &raw.archives)?;
        if let Some(api) = raw.api.as_deref()
            && let Some(message) = api_url_error(api)
        {
            return Err(IndexHttpError::InvalidConfig {
                base_url: base.to_string(),
                message,
            });
        }
        // The archives a fresh resolution builds come from `dl`, so it
        // is held to the index URL's rules, and names a directory: no
        // query or fragment.  Cleartext is for an index that is itself
        // cleartext, so loopback: an `https` index must not aim
        // cleartext requests at services on the user's machine.
        let dl = raw
            .dl
            .as_deref()
            .map(|dl| match parse_base_url(dl) {
                Ok(url) if url.query().is_some() || url.fragment().is_some() => {
                    Err("URL must not carry a query or a fragment".to_owned())
                }
                Ok(url) if url.scheme() != "https" && base.scheme() == "https" => {
                    Err("an `https` index needs an `https` URL".to_owned())
                }
                Ok(url) => Ok(url),
                Err(IndexHttpError::InvalidUrl { message, .. }) => Err(message),
                Err(other) => Err(other.to_string()),
            })
            .transpose()
            .map_err(|message| IndexHttpError::InvalidConfig {
                base_url: base.to_string(),
                message: format!("`dl` is not a usable URL: {message}"),
            })?;
        Ok(Self {
            packages_base,
            archives: raw.archives,
            auth_required: raw.auth_required.unwrap_or(false),
            api: raw.api,
            dl,
        })
    }
}

/// Validate a registry-declared subdirectory (`packages` / `archives`)
/// and return its URL, with a trailing `/`.
///
/// `relative_subdir_is_safe` is a *filesystem* predicate, and this value
/// becomes a URL: `Path::new("https://evil.example/pkgs")` is all-`Normal`
/// components, but `Url::join` resolves it as an absolute reference and
/// replaces scheme and host - which would defeat the origin pinning that
/// disabling redirects and `resolve_source_url`'s same-origin rule exist to
/// enforce.  So the second gate is on the URL the join actually produces.
///
/// `%`, `\`, `?`, and `#` are rejected outright because the two gates
/// disagree about all four: `Path` treats them as ordinary characters (`\`
/// off Windows), while the URL parser reads `%2e%2e` as `..`, `\` as a
/// separator, and `?` / `#` as the starts of a query and a fragment, and
/// a server may decode `%2f` as `/` after the path-prefix test passed it
/// encoded.  A registry subdirectory has no use for any of them, and
/// rejecting them keeps the check meaning the same thing on every host -
/// `..\..\evil` is otherwise a filesystem traversal on Windows and an
/// opaque name everywhere else, and `pkgs?x=1` moves the appended `/`
/// into the query, so every later join silently drops the subdirectory
/// while still passing the same-origin and path-prefix tests below.
///
/// What the gates then guarantee is: same origin as the index URL, no
/// userinfo, and a path at or below the index URL's path.
fn validate_subdir(base: &url::Url, field: &str, value: &str) -> Result<url::Url, IndexHttpError> {
    let invalid = |message: String| IndexHttpError::InvalidConfig {
        base_url: base.to_string(),
        message,
    };
    if !relative_subdir_is_safe(value) || value.contains(['%', '\\', '?', '#']) {
        return Err(invalid(format!(
            "{field} must be a relative subdirectory, not {:?}",
            redact_userinfo(value)
        )));
    }
    let joined = base
        .join(&format!("{value}/"))
        .map_err(|err| invalid(format!("{field} produces an invalid URL: {err}")))?;
    if !same_origin(base, &joined)
        || !joined.username().is_empty()
        || joined.password().is_some()
        || !joined.path().starts_with(base.path())
    {
        return Err(invalid(format!(
            "{field} must resolve under the index URL, not {:?}",
            redact_userinfo(value)
        )));
    }
    Ok(joined)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    fn package_url(s: &str) -> url::Url {
        url::Url::parse(s).unwrap()
    }

    #[test]
    fn parse_base_url_normalizes_trailing_slash() {
        let with = parse_base_url("http://localhost:8080/registry/").unwrap();
        let without = parse_base_url("http://localhost:8080/registry").unwrap();
        assert_eq!(with.as_str(), without.as_str());
        assert!(with.as_str().ends_with('/'));
    }

    #[test]
    fn parse_base_url_rejects_unsupported_scheme() {
        let err = parse_base_url("file:///tmp").unwrap_err();
        match err {
            IndexHttpError::InvalidUrl { message, .. } => {
                assert!(message.contains("file"));
            }
            other => panic!("expected InvalidUrl, got {other:?}"),
        }
    }

    #[test]
    fn parse_base_url_refuses_plain_http_beyond_loopback() {
        for remote in [
            "http://registry.example.com/index/",
            "http://10.0.0.1/",
            "http://localhost.example.com/",
        ] {
            let err = parse_base_url(remote).unwrap_err();
            assert_matches!(
                &err,
                IndexHttpError::InvalidUrl { message, .. } if message.contains("loopback"),
                "{remote}: {err:?}"
            );
        }
        for local in [
            "http://localhost:8080/",
            "http://127.0.0.1:1/",
            "http://127.5.6.7/",
            "http://[::1]/",
            "https://registry.example.com/",
        ] {
            parse_base_url(local).unwrap();
        }
    }

    #[test]
    fn parse_base_url_rejects_garbage() {
        let err = parse_base_url("not a url").unwrap_err();
        assert_matches!(err, IndexHttpError::InvalidUrl { .. });
        let err = parse_base_url("https://user:pw@not a host").unwrap_err();
        assert!(!err.to_string().contains("user:pw"), "{err}");
    }

    #[test]
    fn parse_base_url_rejects_credentials_in_url() {
        let err = parse_base_url("https://user:sesame@example.com/index/").unwrap_err();
        match err {
            IndexHttpError::InvalidUrl { url, message } => {
                assert!(
                    !url.contains("sesame") && !message.contains("sesame"),
                    "credentials must be redacted; url={url:?}, message={message:?}"
                );
                assert!(
                    message.contains("credentials") || message.contains("userinfo"),
                    "error message should mention credentials, got {message:?}"
                );
            }
            other => panic!("expected InvalidUrl, got {other:?}"),
        }
    }

    #[test]
    fn resolve_source_url_handles_relative_dot_dot() {
        let pkg = package_url("http://localhost:8080/registry/packages/fmt.json");
        let resolved = resolve_source_url(&pkg, None, "../archives/fmt/fmt-10.2.1.zip").unwrap();
        assert_eq!(
            resolved,
            "http://localhost:8080/registry/archives/fmt/fmt-10.2.1.zip"
        );
    }

    /// A scoped package's metadata document sits one directory deeper
    /// (`packages/<scope>/<name>.json`), so its canonical source path
    /// climbs two levels; the RFC 3986 join must land on the same
    /// registry root as the bare-name form.
    #[test]
    fn resolve_source_url_handles_the_scoped_extra_depth() {
        let pkg = package_url("http://localhost:8080/registry/packages/fmtlib/fmt.json");
        let resolved = resolve_source_url(
            &pkg,
            None,
            "../../archives/fmtlib/fmt/fmtlib-fmt-10.2.1.zip",
        )
        .unwrap();
        assert_eq!(
            resolved,
            "http://localhost:8080/registry/archives/fmtlib/fmt/fmtlib-fmt-10.2.1.zip"
        );
    }

    #[test]
    fn resolve_source_url_accepts_same_origin_absolute_url() {
        let pkg = package_url("http://localhost:8080/registry/packages/fmt.json");
        let absolute = "http://localhost:8080/registry/archives/fmt/fmt-10.2.1.zip";
        let resolved = resolve_source_url(&pkg, None, absolute).unwrap();
        assert_eq!(resolved, absolute);
    }

    /// The same-origin and scheme gates hold unchanged from a scoped
    /// metadata URL: the extra path depth plays no part in origin
    /// comparison.
    #[test]
    fn resolve_source_url_rejects_cross_origin_from_a_scoped_document() {
        let pkg = package_url("https://registry.example.com/registry/packages/fmtlib/fmt.json");
        for raw in [
            "http://127.0.0.1/archives/fmtlib/fmt/fmtlib-fmt-1.0.0.zip",
            "//evil.example.net/archives/fmtlib/fmt/fmtlib-fmt-1.0.0.zip",
        ] {
            let err = resolve_source_url(&pkg, None, raw).unwrap_err();
            let message = err.to_string();
            assert!(
                message.contains("same origin"),
                "{raw}: expected same-origin rejection, got {message:?}"
            );
        }
    }

    /// Host, scheme and port make the origin, and the default port is
    /// the same written out.
    #[test]
    fn resolve_source_url_rejects_cross_origin_absolute_url() {
        let pkg = package_url("https://registry.example.com/registry/packages/fmt.json");
        for origin in [
            "http://127.0.0.1",
            "http://registry.example.com",
            "http://registry.example.com:443",
            "https://registry.example.com:80",
        ] {
            let source = format!("{origin}/archives/fmt.zip");
            let message = resolve_source_url(&pkg, None, &source)
                .unwrap_err()
                .to_string();
            assert!(
                message.contains(&format!(
                    "source URL `{source}` must have the same origin as package metadata URL \
                     `https://registry.example.com/registry/packages/fmt.json`"
                )),
                "{message}"
            );
        }
        assert_eq!(
            resolve_source_url(&pkg, None, "https://registry.example.com:443/a.zip").unwrap(),
            "https://registry.example.com/a.zip"
        );
    }

    #[test]
    fn resolve_source_url_rejects_a_scheme_other_than_http() {
        let pkg = package_url("https://registry.example.com/registry/packages/fmt.json");
        for (raw, scheme) in [
            ("ftp://registry.example.com/fmt.zip", "ftp"),
            ("file:///archives/fmt.zip", "file"),
        ] {
            let message = resolve_source_url(&pkg, None, raw).unwrap_err().to_string();
            assert!(message.contains("unsupported scheme"), "{message}");
            assert!(message.contains(scheme), "{message}");
        }
    }

    #[test]
    fn resolve_source_url_rejects_scheme_relative_cross_origin_url() {
        let pkg = package_url("https://registry.example.com/registry/packages/fmt.json");
        let err =
            resolve_source_url(&pkg, None, "//evil.example.net/archives/fmt.zip").unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("same origin"),
            "expected same-origin rejection, got {message:?}"
        );
    }

    #[test]
    fn resolve_source_url_rejects_userinfo_in_absolute_url() {
        let pkg = package_url("https://registry.example.com/registry/packages/fmt.json");
        let err = resolve_source_url(
            &pkg,
            None,
            "https://user:pw@registry.example.com/registry/archives/fmt.zip",
        )
        .unwrap_err();
        let message = err.to_string();
        assert!(
            !message.contains("user:pw"),
            "credentials must be redacted from error, got {message:?}"
        );
        assert!(
            message.contains("credentials") || message.contains("userinfo"),
            "expected credentials rejection, got {message:?}"
        );
    }

    #[test]
    fn resolve_source_url_rejects_garbage_absolute_url() {
        let pkg = package_url("http://localhost/registry/packages/fmt.json");
        let err = resolve_source_url(&pkg, None, "https://[::not::a::url::").unwrap_err();
        assert_matches!(err, IndexHttpError::InvalidMetadata { .. });
    }

    #[test]
    fn resolve_source_url_redacts_userinfo_when_resolution_fails() {
        let pkg = package_url("https://registry.example.com/registry/packages/fmt.json");
        let err = resolve_source_url(&pkg, None, "https://user:pw@[::not::a::url::").unwrap_err();
        let message = err.to_string();
        assert!(
            !message.contains("user:pw"),
            "credentials must be redacted from error, got {message:?}"
        );
        assert!(message.contains(&format!("against {pkg}: ")), "{message}");
    }

    #[test]
    fn validate_subdir_rejects_traversal() {
        let base = url::Url::parse("http://localhost/").unwrap();
        let err = validate_subdir(&base, "packages", "../escape").unwrap_err();
        assert_matches!(err, IndexHttpError::InvalidConfig { .. });
    }

    #[test]
    fn validate_subdir_rejects_values_that_leave_the_index_url() {
        let base = url::Url::parse("https://registry.example.com/registry/").unwrap();
        // Absolute references: `Url::join` replaces scheme and host, so
        // these move every metadata fetch off the configured origin.
        for value in [
            "https://evil.example/pkgs",
            "http:evil.example",
            "http://registry.example.com:443/registry/pkgs",
            "https://registry.example.com:8443/registry/pkgs",
            "https://user:pw@registry.example.com/registry/pkgs",
        ] {
            assert_matches!(
                validate_subdir(&base, "packages", value),
                Err(IndexHttpError::InvalidConfig { .. }),
                "accepted {value:?}"
            );
        }
        // Both fields route through the one guard.
        assert_matches!(
            validate_subdir(&base, "archives", "https://evil.example/a"),
            Err(IndexHttpError::InvalidConfig { .. })
        );
        // Credentials never reach the error text, from either gate: the
        // scheme-relative form is rejected by the first one.
        for value in [
            "https://user:pw@registry.example.com/x",
            "//user:pw@evil.example/x",
        ] {
            let err = validate_subdir(&base, "packages", value)
                .unwrap_err()
                .to_string();
            assert!(!err.contains("user:pw"), "leaked credentials: {err}");
        }

        for value in ["packages", "a/b", "./packages"] {
            assert!(
                validate_subdir(&base, "packages", value).is_ok(),
                "rejected {value:?}"
            );
        }
    }

    #[test]
    fn validate_subdir_rejects_escapes_the_url_parser_reads_and_path_does_not() {
        // These must be rejected identically on every host, and at a root
        // index path as well as a nested one - `starts_with` alone cannot
        // do it, since `%2f` stays encoded in `joined.path()` and so keeps
        // matching the prefix while a %2F-decoding server climbs above it.
        for base in [
            "https://registry.example.com/",
            "https://cdn.example.com/tenant-a/",
        ] {
            let base = url::Url::parse(base).unwrap();
            for value in [
                "%2e%2e/evil",
                r"..\..\evil",
                "..%2f..%2ftenant-b%2fpackages",
                // Not an escape but the same disagreement: `Path` sees one
                // ordinary component, the URL parser ends the path before
                // it - so the joined base keeps the index origin and path
                // prefix while every `<name>.json` join below it silently
                // loses the subdirectory.
                "packages?x=1",
                "packages#x",
            ] {
                assert_matches!(
                    validate_subdir(&base, "packages", value),
                    Err(IndexHttpError::InvalidConfig { .. }),
                    "accepted {value:?} against {base}"
                );
            }
        }
    }

    #[test]
    fn validate_subdir_allows_a_same_host_absolute_url_only_under_the_index_path() {
        let base = url::Url::parse("https://registry.example.com/registry/").unwrap();
        assert!(
            validate_subdir(
                &base,
                "packages",
                "https://registry.example.com/registry/pkgs"
            )
            .is_ok()
        );
        assert_matches!(
            validate_subdir(&base, "packages", "https://registry.example.com/pkgs"),
            Err(IndexHttpError::InvalidConfig { .. })
        );
    }

    // -----------------------------------------------------------------
    // registry config fields (`auth-required` / `api`)
    // -----------------------------------------------------------------

    /// Parse a `config.json` body holding the four base fields plus
    /// the given extra JSON fields.
    fn raw_config(extra: &str) -> RawRegistryConfig {
        serde_json::from_str(&format!(
            r#"{{
                "schema": 2,
                "kind": "file-registry",
                "packages": "packages",
                "archives": "archives"{extra}
            }}"#
        ))
        .unwrap()
    }

    fn example_base() -> url::Url {
        url::Url::parse("https://registry.example.com/").unwrap()
    }

    /// The download mapping of a registry at `index` declaring `dl`.
    fn download(index: &str, dl: &str) -> Download {
        let base = parse_base_url(index).unwrap();
        let config =
            HttpIndexConfig::from_raw(raw_config(&format!(r#", "dl": "{dl}""#)), &base).unwrap();
        Download::new(&base, &config.archives, config.dl.unwrap()).unwrap()
    }

    #[test]
    fn dl_only_replaces_the_exact_index_prefix() {
        let base = package_url("https://index.example.com/repo//");
        let mut raw = raw_config(r#", "dl": "https://static.example.com/root/""#);
        raw.archives = base.to_string();
        let config = HttpIndexConfig::from_raw(raw, &base).unwrap();
        let dl = Download::new(&base, &config.archives, config.dl.unwrap()).unwrap();
        let pkg = base.join("packages/fmt.json").unwrap();
        assert_eq!(
            resolve_source_url(&pkg, Some(&dl), "/repo//a").unwrap(),
            "https://static.example.com/root/a"
        );
        for path in ["/repo/a", "/repo/ab"] {
            assert_matches!(
                resolve_source_url(&pkg, Some(&dl), path),
                Err(IndexHttpError::InvalidMetadata { .. })
            );
        }
    }

    /// `dl` names the root the `archives` directory hangs from: the
    /// directory is appended once, below any path `dl` carries, and a
    /// path prefix of the index URL is left behind.
    #[test]
    fn dl_serves_the_archives_directory_from_another_origin() {
        for (index, document, source, dl, expected) in [
            (
                "https://index.example.com",
                "https://index.example.com/packages/fmtlib/fmt.json",
                "../../archives/fmtlib/fmt/fmtlib-fmt-10.2.1.zip",
                "https://static.example.com",
                "https://static.example.com/archives/fmtlib/fmt/fmtlib-fmt-10.2.1.zip",
            ),
            (
                "https://index.example.com",
                "https://index.example.com/packages/fmtlib/fmt.json",
                "../../archives/fmtlib/fmt/fmtlib-fmt-10.2.1.zip",
                "https://static.example.com/mirror/",
                "https://static.example.com/mirror/archives/fmtlib/fmt/fmtlib-fmt-10.2.1.zip",
            ),
            (
                "https://example.com/registry",
                "https://example.com/registry/packages/fmt.json",
                "../archives/fmt/fmt-10.2.1.zip",
                "https://static.example.com",
                "https://static.example.com/archives/fmt/fmt-10.2.1.zip",
            ),
        ] {
            let resolved =
                resolve_source_url(&package_url(document), Some(&download(index, dl)), source)
                    .unwrap();
            assert_eq!(resolved, expected);
        }
    }

    #[test]
    fn dl_accepts_a_one_character_file_below_the_directory() {
        let pkg = package_url("https://index.example.com/packages/fmt.json");
        let dl = download("https://index.example.com", "https://static.example.com");
        assert_eq!(
            resolve_source_url(&pkg, Some(&dl), "../archives/a").unwrap(),
            "https://static.example.com/archives/a"
        );
    }

    /// `"archives": "archives/"` names the same directory.
    #[test]
    fn dl_serves_an_archives_directory_written_with_a_trailing_slash() {
        let base = parse_base_url("https://index.example.com").unwrap();
        let dl = parse_base_url("https://static.example.com").unwrap();
        let resolved = resolve_source_url(
            &package_url("https://index.example.com/packages/fmtlib/fmt.json"),
            Some(&Download::new(&base, "archives/", dl).unwrap()),
            "../../archives/fmtlib/fmt/fmtlib-fmt-10.2.1.zip",
        )
        .unwrap();
        assert_eq!(
            resolved,
            "https://static.example.com/archives/fmtlib/fmt/fmtlib-fmt-10.2.1.zip"
        );
    }

    /// Only a file under the archives directory moves to `dl`.
    #[test]
    fn dl_requires_a_file_in_the_archives_directory() {
        let pkg = package_url("https://index.example.com/packages/fmtlib/fmt.json");
        let download = download("https://index.example.com", "https://static.example.com");
        for source in [
            "../../config.json",
            "../../archives",
            "../../archives/",
            "../../archives/fmtlib/fmt/",
            "../../archives/fmtlib/fmt/..",
            "../../archives-other/a.zip",
            "../../archives/../packages/fmtlib/fmt.json",
            "../../archives/a.zip?x=1",
            "../../archives/a.zip#top",
        ] {
            let err = resolve_source_url(&pkg, Some(&download), source).unwrap_err();
            assert!(
                err.to_string().contains("`archives` directory"),
                "{source}: {err}"
            );
        }
    }

    /// `dl` chooses where the archives come from, so it is held to
    /// the index URL's rules, and a refusal never echoes a credential.
    #[test]
    fn dl_is_held_to_the_index_url_rules() {
        for (dl, expected) in [
            ("http://static.example.com", "loopback"),
            ("ftp://static.example.com", "unsupported URL scheme"),
            ("https://user:pw@static.example.com", "credentials"),
            ("https://static.example.com/?x=1", "query"),
            ("https://static.example.com/#top", "fragment"),
            (
                "http://127.0.0.1:8000",
                "an `https` index needs an `https` URL",
            ),
            ("static.example.com", "`dl` is not a usable URL"),
        ] {
            let raw = raw_config(&format!(r#", "dl": "{dl}""#));
            let err = HttpIndexConfig::from_raw(raw, &example_base()).unwrap_err();
            let message = err.to_string();
            assert!(message.contains(expected), "{dl}: {message}");
            assert!(!message.contains("user:pw"), "{message}");
        }
    }

    #[test]
    fn config_without_registry_auth_fields_parses() {
        let config = HttpIndexConfig::from_raw(raw_config(""), &example_base()).unwrap();
        assert!(!config.auth_required);
        assert_eq!(config.api, None);
    }

    /// The hosted-registry fields are ordinary config: `auth-required`
    /// and `api` parse without any experimental flag.
    #[test]
    fn auth_required_and_api_fields_parse() {
        let config = HttpIndexConfig::from_raw(
            raw_config(r#", "auth-required": true, "api": "https://registry.cabinpkg.com""#),
            &example_base(),
        )
        .unwrap();
        assert!(config.auth_required);
        assert_eq!(config.api.as_deref(), Some("https://registry.cabinpkg.com"));

        let explicit_false =
            HttpIndexConfig::from_raw(raw_config(r#", "auth-required": false"#), &example_base())
                .unwrap();
        assert!(!explicit_false.auth_required);
    }

    #[test]
    fn invalid_api_url_is_rejected() {
        for (api, expected) in [
            (r#""ftp://registry.example.com""#, "unsupported URL scheme"),
            (r#""https://user:pw@example.com""#, "userinfo"),
            (r#""registry.example.com""#, "absolute"),
        ] {
            let err = HttpIndexConfig::from_raw(
                raw_config(&format!(r#", "api": {api}"#)),
                &example_base(),
            )
            .unwrap_err();
            match err {
                IndexHttpError::InvalidConfig { message, .. } => {
                    assert!(message.contains(expected), "{api}: {message}");
                    assert!(
                        !message.contains("user:pw"),
                        "credentials must not leak: {message}"
                    );
                }
                other => panic!("expected InvalidConfig for {api}, got {other:?}"),
            }
        }
    }

    /// An explicit `null` is not a valid value for `auth-required` /
    /// `api`: it is rejected as a type error rather than silently
    /// reading as absent.
    #[test]
    fn null_registry_auth_field_is_rejected() {
        for field in ["auth-required", "api"] {
            let body = format!(
                r#"{{
                    "schema": 2,
                    "kind": "file-registry",
                    "packages": "packages",
                    "archives": "archives",
                    "{field}": null
                }}"#
            );
            assert!(
                serde_json::from_str::<RawRegistryConfig>(&body).is_err(),
                "{field}"
            );
        }
    }

    /// `deny_unknown_fields` still holds around the two recognized
    /// registry-auth fields.
    #[test]
    fn unknown_config_field_is_still_rejected() {
        assert!(
            serde_json::from_str::<RawRegistryConfig>(
                r#"{
                "schema": 2,
                "kind": "file-registry",
                "packages": "packages",
                "archives": "archives",
                "auth": true
            }"#
            )
            .is_err()
        );
    }

    #[test]
    fn another_schema_and_another_kind_are_each_rejected() {
        let error = |raw| {
            HttpIndexConfig::from_raw(raw, &example_base())
                .unwrap_err()
                .to_string()
        };
        let mut raw = raw_config("");
        raw.schema = 3;
        let message = error(raw);
        assert!(message.contains("schema"), "{message}");
        assert!(message.contains('3'), "{message}");
        let mut raw = raw_config("");
        raw.kind = "git".to_owned();
        let message = error(raw);
        assert!(message.contains("kind"), "{message}");
        assert!(message.contains("git"), "{message}");
    }

    /// Schema 1 named the directory field `artifacts`; it has no alias.
    #[test]
    fn schema_1_config_is_rejected() {
        let err = serde_json::from_str::<RawRegistryConfig>(
            r#"{"schema":1,"kind":"file-registry","packages":"packages","artifacts":"artifacts"}"#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("`artifacts`"), "{err}");
    }

    // HTTP URL boundary path-safety.

    #[test]
    fn ensure_path_safe_rejects_traversal() {
        let err = ensure_path_safe("../evil").unwrap_err();
        match err {
            IndexHttpError::UnsafePackageName { name } => assert_eq!(name, "../evil"),
            other => panic!("expected UnsafePackageName, got {other:?}"),
        }
    }

    /// A scoped name is vetted per component: the single `/` is the
    /// segment separator, but every shape that would smuggle an
    /// empty, traversal, or third segment into the URL builder is
    /// rejected.
    #[test]
    fn ensure_path_safe_rejects_malformed_scoped_shapes() {
        for raw in [
            "a//b",
            "/a",
            "a/",
            "a/b/c",
            "../evil/x",
            "x/../y",
            "fmtlib/.hidden",
            "/",
        ] {
            let err = ensure_path_safe(raw).unwrap_err();
            assert_matches!(
                err,
                IndexHttpError::UnsafePackageName { .. },
                "{raw:?} should produce UnsafePackageName, got {err:?}"
            );
        }
    }

    #[test]
    fn ensure_path_safe_rejects_leading_dot() {
        let err = ensure_path_safe(".hidden").unwrap_err();
        assert_matches!(err, IndexHttpError::UnsafePackageName { .. });
    }

    /// A leading `-` is rejected so the name cannot be parsed as
    /// a flag by any argv-driven tool the planner threads it into
    /// (`pkg-config`, the linker, `clap` short-option splitting).
    /// The check lives in `cabin-core::is_path_safe_name`,
    /// so this is the boundary regression test that pins the
    /// behavior at the sparse-HTTP fetch entry too.
    #[test]
    fn ensure_path_safe_rejects_leading_dash() {
        for raw in ["-foo", "--list-all", "-Lfoo"] {
            let err = ensure_path_safe(raw).unwrap_err();
            assert_matches!(
                err,
                IndexHttpError::UnsafePackageName { .. },
                "{raw:?} should produce UnsafePackageName, got {err:?}"
            );
        }
    }

    #[test]
    fn ensure_path_safe_rejects_drive_prefix() {
        let err = ensure_path_safe("C:foo").unwrap_err();
        assert_matches!(err, IndexHttpError::UnsafePackageName { .. });
    }

    #[test]
    fn ensure_path_safe_accepts_simple_name() {
        ensure_path_safe("fmt").unwrap();
        ensure_path_safe("rust_core").unwrap();
        ensure_path_safe("foo-bar-baz").unwrap();
        // `..` substrings inside an otherwise safe name are
        // accepted because no path resolver interprets them as a
        // parent reference.
        ensure_path_safe("foo..bar").unwrap();
    }

    #[test]
    fn ensure_path_safe_accepts_scoped_names() {
        ensure_path_safe("fmtlib/fmt").unwrap();
        ensure_path_safe("acme/rust_core").unwrap();
    }

    #[test]
    fn package_url_built_for_safe_name() {
        // Build a HttpIndex by hand so the test does not need a
        // running server.
        let base = url::Url::parse("http://localhost/registry/").unwrap();
        let packages_base = url::Url::parse("http://localhost/registry/packages/").unwrap();
        let idx = HttpIndex {
            base,
            packages_base,
            api: None,
            download: None,
            documents: Documents::Registry {
                client: HttpClient::new(),
                saved: None,
            },
            keep_documents: false,
        };
        let url = idx.package_url("fmt").unwrap();
        assert_eq!(url.as_str(), "http://localhost/registry/packages/fmt.json");
        // A scoped name nests the document under its scope directory,
        // mirroring the file-registry layout.
        let url = idx.package_url("fmtlib/fmt").unwrap();
        assert_eq!(
            url.as_str(),
            "http://localhost/registry/packages/fmtlib/fmt.json"
        );
    }

    /// Nothing is sent to an `api` over cleartext `http`, and the error
    /// blames the registry's setting without quoting it.
    #[test]
    fn search_refuses_a_cleartext_api() {
        let base = url::Url::parse("https://registry.invalid/").unwrap();
        let index = HttpIndex {
            packages_base: base.clone(),
            base,
            api: Some("http://api.invalid/\nforged".to_owned()),
            download: None,
            documents: Documents::Registry {
                client: HttpClient::new(),
                saved: None,
            },
            keep_documents: false,
        };
        let err = index.search(&HttpClient::new(), "fmt", 1).unwrap_err();
        assert_matches!(
            &err,
            IndexHttpError::InvalidConfig { message, .. } if message.contains("loopback")
        );
        assert!(!err.to_string().contains("forged"), "{err}");
    }

    // -----------------------------------------------------------------
    // URL-reserved characters in package names must be
    // rejected at the same boundary so they never reach
    // `Url::join`.
    // -----------------------------------------------------------------

    #[test]
    fn ensure_path_safe_rejects_url_reserved_chars() {
        for raw in [
            "foo?bar",   // `?` would split the path from a query string
            "foo#bar",   // `#` would start a fragment
            "foo%2Fbar", // pre-encoded `/` - must not bypass the gate
            "foo:bar",   // `:` confuses scheme detection
            "foo&bar",
            "foo=bar",
            "foo+bar",
            "foo@bar",
        ] {
            let err = ensure_path_safe(raw).unwrap_err();
            assert_matches!(
                err,
                IndexHttpError::UnsafePackageName { .. },
                "{raw:?} should produce UnsafePackageName, got {err:?}"
            );
        }
    }

    /// Tiny static registry server: serves `config.json` and one
    /// `packages/<name>.json`, or the given documents, so the sparse-HTTP
    /// read path can be exercised end to end without external network
    /// access.
    struct StaticRegistry {
        server: std::sync::Arc<tiny_http::Server>,
        thread: Option<std::thread::JoinHandle<()>>,
        url: String,
        requested: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        /// Paths of the requests that carried `Authorization`.
        credentialed: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl StaticRegistry {
        fn start(config: &'static str, package_name: &str, package: &'static str) -> Self {
            Self::start_at(config, &format!("/packages/{package_name}.json"), package)
        }

        fn start_at(config: &'static str, package_path: &str, package: &'static str) -> Self {
            Self::serving(|_| {
                vec![
                    ("/config.json".to_owned(), config.as_bytes().to_vec()),
                    (package_path.to_owned(), package.as_bytes().to_vec()),
                ]
            })
        }

        /// Serves each of the `documents` for the server's URL at its path.
        fn serving(documents: impl FnOnce(&str) -> Vec<(String, Vec<u8>)>) -> Self {
            let server = std::sync::Arc::new(
                tiny_http::Server::http("127.0.0.1:0").expect("bind tiny_http on loopback"),
            );
            let addr = server.server_addr().to_ip().expect("loopback addr");
            let url = format!("http://{addr}/");
            let server_for_thread = std::sync::Arc::clone(&server);
            let documents: std::collections::BTreeMap<_, _> = documents(&url).into_iter().collect();
            let requested = std::sync::Arc::<std::sync::Mutex<Vec<String>>>::default();
            let requested_in_thread = std::sync::Arc::clone(&requested);
            let credentialed = std::sync::Arc::<std::sync::Mutex<Vec<String>>>::default();
            let credentialed_in_thread = std::sync::Arc::clone(&credentialed);
            let thread = std::thread::spawn(move || {
                while let Ok(req) = server_for_thread.recv() {
                    let path = req.url().to_string();
                    if req.headers().iter().any(|h| h.field.equiv("Authorization")) {
                        credentialed_in_thread.lock().unwrap().push(path.clone());
                    }
                    // Before the answer, after which a test can look.
                    requested_in_thread.lock().unwrap().push(path.clone());
                    if let Some(body) = documents.get(&path) {
                        let _ = req.respond(tiny_http::Response::from_data(body.clone()));
                    } else {
                        let _ = req.respond(tiny_http::Response::empty(404));
                    }
                }
            });
            Self {
                server,
                thread: Some(thread),
                url,
                requested,
                credentialed,
            }
        }
    }

    impl Drop for StaticRegistry {
        fn drop(&mut self) {
            self.server.unblock();
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
    }

    /// The `standards` table survives a full sparse-HTTP fetch: the
    /// same typed per-target requirements and flags the file loader
    /// produces are reachable on the `IndexEntry` this crate returns.
    #[test]
    fn fetch_package_parses_standards_table() {
        use cabin_core::{CStandard, CxxStandard, Requirement};
        const CONFIG: &str = r#"{
            "schema": 2,
            "kind": "file-registry",
            "packages": "packages",
            "archives": "archives"
        }"#;
        const PACKAGE: &str = r#"{
            "schema": 1,
            "name": "mixed",
            "versions": {
                "1.0.0": {
                    "license": "MIT",
                    "dependencies": {},
                    "standards": {
                        "targets": {
                            "cxxlib": { "interface": { "c": "none", "c++": { "min": "c++17" } } },
                            "hdr": { "header-only": true, "interface": { "c++": { "min": "c++20" } } },
                            "clib": { "gnu-extensions": true, "interface": { "c": { "min": "c11" } } }
                        }
                    }
                }
            }
        }"#;
        let server = StaticRegistry::start(CONFIG, "mixed", PACKAGE);
        let index = HttpIndex::open(&server.url, HttpClient::new()).unwrap();
        let entry = index
            .fetch_package(&PackageName::new("mixed").unwrap())
            .unwrap();
        let (_, meta) = entry.versions.iter().next().expect("one version");

        let cxxlib = &meta.standards.targets["cxxlib"];
        assert_eq!(cxxlib.interface_c, Requirement::Forbidden);
        assert_eq!(cxxlib.interface_cxx, Requirement::Min(CxxStandard::Cxx17));
        assert!(meta.standards.targets["hdr"].header_only);
        assert_eq!(
            meta.standards.targets["hdr"].interface_cxx,
            Requirement::Min(CxxStandard::Cxx20)
        );
        assert_eq!(
            meta.standards.targets["clib"].gnu_extensions,
            cabin_core::GnuExtensions::On
        );
        assert_eq!(
            meta.standards.targets["clib"].interface_c,
            Requirement::Min(CStandard::C11)
        );
    }

    /// The `links` claim table survives a full sparse-HTTP fetch,
    /// like the file loader's typed view.
    #[test]
    fn fetch_package_parses_links_table() {
        const CONFIG: &str = r#"{
            "schema": 2,
            "kind": "file-registry",
            "packages": "packages",
            "archives": "archives"
        }"#;
        const PACKAGE: &str = r#"{
            "schema": 1,
            "name": "zlib",
            "versions": {
                "1.3.1": {
                    "license": "MIT",
                    "dependencies": {},
                    "standards": { "targets": { "z": {} } },
                    "links": { "z": "z" }
                }
            }
        }"#;
        let server = StaticRegistry::start(CONFIG, "zlib", PACKAGE);
        let index = HttpIndex::open(&server.url, HttpClient::new()).unwrap();
        let entry = index
            .fetch_package(&PackageName::new("zlib").unwrap())
            .unwrap();
        let (_, meta) = entry.versions.iter().next().expect("one version");
        assert_eq!(meta.links["z"], "z");
    }

    /// A hosted registry's `config.json` (carrying `auth-required`
    /// and `api`) opens through the plain `open` path: the fields are
    /// ordinary, non-experimental configuration.
    #[test]
    fn open_accepts_hosted_registry_config() {
        const CONFIG: &str = r#"{
            "schema": 2,
            "kind": "file-registry",
            "packages": "packages",
            "archives": "archives",
            "auth-required": true,
            "api": "https://registry.cabinpkg.com"
        }"#;
        const PACKAGE: &str = r#"{ "schema": 1, "name": "fmt", "versions": {} }"#;
        let server = StaticRegistry::start(CONFIG, "fmt", PACKAGE);
        let index = HttpIndex::open(&server.url, HttpClient::new()).unwrap();
        let entry = index
            .fetch_package(&PackageName::new("fmt").unwrap())
            .unwrap();
        assert!(entry.versions.is_empty());
        // The parsed `api` base survives onto the opened index so the
        // publish client can find the mutation origin.
        // The test index is loopback, so the accessor's loopback rule
        // would refuse this remote `api`; read the parsed field.
        assert_eq!(index.api.as_deref(), Some("https://registry.cabinpkg.com"));
    }

    /// `"packages": "packages/"` names the same directory.
    #[test]
    fn open_reads_a_packages_directory_written_with_a_trailing_slash() {
        const CONFIG: &str = r#"{
            "schema": 2,
            "kind": "file-registry",
            "packages": "packages/",
            "archives": "archives"
        }"#;
        const PACKAGE: &str = r#"{ "schema": 1, "name": "fmt", "versions": {} }"#;
        let server = StaticRegistry::start(CONFIG, "fmt", PACKAGE);
        let index = HttpIndex::open(&server.url, HttpClient::new()).unwrap();
        index
            .fetch_package(&PackageName::new("fmt").unwrap())
            .unwrap();
        assert_eq!(
            index.package_url("fmtlib/fmt").unwrap().as_str(),
            format!("{}packages/fmtlib/fmt.json", server.url)
        );
    }

    /// What the tests of whole registries below serve.
    const MINIMAL_CONFIG: &str =
        r#"{"schema":2,"kind":"file-registry","packages":"packages","archives":"archives"}"#;

    /// The error names the registry as it is asked, and no package is.
    #[test]
    fn a_config_that_is_not_json_ends_the_run() {
        let server =
            StaticRegistry::serving(|_| vec![("/base/config.json".to_owned(), b"{".to_vec())]);
        let base = format!("{}base", server.url);
        let err = HttpIndex::open(&base, HttpClient::new()).unwrap_err();
        assert_matches!(
            err,
            IndexHttpError::InvalidConfig { base_url, message }
                if base_url == format!("{base}/") && message.contains("config.json")
        );
        assert_eq!(*server.requested.lock().unwrap(), ["/base/config.json"]);
    }

    #[test]
    fn a_loaded_index_is_named_by_its_url() {
        let server = StaticRegistry::serving(|_| {
            let package = br#"{ "schema": 1, "name": "fmt", "versions": {} }"#;
            vec![
                ("/base/config.json".to_owned(), MINIMAL_CONFIG.into()),
                ("/base/packages/fmt.json".to_owned(), package.to_vec()),
            ]
        });
        let base = format!("{}base", server.url);
        let index = HttpIndex::open(&base, HttpClient::new()).unwrap();
        let fmt = PackageName::new("fmt").unwrap();
        for roots in [&[][..], std::slice::from_ref(&fmt)] {
            let loaded = index.load_package_index(roots, &BTreeSet::new()).unwrap();
            assert_eq!(loaded.root.as_os_str(), &*format!("{base}/"));
            assert!(loaded.packages.keys().eq(roots));
        }
        assert_eq!(
            *server.requested.lock().unwrap(),
            ["/base/config.json", "/base/packages/fmt.json"]
        );
    }

    /// The search goes to the API, but it is the index that a user names.
    #[test]
    fn an_unreadable_search_reply_names_the_index() {
        let server = StaticRegistry::serving(|url| {
            let config = MINIMAL_CONFIG.replace('}', &format!(r#","api":"{url}api"}}"#));
            let reply = "/api/api/v1/packages?q=fmt&limit=1";
            vec![
                ("/base/config.json".to_owned(), config.into()),
                (reply.to_owned(), b"<html>".to_vec()),
            ]
        });
        let base = format!("{}base/", server.url);
        let index = HttpIndex::open(&base, HttpClient::new()).unwrap();
        let err = index.search(&HttpClient::new(), "fmt", 1).unwrap_err();
        assert_matches!(
            err,
            IndexHttpError::InvalidSearchReply { origin, .. } if origin == base
        );
    }

    /// The error names the package that was asked for.
    #[test]
    fn a_package_document_that_is_not_the_package_is_rejected() {
        let other = br#"{ "schema": 1, "name": "other", "versions": {} }"#;
        let server = StaticRegistry::serving(|_| {
            vec![
                ("/config.json".to_owned(), MINIMAL_CONFIG.into()),
                ("/packages/bytes.json".to_owned(), b"\xff".to_vec()),
                ("/packages/page.json".to_owned(), b"<html>".to_vec()),
                ("/packages/fmt.json".to_owned(), other.to_vec()),
            ]
        });
        let index = HttpIndex::open(&server.url, HttpClient::new()).unwrap();
        for (package, reason) in [
            ("bytes", Some("UTF-8")),
            ("page", None),
            ("fmt", Some("other")),
        ] {
            let err = index
                .fetch_package(&PackageName::new(package).unwrap())
                .unwrap_err();
            let IndexHttpError::InvalidMetadata { name, message } = err else {
                panic!("expected InvalidMetadata, got {err:?}");
            };
            assert_eq!(name, package);
            if let Some(reason) = reason {
                assert!(message.contains(reason), "{message}");
            }
        }
    }

    #[test]
    fn an_entry_keeps_its_document_only_on_request() {
        const PACKAGE: &str = "{\n  \"schema\": 1, \"name\":\"fmt\",\"versions\": {} }\n\n";
        let cache = assert_fs::TempDir::new().unwrap();
        let fmt = PackageName::new("fmt").unwrap();
        let server = StaticRegistry::start(MINIMAL_CONFIG, "fmt", PACKAGE);
        let client = HttpClient::new;
        for index in [
            HttpIndex::open(&server.url, client()).unwrap(),
            HttpIndex::open_saving(&server.url, client(), cache.path()).unwrap(),
            HttpIndex::open_saved(&server.url, cache.path()).unwrap(),
        ] {
            assert_eq!(index.fetch_package(&fmt).unwrap().document, None);
            assert_eq!(index.save_failure(), None);
            let keeping = index.keep_documents(true);
            let entry = keeping.fetch_package(&fmt).unwrap();
            assert_eq!(entry.document.as_deref(), Some(PACKAGE));
            let entry = keeping.keep_documents(false).fetch_package(&fmt).unwrap();
            assert_eq!(entry.document, None);
        }
    }

    #[test]
    fn slashes_alone_name_no_packages_directory() {
        for value in ["/", "//"] {
            let mut raw = raw_config("");
            raw.packages = value.to_owned();
            assert_matches!(
                HttpIndexConfig::from_raw(raw, &example_base()),
                Err(IndexHttpError::InvalidConfig { .. }),
                "accepted {value:?}"
            );
        }
    }

    /// What is missing is the registry's configuration, not a package.
    #[test]
    fn open_reports_a_missing_config_json() {
        let server = StaticRegistry::start("{}", "fmt", "{}");
        let url = format!("{}nowhere/", server.url);
        let err = HttpIndex::open(&url, HttpClient::new()).unwrap_err();
        assert_eq!(
            err.to_string(),
            "`config.json` was not found in the HTTP index"
        );
    }

    /// A registry without an `api` field opens with `api() == None`;
    /// the publish client turns that into its own clear error.
    #[test]
    fn open_without_api_field_reports_none() {
        const CONFIG: &str = r#"{
            "schema": 2,
            "kind": "file-registry",
            "packages": "packages",
            "archives": "archives"
        }"#;
        const PACKAGE: &str = r#"{ "schema": 1, "name": "fmt", "versions": {} }"#;
        let server = StaticRegistry::start(CONFIG, "fmt", PACKAGE);
        let index = HttpIndex::open(&server.url, HttpClient::new()).unwrap();
        assert_eq!(index.api().unwrap(), None);
    }

    /// A loopback index may only name a loopback API; reads of it
    /// still work.
    #[test]
    fn loopback_index_may_only_name_a_loopback_api() {
        const REMOTE: &str = r#"{ "schema": 2, "kind": "file-registry",
            "packages": "packages", "archives": "archives",
            "api": "https://attacker.example" }"#;
        const LOCAL: &str = r#"{ "schema": 2, "kind": "file-registry",
            "packages": "packages", "archives": "archives",
            "api": "http://127.0.0.1:9" }"#;
        const PACKAGE: &str = r#"{ "schema": 1, "name": "fmt", "versions": {} }"#;
        let server = StaticRegistry::start(REMOTE, "fmt", PACKAGE);
        let index = HttpIndex::open(&server.url, HttpClient::new()).unwrap();
        assert!(matches!(
            index.api(),
            Err(IndexHttpError::LoopbackIndexRemoteApi { .. })
        ));
        index
            .fetch_package(&PackageName::new("fmt").unwrap())
            .unwrap();

        let server = StaticRegistry::start(LOCAL, "fmt", PACKAGE);
        let index = HttpIndex::open(&server.url, HttpClient::new()).unwrap();
        assert_eq!(index.api().unwrap(), Some("http://127.0.0.1:9"));
    }

    /// A yanked release's dependencies are not prefetched: the
    /// resolver selects such a version only when the lockfile pins it,
    /// and requests its dependencies then, so its (possibly dead)
    /// edges must not 404 the walk.
    #[test]
    fn load_package_index_skips_dependencies_of_yanked_versions() {
        const CONFIG: &str = r#"{
            "schema": 2,
            "kind": "file-registry",
            "packages": "packages",
            "archives": "archives"
        }"#;
        // 1.0.0 is yanked and references `ghost`, which the registry
        // does not serve; 1.1.0 is the live version.
        const PACKAGE: &str = r#"{
            "schema": 1,
            "name": "fmt",
            "versions": {
                "1.0.0": { "license": "MIT", "dependencies": { "ghost": "^1" }, "yanked": true },
                "1.1.0": { "license": "MIT", "dependencies": {} }
            }
        }"#;
        let server = StaticRegistry::start(CONFIG, "fmt", PACKAGE);
        let index = HttpIndex::open(&server.url, HttpClient::new()).unwrap();
        let loaded = index
            .load_package_index(&[PackageName::new("fmt").unwrap()], &BTreeSet::new())
            .expect("the yanked version's dead dependency must not fail the walk");
        assert!(
            loaded
                .packages
                .contains_key(&PackageName::new("fmt").unwrap())
        );
        assert!(
            !loaded
                .packages
                .contains_key(&PackageName::new("ghost").unwrap()),
            "yanked-only dependencies must not be prefetched"
        );
    }

    /// A 404 records the name as a package without versions instead of
    /// failing the walk, and a `known` name is never fetched.
    #[test]
    fn load_package_index_records_missing_packages_and_skips_known_ones() {
        const CONFIG: &str = r#"{
            "schema": 2,
            "kind": "file-registry",
            "packages": "packages",
            "archives": "archives"
        }"#;
        const PACKAGE: &str = r#"{
            "schema": 1,
            "name": "fmt",
            "versions": { "1.0.0": { "license": "MIT", "dependencies": { "ghost": "^1" } } }
        }"#;
        let server = StaticRegistry::start(CONFIG, "fmt", PACKAGE);
        let index = HttpIndex::open(&server.url, HttpClient::new()).unwrap();
        let fmt = PackageName::new("fmt").unwrap();
        let ghost = PackageName::new("ghost").unwrap();
        let loaded = index
            .load_package_index(std::slice::from_ref(&fmt), &BTreeSet::new())
            .unwrap();
        assert!(loaded.packages[&ghost].versions.is_empty());

        let loaded = index
            .load_package_index(&[fmt, ghost.clone()], &BTreeSet::from([ghost.clone()]))
            .unwrap();
        assert!(!loaded.packages.contains_key(&ghost));
    }

    #[test]
    fn an_unsupported_schema_names_the_document() {
        const CONFIG: &str =
            r#"{"schema":2,"kind":"file-registry","packages":"packages","archives":"archives"}"#;
        const PACKAGE: &str = r#"{ "schema": 3, "name": "fmt", "versions": {} }"#;
        let server = StaticRegistry::start(CONFIG, "fmt", PACKAGE);
        let index = HttpIndex::open(&server.url, HttpClient::new()).unwrap();
        let err = index
            .fetch_package(&PackageName::new("fmt").unwrap())
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "index entry {}packages/fmt.json uses unsupported schema version 3; \
                 only schemas 1 and 2 are supported",
                server.url
            )
        );
    }

    /// A run without the network reads what the last run with it saw: a
    /// document, and that a package was missing.  What was never read, or
    /// is damaged, is an error for a run that asks for it, and never a
    /// missing package.
    #[test]
    fn a_saved_index_replays_the_last_online_read() {
        const CONFIG: &str = r#"{"schema":2,"kind":"file-registry","packages":"p","archives":"a"}"#;
        const PACKAGE: &str = r#"{
            "schema": 1,
            "name": "fmt",
            "versions": { "1.0.0": { "license": "MIT", "dependencies": { "ghost": "^1" } } }
        }"#;
        let cache = assert_fs::TempDir::new().unwrap();
        let name = |name: &str| PackageName::new(name).unwrap();
        let load = |index: &HttpIndex, root: &str| {
            index.load_package_index(&[name(root)], &BTreeSet::new())
        };
        let server = StaticRegistry::start_at(CONFIG, "/p/fmt.json", PACKAGE);
        let url = server.url.clone();
        let not_saved = |result, wanted: &str| {
            assert_matches!(
                result,
                Err(IndexHttpError::NotSaved { url: index, document })
                    if index == url && document == wanted
            );
        };
        not_saved(
            HttpIndex::open_saved(&url, cache.path()).map(drop),
            "config.json",
        );
        let online = HttpIndex::open_saving(&url, HttpClient::new(), cache.path()).unwrap();
        let read = load(&online, "fmt").unwrap();
        drop(server);

        let offline = HttpIndex::open_saved(&url, cache.path()).unwrap();
        assert!(offline.client().is_none());
        let saved = load(&offline, "fmt").unwrap();
        assert_eq!(saved.packages, read.packages);
        assert!(saved.packages[&name("ghost")].versions.is_empty());
        not_saved(
            load(&offline, "never-read").map(drop),
            "packages/never-read.json",
        );

        // Another index does not see them.
        assert!(HttpIndex::open_saved("https://example.com", cache.path()).is_err());

        let key = cabin_core::Checksum::of_bytes(url.as_bytes());
        let ghost = cache
            .path()
            .join(format!("index/{}/packages/ghost.json", key.hex()));
        std::fs::write(&ghost, "").unwrap();
        let saved = load(&offline, "fmt").unwrap();
        assert!(!saved.packages.contains_key(&name("ghost")));
        let unusable = |reason: &str| {
            assert_matches!(
                load(&offline, "ghost"),
                Err(IndexHttpError::UnusableSave { path, message })
                    if path == ghost && message.contains(reason)
            );
        };
        unusable("invalid package metadata from HTTP index for `ghost`");
        std::fs::remove_file(&ghost).unwrap();
        std::fs::create_dir(&ghost).unwrap();
        unusable("not a regular file");
    }

    /// The cache may lie in a checkout, so a link below it is followed
    /// neither to write nor to read, and an online run still succeeds.
    #[cfg(unix)]
    #[test]
    fn a_link_below_the_cache_is_not_followed() {
        use std::os::unix::fs::symlink;
        const CONFIG: &str =
            r#"{"schema":2,"kind":"file-registry","packages":"packages","archives":"a"}"#;
        const PACKAGE: &str = r#"{ "schema": 1, "name": "fmt", "versions": {} }"#;
        let dir = assert_fs::TempDir::new().unwrap();
        let fmt = PackageName::new("fmt").unwrap();
        let server = StaticRegistry::start(CONFIG, "fmt", PACKAGE);
        let open = |cache: &Path| HttpIndex::open_saving(&server.url, HttpClient::new(), cache);

        // A cache that another run filled, reached through a link.
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        open(&elsewhere).unwrap();
        let cache = dir.path().join("cache");
        std::fs::create_dir(&cache).unwrap();
        symlink(elsewhere.join("index"), cache.join("index")).unwrap();
        assert!(matches!(
            HttpIndex::open_saved(&server.url, &cache),
            Err(IndexHttpError::UnusableSave { .. })
        ));
        let key = cabin_core::Checksum::of_bytes(server.url.as_bytes());
        let documents = |cache: &Path| cache.join("index").join(key.hex());
        // The first document that could not be saved is the one reported.
        let config = documents(&cache).join("config.json");
        let online = open(&cache).unwrap();
        let first = online.save_failure().unwrap();
        assert!(first.contains(&config.display().to_string()), "{first}");
        assert!(first.contains("remove the symbolic link"), "{first}");
        online.fetch_package(&fmt).unwrap();
        assert_eq!(online.save_failure().unwrap(), first);
        assert!(!documents(&elsewhere).join("packages").exists());

        // A document that is a link itself.
        let cache = dir.path().join("other");
        open(&cache).unwrap();
        let target = dir.path().join("target");
        // Good to read, and not what the registry sends.
        let kept = format!("{PACKAGE}\n");
        std::fs::write(&target, &kept).unwrap();
        std::fs::create_dir(documents(&cache).join("packages")).unwrap();
        symlink(&target, documents(&cache).join("packages/fmt.json")).unwrap();
        assert!(matches!(
            HttpIndex::open_saved(&server.url, &cache)
                .unwrap()
                .fetch_package(&fmt),
            Err(IndexHttpError::UnusableSave { .. })
        ));
        let online = open(&cache).unwrap();
        online.fetch_package(&fmt).unwrap();
        assert!(online.save_failure().is_some());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), kept);
    }

    /// The last online answer replaces the saved one, either way.
    #[test]
    fn a_saved_document_and_a_saved_absence_replace_each_other() {
        let cache = assert_fs::TempDir::new().unwrap();
        let base = url::Url::parse("https://example.com/").unwrap();
        let saved = SavedIndex::new(cache.path(), &base);
        for body in [&b"{}"[..], NOT_FOUND, b"{}"] {
            saved.save("packages/fmt.json", body);
            let read = saved.read("packages/fmt.json", "fmt");
            if body == NOT_FOUND {
                assert!(matches!(read, Err(IndexHttpError::PackageNotFound { .. })));
            } else {
                assert_eq!(read.unwrap(), body);
            }
        }
    }

    /// Otherwise a complete cache that cannot be written would warn that
    /// a later offline run misses a document.
    #[test]
    fn a_saved_document_is_written_only_when_it_changed() {
        let cache = assert_fs::TempDir::new().unwrap();
        let base = url::Url::parse("https://example.com/").unwrap();
        let saved = SavedIndex::new(cache.path(), &base);
        saved.save("config.json", b"{}");
        let key = cabin_core::Checksum::of_bytes(base.as_str().as_bytes());
        let path = cache
            .path()
            .join(format!("index/{}/config.json", key.hex()));
        let modified = || std::fs::metadata(&path).unwrap().modified().unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(old).unwrap();
        drop(file);
        saved.save("config.json", b"{}");
        assert_eq!(modified(), old);
        saved.save("config.json", b"[]");
        assert_ne!(modified(), old);
        assert_eq!(std::fs::read(&path).unwrap(), b"[]");
        assert_eq!(saved.failure(), None);
    }

    /// The saved copy of the largest document a registry may send is read,
    /// and no larger file.
    #[test]
    fn a_saved_document_has_the_size_limit_of_a_download() {
        const CAP: usize = 64 * 1024 * 1024;
        let cache = assert_fs::TempDir::new().unwrap();
        let base = url::Url::parse("https://example.com/").unwrap();
        let saved = SavedIndex::new(cache.path(), &base);
        saved.save("packages/fmt.json", b"{}");
        let key = cabin_core::Checksum::of_bytes(base.as_str().as_bytes());
        let path = format!("index/{}/packages/fmt.json", key.hex());
        let read = |size| {
            let file = std::fs::File::create(cache.path().join(&path)).unwrap();
            file.set_len(size).unwrap();
            saved
                .read("packages/fmt.json", "fmt")
                .map(|body| body.len())
        };
        assert_eq!(read(CAP as u64).unwrap(), CAP);
        assert_matches!(
            read(CAP as u64 + 1),
            Err(IndexHttpError::UnusableSave { message, .. }) if message.contains("larger")
        );
    }

    #[test]
    fn a_wave_of_no_names_asks_for_nothing() {
        let server = StaticRegistry::start(MINIMAL_CONFIG, "fmt", "{}");
        let index = HttpIndex::open(&server.url, HttpClient::new()).unwrap();
        assert!(index.fetch_wave(&[]).unwrap().is_empty());
        assert_eq!(*server.requested.lock().unwrap(), ["/config.json"]);
    }

    /// The entries of a wave stand where their names do, whichever arrives
    /// first and whichever is missing.
    #[test]
    fn a_wave_keeps_the_order_of_its_names() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        const NAMES: [&str; 9] = ["p7", "p2", "p0", "p5", "p8", "p1", "p4", "p6", "p3"];
        const MISSING: [&str; 2] = ["p2", "p8"];
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", server.server_addr().to_ip().unwrap());
        let done = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&done);
        std::thread::spawn(move || {
            // The first name waits for three others.  Two other threads ask, so
            // one of them has its entry by then.
            let (mut held, mut others) = (None, 0);
            let answer = |req: tiny_http::Request| {
                let name = req.url().rsplit('/').next().unwrap();
                let name = name.strip_suffix(".json").unwrap();
                let (status, body) = if name == "config" {
                    (200, MINIMAL_CONFIG.to_owned())
                } else if MISSING.contains(&name) {
                    (404, String::new())
                } else {
                    let body = format!(r#"{{"schema":1,"name":"{name}","versions":{{}}}}"#);
                    (200, body)
                };
                let response = tiny_http::Response::from_string(body);
                let _ = req.respond(response.with_status_code(status));
            };
            while !stop.load(Ordering::SeqCst) {
                match server.recv_timeout(std::time::Duration::from_secs(1)) {
                    Ok(Some(req)) if req.url().ends_with("/p7.json") => held = Some(req),
                    Ok(Some(req)) => {
                        others += usize::from(req.url() != "/config.json");
                        answer(req);
                    }
                    Ok(None) => {}
                    Err(_) => break,
                }
                if others >= 3 {
                    held.take().into_iter().for_each(answer);
                }
            }
        });
        let index = HttpIndex::open(&url, HttpClient::new()).unwrap();
        let found = index
            .fetch_wave(&NAMES.map(|name| PackageName::new(name).unwrap()))
            .unwrap();
        done.store(true, Ordering::SeqCst);
        let found = found
            .into_iter()
            .map(|entry| entry.map(|entry| entry.name.to_string()));
        let expected = NAMES.map(|name| (!MISSING.contains(&name)).then(|| name.to_owned()));
        assert!(found.eq(expected));
    }

    /// A wave fails at the first error each of its threads meets: eight
    /// roots over four threads cost four failed requests, not eight.
    #[test]
    fn a_wave_stops_each_thread_at_its_first_error() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let server = tiny_http::Server::http("127.0.0.1:0").expect("bind tiny_http on loopback");
        let url = format!(
            "http://{}/",
            server.server_addr().to_ip().expect("loopback addr")
        );
        let requests = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while let Ok(req) = server.recv() {
                    let response = if req.url() == "/config.json" {
                        tiny_http::Response::from_string(
                            r#"{"schema": 2, "kind": "file-registry", "packages": "packages", "archives": "archives"}"#,
                        )
                    } else {
                        requests.fetch_add(1, Ordering::SeqCst);
                        tiny_http::Response::from_string("").with_status_code(500)
                    };
                    let _ = req.respond(response);
                }
            });
            let index = HttpIndex::open(&url, HttpClient::new()).unwrap();
            let roots: Vec<_> = (0..8)
                .map(|i| PackageName::new(format!("p{i}")).unwrap())
                .collect();
            assert!(index.load_package_index(&roots, &BTreeSet::new()).is_err());
            server.unblock();
        });
        assert_eq!(requests.into_inner(), PARALLEL_FETCHES);
    }

    /// A registry that does not declare `auth-required` is sent no
    /// credential: not on `config.json`, not on package metadata, and
    /// not through the client the downloads reuse.
    #[test]
    fn a_public_registry_is_sent_no_credential() {
        use crate::client::RegistryAuth;

        const CONFIG: &str = r#"{
            "schema": 2,
            "kind": "file-registry",
            "packages": "packages",
            "archives": "archives",
            "api": "https://registry.example.com"
        }"#;
        const PACKAGE: &str = r#"{ "schema": 1, "name": "fmt", "versions": {} }"#;
        let server = StaticRegistry::start(CONFIG, "fmt", PACKAGE);
        let auth = RegistryAuth::for_index_url(
            &server.url,
            cabin_credentials::Token::parse("cabin_sourceTest1234").unwrap(),
        )
        .unwrap();

        let index = HttpIndex::open(&server.url, HttpClient::new().with_auth(auth)).unwrap();
        index
            .fetch_package(&PackageName::new("fmt").unwrap())
            .unwrap();
        index
            .client()
            .unwrap()
            .get_bytes(&format!("{}packages/fmt.json", server.url), "fmt")
            .unwrap();

        assert_eq!(*server.credentialed.lock().unwrap(), Vec::<String>::new());
    }

    /// End-to-end auth flow over the real `open` / `fetch_package`
    /// path: an `auth-required` registry serves `config.json` to
    /// anyone (the protocol's login-bootstrap rule), 401s every other
    /// tokenless request with the login advice, and the client
    /// attaches its credential to every request but `config.json`.
    #[test]
    fn config_json_is_public_and_every_other_route_requires_the_credential() {
        use crate::client::RegistryAuth;

        const TOKEN: &str = "cabin_sourceTest1234";
        const CONFIG: &str = r#"{
            "schema": 2,
            "kind": "file-registry",
            "packages": "packages",
            "archives": "archives",
            "auth-required": true
        }"#;
        const PACKAGE: &str = r#"{ "schema": 1, "name": "fmt", "versions": {} }"#;

        // Auth-enforcing variant of `StaticRegistry`: every route but
        // `config.json` requires the exact bearer token, mirroring the
        // protocol's rule that `config.json` alone stays public so
        // `cabin login` can bootstrap.
        let server = std::sync::Arc::new(
            tiny_http::Server::http("127.0.0.1:0").expect("bind tiny_http on loopback"),
        );
        let addr = server.server_addr().to_ip().expect("loopback addr");
        // Below a path, which the advice to log in must name too.
        let base_url = format!("http://{addr}/base/");
        let config_saw_bearer = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let server_for_thread = std::sync::Arc::clone(&server);
        let config_saw_bearer_in_thread = std::sync::Arc::clone(&config_saw_bearer);
        let thread = std::thread::spawn(move || {
            while let Ok(req) = server_for_thread.recv() {
                let authorized = req.headers().iter().any(|h| {
                    h.field.equiv("Authorization") && h.value == format!("Bearer {TOKEN}")
                });
                let path = req.url().to_string();
                if path == "/base/config.json" {
                    if authorized {
                        config_saw_bearer_in_thread
                            .store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    let _ = req.respond(tiny_http::Response::from_string(CONFIG));
                    continue;
                }
                if !authorized {
                    let _ = req.respond(
                        tiny_http::Response::from_string(
                            r#"{"errors":[{"detail":"authentication required"}]}"#,
                        )
                        .with_status_code(401),
                    );
                    continue;
                }
                if path == "/base/packages/fmt.json" {
                    let _ = req.respond(tiny_http::Response::from_string(PACKAGE));
                } else {
                    let _ = req.respond(tiny_http::Response::empty(404));
                }
            }
        });

        // Without a credential `open` succeeds - `config.json` is the
        // login bootstrap - and the first protected request fails with
        // the login advice.
        let index = HttpIndex::open(&base_url, HttpClient::new()).unwrap();
        let err = index
            .fetch_package(&PackageName::new("fmt").unwrap())
            .unwrap_err();
        assert_matches!(
            err,
            IndexHttpError::AuthRequired { ref origin } if *origin == base_url,
            "expected AuthRequired for {base_url}, got {err:?}"
        );

        // With the credential both requests succeed, and `config.json`
        // was still read without it.
        let auth =
            RegistryAuth::for_index_url(&base_url, cabin_credentials::Token::parse(TOKEN).unwrap())
                .unwrap();
        let index = HttpIndex::open(&base_url, HttpClient::new().with_auth(auth)).unwrap();
        let entry = index
            .fetch_package(&PackageName::new("fmt").unwrap())
            .unwrap();
        assert!(entry.versions.is_empty());
        assert!(
            !config_saw_bearer.load(std::sync::atomic::Ordering::SeqCst),
            "config.json is read before the registry has asked for the credential"
        );

        server.unblock();
        let _ = thread.join();
    }

    #[test]
    fn package_name_constructor_rejects_url_reserved() {
        // The structural reason `Url::join` cannot be reached: every
        // call site funnels names through `PackageName::new`, whose
        // scope and package-part grammars are subsets of the
        // per-segment rule `ensure_path_safe` applies.  Confirm that
        // path here so a future refactor cannot quietly weaken the
        // upstream validation while leaving the downstream checks
        // intact.
        for raw in ["foo?bar", "foo#bar", "foo%2Fbar", "foo:bar"] {
            assert!(
                PackageName::new(raw).is_err(),
                "PackageName::new({raw:?}) should fail at construction"
            );
        }
    }

    /// End-to-end scoped fetch: the metadata document is requested
    /// from the nested `packages/<scope>/<name>.json` route, and its
    /// canonical `../../archives/...` source path (one extra climb
    /// for the scope directory) resolves onto the registry root.
    #[test]
    fn fetch_package_reads_scoped_names_from_nested_routes() {
        const CONFIG: &str = r#"{
            "schema": 2,
            "kind": "file-registry",
            "packages": "packages",
            "archives": "archives"
        }"#;
        const PACKAGE: &str = r#"{
            "schema": 1,
            "name": "fmtlib/fmt",
            "versions": {
                "10.2.1": {
                    "license": "MIT",
                    "dependencies": {},
                    "revision": "0000000000000000",
                    "revisions": {
                        "0000000000000000": {
                            "checksum": "sha256:0000000000000000000000000000000000000000000000000000000000000000",
                            "published-at": "2026-01-01T00:00:00Z",
                            "source": {
                                "type": "archive",
                                "path": "../../archives/fmtlib/fmt/fmtlib-fmt-10.2.1-0000000000000000.zip",
                                "format": "zip"
                            }
                        }
                    }
                }
            }
        }"#;
        let server = StaticRegistry::start(CONFIG, "fmtlib/fmt", PACKAGE);
        let index = HttpIndex::open(&server.url, HttpClient::new()).unwrap();
        let entry = index
            .fetch_package(&PackageName::new("fmtlib/fmt").unwrap())
            .unwrap();
        let (_, meta) = entry.versions.iter().next().expect("one version");
        let source = meta.source.as_ref().expect("a source artifact");
        let cabin_index::SourceLocation::HttpUrl(url) = source else {
            panic!("expected an HttpUrl source, got {source:?}");
        };
        assert_eq!(
            url,
            &format!(
                "{}archives/fmtlib/fmt/fmtlib-fmt-10.2.1-0000000000000000.zip",
                server.url
            )
        );
    }
}
