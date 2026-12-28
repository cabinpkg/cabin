//! `WorkspacePackage` selection across a [`PackageGraph`].
//!
//! `cabin` translates user flags (`--workspace`, `--package`,
//! `--exclude`, `--default-members`) into a [`PackageSelection`]
//! and hands it to [`resolve_package_selection`], which validates
//! the request against the graph and returns the deterministic
//! ordered list of selected primary-package indices.  Centralizing
//! this here keeps CLI code free of workspace-graph algorithms.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use vstd::prelude::*;

use crate::error::WorkspaceError;
use crate::graph::{PackageGraph, dependency_indices};
use crate::topo::postorder_from;

#[verus_verify]
mod dev;
pub use dev::{dev_primaries, needs_dev};
#[verus_verify]
mod lock;
pub use lock::{
    PinGroup, PinNode, PinSource, Retention, Supply, consider_disconnected_patches,
    dependency_applies, entry_stays, inspects_omitted, keeps_edge, keeps_unselected_entries,
    lists_dependency, local_pin_edge, locked_entry, needs_dev_path, needs_feature_check,
    pin_group_matches, registry_pin_source,
};
#[verus_verify]
mod one;
pub use one::OnePackage;

/// One package's declarations of a name that can be active together.
#[derive(Default)]
pub struct PinRequirements<'a> {
    /// Keep individual paths to check whether a dev manifest was read.
    pub paths: Vec<&'a std::path::Path>,
    versions: Vec<&'a semver::VersionReq>,
}

impl PinRequirements<'_> {
    /// A path alone cannot justify an old registry pin. Join typed
    /// comparators as in the resolver so pre-release opt-in applies to
    /// the whole group, even past the parser's limit for one string.
    pub fn joined_matches(&self, version: &semver::Version) -> Option<bool> {
        let (&first, rest) = self.versions.split_first()?;
        if rest.is_empty() {
            return Some(first.matches(version));
        }
        let mut joined = first.clone();
        for req in rest {
            joined.comparators.extend(req.comparators.iter().cloned());
        }
        Some(joined.matches(version))
    }
}

/// Group the loader's expanded declarations for both old pins and local
/// supplies. The caller supplies the declaring package's primary status.
/// Verus proves eligibility and membership, not the maps or version tests.
pub fn pin_groups(
    deps: &[cabin_core::Dependency],
    primary: bool,
) -> BTreeMap<(&cabin_core::PackageName, PinGroup), PinRequirements<'_>> {
    let mut groups = BTreeMap::<_, PinRequirements<'_>>::new();
    for dep in deps {
        let dev = dep.kind == cabin_core::DependencyKind::Dev;
        if !dependency_applies(dev, primary) {
            continue;
        }
        for group in [PinGroup::Required, PinGroup::Enabled, PinGroup::Dev] {
            if lock::pin_group_includes(group, dev, dep.optional) {
                let entry = groups.entry((&dep.name, group));
                match &dep.source {
                    cabin_core::DependencySource::Path(path) => {
                        entry.or_default().paths.push(path.as_std_path());
                    }
                    cabin_core::DependencySource::Version(req) => {
                        entry.or_default().versions.push(req);
                    }
                    cabin_core::DependencySource::Workspace { .. } => {}
                }
            }
        }
    }
    groups
}

/// The graph after the dev probe contains helpers loaded by different
/// members. For each pin, exclude every dev selection that supplies
/// its name locally. Group names with the same exclusions together.
pub struct PinSources<'a> {
    registry: BTreeMap<&'a cabin_core::PackageName, &'a semver::Version>,
    indices: BTreeMap<&'a cabin_core::PackageName, usize>,
    patches: &'a BTreeSet<cabin_core::PackageName>,
    owners: BTreeMap<&'a cabin_core::PackageName, Vec<usize>>,
    interacting: BTreeSet<usize>,
    opt_ins: OptIns<'a>,
    routes: BTreeMap<Vec<usize>, Vec<PinSource>>,
}

impl PinSources<'_> {
    /// Is the package present for these dev primaries?
    pub fn local_index(&self, name: &cabin_core::PackageName, dev: &[usize]) -> Option<usize> {
        let &index = self.indices.get(name)?;
        let owners = self.owners.get(name).map_or(&[][..], Vec::as_slice);
        lock::supplied(dev, owners).then_some(index)
    }

    pub fn is_patched(&self, name: &cabin_core::PackageName) -> bool {
        self.patches.contains(name)
    }

    /// Only co-select a member whose activation can change the
    /// availability of a local package or a pre-release opt-in.
    pub fn other_primaries(
        &self,
        graph: &PackageGraph,
        root: usize,
        pin: &cabin_core::PackageName,
        tests: bool,
    ) -> Vec<usize> {
        graph
            .primary_packages
            .iter()
            .copied()
            .filter(|&i| {
                let dev = if tests { std::slice::from_ref(&i) } else { &[] };
                lock::other_primary(
                    root,
                    i,
                    self.local_index(pin, dev),
                    tests,
                    self.opt_ins.donors.contains(&i),
                    self.interacting.contains(&i),
                    &graph.packages[i].package.dependencies,
                )
            })
            .collect()
    }

    /// These dev paths add local names to the original solve. Scopes
    /// supplying the same names can share a provider projection.
    pub fn additions(&self, dev: &[usize]) -> BTreeSet<&cabin_core::PackageName> {
        self.owners
            .keys()
            .copied()
            .filter(|name| self.local_index(name, dev).is_some())
            .collect()
    }

    /// Check versions known in this exact selection. A matching
    /// comparator in another manifest shows that the other constraints
    /// can fit. Its feature must still be activated in the same scope.
    /// Supply the target/build union for these dev roots. See the
    /// `SemVer` and pre-release cases in `lockfile_pins`.
    pub fn pin_activation<'a>(
        &self,
        graph: &'a PackageGraph,
        requested: bool,
        included: impl Iterator<Item = usize>,
        enabled: impl Fn(usize, &str) -> bool,
        dev: &[usize],
    ) -> Option<PinActivation<'a>> {
        let mut activation = PinActivation {
            requested,
            ..Default::default()
        };
        for i in included {
            for dep in &graph.packages[i].package.dependencies {
                let Some(req) = versioned_dep_active(dep, i, dev.contains(&i), &enabled) else {
                    continue;
                };
                let local = self
                    .local_index(&dep.name, dev)
                    .map(|i| &graph.packages[i].package.version);
                let Some(version) =
                    lock::active_version(local, self.registry.get(&dep.name).copied())
                else {
                    continue;
                };
                let witness = self.opt_ins.witnesses.get(&(&dep.name, version));
                let direct = req.matches(version);
                let joint = witness.map(|other| {
                    let group = PinRequirements {
                        versions: vec![req, *other],
                        paths: Vec::new(),
                    };
                    group.joined_matches(version) == Some(true)
                });
                match lock::admission(self.is_patched(&dep.name), direct, joint) {
                    lock::Admission::Rejected => return None,
                    lock::Admission::Direct => {}
                    lock::Admission::Offers => {
                        activation.offers.insert(&dep.name);
                    }
                    lock::Admission::Needs => {
                        activation.needs.insert(&dep.name);
                    }
                }
            }
        }
        lock::contributes(requested, !activation.offers.is_empty()).then_some(activation)
    }

    /// Only query names from the previous lock with indices in this graph.
    pub fn claim(
        &self,
        index: usize,
        group: PinGroup,
        name: &cabin_core::PackageName,
    ) -> PinSource {
        let excluded = self.owners.get(name).map_or(&[][..], Vec::as_slice);
        lock::claim_source(self.routes[excluded][index], index, group, excluded)
    }
}

/// For each newly loaded package, record the members whose dev paths
/// load it. A disabled path can supply a name. Loading all patches
/// before the probe does not make them independent activation roots.
/// The loader guarantees an acyclic graph and valid indices. Verus
/// verifies the traversal but cannot inspect the graph or identify names.
fn dev_owners(
    graph: &PackageGraph,
    present: impl Fn(&cabin_core::PackageName) -> bool,
) -> BTreeMap<&cabin_core::PackageName, Vec<usize>> {
    let mut owners = BTreeMap::<_, Vec<_>>::new();
    let edges: Vec<Vec<_>> = graph
        .packages
        .iter()
        .map(|pkg| {
            pkg.deps
                .iter()
                .filter(|edge| edge.kind.is_resolved_by_default())
                .map(|edge| edge.index)
                .collect()
        })
        .collect();
    for &primary in &graph.primary_packages {
        let roots: Vec<_> = graph.packages[primary]
            .deps
            .iter()
            .filter(|edge| edge.kind == cabin_core::DependencyKind::Dev)
            .map(|edge| edge.index)
            .collect();
        if roots.is_empty() {
            continue;
        }
        for i in postorder_from(&edges, &roots)
            .expect("the loader validates every index")
            .expect("the loader rejects cycles")
        {
            let name = &graph.packages[i].package.name;
            if !present(name) {
                owners.entry(name).or_default().push(primary);
            }
        }
    }
    owners
}

/// Classify the local manifests and their registry claims.
/// The workspace combines requirements before resolution. A dormant
/// fork can also enter through a registry dependency, whose constraints
/// apply independently. Follow disabled edges in both cases.
///
/// Verus proves the closures, root rules and edge eligibility.
/// It cannot inspect `PackageGraph` or the maps. The local graph must
/// contain the paths and patches of this solve, with unique names
/// and stable indices. Supply the forks that selected registry versions
/// can reach. Match each requirement against the loaded version and
/// use the provider's metadata for a path and version together. See the
/// mixed patch and optional registry cases in `lockfile_pins`.
/// `registry` includes only versions in the selected solution.
/// `present` identifies local names in the solve before loading dev paths.
/// `pinned` covers every name that will be queried by `claim`.
pub fn local_pin_sources<'a>(
    graph: &'a PackageGraph,
    from_registry: &BTreeSet<&cabin_core::PackageName>,
    patches: &'a BTreeSet<cabin_core::PackageName>,
    registry: BTreeMap<&'a cabin_core::PackageName, &'a semver::Version>,
    present: impl Fn(&cabin_core::PackageName) -> bool,
    pinned: impl Fn(&cabin_core::PackageName) -> bool,
    mixed_matches: impl Fn(&cabin_core::PackageName, &cabin_core::PackageName, &semver::Version) -> bool,
) -> PinSources<'a> {
    let indices: BTreeMap<_, _> = graph
        .packages
        .iter()
        .enumerate()
        .map(|(i, pkg)| (&pkg.package.name, i))
        .collect();
    let owners = dev_owners(graph, present);
    let classify = |excluded: &[usize]| {
        let mut workspace_nodes = Vec::new();
        let mut provider_nodes = Vec::new();
        let mut resolver_roots = Vec::new();
        let mut joins = BTreeMap::<usize, lock::WorkspaceJoin>::new();
        for (i, pkg) in graph.packages.iter().enumerate() {
            let primary = graph.primary_packages.contains(&i);
            let groups = pin_groups(
                &pkg.package.dependencies,
                lock::activates_dev(primary, i, excluded),
            );
            let mut local = Vec::new();
            let mut provider = Vec::new();
            for (&(name, group), req) in &groups {
                let Some(&target) = indices.get(name) else {
                    continue;
                };
                if !lock::available(owners.get(name).map_or(&[], Vec::as_slice), excluded) {
                    continue;
                }
                let version = &graph.packages[target].package.version;
                let individual: Vec<_> = req.versions.iter().map(|r| r.matches(version)).collect();
                let path = !req.paths.is_empty();
                let combined = req.joined_matches(version);
                let mixed =
                    path && combined.is_some() && mixed_matches(&pkg.package.name, name, version);
                let routes =
                    lock::local_routes(patches.contains(name), path, combined, &individual, mixed);
                if routes.workspace {
                    local.push(target);
                } else if lock::path_needs_opt_in(path, &routes) {
                    joins
                        .entry(target)
                        .or_insert_with(|| lock::WorkspaceJoin {
                            target,
                            paths: Vec::new(),
                            versions: Vec::new(),
                        })
                        .paths
                        .push(i);
                }
                if routes.resolver_root {
                    resolver_roots.push((i, target));
                }
                let required = groups.contains_key(&(name, PinGroup::Required));
                if lock::provider_edge(group, required, routes.provider) {
                    provider.push(target);
                }
            }
            let registry = from_registry.contains(&pkg.package.name);
            workspace_nodes.push(lock::local_manifest(primary, local));
            provider_nodes.push(lock::local_manifest(registry, provider));
        }
        for &(from, to) in &resolver_roots {
            if let Some(join) = joins.get_mut(&to) {
                join.versions.push(from);
            }
        }
        let joins: Vec<_> = joins.into_values().collect();
        let workspace = lock::workspace_reachable(&workspace_nodes, joins);
        // A matching unpatched local version enters the resolver through
        // the workspace's collection of versioned dependencies.
        for (from, to) in resolver_roots {
            provider_nodes[to].requirements.push(workspace[from]);
        }
        let provider = lock::reachable(&provider_nodes, &[]);
        // An omitted registry pin can use any configured fork. Local paths
        // outside these provider closures cannot be hidden behind such a pin.
        for (i, pkg) in graph.packages.iter().enumerate() {
            provider_nodes[i]
                .requirements
                .push(patches.contains(&pkg.package.name));
        }
        let via_patch = lock::reachable(&provider_nodes, &[]);
        workspace
            .into_iter()
            .zip(provider)
            .zip(via_patch)
            .map(|((w, p), v)| lock::pin_source(w, p, v))
            .collect()
    };
    let mut routes = BTreeMap::from([(Vec::new(), classify(&[]))]);
    for (_, excluded) in owners.iter().filter(|(name, _)| pinned(name)) {
        routes
            .entry(excluded.clone())
            .or_insert_with(|| classify(excluded));
    }
    PinSources {
        opt_ins: possible_opt_ins(graph, &indices, patches, &registry),
        registry,
        interacting: interacting_members(graph, &indices, &owners),
        indices,
        patches,
        owners,
        routes,
    }
}

#[derive(Default)]
struct OptIns<'a> {
    donors: BTreeSet<usize>,
    witnesses: BTreeMap<(&'a cabin_core::PackageName, &'a semver::Version), &'a semver::VersionReq>,
}

/// Any primary can be tested. Dev dependencies of other packages can
/// neither supply a pre-release opt-in nor redirect a local request.
fn pin_declarations(
    graph: &PackageGraph,
) -> impl Iterator<Item = (usize, &cabin_core::Dependency)> {
    graph.packages.iter().enumerate().flat_map(|(i, pkg)| {
        let primary = graph.primary_packages.contains(&i);
        pkg.package.dependencies.iter().filter_map(move |dep| {
            let dev = dep.kind == cabin_core::DependencyKind::Dev;
            dependency_applies(dev, primary).then_some((i, dep))
        })
    })
}

/// A version requirement accepting a pre-release supplies the opt-in
/// for its exact major, minor and patch. Joining any such witness tests
/// the other comparators without relying on which feature enables it.
/// Use declarations for reverse edges. A dev patch can supply the opt-in
/// via a helper even when the loader left the dev edge inactive.
fn possible_opt_ins<'a>(
    graph: &'a PackageGraph,
    indices: &BTreeMap<&cabin_core::PackageName, usize>,
    patches: &BTreeSet<cabin_core::PackageName>,
    registry: &BTreeMap<&'a cabin_core::PackageName, &'a semver::Version>,
) -> OptIns<'a> {
    let mut candidates = BTreeMap::<_, Vec<_>>::new();
    for (i, dep) in pin_declarations(graph) {
        let cabin_core::DependencySource::Version(req) = &dep.source else {
            continue;
        };
        if patches.contains(&dep.name) {
            continue;
        }
        let local = indices
            .get(&dep.name)
            .map(|&i| &graph.packages[i].package.version);
        for version in local.into_iter().chain(registry.get(&dep.name).copied()) {
            if !version.pre.is_empty() {
                candidates
                    .entry((&dep.name, version))
                    .or_default()
                    .push((i, req));
            }
        }
    }
    let mut opt_ins = OptIns::default();
    let mut donors = BTreeSet::new();
    for (key, declarations) in candidates {
        if declarations.iter().all(|(_, req)| req.matches(key.1)) {
            continue;
        }
        for (i, req) in declarations {
            if req.matches(key.1) {
                donors.insert(i);
                opt_ins.witnesses.insert(key, req);
            }
        }
    }
    if !donors.is_empty() {
        let mut reverse: Vec<_> = (0..graph.packages.len())
            .map(|i| lock::local_manifest(donors.contains(&i), Vec::new()))
            .collect();
        for (i, dep) in pin_declarations(graph) {
            if local_pin_edge(dep, patches.contains(&dep.name))
                && let Some(&to) = indices.get(&dep.name)
            {
                reverse[to].dependencies.push(i);
            }
        }
        let reaches = lock::reachable(&reverse, &[]);
        opt_ins.donors.extend(
            graph
                .primary_packages
                .iter()
                .copied()
                .filter(|&i| reaches[i]),
        );
    }
    opt_ins
}

/// One root request and its additive local effects. Combine only
/// activations from the same primary selection and local supplies.
#[derive(Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct PinActivation<'a> {
    requested: bool,
    offers: BTreeSet<&'a cabin_core::PackageName>,
    needs: BTreeSet<&'a cabin_core::PackageName>,
}

/// Can these requests enable the dependency? For an independent
/// activation, discard requests forcing the provider to check the
/// parent separately. Activation is additive and every edge was
/// checked against the same known supplies.
///
/// Each request starts at entry 0. Reaching its end requires all its
/// opt-ins. Only then does it contribute its own offers and, if
/// applicable, reach entry 1. Reuse the workspace join closure so
/// two requests can supply one another. The map gives each pre-release
/// a shared entry.
pub fn permits_activation(
    requests: &BTreeSet<(bool, PinActivation<'_>)>,
    independent: bool,
) -> bool {
    let mut entries = vec![
        lock::local_manifest(true, Vec::new()),
        lock::local_manifest(false, Vec::new()),
    ];
    let mut joins = Vec::new();
    let mut names = BTreeMap::new();
    let mut number = |name, entries: &mut Vec<PinNode>| {
        *names.entry(name).or_insert_with(|| {
            entries.push(lock::local_manifest(false, Vec::new()));
            entries.len() - 1
        })
    };
    for (separate, request) in requests {
        if !lock::usable_request(*separate, independent) {
            continue;
        }
        let mut from = 0;
        for &name in &request.needs {
            let donor = number(name, &mut entries);
            let target = entries.len();
            entries.push(lock::local_manifest(false, Vec::new()));
            joins.push(lock::activation_step(from, target, donor));
            from = target;
        }
        for &name in &request.offers {
            let offer = number(name, &mut entries);
            entries[from].dependencies.push(offer);
        }
        lock::finish_activation(&mut entries[from].dependencies, request.requested);
    }
    lock::workspace_reachable(&entries, joins)[1]
}

/// An additional test primary can redirect another root's requests
/// if that root can reach the primary, or if a dev path supplies
/// a versioned name. Include all expanded declarations, even disabled
/// ones, and the owners of nested helpers. A registry parent cannot
/// use an unpatched dev path. Independent roots only add constraints.
/// They still get their own probes and participate in version joins.
fn interacting_members(
    graph: &PackageGraph,
    indices: &BTreeMap<&cabin_core::PackageName, usize>,
    owners: &BTreeMap<&cabin_core::PackageName, Vec<usize>>,
) -> BTreeSet<usize> {
    let mut interacting = BTreeSet::new();
    for (_, dep) in pin_declarations(graph) {
        if let Some(&i) = indices.get(&dep.name) {
            interacting.insert(i);
        }
        if lock::version_reference(dep)
            && let Some(suppliers) = owners.get(&dep.name)
        {
            interacting.extend(suppliers);
        }
    }
    interacting
}

/// Selection mode the user requested.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub enum SelectionMode {
    /// Default behavior:
    ///
    /// - inside a single-package package (no `[workspace]`), select
    ///   the root package;
    /// - at a workspace root, select `[workspace.default-members]`
    ///   when present, otherwise fall back to **all** workspace
    ///   members.  The fallback rule is documented in
    ///   [`docs/workspaces.md`](../../../docs/workspaces.md).
    CurrentPackage,
    /// `--default-members`.  Errors when the workspace declares no
    /// `[workspace.default-members]`.
    DefaultMembers,
    /// `--workspace`.  Selects every workspace member, then applies
    /// `--exclude` filtering.
    WholeWorkspace,
    /// `-p` / `--package`.  Selects exactly the named packages (each
    /// must be a workspace member).
    ExplicitPackages(Vec<String>),
}

/// User-facing selection request, before validation against any
/// concrete graph.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct PackageSelection {
    pub mode: SelectionMode,
    /// Packages to drop from the resolved selection.  Only valid in
    /// combination with `WholeWorkspace` and `DefaultMembers`.
    pub exclude: Vec<String>,
}

impl PackageSelection {
    pub fn current_package() -> Self {
        Self {
            mode: SelectionMode::CurrentPackage,
            exclude: Vec::new(),
        }
    }
}

/// Final, validated selection.  Indices are into [`PackageGraph::packages`]
/// and are ordered by package name.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct ResolvedSelection {
    pub packages: Vec<usize>,
}

verus! {

impl PackageSelection {
    /// The selection made inside the workspace member `member`: that
    /// member, unless a flag picks packages.
    #[must_use]
    pub fn inside_member(self, member: String) -> (selection: Self)
        ensures
            selection.exclude == self.exclude,
            self.mode is CurrentPackage ==> (selection.mode matches SelectionMode::ExplicitPackages(names)
                && names@ == seq![member]),
            !(self.mode is CurrentPackage) ==> selection.mode == self.mode,
    {
        let mode = match self.mode {
            SelectionMode::CurrentPackage => SelectionMode::ExplicitPackages(vec![member]),
            mode => mode,
        };
        PackageSelection { mode, exclude: self.exclude }
    }
}

impl ResolvedSelection {
    fn covers(&self, primaries: &[usize]) -> (covers: bool)
        ensures
            covers == forall|i: int| 0 <= i < primaries@.len() ==>
                self.packages@.contains(#[trigger] primaries@[i]),
    {
        for primary in iter: primaries
            invariant
                forall|i: int| 0 <= i < iter.index() ==>
                    self.packages@.contains(#[trigger] primaries@[i]),
        {
            if !self.packages.contains(primary) {
                return false;
            }
        }
        true
    }
}

} // verus!

impl ResolvedSelection {
    /// Whether every primary package of `graph` is selected, so a
    /// run's resolution accounts for the whole workspace lockfile.
    pub fn covers_all_primaries(&self, graph: &PackageGraph) -> bool {
        self.covers(&graph.primary_packages)
    }

    /// Only the selected packages can gain edges in the dev-aware probe.
    /// Verus cannot inspect `PackageGraph`. The selection must index this
    /// graph, whose declarations include dev dependencies even before they
    /// are activated. See `a_reachable_package_must_be_selected_to_add_dev_edges`.
    pub fn declares_dev_dependencies(&self, graph: &PackageGraph) -> bool {
        self.packages
            .iter()
            .any(|&i| dev::declares_dev(&graph.packages[i].package.dependencies))
    }

    /// Every package reachable from `self.packages` by walking
    /// `WorkspacePackage::deps` transitively (path and patch edges, plus
    /// registry edges once registry sources are loaded), in ascending
    /// index order.  A workspace member the selection neither names nor
    /// reaches is not in the closure.
    ///
    /// [`postorder_from`] is verified to list exactly those.
    ///
    /// # Panics
    /// When an index names no package or the dependencies form a cycle,
    /// neither of which a graph the loader built has.
    pub fn closure(&self, graph: &PackageGraph) -> BTreeSet<usize> {
        postorder_from(&dependency_indices(&graph.packages), &self.packages)
            .expect("each selected package and dependency edge names a package")
            .expect("the loader refuses a dependency cycle")
            .into_iter()
            .collect()
    }

    /// Names of every package in the selection's
    /// [`closure`](Self::closure), e.g. to seed a strict registry policy.
    pub fn closure_package_names(&self, graph: &PackageGraph) -> BTreeSet<String> {
        self.closure(graph)
            .into_iter()
            .map(|i| graph.packages[i].package.name.as_str().to_owned())
            .collect()
    }
}

/// Validate a [`PackageSelection`] against `graph` and return the
/// concrete list of selected primary-package indices.
///
/// # Errors
/// Returns a [`WorkspaceError`] when the selection is invalid:
/// [`WorkspaceError::ExcludeWithoutWorkspaceSelection`] for
/// `--exclude` outside a workspace selection,
/// [`WorkspaceError::DefaultMembersWithoutWorkspace`] or
/// [`WorkspaceError::NoDefaultMembers`] for default-member
/// modes that don't apply, [`WorkspaceError::PackageNotInWorkspace`]
/// for an unknown or non-primary named/excluded package, and
/// [`WorkspaceError::EmptyPackageSelection`] when the selection
/// resolves to no packages.
#[tracing::instrument(level = "debug", skip_all)]
pub fn resolve_package_selection(
    graph: &PackageGraph,
    selection: &PackageSelection,
) -> Result<ResolvedSelection, WorkspaceError> {
    // `--exclude` requires an explicit multi-package selection
    // (`--workspace` or `--default-members`), as in Cargo.
    let exclusion_compatible = matches!(
        selection.mode,
        SelectionMode::WholeWorkspace | SelectionMode::DefaultMembers
    );
    if !selection.exclude.is_empty() && !exclusion_compatible {
        return Err(WorkspaceError::ExcludeWithoutWorkspaceSelection);
    }

    let exclude_indices = exclude_indices(graph, &selection.exclude)?;

    let candidates: Cow<'_, [usize]> = match &selection.mode {
        SelectionMode::CurrentPackage => Cow::Borrowed(current_package_default(graph)),
        SelectionMode::DefaultMembers => {
            if !graph.is_workspace_root {
                return Err(WorkspaceError::DefaultMembersWithoutWorkspace);
            }
            if graph.default_members.is_empty() {
                return Err(WorkspaceError::NoDefaultMembers);
            }
            Cow::Borrowed(graph.default_members.as_slice())
        }
        SelectionMode::WholeWorkspace => {
            if graph.is_workspace_root {
                Cow::Borrowed(graph.primary_packages.as_slice())
            } else {
                // `--workspace` against a single-package package
                // selects that package - keeps CI users from
                // having to special-case a non-workspace tree.
                Cow::Borrowed(current_package_default(graph))
            }
        }
        SelectionMode::ExplicitPackages(names) => {
            let mut out = Vec::with_capacity(names.len());
            for name in names {
                let idx =
                    graph
                        .index_of(name)
                        .ok_or_else(|| WorkspaceError::PackageNotInWorkspace {
                            name: name.clone(),
                            members: workspace_member_names(graph),
                        })?;
                if !graph.primary_packages.contains(&idx) {
                    return Err(WorkspaceError::PackageNotInWorkspace {
                        name: name.clone(),
                        members: workspace_member_names(graph),
                    });
                }
                if !out.contains(&idx) {
                    out.push(idx);
                }
            }
            Cow::Owned(out)
        }
    };

    let mut packages: Vec<usize> = candidates
        .iter()
        .copied()
        .filter(|i| !exclude_indices.contains(i))
        .collect();
    // Stable, deterministic ordering: by package name.
    packages.sort_by(|a, b| {
        graph.packages[*a]
            .package
            .name
            .as_str()
            .cmp(graph.packages[*b].package.name.as_str())
    });
    if packages.is_empty() {
        return Err(WorkspaceError::EmptyPackageSelection);
    }
    Ok(ResolvedSelection { packages })
}

fn current_package_default(graph: &PackageGraph) -> &[usize] {
    if graph.is_workspace_root {
        if graph.default_members.is_empty() {
            &graph.primary_packages
        } else {
            &graph.default_members
        }
    } else if let Some(root) = &graph.root_package {
        std::slice::from_ref(root)
    } else {
        &graph.primary_packages
    }
}

fn exclude_indices(
    graph: &PackageGraph,
    excludes: &[String],
) -> Result<BTreeSet<usize>, WorkspaceError> {
    let mut out = BTreeSet::new();
    for name in excludes {
        let idx = graph
            .index_of(name)
            .ok_or_else(|| WorkspaceError::PackageNotInWorkspace {
                name: name.clone(),
                members: workspace_member_names(graph),
            })?;
        if !graph.primary_packages.contains(&idx) {
            return Err(WorkspaceError::PackageNotInWorkspace {
                name: name.clone(),
                members: workspace_member_names(graph),
            });
        }
        out.insert(idx);
    }
    Ok(out)
}

/// Combine several version-requirement strings into one
/// [`semver::VersionReq`] by joining them with `, ` (the comma form
/// semver reads as an AND of comparators) and re-parsing.  On a parse
/// failure the joined string is returned alongside the error so each
/// caller can build its own diagnostic.  This is the single
/// join-on-collision kernel shared by the closure and patch
/// requirement aggregators and the CLI's root-dep merge.
///
/// Each input is a [`semver::VersionReq`] display string, so a bare
/// wildcard is always spelled `*`.  It has no comparators, and semver
/// refuses to join it with any, so it is dropped from the join.  It adds
/// no bound, so the result admits a pre-release when another input opts
/// in to it, as any joined requirement does (docs/lockfile.md,
/// "Pre-release versions").
///
/// # Errors
/// Returns `Err((joined, source))` - the comma-joined requirement
/// string paired with the [`semver::Error`] - when the joined form
/// is not a valid [`semver::VersionReq`]: for inputs that each parse,
/// only when the total exceeds 32 comparators.  Disjoint ranges such
/// as `>=2` and `<1` join into a valid requirement that no version
/// satisfies; resolution reports those.
pub fn combine_version_reqs(
    reqs: &[String],
) -> Result<semver::VersionReq, (String, semver::Error)> {
    let joined = reqs
        .iter()
        .map(String::as_str)
        .filter(|req| *req != "*")
        .collect::<Vec<_>>()
        .join(", ");
    if joined.is_empty() {
        return Ok(semver::VersionReq::STAR);
    }
    match semver::VersionReq::parse(&joined) {
        Ok(req) => Ok(req),
        Err(source) => Err((joined, source)),
    }
}

/// The per-dependency eligibility predicate for the versioned-dep
/// walk.  Returns the [`semver::VersionReq`] when `dep` is an active
/// registry-versioned dependency for this invocation - right kind (normal
/// kinds, plus `Dev` when `dev_active_here`) and optional only if
/// enabled; its `cfg(...)` condition does not matter, because the
/// lockfile serves every platform - otherwise `None`. `idx` is
/// the declaring package's closure index, threaded so the optional gate can
/// consult `is_optional_dep_enabled`.
fn versioned_dep_active<'a, F>(
    dep: &'a cabin_core::Dependency,
    idx: usize,
    dev_active_here: bool,
    is_optional_dep_enabled: &F,
) -> Option<&'a semver::VersionReq>
where
    F: Fn(usize, &str) -> bool,
{
    use cabin_core::{DependencyKind, DependencySource};
    let kind_active =
        dep.kind.is_resolved_by_default() || (dev_active_here && dep.kind == DependencyKind::Dev);
    if !kind_active {
        return None;
    }
    if dep.optional && !is_optional_dep_enabled(idx, dep.name.as_str()) {
        return None;
    }
    match &dep.source {
        DependencySource::Version(req) => Some(req),
        DependencySource::Path(_) | DependencySource::Workspace { .. } => None,
    }
}

/// Enumerate the versioned dependencies that drive
/// resolve / fetch / update for a selected package set.  Walks the
/// closure (selection + transitive local path deps) so a registry
/// dep declared by a path-dep `lib` is visible when the user
/// selected `app`.
///
/// Only kinds resolved by default (`Normal` and `Build`) are
/// included, plus `Dev` for the packages in `dev_active_for`
/// (typically the `cabin test` selection); other dev dependencies
/// stay declaration-only so a workspace member's dev-only
/// requirement cannot break an ordinary `cabin build` / `cabin fetch`.
///
/// Optional dependencies are filtered using `is_optional_dep_enabled`:
/// the closure is `(declaring_package_index, dep_name) -> included`.
/// Pass `|_, _| false` to include only non-optional deps; pass a
/// closure backed by a feature resolution to include only optional
/// deps the user asked for.
///
/// Requirements for the same name (across different packages or
/// kinds) are intersected with [`combine_version_reqs`].
///
/// `excluded_names` drops every dependency name in the set -
/// typically used by the artifact pipeline to skip patched
/// packages that ship from a local working copy and never need
/// to be fetched from the index. A loaded fork still has to
/// satisfy each active requirement.
///
/// # Errors
/// Returns [`WorkspaceError::PatchRequirement`] if an active edge
/// requires a different version of a local fork.
/// Returns [`WorkspaceError::UncombinableRequirements`] when the
/// requirements collected for a single dependency name cannot be
/// combined into one [`semver::VersionReq`] (see
/// [`combine_version_reqs`]).
pub fn collect_closure_versioned_deps_excluding_with_dev<F>(
    graph: &PackageGraph,
    closure: &BTreeSet<usize>,
    is_optional_dep_enabled: F,
    excluded_names: &BTreeSet<String>,
    dev_active_for: &BTreeSet<String>,
) -> Result<ClosureVersionedDeps, WorkspaceError>
where
    F: Fn(usize, &str) -> bool,
{
    let mut combined: BTreeMap<cabin_core::PackageName, Vec<String>> = BTreeMap::new();
    let mut referenced_excluded: BTreeSet<String> = BTreeSet::new();
    // Exclusion is applied here, not inside the eligibility
    // predicate, so an otherwise-active edge onto an excluded
    // (patched) name is still *observed*: callers use the
    // referenced set to fold in only the patches this invocation
    // actually reaches.
    for &idx in closure {
        let pkg = &graph.packages[idx];
        // Skip registry packages - their declared deps are already
        // covered by the registry's own metadata, not by the
        // workspace user's manifests.
        if !matches!(pkg.kind, crate::graph::PackageKind::Local) {
            continue;
        }
        let dev_active_here = dev_active_for.contains(pkg.package.name.as_str());
        for dep in &pkg.package.dependencies {
            if let Some(req) =
                versioned_dep_active(dep, idx, dev_active_here, &is_optional_dep_enabled)
            {
                if excluded_names.contains(dep.name.as_str()) {
                    // Early patch validation cannot know which optional and
                    // dev edges are active. The index never sees these edges.
                    if let Some(fork) = pkg
                        .deps
                        .iter()
                        .filter(|edge| edge.kind == dep.kind)
                        .map(|edge| &graph.packages[edge.index])
                        .find(|p| {
                            p.kind == crate::graph::PackageKind::Local && p.package.name == dep.name
                        })
                    {
                        crate::patch::check_patch_version(&fork.package, req).map_err(
                            |source| WorkspaceError::PatchRequirement {
                                consumer: pkg.package.name.as_str().to_owned(),
                                source,
                            },
                        )?;
                    }
                    referenced_excluded.insert(dep.name.as_str().to_owned());
                    continue;
                }
                combined
                    .entry(dep.name.clone())
                    .or_default()
                    .push(req.to_string());
            }
        }
    }
    let mut out = BTreeMap::new();
    for (name, mut reqs) in combined {
        reqs.sort();
        reqs.dedup();
        let parsed = combine_version_reqs(&reqs).map_err(|(requirements, source)| {
            WorkspaceError::UncombinableRequirements {
                name: name.as_str().to_owned(),
                requirements,
                source,
            }
        })?;
        out.insert(name, parsed);
    }
    Ok(ClosureVersionedDeps {
        deps: out,
        referenced_excluded,
    })
}

/// [`collect_closure_versioned_deps_excluding_with_dev`]'s result:
/// the combined requirements plus the excluded (patched) names the
/// walk actually reached on active edges - the set that decides
/// which patches' own dependencies join resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosureVersionedDeps {
    pub deps: BTreeMap<cabin_core::PackageName, semver::VersionReq>,
    pub referenced_excluded: BTreeSet<String>,
}

fn workspace_member_names(graph: &PackageGraph) -> Vec<String> {
    let mut names: Vec<String> = graph
        .primary_packages
        .iter()
        .map(|i| graph.packages[*i].package.name.as_str().to_owned())
        .collect();
    names.sort();
    names
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::fmt::Write as _;

    use super::*;
    use crate::loader::load_workspace;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;

    #[test]
    fn combine_version_reqs_accepts_a_wildcard_beside_a_range() {
        let combined = combine_version_reqs(&["*".into(), "^10".into()]).unwrap();
        assert_eq!(combined, semver::VersionReq::parse("^10").unwrap());
        let star = combine_version_reqs(&["*".into()]).unwrap();
        assert_eq!(star, semver::VersionReq::STAR);
        // A wildcard adds no bound: another input's pre-release opt-in applies.
        let combined = combine_version_reqs(&["*".into(), "=1.0.0-alpha".into()]).unwrap();
        assert!(combined.matches(&semver::Version::parse("1.0.0-alpha").unwrap()));
    }

    fn workspace_with_two_members(default_members: Option<&str>) -> TempDir {
        let dir = TempDir::new().unwrap();
        let mut root = String::from("[workspace]\nmembers = [\"packages/*\"]\n");
        if let Some(dm) = default_members {
            writeln!(root, "default-members = [\"packages/{dm}\"]").unwrap();
        }
        dir.child("cabin.toml").write_str(&root).unwrap();
        dir.child("packages/a/cabin.toml")
            .write_str(
                r#"[package]
name = "a"
version = "0.1.0"
"#,
            )
            .unwrap();
        dir.child("packages/b/cabin.toml")
            .write_str(
                r#"[package]
name = "b"
version = "0.1.0"
"#,
            )
            .unwrap();
        dir
    }

    fn names(graph: &PackageGraph, sel: &ResolvedSelection) -> Vec<String> {
        sel.packages
            .iter()
            .map(|i| graph.packages[*i].package.name.as_str().to_owned())
            .collect()
    }

    #[test]
    fn current_package_falls_back_to_all_members_without_defaults() {
        let dir = workspace_with_two_members(None);
        let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
        let sel = resolve_package_selection(&graph, &PackageSelection::current_package()).unwrap();
        assert_eq!(names(&graph, &sel), vec!["a", "b"]);
    }

    #[test]
    fn current_package_uses_declared_defaults() {
        let dir = workspace_with_two_members(Some("a"));
        let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
        let sel = resolve_package_selection(&graph, &PackageSelection::current_package()).unwrap();
        assert_eq!(names(&graph, &sel), vec!["a"]);
    }

    #[test]
    fn whole_workspace_selects_all_members() {
        let dir = workspace_with_two_members(Some("a"));
        let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
        let sel = resolve_package_selection(
            &graph,
            &PackageSelection {
                mode: SelectionMode::WholeWorkspace,
                exclude: Vec::new(),
            },
        )
        .unwrap();
        assert_eq!(names(&graph, &sel), vec!["a", "b"]);
    }

    #[test]
    fn whole_workspace_with_exclude_drops_member() {
        let dir = workspace_with_two_members(None);
        let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
        let sel = resolve_package_selection(
            &graph,
            &PackageSelection {
                mode: SelectionMode::WholeWorkspace,
                exclude: vec!["b".into()],
            },
        )
        .unwrap();
        assert_eq!(names(&graph, &sel), vec!["a"]);
    }

    #[test]
    fn explicit_package_selects_named_member() {
        let dir = workspace_with_two_members(None);
        let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
        let sel = resolve_package_selection(
            &graph,
            &PackageSelection {
                mode: SelectionMode::ExplicitPackages(vec!["a".into()]),
                exclude: Vec::new(),
            },
        )
        .unwrap();
        assert_eq!(names(&graph, &sel), vec!["a"]);
    }

    #[test]
    fn explicit_package_unknown_errors() {
        let dir = workspace_with_two_members(None);
        let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
        let err = resolve_package_selection(
            &graph,
            &PackageSelection {
                mode: SelectionMode::ExplicitPackages(vec!["nope".into()]),
                exclude: Vec::new(),
            },
        )
        .unwrap_err();
        assert_matches!(err, WorkspaceError::PackageNotInWorkspace { .. });
    }

    #[test]
    fn default_members_mode_errors_when_none_declared() {
        let dir = workspace_with_two_members(None);
        for root in [
            "[workspace]\nmembers = [\"packages/*\"]\n",
            "[workspace]\nmembers = [\"packages/*\"]\ndefault-members = []\n",
        ] {
            dir.child("cabin.toml").write_str(root).unwrap();
            let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
            let err = resolve_package_selection(
                &graph,
                &PackageSelection {
                    mode: SelectionMode::DefaultMembers,
                    exclude: Vec::new(),
                },
            )
            .unwrap_err();
            assert_matches!(err, WorkspaceError::NoDefaultMembers, "{root}");
        }
    }

    #[test]
    fn excluding_every_member_errors() {
        let dir = workspace_with_two_members(None);
        let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
        let err = resolve_package_selection(
            &graph,
            &PackageSelection {
                mode: SelectionMode::WholeWorkspace,
                exclude: vec!["a".into(), "b".into()],
            },
        )
        .unwrap_err();
        assert_matches!(err, WorkspaceError::EmptyPackageSelection);
    }

    #[test]
    fn exclude_with_explicit_packages_errors() {
        let dir = workspace_with_two_members(None);
        let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
        let err = resolve_package_selection(
            &graph,
            &PackageSelection {
                mode: SelectionMode::ExplicitPackages(vec!["a".into()]),
                exclude: vec!["b".into()],
            },
        )
        .unwrap_err();
        assert_matches!(err, WorkspaceError::ExcludeWithoutWorkspaceSelection);
    }

    // -----------------------------------------------------------------
    // closure + versioned-deps helpers.
    // -----------------------------------------------------------------

    /// Workspace where `app` depends on `lib` via path.  Selecting
    /// `app` must include `lib` in the closure; `unrelated` must
    /// not be in the closure.
    fn three_member_workspace_app_lib_unrelated() -> TempDir {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[workspace]
members = ["packages/*"]
"#,
            )
            .unwrap();
        dir.child("packages/app/cabin.toml")
            .write_str(
                r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
lib = { path = "../lib" }
"#,
            )
            .unwrap();
        dir.child("packages/lib/cabin.toml")
            .write_str(
                r#"[package]
name = "lib"
version = "0.1.0"

[dependencies]
fmt = ">=10 <11"
"#,
            )
            .unwrap();
        dir.child("packages/unrelated/cabin.toml")
            .write_str(
                r#"[package]
name = "unrelated"
version = "0.1.0"

[dependencies]
spdlog = "^1"
"#,
            )
            .unwrap();
        dir
    }

    #[test]
    fn a_reachable_package_must_be_selected_to_add_dev_edges() {
        let dir = three_member_workspace_app_lib_unrelated();
        dir.child("packages/lib/cabin.toml")
            .write_str(
                r#"[package]
name = "lib"
version = "0.1.0"

[dependencies]
fmt = "^10"

[dev-dependencies]
helper = { path = "../helper" }
"#,
            )
            .unwrap();
        let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
        let app = resolve_package_selection(
            &graph,
            &PackageSelection {
                mode: SelectionMode::ExplicitPackages(vec!["app".into()]),
                exclude: vec![],
            },
        )
        .unwrap();
        assert!(
            app.closure(&graph)
                .contains(&graph.index_of("lib").unwrap())
        );
        assert!(!app.declares_dev_dependencies(&graph));
        let all = resolve_package_selection(&graph, &PackageSelection::current_package()).unwrap();
        assert!(all.declares_dev_dependencies(&graph));
    }

    #[test]
    fn reaching_an_unselected_member_does_not_give_full_lockfile_coverage() {
        let dir = three_member_workspace_app_lib_unrelated();
        let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
        let all = resolve_package_selection(&graph, &PackageSelection::current_package()).unwrap();
        let partial = resolve_package_selection(
            &graph,
            &PackageSelection {
                mode: SelectionMode::WholeWorkspace,
                exclude: vec!["lib".into()],
            },
        )
        .unwrap();
        assert_eq!(partial.closure(&graph), all.closure(&graph));
        assert!(!partial.covers_all_primaries(&graph));
        assert!(all.covers_all_primaries(&graph));
    }

    #[test]
    fn closure_includes_local_path_dependency() {
        let dir = three_member_workspace_app_lib_unrelated();
        let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
        let sel = resolve_package_selection(
            &graph,
            &PackageSelection {
                mode: SelectionMode::ExplicitPackages(vec!["app".into()]),
                exclude: Vec::new(),
            },
        )
        .unwrap();
        let closure = sel.closure(&graph);
        let names: Vec<&str> = closure
            .iter()
            .map(|i| graph.packages[*i].package.name.as_str())
            .collect();
        assert!(names.contains(&"app"), "closure missing app: {names:?}");
        assert!(names.contains(&"lib"), "closure missing lib: {names:?}");
        assert!(
            !names.contains(&"unrelated"),
            "closure leaked unrelated: {names:?}"
        );
    }

    #[test]
    fn versioned_deps_walks_path_dep_closure() {
        let dir = three_member_workspace_app_lib_unrelated();
        let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
        let sel = resolve_package_selection(
            &graph,
            &PackageSelection {
                mode: SelectionMode::ExplicitPackages(vec!["app".into()]),
                exclude: Vec::new(),
            },
        )
        .unwrap();
        let closure = sel.closure(&graph);
        let deps = collect_closure_versioned_deps_excluding_with_dev(
            &graph,
            &closure,
            |_, _| false,
            &BTreeSet::new(),
            &BTreeSet::new(),
        )
        .unwrap();
        let keys: Vec<&str> = deps
            .deps
            .keys()
            .map(cabin_core::PackageName::as_str)
            .collect();
        assert_eq!(keys, vec!["fmt"], "expected only fmt, got {keys:?}");
    }

    #[test]
    fn versioned_deps_skip_unrelated_workspace_members() {
        let dir = three_member_workspace_app_lib_unrelated();
        let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
        let sel = resolve_package_selection(
            &graph,
            &PackageSelection {
                mode: SelectionMode::ExplicitPackages(vec!["app".into()]),
                exclude: Vec::new(),
            },
        )
        .unwrap();
        let closure = sel.closure(&graph);
        let deps = collect_closure_versioned_deps_excluding_with_dev(
            &graph,
            &closure,
            |_, _| false,
            &BTreeSet::new(),
            &BTreeSet::new(),
        )
        .unwrap();
        assert!(
            !deps
                .deps
                .contains_key(&cabin_core::PackageName::new("spdlog").unwrap()),
            "unrelated spdlog leaked into closure deps"
        );
    }

    /// Dev dependencies are excluded from ordinary resolution.
    /// The closure walker must respect that policy so a workspace
    /// member's `[dev-dependencies]` requirement cannot block an
    /// ordinary `cabin build` / `cabin fetch`.
    #[test]
    fn versioned_deps_excludes_dev_kind() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[workspace]
members = ["packages/app"]
"#,
            )
            .unwrap();
        dir.child("packages/app/cabin.toml")
            .write_str(
                r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10"

[dev-dependencies]
gtest = "^1.14"
"#,
            )
            .unwrap();
        let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
        let sel = resolve_package_selection(
            &graph,
            &PackageSelection {
                mode: SelectionMode::ExplicitPackages(vec!["app".into()]),
                exclude: Vec::new(),
            },
        )
        .unwrap();
        let closure = sel.closure(&graph);
        let deps = collect_closure_versioned_deps_excluding_with_dev(
            &graph,
            &closure,
            |_, _| false,
            &BTreeSet::new(),
            &BTreeSet::new(),
        )
        .unwrap();
        let keys: Vec<&str> = deps
            .deps
            .keys()
            .map(cabin_core::PackageName::as_str)
            .collect();
        assert_eq!(keys, vec!["fmt"]);
    }

    #[test]
    fn excluded_names_are_dropped_from_versioned_deps() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[workspace]
members = ["packages/app"]
"#,
            )
            .unwrap();
        dir.child("packages/app/cabin.toml")
            .write_str(
                r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10"
spdlog = "^1"
"#,
            )
            .unwrap();
        let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
        let sel = resolve_package_selection(
            &graph,
            &PackageSelection {
                mode: SelectionMode::ExplicitPackages(vec!["app".into()]),
                exclude: Vec::new(),
            },
        )
        .unwrap();
        let closure = sel.closure(&graph);
        let mut excluded: BTreeSet<String> = BTreeSet::new();
        excluded.insert("fmt".into());
        let deps = collect_closure_versioned_deps_excluding_with_dev(
            &graph,
            &closure,
            |_, _| false,
            &excluded,
            &BTreeSet::new(),
        )
        .unwrap();
        let keys: Vec<&str> = deps
            .deps
            .keys()
            .map(cabin_core::PackageName::as_str)
            .collect();
        assert_eq!(keys, vec!["spdlog"]);
    }
}
