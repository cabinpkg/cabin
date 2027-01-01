//! Typed source-replacement model.
//!
//! A *source replacement* redirects one supported index source
//! to another supported index source for the duration of one
//! Cabin invocation.  The mapping is local config policy - it
//! never enters published package metadata, never affects the
//! resolver for downstream consumers, and only swaps existing
//! source kinds (local filesystem index, sparse-HTTP index).
//!
//! Public syntax (config-only):
//!
//! ```toml
//! [source-replacement]
//! "https://example.com/index" = { index-path = "../mirror" }
//! ```
//!
//! The parser converts the table into a [`SourceReplacementSettings`]
//! collection with stable ordering.  Resolution walks the chain
//! once with cycle detection so a misconfigured chain like
//! `A -> B -> A` surfaces a clear error before the resolver
//! ever opens an index.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use camino::{Utf8Path, Utf8PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use vstd::prelude::*;

use crate::ConfigValueSource;

/// Stable, typed identifier for one supported source/index.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum SourceLocator {
    /// Local filesystem index.  A `[source-replacement]` target
    /// carries the path as written until
    /// [`SourceReplacementSettings::resolve`] joins it onto its
    /// declaring config file's directory.
    IndexPath { path: Utf8PathBuf },
    /// Sparse-HTTP index.  Carries the URL verbatim; `cabin-config`
    /// rejects credential-bearing URLs at parse time so credentials
    /// never leak into the effective configuration.
    IndexUrl { url: String },
}

impl SourceLocator {
    /// Stable lower-case label used in metadata output.  Matches
    /// the serde `kind` tag.
    pub fn kind_key(&self) -> &'static str {
        match self {
            SourceLocator::IndexPath { .. } => "index-path",
            SourceLocator::IndexUrl { .. } => "index-url",
        }
    }

    /// Stable display string the user can recognize in errors
    /// and metadata output.
    pub fn display(&self) -> String {
        match self {
            SourceLocator::IndexPath { path } => path.as_str().to_owned(),
            SourceLocator::IndexUrl { url } => url.clone(),
        }
    }
}

impl fmt::Display for SourceLocator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display())
    }
}

/// One source-replacement declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceReplacementEntry {
    pub original: SourceLocator,
    pub replacement: SourceLocator,
    /// Provenance label used by `cabin metadata`.  Always a
    /// config-flavor variant - source replacements live in the
    /// config layer.
    pub provenance: ConfigValueSource,
    /// Directory of the config file that declared this entry.
    pub base: Utf8PathBuf,
}

impl SourceReplacementEntry {
    /// The replacement, a path joined to [`Self::base`].
    ///
    /// Verus has no specification of `Utf8Path`;
    /// `resolve_walks_a_single_hop` covers it.
    fn target(&self) -> SourceLocator {
        match &self.replacement {
            SourceLocator::IndexPath { path } => SourceLocator::IndexPath {
                path: self.base.join(path),
            },
            url @ SourceLocator::IndexUrl { .. } => url.clone(),
        }
    }
}

/// A key that did not apply only because of how it is spelled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MisspelledKey<'a> {
    pub entry: &'a SourceReplacementEntry,
    /// The source of the chain that the key names.
    pub source: SourceLocator,
    /// Whether that source is the target of a replacement, whose spelling
    /// the key has to repeat.  `false` for the source the chain starts at.
    pub replaced: bool,
}

/// Collection of source-replacement entries plus typed
/// resolution / cycle detection.
///
/// Built by `cabin-config`'s merger: for each `original`, the
/// highest-precedence config file's entry wins, as for every other
/// config setting.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceReplacementSettings {
    /// `(original -> entry)` keyed by the source being
    /// replaced.  `BTreeMap` keeps iteration deterministic for
    /// metadata + lockfile serialization.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub entries: BTreeMap<SourceLocator, SourceReplacementEntry>,
}

impl SourceReplacementSettings {
    /// Whether the table carries no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Resolve `initial` through the replacement chain.  Returns
    /// the terminal source plus every `original` walked through,
    /// in walk order.  Hops match replacements as written; a
    /// terminal `IndexPath` replacement then joins its entry's `base`.
    ///
    /// Verus has no specification of the order of the map's keys;
    /// `resolve_walks_a_chain_until_terminal` covers which entry's `base`
    /// counts, and `resolve_rejects_two_hop_cycle` the end of a loop.
    ///
    /// # Errors
    /// Returns [`SourceReplacementError::Cycle`] when the replacement chain
    /// revisits a source, carrying the hop list up to and including the
    /// repeated entry.
    pub fn resolve(
        &self,
        initial: &SourceLocator,
    ) -> Result<SourceReplacementResolution, SourceReplacementError> {
        let mut current = initial.clone();
        let mut visited: BTreeSet<SourceLocator> = BTreeSet::new();
        let mut hops: Vec<SourceLocator> = Vec::new();
        let mut last: Option<&SourceReplacementEntry> = None;
        loop {
            if !visited.insert(current.clone()) {
                hops.push(current);
                return Err(SourceReplacementError::Cycle { hops });
            }
            let Some(entry) = self.entries.get(&current) else {
                return Ok(SourceReplacementResolution {
                    resolved: last.map_or(current, SourceReplacementEntry::target),
                    hops,
                });
            };
            hops.push(entry.original.clone());
            current = entry.replacement.clone();
            last = Some(entry);
        }
    }

    /// The keys that `found`, a result of [`Self::resolve`], did not use
    /// only because of their spelling: each names a source of the chain,
    /// and if it were written like that source, the chain would have
    /// another end.  So a key that would then lead back into the chain is
    /// right as it is, and one that would lose to the key in use makes no
    /// difference.  `self` no longer holds a rule that a higher config
    /// level overrides, so such a rule plays no part.
    ///
    /// Verus proves `is_mistake`, but has no specification of the order of
    /// the map's keys.
    /// `only_a_key_that_would_change_the_chain_is_misspelled` and
    /// `a_path_is_named_by_its_place_and_matched_as_written` cover what it
    /// is given.
    pub fn misspelled(&self, found: &SourceReplacementResolution) -> Vec<MisspelledKey<'_>> {
        let first = found.hops.first().unwrap_or(&found.resolved);
        // Each source of the chain: as a key has to spell it, where it is,
        // and whether it is the target of a replacement.
        let mut sources = vec![(first.clone(), first.clone(), false)];
        for hop in &found.hops {
            let entry = &self.entries[hop];
            sources.push((entry.replacement.clone(), entry.target(), true));
        }
        let changes = |entry: &SourceReplacementEntry, source: &SourceLocator| {
            let mut corrected = self.clone();
            corrected.entries.remove(&entry.original);
            let used = corrected.entries.insert(source.clone(), entry.clone());
            let end = corrected.resolve(first).ok();
            is_mistake(
                used.map(|used| used.provenance),
                entry.provenance,
                end.map(|end| end.resolved != found.resolved),
            )
        };
        let unused = self.entries.values();
        unused
            .filter(|entry| !found.hops.contains(&entry.original))
            .filter_map(|entry| {
                let (_, source, replaced) = sources.iter().find(|(written, place, _)| {
                    same_place(&entry.original, &entry.base, place) && changes(entry, written)
                })?;
                Some(MisspelledKey {
                    entry,
                    source: source.clone(),
                    replaced: *replaced,
                })
            })
            .collect()
    }
}

verus! {

/// Whether a key that names a source in another spelling should have been
/// spelled like it.  `used` is the config level of the key that applies
/// there now: only a key of a higher level would take its place.
/// `other_end` tells whether the chain then ends at another source, and is
/// `None` for a cycle.
fn is_mistake(
    used: Option<ConfigValueSource>, key: ConfigValueSource, other_end: Option<bool>,
) -> (mistake: bool)
    ensures
        mistake == (other_end == Some(true) && (used matches Some(used) ==> (used as int) < (key as int))),
{
    let applies = match used {
        Some(used) => (used as u8) < (key as u8),
        None => true,
    };
    applies && matches!(other_end, Some(true))
}

} // verus!

/// Whether `key`, from a config file in `base`, names the same index as
/// `source`.  URLs may differ in the scheme, in the letter case
/// of the host and in `/` at the end.  A host with other than ASCII
/// letters is not recognized under a scheme that `url` does not know.  A
/// relative key starts at `base`, or at the current directory like a
/// relative `source`.  Paths are compared without looking at the file
/// system: an untrusted project's config can name a network share, which
/// must not be opened.
///
/// Outside Verus, which has no specification of `Url` or `Path`;
/// `misspelled_keys_name_the_index_in_another_spelling` covers each part.
fn same_place(key: &SourceLocator, base: &Utf8Path, source: &SourceLocator) -> bool {
    match (key, source) {
        (SourceLocator::IndexUrl { url: key }, SourceLocator::IndexUrl { url }) => {
            let (Ok(key), Ok(url)) = (url::Url::parse(key), url::Url::parse(url)) else {
                return false;
            };
            // Parsing lowercases only the host of a scheme that it knows.
            let host = |url: &url::Url| url.host_str().map(str::to_ascii_lowercase);
            let path = |url: &url::Url| url.path().trim_end_matches('/').to_owned();
            host(&key) == host(&url)
                && (key.port() == url.port()
                    || key.port_or_known_default() == url.port_or_known_default())
                && path(&key) == path(&url)
                && key.query() == url.query()
        }
        (SourceLocator::IndexPath { path: key }, SourceLocator::IndexPath { path }) => {
            let place = |path: &Utf8Path| {
                let path = std::path::absolute(path).ok()?;
                Some(cabin_fs::without_dot_dots(&path))
            };
            let index = place(path);
            place(&base.join(key)) == index || path.is_relative() && place(key) == index
        }
        _ => false,
    }
}

/// Result of walking the replacement chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceReplacementResolution {
    /// Terminal source (the value the caller should
    /// open).  Equals the `initial` argument when no replacement
    /// applied.
    pub resolved: SourceLocator,
    /// Every `original` Cabin walked through, in order.  Empty
    /// when `initial` was already terminal.
    pub hops: Vec<SourceLocator>,
}

impl SourceReplacementResolution {
    /// Whether the key of `entry` names the terminal source, however it
    /// is spelled.
    pub fn is_named_by(&self, entry: &SourceReplacementEntry) -> bool {
        same_place(&entry.original, &entry.base, &self.resolved)
    }
}

/// Errors produced while parsing / resolving source
/// replacements.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SourceReplacementError {
    /// The entry declares neither `index-path` nor `index-url`, or
    /// its only replacement key is empty or whitespace-only.
    #[error(
        "source replacement for `{original}` is missing a replacement; expected `index-path = \"...\"` or `index-url = \"...\"`"
    )]
    MissingReplacement { original: String },

    /// Both `index-path` and `index-url` were declared on the
    /// same entry.  A single replacement entry may only redirect
    /// to one source.
    #[error(
        "source replacement for `{original}` declares both `index-path` and `index-url`; pick exactly one"
    )]
    AmbiguousReplacement { original: String },

    /// A URL (either the original or the replacement) carried
    /// `userinfo` (e.g., `https://user:pass@example.com/...`).
    /// Cabin's source-replacement model does not handle
    /// credentials, so a URL with `userinfo` is rejected before
    /// it can flow into log output or the lockfile.  The `url`
    /// field is expected to be redacted (`***` in place of
    /// userinfo) by the constructor so error rendering never
    /// echoes the secret back to stderr / logs.
    #[error("source replacement URL `{url}` must not contain credentials")]
    CredentialsInUrl { url: String },

    /// A replacement chain looped back to a previously-visited
    /// source.
    #[error("source replacement cycle detected: {chain}", chain = format_chain(hops))]
    Cycle { hops: Vec<SourceLocator> },
}

fn format_chain(hops: &[SourceLocator]) -> String {
    let hops: Vec<String> = hops.iter().map(SourceLocator::display).collect();
    hops.join(" -> ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    fn entry(original: SourceLocator, replacement: SourceLocator) -> SourceReplacementEntry {
        SourceReplacementEntry {
            original,
            replacement,
            provenance: ConfigValueSource::WorkspaceConfig,
            base: Utf8PathBuf::from("/ws/.cabin"),
        }
    }

    fn url(s: &str) -> SourceLocator {
        SourceLocator::IndexUrl { url: s.to_owned() }
    }

    fn path(s: &str) -> SourceLocator {
        SourceLocator::IndexPath {
            path: Utf8PathBuf::from(s),
        }
    }

    #[test]
    fn resolve_passes_terminal_source_through_unchanged() {
        let settings = SourceReplacementSettings::default();
        let target = url("https://example.com/index");
        let res = settings.resolve(&target).unwrap();
        assert_eq!(res.resolved, target);
        assert!(res.hops.is_empty());
    }

    #[test]
    fn resolve_walks_a_single_hop() {
        let mut settings = SourceReplacementSettings::default();
        let original = url("https://example.com/index");
        let replacement = path("../mirror");
        settings.entries.insert(
            original.clone(),
            entry(original.clone(), replacement.clone()),
        );
        let res = settings.resolve(&original).unwrap();
        assert_eq!(res.resolved, path("/ws/.cabin/../mirror"));
        assert_eq!(res.hops, vec![original]);
    }

    #[test]
    fn resolve_walks_a_chain_until_terminal() {
        let mut settings = SourceReplacementSettings::default();
        let a = url("https://example.com/a");
        let b = url("https://example.com/b");
        let c = path("../local");
        // The first hop comes from another config file: only the
        // terminal hop's directory anchors the path.
        let first = SourceReplacementEntry {
            base: Utf8PathBuf::from("/home/.config/cabin"),
            ..entry(a.clone(), b.clone())
        };
        settings.entries.insert(a.clone(), first);
        settings
            .entries
            .insert(b.clone(), entry(b.clone(), c.clone()));
        let res = settings.resolve(&a).unwrap();
        assert_eq!(res.resolved, path("/ws/.cabin/../local"));
        assert_eq!(res.hops, vec![a, b]);
    }

    #[test]
    fn resolve_rejects_two_hop_cycle() {
        let mut settings = SourceReplacementSettings::default();
        let a = url("https://example.com/a");
        let b = url("https://example.com/b");
        settings
            .entries
            .insert(a.clone(), entry(a.clone(), b.clone()));
        settings.entries.insert(b.clone(), entry(b, a.clone()));
        let err = settings.resolve(&a).unwrap_err();
        assert_eq!(
            err.to_string(),
            "source replacement cycle detected: https://example.com/a -> \
             https://example.com/b -> https://example.com/a"
        );
        match err {
            SourceReplacementError::Cycle { hops } => {
                let display: Vec<String> = hops.iter().map(SourceLocator::display).collect();
                assert_eq!(
                    display,
                    vec![
                        "https://example.com/a".to_owned(),
                        "https://example.com/b".to_owned(),
                        "https://example.com/a".to_owned(),
                    ]
                );
            }
            other => panic!("expected Cycle, got {other:?}"),
        }
    }

    #[test]
    fn resolve_detects_self_loop() {
        let mut settings = SourceReplacementSettings::default();
        let a = url("https://example.com/a");
        settings
            .entries
            .insert(a.clone(), entry(a.clone(), a.clone()));
        let err = settings.resolve(&a).unwrap_err();
        assert_matches!(err, SourceReplacementError::Cycle { .. });
    }

    #[test]
    fn misspelled_keys_name_the_index_in_another_spelling() {
        let index = "https://example.com/index";
        let here = |name| {
            let path = std::path::absolute(name).unwrap();
            path.to_str().unwrap().to_owned()
        };
        for (key, source, misspelled) in [
            (url("https://example.com/index/"), url(index), true),
            (url(index), url("https://example.com/index/"), true),
            (url("https://Example.COM/index"), url(index), true),
            (url("http://example.com/index"), url(index), true),
            (url("htps://Example.com/index"), url(index), true),
            (url("https://example.com/index?a"), url(index), false),
            (url("https://example.com/Index"), url(index), false),
            (url("https://example.com/"), url(index), false),
            (url("https://example.com:8080/index"), url(index), false),
            (url("http://example.com:80/index"), url(index), true),
            (
                url("https://example.com:80/index"),
                url("http://example.com:80/index"),
                true,
            ),
            (url("http://example.com:443/index"), url(index), true),
            (url("https://example.org/index"), url(index), false),
            (url("https:/not a host"), url("https:/not a host/"), false),
            (path("../reg"), path("/ws/.cabin/../reg"), true),
            (path("/ws/reg"), path("/ws/.cabin/../reg"), true),
            (path("./reg"), path("reg"), true),
            // It names that directory only for a run from here.
            (path("reg"), path(&here("reg")), false),
            (path("../other"), path("/ws/.cabin/../reg"), false),
            (path("index"), url(index), false),
        ] {
            let mut settings = SourceReplacementSettings::default();
            let rule = entry(key.clone(), url("https://mirror.example.com"));
            settings.entries.insert(key.clone(), rule.clone());
            let found = settings.resolve(&source).unwrap();
            assert_eq!(found.hops, [], "{key} is not {source} as written");
            let expected = MisspelledKey {
                entry: &rule,
                source: source.clone(),
                replaced: false,
            };
            let expected = if misspelled { vec![expected] } else { vec![] };
            assert_eq!(settings.misspelled(&found), expected, "{key} for {source}");
        }
    }

    /// The chain of the user's config is `b`, `a`, `a/`.
    #[test]
    fn only_a_key_that_would_change_the_chain_is_misspelled() {
        let at = |name: &str| url(&format!("https://example.com/{name}"));
        let http = |name: &str| url(&format!("http://example.com/{name}"));
        let (user, workspace, project, explicit) = (
            ConfigValueSource::UserConfig,
            ConfigValueSource::WorkspaceConfig,
            ConfigValueSource::PackageConfig,
            ConfigValueSource::ExplicitConfig,
        );
        for (level, rules, names) in [
            // It leads to the end, back into the chain, or there later.
            (user, vec![(at("a//"), at("a/"))], None),
            (user, vec![(at("a//"), at("b"))], None),
            (user, vec![(at("a//"), at("c")), (at("c"), at("a"))], None),
            // It names no source of the chain.
            (project, vec![(at("c"), at("d"))], None),
            // It leads on, even to a place that only looks the same.
            (user, vec![(at("a//"), at("c"))], Some((at("a/"), true))),
            (user, vec![(http("a/"), at("a//"))], Some((at("a/"), true))),
            (user, vec![(http("a/"), http("a/"))], Some((at("a/"), true))),
            // Written like `b`, it loses to that key or takes its place.
            (user, vec![(at("b/"), at("c"))], None),
            (project, vec![(at("b/"), at("c"))], Some((at("b"), false))),
            (workspace, vec![(at("b/"), at("c"))], Some((at("b"), false))),
            (explicit, vec![(at("b/"), at("c"))], Some((at("b"), false))),
            (project, vec![(at("b/"), at("a"))], None),
            (project, vec![(at("a//"), at("c"))], Some((at("a"), true))),
        ] {
            let mut settings = SourceReplacementSettings::default();
            let chain = [(at("b"), at("a")), (at("a"), at("a/"))].map(|rule| (user, rule));
            let rules = rules.into_iter().map(|rule| (level, rule));
            for (provenance, (key, to)) in chain.into_iter().chain(rules.clone()) {
                let rule = SourceReplacementEntry {
                    provenance,
                    ..entry(key.clone(), to)
                };
                settings.entries.insert(key, rule);
            }
            let found = settings.resolve(&at("b")).unwrap();
            assert_eq!((&found.resolved, found.hops.len()), (&at("a/"), 2));
            let rules: Vec<_> = rules.map(|(_, rule)| rule).collect();
            let expected = names.map(|(source, replaced)| (&rules[0].0, source, replaced));
            let keys = settings.misspelled(&found).into_iter();
            let keys: Vec<_> = keys
                .map(|it| (&it.entry.original, it.source, it.replaced))
                .collect();
            assert_eq!(keys, Vec::from_iter(expected), "{rules:?}");
        }

        // One that applied names the end, which it does not lead to.
        let mut settings = SourceReplacementSettings::default();
        for (key, to) in [(at("a"), at("c")), (at("c"), at("a/"))] {
            settings.entries.insert(key.clone(), entry(key, to));
        }
        let found = settings.resolve(&at("a")).unwrap();
        assert_eq!(settings.misspelled(&found), []);
    }

    /// A key matches a path as the replacement gives it, but it names the
    /// place where the directory of that config file puts it.
    #[test]
    fn a_path_is_named_by_its_place_and_matched_as_written() {
        let mut settings = SourceReplacementSettings::default();
        let index = url("https://example.com/index");
        for (key, to, base) in [
            (index.clone(), path("vendor"), "/home/.config/cabin"),
            (path("./vendor"), path("../mirror"), "/home/.config/cabin"),
            (
                path("/home/.config/cabin/vendor"),
                path("../mirror"),
                "/ws/.cabin",
            ),
            // Written like the replacement, it would lead to itself.
            (path("x/../vendor"), path("vendor"), "/home/.config/cabin"),
            // Another place.
            (path("x/../../vendor"), path("../mirror"), "/ws/.cabin"),
            (
                path(std::path::absolute("vendor").unwrap().to_str().unwrap()),
                path("../mirror"),
                "/ws/.cabin",
            ),
        ] {
            let rule = SourceReplacementEntry {
                base: base.into(),
                ..entry(key.clone(), to)
            };
            settings.entries.insert(key, rule);
        }
        let found = settings.resolve(&index).unwrap();
        assert_eq!(found.resolved, path("/home/.config/cabin/vendor"));
        let keys = settings.misspelled(&found).into_iter();
        let keys: Vec<_> = keys.map(|it| it.entry.original.display()).collect();
        assert_eq!(keys, ["/home/.config/cabin/vendor", "./vendor"]);
    }

    #[test]
    fn locator_kind_keys_round_trip_through_serde() {
        let path_locator = path("../mirror");
        let url_locator = url("https://example.com/index");
        for locator in [path_locator, url_locator] {
            let json = serde_json::to_string(&locator).unwrap();
            let echoed: SourceLocator = serde_json::from_str(&json).unwrap();
            assert_eq!(echoed, locator);
        }
    }
}
