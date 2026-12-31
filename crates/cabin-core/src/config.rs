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
#[derive(Debug, Clone, PartialEq, Eq)]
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
    pub language: LanguageStandardsSummary,
    pub fingerprint: String,
}

/// Lightweight, non-machine-specific summary of the resolved
/// toolchain.  Stored on every [`BuildConfiguration`] so the
/// fingerprint reflects "which compiler did this build use" without
/// pinning the local absolute path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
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
    pub compiler_wrapper: Option<CompilerWrapperSummary>,
    /// The `--target` triple; `None` for a build-machine build.
    pub target: Option<String>,
    /// The sysroot the user chose, as written (`--sysroot` or a
    /// `[sysroot]` entry); `None` for none or a detected Apple SDK,
    /// which stays out of the fingerprint like a resolved tool path.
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
        OptLevel, ProfileDefinition, ProfileName, ProfileSelection, ResolvedProfile,
        resolve_profile,
    };
    use camino::Utf8PathBuf;
    use std::sync::LazyLock;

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
        feats(&["simd"], &[("simd", &[]), ("Open_SSL-3", &[])])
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
        // In the second, `a` leads to the cycle and is no part of it.
        let two = feats(&[], &[("a", &["b"]), ("b", &["a"])]);
        let behind = feats(&[], &[("a", &["b"]), ("b", &["c"]), ("c", &["b"])]);
        for (features, expected) in [(two, ["a", "b", "a"]), (behind, ["b", "c", "b"])] {
            match features.validate() {
                Err(ValidationError::FeatureCycle(cycle)) => assert_eq!(cycle, expected),
                other => panic!("{expected:?}: {other:?}"),
            }
        }
    }

    #[test]
    fn features_reject_invalid_name() {
        for name in ["foo/bar", "foo.bar", "foo:bar", "foo bar", "foo+bar", "é"] {
            match feats(&[], &[(name, &[])]).validate() {
                Err(ValidationError::InvalidConfigName { kind, value }) => {
                    assert_eq!((kind, value.as_str()), ("feature", name));
                }
                other => panic!("{name:?}: {other:?}"),
            }
        }
    }

    /// The inputs of a package that declares nothing, built with `dev`.
    fn defaults() -> BuildConfigurationInput<'static> {
        static FEATURES: LazyLock<Features> = LazyLock::new(Features::default);
        static REQUEST: LazyLock<SelectionRequest> = LazyLock::new(SelectionRequest::default);
        BuildConfigurationInput {
            package: "demo",
            features: &FEATURES,
            request: &REQUEST,
            profile: dev(),
            toolchain: ToolchainSummary::default(),
            build_flags: ResolvedProfileFlags::default(),
            language: LanguageStandardsSummary::default(),
            targets: &[],
            dependencies: &[],
        }
    }

    fn enabled(features: &Features, request: &SelectionRequest) -> Vec<String> {
        let input = BuildConfigurationInput {
            features,
            request,
            ..defaults()
        };
        let configuration = BuildConfiguration::resolve(input).unwrap();
        configuration.enabled_features.into_iter().collect()
    }

    fn request(features: &[&str]) -> SelectionRequest {
        SelectionRequest {
            features: features.iter().map(|&name| name.to_owned()).collect(),
            ..SelectionRequest::default()
        }
    }

    #[test]
    fn features_expand_default_set() {
        let f = feats(
            &["full"],
            &[
                ("simd", &[]),
                ("ssl", &["tls"]),
                ("tls", &[]),
                ("full", &["simd", "ssl"]),
            ],
        );
        f.validate().unwrap();
        assert_eq!(enabled(&f, &request(&[])), ["full", "simd", "ssl", "tls"]);
    }

    #[test]
    fn no_default_features_drops_defaults() {
        let f = feats(&["simd"], &[("simd", &[]), ("ssl", &[])]);
        f.validate().unwrap();
        let request = SelectionRequest {
            no_default_features: true,
            ..SelectionRequest::default()
        };
        assert!(enabled(&f, &request).is_empty());
    }

    #[test]
    fn explicit_features_are_added() {
        for (default, expected) in [(&[][..], &["ssl"][..]), (&["simd"], &["simd", "ssl"])] {
            let f = feats(default, &[("lto", &[]), ("simd", &[]), ("ssl", &[])]);
            f.validate().unwrap();
            assert_eq!(enabled(&f, &request(&["ssl"])), expected);
        }
    }

    #[test]
    fn all_features_enables_every_declared_feature() {
        let f = feats(&[], &[("simd", &[]), ("ssl", &[])]);
        f.validate().unwrap();
        let request = SelectionRequest {
            all_features: true,
            ..SelectionRequest::default()
        };
        assert_eq!(enabled(&f, &request), ["simd", "ssl"]);
    }

    #[test]
    fn unknown_feature_in_request_errors() {
        for all_features in [false, true] {
            let input = BuildConfigurationInput {
                features: &feats(&[], &[("simd", &[])]),
                request: &SelectionRequest {
                    all_features,
                    ..request(&["missing"])
                },
                ..defaults()
            };
            match BuildConfiguration::resolve(input) {
                Err(ValidationError::UnknownFeature { feature, .. }) => {
                    assert_eq!(feature, "missing", "all features {all_features}");
                }
                other => panic!("all features {all_features}: {other:?}"),
            }
        }
    }

    fn fingerprint(input: BuildConfigurationInput<'_>) -> String {
        BuildConfiguration::resolve(input).unwrap().fingerprint
    }

    /// Each case is a name and a fingerprint, a SHA-256 in hexadecimal that
    /// no other case has.
    fn assert_distinct(cases: impl IntoIterator<Item = (impl Into<String>, String)>) {
        let mut seen = BTreeMap::new();
        for (name, fingerprint) in cases {
            let name = name.into();
            assert_eq!(fingerprint.len(), 64, "{name}: {fingerprint}");
            if let Some(other) = seen.insert(fingerprint, name.clone()) {
                panic!("{other:?} and {name:?} have the same fingerprint");
            }
        }
    }

    /// The target `app` with what `base` and then `fields`, in JSON, declare.
    fn target(base: &str, fields: &str) -> crate::Target {
        let mut target = serde_json::Map::from_iter([("name".to_owned(), "app".into())]);
        for declared in [base, fields] {
            let declared: serde_json::Map<_, _> = serde_json::from_str(declared).unwrap();
            target.extend(declared);
        }
        serde_json::from_value(target.into())
            .unwrap_or_else(|error| panic!("{base} with {fields}: {error}"))
    }

    #[test]
    fn fingerprint_is_stable_for_same_inputs() {
        let f = feats(&["simd"], &[("simd", &[]), ("ssl", &[])]);
        f.validate().unwrap();
        let flags = || vec!["B".to_owned(), "A=1".to_owned()];
        let dirs = || vec![Utf8PathBuf::from("vendor/include"), "include".into()];
        let declared = || {
            vec![target(
                r#"{ "kind": "header-only" }"#,
                r#"{
                    "interface_defines": ["B", "A=1"],
                    "conditional_interface_defines": [
                        { "condition": "os = \"windows\"", "defines": ["WIN32"] }
                    ]
                }"#,
            )]
        };
        let fingerprint = |targets: Vec<crate::Target>| {
            fingerprint(BuildConfigurationInput {
                features: &f,
                targets: &targets,
                build_flags: ResolvedProfileFlags {
                    defines: flags(),
                    include_dirs: dirs(),
                    extra_compile_args: flags(),
                    cflags: flags(),
                    cxxflags: flags(),
                    ldflags: flags(),
                    link_libs: flags(),
                    frameworks: flags(),
                    weak_frameworks: flags(),
                },
                ..defaults()
            })
        };
        let targets: [fn() -> Vec<crate::Target>; 2] = [Vec::new, declared];
        for targets in targets {
            let first = fingerprint(targets());
            assert_eq!(first, fingerprint(targets()));
            assert_eq!(first.len(), 64, "{first} of {} targets", targets().len());
        }
    }

    #[test]
    fn fingerprint_differs_when_features_change() {
        // What an enabled feature enables counts: it can be an optional
        // dependency.  A feature that is not enabled does not.
        let fingerprint = |simd: &[&str], ssl: &[&str], enabled: &[&str]| {
            fingerprint(BuildConfigurationInput {
                features: &feats(&[], &[("simd", simd), ("ssl", ssl)]),
                request: &request(enabled),
                ..defaults()
            })
        };
        let none = fingerprint(&[], &[], &[]);
        let simd = fingerprint(&[], &[], &["simd"]);
        assert_ne!(none, simd);
        assert_ne!(simd, fingerprint(&[], &[], &["ssl"]));
        assert_ne!(simd, fingerprint(&["dep:engine"], &[], &["simd"]));
        assert_eq!(simd, fingerprint(&[], &["dep:engine"], &["simd"]));
    }

    #[test]
    fn fingerprint_covers_the_language_standards_without_their_provenance() {
        use crate::language_standard::{
            CStandard, CxxStandard, GnuExtensions, InterfaceRequirement, InterfaceStandard,
            InterfaceStandardSource, LanguageStandardSource, ResolvedStandard, StandardRequirement,
            TargetStandardsSummary,
        };
        let fingerprint = |language| {
            fingerprint(BuildConfigurationInput {
                language,
                ..defaults()
            })
        };
        let package = |c: Option<CStandard>, cxx: Option<CxxStandard>, source| {
            fingerprint(LanguageStandardsSummary {
                c: c.map(|standard| ResolvedStandard { standard, source }),
                cxx: cxx.map(|standard| ResolvedStandard { standard, source }),
                ..Default::default()
            })
        };
        let target = |target| {
            fingerprint(LanguageStandardsSummary {
                targets: BTreeMap::from([("core".to_owned(), target)]),
                ..Default::default()
            })
        };
        let interface = |min, max| {
            target(TargetStandardsSummary {
                interface_cxx: Some(InterfaceStandard {
                    requirement: InterfaceRequirement::Requirement(
                        StandardRequirement::bounded(min, max).unwrap(),
                    ),
                    source: InterfaceStandardSource::Target,
                }),
                ..Default::default()
            })
        };
        let gnu = |gnu_extensions| {
            target(TargetStandardsSummary {
                gnu_extensions,
                ..Default::default()
            })
        };
        let (cxx17, from_package) = (Some(CxxStandard::Cxx17), LanguageStandardSource::Package);
        assert_distinct([
            ("nothing", fingerprint(LanguageStandardsSummary::default())),
            ("C17", package(Some(CStandard::C17), None, from_package)),
            (
                "C++20",
                package(None, Some(CxxStandard::Cxx20), from_package),
            ),
            ("a target", target(TargetStandardsSummary::default())),
            (
                "a target with C++20",
                target(TargetStandardsSummary {
                    cxx: Some(ResolvedStandard {
                        standard: CxxStandard::Cxx20,
                        source: LanguageStandardSource::Target,
                    }),
                    ..Default::default()
                }),
            ),
            ("C++14 or newer", interface(CxxStandard::Cxx14, None)),
            ("C++17 or newer", interface(CxxStandard::Cxx17, None)),
            (
                "C++11 to 14",
                interface(CxxStandard::Cxx11, Some(CxxStandard::Cxx14)),
            ),
            (
                "C++11 to 20",
                interface(CxxStandard::Cxx11, Some(CxxStandard::Cxx20)),
            ),
            ("GNU extensions", gnu(GnuExtensions::On)),
        ]);
        assert_eq!(
            package(None, cxx17, from_package),
            package(None, cxx17, LanguageStandardSource::Workspace)
        );
        // `"if-available"` lowers like `true` on every dialect where `true`
        // builds.
        assert_eq!(gnu(GnuExtensions::IfAvailable), gnu(GnuExtensions::On));
    }

    /// The same text in each list: which one it is in counts, and in it the
    /// order, as on the command line.
    #[test]
    fn fingerprint_covers_each_list_of_flags_by_itself() {
        type Set = fn(&mut ResolvedProfileFlags, Vec<String>);
        let lists: [(&str, Set); 9] = [
            ("defines", |flags, list| flags.defines = list),
            ("include-dirs", |flags, list| {
                flags.include_dirs = list.into_iter().map(Utf8PathBuf::from).collect();
            }),
            ("extra_compile_args", |flags, list| {
                flags.extra_compile_args = list;
            }),
            ("cflags", |flags, list| flags.cflags = list),
            ("cxxflags", |flags, list| flags.cxxflags = list),
            ("ldflags", |flags, list| flags.ldflags = list),
            ("link-libs", |flags, list| flags.link_libs = list),
            ("frameworks", |flags, list| flags.frameworks = list),
            ("weak-frameworks", |flags, list| {
                flags.weak_frameworks = list;
            }),
        ];
        let mut cases = vec![("no flags".to_owned(), fingerprint(defaults()))];
        for (name, set) in lists {
            // Where a value ends counts, and one that is the label of another
            // list is a value.
            for list in [
                &["-DA=1"][..],
                &["-DA=1", "-DB"],
                &["-DB", "-DA=1"],
                &["-DA=1\n-DB"],
                &["-DA=1\n-DB", "c"],
                &["-DA=1", "-DB\nc"],
                &["ab", "c"],
                &["c", "ab"],
                &["a", "bc"],
                &["include-dirs"],
                &["-Wall"],
                &["-Wl,--as-needed"],
                &["-std=c99"],
            ] {
                let mut input = defaults();
                set(
                    &mut input.build_flags,
                    list.iter().map(|&s| s.to_owned()).collect(),
                );
                cases.push((format!("{name} = {list:?}"), fingerprint(input)));
            }
        }
        assert_distinct(cases);
    }

    /// Each case is what a target declares in addition to `base`, alone and
    /// between two other targets.
    fn assert_targets_distinct(base: &str, cases: &[&str]) {
        for others in [vec![], vec![target(base, r#"{ "name": "other" }"#)]] {
            assert_distinct(cases.iter().map(|&fields| {
                let targets = [&others[..], &[target(base, fields)], &others].concat();
                let name = format!("{fields} in {} targets", targets.len());
                let input = BuildConfigurationInput {
                    targets: &targets,
                    ..defaults()
                };
                (name, fingerprint(input))
            }));
        }
    }

    #[test]
    fn fingerprint_covers_the_sources_and_dependencies_of_a_target() {
        assert_targets_distinct(
            r#"{ "kind": "library" }"#,
            &[
                "{}",
                r#"{ "kind": "header-only" }"#,
                r#"{ "sources": ["a.c"] }"#,
                r#"{ "sources": ["a.c", "b.c"] }"#,
                r#"{ "sources": ["b.c", "a.c"] }"#,
                r#"{ "conditional_sources": [{ "condition": "os = \"linux\"", "sources": ["a.c"] }] }"#,
                r#"{ "conditional_sources": [{ "condition": "os = \"macos\"", "sources": ["a.c"] }] }"#,
                r#"{ "conditional_sources": [{ "condition": "os = \"linux\"", "sources": ["a.c", "b.c"] }] }"#,
                r#"{ "deps": ["zlib"] }"#,
                r#"{ "deps": [{ "name": "zlib", "public": true }] }"#,
                r#"{ "deps": ["zlib", "png"] }"#,
                r#"{ "deps": ["png", "zlib"] }"#,
                r#"{ "required_features": ["zlib"] }"#,
            ],
        );
    }

    #[test]
    fn fingerprint_covers_the_compile_settings_of_a_target() {
        assert_targets_distinct(
            r#"{ "kind": "library", "sources": ["src/a.c"] }"#,
            &[
                "{}",
                r#"{ "name": "lib" }"#,
                r#"{ "kind": "shared-library" }"#,
                r#"{ "kind": "executable" }"#,
                r#"{ "defines": ["A=1"] }"#,
                r#"{ "defines": ["A=2"] }"#,
                r#"{ "defines": ["A=1", "B"] }"#,
                r#"{ "defines": ["B", "A=1"] }"#,
                r#"{ "defines": ["A=1"], "name": "lib" }"#,
                r#"{ "include_dirs": ["include"] }"#,
                r#"{ "include_dirs": ["include", "vendor"] }"#,
                r#"{ "include_dirs": ["vendor", "include"] }"#,
                r#"{ "include_dirs": ["include"], "name": "lib" }"#,
                r#"{ "instruction_sets": { "src/a.c": [] } }"#,
                r#"{ "instruction_sets": { "src/a.c": ["sse4.1"] } }"#,
                r#"{ "instruction_sets": { "src/a.c": ["avx2"] } }"#,
                r#"{ "fp_contract": "off" }"#,
                r#"{ "fp_contract": "off", "name": "lib" }"#,
                r#"{ "fp_contract": "off", "float_store": true }"#,
                r#"{ "float_store": true }"#,
                r#"{ "float_store": true, "name": "lib" }"#,
                r#"{ "strict_aliasing": false }"#,
                r#"{ "wrapv": true }"#,
                r#"{ "objc_arc": true }"#,
            ],
        );
    }

    #[test]
    fn fingerprint_covers_the_interface_defines_of_a_target() {
        assert_targets_distinct(
            r#"{ "kind": "header-only" }"#,
            &[
                "{}",
                r#"{ "interface_defines": ["API"] }"#,
                r#"{ "interface_defines": ["API=1"] }"#,
                r#"{ "interface_defines": ["WIN32", "API"] }"#,
                r#"{ "conditional_interface_defines": [{ "condition": "os = \"windows\"", "defines": ["API"] }] }"#,
                r#"{ "interface_defines": ["API"], "conditional_interface_defines": [{ "condition": "os = \"windows\"", "defines": ["WIN32"] }] }"#,
                r#"{ "interface_defines": ["API=1"], "conditional_interface_defines": [{ "condition": "os = \"windows\"", "defines": ["WIN32"] }] }"#,
                r#"{ "interface_defines": ["API"], "conditional_interface_defines": [{ "condition": "os = \"windows\"", "defines": ["WIN32=1"] }] }"#,
                r#"{ "interface_defines": ["API"], "conditional_interface_defines": [{ "condition": "os = \"windows\"", "defines": ["LEVEL=1"] }] }"#,
                r#"{ "interface_defines": ["API"], "conditional_interface_defines": [{ "condition": "os = \"windows\"", "defines": ["LEVEL=2"] }] }"#,
                r#"{ "interface_defines": ["API"], "conditional_interface_defines": [{ "condition": "os = \"linux\"", "defines": ["WIN32"] }] }"#,
                r#"{ "interface_defines": ["API", "WIN32"], "conditional_interface_defines": [{ "condition": "os = \"windows\"", "defines": [] }] }"#,
            ],
        );
    }

    #[test]
    fn fingerprint_covers_which_source_a_setting_of_a_target_names() {
        assert_targets_distinct(
            r#"{ "kind": "executable", "sources": ["src/a.cc", "src/b.cc"] }"#,
            &[
                "{}",
                r#"{ "instruction_sets": { "src/a.cc": ["avx2"] } }"#,
                r#"{ "instruction_sets": { "src/b.cc": ["avx2"] } }"#,
                r#"{ "header_units": { "src/a.cc": ["a.h", "b.h"] } }"#,
                r#"{ "header_units": { "src/a.cc": ["b.h", "a.h"] } }"#,
                r#"{ "header_units": { "src/a.cc": ["a.h,b.h"] } }"#,
                r#"{ "header_units": { "src/b.cc": ["a.h", "b.h"] } }"#,
                r#"{ "header_units": { "src/a.cc": ["a.h", "b.h"], "a.h": ["c.h"] } }"#,
                r#"{ "header_units": { "src/a.cc": ["a.h", "b.h"], "b.h": ["c.h"] } }"#,
                r#"{ "pch": { "c": "pch.h" } }"#,
                r#"{ "pch": { "cxx": "pch.h" } }"#,
                r#"{ "pch": { "cxx": "other.h" } }"#,
                r#"{ "pch": { "cxx": "pch.h", "exclude": ["src/a.cc"] } }"#,
                r#"{ "pch": { "cxx": "pch.h", "exclude": ["src/b.cc"] } }"#,
                r#"{ "pch": { "cxx": "pch.h", "exclude": ["src/a.cc", "src/b.cc"] } }"#,
            ],
        );
    }

    /// Each case is what the package declares of its dependencies beside
    /// their `source`.
    #[test]
    fn fingerprint_covers_the_declarations_of_dependencies() {
        let cases = [
            "[]",
            r#"[{ "name": "zlib" }]"#,
            r#"[{ "name": "png" }]"#,
            r#"[{ "name": "zlib", "kind": "dev" }]"#,
            r#"[{ "name": "zlib", "kind": "build" }]"#,
            r#"[{ "name": "zlib", "kind": "build", "targets": ["z"] }]"#,
            r#"[{ "name": "zlib", "condition": "os = \"macos\"" }]"#,
            r#"[{ "name": "zlib", "condition": "os = \"linux\"" }]"#,
            r#"[{ "name": "zlib", "optional": true }]"#,
            r#"[{ "name": "zlib", "ignore_interface_standard": true }]"#,
            r#"[{ "name": "png", "ignore_interface_standard": true }]"#,
            r#"[{ "name": "zlib", "kind": "dev", "ignore_interface_standard": true }]"#,
            r#"[{ "name": "zlib", "condition": "os = \"macos\"", "ignore_interface_standard": true }]"#,
            r#"[{ "name": "zlib", "optional": true, "ignore_interface_standard": true }]"#,
            // A test takes the entry of `[dependencies]` over the other.
            r#"[{ "name": "zlib" }, { "name": "zlib", "kind": "dev", "ignore_interface_standard": true }]"#,
        ];
        let dependencies = |declared: &str| -> Vec<crate::Dependency> {
            let mut list: Vec<serde_json::Value> = serde_json::from_str(declared).unwrap();
            for dependency in &mut list {
                dependency["source"] = serde_json::json!({ "version": "*" });
            }
            serde_json::from_value(list.into())
                .unwrap_or_else(|error| panic!("{declared}: {error}"))
        };
        assert_distinct(cases.map(|declared| {
            let input = BuildConfigurationInput {
                dependencies: &dependencies(declared),
                ..defaults()
            };
            (declared, fingerprint(input))
        }));
    }

    #[test]
    fn fingerprint_covers_each_setting_of_the_profile() {
        let fingerprint = |profile| {
            fingerprint(BuildConfigurationInput {
                profile,
                ..defaults()
            })
        };
        let name = ProfileName::new("fast").unwrap();
        let release = resolve_profile(&ProfileSelection::release_alias(), &BTreeMap::new());
        assert_distinct([
            ("dev", fingerprint(dev())),
            ("release", fingerprint(release.unwrap())),
            ("name", fingerprint(ResolvedProfile { name, ..dev() })),
            (
                "debug",
                fingerprint(ResolvedProfile {
                    debug: false,
                    ..dev()
                }),
            ),
            (
                "opt-level",
                fingerprint(ResolvedProfile {
                    opt_level: OptLevel::O1,
                    ..dev()
                }),
            ),
            (
                "assertions",
                fingerprint(ResolvedProfile {
                    assertions: false,
                    ..dev()
                }),
            ),
        ]);
    }

    /// The configuration of a package built with `tools`, each a kind and
    /// how the user named it.
    fn with_tools(tools: &[(&str, &str)]) -> BuildConfigurationInput<'static> {
        let mut input = defaults();
        for &(kind, spec) in tools {
            input.toolchain.tools.insert(kind.into(), spec.into());
        }
        input
    }

    fn with_sysroot(sysroot: &str) -> BuildConfigurationInput<'static> {
        let mut input = defaults();
        input.toolchain.sysroot = Some(sysroot.into());
        input
    }

    fn with_wrapper(
        spec: &str,
        source: crate::CompilerWrapperSource,
        version: Option<&str>,
    ) -> BuildConfigurationInput<'static> {
        let mut input = defaults();
        input.toolchain.compiler_wrapper = Some(CompilerWrapperSummary {
            kind: crate::CompilerWrapperKind::from_spec(&crate::ToolSpec::parse(spec)),
            spec: spec.into(),
            source,
            version: version.map(Into::into),
        });
        input
    }

    #[test]
    fn fingerprint_covers_the_tools_without_their_provenance() {
        use crate::CompilerWrapperSource::{Cli, Env};
        let with_target = |target: &str| {
            let mut input = defaults();
            input.toolchain.target = Some(target.into());
            input
        };
        assert_distinct(
            [
                ("nothing", defaults()),
                ("C++ compiler", with_tools(&[("cxx", "clang++")])),
                ("another C++ compiler", with_tools(&[("cxx", "g++")])),
                ("C compiler", with_tools(&[("cc", "clang")])),
                ("another C compiler", with_tools(&[("cc", "gcc")])),
                ("clang-cl for C++", with_tools(&[("cxx", "clang-cl")])),
                ("clang-cl for C", with_tools(&[("cc", "clang-cl")])),
                ("both", with_tools(&[("cc", "clang"), ("cxx", "g++")])),
                ("wrapper", with_wrapper("ccache", Cli, None)),
                ("its version", with_wrapper("ccache", Cli, Some("4.8.0"))),
                (
                    "another version",
                    with_wrapper("ccache", Cli, Some("4.9.0")),
                ),
                ("its path", with_wrapper("/opt/ccache", Cli, None)),
                ("another wrapper", with_wrapper("sccache", Cli, None)),
                ("target", with_target("x86_64-apple-macos13")),
                ("another target", with_target("aarch64-apple-macos13")),
                ("sysroot", with_sysroot("sdks/A.sdk")),
                ("another sysroot", with_sysroot("sdks/B.sdk")),
            ]
            .map(|(name, input)| (name, fingerprint(input))),
        );
        let mut sourced = with_tools(&[("cxx", "clang++")]);
        sourced.toolchain.sources.insert("cxx".into(), "env".into());
        assert_eq!(
            fingerprint(sourced),
            fingerprint(with_tools(&[("cxx", "clang++")]))
        );
        assert_eq!(
            fingerprint(with_wrapper("ccache", Cli, None)),
            fingerprint(with_wrapper("ccache", Env, None))
        );
    }

    #[test]
    fn as_json_renders_the_wrapper_and_the_sysroot() {
        let toolchain = |input| {
            let configuration = BuildConfiguration::resolve(input).unwrap();
            configuration.as_json()["toolchain"].take()
        };
        let wrapper = |input| toolchain(input)["compiler_wrapper"].to_string();
        assert_eq!(wrapper(defaults()), "null");
        assert_eq!(
            wrapper(with_wrapper(
                "ccache",
                crate::CompilerWrapperSource::Cli,
                Some("4.8.0")
            )),
            r#"{"kind":"ccache","spec":"ccache","source":"cli","version":"4.8.0"}"#
        );
        assert_eq!(
            wrapper(with_wrapper(
                "ccache",
                crate::CompilerWrapperSource::WorkspaceConfig,
                None
            )),
            r#"{"kind":"ccache","spec":"ccache","source":"workspace-config"}"#
        );
        assert_eq!(
            toolchain(with_sysroot("sdks/A.sdk"))["sysroot"],
            "sdks/A.sdk"
        );
    }
}
