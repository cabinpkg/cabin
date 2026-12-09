# Verified standard requirements

`src/standard_compatibility.rs` composes language-standard requirements: each
`Requirement<S>` denotes the set of consumer levels it accepts, and requirements met along
public dependency edges are joined.  Verus proves, for every input, what the operations every
caller relies on mean.  `cargo verify` checks the proofs; `../VERIFICATION.md` says how it runs,
what CI gates on it, and what the proofs rest on beyond this document.

## What is proved

`Requirement::accepts(level)` is the specification: `Unconstrained` accepts every level,
`Min(m)` the levels at or above `m`, `Bounded` the levels from its minimum through its
maximum, and `Forbidden` none.

| Production code | Proved | Stated as |
|---|---|---|
| `Requirement::join` | The result accepts a level exactly when both operands do: the join is the intersection.  It is `Forbidden` exactly when it is not `Unconstrained` and no level is accepted by both; the first half matters only for a level type with no values, where `Unconstrained` joined with itself stays `Unconstrained`.  Its `unreachable!` arm is never reached. | its `ensures` |
| `Requirement::satisfied_by` | It returns whether the requirement accepts the level. | its `ensures` |
| `Requirement::join_all` | The result accepts a level exactly when every requirement given does; with none given it accepts every level. | its `ensures` |
| `Requirement::sat` | It returns the given levels the requirement accepts, in their order. | its `ensures` |
| `BoundedRange::new`, `min`, `max` | A range exists exactly when its minimum is at or below its maximum, and it keeps the endpoints it was given. | their `ensures` |
| `accepts` itself | A level between two accepted levels is accepted. | `lemma_accepts_is_convex` |
| `language_compatible` | For one language, it returns whether a consumer that compiles it has its level accepted by the dependency's requirement; a consumer that does not compile it imposes nothing. | its `ensures` |
| `edge_compatible` | It conjoins `language_compatible` over C and C++, so it returns `edge_accepts(consumer, dependency)`. | its `ensures` |
| `edge_accepts` | A consumer accepted by a stricter dependency requirement is accepted by every weaker one. | `lemma_edge_accepts_is_antitone` |

The contracts hold for every level type that meets the hypothesis `vstd::laws_cmp::obeys_cmp`:
its `==`, `<` and `cmp` return what their Verus specifications say, and those specifications
describe one total order.  `lemma_a_lawful_chain_exists` shows the hypothesis has a model on
which a requirement accepts some levels and refuses others.

That the join is an intersection is what callers build on: on the accepted levels it is
associative, commutative and idempotent, `Unconstrained` is its identity, `Forbidden` absorbs,
joining more requirements only removes accepted levels, and a requirement is at least as strict
as a join exactly when it is at least as strict as both operands.  These follow from the contract
by set reasoning and are not separate theorems.

## What is not proved

- That two joins which accept the same levels are the same value.  `Min(m)` and a `Bounded`
  range reaching the top of the chain accept the same levels of today's chain and stay
  distinct; the exhaustive tests in the module pin the shape laws on `CStandard` and
  `CxxStandard`.
- `Requirement::from_declared`, which takes a declared range as non-empty on
  `StandardRequirement`'s word: its fields are private and its constructors refuse an empty one.
- The decision table `req_of` (which requirement a target's declarations impose): it is a
  definition, and its tests state each row.
- That every resolved edge is checked: `cabin-build`'s check after resolution applies
  `satisfied_by` per language to each edge of the resolved target graph.  The resolver filters
  nothing: it uses `edge_compatible` only to prefer versions whose advertised requirement suits
  the workspace.
- Composition over the target graph: `cabin-workspace` proves it
  (`../cabin-workspace/VERIFICATION.md`).

## What is assumed

`CStandard` and `CxxStandard` use the derived `PartialEq`, `Eq`, `PartialOrd` and `Ord`, which
order the variants by declaration (the Rust Reference's rule for `derive` on a fieldless enum).
Verus does not read a derived `PartialOrd` or `Ord` impl, so it could take a specification for
one only as an assumption.  None is given, and Verus neither proves nor refutes `obeys_cmp` for
these two types.  Every contract above is therefore proved for any lawful order and applies to
`CStandard` and `CxxStandard` by this assumption.  The module's exhaustive tests check `join`
against the intersection on the two concrete chains.  This crate has no `trusted` module.

## Identifiers

Comments in this module and in the crates built on it cite the definitions and laws of the
compatibility rules by identifier.  This table says where each lives and what establishes it;
`docs/language-standards.md` describes the behavior for users.

| Identifier | What it names | Where | Established by |
|---|---|---|---|
| D2 | The levels of a language, in order of publication | `CStandard`, `CxxStandard` | the enums' declaration order |
| D3 | A requirement and the consumer levels it accepts | `Requirement`, `Requirement::accepts` | definition |
| D4 | Joining requirements intersects what they accept; on a chain that has a level, an empty intersection is `Forbidden` | `Requirement::join` | Verus: the intersection and the `Forbidden` case, both in its `ensures` |
| D5 | The targets a target reaches over public dependency edges | `cabin_workspace::standards::reaches` | definition |
| D6 | A target's resolved attributes: kind, implementation levels, interface declarations | `DependencyAttributes`, `dependency_attributes` | tests |
| D7 | A consumer's compiled languages and levels | `ConsumerStandards` | definition |
| D9 | The requirement a target's own declarations impose, rows 1 to 6 | `req_of_c`, `req_of_cxx` | tests `d9_row_*` |
| D10 | A target's effective requirement: its own joined with those of its public dependencies | `cabin_workspace::standards::compose`, which `effective_requirements` calls | Verus for `compose` (T1); tests for `effective_requirements`, which builds the graph, picks each own requirement and maps the results back |
| D11, D12 | Whether a level satisfies a requirement, and the levels that do | `Requirement::satisfied_by`, `Requirement::sat` | Verus: their `ensures` |
| D13 | An edge is compatible when the consumer's level satisfies the dependency's effective requirement in every language the consumer compiles | `edge_compatible` | Verus: the `ensures` of `language_compatible`, which it composes for C and C++ |
| D14 | A package version is viable when every edge resolving to it is compatible | no production function: `cabin-build`'s check after resolution reports each incompatible edge of the resolved graph, and the resolver only ranks candidates with `edge_compatible` | that check's tests; the worked examples state viability as a test helper |
| L1 | Strictness, the reverse inclusion of accepted levels, is a preorder with `Unconstrained` least and `Forbidden` greatest, and is not total: two ranges can be incomparable.  Requirements of different shapes can accept the same levels | no production function compares strictness or picks one shape of several that accept the same levels | the definition of `accepts` for the preorder and its ends; a test on the C++ chain for the incomparable ranges.  Which shapes accept the same levels is not characterized: production decides with `satisfied_by` alone |
| L2 | The join is associative, commutative and idempotent, `Unconstrained` is its identity, `Forbidden` absorbs, a joined range is never empty, and the join is the least requirement at least as strict as both operands | `Requirement::join` | L4 for the accepted levels, the least upper bound among them, by set reasoning and not as a separate theorem; D4 for the range, which is not `Forbidden` and so accepts a level; for the shapes, a test over every triple of both chains |
| L3, L5 | Strictness is the reverse inclusion of accepted levels (L3), so a level a stricter requirement accepts, every weaker one accepts (L5) | no production function compares strictness; `lemma_edge_accepts_is_antitone` and `cabin_workspace`'s `lemma_reached_accept_shrinks` take the inclusion as their hypothesis | definition; for an edge, Verus: `lemma_edge_accepts_is_antitone` |
| L4 | The join accepts exactly the levels both operands accept | `Requirement::join` | Verus: its `ensures` |
| L6 | Accepted levels are convex, and upward closed unless a range stops below the top of the chain | `Requirement::accepts` | Verus: `lemma_accepts_is_convex` for convexity; tests for both |
| L7 | Joining more requirements, or stricter ones, accepts no more levels | `Requirement::join`, `Requirement::join_all`, `cabin_workspace::standards::compose` | over a target graph, Verus: `lemma_reached_accept_shrinks` (T2); for any number of operands, Verus: `join_all`'s `ensures` (two operands: L4) |
| T1 | The effective requirement accepts a level exactly when the own requirement of every publicly reachable target does, whatever order they are composed in | `cabin_workspace::standards::compose` | Verus: its `ensures`, for the levels accepted.  That the value does not depend on the order either, a `Min` or a `Bounded` range of the same levels, rests on L2's shape laws, which are tested and not machine-checked |
| T2, C1, C2 | With every public edge kept and no own requirement loosened, no consumer level is newly accepted: adding an edge (C1), or a declaration where none imposed anything (C2), never admits one | the closed form of T1 | Verus: `lemma_reached_accept_shrinks` |
| T3 | Satisfaction, edge compatibility and viability can be decided | `Requirement::satisfied_by`, `edge_compatible` | they are Rust functions that return a `bool`, and Verus proves that they return what their specifications say; viability is the conjunction of the second over a version's edges, which no production function computes.  No bound on their running time is stated |
| T4 | If the headers of every publicly reachable target compile at each level that target's own requirement accepts, then at a level the effective requirement accepts, the headers of every publicly reachable target compile | `cabin_workspace::standards::compose` | Verus for the half Cabin owns, `compose`'s `ensures` (T1) read from left to right: such a level is accepted by the own requirement of every publicly reachable target.  That each target's headers then compile is the hypothesis, which the compiler and each author's declaration answer for |
| C3 | With the consumers, their levels and the edges that resolve to a version unchanged, a change that keeps every public edge and loosens no own requirement can lose the version's viability and never gain it | `edge_compatible`, per edge | Verus: T2, and `lemma_edge_accepts_is_antitone` for one edge; viability is the conjunction over a version's edges, which no production function computes, so the step over every edge is not machine-checked |
| Examples 1 to 5 | Worked examples | tests `worked_example_*` | tests |
| Example 6 | A bounded interface, and a join with an empty intersection | `Requirement::bounded`, `Requirement::join` | tests `satisfaction_is_convex_and_upward_closure_fails_only_below_the_top` and `strictness_is_a_partial_order_with_incomparable_ranges`; Verus (D4) for every empty intersection on a chain that has a level.  An empty declared range cannot be built: `StandardRequirement` refuses one |

Two rows of D9 impose a requirement without a declaration, so a declaration there replaces one
and C2 does not apply: a header-only target's inferred minimum (row 3), and `Forbidden` toward C
for a target that neither declares a C interface nor implements C (row 6).  Declaring an interface
standard on such a target can admit levels, which is what the field is for.
