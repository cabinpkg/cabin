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
