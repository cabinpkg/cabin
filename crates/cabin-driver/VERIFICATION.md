# Verified output ownership

[Verus](https://github.com/verus-lang/verus) proves, for every input, three facts about the
code in this crate that decides which files a build writes.  The proofs are annotations on the
functions Cabin runs: there is no second implementation, model, or generated file.

```sh
cargo verify
```

## What is proved

A *product* is a file an action writes with Cabin's own flags.  `products.rs` holds the one
table of them, as `spec` functions: `edge_outputs` (the outputs of the action's Ninja edge, in
order), `depfile`, and `written_beside` (what the Ninja writer or a dyndep file adds: a
precompiled header's stub and GCC source, a module interface).  `products` is the three in that
order, and `all_products` is every action's, action by action.

Two paths are compared by `key`: the path's bytes, lowercase when the filesystem ignores letter
case, with every separator replaced by NUL.  `covers(a, b)` holds when key `a` is key `b`, or
`b` continues `a` after a separator: a file at `a` leaves no room for one at `b`.
`conflict(files, fold_case, i, j)` holds when `i` and `j` are different places in `files` and
the key of `files[i]` covers the key of `files[j]`.

| Production code | Proved | Stated as |
|---|---|---|
| `BuildAction::products` | It returns exactly `products(action)`, in order. | its `ensures` |
| `lower()`, through `edge` | The edge's outputs are exactly `edge_outputs(action)`, in order.  A depfile on the edge is `depfile(action)`.  A file standard output is captured to is one of the outputs. | `lowers` |
| `output_conflict` | It returns a pair exactly when one exists.  `None` means no `i`, `j` satisfy `conflict(all_products(actions), fold_case, i, j)`.  `Some` means its two paths are `files[i]` and `files[j]` for such a pair, and `nested` says whether their keys differ. | its `ensures`, `reports` |
| the three together | When `output_conflict` returns `None`, no output or depfile of any edge lowered from those actions is, or lies beneath, another output or depfile of the same or another edge. | `lemma_edges_write_apart` |

`cabin_build::validate_output_paths` refuses a build `output_conflict` finds a pair in, before
any Ninja file is written, and `cabin_build::gc::plan_products` is `BuildAction::products` for
each action.  So the files `cabin gc` may remove, the files the conflict check compares, and
the outputs Ninja is told about come from one table, and a build that passes the check lowers
to edges no two of which declare one file, and none of which declares a file where another
needs a directory.

The proofs hold for all inputs: they are not bounded and the three functions have no
preconditions.  Both answers of `output_conflict` are characterized, so a checker that always
refused or always accepted would not verify.  Verus also proves that the verified code indexes
in bounds, does not overflow, and that its loops terminate.

## What is not proved

- **The Ninja writer.**  `cabin-ninja` copies an edge's outputs and depfile into `build.ninja`
  and writes the stub and source of a precompiled header; its tests cover that.  It lowers some
  compiles with `clang_depfile` cleared, which `lemma_lowers_whatever_clang_depfile` shows
  leaves `lowers` true.
- **Commands.**  `lower()` picks the argument vector with unverified code and hands it to the
  verified `edge`, which only stores it.  Nothing is proved about flags, their order, quoting,
  or what a compiler does with them, nor that an edge names a depfile whenever its command
  writes one: `lowers` constrains a depfile that is there.
- **Files outside the table.**  Response files (`<output>+.rsp`, removed by Ninja), files user
  flags add (an MSVC `.pdb`), and the `.exp` beside an import library are not products.
- **The planner.**  The proofs take the actions as given.  They do not show that a plan has
  every action or dependency a build needs.
- **What a path names.**  Paths are compared as written.  The planner builds every product
  from one spelling of the build directory and normalized components, and under that
  obligation `covers` is "same file or an ancestor".  A symlink, `.`, `..`, a doubled
  separator, or a filesystem's own Unicode folding or normalization can make two spellings one
  file without the check seeing it.  A NUL in a path counts as a separator.

## What is assumed

Verus runs with `--no-cheating`: outside `src/trusted.rs`, an assumed specification, an
unchecked body, or an `assume` fails verification, and `trusted.rs` may not refer to the rest
of the crate.  It assumes that:

- the foreign types in action fields (camino's paths and four `cabin-core` types) are values
  the proofs learn nothing about except through the functions below, and
  `cabin_core::SourceLanguage` is the enum its source declares;
- `Utf8PathBuf::clone` returns the path it was given;
- `Utf8PathBuf`'s `==`, a path's bytes (lowercased or not), and `std::path::is_separator` are
  functions: one answer for one input.  The proofs never learn which answer, and nothing ties
  `==` to the bytes.  Of `LanguageStandard::language` they assume only that it returns;
- `<[u8] as Ord>::cmp` is lexicographic, as `std` documents.

The `std` calls in verified code (`Vec`, slices, `Option`) use `vstd`'s contracts, among them
`slice::sort_by` (a permutation, sorted by the comparator) and `slice::starts_with`.  Beyond
that the proofs rest on Verus, Z3, and `rustc` compiling the code as Verus read it.

## How the proofs stay attached

`cargo verify` runs Verus on this crate's sources, the same ones `cargo build` compiles; Verus
erases the `spec` and `proof` code and leaves the rest unchanged.  A change to a verified
function that breaks its contract fails `cargo verify`, with no file to regenerate.  The
command fetches the Verus release pinned in `crates/xtask-verify` (digest-checked, into
`target/verus/`), runs it on that release's own Rust toolchain, and fails if the download,
the `vstd` version, the toolchain, or any obligation does, or if this crate stops opting in
(`[package.metadata.verus]`).  `cargo ci` runs it on Rust changes, and so does the `verify` job
of `rust.yml`, which the required `build-and-test-required` check gates on.

What review must still catch: weakening an `ensures`, taking one of the functions in the table
out of verification (out of `verus!`, or marked external), calling a function that has a
`requires` from unverified code, and additions to `trusted.rs` all verify.  Treat them as
changes to the theorem.

Arguments after `cargo verify` go to Verus (`cargo verify --expand-errors`), so only a run
without arguments, which is what `cargo ci` and the `verify` job do, is the whole check.  To
move to a new Verus release, change `VERUS`, `TOOLCHAIN`, and the digests in
`crates/xtask-verify`, and the `vstd` requirement in the workspace manifest to the version that
release names.

## Why Verus

Verus and Aeneas were both tried on this crate's lowering and on the conflict check.

- **Verus** verifies the source `cargo` builds, on the Rust toolchain Cabin already pins, and
  ships a contract for `sort_by`.  One 30-40 MB download includes the solver.  Its cost is
  `vstd` as a dependency of this crate: the `verus!` macro has to expand in ordinary builds.
- **Aeneas with Lean** extracts a Lean model from compiled Rust.  Extraction stopped on
  `tracing::instrument` and on iterator closures in this crate, there is no model of `sort_by`,
  so the central step would have been a hand-written axiom, and CI would have to regenerate
  the model on a nightly toolchain to keep it from going stale.
- **Creusot** was ruled out before a trial: it needs `creusot-std` linked into the product,
  which is LGPL-2.1-or-later, and it has no prebuilt release.
