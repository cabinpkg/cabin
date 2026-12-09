# Verified dependency order

`src/topo.rs` is the one topological sort behind the package load order, the order language
standards are composed in, and the planner's target order.  Verus proves, for every graph,
what it returns.  `cargo verify` checks the proofs; `../VERIFICATION.md` says how it runs, what
CI gates on it, and what the proofs rest on beyond this document.

## What is proved

A graph is a `&[Vec<usize>]`: `graph[node]` lists the successors of `node`.

| Production code | Proved | Stated as |
|---|---|---|
| `topological_order` | `Ok(order)` holds every node exactly once, each after all of its successors.  `Err(cycle)` is a cycle of the graph: every node has an edge to the next, the last has one to the first, and no node occurs twice.  The function returns, and indexes nothing out of bounds. | its `ensures` |
| the two answers | A graph that has such an order has no closed walk, so the function returns an order for exactly the graphs without a cycle. | `lemma_ordered_is_acyclic` |

## What the callers owe

`topological_order` requires every listed successor to name a node (`in_bounds`).  Its three
callers are not verified code, so Verus does not check that they meet it; a successor out of
range panics on Rust's bounds check.

| Caller | Nodes and edges |
|---|---|
| `loader::topo::topo_sort` | packages and their dependency edges |
| `standards::topo_order` | targets and their public dependency edges |
| `cabin_build`'s `topo_sort_targets` | reachable targets and their resolved dependency edges |

Each builds the index graph from its own types and maps the answer back.  That the graph it
builds has the edges of its data is not proved; the loader's and the planner's tests check
that a dependency cycle is reported as one.

## What is not proved

- Which order is returned when several are valid.  It is the order a depth-first walk from
  node 0 upwards finishes nodes in, following successors as listed; the tests in `topo.rs`
  pin it, and which cycle is reported.
- Stack use: the walk recurses as deep as the longest chain of edges.

This crate has no `trusted` module.
