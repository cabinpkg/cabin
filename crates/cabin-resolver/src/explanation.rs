//! Convert `PubGrub`'s `NoSolution` derivation tree into a
//! Cabin-owned [`ResolveError::Conflict`].
//!
//! `PubGrub` reports unsolvable inputs as a `DerivationTree` plus
//! a default reporter that renders human-readable prose.  Cabin
//! normalizes both sides of that output so the rendered
//! diagnostic is deterministic and Cabin's stable
//! [`ResolveError`] surface does not leak `PubGrub` types to
//! callers.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use cabin_index::PackageIndex;
use pubgrub::{DefaultStringReporter, DerivationTree, External, Ranges, Reporter};
use semver::Version;

use crate::error::ResolveError;
use crate::input::ResolveInput;
use crate::provider::Node;

type Tree = DerivationTree<Node, Ranges<Version>, String>;

/// The largest derivation, counted as a tree, that is collapsed
/// before reporting.  `collapse_no_versions` unshares every shared
/// derivation (`Arc::make_mut`), so it costs the tree size, which a
/// deep conflict makes exponential in the graph it shares.  At this
/// limit collapsing takes tens of milliseconds and megabytes; above
/// it the explanation keeps its "no versions" lines, true but noisy.
const COLLAPSE_LIMIT: u64 = 100_000;

/// Build a [`ResolveError::Conflict`] from `PubGrub`'s
/// `NoSolution` derivation tree.
///
/// A tree within [`COLLAPSE_LIMIT`] is collapsed first, so unused
/// "no versions" branches stay out of the explanation and the
/// named package; a larger one is reported as it is.  The report
/// comes from [`DefaultStringReporter`], which follows shared
/// derivations, normalized so the message is byte-stable across
/// runs.  A conflict involving a locally supplied package ends with
/// a note naming its one version, which no requirement can move, and
/// one involving a package with unreadable versions with a note naming
/// them, whether or not one of them would have been a way out.  The
/// report shows several requirements of one package on another as the
/// range they share, so a last note gives each of them.
pub(crate) fn explain_no_solution(
    mut tree: Tree,
    input: &ResolveInput,
    index: &PackageIndex,
) -> ResolveError {
    // Collapsing widens an edge by versions that have no part in it.
    let mut shared = BTreeSet::new();
    collect_shared(&tree, input, index, &mut HashSet::new(), &mut shared);
    if tree_size(&tree, &mut HashMap::new()) <= COLLAPSE_LIMIT {
        tree.collapse_no_versions();
    }
    let mut nodes = BTreeSet::new();
    collect_nodes(&tree, &mut HashSet::new(), &mut nodes);
    let names: BTreeSet<_> = nodes
        .iter()
        .filter(|node| !matches!(node, Node::Root(_)))
        .map(|node| node.package_name())
        .collect();
    let mut detail = normalize_explanation(&DefaultStringReporter::report(&tree));
    let locals: Vec<String> = names
        .iter()
        .filter_map(|name| {
            let version = input.local_packages.get(name)?.versions.keys().next()?;
            Some(format!("{name} {version}"))
        })
        .collect();
    if !locals.is_empty() {
        detail += "\n\nnote: supplied locally (workspace member, path dependency, or `[patch]`), so no other version can be selected: ";
        detail += &locals.join(", ");
    }
    let unreadable: Vec<String> = names
        .iter()
        .filter_map(|name| index.package(name))
        .flat_map(|entry| {
            let versions = entry.unreadable.iter();
            versions.map(|(version, it)| format!("{} {version} ({})", entry.name, it.reason))
        })
        .collect();
    if !unreadable.is_empty() {
        detail += "\n\nnote: this Cabin cannot read the index entries of these versions, so none of them can be selected: ";
        detail += &unreadable.join(", ");
    }
    if !shared.is_empty() {
        detail += "\n\nnote: where a package states several requirements on another, one version has to satisfy all of them: ";
        detail += &Vec::from_iter(shared).join("; ");
    }
    ResolveError::Conflict {
        package: names
            .first()
            .copied()
            .unwrap_or(&input.root_name)
            .as_str()
            .to_owned(),
        detail,
    }
}

/// The node count of `tree` expanded as a tree, saturating, with
/// each shared derivation counted once per reference but walked
/// once.
fn tree_size(tree: &Tree, sizes: &mut HashMap<*const Tree, u64>) -> u64 {
    let DerivationTree::Derived(derived) = tree else {
        return 1;
    };
    [&derived.cause1, &derived.cause2]
        .into_iter()
        .fold(1, |total, cause| {
            let size = if let Some(&size) = sizes.get(&Arc::as_ptr(cause)) {
                size
            } else {
                let size = tree_size(cause, sizes);
                sizes.insert(Arc::as_ptr(cause), size);
                size
            };
            total.saturating_add(size)
        })
}

/// The requirements that one package places on another where they differ:
/// those of the root, or the normal and the build one of the newest
/// version that a cause of the conflict is about.  Walks each shared
/// derivation once.
///
/// Verus has no model of the tree or of index metadata;
/// `a_package_whose_two_kinds_disagree_is_named_with_both` and
/// `the_requirements_of_the_root_are_named_one_by_one` cover it.
fn collect_shared(
    tree: &Tree,
    input: &ResolveInput,
    index: &PackageIndex,
    walked: &mut HashSet<*const Tree>,
    shared: &mut BTreeSet<String>,
) {
    let (parent, versions, dep) = match tree {
        DerivationTree::External(External::FromDependencyOf(parent, versions, dep, _)) => {
            (parent, versions, dep.package_name())
        }
        DerivationTree::External(_) => return,
        DerivationTree::Derived(derived) => {
            for cause in [&derived.cause1, &derived.cause2] {
                if walked.insert(Arc::as_ptr(cause)) {
                    collect_shared(cause, input, index, walked, shared);
                }
            }
            return;
        }
    };
    let name = parent.package_name();
    let local = input.local_packages.get(name);
    // Between local packages, one of the two can be a path, which requires
    // no version.
    if local.is_some() && input.local_packages.contains_key(dep) {
        return;
    }
    let stated = if matches!(parent, Node::Root(_)) {
        let reqs = input.root_dependencies.get(dep);
        reqs.map(|reqs| (name.to_string(), reqs.iter().collect::<Vec<_>>()))
    } else {
        let entry = local.or_else(|| index.package(name));
        let newest_first = entry
            .into_iter()
            .flat_map(|entry| entry.versions.iter().rev());
        let mut in_range = newest_first.filter(|(version, _)| versions.contains(version));
        in_range.find_map(|(version, meta)| {
            let by_feature = matches!(parent, Node::Feature(..));
            let declared = meta.resolved_dependencies(|_, it| by_feature || !it.optional);
            let [normal, build] = declared.get(dep)?.as_slice() else {
                return None;
            };
            let differ = normal.req != build.req;
            differ.then(|| (format!("{name} {version}"), vec![&normal.req, &build.req]))
        })
    };
    if let Some((parent, reqs)) = stated
        && reqs.len() > 1
    {
        let reqs: Vec<String> = reqs.into_iter().map(ToString::to_string).collect();
        shared.insert(format!("{parent} requires {dep} {}", reqs.join(" and ")));
    }
}

/// Every node the derivation graph mentions, walking each shared
/// derivation once (`DerivationTree::packages` revisits them).  The
/// conflict's representative package is the alphabetically-first
/// non-root one, falling back to the root when only the root appears.
fn collect_nodes<'a>(
    tree: &'a Tree,
    walked: &mut HashSet<*const Tree>,
    nodes: &mut BTreeSet<&'a Node>,
) {
    match tree {
        DerivationTree::External(External::FromDependencyOf(p, _, p2, _)) => {
            nodes.extend([p, p2]);
        }
        DerivationTree::External(
            External::NoVersions(p, _) | External::NotRoot(p, _) | External::Custom(p, _, _),
        ) => {
            nodes.insert(p);
        }
        DerivationTree::Derived(derived) => {
            nodes.extend(derived.terms.keys());
            for cause in [&derived.cause1, &derived.cause2] {
                if walked.insert(Arc::as_ptr(cause)) {
                    collect_nodes(cause, walked, nodes);
                }
            }
        }
    }
}

/// Normalize `PubGrub`'s reporter output for deterministic
/// inclusion in error messages: trim trailing whitespace per
/// line and at the end, leave line breaks intact otherwise.
fn normalize_explanation(detail: &str) -> String {
    detail
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .trim_end()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pubgrub::{Derived, Map};

    /// A shared derivation counts at every reference to it, since
    /// collapsing copies it for each, and a size that no `u64` holds is
    /// still above the limit.
    #[test]
    fn a_shared_derivation_counts_at_every_reference() {
        let derived = |cause1: &Arc<Tree>, cause2: &Arc<Tree>| {
            Arc::new(DerivationTree::Derived(Derived {
                terms: Map::default(),
                shared_id: None,
                cause1: Arc::clone(cause1),
                cause2: Arc::clone(cause2),
            }))
        };
        let size = |tree: &Tree| tree_size(tree, &mut HashMap::new());
        let root = Node::Root(cabin_core::PackageName::new("app").unwrap());
        let leaf = Arc::new(DerivationTree::External(External::NotRoot(
            root,
            Version::new(0, 1, 0),
        )));
        let mut tree = Arc::clone(&leaf);
        for _ in 0..3 {
            tree = derived(&tree, &tree);
        }
        // Eight leaves and what joins them.
        assert_eq!(size(&tree), 15);
        for _ in 0..100 {
            tree = derived(&tree, &tree);
        }
        assert!(size(&derived(&tree, &leaf)) > COLLAPSE_LIMIT);
    }

    #[test]
    fn an_explanation_loses_only_trailing_whitespace() {
        assert_eq!(
            normalize_explanation("a \t\n\n  b\n    c  \n \n"),
            "a\n\n  b\n    c"
        );
    }
}
