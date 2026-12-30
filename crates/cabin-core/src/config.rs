//! Features - public, additive, named-boolean capabilities used
//! to gate optional dependencies and per-edge feature requests.
//!
//! A Feature may be enabled by the package's user or by a
//! downstream consumer.  Feature implication arrows form a directed
//! graph; the resolver expands defaults plus user requests by
//! transitive closure.  Feature entries can enable optional
//! dependencies (`dep:foo`) and request features on dependency
//! packages (`dep/feature`).
//!
//! All declarations live on `cabin_core::Package`.  Selection happens
//! through [`BuildConfiguration::resolve`], which consumes the
//! declarations plus a [`SelectionRequest`] (typically built from CLI
//! flags by `cabin`).

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use vstd::prelude::*;

use crate::build_flags::ResolvedProfileFlags;
use crate::compiler_wrapper::{CompilerWrapperSummary, ResolvedCompilerWrapper};
use crate::error::ValidationError;
use crate::language_standard::LanguageStandardsSummary;
use crate::profile::ResolvedProfile;
use crate::toolchain::ResolvedToolchain;

verus! {

/// The reserved feature group name.  The list of names mapped to this
/// key in `[features]` is the package's "default" feature set: the
/// features Cabin enables when the user does not pass
/// `--no-default-features`.
pub const DEFAULT_FEATURE_KEY: &str = "default";

} // verus!

/// `[features]` declarations for a package.
///
/// Feature names are stable identifiers.  The `default` group lists
/// which features are enabled by default; other entries declare
/// individual features and what enabling them implies.
///
/// Each entry on the right-hand side of a feature is a string in
/// one of three documented forms (parsed lazily into
/// [`FeatureEntry`] by the feature resolver):
///
/// - `"feature_name"` - enables another local feature on the same
///   package (transitive feature implication).
/// - `"dep:dependency_name"` - enables an optional Cabin package
///   dependency declared by this package's `[dependencies]` or
///   `[build-dependencies]` table.
/// - `"dependency_name/feature_name"` - requests a specific
///   feature on a Cabin package dependency.  If the dependency is
///   optional, this form also enables it.
///
/// The on-disk shape stays a flat list of strings so older
/// readers and the canonical metadata format remain
/// byte-identical for packages that only use the local-feature
/// form.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Features {
    /// Default features.  Empty when there is no `default` entry in
    /// `[features]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub default: Vec<String>,
    /// Declared features and their implication lists.  Stored as a
    /// `BTreeMap` so iteration is deterministic and output is stable.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub features: BTreeMap<String, Vec<String>>,
}

impl Features {
    /// Convenience constructor for `Package::new`-style call sites.
    ///
    /// # Errors
    /// Returns a [`ValidationError`] when the resulting feature set fails
    /// [`Features::validate`] (see that method for the specific conditions).
    pub fn new(
        default: Vec<String>,
        features: BTreeMap<String, Vec<String>>,
    ) -> Result<Self, ValidationError> {
        let me = Self { default, features };
        me.validate()?;
        Ok(me)
    }

    /// Validate identifier grammar, the reserved `default` key,
    /// internal references between local features, and local
    /// cycles. `dep:` / `dep/feature` entries are validated for
    /// grammar only; the *feature resolver* checks that the
    /// referenced dependency exists, that it is optional when
    /// `dep:` is used, and that the requested feature exists on
    /// the dependency package - those checks need the package
    /// graph and therefore happen one layer up.
    ///
    /// # Errors
    /// Returns [`ValidationError::ReservedFeatureName`] when `default` is used
    /// as a declared feature, [`ValidationError::UnknownFeatureReference`] for a
    /// default or implication pointing at an undeclared local feature,
    /// [`ValidationError::InvalidFeatureEntry`] for a malformed implication
    /// entry, a cycle error from `Self::detect_cycles`, and any identifier
    /// grammar error from validating a feature name.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.features.contains_key(DEFAULT_FEATURE_KEY) {
            return Err(ValidationError::ReservedFeatureName(
                DEFAULT_FEATURE_KEY.to_owned(),
            ));
        }
        for name in self.features.keys() {
            validate_feature_identifier(name)?;
        }
        for name in &self.default {
            validate_feature_identifier(name)?;
            if !self.features.contains_key(name) {
                return Err(ValidationError::UnknownFeatureReference {
                    referrer: DEFAULT_FEATURE_KEY.to_owned(),
                    referenced: name.to_owned(),
                });
            }
        }
        for (name, implies) in &self.features {
            for raw in implies {
                let entry = FeatureEntry::parse(raw).map_err(|kind| {
                    ValidationError::InvalidFeatureEntry {
                        referrer: name.clone(),
                        entry: raw.clone(),
                        reason: kind,
                    }
                })?;
                match entry {
                    FeatureEntry::Local(local) => {
                        if !self.features.contains_key(&local) {
                            return Err(ValidationError::UnknownFeatureReference {
                                referrer: name.clone(),
                                referenced: local,
                            });
                        }
                    }
                    FeatureEntry::OptionalDep(_) | FeatureEntry::DepFeature { .. } => {
                        // Dependency-shaped entries are validated by
                        // the feature resolver, which has access to
                        // the dep list.
                    }
                }
            }
        }
        self.detect_cycles()?;
        Ok(())
    }

    fn detect_cycles(&self) -> Result<(), ValidationError> {
        // Cycle detection only follows local-feature edges: `dep:` /
        // `dep/feature` entries are not part of this package's local
        // feature graph.  Returned names borrow the `features` keys,
        // in declaration order reversed for popping.
        let successors = |name: &str| -> Vec<&str> {
            let mut next: Vec<&str> = self
                .features
                .get(name)
                .into_iter()
                .flatten()
                .filter_map(|raw| match FeatureEntry::parse(raw) {
                    Ok(FeatureEntry::Local(local)) => self
                        .features
                        .get_key_value(local.as_str())
                        .map(|(stored, _)| stored.as_str()),
                    _ => None,
                })
                .collect();
            next.reverse();
            next
        };
        // An explicit stack, not recursion: registry metadata can carry
        // an implication chain long enough to exhaust the thread stack.
        let mut done: HashSet<&str> = HashSet::new();
        for root in self.features.keys() {
            if done.contains(root.as_str()) {
                continue;
            }
            let mut path: Vec<&str> = vec![root.as_str()];
            let mut on_path: HashSet<&str> = HashSet::from([root.as_str()]);
            let mut pending: Vec<Vec<&str>> = vec![successors(root)];
            while let Some(next) = pending.last_mut() {
                let Some(child) = next.pop() else {
                    pending.pop();
                    let finished = path.pop().expect("one path entry per pending frame");
                    on_path.remove(finished);
                    done.insert(finished);
                    continue;
                };
                if done.contains(child) {
                    continue;
                }
                if on_path.contains(child) {
                    let start = path.iter().position(|n| *n == child).unwrap_or(0);
                    let mut cycle: Vec<String> =
                        path[start..].iter().map(|s| (*s).to_owned()).collect();
                    cycle.push(child.to_owned());
                    return Err(ValidationError::FeatureCycle(cycle));
                }
                path.push(child);
                on_path.insert(child);
                pending.push(successors(child));
            }
        }
        Ok(())
    }

    /// Expand a set of root feature names by transitive closure
    /// over the *local* `features` map.  Caller is responsible for
    /// ensuring every root is a declared feature.
    ///
    /// Entries that take the form `dep:<name>` or `<dep>/<feature>`
    /// are skipped: they are package-level effects, not local
    /// features, and are owned by the cross-package feature
    /// resolver.
    pub fn expand(&self, roots: &BTreeSet<String>) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut stack: Vec<String> = roots.iter().cloned().collect();
        while let Some(name) = stack.pop() {
            if !out.insert(name.clone()) {
                continue;
            }
            if let Some(implies) = self.features.get(&name) {
                for raw in implies {
                    if let Ok(FeatureEntry::Local(local)) = FeatureEntry::parse(raw) {
                        stack.push(local);
                    }
                }
            }
        }
        out
    }
}

/// Typed view of a single right-hand-side entry in a `[features]`
/// list (`feature_name`, `dep:dependency_name`, or
/// `dependency_name/feature_name`).
///
/// `cabin-core` parses the form lazily; the on-disk shape stays the
/// original string (see [`Features`]).  The feature resolver
/// consumes the typed view to decide which effects an entry has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeatureEntry {
    /// Enables another local feature on the same package.
    Local(String),
    /// Enables an optional Cabin package dependency declared by
    /// this package.  Spelled `dep:<name>` in the manifest.
    OptionalDep(String),
    /// Requests `feature` on `dep`.  If `dep` is optional, this
    /// also enables it.  Spelled `<dep>/<feature>` in the
    /// manifest.
    DepFeature { dep: String, feature: String },
}

/// Why parsing a feature-list entry failed.  Carried inside
/// [`ValidationError::InvalidFeatureEntry`] so user errors keep
/// the original string and the structural reason it was
/// rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[verus_verify]
pub enum InvalidFeatureEntryKind {
    /// The entry was empty.
    Empty,
    /// The entry started with `dep:` but the name was empty.
    EmptyDepName,
    /// The entry contained a `/` but either side was empty.
    EmptyDepOrFeature,
    /// The entry contained more than one `/` separator.
    MultiplePathSeparators,
    /// The entry contained a character outside the supported
    /// alphabet (`A-Z a-z 0-9 _ - .` plus the leading `dep:` or
    /// single `/` separator).
    UnsupportedCharacter(char),
}

impl InvalidFeatureEntryKind {
    pub fn message(self) -> &'static str {
        match self {
            InvalidFeatureEntryKind::Empty => "feature entries must not be empty",
            InvalidFeatureEntryKind::EmptyDepName => {
                "`dep:` entries require a non-empty dependency name"
            }
            InvalidFeatureEntryKind::EmptyDepOrFeature => {
                "`<dep>/<feature>` entries require both a dependency name and a feature name"
            }
            InvalidFeatureEntryKind::MultiplePathSeparators => {
                "feature entries may contain at most one `/` after the dependency name, and a dependency name itself at most one (`<scope>/<name>`)"
            }
            InvalidFeatureEntryKind::UnsupportedCharacter(_) => {
                "feature entries may only use ASCII letters, digits, `_`, `-`, `.`, plus the leading `dep:`, the scope separator in `<scope>/<name>`, and the `/` before a feature name"
            }
        }
    }
}

impl FeatureEntry {
    /// Parse a single `[features]` value into a typed entry.
    ///
    /// The dependency/feature split is on the *last* `/`: feature
    /// names never contain `/`, while a dependency name may be
    /// scoped (`<scope>/<name>`), so `fmtlib/fmt/json` reads as
    /// dependency `fmtlib/fmt` + feature `json` and the legacy
    /// `fmt/json` keeps meaning dependency `fmt` + feature `json`.
    ///
    /// # Errors
    /// Returns [`InvalidFeatureEntryKind::Empty`] for an empty input,
    /// [`InvalidFeatureEntryKind::EmptyDepName`] for a bare `dep:`,
    /// [`InvalidFeatureEntryKind::MultiplePathSeparators`] when the
    /// dependency part itself carries more than one `/`,
    /// [`InvalidFeatureEntryKind::EmptyDepOrFeature`] when either side of
    /// `<dep>/<feature>` is empty, and
    /// [`InvalidFeatureEntryKind::UnsupportedCharacter`] for a name containing a
    /// character outside the allowed identifier set.
    pub fn parse(input: &str) -> Result<Self, InvalidFeatureEntryKind> {
        if input.is_empty() {
            return Err(InvalidFeatureEntryKind::Empty);
        }
        if let Some(rest) = input.strip_prefix("dep:") {
            if rest.is_empty() {
                return Err(InvalidFeatureEntryKind::EmptyDepName);
            }
            check_dep_reference_chars(rest)?;
            return Ok(FeatureEntry::OptionalDep(rest.to_owned()));
        }
        if let Some((dep, feature)) = input.rsplit_once('/') {
            if dep.is_empty() || feature.is_empty() {
                return Err(InvalidFeatureEntryKind::EmptyDepOrFeature);
            }
            check_dep_reference_chars(dep)?;
            check_identifier_chars(feature)?;
            return Ok(FeatureEntry::DepFeature {
                dep: dep.to_owned(),
                feature: feature.to_owned(),
            });
        }
        check_identifier_chars(input)?;
        Ok(FeatureEntry::Local(input.to_owned()))
    }
}

/// Character/shape check for a dependency reference inside a feature
/// entry: a bare name, or a scoped `<scope>/<name>` with exactly one
/// `/` and identifier characters on both sides.  Whether the
/// reference names a declared dependency is a separate validation.
fn check_dep_reference_chars(s: &str) -> Result<(), InvalidFeatureEntryKind> {
    match s.split_once('/') {
        None => check_identifier_chars(s),
        Some((scope, base)) => {
            if base.contains('/') {
                return Err(InvalidFeatureEntryKind::MultiplePathSeparators);
            }
            if scope.is_empty() || base.is_empty() {
                return Err(InvalidFeatureEntryKind::EmptyDepOrFeature);
            }
            check_identifier_chars(scope)?;
            check_identifier_chars(base)
        }
    }
}

verus! {

spec fn entry_char(c: char) -> bool {
    vstd::std_specs::char::is_ascii_alphanumeric(c) || c == '_' || c == '-' || c == '.'
}

fn check_identifier_chars(s: &str) -> (result: Result<(), InvalidFeatureEntryKind>)
    ensures
        match result {
            Ok(()) => forall|i: int| 0 <= i < s@.len() ==> entry_char(s@[i]),
            Err(InvalidFeatureEntryKind::UnsupportedCharacter(c)) =>
                !entry_char(c) && exists|i: int| {
                    &&& 0 <= i < s@.len()
                    &&& s@[i] == c
                    &&& forall|j: int| 0 <= j < i ==> entry_char(s@[j])
                },
            _ => false,
        },
{
    for c in chars: s.chars()
        invariant
            chars.seq() == s@,
            forall|i: int| 0 <= i < chars.index() ==> entry_char(s@[i]),
    {
        match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '_' | '-' | '.' => {}
            other => {
                assert(s@[chars.index()] == other);
                return Err(InvalidFeatureEntryKind::UnsupportedCharacter(other));
            }
        }
    }
    Ok(())
}

} // verus!

/// User-supplied flag inputs that select features.
/// Built by `cabin` from `--features`, `--all-features`, and
/// `--no-default-features`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelectionRequest {
    /// Explicit `--features a,b` entries.  Order does not matter; the
    /// resolver normalizes them.
    pub features: BTreeSet<String>,
    pub all_features: bool,
    pub no_default_features: bool,
}

/// Resolved, validated build configuration.  Drives:
/// - which features are enabled;
/// - which profile its compile / link flags come from;
/// - which toolchain compiled it;
/// - which semantic build flags applied;
/// - the deterministic build-configuration fingerprint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildConfiguration {
    pub enabled_features: BTreeSet<String>,
    /// Resolved profile (e.g. `dev`, `release`, or a custom
    /// profile inheriting from a built-in).  Always populated:
    /// every build configuration is associated with exactly one
    /// profile.
    pub profile: ResolvedProfile,
    /// Toolchain summary used for fingerprinting and metadata.
    /// Recorded as the requested spec + tool source per kind so
    /// the fingerprint is stable across machines that resolve
    /// `clang++` to different absolute paths.
    pub toolchain: ToolchainSummary,
    /// Resolved per-package build flags.  The metadata view
    /// reports this directly; the fingerprint includes a
    /// deterministic digest of every field.
    pub build_flags: ResolvedProfileFlags,
    /// Per-package effective language standards (package level plus
    /// every target).  Values are folded into the fingerprint;
    /// provenance labels are reporting-only.
    #[serde(default)]
    pub language: LanguageStandardsSummary,
    pub fingerprint: String,
}

/// Lightweight, non-machine-specific summary of the resolved
/// toolchain.  Stored on every [`BuildConfiguration`] so the
/// fingerprint reflects "which compiler did this build use" without
/// pinning the local absolute path.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolchainSummary {
    /// `(kind -> "<spec>") `, sorted alphabetically by tool key.
    /// Each entry records the user-visible spelling (`clang++`,
    /// `/opt/llvm/bin/clang++`, …); absolute resolved paths from
    /// PATH discovery are deliberately omitted.
    pub tools: BTreeMap<String, String>,
    /// `(kind -> source label) ` parallel to `tools`.  Source
    /// labels are the stable [`crate::ToolSource`] strings (`cli`,
    /// `env`, `*-config`, `manifest`, `manifest-conditional`,
    /// `default`).
    pub sources: BTreeMap<String, String>,
    /// Optional compiler wrapper (e.g. `ccache`, `sccache`)
    /// applied to C and C++ compile commands.  `None` when no
    /// wrapper is selected; otherwise the kind/spec/version are
    /// folded into the configuration fingerprint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compiler_wrapper: Option<CompilerWrapperSummary>,
    /// The `--target` triple; `None` for a build-machine build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// The sysroot the user chose, as written (`--sysroot` or a
    /// `[sysroot]` entry); `None` for none or a detected Apple SDK,
    /// which stays out of the fingerprint like a resolved tool path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sysroot: Option<String>,
}

impl ToolchainSummary {
    /// Build a summary from a `ResolvedToolchain`.
    pub fn from_resolved(toolchain: &ResolvedToolchain) -> Self {
        Self::from_resolved_parts(toolchain, None)
    }

    /// Build a summary from a `ResolvedToolchain` plus an optional
    /// compiler wrapper. The wrapper is normalized into a
    /// [`CompilerWrapperSummary`] so the fingerprint captures the
    /// requested wrapper without leaking the local absolute path.
    pub fn from_resolved_parts(
        toolchain: &ResolvedToolchain,
        wrapper: Option<&ResolvedCompilerWrapper>,
    ) -> Self {
        let mut tools = BTreeMap::new();
        let mut sources = BTreeMap::new();
        for tool in toolchain.iter() {
            let key = tool.kind.as_key().to_owned();
            tools.insert(key.clone(), tool.spec.display());
            sources.insert(
                key,
                crate::toolchain::tool_source_label(tool.source).to_owned(),
            );
        }
        Self {
            tools,
            sources,
            compiler_wrapper: wrapper.map(CompilerWrapperSummary::from_resolved),
            target: None,
            sysroot: None,
        }
    }
}

/// Bundled inputs for [`BuildConfiguration::resolve`].
#[derive(Debug)]
pub struct BuildConfigurationInput<'a> {
    /// Package name.  Used only to render clear validation errors.
    pub package: &'a str,
    /// Declared `[features]` table for the package.
    pub features: &'a Features,
    /// CLI / config selection request (features).
    pub request: &'a SelectionRequest,
    /// Already-resolved profile.
    pub profile: ResolvedProfile,
    /// Already-resolved toolchain summary.
    pub toolchain: ToolchainSummary,
    /// Already-resolved per-profile build flags.
    pub build_flags: ResolvedProfileFlags,
    /// Already-resolved per-package language standards summary.
    pub language: LanguageStandardsSummary,
    /// The package's targets, for the per-target settings the
    /// fingerprint covers.
    pub targets: &'a [crate::Target],
    /// The package's declared dependencies, for the same.
    pub dependencies: &'a [crate::Dependency],
}

impl BuildConfiguration {
    /// Resolve a [`SelectionRequest`] against a set of declarations.
    ///
    /// # Errors
    /// Returns [`ValidationError::UnknownFeature`] when the request names a
    /// feature not declared in `input.features`.
    pub fn resolve(input: BuildConfigurationInput<'_>) -> Result<Self, ValidationError> {
        let enabled_features = resolve_features(input.package, input.features, input.request)?;
        let fingerprint = compute_fingerprint(&input, &enabled_features);
        let BuildConfigurationInput {
            profile,
            toolchain,
            build_flags,
            language,
            ..
        } = input;
        Ok(Self {
            enabled_features,
            profile,
            toolchain,
            build_flags,
            language,
            fingerprint,
        })
    }

    /// JSON `configuration` object of `cabin explain build-config --format json`.
    pub fn as_json(&self) -> serde_json::Value {
        serde_json::json!({
            "features": self.enabled_features.iter().collect::<Vec<_>>(),
            "profile": self.profile.as_json(),
            "toolchain": {
                "tools": &self.toolchain.tools,
                "sources": &self.toolchain.sources,
                "compiler_wrapper": &self.toolchain.compiler_wrapper,
                "sysroot": &self.toolchain.sysroot,
            },
            "build_flags": self.build_flags.as_json(),
            "language": &self.language,
            "fingerprint": self.fingerprint,
        })
    }
}

fn resolve_features(
    package: &str,
    features: &Features,
    request: &SelectionRequest,
) -> Result<BTreeSet<String>, ValidationError> {
    for name in &request.features {
        if !features.features.contains_key(name) {
            return Err(ValidationError::UnknownFeature {
                package: package.to_owned(),
                feature: name.clone(),
            });
        }
    }

    let mut roots: BTreeSet<String> = BTreeSet::new();
    if request.all_features {
        for name in features.features.keys() {
            roots.insert(name.clone());
        }
    } else {
        if !request.no_default_features {
            for name in &features.default {
                roots.insert(name.clone());
            }
        }
        for name in &request.features {
            roots.insert(name.clone());
        }
    }
    Ok(features.expand(&roots))
}

fn bool_bytes(b: bool) -> &'static [u8] {
    if b { b"true" } else { b"false" }
}

/// Verus has no model of `Sha256`, so neither this nor a `hash_*` function
/// is proven.  All that they decide is what to leave out: a field that a
/// pattern names `_` and nothing else hashes, what a feature that is off
/// enables, and a setting at its default.  That the rest changes the hash is
/// for the `fingerprint_*` tests to show.
fn compute_fingerprint(
    input: &BuildConfigurationInput<'_>,
    enabled_features: &BTreeSet<String>,
) -> String {
    // Each struct is taken apart with no `..`, so a field added to one
    // does not compile until it is hashed below or left out on purpose.
    let BuildConfigurationInput {
        package: _,
        features,
        request: _,
        profile,
        toolchain,
        build_flags,
        language,
        targets,
        dependencies,
    } = input;
    let ResolvedProfile {
        name,
        debug,
        opt_level,
        assertions,
        source: _,
        inherits_chain: _,
    } = profile;
    let ToolchainSummary {
        tools,
        sources: _,
        compiler_wrapper,
        target,
        sysroot,
    } = toolchain;
    let ResolvedProfileFlags {
        defines,
        include_dirs,
        extra_compile_args,
        cflags,
        cxxflags,
        ldflags,
        link_libs,
        frameworks,
        weak_frameworks,
    } = build_flags;

    let mut hasher = Sha256::new();
    hash_features(&mut hasher, features, enabled_features);
    hash_section(
        &mut hasher,
        "profile",
        [
            name.as_str().as_bytes(),
            bool_bytes(*debug),
            opt_level.as_str().as_bytes(),
            bool_bytes(*assertions),
        ],
    );
    hash_section(
        &mut hasher,
        "toolchain",
        tools.iter().map(|(kind, spec)| format!("{kind}={spec}")),
    );
    hash_section(
        &mut hasher,
        "compiler-wrapper",
        compiler_wrapper.iter().flat_map(|wrapper| {
            let CompilerWrapperSummary {
                kind,
                spec,
                source: _,
                version,
            } = wrapper;
            [kind.as_key(), spec.as_str()]
                .into_iter()
                .chain(version.as_deref())
        }),
    );
    hash_section(&mut hasher, "target", target.as_deref());
    hash_section(&mut hasher, "sysroot", sysroot.as_deref());
    hash_section(&mut hasher, "defines", defines);
    hash_section(
        &mut hasher,
        "include-dirs",
        include_dirs.iter().map(|dir| dir.as_str()),
    );
    hash_section(
        &mut hasher,
        "language-neutral-compile-args",
        extra_compile_args,
    );
    hash_section(&mut hasher, "cflags", cflags);
    hash_section(&mut hasher, "cxxflags", cxxflags);
    hash_section(&mut hasher, "ldflags", ldflags);
    hash_section(&mut hasher, "link-libs", link_libs);
    hash_section(&mut hasher, "frameworks", frameworks);
    hash_section(&mut hasher, "weak-frameworks", weak_frameworks);
    // Effective language standards, values only: provenance labels
    // are reporting-only and must not move the fingerprint.
    hash_section(
        &mut hasher,
        "language-standards",
        language.fingerprint_lines(),
    );
    hash_target_sections(&mut hasher, targets);
    hash_dependencies(&mut hasher, dependencies);
    crate::hash::hex_digest(&hasher.finalize())
}

/// The enabled features with what each enables, which can be an optional
/// dependency.
fn hash_features(hasher: &mut Sha256, declared: &Features, enabled: &BTreeSet<String>) {
    // `default` counts through `enabled`.
    let Features {
        default: _,
        features,
    } = declared;
    for feature in enabled {
        let entries = features.get(feature).into_iter().flatten();
        hash_section(hasher, "features", std::iter::once(feature).chain(entries));
    }
}

/// Both languages of a target see a dependency that sets
/// `ignore-interface-standard`.  All dependencies count, since one package
/// can be declared in two tables and only one of the two decides: which one
/// rests on the features too.  A build script links the `targets` of a build
/// dependency.
fn hash_dependencies(hasher: &mut Sha256, dependencies: &[crate::Dependency]) {
    for dependency in dependencies {
        // What it resolves to and the features it asks for belong to the
        // configuration of that package.
        let crate::Dependency {
            name,
            source: _,
            kind,
            optional,
            features: _,
            default_features: _,
            condition,
            ignore_interface_standard,
            targets,
        } = dependency;
        hash_section(
            hasher,
            "dependencies",
            [
                kind.manifest_table(condition.as_ref()).as_bytes(),
                name.as_str().as_bytes(),
                bool_bytes(*optional),
                bool_bytes(*ignore_interface_standard),
            ]
            .into_iter()
            .chain(targets.iter().map(|target| target.as_str().as_bytes())),
        );
    }
}

/// The sections that hold one target's fields.
fn hash_target(hasher: &mut Sha256, target: &crate::Target) {
    // No `..`, as in `compute_fingerprint`, here and where a field's own
    // type is taken apart. `compute_fingerprint` hashes `language`,
    // `hash_target_sections` the other fields named `_`, except `links`,
    // which changes no command.
    let crate::Target {
        name,
        kind,
        sources,
        include_dirs,
        defines,
        interface_defines: _,
        deps,
        required_features,
        language: _,
        links: _,
        conditional_sources,
        conditional_interface_defines: _,
        instruction_sets: _,
        fp_contract: _,
        float_store,
        strict_aliasing,
        wrapv,
        objc_arc,
        header_units,
        pch: _,
    } = target;
    let name = name.as_str();
    let paths = sources.iter().map(|source| source.as_str());
    let dirs = include_dirs.iter().map(|dir| dir.as_str());
    let loose = !strict_aliasing;
    hash_section(hasher, "target-types", [name, kind.as_str()]);
    hash_section(hasher, "target-sources", paths);
    for crate::ConditionalSources { condition, sources } in conditional_sources {
        hash_section(
            hasher,
            "conditional-sources",
            std::iter::once(condition.to_string()).chain(sources.iter().map(ToString::to_string)),
        );
    }
    hash_section(
        hasher,
        "target-deps",
        deps.iter()
            .map(|crate::TargetDep { reference, public }| format!("{reference}={public}")),
    );
    hash_section(hasher, "target-required-features", required_features);
    hash_section(hasher, "target-defines", defines);
    hash_section(hasher, "target-include-dirs", dirs);
    hash_section(hasher, "float-store", float_store.then_some(name));
    hash_section(hasher, "no-strict-aliasing", loose.then_some(name));
    hash_section(hasher, "wrapv", wrapv.then_some(name));
    hash_section(hasher, "objc-arc", objc_arc.then_some(name));
    for (source, imports) in header_units {
        hash_section(
            hasher,
            "header-units",
            [name, source.as_str()]
                .into_iter()
                .chain(imports.iter().map(String::as_str)),
        );
    }
}

/// The sections that come from the targets: their types, sources,
/// dependencies and required features, their own definitions and
/// include directories, their interface definitions,
/// their per-source instruction sets, their `fp-contract`,
/// `float-store`, `strict-aliasing`, `wrapv` and `objc-arc`, their
/// header imports, and their precompiled headers.
fn hash_target_sections(hasher: &mut Sha256, targets: &[crate::Target]) {
    for target in targets {
        hash_target(hasher, target);
    }
    hash_section(
        hasher,
        "interface-defines",
        targets.iter().flat_map(|target| {
            let name = target.name.as_str();
            let plain = target.interface_defines.iter();
            let plain = plain.map(move |define| format!("{name}={define}"));
            let conditional = target.conditional_interface_defines.iter();
            let conditional = conditional.flat_map(move |list| {
                let crate::ConditionalInterfaceDefines { condition, defines } = list;
                let defines = defines.iter();
                defines.map(move |define| format!("{name}:cfg({condition})={define}"))
            });
            plain.chain(conditional)
        }),
    );
    hash_section(
        hasher,
        "instruction-sets",
        targets.iter().flat_map(|target| {
            target.instruction_sets.iter().map(|(source, sets)| {
                let sets: Vec<_> = sets.iter().map(|set| set.as_str()).collect();
                format!("{}:{source}={}", target.name.as_str(), sets.join(","))
            })
        }),
    );
    hash_section(
        hasher,
        "fp-contract",
        targets.iter().filter_map(|target| {
            let name = target.name.as_str();
            target.fp_contract.map(|fp_contract| match fp_contract {
                crate::FpContract::Off => format!("{name}=off"),
            })
        }),
    );
    hash_section(
        hasher,
        "pch",
        targets.iter().flat_map(|target| {
            let name = target.name.as_str();
            let crate::PrecompiledHeaders { c, cxx, exclude } = &target.pch;
            let c = c.iter().map(move |header| format!("{name}:c={header}"));
            let cxx = cxx.iter().map(move |header| format!("{name}:cxx={header}"));
            let exclude = exclude.iter();
            c.chain(cxx)
                .chain(exclude.map(move |source| format!("{name}:exclude={source}")))
        }),
    );
}

/// Hash one fingerprint section as its label, its value count, and its
/// values, each byte string length-prefixed.  The prefixes make the
/// encoding injective: no value can run into its neighbor or pass for
/// the next section's label.
fn hash_section<T: AsRef<[u8]>>(
    hasher: &mut Sha256,
    label: &str,
    values: impl IntoIterator<Item = T>,
) {
    let values: Vec<T> = values.into_iter().collect();
    hash_field(hasher, label.as_bytes());
    hasher.update((values.len() as u64).to_le_bytes());
    for value in &values {
        hash_field(hasher, value.as_ref());
    }
}

fn hash_field(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

/// Identifier grammar for feature names.
pub(crate) fn validate_feature_identifier(name: &str) -> Result<(), ValidationError> {
    if name.is_empty() {
        return Err(ValidationError::EmptyConfigName("feature"));
    }
    let bad = name.chars().any(|c| {
        !(c.is_ascii_alphanumeric() || c == '_' || c == '-')
            || c.is_whitespace()
            || matches!(c, '/' | '.' | ':')
    });
    if bad {
        return Err(ValidationError::InvalidConfigName {
            kind: "feature",
            value: name.to_owned(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{
        ProfileDefinition, ProfileName, ProfileSelection, ResolvedProfile, resolve_profile,
    };
    use camino::Utf8PathBuf;

    #[test]
    fn feature_entries_report_the_first_unsupported_character() {
        assert_eq!(
            FeatureEntry::parse("scope-1/lib.v2/Foo_2é!"),
            Err(InvalidFeatureEntryKind::UnsupportedCharacter('é'))
        );
    }

    #[test]
    fn feature_entries_accept_scoped_dependency_references() {
        assert_eq!(
            FeatureEntry::parse("dep:fmtlib/fmt").unwrap(),
            FeatureEntry::OptionalDep("fmtlib/fmt".to_owned())
        );
        assert_eq!(
            FeatureEntry::parse("fmtlib/fmt/json").unwrap(),
            FeatureEntry::DepFeature {
                dep: "fmtlib/fmt".to_owned(),
                feature: "json".to_owned(),
            }
        );
        assert_eq!(
            FeatureEntry::parse("fmt/json").unwrap(),
            FeatureEntry::DepFeature {
                dep: "fmt".to_owned(),
                feature: "json".to_owned(),
            }
        );
    }

    #[test]
    fn feature_entries_reject_over_slashed_references() {
        assert_eq!(
            FeatureEntry::parse("a/b/c/d").unwrap_err(),
            InvalidFeatureEntryKind::MultiplePathSeparators
        );
        assert_eq!(
            FeatureEntry::parse("dep:a/b/c").unwrap_err(),
            InvalidFeatureEntryKind::MultiplePathSeparators
        );
        assert_eq!(
            FeatureEntry::parse("a//b").unwrap_err(),
            InvalidFeatureEntryKind::EmptyDepOrFeature
        );
    }

    fn dev() -> ResolvedProfile {
        resolve_profile(
            &ProfileSelection::default_dev(),
            &BTreeMap::<ProfileName, ProfileDefinition>::new(),
        )
        .expect("built-in dev resolves")
    }

    fn feats(default: &[&str], pairs: &[(&str, &[&str])]) -> Features {
        let mut features = BTreeMap::new();
        for (k, vs) in pairs {
            features.insert(
                (*k).to_owned(),
                vs.iter().map(|s| (*s).to_owned()).collect(),
            );
        }
        Features {
            default: default.iter().map(|s| (*s).to_owned()).collect(),
            features,
        }
    }

    #[test]
    fn features_validate_ok_for_simple_decls() {
        feats(&["simd"], &[("simd", &[]), ("ssl", &[])])
            .validate()
            .unwrap();
    }

    #[test]
    fn features_reject_reserved_default_key() {
        let mut f = feats(&[], &[]);
        f.features.insert("default".into(), vec![]);
        match f.validate().unwrap_err() {
            ValidationError::ReservedFeatureName(n) => assert_eq!(n, "default"),
            other => panic!("expected ReservedFeatureName, got {other:?}"),
        }
    }

    #[test]
    fn features_reject_unknown_default_reference() {
        match feats(&["nope"], &[("simd", &[])]).validate().unwrap_err() {
            ValidationError::UnknownFeatureReference { referenced, .. } => {
                assert_eq!(referenced, "nope");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn features_reject_internal_unknown_reference() {
        match feats(&[], &[("full", &["ssl"])]).validate().unwrap_err() {
            ValidationError::UnknownFeatureReference {
                referrer,
                referenced,
            } => {
                assert_eq!(referrer, "full");
                assert_eq!(referenced, "ssl");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn features_reject_cycles() {
        let f = feats(&[], &[("a", &["b"]), ("b", &["a"])]);
        match f.validate().unwrap_err() {
            ValidationError::FeatureCycle(cycle) => {
                assert!(cycle.iter().any(|n| n == "a"));
                assert!(cycle.iter().any(|n| n == "b"));
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn features_reject_invalid_name() {
        let f = feats(&[], &[("foo/bar", &[])]);
        match f.validate().unwrap_err() {
            ValidationError::InvalidConfigName { kind, value } => {
                assert_eq!(kind, "feature");
                assert_eq!(value, "foo/bar");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn features_expand_default_set() {
        let f = feats(
            &["full"],
            &[("simd", &[]), ("ssl", &[]), ("full", &["simd", "ssl"])],
        );
        f.validate().unwrap();
        let cfg = BuildConfiguration::resolve(BuildConfigurationInput {
            dependencies: &[],
            targets: &[],
            package: "demo",
            features: &f,
            request: &SelectionRequest::default(),
            profile: dev(),
            toolchain: ToolchainSummary::default(),
            build_flags: ResolvedProfileFlags::default(),
            language: LanguageStandardsSummary::default(),
        })
        .unwrap();
        let v: Vec<&str> = cfg.enabled_features.iter().map(String::as_str).collect();
        assert_eq!(v, vec!["full", "simd", "ssl"]);
    }

    #[test]
    fn no_default_features_drops_defaults() {
        let f = feats(&["simd"], &[("simd", &[]), ("ssl", &[])]);
        f.validate().unwrap();
        let cfg = BuildConfiguration::resolve(BuildConfigurationInput {
            dependencies: &[],
            targets: &[],
            package: "demo",
            features: &f,
            request: &SelectionRequest {
                no_default_features: true,
                ..Default::default()
            },
            profile: dev(),
            toolchain: ToolchainSummary::default(),
            build_flags: ResolvedProfileFlags::default(),
            language: LanguageStandardsSummary::default(),
        })
        .unwrap();
        assert!(cfg.enabled_features.is_empty());
    }

    #[test]
    fn explicit_features_are_added() {
        let f = feats(&[], &[("simd", &[]), ("ssl", &[])]);
        f.validate().unwrap();
        let mut req = SelectionRequest::default();
        req.features.insert("ssl".into());
        let cfg = BuildConfiguration::resolve(BuildConfigurationInput {
            dependencies: &[],
            targets: &[],
            package: "demo",
            features: &f,
            request: &req,
            profile: dev(),
            toolchain: ToolchainSummary::default(),
            build_flags: ResolvedProfileFlags::default(),
            language: LanguageStandardsSummary::default(),
        })
        .unwrap();
        let v: Vec<&str> = cfg.enabled_features.iter().map(String::as_str).collect();
        assert_eq!(v, vec!["ssl"]);
    }

    #[test]
    fn all_features_enables_every_declared_feature() {
        let f = feats(&[], &[("simd", &[]), ("ssl", &[])]);
        f.validate().unwrap();
        let cfg = BuildConfiguration::resolve(BuildConfigurationInput {
            dependencies: &[],
            targets: &[],
            package: "demo",
            features: &f,
            request: &SelectionRequest {
                all_features: true,
                ..Default::default()
            },
            profile: dev(),
            toolchain: ToolchainSummary::default(),
            build_flags: ResolvedProfileFlags::default(),
            language: LanguageStandardsSummary::default(),
        })
        .unwrap();
        let v: Vec<&str> = cfg.enabled_features.iter().map(String::as_str).collect();
        assert_eq!(v, vec!["simd", "ssl"]);
    }

    #[test]
    fn unknown_feature_in_request_errors() {
        let f = feats(&[], &[("simd", &[])]);
        let mut req = SelectionRequest::default();
        req.features.insert("missing".into());
        match BuildConfiguration::resolve(BuildConfigurationInput {
            dependencies: &[],
            targets: &[],
            package: "demo",
            features: &f,
            request: &req,
            profile: dev(),
            toolchain: ToolchainSummary::default(),
            build_flags: ResolvedProfileFlags::default(),
            language: LanguageStandardsSummary::default(),
        })
        .unwrap_err()
        {
            ValidationError::UnknownFeature { feature, .. } => assert_eq!(feature, "missing"),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn fingerprint_is_stable_for_same_inputs() {
        let f = feats(&["simd"], &[("simd", &[]), ("ssl", &[])]);
        f.validate().unwrap();
        let cfg1 = BuildConfiguration::resolve(BuildConfigurationInput {
            dependencies: &[],
            targets: &[],
            package: "demo",
            features: &f,
            request: &SelectionRequest::default(),
            profile: dev(),
            toolchain: ToolchainSummary::default(),
            build_flags: ResolvedProfileFlags::default(),
            language: LanguageStandardsSummary::default(),
        })
        .unwrap();
        let cfg2 = BuildConfiguration::resolve(BuildConfigurationInput {
            dependencies: &[],
            targets: &[],
            package: "demo",
            features: &f,
            request: &SelectionRequest::default(),
            profile: dev(),
            toolchain: ToolchainSummary::default(),
            build_flags: ResolvedProfileFlags::default(),
            language: LanguageStandardsSummary::default(),
        })
        .unwrap();
        assert_eq!(cfg1.fingerprint, cfg2.fingerprint);
        assert_eq!(cfg1.fingerprint.len(), 64);
    }

    #[test]
    fn fingerprint_differs_when_features_change() {
        // What an enabled feature enables counts: it can be an optional
        // dependency.  A feature that is not enabled does not.
        let fingerprint = |simd: &[&str], ssl: &[&str], enabled: &[&str]| {
            BuildConfiguration::resolve(BuildConfigurationInput {
                dependencies: &[],
                targets: &[],
                package: "demo",
                features: &feats(&[], &[("simd", simd), ("ssl", ssl)]),
                request: &SelectionRequest {
                    features: enabled.iter().map(|&name| name.to_owned()).collect(),
                    ..SelectionRequest::default()
                },
                profile: dev(),
                toolchain: ToolchainSummary::default(),
                build_flags: ResolvedProfileFlags::default(),
                language: LanguageStandardsSummary::default(),
            })
            .unwrap()
            .fingerprint
        };
        let none = fingerprint(&[], &[], &[]);
        let simd = fingerprint(&[], &[], &["simd"]);
        assert_ne!(none, simd);
        assert_ne!(simd, fingerprint(&["dep:engine"], &[], &["simd"]));
        assert_eq!(simd, fingerprint(&[], &["dep:engine"], &["simd"]));
    }
    /// Helper: resolve a `BuildConfiguration` with the supplied
    /// build flags; every other input is the boring default.
    fn resolve_with_flags(flags: ResolvedProfileFlags) -> BuildConfiguration {
        BuildConfiguration::resolve(BuildConfigurationInput {
            dependencies: &[],
            targets: &[],
            package: "demo",
            features: &Features::default(),
            request: &SelectionRequest::default(),
            profile: dev(),
            toolchain: ToolchainSummary::default(),
            build_flags: flags,
            language: LanguageStandardsSummary::default(),
        })
        .unwrap()
    }

    /// Helper: resolve a `BuildConfiguration` with the supplied
    /// language-standards summary; every other input is the boring
    /// default.
    fn resolve_with_language(language: LanguageStandardsSummary) -> BuildConfiguration {
        BuildConfiguration::resolve(BuildConfigurationInput {
            dependencies: &[],
            targets: &[],
            package: "demo",
            features: &Features::default(),
            request: &SelectionRequest::default(),
            profile: dev(),
            toolchain: ToolchainSummary::default(),
            build_flags: ResolvedProfileFlags::default(),
            language,
        })
        .unwrap()
    }

    #[test]
    fn fingerprint_differs_when_package_cxx_standard_changes() {
        use crate::language_standard::{CxxStandard, LanguageStandardSource, ResolvedStandard};
        let baseline = resolve_with_language(LanguageStandardsSummary::default());
        let bumped = resolve_with_language(LanguageStandardsSummary {
            cxx: Some(ResolvedStandard {
                standard: CxxStandard::Cxx20,
                source: LanguageStandardSource::Package,
            }),
            ..Default::default()
        });
        assert_ne!(baseline.fingerprint, bumped.fingerprint);
    }

    #[test]
    fn fingerprint_differs_when_package_c_standard_changes() {
        use crate::language_standard::{CStandard, LanguageStandardSource, ResolvedStandard};
        let baseline = resolve_with_language(LanguageStandardsSummary::default());
        let bumped = resolve_with_language(LanguageStandardsSummary {
            c: Some(ResolvedStandard {
                standard: CStandard::C17,
                source: LanguageStandardSource::Package,
            }),
            ..Default::default()
        });
        assert_ne!(baseline.fingerprint, bumped.fingerprint);
    }

    #[test]
    fn fingerprint_differs_when_target_standard_override_changes() {
        use crate::language_standard::{
            CxxStandard, LanguageStandardSource, ResolvedStandard, TargetStandardsSummary,
        };
        let baseline = LanguageStandardsSummary::default();
        let mut with_target = baseline.clone();
        with_target.targets.insert(
            "core".to_owned(),
            TargetStandardsSummary {
                c: baseline.c,
                cxx: Some(ResolvedStandard {
                    standard: CxxStandard::Cxx20,
                    source: LanguageStandardSource::Target,
                }),
                ..Default::default()
            },
        );
        let mut inherited = baseline.clone();
        inherited.targets.insert(
            "core".to_owned(),
            TargetStandardsSummary {
                c: baseline.c,
                cxx: baseline.cxx,
                ..Default::default()
            },
        );
        assert_ne!(
            resolve_with_language(with_target).fingerprint,
            resolve_with_language(inherited).fingerprint
        );
    }

    #[test]
    fn fingerprint_differs_when_interface_standard_changes() {
        use crate::language_standard::{
            CxxStandard, InterfaceRequirement, InterfaceStandard, InterfaceStandardSource,
            StandardRequirement, TargetStandardsSummary,
        };
        let base = LanguageStandardsSummary::default();
        let summary_with_interface = |min: CxxStandard| {
            let mut s = base.clone();
            s.targets.insert(
                "core".to_owned(),
                TargetStandardsSummary {
                    c: base.c,
                    cxx: base.cxx,
                    interface_cxx: Some(InterfaceStandard {
                        requirement: InterfaceRequirement::Requirement(
                            StandardRequirement::at_least(min),
                        ),
                        source: InterfaceStandardSource::Target,
                    }),
                    ..Default::default()
                },
            );
            s
        };
        assert_ne!(
            resolve_with_language(summary_with_interface(CxxStandard::Cxx17)).fingerprint,
            resolve_with_language(summary_with_interface(CxxStandard::Cxx14)).fingerprint
        );
    }

    #[test]
    fn fingerprint_differs_when_interface_maximum_changes() {
        use crate::language_standard::{
            CxxStandard, InterfaceRequirement, InterfaceStandard, InterfaceStandardSource,
            StandardRequirement, TargetStandardsSummary,
        };
        let base = LanguageStandardsSummary::default();
        let summary_with_range = |max: CxxStandard| {
            let mut s = base.clone();
            s.targets.insert(
                "core".to_owned(),
                TargetStandardsSummary {
                    c: base.c,
                    cxx: base.cxx,
                    interface_cxx: Some(InterfaceStandard {
                        requirement: InterfaceRequirement::Requirement(
                            StandardRequirement::bounded(CxxStandard::Cxx11, Some(max)).unwrap(),
                        ),
                        source: InterfaceStandardSource::Target,
                    }),
                    ..Default::default()
                },
            );
            s
        };
        assert_ne!(
            resolve_with_language(summary_with_range(CxxStandard::Cxx14)).fingerprint,
            resolve_with_language(summary_with_range(CxxStandard::Cxx20)).fingerprint
        );
    }

    /// `"if-available"` lowers like `true` on every dialect where `true`
    /// builds, so the two share a fingerprint; `false` differs.
    #[test]
    fn fingerprint_follows_the_gnu_extensions_spelling() {
        use crate::language_standard::{GnuExtensions, TargetStandardsSummary};
        let with = |gnu_extensions| {
            let mut summary = LanguageStandardsSummary::default();
            summary.targets.insert(
                "core".to_owned(),
                TargetStandardsSummary {
                    gnu_extensions,
                    ..Default::default()
                },
            );
            resolve_with_language(summary).fingerprint
        };
        assert_ne!(with(GnuExtensions::Off), with(GnuExtensions::On));
        assert_eq!(with(GnuExtensions::IfAvailable), with(GnuExtensions::On));
    }

    #[test]
    fn fingerprint_is_stable_when_only_standard_provenance_differs() {
        use crate::language_standard::{CxxStandard, LanguageStandardSource, ResolvedStandard};
        let declared = LanguageStandardsSummary {
            cxx: Some(ResolvedStandard {
                standard: CxxStandard::Cxx17,
                source: LanguageStandardSource::Package,
            }),
            ..Default::default()
        };
        let mut inherited = declared.clone();
        // Same value, different provenance: the fingerprint hashes
        // values only.
        inherited.cxx = Some(ResolvedStandard {
            standard: CxxStandard::Cxx17,
            source: LanguageStandardSource::Workspace,
        });
        assert_eq!(
            resolve_with_language(declared).fingerprint,
            resolve_with_language(inherited).fingerprint
        );
    }

    #[test]
    fn fingerprint_differs_when_defines_change() {
        let baseline = resolve_with_flags(ResolvedProfileFlags::default());
        let added = resolve_with_flags(ResolvedProfileFlags {
            defines: vec!["FOO=1".to_owned()],
            ..ResolvedProfileFlags::default()
        });
        assert_ne!(baseline.fingerprint, added.fingerprint);
    }

    #[test]
    fn fingerprint_differs_when_include_dirs_change() {
        let baseline = resolve_with_flags(ResolvedProfileFlags::default());
        let added = resolve_with_flags(ResolvedProfileFlags {
            include_dirs: vec![Utf8PathBuf::from("include")],
            ..ResolvedProfileFlags::default()
        });
        assert_ne!(baseline.fingerprint, added.fingerprint);
    }

    #[test]
    fn fingerprint_differs_when_extra_compile_args_change() {
        let baseline = resolve_with_flags(ResolvedProfileFlags::default());
        let added = resolve_with_flags(ResolvedProfileFlags {
            extra_compile_args: vec!["-Wall".to_owned()],
            ..ResolvedProfileFlags::default()
        });
        assert_ne!(baseline.fingerprint, added.fingerprint);
    }

    #[test]
    fn fingerprint_differs_when_cflags_change() {
        let baseline = resolve_with_flags(ResolvedProfileFlags::default());
        let added = resolve_with_flags(ResolvedProfileFlags {
            cflags: vec!["-std=c99".to_owned()],
            ..ResolvedProfileFlags::default()
        });
        assert_ne!(baseline.fingerprint, added.fingerprint);
    }

    #[test]
    fn fingerprint_differs_when_cxxflags_change() {
        let baseline = resolve_with_flags(ResolvedProfileFlags::default());
        let added = resolve_with_flags(ResolvedProfileFlags {
            cxxflags: vec!["-fno-rtti".to_owned()],
            ..ResolvedProfileFlags::default()
        });
        assert_ne!(baseline.fingerprint, added.fingerprint);
    }

    #[test]
    fn fingerprint_distinguishes_c_only_from_cxx_only_extra_args() {
        // The C-only and C++-only slots route to different compile
        // commands, so the same flag string in each must produce
        // different fingerprints.
        let c_only = resolve_with_flags(ResolvedProfileFlags {
            cflags: vec!["-Wsome-warning".to_owned()],
            ..ResolvedProfileFlags::default()
        });
        let cxx_only = resolve_with_flags(ResolvedProfileFlags {
            cxxflags: vec!["-Wsome-warning".to_owned()],
            ..ResolvedProfileFlags::default()
        });
        assert_ne!(c_only.fingerprint, cxx_only.fingerprint);
    }

    #[test]
    fn fingerprint_keeps_values_apart_from_section_labels_and_each_other() {
        let define_named_like_a_label = resolve_with_flags(ResolvedProfileFlags {
            defines: vec!["include-dirs".to_owned()],
            ..ResolvedProfileFlags::default()
        });
        let include_dir_of_that_name = resolve_with_flags(ResolvedProfileFlags {
            include_dirs: vec![Utf8PathBuf::from("include-dirs")],
            ..ResolvedProfileFlags::default()
        });
        assert_ne!(
            define_named_like_a_label.fingerprint,
            include_dir_of_that_name.fingerprint
        );

        let one_flag = resolve_with_flags(ResolvedProfileFlags {
            cflags: vec!["-DA\n-DB".to_owned()],
            ..ResolvedProfileFlags::default()
        });
        let two_flags = resolve_with_flags(ResolvedProfileFlags {
            cflags: vec!["-DA".to_owned(), "-DB".to_owned()],
            ..ResolvedProfileFlags::default()
        });
        assert_ne!(one_flag.fingerprint, two_flags.fingerprint);
    }

    #[test]
    fn fingerprint_differs_when_ldflags_change() {
        let baseline = resolve_with_flags(ResolvedProfileFlags::default());
        let added = resolve_with_flags(ResolvedProfileFlags {
            ldflags: vec!["-Wl,--as-needed".to_owned()],
            ..ResolvedProfileFlags::default()
        });
        assert_ne!(baseline.fingerprint, added.fingerprint);
    }

    #[test]
    fn fingerprint_differs_when_link_libs_change() {
        let baseline = resolve_with_flags(ResolvedProfileFlags::default());
        let added = resolve_with_flags(ResolvedProfileFlags {
            link_libs: vec!["pthread".to_owned()],
            ..ResolvedProfileFlags::default()
        });
        assert_ne!(baseline.fingerprint, added.fingerprint);
    }

    #[test]
    fn fingerprint_differs_when_frameworks_change() {
        let baseline = resolve_with_flags(ResolvedProfileFlags::default());
        let added = resolve_with_flags(ResolvedProfileFlags {
            frameworks: vec!["CoreFoundation".to_owned()],
            ..ResolvedProfileFlags::default()
        });
        assert_ne!(baseline.fingerprint, added.fingerprint);
        let weak = resolve_with_flags(ResolvedProfileFlags {
            weak_frameworks: vec!["CoreFoundation".to_owned()],
            ..ResolvedProfileFlags::default()
        });
        assert_ne!(baseline.fingerprint, weak.fingerprint);
        assert_ne!(added.fingerprint, weak.fingerprint);
    }

    #[test]
    fn fingerprint_differs_when_instruction_sets_change() {
        use crate::{InstructionSet, TargetKind, TargetName};
        let resolve = |sets: Vec<InstructionSet>| {
            let target = crate::Target {
                name: TargetName::new("sum").unwrap(),
                kind: TargetKind::Library,
                sources: vec![Utf8PathBuf::from("src/sum_simd.c")],
                include_dirs: Vec::new(),
                defines: Vec::new(),
                deps: Vec::new(),
                required_features: Vec::new(),
                language: crate::LanguageStandardSettings::default(),
                links: None,
                interface_defines: Vec::new(),
                conditional_sources: Vec::new(),
                conditional_interface_defines: Vec::new(),
                instruction_sets: BTreeMap::from([(Utf8PathBuf::from("src/sum_simd.c"), sets)]),
                fp_contract: None,
                float_store: false,
                strict_aliasing: true,
                wrapv: false,
                objc_arc: false,
                header_units: BTreeMap::new(),
                pch: crate::PrecompiledHeaders::default(),
            };
            BuildConfiguration::resolve(BuildConfigurationInput {
                dependencies: &[],
                package: "demo",
                features: &Features::default(),
                request: &SelectionRequest::default(),
                profile: dev(),
                toolchain: ToolchainSummary::default(),
                build_flags: ResolvedProfileFlags::default(),
                language: LanguageStandardsSummary::default(),
                targets: &[target],
            })
            .unwrap()
            .fingerprint
        };
        assert_ne!(
            resolve(vec![InstructionSet::Sse41]),
            resolve(vec![InstructionSet::Avx2])
        );
        assert_ne!(resolve(Vec::new()), resolve(vec![InstructionSet::Avx2]));
    }

    #[test]
    fn fingerprint_differs_when_a_targets_type_defines_or_include_dirs_change() {
        let resolve = |kind, name: &str, defines: &[&str], include_dirs: &[&str]| {
            let target = crate::Target {
                name: crate::TargetName::new(name).unwrap(),
                kind,
                sources: vec![Utf8PathBuf::from("src/a.c")],
                include_dirs: include_dirs.iter().map(Utf8PathBuf::from).collect(),
                defines: defines.iter().map(|define| (*define).to_owned()).collect(),
                deps: Vec::new(),
                required_features: Vec::new(),
                language: crate::LanguageStandardSettings::default(),
                links: None,
                interface_defines: Vec::new(),
                conditional_sources: Vec::new(),
                conditional_interface_defines: Vec::new(),
                instruction_sets: BTreeMap::new(),
                fp_contract: None,
                float_store: false,
                strict_aliasing: true,
                wrapv: false,
                objc_arc: false,
                header_units: BTreeMap::new(),
                pch: crate::PrecompiledHeaders::default(),
            };
            BuildConfiguration::resolve(BuildConfigurationInput {
                dependencies: &[],
                package: "demo",
                features: &Features::default(),
                request: &SelectionRequest::default(),
                profile: dev(),
                toolchain: ToolchainSummary::default(),
                build_flags: ResolvedProfileFlags::default(),
                language: LanguageStandardsSummary::default(),
                targets: &[target],
            })
            .unwrap()
            .fingerprint
        };
        let fingerprint = |name: &str, defines: &[&str], include_dirs: &[&str]| {
            resolve(crate::TargetKind::Library, name, defines, include_dirs)
        };
        let variants = [
            fingerprint("app", &[], &[]),
            resolve(crate::TargetKind::SharedLibrary, "app", &[], &[]),
            fingerprint("app", &["A=1"], &[]),
            fingerprint("app", &["A=2"], &[]),
            fingerprint("app", &["A=1", "B"], &[]),
            fingerprint("app", &["B", "A=1"], &[]),
            fingerprint("lib", &["A=1"], &[]),
            fingerprint("app", &[], &["include"]),
            fingerprint("app", &[], &["include", "vendor"]),
            fingerprint("app", &[], &["vendor", "include"]),
            fingerprint("lib", &[], &["include"]),
        ];
        for (at, variant) in variants.iter().enumerate() {
            assert!(!variants[..at].contains(variant), "variant {at}");
        }
    }

    #[test]
    fn fingerprint_differs_when_sources_deps_or_required_features_change() {
        let fingerprint = |fields: serde_json::Value| {
            let mut target = serde_json::json!({ "name": "app", "kind": "library" });
            target
                .as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            BuildConfiguration::resolve(BuildConfigurationInput {
                dependencies: &[],
                package: "demo",
                features: &Features::default(),
                request: &SelectionRequest::default(),
                profile: dev(),
                toolchain: ToolchainSummary::default(),
                build_flags: ResolvedProfileFlags::default(),
                language: LanguageStandardsSummary::default(),
                targets: &[serde_json::from_value(target).unwrap()],
            })
            .unwrap()
            .fingerprint
        };
        let on = |condition: &str, sources: &[&str]| {
            serde_json::json!({
                "conditional_sources": [{ "condition": condition, "sources": sources }]
            })
        };
        let variants = [
            serde_json::json!({}),
            serde_json::json!({ "sources": ["a.c"] }),
            serde_json::json!({ "sources": ["a.c", "b.c"] }),
            serde_json::json!({ "sources": ["b.c", "a.c"] }),
            on(r#"os = "linux""#, &["a.c"]),
            on(r#"os = "macos""#, &["a.c"]),
            on(r#"os = "linux""#, &["a.c", "b.c"]),
            serde_json::json!({ "deps": ["zlib"] }),
            serde_json::json!({ "deps": [{ "name": "zlib", "public": true }] }),
            serde_json::json!({ "deps": ["zlib", "png"] }),
            serde_json::json!({ "deps": ["png", "zlib"] }),
            serde_json::json!({ "required_features": ["zlib"] }),
        ]
        .map(fingerprint);
        for (at, variant) in variants.iter().enumerate() {
            assert!(!variants[..at].contains(variant), "variant {at}");
        }
    }

    #[test]
    fn fingerprint_differs_when_a_dependency_ignores_the_interface_standard() {
        let dep =
            |name: &str, kind: &str, ignore: bool, condition: Option<&str>| -> crate::Dependency {
                serde_json::from_value(serde_json::json!({
                    "name": name,
                    "source": { "version": "*" },
                    "kind": kind,
                    "ignore_interface_standard": ignore,
                    "condition": condition,
                }))
                .unwrap()
            };
        let variants = [
            &[dep("zlib", "normal", false, None)][..],
            &[dep("zlib", "normal", true, None)],
            &[dep("png", "normal", true, None)],
            &[dep("zlib", "normal", true, Some(r#"os = "macos""#))],
            &[dep("zlib", "dev", true, None)],
            &[crate::Dependency {
                optional: true,
                ..dep("zlib", "normal", true, None)
            }],
            &[crate::Dependency {
                targets: [crate::TargetName::new("z").unwrap()].into(),
                ..dep("zlib", "build", false, None)
            }],
            &[dep("zlib", "build", false, None)],
            // A test takes the entry of `[dependencies]` over the other.
            &[
                dep("zlib", "normal", false, None),
                dep("zlib", "dev", true, None),
            ],
        ]
        .map(|dependencies| {
            BuildConfiguration::resolve(BuildConfigurationInput {
                package: "demo",
                features: &Features::default(),
                request: &SelectionRequest::default(),
                profile: dev(),
                toolchain: ToolchainSummary::default(),
                build_flags: ResolvedProfileFlags::default(),
                language: LanguageStandardsSummary::default(),
                targets: &[],
                dependencies,
            })
            .unwrap()
            .fingerprint
        });
        for (at, variant) in variants.iter().enumerate() {
            assert!(!variants[..at].contains(variant), "variant {at}");
        }
    }

    #[test]
    fn fingerprint_differs_when_interface_defines_change() {
        use crate::{Condition, ConditionalInterfaceDefines, TargetKind, TargetName};
        let resolve = |defines: &[&str], condition: &str, conditional: &[&str]| {
            let strings = |list: &[&str]| list.iter().map(|d| (*d).to_owned()).collect();
            let target = crate::Target {
                name: TargetName::new("lib").unwrap(),
                kind: TargetKind::HeaderOnly,
                sources: Vec::new(),
                include_dirs: Vec::new(),
                defines: Vec::new(),
                deps: Vec::new(),
                required_features: Vec::new(),
                language: crate::LanguageStandardSettings::default(),
                links: None,
                interface_defines: strings(defines),
                conditional_sources: Vec::new(),
                conditional_interface_defines: vec![ConditionalInterfaceDefines {
                    condition: Condition::parse_cfg(condition).unwrap(),
                    defines: strings(conditional),
                }],
                instruction_sets: BTreeMap::new(),
                fp_contract: None,
                float_store: false,
                strict_aliasing: true,
                wrapv: false,
                objc_arc: false,
                header_units: BTreeMap::new(),
                pch: crate::PrecompiledHeaders::default(),
            };
            BuildConfiguration::resolve(BuildConfigurationInput {
                dependencies: &[],
                package: "demo",
                features: &Features::default(),
                request: &SelectionRequest::default(),
                profile: dev(),
                toolchain: ToolchainSummary::default(),
                build_flags: ResolvedProfileFlags::default(),
                language: LanguageStandardsSummary::default(),
                targets: &[target],
            })
            .unwrap()
            .fingerprint
        };
        let windows = r#"cfg(os = "windows")"#;
        let baseline = resolve(&["API"], windows, &["WIN32"]);
        assert_eq!(baseline, resolve(&["API"], windows, &["WIN32"]));
        assert_ne!(baseline, resolve(&["API=1"], windows, &["WIN32"]));
        assert_ne!(baseline, resolve(&["API"], windows, &["WIN32=1"]));
        assert_ne!(
            resolve(&["API"], windows, &["LEVEL=1"]),
            resolve(&["API"], windows, &["LEVEL=2"])
        );
        assert_ne!(
            baseline,
            resolve(&["API"], r#"cfg(os = "linux")"#, &["WIN32"])
        );
        assert_ne!(baseline, resolve(&["API", "WIN32"], windows, &[]));
    }

    #[test]
    fn fingerprint_differs_when_a_typed_compile_setting_changes() {
        use crate::{FpContract, TargetKind, TargetName};
        let fingerprint =
            |name: &str, fp_contract, float_store, strict_aliasing, wrapv, objc_arc| {
                let target = crate::Target {
                    name: TargetName::new(name).unwrap(),
                    kind: TargetKind::Library,
                    sources: vec![Utf8PathBuf::from("src/gemm.c")],
                    include_dirs: Vec::new(),
                    defines: Vec::new(),
                    deps: Vec::new(),
                    required_features: Vec::new(),
                    language: crate::LanguageStandardSettings::default(),
                    links: None,
                    interface_defines: Vec::new(),
                    conditional_sources: Vec::new(),
                    conditional_interface_defines: Vec::new(),
                    instruction_sets: BTreeMap::new(),
                    header_units: BTreeMap::new(),
                    fp_contract,
                    float_store,
                    strict_aliasing,
                    wrapv,
                    objc_arc,
                    pch: crate::PrecompiledHeaders::default(),
                };
                BuildConfiguration::resolve(BuildConfigurationInput {
                    dependencies: &[],
                    package: "demo",
                    features: &Features::default(),
                    request: &SelectionRequest::default(),
                    profile: dev(),
                    toolchain: ToolchainSummary::default(),
                    build_flags: ResolvedProfileFlags::default(),
                    language: LanguageStandardsSummary::default(),
                    targets: &[target],
                })
                .unwrap()
                .fingerprint
            };
        let resolve = |name: &str, fp_contract: Option<FpContract>, float_store: bool| {
            fingerprint(name, fp_contract, float_store, true, false, false)
        };
        let arc = fingerprint("gemm", None, false, true, false, true);
        let wrapping = fingerprint("gemm", None, false, true, true, false);
        let relaxed = fingerprint("gemm", None, false, false, false, false);
        assert_ne!(arc, relaxed);
        assert_ne!(arc, wrapping);
        assert_ne!(wrapping, relaxed);
        for float_store in [false, true] {
            let plain = resolve("gemm", None, float_store);
            assert!(![&arc, &wrapping, &relaxed].contains(&&plain));
        }
        let off = Some(FpContract::Off);
        assert_ne!(resolve("gemm", None, false), resolve("gemm", off, false));
        assert_ne!(resolve("gemm", off, false), resolve("gemv", off, false));
        assert_ne!(resolve("gemm", None, false), resolve("gemm", None, true));
        assert_ne!(resolve("gemm", None, true), resolve("gemv", None, true));
        assert_ne!(resolve("gemm", off, false), resolve("gemm", None, true));
        assert_ne!(resolve("gemm", off, false), resolve("gemm", off, true));
    }

    #[test]
    fn fingerprint_differs_when_headers_or_their_importers_change() {
        use crate::{PrecompiledHeaders, TargetKind, TargetName};
        let fingerprint = |pch: PrecompiledHeaders, header_units| {
            let target = crate::Target {
                name: TargetName::new("app").unwrap(),
                kind: TargetKind::Executable,
                sources: vec![Utf8PathBuf::from("src/main.cc")],
                include_dirs: Vec::new(),
                defines: Vec::new(),
                deps: Vec::new(),
                required_features: Vec::new(),
                language: crate::LanguageStandardSettings::default(),
                links: None,
                interface_defines: Vec::new(),
                conditional_sources: Vec::new(),
                conditional_interface_defines: Vec::new(),
                instruction_sets: BTreeMap::new(),
                fp_contract: None,
                float_store: false,
                strict_aliasing: true,
                wrapv: false,
                objc_arc: false,
                header_units,
                pch,
            };
            BuildConfiguration::resolve(BuildConfigurationInput {
                dependencies: &[],
                package: "demo",
                features: &Features::default(),
                request: &SelectionRequest::default(),
                profile: dev(),
                toolchain: ToolchainSummary::default(),
                build_flags: ResolvedProfileFlags::default(),
                language: LanguageStandardsSummary::default(),
                targets: &[target],
            })
            .unwrap()
            .fingerprint
        };
        let imports = |source: &str, headers: &[&str]| {
            fingerprint(
                PrecompiledHeaders::default(),
                BTreeMap::from([(
                    source.to_owned(),
                    headers.iter().map(|s| (*s).to_owned()).collect(),
                )]),
            )
        };
        let resolve = |pch| fingerprint(pch, BTreeMap::new());
        let first = imports("src/main.cc", &["a.h", "b.h"]);
        assert_ne!(first, resolve(PrecompiledHeaders::default()));
        assert_ne!(first, imports("src/other.cc", &["a.h", "b.h"]));
        assert_ne!(first, imports("src/main.cc", &["a.h,b.h"]));
        assert_ne!(first, imports("src/main.cc", &["b.h", "a.h"]));
        let header = PrecompiledHeaders {
            cxx: Some(Utf8PathBuf::from("pch.h")),
            ..PrecompiledHeaders::default()
        };
        assert_ne!(
            resolve(PrecompiledHeaders::default()),
            resolve(header.clone())
        );
        assert_ne!(
            resolve(header.clone()),
            resolve(PrecompiledHeaders {
                c: header.cxx.clone(),
                cxx: None,
                ..PrecompiledHeaders::default()
            })
        );
        assert_ne!(
            resolve(header.clone()),
            resolve(PrecompiledHeaders {
                exclude: [Utf8PathBuf::from("src/main.cc")].into(),
                ..header
            })
        );
    }

    #[test]
    fn fingerprint_is_stable_for_same_build_flags() {
        let flags = ResolvedProfileFlags {
            defines: vec!["FOO=1".to_owned(), "BAR=2".to_owned()],
            include_dirs: vec![
                Utf8PathBuf::from("include"),
                Utf8PathBuf::from("vendor/include"),
            ],
            extra_compile_args: vec!["-Wall".to_owned()],
            cflags: vec!["-std=c99".to_owned()],
            cxxflags: vec!["-fno-rtti".to_owned()],
            ldflags: vec!["-Wl,--as-needed".to_owned()],
            link_libs: vec!["pthread".to_owned()],
            frameworks: vec!["CoreFoundation".to_owned()],
            weak_frameworks: vec!["CoreHaptics".to_owned()],
        };
        let a = resolve_with_flags(flags.clone());
        let b = resolve_with_flags(flags);
        assert_eq!(a.fingerprint, b.fingerprint);
        assert_eq!(a.fingerprint.len(), 64, "sha256 hex digest is 64 chars");
    }

    fn release() -> ResolvedProfile {
        use crate::profile::{ProfileDefinition, ProfileName, ProfileSelection, resolve_profile};
        resolve_profile(
            &ProfileSelection::release_alias(),
            &BTreeMap::<ProfileName, ProfileDefinition>::new(),
        )
        .expect("built-in release resolves")
    }

    #[test]
    fn fingerprint_differs_when_profile_changes() {
        let dev_cfg = BuildConfiguration::resolve(BuildConfigurationInput {
            dependencies: &[],
            targets: &[],
            package: "demo",
            features: &Features::default(),
            request: &SelectionRequest::default(),
            profile: dev(),
            toolchain: ToolchainSummary::default(),
            build_flags: ResolvedProfileFlags::default(),
            language: LanguageStandardsSummary::default(),
        })
        .unwrap();
        let release_cfg = BuildConfiguration::resolve(BuildConfigurationInput {
            dependencies: &[],
            targets: &[],
            package: "demo",
            features: &Features::default(),
            request: &SelectionRequest::default(),
            profile: release(),
            toolchain: ToolchainSummary::default(),
            build_flags: ResolvedProfileFlags::default(),
            language: LanguageStandardsSummary::default(),
        })
        .unwrap();
        // Built-in dev and release differ in opt-level, debug,
        // assertions, and name - every field participates in
        // the fingerprint, so the digest must move.
        assert_ne!(dev_cfg.fingerprint, release_cfg.fingerprint);
    }

    #[test]
    fn fingerprint_differs_when_toolchain_summary_changes() {
        let mut tc_a = ToolchainSummary::default();
        tc_a.tools.insert("cxx".to_owned(), "g++".to_owned());
        let mut tc_b = ToolchainSummary::default();
        tc_b.tools.insert("cxx".to_owned(), "clang++".to_owned());
        let cfg_a = BuildConfiguration::resolve(BuildConfigurationInput {
            dependencies: &[],
            targets: &[],
            package: "demo",
            features: &Features::default(),
            request: &SelectionRequest::default(),
            profile: dev(),
            toolchain: tc_a,
            build_flags: ResolvedProfileFlags::default(),
            language: LanguageStandardsSummary::default(),
        })
        .unwrap();
        let cfg_b = BuildConfiguration::resolve(BuildConfigurationInput {
            dependencies: &[],
            targets: &[],
            package: "demo",
            features: &Features::default(),
            request: &SelectionRequest::default(),
            profile: dev(),
            toolchain: tc_b,
            build_flags: ResolvedProfileFlags::default(),
            language: LanguageStandardsSummary::default(),
        })
        .unwrap();
        assert_ne!(cfg_a.fingerprint, cfg_b.fingerprint);
    }

    #[test]
    fn fingerprint_differs_when_compiler_wrapper_changes() {
        let no_wrapper = ToolchainSummary::default();
        let with_wrapper = ToolchainSummary {
            compiler_wrapper: Some(CompilerWrapperSummary {
                kind: crate::CompilerWrapperKind::from_spec(&crate::ToolSpec::parse("ccache")),
                spec: "ccache".into(),
                source: crate::CompilerWrapperSource::Cli,
                version: Some("4.8.0".into()),
            }),
            ..ToolchainSummary::default()
        };
        let cfg_a = BuildConfiguration::resolve(BuildConfigurationInput {
            dependencies: &[],
            targets: &[],
            package: "demo",
            features: &Features::default(),
            request: &SelectionRequest::default(),
            profile: dev(),
            toolchain: no_wrapper,
            build_flags: ResolvedProfileFlags::default(),
            language: LanguageStandardsSummary::default(),
        })
        .unwrap();
        let cfg_b = BuildConfiguration::resolve(BuildConfigurationInput {
            dependencies: &[],
            targets: &[],
            package: "demo",
            features: &Features::default(),
            request: &SelectionRequest::default(),
            profile: dev(),
            toolchain: with_wrapper,
            build_flags: ResolvedProfileFlags::default(),
            language: LanguageStandardsSummary::default(),
        })
        .unwrap();
        assert_ne!(cfg_a.fingerprint, cfg_b.fingerprint);
    }

    #[test]
    fn fingerprint_differs_when_target_changes() {
        let fingerprint = |target: Option<&str>| {
            BuildConfiguration::resolve(BuildConfigurationInput {
                dependencies: &[],
                targets: &[],
                package: "demo",
                features: &Features::default(),
                request: &SelectionRequest::default(),
                profile: dev(),
                toolchain: ToolchainSummary {
                    target: target.map(str::to_owned),
                    ..ToolchainSummary::default()
                },
                build_flags: ResolvedProfileFlags::default(),
                language: LanguageStandardsSummary::default(),
            })
            .unwrap()
            .fingerprint
        };
        assert_ne!(fingerprint(None), fingerprint(Some("x86_64-apple-macos13")));
        assert_ne!(
            fingerprint(Some("x86_64-apple-macos13")),
            fingerprint(Some("aarch64-apple-macos13"))
        );
    }

    #[test]
    fn fingerprint_and_json_follow_the_chosen_sysroot() {
        let configuration = |sysroot: &str| {
            BuildConfiguration::resolve(BuildConfigurationInput {
                dependencies: &[],
                targets: &[],
                package: "demo",
                features: &Features::default(),
                request: &SelectionRequest::default(),
                profile: dev(),
                toolchain: ToolchainSummary {
                    sysroot: Some(sysroot.to_owned()),
                    ..ToolchainSummary::default()
                },
                build_flags: ResolvedProfileFlags::default(),
                language: LanguageStandardsSummary::default(),
            })
            .unwrap()
        };
        let (a, b) = (configuration("sdks/A.sdk"), configuration("sdks/B.sdk"));
        assert_ne!(a.fingerprint, b.fingerprint);
        assert_eq!(a.as_json()["toolchain"]["sysroot"], "sdks/A.sdk");
    }

    #[test]
    fn as_json_renders_compiler_wrapper_summary() {
        let wrapper_json = |compiler_wrapper| {
            let cfg = BuildConfiguration::resolve(BuildConfigurationInput {
                dependencies: &[],
                targets: &[],
                package: "demo",
                features: &Features::default(),
                request: &SelectionRequest::default(),
                profile: dev(),
                toolchain: ToolchainSummary {
                    compiler_wrapper,
                    ..ToolchainSummary::default()
                },
                build_flags: ResolvedProfileFlags::default(),
                language: LanguageStandardsSummary::default(),
            })
            .unwrap();
            serde_json::to_string(&cfg.as_json()["toolchain"]["compiler_wrapper"]).unwrap()
        };
        let summary = |source, version: Option<&str>| CompilerWrapperSummary {
            kind: crate::CompilerWrapperKind::from_spec(&crate::ToolSpec::parse("ccache")),
            spec: "ccache".into(),
            source,
            version: version.map(Into::into),
        };
        assert_eq!(wrapper_json(None), "null");
        assert_eq!(
            wrapper_json(Some(summary(
                crate::CompilerWrapperSource::Cli,
                Some("4.8.0")
            ))),
            r#"{"kind":"ccache","spec":"ccache","source":"cli","version":"4.8.0"}"#
        );
        assert_eq!(
            wrapper_json(Some(summary(
                crate::CompilerWrapperSource::WorkspaceConfig,
                None
            ))),
            r#"{"kind":"ccache","spec":"ccache","source":"workspace-config"}"#
        );
    }
}
