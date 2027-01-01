use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use vstd::prelude::{verus_spec, verus_verify};

use cabin_core::standard_compatibility::{ConsumerStandards, dependency_attributes};
use cabin_core::{
    CStandard, CompilerWrapperRequest, Condition, CxxStandard, DependencyKind, Package,
    PackageName, PatchManifestSettings, ProfileDefinition, ProfileName, TargetName, TargetPlatform,
    ToolchainSettings, resolve_language_standards,
};

/// Root-manifest policy settings that apply workspace-wide even
/// when the entry manifest is a pure `[workspace]` manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RootSettings {
    pub profiles: BTreeMap<ProfileName, ProfileDefinition>,
    pub toolchain: ToolchainSettings,
    pub compiler_wrapper: Option<CompilerWrapperRequest>,
    pub patches: PatchManifestSettings,
    pub allow_standard_header_shadowing: Vec<PackageName>,
}

impl From<cabin_manifest::RootSettings> for RootSettings {
    fn from(value: cabin_manifest::RootSettings) -> Self {
        Self {
            profiles: value.profiles,
            toolchain: value.toolchain,
            compiler_wrapper: value.compiler_wrapper,
            patches: value.patches,
            allow_standard_header_shadowing: value.allow_standard_header_shadowing,
        }
    }
}

/// A loaded set of Cabin packages (local packages plus any supplied
/// registry sources) with their dependency edges resolved.
///
/// Packages appear in topological order: a package's dependencies
/// always appear before the package itself in [`PackageGraph::packages`].
// The proofs that take a graph never look inside.
#[cfg_attr(verus_only, verifier::external_body)]
#[verus_verify]
pub struct PackageGraph {
    /// Path to the manifest the user passed (canonicalized to absolute).
    pub root_manifest_path: PathBuf,
    /// Directory containing the root manifest.
    pub root_dir: PathBuf,
    /// Whether the root manifest declares a `[workspace]` table.
    pub is_workspace_root: bool,
    /// If the root manifest itself is a package (i.e. has a `[package]`
    /// table), the index of that package in [`PackageGraph::packages`].
    pub root_package: Option<usize>,
    /// Root-manifest policy settings.  For package roots this
    /// mirrors the root package's root-owned fields; for pure
    /// workspace roots this is the only place those settings are
    /// exposed.
    pub root_settings: RootSettings,
    /// Indices of the primary packages: the set `--workspace` selects
    /// and `--package` / `--exclude` may name.
    ///
    /// For a single package this is the root.  For a workspace root it
    /// is the root package, if any, plus every `[workspace.members]`
    /// member not removed by `[workspace.exclude]`.  Path dependencies
    /// pulled in transitively are *not* primary.
    pub primary_packages: Vec<usize>,
    /// Indices of packages listed under
    /// `[workspace.default-members]`, validated to be members.  Empty
    /// when the workspace declares no defaults - callers fall back to
    /// the documented "all members" behavior.  Always a subset of
    /// `primary_packages`.
    pub default_members: Vec<usize>,
    /// Relative paths under `root_dir` for any directories
    /// dropped by `[workspace.exclude]`.  Carried through purely for
    /// metadata reporting; the loader has already removed them from
    /// `primary_packages`.
    pub excluded_members: Vec<PathBuf>,
    /// All loaded packages, in topological order.
    pub packages: Vec<WorkspacePackage>,
}

// Verus verifies derived implementations, but it cannot look into this type.
impl std::fmt::Debug for PackageGraph {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            root_manifest_path,
            root_dir,
            is_workspace_root,
            root_package,
            root_settings,
            primary_packages,
            default_members,
            excluded_members,
            packages,
        } = self;
        f.debug_struct("PackageGraph")
            .field("root_manifest_path", root_manifest_path)
            .field("root_dir", root_dir)
            .field("is_workspace_root", is_workspace_root)
            .field("root_package", root_package)
            .field("root_settings", root_settings)
            .field("primary_packages", primary_packages)
            .field("default_members", default_members)
            .field("excluded_members", excluded_members)
            .field("packages", packages)
            .finish()
    }
}

impl Clone for PackageGraph {
    fn clone(&self) -> Self {
        Self {
            root_manifest_path: self.root_manifest_path.clone(),
            root_dir: self.root_dir.clone(),
            is_workspace_root: self.is_workspace_root,
            root_package: self.root_package,
            root_settings: self.root_settings.clone(),
            primary_packages: self.primary_packages.clone(),
            default_members: self.default_members.clone(),
            excluded_members: self.excluded_members.clone(),
            packages: self.packages.clone(),
        }
    }
}

impl PackageGraph {
    /// The name and version of the root package, or a synthetic identity
    /// for a workspace root without one.
    ///
    /// Outside Verus: a graph has no specification.  Two CLI tests of
    /// `cabin resolve` cover the cases,
    /// `verbose_resolution_reports_lockfile_changes_outside_the_json` and
    /// `resolve_pure_workspace_refuses_an_index_naming_the_synthetic_root`.
    pub fn root_identity(&self) -> (cabin_core::PackageName, semver::Version) {
        match self.root_package {
            Some(idx) => {
                let root = &self.packages[idx].package;
                (root.name.clone(), root.version.clone())
            }
            None => synthetic_root_identity(),
        }
    }

    /// Index of the package named `name` in [`PackageGraph::packages`].
    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.packages
            .iter()
            .position(|p| p.package.name.as_str() == name)
    }

    /// The `kind` dependency edges of `package` that are
    /// [active](Self::is_active).
    pub fn active_edges<'g>(
        &'g self,
        package: usize,
        kind: DependencyKind,
        platform: &TargetPlatform,
        enabled_optional_deps: &BTreeSet<String>,
    ) -> impl Iterator<Item = &'g DependencyEdge> {
        self.packages[package].deps.iter().filter(move |edge| {
            edge.kind == kind && self.is_active(package, edge, platform, enabled_optional_deps)
        })
    }

    /// Whether `edge`, one of `package`'s, is active on `platform`, the
    /// platform of the context that builds `package`.  An
    /// `optional = true` entry is active only when
    /// `enabled_optional_deps`, that context's for `package`, names it.
    pub fn is_active(
        &self,
        package: usize,
        edge: &DependencyEdge,
        platform: &TargetPlatform,
        enabled_optional_deps: &BTreeSet<String>,
    ) -> bool {
        let name = &self.packages[edge.index].package.name;
        edge.matches_platform(platform)
            && (enabled_optional_deps.contains(name.as_str())
                || !self.packages[package]
                    .package
                    .dependencies
                    .iter()
                    .any(|dep| {
                        dep.optional
                            && dep.kind == edge.kind
                            && dep.name == *name
                            && dep.condition == edge.condition
                    }))
    }

    /// The consumer standards for standard-aware version preference:
    /// per language, the minimum effective implementation standard
    /// (D6 `impl_L`) across the targets of `members` that implement
    /// it.  `None` for a language none of them compiles - it
    /// then imposes nothing on candidate ordering.
    ///
    /// `members` must be the package set the resolve is actually for -
    /// the selected closure
    /// ([`ResolvedSelection::closure`](crate::ResolvedSelection::closure)),
    /// not the whole graph - so an unselected member never lowers the
    /// consumer standard for a scoped resolve.  `primary` is the
    /// originally selected subset
    /// ([`ResolvedSelection::packages`](crate::ResolvedSelection::packages));
    /// the rest of `members` are transitive path dependencies.
    ///
    /// A target counts when this invocation can build it and its
    /// `required-features` are satisfied by `enabled_features` (keyed by
    /// package index):
    /// - a primary package's default-buildable targets, plus its dev-only
    ///   (`test` / `example`) targets when `dev_for` names the package
    ///   (the set whose `[dev-dependencies]` this invocation activates,
    ///   e.g. `cabin test`);
    /// - a path dependency's archive-producing (library) targets only:
    ///   it is built for the libraries its consumers link, never for its
    ///   own executables or tests.
    ///
    /// The set is every such target of the selected packages, not the
    /// single target a `--bin` / `--example` / test-name narrows a later
    /// build to: `cabin.lock` is shared per project, so its versions must
    /// suit every target `cabin build` compiles.
    ///
    /// The set over-approximates in three places, none of which a
    /// per-target reachability walk (the planner's post-resolution job)
    /// refines here: dev-only targets count whenever `dev_for` activates
    /// them; a path dependency's libraries count whether or not a
    /// consumer target links them; and a path dependency reached only
    /// through a feature-disabled optional edge counts, because the
    /// loader records optional path edges unconditionally (only disabled
    /// optional registry deps are pruned) and this walk does no
    /// feature-reachability pruning of `members`.  Each is safe: an extra
    /// target can only lower a per-language minimum, so it can only
    /// prefer an older, more broadly compatible version and never changes
    /// solvability.  Undercounting is not: a selected target may name an
    /// `example` in its `deps`, which the planner then compiles, so
    /// excluding examples could lock a version that example cannot
    /// consume.  Exactness is not required because post-resolution
    /// validation remains the correctness authority.
    #[must_use]
    pub fn consumer_standards(
        &self,
        members: &BTreeSet<usize>,
        primary: &[usize],
        enabled_features: &HashMap<usize, BTreeSet<String>>,
        dev_for: &BTreeSet<String>,
    ) -> ConsumerStandards {
        let empty = BTreeSet::new();
        let mut c: Option<CStandard> = None;
        let mut cxx: Option<CxxStandard> = None;
        for &index in members {
            let member = &self.packages[index];
            let is_primary = primary.contains(&index);
            let enabled = enabled_features.get(&index).unwrap_or(&empty);
            let dev_active = dev_for.contains(member.package.name.as_str());
            let resolved = resolve_language_standards(&member.package.language);
            for target in &member.package.targets {
                // A header-only target has no translation units, so as a
                // consumer it compiles nothing (D7 `langs = empty`)
                // and imposes no consumer level - even though
                // `dependency_attributes` reports its header-only
                // inference on the dependency side.
                if target.kind.is_header_only() {
                    continue;
                }
                let built = if is_primary {
                    target.kind.is_default_buildable() || (dev_active && target.kind.is_dev_only())
                } else {
                    target.kind.is_linkable() || target.kind.is_loaded()
                };
                if !built || !target.missing_required_features(enabled).is_empty() {
                    continue;
                }
                let attributes = dependency_attributes(target, &resolved, &member.package.language);
                if let Some(level) = attributes.impl_c {
                    c = Some(c.map_or(level, |current| current.min(level)));
                }
                if let Some(level) = attributes.impl_cxx {
                    cxx = Some(cxx.map_or(level, |current| current.min(level)));
                }
            }
        }
        ConsumerStandards { c, cxx }
    }
}

/// A single loaded package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspacePackage {
    pub package: Package,
    /// Absolute path to this package's `cabin.toml`.
    pub manifest_path: PathBuf,
    /// Absolute path to the directory containing `manifest_path`.
    pub manifest_dir: PathBuf,
    /// The workspace root manifest that this package takes its
    /// `workspace = true` values from: that of its own workspace, which
    /// need not be the loaded one.  `None` when it inherits nothing.
    pub inherits_from: Option<PathBuf>,
    /// Resolved package-dependency edges, in declaration order.
    /// Each edge carries the index of the depended-on package
    /// inside [`PackageGraph::packages`] together with the
    /// [`DependencyKind`] under which it was declared.
    ///
    /// `Normal`- and `Build`-kind edges always appear here.  `Dev`-kind edges
    /// appear only when the loader was asked to activate this
    /// package's `[dev-dependencies]` via
    /// `WorkspaceLoadOptions::include_dev_for` - `cabin test` does
    /// that for the selected packages; ordinary commands keep dev
    /// deps declaration-only.  The kind is preserved per-edge so
    /// consumers can filter appropriately.
    pub deps: Vec<DependencyEdge>,
    /// Whether this package was loaded from a local source tree
    /// or from an extracted registry archive.
    pub kind: PackageKind,
}

/// For each package, the indices of the packages its edges lead to.
pub(crate) fn dependency_indices(packages: &[WorkspacePackage]) -> Vec<Vec<usize>> {
    packages
        .iter()
        .map(|package| package.deps.iter().map(|edge| edge.index).collect())
        .collect()
}

/// A single resolved package-dependency edge in the package graph.
///
/// The graph holds every platform's edges: the lockfile serves every
/// platform, so the loader keeps `[target.'cfg(...)'.<kind>]` entries
/// whatever their condition, and consumers that build for one
/// platform filter with [`DependencyEdge::matches_platform`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct DependencyEdge {
    /// Index of the depended-on package in [`PackageGraph::packages`].
    pub index: usize,
    /// Which manifest section this edge was declared under.
    pub kind: DependencyKind,
    /// `Some` when this edge originated from a
    /// `[target.'cfg(...)'.<kind>]` table; `None` for unconditional
    /// edges.
    pub condition: Option<Condition>,
    /// Whether the declaration opted this edge out of the
    /// standard-compatibility check with
    /// `ignore-interface-standard = true`.  Per-edge by design.
    /// The sources of a mixed-language target all see such a
    /// dependency, whether or not the check runs.
    pub ignore_interface_standard: bool,
    /// A build edge's `targets` (see [`cabin_core::Dependency::targets`]).
    pub targets: BTreeSet<TargetName>,
}

impl DependencyEdge {
    /// Whether this edge's condition, if any, holds on `platform`.
    #[verus_spec(active =>
        ensures match self.condition {
            None => active,
            Some(c) => cabin_core::condition::platform_only(c)
                ==> active == cabin_core::condition::applies(c, *platform),
        },
    )]
    pub fn matches_platform(&self, platform: &TargetPlatform) -> bool {
        match &self.condition {
            None => true,
            Some(condition) => condition.on_platform(platform),
        }
    }
}

/// Where a [`WorkspacePackage`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[verus_verify]
pub enum PackageKind {
    /// A local-filesystem package: the workspace root or a member, a
    /// `path = "..."` dependency, or a `[patch]`ed package.
    ///
    /// `Local` is the trust boundary used when deciding whether to honor
    /// a package's own raw `[profile]` compiler/linker flags: every
    /// `Local` source is user-controlled.  Root / members / path deps are
    /// local working trees, and patches are local override copies.  The
    /// loader guarantees a downloaded registry archive can never
    /// introduce a `Local` package, because it rejects `path`
    /// dependencies declared by a [`PackageKind::Registry`] package.
    Local,
    /// A registry package whose source archive was already fetched and
    /// extracted into the artifact cache.  Untrusted: its own `[profile]`
    /// `cflags` / `cxxflags` / `ldflags` are dropped during build-flag
    /// resolution.
    Registry,
}

impl PackageKind {
    /// Only a registry package gets its declarations from the index.
    /// A local patch supplies its own, even when it replaces a published version.
    #[verus_spec(registry => ensures registry == (self is Registry))]
    pub fn is_registry(self) -> bool {
        matches!(self, Self::Registry)
    }
}

/// Synthesize a root identity for resolving over a pure-workspace
/// root (no `[package]`).  The resolver uses it for diagnostic output
/// only, but it must not name a package the resolution reaches, or the
/// resolver would read that package as the root.  Every valid name is
/// one some registry could publish, so it lives under `cabin`, a scope
/// the hosted registry reserves (`api/src/names.rs`), and the
/// resolve path refuses any other index that carries or depends on it.
fn synthetic_root_identity() -> (cabin_core::PackageName, semver::Version) {
    let name =
        cabin_core::PackageName::new("cabin/workspace").expect("literal is a valid package name");
    (name, semver::Version::new(0, 0, 0))
}

#[cfg(test)]
mod consumer_standards_tests {
    use super::*;
    use cabin_core::{
        CxxStandard, Features, LanguageStandardSettings, PackageConfigInput, PackageName,
        StandardDeclaration, Target, TargetKind, TargetName,
    };
    use camino::Utf8PathBuf;

    fn compiled_target(name: &str, ext: &str, language: LanguageStandardSettings) -> Target {
        Target {
            name: TargetName::new(name).unwrap(),
            kind: TargetKind::Library,
            sources: vec![Utf8PathBuf::from(format!("src/{name}.{ext}"))],
            include_dirs: Vec::new(),
            defines: Vec::new(),
            deps: Vec::new(),
            required_features: Vec::new(),
            language,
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
            pch: cabin_core::PrecompiledHeaders::default(),
        }
    }

    fn gated_target(
        name: &str,
        ext: &str,
        language: LanguageStandardSettings,
        required_features: &[&str],
    ) -> Target {
        Target {
            required_features: required_features.iter().map(|f| (*f).to_owned()).collect(),
            ..compiled_target(name, ext, language)
        }
    }

    fn header_only_target(name: &str, language: LanguageStandardSettings) -> Target {
        Target {
            kind: TargetKind::HeaderOnly,
            sources: Vec::new(),
            include_dirs: vec![Utf8PathBuf::from("include")],
            ..compiled_target(name, "h", language)
        }
    }

    fn executable_target(name: &str, ext: &str, language: LanguageStandardSettings) -> Target {
        Target {
            kind: TargetKind::Executable,
            ..compiled_target(name, ext, language)
        }
    }

    fn member(name: &str, targets: Vec<Target>) -> WorkspacePackage {
        member_with_features(name, targets, Features::default())
    }

    fn member_with_features(
        name: &str,
        targets: Vec<Target>,
        features: Features,
    ) -> WorkspacePackage {
        let package = Package::with_config(PackageConfigInput {
            name: PackageName::new(name).unwrap(),
            version: semver::Version::new(1, 0, 0),
            targets,
            dependencies: Vec::new(),
            features,
        })
        .unwrap();
        WorkspacePackage {
            package,
            manifest_path: PathBuf::from(format!("/ws/{name}/cabin.toml")),
            manifest_dir: PathBuf::from(format!("/ws/{name}")),
            inherits_from: None,
            deps: Vec::new(),
            kind: PackageKind::Local,
        }
    }

    fn graph(packages: Vec<WorkspacePackage>) -> PackageGraph {
        PackageGraph {
            root_manifest_path: PathBuf::from("/ws/cabin.toml"),
            root_dir: PathBuf::from("/ws"),
            is_workspace_root: true,
            root_package: None,
            root_settings: RootSettings::default(),
            primary_packages: (0..packages.len()).collect(),
            default_members: Vec::new(),
            excluded_members: Vec::new(),
            packages,
        }
    }

    fn cxx(level: CxxStandard) -> LanguageStandardSettings {
        LanguageStandardSettings {
            cxx_standard: Some(StandardDeclaration::Declared(level)),
            ..Default::default()
        }
    }

    fn c(level: CStandard) -> LanguageStandardSettings {
        LanguageStandardSettings {
            c_standard: Some(StandardDeclaration::Declared(level)),
            ..Default::default()
        }
    }

    #[test]
    fn consumer_standard_is_the_workspace_minimum_per_language() {
        let workspace = graph(vec![
            member(
                "a",
                vec![compiled_target("a", "cc", cxx(CxxStandard::Cxx20))],
            ),
            member(
                "b",
                vec![
                    compiled_target("b", "cc", cxx(CxxStandard::Cxx17)),
                    compiled_target("bc", "c", c(CStandard::C17)),
                ],
            ),
        ]);
        let all: BTreeSet<usize> = (0..workspace.packages.len()).collect();
        let consumer =
            workspace.consumer_standards(&all, &[0, 1], &HashMap::new(), &BTreeSet::new());
        assert_eq!(consumer.cxx, Some(CxxStandard::Cxx17));
        assert_eq!(consumer.c, Some(CStandard::C17));
    }

    /// Only the given members count: scoping to the C++20 member alone
    /// keeps the consumer at C++20 even though a C++17 member exists in
    /// the graph - a scoped resolve is not lowered by an unselected
    /// member.
    #[test]
    fn consumer_standard_is_scoped_to_the_given_members() {
        let workspace = graph(vec![
            member(
                "app20",
                vec![compiled_target("app20", "cc", cxx(CxxStandard::Cxx20))],
            ),
            member(
                "other17",
                vec![compiled_target("other17", "cc", cxx(CxxStandard::Cxx17))],
            ),
        ]);
        let only_app20: BTreeSet<usize> = [0].into_iter().collect();
        let consumer =
            workspace.consumer_standards(&only_app20, &[0], &HashMap::new(), &BTreeSet::new());
        assert_eq!(consumer.cxx, Some(CxxStandard::Cxx20));
    }

    /// A target gated behind an unenabled feature does not lower the
    /// consumer standard; enabling its feature counts it.
    #[test]
    fn feature_gated_target_does_not_lower_consumer_until_enabled() {
        let features = Features::new(
            Vec::new(),
            [("legacy".to_owned(), Vec::new())].into_iter().collect(),
        )
        .unwrap();
        let workspace = graph(vec![member_with_features(
            "app",
            vec![
                compiled_target("app", "cc", cxx(CxxStandard::Cxx20)),
                gated_target("legacy", "cc", cxx(CxxStandard::Cxx17), &["legacy"]),
            ],
            features,
        )]);
        let members: BTreeSet<usize> = [0].into_iter().collect();

        // Feature off: the c++17 target is not built, so the consumer
        // stays at c++20.
        assert_eq!(
            workspace
                .consumer_standards(&members, &[0], &HashMap::new(), &BTreeSet::new())
                .cxx,
            Some(CxxStandard::Cxx20)
        );

        // Feature on: the c++17 target is built and lowers the consumer.
        let enabled: HashMap<usize, BTreeSet<String>> =
            [(0, ["legacy".to_owned()].into_iter().collect())]
                .into_iter()
                .collect();
        assert_eq!(
            workspace
                .consumer_standards(&members, &[0], &enabled, &BTreeSet::new())
                .cxx,
            Some(CxxStandard::Cxx17)
        );
    }

    /// A dev-only (`test`) target counts only when this invocation
    /// activates the package's dev-dependencies (`dev_for`), matching
    /// `cabin test`; a plain build does not let it lower the consumer.
    #[test]
    fn dev_only_target_counts_only_for_dev_for_packages() {
        let test_target = Target {
            kind: TargetKind::Test,
            ..compiled_target("app_test", "cc", cxx(CxxStandard::Cxx17))
        };
        let workspace = graph(vec![member(
            "app",
            vec![
                compiled_target("app", "cc", cxx(CxxStandard::Cxx20)),
                test_target,
            ],
        )]);
        let members: BTreeSet<usize> = [0].into_iter().collect();

        // Plain build: the c++17 test target is not built.
        assert_eq!(
            workspace
                .consumer_standards(&members, &[0], &HashMap::new(), &BTreeSet::new())
                .cxx,
            Some(CxxStandard::Cxx20)
        );

        // `cabin test` on this package: the test target is built and
        // lowers the consumer.
        let dev_for: BTreeSet<String> = ["app".to_owned()].into_iter().collect();
        assert_eq!(
            workspace
                .consumer_standards(&members, &[0], &HashMap::new(), &dev_for)
                .cxx,
            Some(CxxStandard::Cxx17)
        );
    }

    /// An `example` is dev-only: it counts under `dev_for` (`cabin test`)
    /// exactly like a `test` target, and a plain build does not activate
    /// it.
    #[test]
    fn example_target_counts_under_dev_for() {
        let example_target = Target {
            kind: TargetKind::Example,
            ..compiled_target("app_example", "cc", cxx(CxxStandard::Cxx17))
        };
        let workspace = graph(vec![member(
            "app",
            vec![
                compiled_target("app", "cc", cxx(CxxStandard::Cxx20)),
                example_target,
            ],
        )]);
        let members: BTreeSet<usize> = [0].into_iter().collect();

        // Plain build: the c++17 example is not built.
        assert_eq!(
            workspace
                .consumer_standards(&members, &[0], &HashMap::new(), &BTreeSet::new())
                .cxx,
            Some(CxxStandard::Cxx20)
        );

        // `cabin test` activates dev-only targets: the c++17 example
        // lowers the consumer standard.
        let dev_for: BTreeSet<String> = ["app".to_owned()].into_iter().collect();
        assert_eq!(
            workspace
                .consumer_standards(&members, &[0], &HashMap::new(), &dev_for)
                .cxx,
            Some(CxxStandard::Cxx17)
        );
    }

    #[test]
    fn header_only_target_imposes_no_consumer_standard() {
        // A package whose only target is header-only compiles nothing.
        let workspace = graph(vec![member(
            "hdr",
            vec![header_only_target("hdr", cxx(CxxStandard::Cxx20))],
        )]);
        let members: BTreeSet<usize> = [0].into_iter().collect();
        let consumer =
            workspace.consumer_standards(&members, &[0], &HashMap::new(), &BTreeSet::new());
        assert_eq!(consumer.cxx, None);
        assert_eq!(consumer.c, None);

        // A header-only c++17 target beside a compiled c++20 library does
        // not lower the consumer below c++20.
        let workspace = graph(vec![member(
            "app",
            vec![
                header_only_target("hdr", cxx(CxxStandard::Cxx17)),
                compiled_target("app", "cc", cxx(CxxStandard::Cxx20)),
            ],
        )]);
        assert_eq!(
            workspace
                .consumer_standards(&members, &[0], &HashMap::new(), &BTreeSet::new())
                .cxx,
            Some(CxxStandard::Cxx20)
        );
    }

    /// A transitive path-dependency package is built only for the
    /// library targets its consumers link; its own executable is never
    /// built, so a non-primary member's executable does not lower the
    /// consumer standard.
    #[test]
    fn path_dependency_executable_does_not_lower_consumer() {
        let workspace = graph(vec![
            member(
                "app",
                vec![compiled_target("app", "cc", cxx(CxxStandard::Cxx20))],
            ),
            member(
                "dep",
                vec![
                    compiled_target("dep", "cc", cxx(CxxStandard::Cxx20)),
                    executable_target("dep_bin", "cc", cxx(CxxStandard::Cxx17)),
                ],
            ),
        ]);
        // `app` is the selected primary; `dep` is a transitive path
        // dependency (in the closure, not primary).
        let members: BTreeSet<usize> = [0, 1].into_iter().collect();
        let consumer =
            workspace.consumer_standards(&members, &[0], &HashMap::new(), &BTreeSet::new());
        assert_eq!(consumer.cxx, Some(CxxStandard::Cxx20));
    }

    #[test]
    fn empty_member_set_has_no_consumer_standard() {
        let workspace = graph(vec![member(
            "a",
            vec![compiled_target("a", "cc", cxx(CxxStandard::Cxx20))],
        )]);
        let consumer =
            workspace.consumer_standards(&BTreeSet::new(), &[], &HashMap::new(), &BTreeSet::new());
        assert_eq!(consumer.c, None);
        assert_eq!(consumer.cxx, None);
    }
}
