use crate::error::WorkspaceError;
use crate::graph::WorkspacePackage;
use crate::topo::topological_order;

/// Dependencies before dependents, visiting packages in their original
/// order so the output is deterministic for inputs that don't fully order
/// themselves.
pub(super) fn topo_sort(packages: &[WorkspacePackage]) -> Result<Vec<usize>, WorkspaceError> {
    let graph: Vec<Vec<usize>> = packages
        .iter()
        .map(|package| package.deps.iter().map(|edge| edge.index).collect())
        .collect();
    let order = topological_order(&graph).expect("each dependency edge names a package");
    order.map_err(|cycle| {
        let name = |index: &usize| packages[*index].package.name.as_str().to_owned();
        // The cycle closes on the package it starts from.
        WorkspaceError::PackageDependencyCycle(cycle.iter().chain(&cycle[..1]).map(name).collect())
    })
}
