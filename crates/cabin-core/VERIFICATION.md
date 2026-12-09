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
| `Requirement::join` | The result accepts a level exactly when both operands do: the join is the intersection.  Its `unreachable!` arm is never reached. | its `ensures` |
| `Requirement::satisfied_by` | It returns whether the requirement accepts the level. | its `ensures` |
| `BoundedRange::new`, `min`, `max` | A range exists exactly when its minimum is at or below its maximum, and it keeps the endpoints it was given. | their `ensures` |
| `accepts` itself | A level between two accepted levels is accepted. | `lemma_accepts_is_convex` |

The contracts hold for every level type that meets the hypothesis `vstd::laws_cmp::obeys_cmp`:
its `==`, `<` and `cmp` return what their Verus specifications say, and those specifications
describe one total order.  `lemma_a_lawful_chain_exists` shows the hypothesis has a model on
which a requirement accepts some levels and refuses others.

That the join is an intersection is what callers build on: on the accepted levels it is
associative, commutative and idempotent, `Unconstrained` is its identity, `Forbidden` absorbs,
and joining more requirements only removes accepted levels.  These follow from the contract by
set reasoning and are not separate theorems.

## What is not proved

- That two joins which accept the same levels are the same value.  `Min(m)` and a `Bounded`
  range reaching the top of the chain accept the same levels of today's chain and stay
  distinct; the exhaustive tests in the module pin the shape laws on `CStandard` and
  `CxxStandard`.
- `Requirement::join_all` and `Requirement::sat`, which fold and filter with iterators.
- The decision table `req_of` (which requirement a target's declarations impose) and
  `edge_compatible`: they are definitions, and their tests state each row.
- Composition over the target graph: `cabin-workspace` proves it
  (`../cabin-workspace/VERIFICATION.md`).

## What is assumed

`CStandard` and `CxxStandard` derive `PartialEq`, `Eq`, `PartialOrd` and `Ord`.  Verus gives
derived comparisons no specification, so it can neither state nor check that these two types
meet the hypothesis: the contracts are proved for every type that does.  What `rustc`
guarantees is the behavior of the derived operators themselves: they agree with one another
and order the variants as declared.  The module's exhaustive tests check `join` against the
intersection on the two concrete chains.  This crate has no `trusted` module.

## Identifiers

Comments in this module and in the crates built on it cite the definitions and laws of the
compatibility rules by identifier.  This table says where each lives and what establishes it;
`docs/language-standards.md` describes the behavior for users.

| Identifier | What it names | Where | Established by |
|---|---|---|---|
| D2 | The levels of a language, in order of publication | `CStandard`, `CxxStandard` | the enums' declaration order |
| D3 | A requirement and the consumer levels it accepts | `Requirement`, `Requirement::accepts` | definition |
| D4 | Joining requirements intersects what they accept; an empty intersection is `Forbidden` | `Requirement::join` | Verus (L4) for the intersection; the test `join_is_intersection_of_satisfaction_sets` for the `Forbidden` shape |
| D5 | The targets a target reaches over public dependency edges | `cabin_workspace::standards::reaches` | definition |
| D6 | A target's resolved attributes: kind, implementation levels, interface declarations | `DependencyAttributes`, `dependency_attributes` | tests |
| D7 | A consumer's compiled languages and levels | `ConsumerStandards` | definition |
| D9 | The requirement a target's own declarations impose, rows 1 to 6 | `req_of_c`, `req_of_cxx` | tests `d9_row_*` |
| D10 | A target's effective requirement: its own joined with those of its public dependencies | `cabin_workspace::standards::effective_requirements` | Verus (T1) |
| D11, D12 | Whether a level satisfies a requirement, and the levels that do | `Requirement::satisfied_by`, `Requirement::sat` | Verus for `satisfied_by` |
| D13 | An edge is compatible when the consumer's level satisfies the dependency's effective requirement in every language the consumer compiles | `edge_compatible` | tests |
| D14 | A package version is viable when every edge resolving to it is compatible | `version_viable` | tests |
| L1 | Strictness, the reverse inclusion of accepted levels, is not total: two ranges can be incomparable | no production function compares strictness | test on the C++ chain |
| L2 | The join is associative, commutative and idempotent, `Unconstrained` is its identity, and `Forbidden` absorbs | `Requirement::join` | L4 for the accepted levels; for the shapes, a test over every triple of both chains |
| L4 | The join accepts exactly the levels both operands accept | `Requirement::join` | Verus: its `ensures` |
| L6 | Accepted levels are convex, and upward closed unless a range stops below the top of the chain | `Requirement::accepts` | Verus: `lemma_accepts_is_convex` for convexity; tests for both |
| T1 | The effective requirement accepts a level exactly when the own requirement of every publicly reachable target does, whatever order they are composed in | `cabin_workspace::standards::compose` | Verus: its `ensures` |
| T2, C1, C2 | With every public edge kept and no own requirement loosened, no consumer level is newly accepted: adding an edge (C1), or a declaration where none imposed anything (C2), never admits one | the closed form of T1 | Verus: `lemma_reached_accept_shrinks` |
| C3 | So such a change can lose a version's viability and never gain it | `version_viable` | follows from T2 through D13 and D14; not machine-checked |
| Examples 1 to 5 | Worked examples | tests `worked_example_*` | tests |

Two rows of D9 impose a requirement without a declaration, so a declaration there replaces one
and C2 does not apply: a header-only target's inferred minimum (row 3), and `Forbidden` toward C
for a target that neither declares a C interface nor implements C (row 6).  Declaring an interface
standard on such a target can admit levels, which is what the field is for.
