//! Typed dependency-tree and explain models for `cabin tree` and
//! `cabin explain`, built from the same loaded `PackageGraph` +
//! lockfile + active patch / source-replacement state that
//! `cabin metadata` reads:
//!
//! - [`build_tree`] returns a [`TreeNode`] forest of the packages
//!   in the loaded [`PackageGraph`] reachable from the selected
//!   primary packages, or of those that depend on a named one,
//!   with edges tagged by [`cabin_core::DependencyKind`] and
//!   provenance pulled from the lockfile / active patch set.
//!   [`render_tree_human`] turns the typed tree into a stable
//!   text drawing; its `Serialize` form is the JSON document,
//!   which fails to serialize on a non-UTF-8 patched path.
//!
//! - [`explain_package`] / [`explain_target`] /
//!   [`explain_source`] / [`explain_feature`] each return the
//!   payload of one [`Explanation`] variant.  Each
//!   variant carries only structured data so callers can render
//!   either a human-readable summary
//!   ([`render_explanation_human`]) or serialize a stable JSON
//!   document.
//!
//! - [`explain_build_config`] instead returns the package's
//!   resolved [`cabin_core::BuildConfiguration`] directly; the
//!   orchestration layer renders it through
//!   `BuildConfiguration::as_json`.
//!
//! Crate boundaries:
//! - this crate must not run the resolver, parse manifests, or
//!   plan builds; it consumes the typed values the orchestration
//!   layer hands it;
//! - it must not perform I/O.  The orchestration layer in
//!   `cabin` is responsible for loading the workspace, the
//!   lockfile, and the active patch set; this crate works
//!   purely on those typed inputs;
//! - it must not invent new identity for packages.  Provenance
//!   comes from `cabin_workspace::PackageKind`, the lockfile, the
//!   patch set, and the source-replacement settings.
//!
//! ## Determinism contract
//!
//! Every output produced by this crate is deterministic across
//! runs:
//!
//! - tree children are sorted by `(dependency_kind, package_name,
//!   package_version)`;
//! - explanation paths are sorted by `(length, name sequence)`;
//! - JSON keys are emitted in struct-declaration order;
//! - paths surfaced through the API are *not* normalized here -
//!   that is the orchestration layer's job.

#[vstd::prelude::verus_verify]
mod depth;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::BuildHasher;
use std::path::PathBuf;

use cabin_core::{DependencyKind, TargetPlatform};
use cabin_lockfile::Lockfile;
use cabin_workspace::topo::postorder_from;
use cabin_workspace::{DependencyEdge, PackageGraph, PackageKind, WorkspacePackage};
use serde::Serialize;
use thiserror::Error;

/// Provenance label for one node in a [`TreeNode`] or one
/// step in an [`Explanation::Package`] chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum SourceProvenance {
    /// A primary package: the root of a single-package graph, or a
    /// workspace member declared by the root manifest's
    /// `[workspace.members]` table.
    WorkspaceMember,
    /// A local `path = "..."` dependency that lives outside the
    /// workspace.
    LocalPath,
    /// A registry package that an active `[patch]` entry pinned
    /// to a local working copy.  The `path` is the patched
    /// directory's `manifest_dir`.
    Patched {
        /// Filesystem path of the patched working copy.
        path: PathBuf,
        /// Origin layer of the patch (`manifest`, `user-config`,
        /// `workspace-config`, etc.).
        provenance: String,
    },
    /// A registry package whose source bytes were materialized
    /// by the artifact pipeline.  Carries the recorded checksum
    /// when the lockfile pinned one.
    Registry {
        /// Checksum the lockfile records for this exact version,
        /// if any.
        #[serde(skip_serializing_if = "Option::is_none")]
        checksum: Option<cabin_core::Checksum>,
    },
}

/// One node in a dependency tree rooted at a selected primary
/// package.  Children are deduplicated per traversal: the first
/// occurrence of a `(name, version)` in each of the two contexts of a
/// [`PathScope`] carries the full subtree; subsequent occurrences are
/// marked with [`TreeNode::repeated`].  Where a
/// [depth limit](TreeInputs::depth) cuts the first one short, a later one
/// that shows more carries children too.
#[derive(Debug, Clone, Serialize)]
pub struct TreeNode {
    /// `WorkspacePackage` name.
    pub name: String,
    /// Resolved package version.
    pub version: String,
    /// How the parent reached this node, or in an
    /// [inverted](TreeInputs::invert) tree this node its parent.
    /// `None` for the tree's roots.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edge_kind: Option<&'static str>,
    /// Provenance of this package's source bytes.
    pub source: SourceProvenance,
    /// `true` when this node was already expanded earlier in
    /// the traversal, at least as far as it would be here, and its
    /// children were pruned.
    #[serde(skip_serializing_if = "is_false")]
    pub repeated: bool,
    /// Children, sorted by `(dependency_kind, name, version)`.
    pub children: Vec<TreeNode>,
}

fn is_false<T>(value: &T) -> bool
where
    T: PartialEq + Default,
{
    *value == T::default()
}

/// Per-call options for [`build_tree`].  Mirrors the same
/// dependency-kind filter `cabin tree --kind ...` exposes, plus
/// the optional [`Lockfile`] and active patch set used to color
/// provenance.
pub struct TreeInputs<'a> {
    /// Resolved package graph.
    pub graph: &'a PackageGraph,
    /// Indices of packages the user selected as roots.
    /// Children are walked from these.  Empty falls back to the
    /// graph's primary set so callers do not have to special-case
    /// "no selection" themselves.
    pub roots: &'a [usize],
    /// Optional lockfile contributing version-pinned checksums
    /// to the provenance label.
    pub lockfile: Option<&'a Lockfile>,
    /// Active patch entries.  Patched packages are flagged
    /// with [`SourceProvenance::Patched`] regardless of the
    /// lockfile.
    pub active_patches: Option<&'a cabin_workspace::ActivePatchSet>,
    /// Restrict the walk to a single dependency-kind edge.
    /// `None` walks every kind the graph carries.
    pub kind_filter: Option<DependencyKind>,
    /// When set, the walk follows only the dependencies a build plans:
    /// the graph holds every platform's edges and every optional
    /// dependency's.
    pub scope: Option<PathScope<'a>>,
    /// Name of the package to root the tree at instead, with the packages
    /// that depend on it below it: those the tree from `roots` shows.
    pub invert: Option<&'a str>,
    /// How many levels to show below the roots.  `None` shows all.
    pub depth: Option<usize>,
}

/// One of the two contexts a build plans, as [`build_tree`] and
/// [`explain_package`] walk it.
#[derive(Debug, Clone, Copy)]
pub struct PathContext<'a> {
    /// The platform the context builds for.
    pub platform: &'a TargetPlatform,
    /// The optional dependencies feature resolution enabled in it, by
    /// package.
    pub enabled_optional_deps: &'a HashMap<usize, BTreeSet<String>>,
}

/// The dependencies a build plans, which [`build_tree`] and
/// [`explain_package`]'s paths follow.  A path starts in `target`; a
/// build edge enters `build` and the path stays there, as a build
/// dependency and everything below it build for the build machine.
#[derive(Debug, Clone, Copy)]
pub struct PathScope<'a> {
    pub target: PathContext<'a>,
    pub build: PathContext<'a>,
}

/// A package in a path, and whether the path reached it in
/// [`PathScope::build`].
type PathNode = (usize, bool);

/// The edges out of `node` that `scope` follows - every edge without
/// one - each with the node it reaches.
fn followed<'g>(
    graph: &'g PackageGraph,
    (package, in_build): PathNode,
    scope: Option<PathScope<'g>>,
) -> impl Iterator<Item = (&'g DependencyEdge, PathNode)> {
    static NONE: BTreeSet<String> = BTreeSet::new();
    let context = scope.map(|scope| if in_build { scope.build } else { scope.target });
    let follows = move |edge: &&DependencyEdge| {
        context.is_none_or(|context| {
            let enabled = context.enabled_optional_deps.get(&package);
            graph.is_active(package, edge, context.platform, enabled.unwrap_or(&NONE))
        })
    };
    graph.packages[package]
        .deps
        .iter()
        .filter(follows)
        .map(move |edge| {
            let enters_build = scope.is_some() && edge.kind == DependencyKind::Build;
            (edge, (edge.index, in_build || enters_build))
        })
}

/// Which way a walk goes from a package.
#[derive(Clone, Copy)]
enum Direction<'a> {
    Dependencies,
    /// To those of these packages that depend on it.
    Dependents(&'a BTreeSet<PathNode>),
}

/// Build a deterministic [`TreeNode`] forest rooted at
/// `inputs.roots` (the graph's primary packages when empty), or at the
/// package [`TreeInputs::invert`] names.  Every level is sorted, so
/// renderers iterate without re-sorting.  The dependencies must not
/// form a cycle, which the loader refuses.
///
/// # Errors
/// [`ExplainError::PackageNotFound`] when `inputs.invert` names no
/// package of the graph.
///
/// # Panics
/// When a dependency edge names no package, which the loader rules out.
pub fn build_tree(inputs: &TreeInputs<'_>) -> Result<Vec<TreeNode>, ExplainError> {
    let selected = if inputs.roots.is_empty() {
        &inputs.graph.primary_packages
    } else {
        inputs.roots
    };
    let mut roots: Vec<PathNode> = selected.iter().map(|&package| (package, false)).collect();
    let shown;
    let direction = if let Some(name) = inputs.invert {
        let inverted = locate_package(inputs.graph, name)?;
        shown = reached(&roots, inputs);
        // One root for each build the package is in.
        roots = vec![(inverted, false), (inverted, true)];
        roots.retain(|root| shown.contains(root));
        if roots.is_empty() {
            roots.push((inverted, false));
        }
        Direction::Dependents(&shown)
    } else {
        Direction::Dependencies
    };
    roots.sort_by_key(|&(root, _)| inputs.graph.packages[root].package.name.as_str());
    roots.dedup();
    Ok(roots
        .into_iter()
        .map(|root| {
            let mut listed = HashMap::new();
            build_node(root, None, inputs, direction, inputs.depth, &mut listed)
        })
        .collect())
}

/// The edges out of `node` that the tree shows, each with its kind and
/// the node it reaches.
fn tree_edges<'g>(
    node: PathNode,
    inputs: &TreeInputs<'g>,
) -> impl Iterator<Item = (DependencyKind, PathNode)> + use<'g> {
    let filter = inputs.kind_filter;
    followed(inputs.graph, node, inputs.scope)
        .map(|(edge, next)| (edge.kind, next))
        .filter(move |&(kind, _)| filter.is_none_or(|filter| kind == filter))
}

/// Every node of the tree from `roots`, which [`postorder_from`] is
/// verified to list.
fn reached(roots: &[PathNode], inputs: &TreeInputs<'_>) -> BTreeSet<PathNode> {
    let number = |(package, in_build): PathNode| 2 * package + usize::from(in_build);
    let node = |number: usize| (number / 2, number % 2 == 1);
    let edges: Vec<Vec<usize>> = (0..2 * inputs.graph.packages.len())
        .map(|from| {
            let below = tree_edges(node(from), inputs);
            below.map(|(_, next)| number(next)).collect()
        })
        .collect();
    let roots: Vec<usize> = roots.iter().copied().map(number).collect();
    postorder_from(&edges, &roots)
        .expect("each root and dependency edge names a package")
        .expect("the loader refuses a dependency cycle")
        .into_iter()
        .map(node)
        .collect()
}

/// The [`TreeNode`] of `node` with `levels` levels below it, all without
/// a limit.  `listed` holds what [`depth::recorded`] gives for each node
/// listed so far.
///
/// Verus has no model of the [`PackageGraph`] this walks, whose edges it
/// takes to be those a build follows.
/// `an_inverted_tree_shows_the_dependents_that_the_tree_reaches` and
/// `an_inverted_tree_keeps_the_two_builds_apart` cover turning them
/// round.  How far the walk goes is decided in [`depth`].
fn build_node(
    node: PathNode,
    edge_kind: Option<DependencyKind>,
    inputs: &TreeInputs<'_>,
    direction: Direction<'_>,
    levels: Option<usize>,
    listed: &mut HashMap<PathNode, Option<usize>>,
) -> TreeNode {
    let pkg = &inputs.graph.packages[node.0];
    let repeated = listed
        .get(&node)
        .is_some_and(|&before| depth::covers(before, levels));
    let mut children = Vec::new();
    if !repeated {
        let mut below: Vec<(DependencyKind, PathNode)> = match direction {
            Direction::Dependencies => tree_edges(node, inputs).collect(),
            Direction::Dependents(shown) => shown
                .iter()
                .flat_map(|&user| {
                    tree_edges(user, inputs)
                        .filter(move |&(_, next)| next == node)
                        .map(move |(kind, _)| (kind, user))
                })
                .collect(),
        };
        // No two packages of a graph share a name.
        below.sort_by_key(|&(kind, (next, _))| {
            (kind, inputs.graph.packages[next].package.name.as_str())
        });
        let show_children = depth::shows_children(levels);
        if show_children {
            children.reserve_exact(below.len());
        }
        let mut recorded = Vec::with_capacity(below.len());
        for (kind, next) in below {
            if !show_children {
                recorded.push(levels);
                continue;
            }
            let levels = levels.map(|levels| levels - 1);
            children.push(build_node(
                next,
                Some(kind),
                inputs,
                direction,
                levels,
                listed,
            ));
            recorded.push(listed[&next]);
        }
        listed.insert(node, depth::recorded(levels, &recorded));
    }
    TreeNode {
        name: pkg.package.name.as_str().to_owned(),
        version: pkg.package.version.to_string(),
        edge_kind: edge_kind.map(DependencyKind::as_str),
        source: source_provenance_for(pkg, inputs),
        repeated,
        children,
    }
}

fn source_provenance_for(pkg: &WorkspacePackage, inputs: &TreeInputs<'_>) -> SourceProvenance {
    if let Some(set) = inputs.active_patches
        && let Some(active) = set.get(&pkg.package.name)
    {
        return SourceProvenance::Patched {
            path: active.manifest_dir.clone(),
            provenance: active.provenance.as_key(),
        };
    }
    match pkg.kind {
        PackageKind::Local => {
            // The graph's primary set carries every workspace
            // member; anything else marked `Local` is a bare
            // `path = "..."` dependency.
            if inputs
                .graph
                .index_of(pkg.package.name.as_str())
                .is_some_and(|idx| inputs.graph.primary_packages.contains(&idx))
            {
                SourceProvenance::WorkspaceMember
            } else {
                SourceProvenance::LocalPath
            }
        }
        PackageKind::Registry => {
            let checksum = inputs
                .lockfile
                .and_then(|lock| lock.find(&pkg.package.name))
                .and_then(|locked| {
                    if locked.version == pkg.package.version {
                        locked.checksum.clone()
                    } else {
                        None
                    }
                });
            SourceProvenance::Registry { checksum }
        }
    }
}

/// Render a [`TreeNode`] forest as a human-readable Unicode
/// drawing.  Output is deterministic: every level sorts by
/// `(edge_kind, name, version)` before this rendering runs, so
/// callers can compare two renderings byte-for-byte.
///
/// The first column is the package identifier (`name vX.Y.Z`),
/// followed by an annotation describing the dependency kind for
/// non-root nodes and the source provenance for every node.
pub fn render_tree_human(forest: &[TreeNode]) -> String {
    let mut out = String::new();
    for (i, node) in forest.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        render_human_node(&mut out, node, "", true, true);
    }
    out
}

fn render_human_node(
    out: &mut String,
    node: &TreeNode,
    prefix: &str,
    is_last: bool,
    is_root: bool,
) {
    let connector = if is_root {
        ""
    } else if is_last {
        "└── "
    } else {
        "├── "
    };
    out.push_str(prefix);
    out.push_str(connector);
    push_name_version_kind(out, &node.name, &node.version, node.edge_kind);
    out.push(' ');
    out.push('(');
    out.push_str(&render_source_label(&node.source));
    out.push(')');
    if node.repeated {
        out.push_str(" (*)");
    }
    out.push('\n');
    let child_prefix = if is_root {
        String::new()
    } else if is_last {
        format!("{prefix}    ")
    } else {
        format!("{prefix}│   ")
    };
    let count = node.children.len();
    for (i, child) in node.children.iter().enumerate() {
        render_human_node(out, child, &child_prefix, i + 1 == count, false);
    }
}

/// Append the shared `name vVERSION [kind]` fragment used by both
/// the tree renderer and the explanation path steps. `edge_kind`
/// is the dependency-kind annotation rendered as ` [<kind>]`
/// (`None` for roots, which carry no incoming edge).
fn push_name_version_kind(
    out: &mut String,
    name: &str,
    version: &str,
    edge_kind: Option<&'static str>,
) {
    out.push_str(name);
    out.push(' ');
    out.push('v');
    out.push_str(version);
    if let Some(label) = edge_kind {
        out.push_str(" [");
        out.push_str(label);
        out.push(']');
    }
}

/// Append the shared `<name> v<version> (<source>)` header line used
/// by both the package and source human renderers.
fn push_name_version_source(
    out: &mut String,
    name: &str,
    version: &str,
    source: &SourceProvenance,
) {
    use std::fmt::Write as _;
    let _ = writeln!(out, "{name} v{version}  ({})", render_source_label(source));
}

fn render_source_label(source: &SourceProvenance) -> String {
    match source {
        SourceProvenance::WorkspaceMember => "workspace".to_owned(),
        SourceProvenance::LocalPath => "local path".to_owned(),
        SourceProvenance::Patched { provenance, .. } => format!("patched via {provenance}"),
        SourceProvenance::Registry { checksum: Some(c) } => format!("registry, {c}"),
        SourceProvenance::Registry { checksum: None } => "registry".to_owned(),
    }
}

/// Typed result of a `cabin explain` package, target, source,
/// or feature query.  Renderers read the variant to choose the layout; the
/// JSON output is a tagged union so downstream tooling sees the
/// query kind without re-parsing.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum Explanation {
    /// `cabin explain package <name>`.
    Package(PackageExplanation),
    /// `cabin explain target <name>`.
    Target(TargetExplanation),
    /// `cabin explain source <package>`.
    Source(SourceExplanation),
    /// `cabin explain feature <package/feature>`.
    Feature(FeatureExplanation),
}

/// Explain why a package is in the resolved graph, who pulled
/// it in, and which dependency edge introduced it.
#[derive(Debug, Clone, Serialize)]
pub struct PackageExplanation {
    pub name: String,
    pub version: String,
    pub source: SourceProvenance,
    /// Minimal paths from selected roots to this package, sorted by
    /// `(length, name sequence)` for stable output.  Each element of
    /// the inner vec is one `(name, version, edge_kind)` step; the
    /// first element is a selected root and the last is the queried
    /// package.  At most [`MAX_PATHS_PER_ROOT`] paths are kept per
    /// root; `paths_truncated` says when more existed.
    pub paths: Vec<Vec<ExplainStep>>,
    /// Whether this package is itself a selected root.
    pub is_selected_root: bool,
    /// `true` when some root reached this package over more than
    /// [`MAX_PATHS_PER_ROOT`] shortest paths and only that many of them
    /// are listed.  Omitted from JSON when `false`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub paths_truncated: bool,
}

/// Cap on the shortest paths reconstructed per selected root.  The
/// number of shortest paths grows exponentially with diamond-shaped
/// dependency graphs (each layer of two packages that both depend on
/// the next layer's two doubles it), so reconstruction stops at the cap
/// to keep its work bounded.
pub const MAX_PATHS_PER_ROOT: usize = 64;

/// One step in a [`PackageExplanation::paths`] chain.
#[derive(Debug, Clone, Serialize)]
pub struct ExplainStep {
    pub name: String,
    pub version: String,
    /// Dependency kind under which this step was reached.  `None`
    /// for the root.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edge_kind: Option<&'static str>,
}

/// Explain a target's owning package, kind, language summary,
/// and dependency edges. `cabin explain target <name>` only
/// considers targets in the selected package closure.
#[derive(Debug, Clone, Serialize)]
pub struct TargetExplanation {
    pub package: String,
    pub target: String,
    /// Target kind as the stable string the rest of Cabin uses
    /// (`library`, `executable`, `test`, …).  Named `target_kind`
    /// rather than `kind` to avoid colliding with the
    /// [`Explanation`] tag field in the JSON shape.
    #[serde(rename = "target_kind")]
    pub target_kind: String,
    /// Names of source-language families the target carries
    /// (`c`, `cxx`).  Sorted alphabetically.
    pub languages: Vec<String>,
    /// Manifest-declared dep references for this target, in
    /// declaration order (the raw spellings; per-edge visibility is
    /// not part of this view).  The orchestration layer normalizes
    /// each entry's rendering.
    pub deps: Vec<String>,
    /// Manifest-declared `required-features`, in declaration
    /// order.  Empty (and omitted from JSON) for ungated targets
    /// so the shape older consumers parse stays unchanged.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub required_features: Vec<String>,
    /// `true` for every kind that produces a Ninja action
    /// (`library`, `executable`, `test`, `example`). `header-only`
    /// is the only buildable=false kind. `is_test` and
    /// `is_dev_only` further classify whether the target reaches
    /// the default `cabin build` selection.
    pub is_buildable: bool,
    /// `true` for `test` only.
    pub is_test: bool,
    /// `true` for the dev-only kinds (`test`, `example`).
    pub is_dev_only: bool,
}

/// Explain where a package's source bytes came from.
#[derive(Debug, Clone, Serialize)]
pub struct SourceExplanation {
    pub name: String,
    pub version: String,
    pub source: SourceProvenance,
    /// Every entry of the source-replacement settings passed to
    /// [`explain_source`], sorted, each rendered as
    /// `<original> -> <replacement> (<provenance>)`.  Not filtered
    /// to this package, since one chain may rewrite many packages.
    /// Empty when no replacements are configured.
    pub source_replacements: Vec<String>,
}

/// Explain a feature: whether it is enabled, whether it is in
/// the `default` group, and what it implies.
#[derive(Debug, Clone, Serialize)]
pub struct FeatureExplanation {
    pub package: String,
    pub feature: String,
    pub enabled: bool,
    /// Other features this feature implies, in declaration order.
    pub implies: Vec<String>,
    /// Whether this feature is a member of the package's
    /// `default` group.
    pub is_default: bool,
}

/// Build a [`PackageExplanation`] for `name`, with paths through what
/// `scope` follows, or through every edge without one.
///
/// # Errors
/// Returns [`ExplainError::PackageNotFound`] (with the known package
/// names as candidates) when no package in `graph` matches `name`, and
/// [`ExplainError::AmbiguousPackageName`] when more than one package
/// shares that name.
pub fn explain_package(
    graph: &PackageGraph,
    roots: &[usize],
    name: &str,
    active_patches: Option<&cabin_workspace::ActivePatchSet>,
    lockfile: Option<&Lockfile>,
    scope: Option<PathScope<'_>>,
) -> Result<PackageExplanation, ExplainError> {
    let target_idx = locate_package(graph, name)?;
    let pkg = &graph.packages[target_idx];
    let inputs = TreeInputs {
        graph,
        roots,
        lockfile,
        active_patches,
        kind_filter: None,
        scope: None,
        invert: None,
        depth: None,
    };
    let source = source_provenance_for(pkg, &inputs);

    let effective_roots: Vec<usize> = if roots.is_empty() {
        graph.primary_packages.clone()
    } else {
        roots.to_vec()
    };
    let is_selected_root = effective_roots.contains(&target_idx);

    let mut paths: Vec<Vec<ExplainStep>> = Vec::new();
    let mut paths_truncated = false;
    for &root in &effective_roots {
        let (root_paths, truncated) = shortest_paths_to(graph, root, target_idx, scope);
        paths_truncated |= truncated;
        for path in root_paths {
            paths.push(materialize_path(graph, &path, scope));
        }
    }
    paths.sort_by(|a, b| {
        a.len().cmp(&b.len()).then_with(|| {
            // Element-wise name order: the name-sequence order the
            // `paths` field documents.
            a.iter()
                .map(|s| s.name.as_str())
                .cmp(b.iter().map(|s| s.name.as_str()))
        })
    });
    paths.dedup_by(|a, b| {
        a.len() == b.len()
            && a.iter()
                .zip(b.iter())
                .all(|(x, y)| x.name == y.name && x.version == y.version)
    });

    Ok(PackageExplanation {
        name: pkg.package.name.as_str().to_owned(),
        version: pkg.package.version.to_string(),
        source,
        paths,
        is_selected_root,
        paths_truncated,
    })
}

fn locate_package(graph: &PackageGraph, name: &str) -> Result<usize, ExplainError> {
    let matches: Vec<usize> = graph
        .packages
        .iter()
        .enumerate()
        .filter(|(_, p)| p.package.name.as_str() == name)
        .map(|(i, _)| i)
        .collect();
    match matches.len() {
        0 => Err(ExplainError::PackageNotFound {
            name: name.to_owned(),
            candidates: known_package_names(graph),
        }),
        1 => Ok(matches[0]),
        _ => {
            let mut versions: Vec<String> = matches
                .iter()
                .map(|&i| graph.packages[i].package.version.to_string())
                .collect();
            versions.sort();
            Err(ExplainError::AmbiguousPackageName {
                name: name.to_owned(),
                versions,
            })
        }
    }
}

/// The first 10 known package names, sorted, for the `candidates`
/// list in `PackageNotFound`.
fn known_package_names(graph: &PackageGraph) -> Vec<String> {
    let mut names: Vec<String> = graph
        .packages
        .iter()
        .map(|p| p.package.name.as_str().to_owned())
        .collect();
    names.sort();
    names
        .into_iter()
        .filter(|n| !n.is_empty())
        .take(10)
        .collect()
}

/// Walk the graph from `start` to `target` and return the shortest
/// paths - at most [`MAX_PATHS_PER_ROOT`] of them, with the flag saying
/// whether more existed.  The caller labels each step's edge kind
/// through [`materialize_path`].
fn shortest_paths_to(
    graph: &PackageGraph,
    start: usize,
    target: usize,
    scope: Option<PathScope<'_>>,
) -> (Vec<Vec<PathNode>>, bool) {
    let start = (start, false);
    if start.0 == target {
        return (vec![vec![start]], false);
    }
    // BFS by depth to find the *shortest* paths first; collect
    // every parent at the depth where the target was reached.
    let mut depth: BTreeMap<PathNode, usize> = BTreeMap::new();
    let mut parents: BTreeMap<PathNode, Vec<PathNode>> = BTreeMap::new();
    depth.insert(start, 0);
    let mut frontier: Vec<PathNode> = vec![start];
    let mut found: bool = false;
    let mut level = 0usize;
    while !frontier.is_empty() && !found {
        let mut next: Vec<PathNode> = Vec::new();
        for &node in &frontier {
            for (_, child) in followed(graph, node, scope) {
                let new_depth = level + 1;
                if let Some(&existing) = depth.get(&child) {
                    // Parallel edges (the same dependency as both normal
                    // and dev) are one parent, not two identical paths
                    // that would both count against the cap.
                    let known = parents.entry(child).or_default();
                    if existing == new_depth && !known.contains(&node) {
                        known.push(node);
                    }
                    continue;
                }
                depth.insert(child, new_depth);
                parents.entry(child).or_default().push(node);
                if child.0 == target {
                    found = true;
                }
                next.push(child);
            }
        }
        frontier = next;
        level += 1;
    }
    // Reconstruct the shortest paths by walking parents backwards
    // from target, keeping the partial-path set under the cap at
    // every level so the work stays bounded.
    let mut paths: Vec<Vec<PathNode>> = [(target, false), (target, true)]
        .into_iter()
        .filter(|node| depth.contains_key(node))
        .map(|node| vec![node])
        .collect();
    let mut truncated = false;
    loop {
        let mut next: Vec<Vec<PathNode>> = Vec::new();
        let mut grew = false;
        for path in &paths {
            let head = *path.first().expect("path is non-empty");
            if head == start {
                next.push(path.clone());
                continue;
            }
            let Some(parent_list) = parents.get(&head) else {
                continue;
            };
            for &p in parent_list {
                let mut extended = vec![p];
                extended.extend(path.iter().copied());
                next.push(extended);
                grew = true;
            }
        }
        // The same packages reached in the other context are the same
        // path to a reader: the cap counts package sequences, and each
        // keeps one path per context of its first step, which is all
        // that decides how it extends.
        let mut kept: BTreeMap<Vec<usize>, [bool; 2]> = BTreeMap::new();
        next.retain(|path| {
            let packages: Vec<usize> = path.iter().map(|&(package, _)| package).collect();
            if kept.len() == MAX_PATHS_PER_ROOT && !kept.contains_key(&packages) {
                truncated = true;
                return false;
            }
            let seen = &mut kept.entry(packages).or_default()[usize::from(path[0].1)];
            !std::mem::replace(seen, true)
        });
        paths = next;
        if !grew {
            break;
        }
    }
    let paths = paths
        .into_iter()
        .filter(|p| p.first().copied() == Some(start))
        .collect();
    (paths, truncated)
}

/// Label each step with the first edge the walk follows to it from its
/// parent.
fn materialize_path(
    graph: &PackageGraph,
    path: &[PathNode],
    scope: Option<PathScope<'_>>,
) -> Vec<ExplainStep> {
    let mut out: Vec<ExplainStep> = Vec::with_capacity(path.len());
    for (i, &node) in path.iter().enumerate() {
        let pkg = &graph.packages[node.0];
        let edge_kind = if i == 0 {
            None
        } else {
            followed(graph, path[i - 1], scope)
                .find(|&(_, child)| child == node)
                .map(|(edge, _)| edge.kind.as_str())
        };
        out.push(ExplainStep {
            name: pkg.package.name.as_str().to_owned(),
            version: pkg.package.version.to_string(),
            edge_kind,
        });
    }
    out
}

/// Build a [`TargetExplanation`] for `target_name`, scoped to
/// the selected packages.
///
/// # Errors
/// Returns [`ExplainError::TargetNotFound`] (with the available target
/// names as candidates) when no selected package declares a target named
/// `target_name`, and [`ExplainError::AmbiguousTargetName`] when more than
/// one selected package declares it.
pub fn explain_target(
    graph: &PackageGraph,
    selected_packages: &[usize],
    target_name: &str,
) -> Result<TargetExplanation, ExplainError> {
    let pool: Vec<usize> = if selected_packages.is_empty() {
        (0..graph.packages.len()).collect()
    } else {
        selected_packages.to_vec()
    };
    let mut hits: Vec<(usize, &cabin_core::Target)> = Vec::new();
    for idx in &pool {
        let pkg = &graph.packages[*idx];
        for target in &pkg.package.targets {
            if target.name.as_str() == target_name {
                hits.push((*idx, target));
            }
        }
    }
    if hits.is_empty() {
        let mut candidates: BTreeSet<String> = BTreeSet::new();
        for idx in &pool {
            for target in &graph.packages[*idx].package.targets {
                candidates.insert(target.name.as_str().to_owned());
            }
        }
        return Err(ExplainError::TargetNotFound {
            name: target_name.to_owned(),
            candidates: candidates.into_iter().collect(),
        });
    }
    if hits.len() > 1 {
        let owners: Vec<String> = hits
            .iter()
            .map(|(idx, _)| graph.packages[*idx].package.name.as_str().to_owned())
            .collect();
        return Err(ExplainError::AmbiguousTargetName {
            name: target_name.to_owned(),
            owners,
        });
    }
    let (pkg_idx, target) = hits[0];
    let pkg = &graph.packages[pkg_idx];
    let mut languages: BTreeSet<&'static str> = BTreeSet::new();
    for source in target.declared_sources() {
        if let Some(lang) = cabin_core::classify_source(source) {
            languages.insert(lang.as_key());
        }
    }
    let kind = target.kind;
    Ok(TargetExplanation {
        package: pkg.package.name.as_str().to_owned(),
        target: target.name.as_str().to_owned(),
        target_kind: kind.as_str().to_owned(),
        languages: languages.into_iter().map(str::to_owned).collect(),
        deps: target.deps.iter().map(|d| d.reference.clone()).collect(),
        required_features: target.required_features.clone(),
        is_buildable: !kind.is_header_only(),
        is_test: kind.is_test(),
        is_dev_only: kind.is_dev_only(),
    })
}

/// Build a [`SourceExplanation`] for the named package.
///
/// # Errors
/// Propagates [`ExplainError::PackageNotFound`] or
/// [`ExplainError::AmbiguousPackageName`] from `locate_package` when `name`
/// matches no package, or more than one package, in `graph`.
pub fn explain_source(
    graph: &PackageGraph,
    name: &str,
    active_patches: Option<&cabin_workspace::ActivePatchSet>,
    lockfile: Option<&Lockfile>,
    source_replacements: &cabin_core::SourceReplacementSettings,
) -> Result<SourceExplanation, ExplainError> {
    let idx = locate_package(graph, name)?;
    let pkg = &graph.packages[idx];
    let inputs = TreeInputs {
        graph,
        roots: &[],
        lockfile,
        active_patches,
        kind_filter: None,
        scope: None,
        invert: None,
        depth: None,
    };
    let source = source_provenance_for(pkg, &inputs);
    let mut replacements: Vec<String> = source_replacements
        .entries
        .values()
        .map(|entry| {
            format!(
                "{} -> {} ({})",
                entry.original.display(),
                entry.replacement.display(),
                entry.provenance.as_key()
            )
        })
        .collect();
    replacements.sort();
    Ok(SourceExplanation {
        name: pkg.package.name.as_str().to_owned(),
        version: pkg.package.version.to_string(),
        source,
        source_replacements: replacements,
    })
}

/// Build a [`FeatureExplanation`] for `package/feature`.  The
/// split is on the *last* `/`: feature names never contain `/`,
/// while a scoped package name carries one, so
/// `fmtlib/fmt/json` queries feature `json` of package
/// `fmtlib/fmt`.
///
/// # Errors
/// Returns [`ExplainError::InvalidFeatureQuery`] when `query` lacks a `/`
/// separator; propagates [`ExplainError::PackageNotFound`] or
/// [`ExplainError::AmbiguousPackageName`] from `locate_package`; and
/// returns [`ExplainError::FeatureNotFound`] when the package does not
/// declare the named feature (and it is not the `default` group).
pub fn explain_feature(
    graph: &PackageGraph,
    feature_resolution: Option<&cabin_feature_per_package_view::FeatureView>,
    query: &str,
) -> Result<FeatureExplanation, ExplainError> {
    let (pkg_name, feature_name) =
        query
            .rsplit_once('/')
            .ok_or_else(|| ExplainError::InvalidFeatureQuery {
                query: query.to_owned(),
            })?;
    let idx = locate_package(graph, pkg_name)?;
    let pkg = &graph.packages[idx];
    let package = &pkg.package;
    if !package.features.features.contains_key(feature_name)
        && feature_name != cabin_core::DEFAULT_FEATURE_KEY
    {
        let mut candidates: Vec<String> = package.features.features.keys().cloned().collect();
        candidates.sort();
        return Err(ExplainError::FeatureNotFound {
            package: pkg_name.to_owned(),
            feature: feature_name.to_owned(),
            candidates,
        });
    }
    let implies = if feature_name == cabin_core::DEFAULT_FEATURE_KEY {
        package.features.default.clone()
    } else {
        package
            .features
            .features
            .get(feature_name)
            .cloned()
            .unwrap_or_default()
    };
    let enabled = feature_resolution.is_some_and(|fv| fv.enabled.contains(feature_name));
    let is_default = package.features.default.iter().any(|n| n == feature_name);
    Ok(FeatureExplanation {
        package: pkg_name.to_owned(),
        feature: feature_name.to_owned(),
        enabled,
        implies,
        is_default,
    })
}

/// Look up the package's resolved [`cabin_core::BuildConfiguration`]
/// for `cabin explain build-config <package>`; the orchestration
/// layer renders it through `BuildConfiguration::as_json`.
///
/// # Errors
/// Propagates [`ExplainError::PackageNotFound`] or
/// [`ExplainError::AmbiguousPackageName`] from `locate_package`, and
/// returns [`ExplainError::NoBuildConfiguration`] when `configurations`
/// holds no entry for the located package (typically because it lies
/// outside the selected closure).
pub fn explain_build_config<'a, S: BuildHasher>(
    configurations: &'a HashMap<usize, cabin_core::BuildConfiguration, S>,
    graph: &PackageGraph,
    name: &str,
) -> Result<&'a cabin_core::BuildConfiguration, ExplainError> {
    let idx = locate_package(graph, name)?;
    configurations
        .get(&idx)
        .ok_or_else(|| ExplainError::NoBuildConfiguration {
            name: name.to_owned(),
        })
}

/// Render an [`Explanation`] as a concise human-readable
/// summary suitable for terminal output.
pub fn render_explanation_human(exp: &Explanation) -> String {
    use std::fmt::Write as _;
    match exp {
        Explanation::Package(p) => {
            let mut out = String::new();
            push_name_version_source(&mut out, &p.name, &p.version, &p.source);
            if p.is_selected_root {
                out.push_str("  selected as a root package\n");
            }
            if p.paths.is_empty() {
                out.push_str("  no dependency path from any selected root reaches this package\n");
            } else {
                out.push_str("  dependency paths from selected roots:\n");
                for path in &p.paths {
                    out.push_str("    ");
                    for (i, step) in path.iter().enumerate() {
                        if i > 0 {
                            out.push_str(" -> ");
                        }
                        push_name_version_kind(&mut out, &step.name, &step.version, step.edge_kind);
                    }
                    out.push('\n');
                }
                if p.paths_truncated {
                    let _ = writeln!(
                        out,
                        "    (more shortest paths exist; only {MAX_PATHS_PER_ROOT} per root are listed)"
                    );
                }
            }
            out
        }
        Explanation::Target(t) => {
            let mut out = String::new();
            let _ = writeln!(out, "{}:{}  kind = {}", t.package, t.target, t.target_kind);
            if !t.languages.is_empty() {
                let _ = writeln!(out, "  languages: {}", t.languages.join(", "));
            }
            if !t.deps.is_empty() {
                let _ = writeln!(out, "  deps: {}", t.deps.join(", "));
            }
            if !t.required_features.is_empty() {
                let _ = writeln!(
                    out,
                    "  required-features: {}",
                    t.required_features.join(", ")
                );
            }
            let _ = writeln!(
                out,
                "  flags: buildable={}, test={}, dev-only={}",
                t.is_buildable, t.is_test, t.is_dev_only
            );
            out
        }
        Explanation::Source(s) => {
            let mut out = String::new();
            push_name_version_source(&mut out, &s.name, &s.version, &s.source);
            if !s.source_replacements.is_empty() {
                out.push_str("  active source-replacement entries:\n");
                for entry in &s.source_replacements {
                    let _ = writeln!(out, "    {entry}");
                }
            }
            out
        }
        Explanation::Feature(f) => {
            let mut out = String::new();
            let _ = writeln!(
                out,
                "{}/{}  enabled={}, default={}",
                f.package, f.feature, f.enabled, f.is_default
            );
            if !f.implies.is_empty() {
                let _ = writeln!(out, "  implies: {}", f.implies.join(", "));
            }
            out
        }
    }
}

/// Errors produced by the explain queries.  Wording is stable
/// so integration tests can match on substrings.
#[derive(Debug, Error)]
pub enum ExplainError {
    /// The named package is not in the graph, which holds what the
    /// caller loaded and not all that a build resolves.
    #[error(
        "package `{name}` was not found among the loaded packages; known packages: {}",
        candidates.join(", ")
    )]
    PackageNotFound {
        name: String,
        candidates: Vec<String>,
    },
    /// More than one package shares the same name.  The
    /// workspace loader rejects duplicate package names, so a
    /// loaded graph does not produce this.
    #[error(
        "package name `{name}` matches multiple packages with versions: {}",
        versions.join(", ")
    )]
    AmbiguousPackageName { name: String, versions: Vec<String> },
    /// The named target does not exist in any package the user
    /// selected.
    #[error(
        "target `{name}` was not found in the selected packages; available: {}",
        candidates.join(", ")
    )]
    TargetNotFound {
        name: String,
        candidates: Vec<String>,
    },
    /// Multiple selected packages declare a target with the
    /// same name.
    #[error(
        "target name `{name}` is ambiguous; declared by packages: {}",
        owners.join(", ")
    )]
    AmbiguousTargetName { name: String, owners: Vec<String> },
    /// `cabin explain feature <package/feature>` query string
    /// did not contain a `/` separator.
    #[error(
        "feature query `{query}` must use the `package/feature` form (use `default` to ask about the default feature group)"
    )]
    InvalidFeatureQuery { query: String },
    /// The named feature does not exist on the named package.
    #[error(
        "feature `{feature}` was not declared by package `{package}`; available: {}",
        candidates.join(", ")
    )]
    FeatureNotFound {
        package: String,
        feature: String,
        candidates: Vec<String>,
    },
    /// The orchestration layer did not compute a build
    /// configuration for this package, typically because it lies
    /// outside the selected closure.
    #[error(
        "no build configuration was resolved for package `{name}`; check the workspace selection"
    )]
    NoBuildConfiguration { name: String },
}

/// Per-package feature view for `explain_feature`.  The
/// orchestration layer (`cabin`) adapts its
/// `cabin_feature::FeatureResolution` into this shape, so this
/// crate does not depend on `cabin-feature`.
pub mod cabin_feature_per_package_view {
    use std::collections::BTreeSet;

    /// Per-package feature view consumed by [`super::explain_feature`].
    pub struct FeatureView {
        /// Names of features enabled on this package by the
        /// resolver.  Empty when the resolver did not visit the
        /// package.
        pub enabled: BTreeSet<String>,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cabin_core::{Dependency, DependencyKind, DependencySource, Package, PackageName};
    use cabin_workspace::{DependencyEdge, PackageGraph, PackageKind, WorkspacePackage};
    use camino::Utf8PathBuf;
    use std::assert_matches;

    fn pkg_name(s: &str) -> PackageName {
        PackageName::new(s.to_owned()).unwrap()
    }

    fn make_pkg(name: &str, version: &str, deps: &[(&str, DependencyKind)]) -> WorkspacePackage {
        let package = Package::new(
            pkg_name(name),
            semver::Version::parse(version).unwrap(),
            Vec::new(),
            deps.iter()
                .map(|(n, k)| Dependency {
                    name: pkg_name(n),
                    source: DependencySource::Path(Utf8PathBuf::from(format!("../{n}"))),
                    kind: *k,
                    optional: false,
                    features: Vec::new(),
                    default_features: true,
                    condition: None,
                    ignore_interface_standard: false,
                    targets: BTreeSet::new(),
                })
                .collect(),
        )
        .unwrap();
        WorkspacePackage {
            package,
            manifest_path: PathBuf::from(format!("/abs/{name}/cabin.toml")),
            manifest_dir: PathBuf::from(format!("/abs/{name}")),
            inherits_from: None,
            deps: Vec::new(),
            kind: PackageKind::Local,
        }
    }

    fn three_pkg_graph() -> PackageGraph {
        // app -> lib -> util
        // Indices: app=0, lib=1, util=2.
        let mut app = make_pkg("app", "0.1.0", &[("lib", DependencyKind::Normal)]);
        let mut lib = make_pkg("lib", "0.2.0", &[("util", DependencyKind::Normal)]);
        let util = make_pkg("util", "0.3.0", &[]);
        app.deps = vec![DependencyEdge {
            index: 1,
            kind: DependencyKind::Normal,
            condition: None,
            ignore_interface_standard: false,
            targets: BTreeSet::new(),
        }];
        lib.deps = vec![DependencyEdge {
            index: 2,
            kind: DependencyKind::Normal,
            condition: None,
            ignore_interface_standard: false,
            targets: BTreeSet::new(),
        }];
        let packages = vec![app, lib, util];
        PackageGraph {
            root_manifest_path: PathBuf::from("/abs/app/cabin.toml"),
            root_dir: PathBuf::from("/abs/app"),
            is_workspace_root: false,
            root_package: Some(0),
            root_settings: cabin_workspace::RootSettings::default(),
            primary_packages: vec![0],
            default_members: Vec::new(),
            excluded_members: Vec::new(),
            packages,
        }
    }

    /// A scope whose two contexts both build for `platform`.
    fn on<'a>(
        platform: &'a TargetPlatform,
        enabled_optional_deps: &'a HashMap<usize, BTreeSet<String>>,
    ) -> PathScope<'a> {
        let context = PathContext {
            platform,
            enabled_optional_deps,
        };
        PathScope {
            target: context,
            build: context,
        }
    }

    fn edge(index: usize, kind: DependencyKind, condition: Option<&str>) -> DependencyEdge {
        DependencyEdge {
            index,
            kind,
            condition: condition.map(|cfg| cabin_core::Condition::parse_cfg(cfg).unwrap()),
            ignore_interface_standard: false,
            targets: BTreeSet::new(),
        }
    }

    /// Every package and edge of `graph`, from its primary packages.
    fn whole(graph: &PackageGraph) -> TreeInputs<'_> {
        TreeInputs {
            graph,
            roots: &[],
            lockfile: None,
            active_patches: None,
            kind_filter: None,
            scope: None,
            invert: None,
            depth: None,
        }
    }

    #[test]
    fn build_tree_orders_children_by_kind_then_name() {
        let graph = three_pkg_graph();
        let forest = build_tree(&whole(&graph)).unwrap();
        assert_eq!(forest.len(), 1);
        let root = &forest[0];
        assert_eq!(root.name, "app");
        let kinds: Vec<&'static str> = root.children.iter().map(|c| c.edge_kind.unwrap()).collect();
        assert_eq!(kinds, vec!["normal"]);
        assert_eq!(root.children[0].children[0].name, "util");
    }

    #[test]
    fn registry_checksum_belongs_only_to_the_locked_version() {
        let mut graph = three_pkg_graph();
        graph.packages[1].kind = PackageKind::Registry;
        let checksum = format!("sha256:{}", "ab".repeat(32));
        let lock = cabin_lockfile::io::parse_lockfile_str(&format!(
            r#"version = 1

[[package]]
name = "lib"
version = "0.2.0"
source = "index"
checksum = "{checksum}"
"#
        ))
        .unwrap();
        let source = |graph: &PackageGraph| {
            let inputs = TreeInputs {
                lockfile: Some(&lock),
                ..whole(graph)
            };
            let tree = build_tree(&inputs).unwrap();
            serde_json::to_value(&tree[0].children[0].source).unwrap()
        };
        assert_eq!(
            source(&graph),
            serde_json::json!({"kind":"registry", "checksum":checksum})
        );
        graph.packages[1].package.version = semver::Version::new(0, 2, 1);
        assert_eq!(source(&graph), serde_json::json!({"kind":"registry"}));
    }

    #[test]
    fn build_tree_filters_by_dependency_kind() {
        let graph = three_pkg_graph();
        let forest = build_tree(&TreeInputs {
            kind_filter: Some(DependencyKind::Normal),
            ..whole(&graph)
        })
        .unwrap();
        let root = &forest[0];
        assert_eq!(root.children.len(), 1);
        assert_eq!(root.children[0].name, "lib");
    }

    #[test]
    fn render_tree_human_is_deterministic_and_uses_box_chars() {
        let graph = three_pkg_graph();
        let forest = build_tree(&whole(&graph)).unwrap();
        let a = render_tree_human(&forest);
        let b = render_tree_human(&forest);
        assert_eq!(a, b, "render must be deterministic");
        assert!(a.contains("app v0.1.0"));
        assert!(a.contains("lib v0.2.0 [normal]"));
        // `util` is `lib`'s only, hence last, child.
        assert!(a.contains("└── util"));
    }

    /// Loading keeps the order of the manifest, where an entry for one
    /// platform comes after the unconditional ones whatever its name.
    #[test]
    fn a_package_is_expanded_where_the_tree_first_shows_it() {
        let mut graph = three_pkg_graph();
        graph.packages[0]
            .deps
            .insert(0, edge(2, DependencyKind::Normal, None));
        assert_eq!(
            render_tree_human(&build_tree(&whole(&graph)).unwrap()),
            "\
app v0.1.0 (workspace)
├── lib v0.2.0 [normal] (local path)
│   └── util v0.3.0 [normal] (local path)
└── util v0.3.0 [normal] (local path) (*)
"
        );
    }

    #[test]
    fn an_inverted_tree_shows_the_dependents_that_the_tree_reaches() {
        // app -> lib -> util, app -> util for the build, and other -> util,
        // which `app` does not reach.
        let mut graph = three_pkg_graph();
        graph.packages[0]
            .deps
            .push(edge(2, DependencyKind::Build, None));
        let mut other = make_pkg("other", "0.4.0", &[]);
        other.deps.push(edge(2, DependencyKind::Normal, None));
        graph.packages.push(other);
        let inverted = |invert, kind_filter| {
            build_tree(&TreeInputs {
                invert: Some(invert),
                kind_filter,
                ..whole(&graph)
            })
        };
        assert_eq!(
            render_tree_human(&inverted("util", None).unwrap()),
            "\
util v0.3.0 (local path)
├── lib v0.2.0 [normal] (local path)
│   └── app v0.1.0 [normal] (workspace)
└── app v0.1.0 [build] (workspace) (*)
"
        );
        assert_eq!(
            render_tree_human(&inverted("util", Some(DependencyKind::Normal)).unwrap()),
            "\
util v0.3.0 (local path)
└── lib v0.2.0 [normal] (local path)
    └── app v0.1.0 [normal] (workspace)
"
        );
        assert_eq!(
            render_tree_human(&inverted("app", None).unwrap()),
            "app v0.1.0 (workspace)\n"
        );
        assert_matches!(
            inverted("missing", None),
            Err(ExplainError::PackageNotFound { .. })
        );
    }

    #[test]
    fn an_inverted_tree_keeps_the_two_builds_apart() {
        // app -> util, and app -> lib -> util for the build.
        let mut graph = three_pkg_graph();
        graph.packages[0].deps = vec![
            edge(1, DependencyKind::Build, None),
            edge(2, DependencyKind::Normal, None),
        ];
        let forest = build_tree(&TreeInputs {
            scope: Some(on(&TargetPlatform::current(), &HashMap::new())),
            invert: Some("util"),
            ..whole(&graph)
        })
        .unwrap();
        assert_eq!(
            render_tree_human(&forest),
            "\
util v0.3.0 (local path)
└── app v0.1.0 [normal] (workspace)

util v0.3.0 (local path)
└── lib v0.2.0 [normal] (local path)
    └── app v0.1.0 [build] (workspace)
"
        );
    }

    #[test]
    fn a_depth_limit_hides_only_what_is_below_it() {
        // app -> lib -> util -> leaf, and app -> util: `leaf` is two
        // levels down, though the tree shows `util` at the limit first.
        let mut graph = three_pkg_graph();
        graph.packages[0]
            .deps
            .push(edge(2, DependencyKind::Normal, None));
        graph.packages[2]
            .deps
            .push(edge(3, DependencyKind::Normal, None));
        graph.packages.push(make_pkg("leaf", "0.4.0", &[]));
        let limited = |depth| {
            render_tree_human(
                &build_tree(&TreeInputs {
                    depth: Some(depth),
                    ..whole(&graph)
                })
                .unwrap(),
            )
        };
        // A limit that cuts nothing changes nothing.
        assert_eq!(
            limited(3),
            render_tree_human(&build_tree(&whole(&graph)).unwrap())
        );
        assert_eq!(limited(0), "app v0.1.0 (workspace)\n");
        assert_eq!(
            limited(1),
            "\
app v0.1.0 (workspace)
├── lib v0.2.0 [normal] (local path)
└── util v0.3.0 [normal] (local path)
"
        );
        assert_eq!(
            limited(2),
            "\
app v0.1.0 (workspace)
├── lib v0.2.0 [normal] (local path)
│   └── util v0.3.0 [normal] (local path)
└── util v0.3.0 [normal] (local path)
    └── leaf v0.4.0 [normal] (local path)
"
        );
    }

    #[test]
    fn explain_package_paths_skip_an_optional_dependency_nothing_enables() {
        // app -> lib -> util, the last optional.
        let mut graph = three_pkg_graph();
        graph.packages[1].package.dependencies[0].optional = true;
        let host = TargetPlatform::current();
        let paths = |enabled: HashMap<usize, BTreeSet<String>>| {
            explain_package(&graph, &[0], "util", None, None, Some(on(&host, &enabled)))
                .unwrap()
                .paths
        };
        assert!(paths(HashMap::new()).is_empty());
        let enabled = HashMap::from([(1, BTreeSet::from(["util".to_owned()]))]);
        assert_eq!(paths(enabled).len(), 1);
    }

    #[test]
    fn walks_skip_edges_inactive_on_the_platform() {
        // app -> lib -> util, plus app -> util gated to another OS.
        let mut graph = three_pkg_graph();
        graph.packages[0].deps.push(DependencyEdge {
            index: 2,
            kind: DependencyKind::Normal,
            condition: Some(cabin_core::Condition::parse_cfg(r#"cfg(os = "plan9")"#).unwrap()),
            ignore_interface_standard: false,
            targets: BTreeSet::new(),
        });
        let host = TargetPlatform::current();
        let none = HashMap::new();
        let forest = build_tree(&TreeInputs {
            scope: Some(on(&host, &none)),
            ..whole(&graph)
        })
        .unwrap();
        let children: Vec<&str> = forest[0].children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(children, ["lib"]);
        let exp =
            explain_package(&graph, &[0], "util", None, None, Some(on(&host, &none))).unwrap();
        let names: Vec<Vec<&str>> = exp
            .paths
            .iter()
            .map(|path| path.iter().map(|step| step.name.as_str()).collect())
            .collect();
        assert_eq!(names, [["app", "lib", "util"]]);
    }

    #[test]
    fn path_steps_take_the_kind_of_an_edge_active_on_the_platform() {
        // app -> lib as a build dep gated to another OS, declared
        // before the unconditional normal edge to the same package.
        let mut graph = three_pkg_graph();
        graph.packages[0].deps.insert(
            0,
            DependencyEdge {
                index: 1,
                kind: DependencyKind::Build,
                condition: Some(cabin_core::Condition::parse_cfg(r#"cfg(os = "plan9")"#).unwrap()),
                ignore_interface_standard: false,
                targets: BTreeSet::new(),
            },
        );
        let host = TargetPlatform::current();
        let none = HashMap::new();
        let exp = explain_package(&graph, &[0], "lib", None, None, Some(on(&host, &none))).unwrap();
        assert_eq!(exp.paths.len(), 1);
        assert_eq!(exp.paths[0][1].edge_kind, Some("normal"));
    }

    #[test]
    fn paths_follow_a_build_dependency_in_the_build_context() {
        // app -> util, and app's build tool lib, which it also links,
        // -> util; util -> gen only in the tool's build: first by
        // platform, then as an optional dependency only that build
        // enables.
        let riscv64 = TargetPlatform::from_triple("riscv64-unknown-linux-gnu").unwrap();
        let x86_64 = TargetPlatform::from_triple("x86_64-unknown-linux-gnu").unwrap();
        let none = HashMap::new();
        let enabled = HashMap::from([(2, BTreeSet::from(["gen".to_owned()]))]);
        let context = |platform, enabled_optional_deps| PathContext {
            platform,
            enabled_optional_deps,
        };
        for (condition, optional, target, build) in [
            (
                Some(r#"cfg(arch = "x86_64")"#),
                false,
                context(&riscv64, &none),
                context(&x86_64, &none),
            ),
            (
                None,
                true,
                context(&x86_64, &none),
                context(&x86_64, &enabled),
            ),
        ] {
            let mut graph = three_pkg_graph();
            graph.packages[2] = make_pkg("util", "0.3.0", &[("gen", DependencyKind::Normal)]);
            graph.packages[2].package.dependencies[0].optional = optional;
            graph.packages.push(make_pkg("gen", "0.4.0", &[]));
            graph.packages[0].deps = vec![
                edge(1, DependencyKind::Normal, None),
                edge(1, DependencyKind::Build, None),
                edge(2, DependencyKind::Normal, None),
            ];
            graph.packages[2].deps = vec![edge(3, DependencyKind::Normal, condition)];
            let scope = Some(PathScope { target, build });
            let exp = explain_package(&graph, &[0], "gen", None, None, scope).unwrap();
            let steps: Vec<Vec<_>> = exp
                .paths
                .iter()
                .map(|path| {
                    path.iter()
                        .map(|step| (step.name.as_str(), step.edge_kind))
                        .collect()
                })
                .collect();
            // Not `app -> util -> gen`: `util` as `app` links it has no
            // such dependency.
            assert_eq!(
                steps,
                [[
                    ("app", None),
                    ("lib", Some("build")),
                    ("util", Some("normal")),
                    ("gen", Some("normal")),
                ]]
            );
        }
    }

    #[test]
    fn the_path_cap_counts_a_path_through_both_contexts_once() {
        // app -> l01..l32 as normal and as build dependencies, and ->
        // l33 as a build dependency; each -> leaf -> end.  33 paths, 65
        // with the context each step is in.
        let mut graph = three_pkg_graph();
        graph.packages.truncate(1);
        graph.packages[0].deps.clear();
        for lib in 1..=33 {
            let mut pkg = make_pkg(&format!("l{lib:02}"), "0.1.0", &[]);
            pkg.deps = vec![edge(34, DependencyKind::Normal, None)];
            graph.packages.push(pkg);
            if lib < 33 {
                graph.packages[0]
                    .deps
                    .push(edge(lib, DependencyKind::Normal, None));
            }
            graph.packages[0]
                .deps
                .push(edge(lib, DependencyKind::Build, None));
        }
        let mut leaf = make_pkg("leaf", "0.1.0", &[]);
        leaf.deps = vec![edge(35, DependencyKind::Normal, None)];
        graph.packages.extend([leaf, make_pkg("end", "0.1.0", &[])]);
        let (host, none) = (TargetPlatform::current(), HashMap::new());
        let (paths, truncated) = shortest_paths_to(&graph, 0, 35, Some(on(&host, &none)));
        assert_eq!(paths.len(), 33);
        assert!(!truncated);
    }

    #[test]
    fn explain_package_returns_dep_path_from_root() {
        let graph = three_pkg_graph();
        let exp = explain_package(&graph, &[0], "util", None, None, None).unwrap();
        assert_eq!(exp.name, "util");
        assert!(!exp.is_selected_root);
        assert_eq!(exp.paths.len(), 1);
        let path = &exp.paths[0];
        assert_eq!(
            path.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            vec!["app", "lib", "util"]
        );
        assert_eq!(path[1].edge_kind, Some("normal"));
        assert_eq!(path[2].edge_kind, Some("normal"));
    }

    /// A diamond lattice (two packages per layer, each depending on
    /// both packages of the next layer) has `2^(layers - 2)` shortest
    /// paths from the top to the bottom.  Reconstruction must stop at
    /// the cap and say so, instead of materializing every path.
    fn lattice_graph(layers: usize) -> PackageGraph {
        let mut packages = Vec::new();
        for layer in 0..layers {
            for side in ["a", "b"] {
                let name = format!("{side}{layer}");
                let next = (layer + 1 < layers)
                    .then(|| [format!("a{}", layer + 1), format!("b{}", layer + 1)]);
                let dep_names: Vec<(&str, DependencyKind)> = next
                    .iter()
                    .flatten()
                    .map(|n| (n.as_str(), DependencyKind::Normal))
                    .collect();
                let mut pkg = make_pkg(&name, "0.1.0", &dep_names);
                if next.is_some() {
                    let base = (layer + 1) * 2;
                    pkg.deps = [base, base + 1]
                        .map(|index| DependencyEdge {
                            index,
                            kind: DependencyKind::Normal,
                            condition: None,
                            ignore_interface_standard: false,
                            targets: BTreeSet::new(),
                        })
                        .to_vec();
                }
                packages.push(pkg);
            }
        }
        PackageGraph {
            root_manifest_path: PathBuf::from("/abs/cabin.toml"),
            root_dir: PathBuf::from("/abs"),
            is_workspace_root: true,
            root_package: None,
            root_settings: cabin_workspace::RootSettings::default(),
            primary_packages: vec![0],
            default_members: Vec::new(),
            excluded_members: Vec::new(),
            packages,
        }
    }

    #[test]
    fn explain_package_caps_the_shortest_paths_per_root() {
        // 5 layers: 8 paths, under the cap - all listed, no flag.
        let exp = explain_package(&lattice_graph(5), &[0], "a4", None, None, None).unwrap();
        assert_eq!(exp.paths.len(), 8);
        assert!(!exp.paths_truncated);
        assert!(
            !serde_json::to_string(&exp)
                .unwrap()
                .contains("paths_truncated")
        );

        // 12 layers: 1024 paths - capped, flagged, still shortest.
        let exp = explain_package(&lattice_graph(12), &[0], "a11", None, None, None).unwrap();
        assert_eq!(exp.paths.len(), MAX_PATHS_PER_ROOT);
        assert!(exp.paths.iter().all(|p| p.len() == 12));
        assert!(exp.paths_truncated);
        assert!(
            serde_json::to_string(&exp)
                .unwrap()
                .contains("\"paths_truncated\":true")
        );
        let human = render_explanation_human(&Explanation::Package(exp));
        assert!(human.contains("more shortest paths exist"), "{human}");
    }

    #[test]
    fn parallel_edges_reconstruct_one_path() {
        let mut graph = three_pkg_graph();
        let dev_edge = DependencyEdge {
            kind: DependencyKind::Dev,
            ..graph.packages[0].deps[0].clone()
        };
        graph.packages[0].deps.push(dev_edge);
        let (paths, truncated) = shortest_paths_to(&graph, 0, 2, None);
        assert_eq!(paths, vec![vec![(0, false), (1, false), (2, false)]]);
        assert!(!truncated);
    }

    #[test]
    fn explain_package_marks_selected_root() {
        let graph = three_pkg_graph();
        let exp = explain_package(&graph, &[0], "app", None, None, None).unwrap();
        assert!(exp.is_selected_root);
        assert_eq!(exp.paths.len(), 1);
        assert_eq!(exp.paths[0].len(), 1);
    }

    #[test]
    fn explain_package_returns_actionable_error_for_unknown_name() {
        let graph = three_pkg_graph();
        let err = explain_package(&graph, &[0], "missing", None, None, None).unwrap_err();
        match err {
            ExplainError::PackageNotFound { name, candidates } => {
                assert_eq!(name, "missing");
                assert!(candidates.contains(&"app".to_owned()));
                assert!(candidates.contains(&"lib".to_owned()));
            }
            other => panic!("expected PackageNotFound, got {other:?}"),
        }
    }

    #[test]
    fn explain_target_returns_owning_package_and_kind_flags() {
        let mut graph = three_pkg_graph();
        // app and lib are members. Their transitive dependency util is
        // loaded first but outside the workspace.
        graph.packages.reverse();
        graph.packages[1].deps[0].index = 0;
        graph.is_workspace_root = true;
        graph.root_package = Some(2);
        graph.primary_packages = vec![2, 1];
        let target = cabin_core::Target {
            name: cabin_core::TargetName::new("util").unwrap(),
            kind: cabin_core::TargetKind::Library,
            sources: vec![
                Utf8PathBuf::from("src/util.c"),
                Utf8PathBuf::from("src/util.cc"),
            ],
            include_dirs: Vec::new(),
            defines: Vec::new(),
            deps: Vec::new(),
            required_features: Vec::new(),
            language: cabin_core::LanguageStandardSettings::default(),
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
        };
        let mut test = target.clone();
        test.kind = cabin_core::TargetKind::Test;
        test.sources = vec![Utf8PathBuf::from("tests/check.c")];
        test.deps = vec!["util:util".into(), "helper".into()];
        test.required_features = vec!["simd".to_owned(), "checks".to_owned()];
        let mut helper = target.clone();
        helper.name = cabin_core::TargetName::new("helper").unwrap();
        let lib = &mut graph.packages[1].package;
        for feature in &test.required_features {
            lib.features.features.insert(feature.clone(), Vec::new());
        }
        lib.targets.extend([helper, test]);
        graph.packages[2].package.targets.push(target.clone());
        graph.packages[0].package.targets.push(target);

        assert_matches!(
            explain_target(&graph, &[2, 1], "util"),
            Err(ExplainError::AmbiguousTargetName { name, owners })
                if name == "util" && owners == ["app", "lib"]
        );
        assert_matches!(
            explain_target(&graph, &[], "util"),
            Err(ExplainError::AmbiguousTargetName { name, owners })
                if name == "util" && owners == ["util", "lib", "app"]
        );
        let selected = explain_target(&graph, &[1], "util").unwrap();
        assert_eq!(selected.package, "lib");
        assert_eq!(selected.target, "util");
        assert_eq!(selected.target_kind, "test");
        assert_eq!(selected.languages, ["c"]);
        assert_eq!(selected.deps, ["util:util", "helper"]);
        assert_eq!(selected.required_features, ["simd", "checks"]);
        assert!(selected.is_buildable && selected.is_test && selected.is_dev_only);

        let exp = explain_target(&graph, &[0], "util").unwrap();
        assert_eq!(exp.package, "util");
        assert!(exp.deps.is_empty());
        assert!(exp.required_features.is_empty());
        assert_eq!(exp.target, "util");
        assert_eq!(exp.target_kind, "library");
        assert_eq!(exp.languages, vec!["c".to_owned(), "cxx".to_owned()]);
        assert!(exp.is_buildable);
        assert!(!exp.is_test);
        assert!(!exp.is_dev_only);
    }

    #[test]
    fn explain_target_unknown_lists_available_candidates() {
        let mut graph = three_pkg_graph();
        let lib_target = cabin_core::Target {
            name: cabin_core::TargetName::new("lib_lib").unwrap(),
            kind: cabin_core::TargetKind::Library,
            sources: vec![Utf8PathBuf::from("src/lib.cc")],
            include_dirs: Vec::new(),
            defines: Vec::new(),
            deps: Vec::new(),
            required_features: Vec::new(),
            language: cabin_core::LanguageStandardSettings::default(),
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
        };
        graph.packages[1].package.targets.push(lib_target);
        let err = explain_target(&graph, &[1], "missing").unwrap_err();
        match err {
            ExplainError::TargetNotFound { name, candidates } => {
                assert_eq!(name, "missing");
                assert_eq!(candidates, vec!["lib_lib".to_owned()]);
            }
            other => panic!("expected TargetNotFound, got {other:?}"),
        }
    }

    #[test]
    fn explain_feature_invalid_query_form_is_rejected() {
        let graph = three_pkg_graph();
        let err = explain_feature(&graph, None, "noseparator").unwrap_err();
        assert_matches!(err, ExplainError::InvalidFeatureQuery { .. });
    }

    #[test]
    fn explain_feature_resolves_scoped_package_queries() {
        let mut graph = three_pkg_graph();
        let mut scoped = make_pkg("fmtlib/fmt", "1.0.0", &[]);
        scoped.package.features.features = [("json".to_owned(), Vec::new())].into_iter().collect();
        graph.packages.push(scoped);
        let exp = explain_feature(&graph, None, "fmtlib/fmt/json").unwrap();
        assert_eq!(exp.package, "fmtlib/fmt");
        assert_eq!(exp.feature, "json");
    }
}
