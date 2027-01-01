//! Parse a `.cabin/config.toml` file into a typed
//! [`ParsedConfig`] value.
//!
//! Validation runs at parse time so the rest of the workspace
//! never sees raw TOML or a half-typed shape.  Every parse failure
//! travels through [`crate::ConfigParseError`] with stable wording
//! so integration tests can match substrings.

use std::collections::BTreeMap;
use std::num::NonZeroU32;

use camino::Utf8PathBuf;

use cabin_core::table::Table;
use cabin_core::{
    ColorChoice, CompilerWrapperRequest, IncompatibleStandards, PackageName, PatchSource,
    SourceLocator, ToolSpec, Verbosity, hide_credentials, redact_userinfo,
    url_contains_credentials,
};

use crate::error::ConfigParseError;
use crate::raw::{
    RawBuild, RawConfig, RawConfigPatch, RawConfigSourceReplacement, RawGc, RawPaths, RawRegistry,
    RawResolver, RawTerm, RawToolchain, RawTrust, RawUpstream,
};

/// Validated, typed contents of one config file.  The raw
/// `RawConfig` is intentionally not exposed; this struct is what
/// the merger and metadata view consume.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ParsedConfig {
    pub registry: Option<ParsedRegistry>,
    pub paths: ParsedPaths,
    pub build: ParsedBuild,
    pub resolver: ParsedResolver,
    pub gc: ParsedGc,
    pub toolchain: ParsedToolchain,
    /// `None` when the file has no `[term]` table.
    pub term: Option<ParsedTerm>,
    /// `[trust] projects`: absolute directories whose projects may
    /// choose executables by path.  `None` when the file has no
    /// `[trust]` table.
    pub trusted_projects: Option<Vec<Utf8PathBuf>>,
    /// `[upstream] mirrors`: URL templates of checksum-addressed
    /// mirrors of upstream archives, in the order they are asked.
    /// `None` when the file has no `[upstream]` table.
    pub upstream_mirrors: Option<Vec<String>>,
    pub patches: BTreeMap<PackageName, PatchSource>,
    /// Keyed by the original locator; each value is its replacement.
    pub source_replacements: BTreeMap<SourceLocator, SourceLocator>,
    /// `[runner]`: the program and arguments `cabin run` and `cabin
    /// test` prefix to an executable built for `--target <triple>`.
    pub runners: BTreeMap<String, Vec<String>>,
    /// `[sysroot]`: the directory a GCC or Clang build for
    /// `--target <triple>` takes as its sysroot.
    pub sysroots: BTreeMap<String, Utf8PathBuf>,
}

/// Validated `[resolver]` table.  `incompatible_standards` is `None`
/// when the file left the key unset, so merging keeps a lower-priority
/// file's value.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ParsedResolver {
    pub incompatible_standards: Option<IncompatibleStandards>,
}

/// Validated `[gc]` table.  Unset keys stay `None` so merging keeps a
/// lower-priority file's value.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ParsedGc {
    pub auto: Option<bool>,
    /// Active days; at least 1.
    pub max_age: Option<NonZeroU32>,
    /// Logical bytes.
    pub max_size: Option<u64>,
}

/// Validated `[term]` table.  Each field is `Option` so an absent
/// key is distinguishable from a deliberate `false` / explicit
/// value during merging.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ParsedTerm {
    pub color: Option<ColorChoice>,
    /// Resolved `term.verbose` / `term.quiet` pair, mapped into a
    /// single typed [`Verbosity`].  `None` when neither key was
    /// set in this file.
    pub verbosity: Option<Verbosity>,
}

/// `[registry]` table after validation.  A single config file may
/// declare *either* `index-path` or `index-url`, never both - the
/// validation layer rejects the combination so two sources cannot
/// silently coexist at the same precedence level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedRegistry {
    Path(Utf8PathBuf),
    Url(String),
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ParsedPaths {
    pub cache_dir: Option<Utf8PathBuf>,
    pub build_dir: Option<Utf8PathBuf>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ParsedBuild {
    pub profile: Option<String>,
    pub compiler_wrapper: Option<CompilerWrapperRequest>,
    pub jobs: Option<cabin_core::BuildJobs>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ParsedToolchain {
    pub cc: Option<ToolSpec>,
    pub cxx: Option<ToolSpec>,
    pub ar: Option<ToolSpec>,
}

impl ParsedConfig {
    /// Every filesystem path the file declares, as written.
    pub(crate) fn declared_paths(&self) -> impl Iterator<Item = &str> {
        fn tool(spec: &ToolSpec) -> Option<&str> {
            match spec {
                ToolSpec::Path(path) => Some(path.as_str()),
                ToolSpec::Name(_) => None,
            }
        }
        let ParsedToolchain { cc, cxx, ar } = &self.toolchain;
        let wrapper = match &self.build.compiler_wrapper {
            Some(CompilerWrapperRequest::Use { wrapper }) => Some(wrapper),
            Some(CompilerWrapperRequest::Disabled) | None => None,
        };
        let tools = [cc.as_ref(), cxx.as_ref(), ar.as_ref(), wrapper];
        let registry = match &self.registry {
            Some(ParsedRegistry::Path(path)) => Some(path),
            Some(ParsedRegistry::Url(_)) | None => None,
        };
        let directories = [
            registry,
            self.paths.cache_dir.as_ref(),
            self.paths.build_dir.as_ref(),
        ];
        let patches = self.patches.values().map(|patch| {
            let PatchSource::Path { path } = patch;
            path.as_str()
        });
        let replacements = self
            .source_replacements
            .iter()
            .flat_map(|(original, replacement)| [original, replacement])
            .filter_map(|locator| match locator {
                SourceLocator::IndexPath { path } => Some(path.as_str()),
                SourceLocator::IndexUrl { .. } => None,
            });
        directories
            .into_iter()
            .flatten()
            .map(|path| path.as_str())
            .chain(tools.into_iter().flatten().filter_map(tool))
            .chain(patches)
            .chain(replacements)
            .chain(
                self.runners
                    .values()
                    .filter_map(|runner| runner.first())
                    .map(String::as_str),
            )
            .chain(self.sysroots.values().map(|path| path.as_str()))
    }
}

/// Parse a config file's contents.  The caller normally pairs the
/// result with a path + [`crate::ConfigSource`] to build a
/// [`crate::LoadedConfigFile`].
pub fn parse_config_str(input: &str) -> Result<ParsedConfig, ConfigParseError> {
    let raw: RawConfig = toml::from_str(input)
        .map_err(|err| ConfigParseError::Toml(hide_credentials(&err.to_string())))?;
    parsed_from_raw(raw)
}

fn parsed_from_raw(raw: RawConfig) -> Result<ParsedConfig, ConfigParseError> {
    if let Some(target) = raw.target {
        // Pick a representative inner table name so the message
        // can quote one offending entry.  Fallback wording covers
        // the unusual `[target]` (without a sub-table) case.
        let inner = target.keys().next().map_or("<...>", String::as_str);
        return Err(ConfigParseError::TargetConditionedNotSupported {
            table: inner.to_owned(),
        });
    }
    if let Some(extra_key) = raw.extra.keys().next() {
        if let Some(reason) = unsupported_auth_table_key(extra_key) {
            return Err(reason);
        }
        if extra_key == "system-provided" {
            return Err(ConfigParseError::SystemProvidedRemoved);
        }
        return Err(ConfigParseError::UnknownTopLevelTable {
            table: extra_key.clone(),
        });
    }

    let registry = match raw.registry {
        Some(r) => parsed_registry_from_raw(r)?,
        None => None,
    };
    let paths = match raw.paths {
        Some(p) => parsed_paths_from_raw(p)?,
        None => ParsedPaths::default(),
    };
    let build = match raw.build {
        Some(b) => parsed_build_from_raw(b)?,
        None => ParsedBuild::default(),
    };
    let resolver = match raw.resolver {
        Some(r) => parsed_resolver_from_raw(r)?,
        None => ParsedResolver::default(),
    };
    let gc = match raw.gc {
        Some(g) => parsed_gc_from_raw(g)?,
        None => ParsedGc::default(),
    };
    let toolchain = match raw.toolchain {
        Some(t) => parsed_toolchain_from_raw(t)?,
        None => ParsedToolchain::default(),
    };
    let term = raw.term.map(parsed_term_from_raw).transpose()?;
    let trusted_projects = raw.trust.map(parsed_trust_from_raw).transpose()?;
    let upstream_mirrors = raw.upstream.map(parsed_upstream_from_raw).transpose()?;
    let patches = match raw.patch {
        Some(rows) => parsed_patches_from_raw(rows)?,
        None => BTreeMap::new(),
    };
    let source_replacements = match raw.source_replacement {
        Some(rows) => parsed_source_replacements_from_raw(rows)?,
        None => BTreeMap::new(),
    };
    let runners = raw.runner.unwrap_or_default();
    for (triple, runner) in &runners {
        check_triple_key("runner", triple)?;
        if runner.first().is_none_or(String::is_empty) {
            return Err(ConfigParseError::EmptyRunner {
                triple: triple.clone(),
            });
        }
    }
    let sysroots = raw.sysroot.unwrap_or_default();
    for (triple, sysroot) in &sysroots {
        check_triple_key("sysroot", triple)?;
        if sysroot.as_str().is_empty() {
            return Err(ConfigParseError::EmptySysroot {
                triple: triple.clone(),
            });
        }
    }
    Ok(ParsedConfig {
        registry,
        paths,
        build,
        resolver,
        gc,
        toolchain,
        term,
        trusted_projects,
        upstream_mirrors,
        patches,
        source_replacements,
        runners,
        sysroots,
    })
}

fn check_triple_key(table: &'static str, triple: &str) -> Result<(), ConfigParseError> {
    cabin_core::TargetPlatform::from_triple(triple)
        .map(drop)
        .map_err(|source| ConfigParseError::InvalidTripleKey {
            table,
            triple: triple.to_owned(),
            source,
        })
}

fn parsed_resolver_from_raw(raw: RawResolver) -> Result<ParsedResolver, ConfigParseError> {
    let incompatible_standards = match raw.incompatible_standards {
        Some(value) => Some(
            IncompatibleStandards::parse(value.trim())
                .map_err(ConfigParseError::InvalidIncompatibleStandards)?,
        ),
        None => None,
    };
    Ok(ParsedResolver {
        incompatible_standards,
    })
}

fn parsed_gc_from_raw(raw: RawGc) -> Result<ParsedGc, ConfigParseError> {
    let max_age = match raw.max_age {
        Some(value) => Some(
            u32::try_from(value)
                .ok()
                .and_then(NonZeroU32::new)
                .ok_or(ConfigParseError::InvalidGcMaxAge { value })?,
        ),
        None => None,
    };
    let max_size = match raw.max_size {
        Some(value) => {
            Some(cabin_core::parse_byte_size(&value).map_err(ConfigParseError::InvalidGcMaxSize)?)
        }
        None => None,
    };
    Ok(ParsedGc {
        auto: raw.auto,
        max_age,
        max_size,
    })
}

fn parsed_registry_from_raw(raw: RawRegistry) -> Result<Option<ParsedRegistry>, ConfigParseError> {
    if raw.index_path.is_some() && raw.index_url.is_some() {
        return Err(ConfigParseError::RegistryConflict);
    }
    if let Some(path) = raw.index_path {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Err(ConfigParseError::EmptyIndexPath);
        }
        return Ok(Some(ParsedRegistry::Path(Utf8PathBuf::from(trimmed))));
    }
    if let Some(url) = raw.index_url {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return Err(ConfigParseError::EmptyIndexUrl);
        }
        if url_contains_credentials(trimmed) {
            return Err(ConfigParseError::IndexUrlContainsCredentials {
                url: redact_userinfo(trimmed),
            });
        }
        return Ok(Some(ParsedRegistry::Url(trimmed.to_owned())));
    }
    Ok(None)
}

fn parsed_paths_from_raw(raw: RawPaths) -> Result<ParsedPaths, ConfigParseError> {
    let cache_dir = match raw.cache_dir {
        Some(p) => Some(non_empty_path(p, "cache-dir")?),
        None => None,
    };
    let build_dir = match raw.build_dir {
        Some(p) => Some(non_empty_path(p, "build-dir")?),
        None => None,
    };
    Ok(ParsedPaths {
        cache_dir,
        build_dir,
    })
}

fn non_empty_path(p: Utf8PathBuf, key: &'static str) -> Result<Utf8PathBuf, ConfigParseError> {
    if p.as_str().is_empty() {
        return Err(ConfigParseError::EmptyPath { key });
    }
    Ok(p)
}

fn parsed_build_from_raw(raw: RawBuild) -> Result<ParsedBuild, ConfigParseError> {
    let profile = match raw.profile {
        Some(name) => {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                return Err(ConfigParseError::EmptyProfile);
            }
            Some(trimmed.to_owned())
        }
        None => None,
    };
    let compiler_wrapper = parsed_compiler_wrapper_from_raw(raw.compiler_wrapper)?;
    let jobs = match raw.jobs {
        Some(value) => Some(parsed_build_jobs(value)?),
        None => None,
    };
    Ok(ParsedBuild {
        profile,
        compiler_wrapper,
        jobs,
    })
}

/// Validate a raw `build.jobs` integer and lift it into the
/// typed [`cabin_core::BuildJobs`] model.  The integer is
/// rejected when it is `0`, negative, or outside the supported
/// `u32` range - every other layer (CLI, env) flows through
/// the same final type so consumers downstream see one
/// validated shape.
fn parsed_build_jobs(value: i64) -> Result<cabin_core::BuildJobs, ConfigParseError> {
    let jobs = u32::try_from(value).map_err(|_| ConfigParseError::InvalidBuildJobs {
        value: value.to_string(),
    })?;
    cabin_core::BuildJobs::new(jobs).map_err(|_| ConfigParseError::InvalidBuildJobs {
        value: value.to_string(),
    })
}

fn parsed_compiler_wrapper_from_raw(
    raw: Option<String>,
) -> Result<Option<CompilerWrapperRequest>, ConfigParseError> {
    let Some(value) = raw else {
        return Ok(None);
    };
    CompilerWrapperRequest::parse(&value)
        .map(Some)
        .map_err(ConfigParseError::InvalidCompilerWrapper)
}

fn parsed_trust_from_raw(raw: RawTrust) -> Result<Vec<Utf8PathBuf>, ConfigParseError> {
    // No base directory makes a relative entry mean the same thing
    // wherever Cabin runs from.
    if let Some(path) = raw.projects.iter().find(|path| !path.is_absolute()) {
        return Err(ConfigParseError::RelativeTrustedProject { path: path.clone() });
    }
    Ok(raw.projects)
}

/// Each mirror must be an `https` URL once its `{sha256}` is filled in,
/// with no other braces, and nothing beyond a host and a path: a
/// credential or a query would reach the warnings that name a failing
/// mirror.  The error names an entry by its position alone.
fn parsed_upstream_from_raw(raw: RawUpstream) -> Result<Vec<String>, ConfigParseError> {
    for (position, template) in (1..).zip(&raw.mirrors) {
        let filled = template.replace("{sha256}", &"0".repeat(64));
        let reason = if filled == *template {
            Some("it must contain `{sha256}`")
        } else if filled.contains(['{', '}']) {
            Some("`{sha256}` is its only placeholder")
        } else {
            match url::Url::parse(&filled) {
                Err(_) => Some("it is not a URL"),
                Ok(url) if url.scheme() != "https" => Some("it must be an `https` URL"),
                Ok(_) if url_contains_credentials(&filled) => {
                    Some("it must not contain credentials")
                }
                Ok(url) if url.query().is_some() || url.fragment().is_some() => {
                    Some("it must not have a query or a fragment")
                }
                Ok(_) => None,
            }
        };
        if let Some(reason) = reason {
            return Err(ConfigParseError::InvalidUpstreamMirror { position, reason });
        }
    }
    Ok(raw.mirrors)
}

fn parsed_term_from_raw(raw: RawTerm) -> Result<ParsedTerm, ConfigParseError> {
    let color = match raw.color {
        Some(value) => Some(
            ColorChoice::from_config_value(value.trim())
                .map_err(ConfigParseError::InvalidTermColor)?,
        ),
        None => None,
    };
    let verbosity = Verbosity::from_config_pair(raw.verbose, raw.quiet)
        .map_err(|_| ConfigParseError::InvalidTermVerbosityCombination)?;
    Ok(ParsedTerm { color, verbosity })
}

fn parsed_toolchain_from_raw(raw: RawToolchain) -> Result<ParsedToolchain, ConfigParseError> {
    let cc = match raw.cc {
        Some(s) => Some(parse_tool_spec(&s, "cc")?),
        None => None,
    };
    let cxx = match raw.cxx {
        Some(s) => Some(parse_tool_spec(&s, "cxx")?),
        None => None,
    };
    let ar = match raw.ar {
        Some(s) => Some(parse_tool_spec(&s, "ar")?),
        None => None,
    };
    Ok(ParsedToolchain { cc, cxx, ar })
}

fn parse_tool_spec(raw: &str, key: &'static str) -> Result<ToolSpec, ConfigParseError> {
    ToolSpec::parse_non_empty(raw).ok_or(ConfigParseError::EmptyToolSpec { key })
}

fn parsed_patches_from_raw(
    rows: BTreeMap<String, Table<RawConfigPatch>>,
) -> Result<BTreeMap<PackageName, PatchSource>, ConfigParseError> {
    let mut out = BTreeMap::new();
    for (raw_name, row) in rows {
        let package = PackageName::new(raw_name)
            .map_err(|err| ConfigParseError::InvalidPatchPackageName(err.to_string()))?;
        let Table(RawConfigPatch { path }) = row;
        let source = PatchSource::from_path_field(package.as_str(), path).map_err(|source| {
            ConfigParseError::InvalidPatch {
                package: package.as_str().to_owned(),
                source,
            }
        })?;
        out.insert(package, source);
    }
    Ok(out)
}

fn parsed_source_replacements_from_raw(
    rows: BTreeMap<String, Table<RawConfigSourceReplacement>>,
) -> Result<BTreeMap<SourceLocator, SourceLocator>, ConfigParseError> {
    let mut out = BTreeMap::new();
    for (raw_original, row) in rows {
        let original = locator_from_string(&raw_original);
        if let SourceLocator::IndexUrl { url } = &original {
            reject_credentials_in_url(url, url)?;
        }
        let Table(RawConfigSourceReplacement {
            index_path,
            index_url,
        }) = row;
        let replacement = match (index_path, index_url) {
            (Some(_), Some(_)) => {
                return Err(ConfigParseError::InvalidSourceReplacement {
                    original: raw_original,
                    source: cabin_core::SourceReplacementError::AmbiguousReplacement {
                        original: original.display(),
                    },
                });
            }
            (Some(path), None) if !path.trim().is_empty() => SourceLocator::IndexPath {
                path: Utf8PathBuf::from(path.trim()),
            },
            (None, Some(url)) if !url.trim().is_empty() => {
                let trimmed = url.trim();
                reject_credentials_in_url(trimmed, &raw_original)?;
                SourceLocator::IndexUrl {
                    url: trimmed.to_owned(),
                }
            }
            // Absent, or a lone blank key.
            _ => {
                return Err(ConfigParseError::InvalidSourceReplacement {
                    original: raw_original,
                    source: cabin_core::SourceReplacementError::MissingReplacement {
                        original: original.display(),
                    },
                });
            }
        };
        out.insert(original, replacement);
    }
    Ok(out)
}

/// Distinguish a URL-shaped key from a path-shaped key.
///
/// Without `://`, `url` decides: it finds a host in `https:/host`, a wrong
/// one in `https:/not a host`, and none in `C:\path`.  Outside Verus, which
/// has no specification of `url`.
fn locator_from_string(raw: &str) -> SourceLocator {
    let is_url = raw.contains("://")
        || match url::Url::parse(raw) {
            Ok(url) => url.has_host(),
            Err(err) => err != url::ParseError::RelativeUrlWithoutBase,
        };
    if is_url {
        SourceLocator::IndexUrl {
            url: raw.to_owned(),
        }
    } else {
        SourceLocator::IndexPath {
            path: Utf8PathBuf::from(raw),
        }
    }
}

/// Reject URLs that carry `userinfo`; Cabin's source-replacement
/// model does not handle credentials.  `entry` is the
/// `[source-replacement]` table key, which identifies the row in
/// every error from `parsed_source_replacements_from_raw`, including
/// when the credentials are in the replacement URL.  Both `raw` and
/// `entry` are redacted in the error.
fn reject_credentials_in_url(raw: &str, entry: &str) -> Result<(), ConfigParseError> {
    if url_contains_credentials(raw) {
        return Err(ConfigParseError::InvalidSourceReplacement {
            original: redact_userinfo(entry),
            source: cabin_core::SourceReplacementError::CredentialsInUrl {
                url: redact_userinfo(raw),
            },
        });
    }
    Ok(())
}

/// Map an authentication / credential top-level table to
/// [`ConfigParseError::UnsupportedAuthKey`]; any other key is left to
/// [`ConfigParseError::UnknownTopLevelTable`].
fn unsupported_auth_table_key(key: &str) -> Option<ConfigParseError> {
    match key {
        "auth" => Some(ConfigParseError::UnsupportedAuthKey { key: "auth" }),
        "credentials" => Some(ConfigParseError::UnsupportedAuthKey { key: "credentials" }),
        "tokens" => Some(ConfigParseError::UnsupportedAuthKey { key: "tokens" }),
        "token" => Some(ConfigParseError::UnsupportedAuthKey { key: "token" }),
        "registries" => Some(ConfigParseError::UnsupportedAuthKey { key: "registries" }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use camino::Utf8Path;
    use std::assert_matches;

    #[test]
    fn empty_config_parses_to_default() {
        let parsed = parse_config_str("").unwrap();
        assert_eq!(parsed, ParsedConfig::default());
    }

    /// Mirrors are kept in their order; one that is not an `https` URL
    /// template with `{sha256}` as its only placeholder and no
    /// credential, query or fragment is refused by its position, its
    /// text left out.
    #[test]
    fn upstream_mirrors_are_https_templates_of_the_sha256() {
        let parsed = parse_config_str(
            r#"
            [upstream]
            mirrors = ["https://b.example/sha256/{sha256}", "https://a.example/{sha256}.tar"]
            "#,
        )
        .unwrap();
        assert_eq!(
            parsed.upstream_mirrors.unwrap(),
            [
                "https://b.example/sha256/{sha256}",
                "https://a.example/{sha256}.tar"
            ]
        );
        for (mirror, expected) in [
            (
                "https://a.example/archive.tar",
                "it must contain `{sha256}`",
            ),
            (
                "https://a.example/{sha}/{sha256}",
                "`{sha256}` is its only placeholder",
            ),
            ("{sha256}", "it is not a URL"),
            ("http://a.example/{sha256}", "it must be an `https` URL"),
            (
                "https://user:secret@a.example/{sha256}",
                "it must not contain credentials",
            ),
            (
                r"https://DOMAIN\user:secret@a.example/{sha256}",
                "it must not contain credentials",
            ),
            (
                "https://a.example/{sha256}?sig=secret",
                "it must not have a query or a fragment",
            ),
            (
                "https://a.example/{sha256}#x",
                "it must not have a query or a fragment",
            ),
        ] {
            let err = parse_config_str(&format!(
                "[upstream]\nmirrors = [\"https://ok.example/{{sha256}}\", {mirror:?}]\n"
            ))
            .unwrap_err();
            assert_matches!(
                &err,
                ConfigParseError::InvalidUpstreamMirror { position: 2, reason } if *reason == expected,
                "{mirror}: {err}"
            );
            assert!(!err.to_string().contains("secret"), "{err}");
        }
    }

    #[test]
    fn registry_index_path_is_captured() {
        let parsed = parse_config_str(
            r#"
            [registry]
            index-path = "registry"
            "#,
        )
        .unwrap();
        assert_eq!(
            parsed.registry,
            Some(ParsedRegistry::Path(Utf8PathBuf::from("registry")))
        );
    }

    #[test]
    fn registry_index_url_is_captured() {
        let parsed = parse_config_str(
            r#"
            [registry]
            index-url = "https://example.com/index"
            "#,
        )
        .unwrap();
        assert_eq!(
            parsed.registry,
            Some(ParsedRegistry::Url("https://example.com/index".into()))
        );
    }

    #[test]
    fn registry_index_url_with_credentials_is_rejected() {
        let err = parse_config_str(
            r#"
            [registry]
            index-url = "https://user:pass@example.com/index"
            "#,
        )
        .unwrap_err();
        match err {
            ConfigParseError::IndexUrlContainsCredentials { url } => {
                assert!(
                    !url.contains("user:pass"),
                    "credentials must be redacted from error, got {url:?}"
                );
                assert!(
                    url.contains("***"),
                    "redacted URL should mark removed userinfo with '***', got {url:?}"
                );
                assert!(
                    url.contains("example.com"),
                    "redacted URL should still name the host, got {url:?}"
                );
            }
            other => panic!("expected IndexUrlContainsCredentials, got {other:?}"),
        }
    }

    #[test]
    fn registry_index_path_and_url_in_same_file_is_rejected() {
        let err = parse_config_str(
            r#"
            [registry]
            index-path = "registry"
            index-url = "https://example.com/index"
            "#,
        )
        .unwrap_err();
        assert_eq!(err, ConfigParseError::RegistryConflict);
    }

    #[test]
    fn paths_capture_cache_and_build_dir() {
        let parsed = parse_config_str(
            r#"
            [paths]
            cache-dir = ".cabin/cache"
            build-dir = "build"
            "#,
        )
        .unwrap();
        assert_eq!(
            parsed.paths.cache_dir.as_deref(),
            Some(Utf8Path::new(".cabin/cache"))
        );
        assert_eq!(
            parsed.paths.build_dir.as_deref(),
            Some(Utf8Path::new("build"))
        );
    }

    #[test]
    fn paths_with_spaces_round_trip_as_utf8() {
        // Directory paths containing spaces are valid UTF-8 config
        // values and must reach `ParsedPaths` as `Utf8PathBuf`
        // unchanged.
        let parsed = parse_config_str(
            r#"
            [paths]
            cache-dir = "my cache dir"
            build-dir = "out dir/target build"
            "#,
        )
        .unwrap();
        assert_eq!(
            parsed.paths.cache_dir.as_deref(),
            Some(Utf8Path::new("my cache dir"))
        );
        assert_eq!(
            parsed.paths.build_dir.as_deref(),
            Some(Utf8Path::new("out dir/target build"))
        );
    }

    #[test]
    fn paths_reject_empty_string() {
        let err = parse_config_str(
            r#"
            [paths]
            cache-dir = ""
            "#,
        )
        .unwrap_err();
        assert_matches!(err, ConfigParseError::EmptyPath { key: "cache-dir" });
    }

    #[test]
    fn build_profile_is_captured() {
        let parsed = parse_config_str(
            r#"
            [build]
            profile = "release"
            "#,
        )
        .unwrap();
        assert_eq!(parsed.build.profile.as_deref(), Some("release"));
    }

    #[test]
    fn build_profile_rejects_empty_value() {
        let err = parse_config_str(
            r#"
            [build]
            profile = ""
            "#,
        )
        .unwrap_err();
        assert_eq!(err, ConfigParseError::EmptyProfile);
    }

    #[test]
    fn build_compiler_wrapper_round_trips() {
        let parsed = parse_config_str(
            r#"
            [build]
            compiler-wrapper = "ccache"
            "#,
        )
        .unwrap();
        assert_eq!(
            parsed.build.compiler_wrapper,
            Some(CompilerWrapperRequest::Use {
                wrapper: cabin_core::ToolSpec::Name("ccache".into()),
            })
        );
    }

    #[test]
    fn build_compiler_wrapper_accepts_any_executable() {
        let parsed = parse_config_str(
            r#"
            [build]
            compiler-wrapper = "fastcache"
            "#,
        )
        .unwrap();
        assert_eq!(
            parsed.build.compiler_wrapper,
            Some(CompilerWrapperRequest::Use {
                wrapper: cabin_core::ToolSpec::Name("fastcache".into()),
            })
        );
    }

    #[test]
    fn toolchain_fields_become_typed_specs() {
        let parsed = parse_config_str(
            r#"
            [toolchain]
            cc = "clang"
            cxx = "/opt/llvm/bin/clang++"
            ar = "llvm-ar"
            "#,
        )
        .unwrap();
        assert_eq!(parsed.toolchain.cc, Some(ToolSpec::Name("clang".into())));
        assert_eq!(
            parsed.toolchain.cxx,
            Some(ToolSpec::Path(Utf8PathBuf::from("/opt/llvm/bin/clang++")))
        );
        assert_eq!(parsed.toolchain.ar, Some(ToolSpec::Name("llvm-ar".into())));
    }

    #[test]
    fn toolchain_rejects_empty_spec() {
        let err = parse_config_str(
            r#"
            [toolchain]
            cxx = "   "
            "#,
        )
        .unwrap_err();
        assert_matches!(err, ConfigParseError::EmptyToolSpec { key: "cxx" });
    }

    #[test]
    fn runner_entries_parse_per_triple() {
        let parsed = parse_config_str(
            r#"
            [runner]
            aarch64-unknown-linux-gnu = ["qemu-aarch64", "-L", "/usr/aarch64-linux-gnu"]
            "#,
        )
        .unwrap();
        assert_eq!(
            parsed.runners["aarch64-unknown-linux-gnu"],
            ["qemu-aarch64", "-L", "/usr/aarch64-linux-gnu"]
        );
    }

    #[test]
    fn runner_rejects_a_bad_triple_or_no_program() {
        for (body, expected) in [
            ("nonsense = [\"qemu\"]", "is not a target triple"),
            ("x86_64-unknown-linux-gnu = []", "non-empty program"),
            (
                "x86_64-unknown-linux-gnu = [\"\", \"x\"]",
                "non-empty program",
            ),
        ] {
            let err = parse_config_str(&format!("[runner]\n{body}\n")).unwrap_err();
            assert!(err.to_string().contains(expected), "{body}: {err}");
        }
    }

    #[test]
    fn sysroot_rejects_a_bad_triple_or_an_empty_path() {
        for (body, expected) in [
            (
                "nonsense = \"/sysroot\"",
                "`[sysroot]` key `nonsense` is not a target triple",
            ),
            ("x86_64-unknown-linux-gnu = \"\"", "non-empty path"),
        ] {
            let err = parse_config_str(&format!("[sysroot]\n{body}\n")).unwrap_err();
            assert!(err.to_string().contains(expected), "{body}: {err}");
        }
    }

    #[test]
    fn unknown_top_level_table_is_named_in_error() {
        let err = parse_config_str(
            r#"
            [networking]
            mode = "offline"
            "#,
        )
        .unwrap_err();
        match err {
            ConfigParseError::UnknownTopLevelTable { table } => assert_eq!(table, "networking"),
            other => panic!("expected UnknownTopLevelTable, got {other:?}"),
        }
    }

    #[test]
    fn unknown_field_inside_known_table_is_rejected() {
        let err = parse_config_str(
            r#"
            [registry]
            index-path = "registry"
            mirror = "https://mirror.example.com"
            "#,
        )
        .unwrap_err();
        // Mirror is not a known field on `[registry]`; the
        // serde-level rejection surfaces as a Toml error.
        assert_matches!(err, ConfigParseError::Toml(_));
    }

    /// See [`cabin_core::table`].
    #[test]
    fn an_array_is_no_table() {
        let row = r#"[patch]
"acme/fmt" = ["../fmt"]"#;
        let replacement = r#"[source-replacement]
"https://example.com/index" = ["/mirror"]"#;
        for input in [
            r#"registry = ["/index"]"#,
            r#"paths = ["cache"]"#,
            r#"build = ["release"]"#,
            r#"resolver = ["allow"]"#,
            "gc = [true]",
            r#"toolchain = ["gcc"]"#,
            r#"term = ["always"]"#,
            r#"trust = [["/projects"]]"#,
            r#"upstream = [["https://example.com/{sha256}"]]"#,
            row,
            replacement,
        ] {
            let err = parse_config_str(input).unwrap_err().to_string();
            assert!(
                err.contains("invalid type: sequence, expected a table"),
                "{input}: {err}"
            );
        }
    }

    #[test]
    fn target_conditioned_table_is_rejected_clearly() {
        let err = parse_config_str(
            r#"
            [target.'cfg(os = "linux")'.toolchain]
            cxx = "clang++"
            "#,
        )
        .unwrap_err();
        match err {
            ConfigParseError::TargetConditionedNotSupported { table } => {
                assert_eq!(table, "cfg(os = \"linux\")");
            }
            other => panic!("expected TargetConditionedNotSupported, got {other:?}"),
        }
    }

    /// A config file that still carries the removed table is refused,
    /// whatever the table holds, with the error that says what to do.
    #[test]
    fn the_removed_system_provided_table_is_refused() {
        for body in ["pkg-config = \"zlib\"", "anything = 1"] {
            let err = parse_config_str(&format!("[system-provided.\"acme/zlib\"]\n{body}\n"))
                .unwrap_err();
            assert_eq!(err, ConfigParseError::SystemProvidedRemoved);
        }
    }

    #[test]
    fn patch_table_parses_path_entry() {
        let parsed = parse_config_str(
            r#"
            [patch]
            fmt = { path = "../fmt" }
            "#,
        )
        .unwrap();
        assert_eq!(parsed.patches.len(), 1);
        let key = PackageName::new("fmt").unwrap();
        match parsed.patches.get(&key) {
            Some(PatchSource::Path { path }) => assert_eq!(path, &Utf8PathBuf::from("../fmt")),
            other => panic!("expected Path patch, got {other:?}"),
        }
    }

    #[test]
    fn patch_table_rejects_unknown_field() {
        let err = parse_config_str(
            r#"
            [patch]
            fmt = { branch = "main" }
            "#,
        )
        .unwrap_err();
        // `deny_unknown_fields` on the row catches `branch`.
        assert_matches!(err, ConfigParseError::Toml(_));
    }

    #[test]
    fn source_replacement_parses_index_path_target() {
        let parsed = parse_config_str(
            r#"
            [source-replacement]
            "https://example.com/index" = { index-path = "../mirror" }
            "#,
        )
        .unwrap();
        assert_eq!(parsed.source_replacements.len(), 1);
        let original = SourceLocator::IndexUrl {
            url: "https://example.com/index".into(),
        };
        let replacement = parsed
            .source_replacements
            .get(&original)
            .expect("entry present");
        assert_matches!(
            replacement,
            SourceLocator::IndexPath { path } if path == &Utf8PathBuf::from("../mirror")
        );
    }

    #[test]
    fn source_replacement_maps_each_absent_blank_or_set_target_pair() {
        use cabin_core::SourceReplacementError::{AmbiguousReplacement, MissingReplacement};

        let key = "https://example.com/index";
        let missing = Err(MissingReplacement {
            original: key.into(),
        });
        // A blank key still counts as present for the both-keys check.
        let ambiguous = Err(AmbiguousReplacement {
            original: key.into(),
        });
        let path = Ok(SourceLocator::IndexPath {
            path: Utf8PathBuf::from("../mirror"),
        });
        let url = Ok(SourceLocator::IndexUrl {
            url: "https://mirror.example.com/index".into(),
        });
        let cases = [
            ("", missing.clone()),
            (r#"index-path = " ""#, missing.clone()),
            (r#"index-url = " ""#, missing),
            (r#"index-path = "../mirror""#, path),
            (r#"index-url = "https://mirror.example.com/index""#, url),
            (r#"index-path = " ", index-url = " ""#, ambiguous.clone()),
            (
                r#"index-path = " ", index-url = "https://mirror.example.com/index""#,
                ambiguous.clone(),
            ),
            (
                r#"index-path = "../mirror", index-url = " ""#,
                ambiguous.clone(),
            ),
            (
                r#"index-path = "../mirror", index-url = "https://mirror.example.com/index""#,
                ambiguous,
            ),
        ];
        let original = SourceLocator::IndexUrl { url: key.into() };
        for (row, expected) in cases {
            let text = format!("[source-replacement]\n\"{key}\" = {{ {row} }}\n");
            let actual = match parse_config_str(&text) {
                Ok(parsed) => Ok(parsed.source_replacements[&original].clone()),
                Err(ConfigParseError::InvalidSourceReplacement { source, .. }) => Err(source),
                Err(other) => panic!("{row}: unexpected error {other:?}"),
            };
            assert_eq!(actual, expected, "{row}");
        }
    }

    #[test]
    fn source_replacement_rejects_credentials_in_original() {
        let err = parse_config_str(
            r#"
            [source-replacement]
            "https://user:pw@example.com/index" = { index-path = "../mirror" }
            "#,
        )
        .unwrap_err();
        let message = crate::error::error_chain(&err);
        assert!(
            message.contains("must not contain credentials"),
            "expected credential rejection, got: {message}"
        );
        assert!(
            !message.contains("user:pw"),
            "credentials must be redacted from error, got: {message}"
        );
    }

    #[test]
    fn source_replacement_key_with_credentials_is_refused_when_mistyped() {
        for key in [
            "https:/user:pw@example.com/index",
            "https:/user:pw@not a host/index",
            "url: https://user:pw@example.com/index",
        ] {
            let err = parse_config_str(&format!(
                "[source-replacement]\n'{key}' = {{ index-path = '../mirror' }}"
            ))
            .unwrap_err();
            let message = crate::error::error_chain(&err);
            assert!(
                message.contains("must not contain credentials"),
                "{message}"
            );
            assert!(!message.contains("user:pw"), "{message}");
        }
    }

    #[test]
    fn source_replacement_key_may_be_a_path_with_an_at_sign() {
        for key in ["me@work/index", "/srv/me@work", r"C:\me@work\index"] {
            let parsed = parse_config_str(&format!(
                "[source-replacement]\n'{key}' = {{ index-path = '../mirror' }}"
            ))
            .unwrap();
            let original = SourceLocator::IndexPath { path: key.into() };
            assert!(parsed.source_replacements.contains_key(&original), "{key}");
        }
    }

    #[test]
    fn source_replacement_rejects_credentials_in_replacement_url() {
        let err = parse_config_str(
            r#"
            [source-replacement]
            "https://example.com/index" = { index-url = "https://user:pw@mirror.example.com/index" }
            "#,
        )
        .unwrap_err();
        let message = crate::error::error_chain(&err);
        assert!(
            message.contains("must not contain credentials"),
            "expected credential rejection, got: {message}"
        );
        assert!(
            !message.contains("user:pw"),
            "credentials must be redacted from error, got: {message}"
        );
        // The entry is identified by its table key, like every
        // other source-replacement error, so the user knows which
        // row to fix.
        assert!(
            message.contains("https://example.com/index"),
            "error must name the offending entry by key, got: {message}"
        );
    }

    #[test]
    fn source_replacement_rejects_unknown_field() {
        // Generic coverage that `deny_unknown_fields` on a
        // `[source-replacement]` row rejects unknown keys.
        let err = parse_config_str(
            r#"
            [source-replacement]
            "https://example.com/index" = { not-a-real-key = "x" }
            "#,
        )
        .unwrap_err();
        assert_matches!(err, ConfigParseError::Toml(_));
    }

    #[test]
    fn term_color_auto_is_captured() {
        let parsed = parse_config_str(
            r#"
            [term]
            color = "auto"
            "#,
        )
        .unwrap();
        assert_eq!(parsed.term.unwrap().color, Some(ColorChoice::Auto));
    }

    #[test]
    fn term_color_always_and_never_round_trip() {
        for (raw, expected) in [
            ("always", ColorChoice::Always),
            ("never", ColorChoice::Never),
        ] {
            let body = format!(
                r#"
                [term]
                color = "{raw}"
                "#
            );
            let parsed = parse_config_str(&body).unwrap();
            assert_eq!(parsed.term.unwrap().color, Some(expected));
        }
    }

    #[test]
    fn term_color_unknown_value_is_rejected() {
        let err = parse_config_str(
            r#"
            [term]
            color = "sometimes"
            "#,
        )
        .unwrap_err();
        match err {
            ConfigParseError::InvalidTermColor(inner) => {
                assert_eq!(inner.value, "sometimes");
            }
            other => panic!("expected InvalidTermColor, got {other:?}"),
        }
    }

    #[test]
    fn trusted_projects_must_be_absolute() {
        let root = if cfg!(windows) { r"C:\src" } else { "/src" };
        let parsed = parse_config_str(&format!("[trust]\nprojects = ['{root}']\n")).unwrap();
        assert_eq!(parsed.trusted_projects, Some(vec![Utf8PathBuf::from(root)]));
        let err = parse_config_str("[trust]\nprojects = ['src']\n").unwrap_err();
        assert_matches!(
            &err,
            ConfigParseError::RelativeTrustedProject { path } if path == "src",
            "{err}"
        );
    }

    #[test]
    fn term_color_unknown_field_is_rejected_by_serde() {
        let err = parse_config_str(
            r"
            [term]
            unicode = true
            ",
        )
        .unwrap_err();
        // `deny_unknown_fields` on `[term]` rejects every key
        // except the documented set (`color`, `verbose`,
        // `quiet`).  The serde-level rejection surfaces as a TOML
        // error.
        assert_matches!(err, ConfigParseError::Toml(_));
    }

    #[test]
    fn term_verbose_true_yields_verbose_level() {
        let parsed = parse_config_str("[term]\nverbose = true\n").unwrap();
        assert_eq!(
            parsed.term.unwrap().verbosity,
            Some(cabin_core::Verbosity::Verbose)
        );
    }

    #[test]
    fn term_quiet_true_yields_quiet_level() {
        let parsed = parse_config_str("[term]\nquiet = true\n").unwrap();
        assert_eq!(
            parsed.term.unwrap().verbosity,
            Some(cabin_core::Verbosity::Quiet)
        );
    }

    #[test]
    fn term_verbose_and_quiet_both_true_is_rejected() {
        let err = parse_config_str(
            r"[term]
verbose = true
quiet = true
",
        )
        .unwrap_err();
        assert_matches!(err, ConfigParseError::InvalidTermVerbosityCombination);
    }

    #[test]
    fn term_verbose_false_falls_back_to_unset() {
        let parsed = parse_config_str(
            r"[term]
verbose = false
quiet = false
",
        )
        .unwrap();
        assert_eq!(parsed.term.unwrap().verbosity, None);
    }

    #[test]
    fn auth_token_credential_keys_are_rejected_with_dedicated_error() {
        for key in ["auth", "credentials", "tokens", "token", "registries"] {
            let body = format!("[{key}]\nfoo = \"bar\"\n");
            let err = parse_config_str(&body).unwrap_err();
            match err {
                ConfigParseError::UnsupportedAuthKey { key: rejected } => {
                    assert_eq!(rejected, key, "expected {key} in error, got {rejected}");
                }
                other => panic!("expected UnsupportedAuthKey for `{key}`, got {other:?}"),
            }
        }
    }

    #[test]
    fn build_jobs_positive_integer_parses() {
        let parsed = parse_config_str("[build]\njobs = 4\n").unwrap();
        let jobs = parsed.build.jobs.expect("jobs parsed");
        assert_eq!(jobs.get(), 4);
    }

    #[test]
    fn build_jobs_zero_is_rejected() {
        let err = parse_config_str("[build]\njobs = 0\n").unwrap_err();
        match err {
            ConfigParseError::InvalidBuildJobs { value } => assert_eq!(value, "0"),
            other => panic!("expected InvalidBuildJobs, got {other:?}"),
        }
    }

    #[test]
    fn build_jobs_negative_is_rejected() {
        let err = parse_config_str("[build]\njobs = -2\n").unwrap_err();
        match err {
            ConfigParseError::InvalidBuildJobs { value } => assert_eq!(value, "-2"),
            other => panic!("expected InvalidBuildJobs, got {other:?}"),
        }
    }

    #[test]
    fn build_jobs_non_integer_is_rejected_by_serde() {
        let err = parse_config_str("[build]\njobs = \"many\"\n").unwrap_err();
        assert_matches!(err, ConfigParseError::Toml(_));
    }

    #[test]
    fn build_jobs_missing_yields_none() {
        let parsed = parse_config_str("[build]\nprofile = \"dev\"\n").unwrap();
        assert!(parsed.build.jobs.is_none());
    }

    #[test]
    fn gc_table_parses_and_validates() {
        let parsed = parse_config_str(
            r#"[gc]
auto = false
max-age = 7
max-size = "2 GiB"
"#,
        )
        .unwrap();
        assert_eq!(
            parsed.gc,
            ParsedGc {
                auto: Some(false),
                max_age: NonZeroU32::new(7),
                max_size: Some(2 << 30),
            }
        );
        for bad in ["max-age = 0", "max-age = -3", "max-age = 4294967296"] {
            let err = parse_config_str(&format!("[gc]\n{bad}\n")).unwrap_err();
            assert_matches!(
                err,
                ConfigParseError::InvalidGcMaxAge { .. },
                "{bad}: {err}"
            );
        }
        let err = parse_config_str("[gc]\nmax-size = \"lots\"\n").unwrap_err();
        assert_matches!(err, ConfigParseError::InvalidGcMaxSize(_), "{err}");
    }

    #[test]
    fn resolver_incompatible_standards_parses_both_values() {
        for (raw, expected) in [
            ("allow", IncompatibleStandards::Allow),
            ("fallback", IncompatibleStandards::Fallback),
        ] {
            let body = format!("[resolver]\nincompatible-standards = \"{raw}\"\n");
            let parsed = parse_config_str(&body).unwrap();
            assert_eq!(parsed.resolver.incompatible_standards, Some(expected));
        }
    }

    #[test]
    fn resolver_incompatible_standards_missing_yields_none() {
        let parsed = parse_config_str("[build]\nprofile = \"dev\"\n").unwrap();
        assert!(parsed.resolver.incompatible_standards.is_none());
    }

    #[test]
    fn resolver_incompatible_standards_unknown_value_is_rejected() {
        let err = parse_config_str("[resolver]\nincompatible-standards = \"warn\"\n").unwrap_err();
        match err {
            ConfigParseError::InvalidIncompatibleStandards(inner) => {
                assert_eq!(inner.value, "warn");
            }
            other => panic!("expected InvalidIncompatibleStandards, got {other:?}"),
        }
    }

    #[test]
    fn resolver_unknown_field_is_rejected_by_serde() {
        let err = parse_config_str("[resolver]\nprefer = \"newest\"\n").unwrap_err();
        assert_matches!(err, ConfigParseError::Toml(_));
    }

    /// A misspelled key must not leave its setting at the default in
    /// silence.
    #[test]
    fn every_table_refuses_a_key_that_it_does_not_have() {
        for table in [
            "[registry]\nindex-path = \"index\"\n",
            "[paths]\n",
            "[build]\n",
            "[gc]\n",
            "[resolver]\n",
            "[toolchain]\n",
            "[term]\n",
            "[trust]\n",
            "[upstream]\nmirrors = []\n",
            "[patch.dep]\npath = \"dep\"\n",
            "[source-replacement.\"https://example.com\"]\nindex-path = \"index\"\n",
        ] {
            parse_config_str(table).unwrap();
            let refused = parse_config_str(&format!("{table}zebra = true\n")).unwrap_err();
            let message = crate::error::error_chain(&refused);
            let mut words = message.split(|c: char| !c.is_alphanumeric());
            assert!(words.any(|word| word == "zebra"), "{table}: {message}");
        }
    }

    #[test]
    fn a_blank_value_is_refused_under_its_own_key() {
        for (text, expected) in [
            (
                "[registry]\nindex-path = \"\"",
                ConfigParseError::EmptyIndexPath,
            ),
            (
                "[registry]\nindex-path = \" \\t\"",
                ConfigParseError::EmptyIndexPath,
            ),
            (
                "[registry]\nindex-url = \"\"",
                ConfigParseError::EmptyIndexUrl,
            ),
            (
                "[registry]\nindex-url = \" \\t\"",
                ConfigParseError::EmptyIndexUrl,
            ),
            (
                "[paths]\nbuild-dir = \"\"",
                ConfigParseError::EmptyPath { key: "build-dir" },
            ),
            (
                "[toolchain]\ncc = \" \"",
                ConfigParseError::EmptyToolSpec { key: "cc" },
            ),
            (
                "[toolchain]\nar = \" \"",
                ConfigParseError::EmptyToolSpec { key: "ar" },
            ),
        ] {
            assert_eq!(parse_config_str(text).unwrap_err(), expected, "{text}");
        }
        parse_config_str("[build]\nprofile = \" \\t\"").unwrap_err();
        assert_eq!(parse_config_str("[registry]").unwrap().registry, None);
    }

    /// The first refused counts would be 0 and 1 in 32 bits.
    #[test]
    fn a_job_count_is_never_cut_to_fit() {
        let jobs = |count: u64| parse_config_str(&format!("[build]\njobs = {count}"));
        let largest = jobs(4_294_967_295).unwrap().build.jobs.unwrap();
        assert_eq!(largest.get(), u32::MAX);
        for count in [4_294_967_296, 4_294_967_297] {
            let value = count.to_string();
            assert_eq!(
                jobs(count).unwrap_err(),
                ConfigParseError::InvalidBuildJobs { value }
            );
        }
    }

    #[test]
    fn a_patch_without_a_package_or_a_path_is_refused() {
        let refused = |row: &str| parse_config_str(&format!("[patch]\n{row}")).unwrap_err();
        assert_matches!(
            refused("\"not a name\" = { path = \"dep\" }"),
            ConfigParseError::InvalidPatchPackageName(_)
        );
        for source in ["", "path = \"\"", "path = \" \""] {
            let package = "acme/dep".to_owned();
            assert_eq!(
                refused(&format!("\"acme/dep\" = {{ {source} }}")),
                ConfigParseError::InvalidPatch {
                    package: package.clone(),
                    source: cabin_core::PatchValidationError::MissingSource { package },
                },
                "{source}"
            );
        }
    }

    /// What a project may not lead to the network on Windows.  A bare tool
    /// name, a URL and a runner's arguments are no paths.
    #[test]
    fn every_declared_path_is_listed() {
        let parsed = parse_config_str(
            r#"
            [registry]
            index-path = "index"
            [paths]
            cache-dir = "cache"
            build-dir = "out"
            [build]
            compiler-wrapper = "./wrapper"
            [toolchain]
            cc = "./cc"
            cxx = "./cxx"
            ar = "./ar"
            [patch]
            dep = { path = "dep" }
            other = { path = "fork" }
            [source-replacement]
            "/original" = { index-path = "mirror" }
            "https://example.com/a" = { index-url = "https://example.com/b" }
            "https://example.com/c" = { index-path = "second" }
            [runner]
            aarch64-unknown-linux-gnu = ["./run", "./argument"]
            riscv64gc-unknown-linux-gnu = ["./qemu"]
            [sysroot]
            aarch64-unknown-linux-gnu = "arm"
            riscv64gc-unknown-linux-gnu = "riscv"
            "#,
        )
        .unwrap();
        let mut paths = parsed.declared_paths().collect::<Vec<_>>();
        paths.sort_unstable();
        assert_eq!(
            paths,
            [
                "./ar",
                "./cc",
                "./cxx",
                "./qemu",
                "./run",
                "./wrapper",
                "/original",
                "arm",
                "cache",
                "dep",
                "fork",
                "index",
                "mirror",
                "out",
                "riscv",
                "second"
            ]
        );
        let names = parse_config_str(
            r#"
            [registry]
            index-url = "https://example.com"
            [build]
            compiler-wrapper = "ccache"
            [toolchain]
            cc = "cc"
            "#,
        )
        .unwrap();
        assert_eq!(names.declared_paths().count(), 0);
    }
}
