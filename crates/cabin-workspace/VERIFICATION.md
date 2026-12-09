# Verified dependency order and standard composition

`src/topo.rs` is the one topological sort behind the package load order, the order language
standards are composed in, and the planner's target order.  `src/standards.rs` composes each
target's language-standard requirement with those of the targets it reaches over public
dependencies.  Verus proves, for every input, what both return.  `cargo verify` checks the
proofs; `../VERIFICATION.md` says how it runs, what CI gates on it, and what the proofs rest on
beyond this document.

## What is proved

A graph is a `&[Vec<usize>]`: `graph[node]` lists the successors of `node`.

| Production code | Proved | Stated as |
|---|---|---|
| `topological_order` | `Ok(order)` holds every node exactly once, each after all of its successors.  `Err(cycle)` is a cycle of the graph: every node has an edge to the next, the last has one to the first, and no node occurs twice.  The function returns, and indexes nothing out of bounds. | its `ensures` |
| the two answers | A graph that has such an order has no closed walk, so the function returns an order for exactly the graphs without a cycle. | `lemma_ordered_is_acyclic` |
| `standards::compose` | For every node and level: the composed requirement accepts the level exactly when the own requirement of every node reachable from that node, itself included, accepts it.  Requirements come back only for a graph without a cycle; otherwise `Err(cycle)` is a cycle of the graph. | its `ensures` |
| that closed form | Keeping every edge and loosening no own requirement, a level it accepts afterwards it accepted before: a new dependency edge or a new declaration never admits a consumer level. | `lemma_reached_accept_shrinks` |

`compose`'s contract is the closed form of the composition, which no visiting order enters:
the result is the same set of accepted levels whichever order the sort returns.  It holds for
every level type that meets the comparison hypothesis of `cabin-core/VERIFICATION.md`, which
Verus does not check for `CStandard` and `CxxStandard`.

## What the callers owe

`topological_order` and `compose` require every listed successor to name a node (`in_bounds`),
and `compose` one own requirement per node.  Their callers are not verified code, so Verus does
not check that they meet this; a successor out of range panics on Rust's bounds check.

| Caller | Nodes and edges |
|---|---|
| `loader::topo::topo_sort` | packages and their dependency edges |
| `standards::effective_requirements` | targets and their public dependency edges, with `Unconstrained` as the own requirement of a target without an interface |
| `cabin_build`'s `topo_sort_targets` | reachable targets and their resolved dependency edges |

`effective_requirements` panics when `compose` reports a cycle.  Its one caller, `cabin_build`'s
compatibility check, runs after `topo_sort_targets` has returned an order for a set of targets
that holds them, over all their dependency edges, the public ones among them.

Each builds the index graph from its own types and maps the answer back.  That the graph it
builds has the edges of its data is not proved; the loader's and the planner's tests check
that a dependency cycle is reported as one, and the tests in `standards.rs` check composed
requirements on concrete target graphs.

## What is not proved

- Which order is returned when several are valid.  It is the order a depth-first walk from
  node 0 upwards finishes nodes in, following successors as listed; the tests in `topo.rs`
  pin it, and which cycle is reported.
- Stack use: the walk recurses as deep as the longest chain of edges.
- Which contributor `compose` records for each bound, and the provenance chains
  `provenance_c` and `provenance_cxx` build from those records.  Tests in `standards.rs` pin
  them.
- The shape of a composed requirement beyond the levels it accepts
  (`cabin-core/VERIFICATION.md`).

This crate has no `trusted` module.
