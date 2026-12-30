use std::borrow::Cow;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::path::PathBuf;

use cabin_core::{Condition, PackageName};
use serde::Deserialize;

/// A loaded JSON package index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageIndex {
    /// Where the index was loaded from: the directory the file loader
    /// read, or the base URL of a sparse HTTP index.
    pub root: PathBuf,
    /// All known packages, keyed by name.  Sorted iteration is needed for
    /// deterministic resolver behavior, so a `BTreeMap` is used directly.
    pub packages: BTreeMap<PackageName, IndexEntry>,
}

impl PackageIndex {
    pub fn package(&self, name: &PackageName) -> Option<&IndexEntry> {
        self.packages.get(name)
    }
}

/// A single package's index entry: every published version plus its
/// metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexEntry {
    pub name: PackageName,
    /// Versions, keyed for fast lookup and deterministic iteration.
    pub versions: BTreeMap<semver::Version, VersionMetadata>,
    /// The versions whose entry this Cabin cannot read, such as one
    /// that uses a field of a later release.  Never a candidate, and
    /// apart from [`Self::versions`] so that no caller can take one for
    /// a version it knows everything about.
    pub unreadable: BTreeMap<semver::Version, UnreadableVersion>,
    /// The JSON document the entry was read from, when the index was
    /// opened to keep it (`keep_documents`).  A caller that copies
    /// package metadata copies this one: read again, the document
    /// could describe another state of the registry.
    pub document: Option<String>,
}

impl IndexEntry {
    /// Every published version, readable or not, and whether it is
    /// yanked.  In no order.
    pub fn published(&self) -> impl Iterator<Item = (&semver::Version, bool)> {
        let readable = self.versions.iter().map(|(v, meta)| (v, meta.yanked));
        readable.chain(self.unreadable.iter().map(|(v, it)| (v, it.yanked)))
    }

    /// The version the registry's catalog calls `latest`: the greatest
    /// one without a pre-release tag, which a `*` requirement selects,
    /// or the greatest pre-release when there is nothing else.  Yanked
    /// versions do not count, so `None` means every version is yanked.
    #[must_use]
    pub fn latest(&self) -> Option<ChosenVersion<'_>> {
        self.choose(|version, yanked| (!yanked).then(|| (version.pre.is_empty(), version.clone())))
    }

    /// The greatest version `wanted` accepts.  It was asked for by name,
    /// so a yanked one will do when there is no other.
    pub fn greatest(&self, wanted: impl Fn(&semver::Version) -> bool) -> Option<ChosenVersion<'_>> {
        self.choose(|version, yanked| wanted(version).then(|| (!yanked, version.clone())))
    }

    /// The published version that `rank`, given each and whether it is
    /// yanked, puts first.  `rank` rules a version out with `None`.
    ///
    /// All it decides is which version ranks higher, by the order of
    /// `semver`, which Verus has no model of; the CLI test
    /// `a_version_left_out_as_unreadable_is_reported` covers it.
    fn choose(
        &self,
        rank: impl Fn(&semver::Version, bool) -> Option<(bool, semver::Version)>,
    ) -> Option<ChosenVersion<'_>> {
        let ranked = |(version, yanked)| Some((rank(version, yanked)?, version));
        let (_, version) = self.published().filter_map(ranked).max()?;
        let Some(unreadable) = self.unreadable.get(version) else {
            return Some(ChosenVersion::Readable(version, &self.versions[version]));
        };
        let readable = self.versions.iter().map(|(v, meta)| (v, meta.yanked));
        Some(ChosenVersion::Unreadable {
            version,
            reason: &unreadable.reason,
            instead: readable
                .filter_map(ranked)
                .max()
                .map(|(_, version)| (version, &self.versions[version])),
        })
    }

    /// The newest unreadable version `wanted` accepts that is not yanked,
    /// so that a new selection could have been it.
    ///
    /// It relies on the order of `semver`, by which the map is keyed and
    /// which Verus has no model of; the resolver test
    /// `an_unreadable_version_is_reported_when_it_is_newer` covers it.
    pub fn latest_unreadable(
        &self,
        wanted: impl Fn(&semver::Version) -> bool,
    ) -> Option<(&semver::Version, &UnreadableVersion)> {
        self.unreadable
            .iter()
            .rev()
            .find(|(version, meta)| !meta.yanked && wanted(version))
    }

    /// Why this Cabin cannot read what a lockfile pins: `version`, or its
    /// revision with `checksum`.  `None` also when it is not listed; for a
    /// revision of an unreadable version, ask [`UnreadableVersion::revisions`].
    ///
    /// All it decides is which map to look in.  Verus has no model of maps
    /// keyed by a `semver` version; the resolver tests
    /// `an_unreadable_pin_is_kept_until_a_requirement_rules_it_out` and
    /// `a_current_revision_does_not_speak_for_an_unreadable_pinned_one`
    /// cover one each.
    #[must_use]
    pub fn unreadable_pin(
        &self,
        version: &semver::Version,
        checksum: Option<&cabin_core::Checksum>,
    ) -> Option<&str> {
        match self.versions.get(version) {
            Some(meta) => meta.unreadable_revisions.get(checksum?.revision_id()),
            None => self.unreadable.get(version).map(|it| &it.reason),
        }
        .map(String::as_str)
    }

    /// Give `version` the resolution metadata of its revision with
    /// `checksum`, as a lockfile pinning that revision must see it.  An
    /// unreadable version becomes a readable one by this if that revision
    /// is readable.  A no-op when the revision is not listed.
    ///
    /// For an unreadable version it decides by the equality of whole
    /// checksums, then moves the version from one map to the other.  Verus
    /// has no model of maps keyed by a `semver` version;
    /// `a_pinned_revision_outlives_an_unreadable_respin` covers a revision
    /// that is readable, one that is not, and one that is not listed.
    pub fn select_revision(&mut self, version: &semver::Version, checksum: &cabin_core::Checksum) {
        if let Some(meta) = self.versions.get_mut(version) {
            meta.select_revision(checksum);
        } else if let Some(meta) = self.unreadable.get(version).and_then(|unreadable| {
            unreadable
                .superseded
                .iter()
                .find(|meta| meta.checksum.as_ref() == Some(checksum))
        }) {
            self.versions.insert(version.clone(), meta.clone());
            self.unreadable.remove(version);
        }
    }
}

/// The published version that best fits what a command looks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChosenVersion<'a> {
    Readable(&'a semver::Version, &'a VersionMetadata),
    /// This Cabin cannot read it, for `reason`.  `instead` is the best of
    /// those it can read.
    Unreadable {
        version: &'a semver::Version,
        reason: &'a str,
        instead: Option<(&'a semver::Version, &'a VersionMetadata)>,
    },
}

impl<'a> ChosenVersion<'a> {
    #[must_use]
    pub fn version(self) -> &'a semver::Version {
        match self {
            Self::Readable(version, _) | Self::Unreadable { version, .. } => version,
        }
    }
}

/// A version whose current metadata this Cabin cannot read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadableVersion {
    /// What this Cabin does not understand, for diagnostics.
    pub reason: String,
    /// The superseded revisions it can read all the same, because each
    /// carries its own `resolution`: the version as it was when that
    /// revision was the current one.  Only for a lockfile that pins one.
    pub superseded: Vec<VersionMetadata>,
    /// The ids of the packaging revisions this Cabin can tell it has, each
    /// the start of its archive's digest.
    pub revisions: Vec<String>,
    /// Whether it is yanked, so not offered to a new selection anyway.
    pub yanked: bool,
}

/// Metadata recorded for one version of a package.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VersionMetadata {
    /// Normal-kind direct dependencies.  Registry-only - local path
    /// dependencies do not appear in the index.
    pub dependencies: BTreeMap<PackageName, IndexPackageDependency>,
    /// `[build-dependencies]` of this version: what its build script
    /// is built with.  Resolved with [`Self::dependencies`], linked
    /// apart from them.
    pub build_dependencies: BTreeMap<PackageName, IndexPackageDependency>,
    /// `[dev-dependencies]` of this version.
    pub dev_dependencies: BTreeMap<PackageName, IndexPackageDependency>,
    /// The libraries this version expected of the system, by the
    /// names it was published with while Cabin read `system = true`.
    /// Nothing supplies them now, so a build refuses a version that
    /// lists any.  Still read, since an index document that carries
    /// the key holds the package's other versions too.
    pub system_dependencies: Vec<String>,
    /// Whether this version has been yanked.  The resolver selects a
    /// yanked version only when the lockfile already pins it.
    pub yanked: bool,
    /// The current packaging revision's id: the entry the registry
    /// serves when no lockfile pins another revision.  `None` for
    /// resolver-only fixtures that carry no `revisions` map (such a
    /// version cannot be materialized).
    pub revision: Option<String>,
    /// Current and superseded packaging revisions, keyed by
    /// revision id (the leading
    /// [`cabin_core::registry::PACKAGING_REVISION_HEX_LEN`] hex chars
    /// of the archive's SHA-256).  A lockfile can still resolve a
    /// listed revision even when the registry blocks its download.
    pub revisions: BTreeMap<String, RevisionMetadata>,
    /// The superseded revisions this Cabin cannot read, by revision id,
    /// and why.  Only a lockfile that pins one of them needs it.
    pub unreadable_revisions: BTreeMap<String, String>,
    /// Digest of the *current* revision's archive - derived by the
    /// loader from [`Self::revisions`] for the many consumers that
    /// only ever want the served revision.  `None` exactly when
    /// `revisions` is empty.  Revision-aware consumers (locked
    /// validation, fetch-by-pin, vendor) consult the map.
    pub checksum: Option<cabin_core::Checksum>,
    /// Where the *current* revision's source archive lives - the same
    /// loader-derived convenience as [`Self::checksum`].  Already
    /// resolved: callers receive a path or a URL they can act on
    /// without further resolution.
    pub source: Option<SourceLocation>,
    /// Declared `[features]`, validated by the loader.  Empty for
    /// entries that omit the field.  The resolver unifies feature
    /// requests against these tables, so a version that lacks a
    /// requested feature is not a candidate for that request.
    pub features: cabin_core::Features,
    /// Declared `[profile.*]` tables, preserved as-is.  Profiles
    /// are local build configuration; the resolver never
    /// consumes them.  Older registries that omit the field
    /// continue to load.
    pub profiles: Option<serde_json::Value>,
    /// Manifest-declared `[toolchain]` block, preserved as-is.
    /// Local build configuration; never consulted by the
    /// resolver.  Older registries that omit the field continue
    /// to load.
    pub toolchain: Option<serde_json::Value>,
    /// Manifest-declared `[profile]` block, preserved as-is.
    /// Local build configuration; never consulted by the
    /// resolver.  Older registries that omit the field continue
    /// to load.
    pub build: Option<serde_json::Value>,
    /// Manifest-declared `[build] compiler-wrapper`, preserved as-is.
    /// Local build configuration; never consulted by the resolver.
    /// Older registries that omit the field continue to load.
    pub compiler_wrapper: Option<serde_json::Value>,
    /// Manifest-declared `[package]`-level language standard
    /// fields, preserved as-is.  Round-trip only; the resolver reads
    /// the typed `standards` table below instead.  Older registries
    /// that omit the field continue to load.
    pub language: Option<serde_json::Value>,
    /// Declared per-target standard-compatibility table (D9
    /// `ReqOf`, header-only inference applied).  A **typed** view -
    /// unlike the `language` passthrough above, which is round-trip
    /// archival only - so index consumers (preference mode, publish
    /// lints) can read a candidate version's per-target interface
    /// requirements without downloading its archive.  An empty table
    /// (the default for pre-`standards` entries) means everything is
    /// unconstrained.  See `docs/package-index.md`.
    pub standards: cabin_core::StandardsMetadata,
    /// Declared per-target native-library identity claims
    /// (`links`), keyed by target name.  A typed view like
    /// `standards` so the post-resolution uniqueness check can read
    /// a candidate version's claims without downloading its archive.
    /// Values are carried verbatim - the publish path validated the
    /// grammar, and the check only compares them for equality.
    /// Empty (the default for pre-`links` entries) means the version
    /// claims nothing.
    pub links: BTreeMap<String, String>,
    /// Declared `[package.upstream]` provenance, typed.  Inert for
    /// resolution and fetching - a recipe is rebuilt from what its
    /// own manifest pins, never from this field; the registry's
    /// external verifier consumes it.  `None` for entries that
    /// declare none.
    pub upstream: Option<cabin_core::UpstreamProvenance>,
    /// Declared `[package] license` SPDX expression of the current
    /// revision, as published and not validated by this reader.
    /// Metadata only - resolution never reads it.
    pub license: String,
    /// The build script the archive holds in its root.  A build runs
    /// a registry package's script only when its entry declares it.
    pub build_script: Option<BuildScript>,
}

/// A `build-script` value of an index entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum BuildScript {
    #[serde(rename = "build.c")]
    C,
    #[serde(rename = "build.cpp")]
    Cpp,
}

impl BuildScript {
    /// The script's file name in the package root.
    #[must_use]
    pub fn file_name(self) -> &'static str {
        match self {
            Self::C => "build.c",
            Self::Cpp => "build.cpp",
        }
    }
}

impl VersionMetadata {
    /// The edges this version resolves with, from the normal and build
    /// declarations `active` accepts.  Two declarations of one name
    /// join into one edge: one version satisfies both requirements, a
    /// pre-release either opts into stays admitted, the feature
    /// requests unite, and the edge is `optional` when either is.
    pub fn resolved_dependencies(
        &self,
        active: impl Fn(&PackageName, &IndexPackageDependency) -> bool,
    ) -> BTreeMap<&PackageName, Cow<'_, IndexPackageDependency>> {
        let mut edges = BTreeMap::new();
        for (name, dep) in self.dependencies.iter().chain(&self.build_dependencies) {
            if !active(name, dep) {
                continue;
            }
            match edges.entry(name) {
                Entry::Vacant(slot) => {
                    slot.insert(Cow::Borrowed(dep));
                }
                Entry::Occupied(mut slot) => {
                    let edge = slot.get_mut().to_mut();
                    edge.req
                        .comparators
                        .extend(dep.req.comparators.iter().cloned());
                    edge.optional |= dep.optional;
                    edge.features.extend(dep.features.iter().cloned());
                    edge.default_features |= dep.default_features;
                }
            }
        }
        edges
    }

    /// Give this version the resolution metadata of its revision with
    /// `checksum`, as a lockfile pinning that revision must see it.  A
    /// no-op when that revision carries none of its own - it then has
    /// exactly the version's - or is not listed.
    pub(crate) fn select_revision(&mut self, checksum: &cabin_core::Checksum) {
        let Some(resolution) = self
            .revisions
            .values()
            .find(|revision| &revision.checksum == checksum)
            .and_then(|revision| revision.resolution.clone())
        else {
            return;
        };
        self.dependencies = resolution.dependencies;
        self.build_dependencies = resolution.build_dependencies;
        self.build_script = resolution.build_script;
        self.features = resolution.features;
        self.standards = resolution.standards;
        self.links = resolution.links;
    }
}

/// One packaging revision of a published version: the immutable
/// `(name, version, revision)` unit's archive identity plus its
/// publish time.  A lockfile's `checksum` selects one, for fetching and
/// (through [`IndexEntry::select_revision`]) for resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionMetadata {
    /// Digest of this revision's archive bytes.  The revision id is
    /// this digest's leading hex prefix, so the pair can never
    /// disagree in a loaded index.
    pub checksum: cabin_core::Checksum,
    /// When this revision was published, as recorded by the registry
    /// that accepted it.  Carried verbatim; Cabin never orders
    /// revisions by it client-side (the `revision` pointer names the
    /// current one).
    pub published_at: String,
    /// Where this revision's source archive lives, already resolved
    /// by the loader.
    pub source: SourceLocation,
    /// What that archive holds.
    pub kind: SourceKind,
    /// This revision's resolution metadata when it differs from the
    /// version's, which belongs to the current revision.  `None` means
    /// the revision resolves exactly as the version does.  Boxed: few
    /// revisions carry one, and each `revisions` map node reserves room
    /// for eleven revisions.
    pub resolution: Option<Box<ResolutionMetadata>>,
}

/// The metadata resolution reads from a version, recorded per
/// packaging revision because a respin may change it: the archive's
/// bytes and the graph resolved from them must always agree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolutionMetadata {
    pub dependencies: BTreeMap<PackageName, IndexPackageDependency>,
    pub build_dependencies: BTreeMap<PackageName, IndexPackageDependency>,
    pub build_script: Option<BuildScript>,
    pub features: cabin_core::Features,
    pub standards: cabin_core::StandardsMetadata,
    pub links: BTreeMap<String, String>,
}

/// One Cabin package dependency entry inside an index version
/// document.  Carries the full per-edge information so the
/// resolver can apply optional / features / default-features
/// when expanding registry packages.
///
/// Older index entries use a bare requirement string; the loader
/// normalizes both shapes to this struct (defaults: not optional,
/// no extra features, default-features = true).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexPackageDependency {
    pub req: semver::VersionReq,
    pub optional: bool,
    pub features: Vec<String>,
    pub default_features: bool,
    /// Optional `cfg(...)` predicate copied from the on-disk
    /// `target` field.  Resolution ignores it - the lockfile serves
    /// every platform - and builds evaluate the package manifest's
    /// own copy for the platform they build for.
    pub condition: Option<Condition>,
}

/// What a revision's archive holds: the `type` of its `source`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// `archive`: the package's source tree.
    Archive,
    /// `recipe`: the manifest, the patches it declares and its build
    /// script, from which Cabin rebuilds the source tree out of the
    /// upstream archive the manifest pins.
    Recipe,
}

/// Where a version's source archive lives on disk or on the network,
/// so the same `IndexEntry` shape can come from a directory on disk
/// or from a sparse HTTP registry.
///
/// The local-filesystem variant is what `cabin-index`'s file loader
/// returns; the HTTP variant is what `cabin-index-http` returns after
/// resolving relative `source.path` values against the package metadata
/// URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceLocation {
    /// Absolute filesystem path.
    LocalPath(PathBuf),
    /// Absolute `http://` or `https://` URL.
    HttpUrl(String),
}
