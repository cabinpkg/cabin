# Verified lowering and output ownership

Verus proves, for every input, three facts about the code in this crate that decides what a
build's Ninja edges declare and which files a build writes.  `cargo verify` checks them;
`../VERIFICATION.md` says how it runs, what CI gates on it, and what the proofs rest on beyond
this document.

## What is proved

A *product* is a file an action writes with Cabin's own flags.  `products.rs` holds the one
table of them, as `spec` functions: `edge_outputs` (the outputs of the action's Ninja edge, in
order), `depfile`, and `written_beside` (what the Ninja writer or a dyndep file adds: a
precompiled header's stub and GCC source, a module interface).  `products` is the three in that
order, and `all_products` is every action's, action by action.

An *edge* is what `lower()` returns for an action: a Ninja build statement before it is
written.  `lower.rs` holds one table for each field the Ninja writer reads other than the
command and the description, as `spec` functions of the action: `edge_kind` (the rule),
`edge_inputs` (a source, or the objects and libraries of an archive or a link, in the command's
order, duplicates kept), `edge_implicit_inputs` (a module map, a precompiled header read in its
binary form, the module tables of a collation's dependencies), `edge_stdout` (the report a
scanner prints), `edge_dyndep`, and, of the action and the dialect, `edge_depfile`.
`lowers(dialect, action, edge)` holds when each of those fields of `edge`, and its outputs,
equals its table.

Two paths are compared by `key`: the path's bytes, lowercase when the filesystem ignores letter
case, with every separator replaced by NUL.  `covers(a, b)` holds when key `a` is key `b`, or
`b` continues `a` after a separator: a file at `a` leaves no room for one at `b`.
`conflict(files, fold_case, i, j)` holds when `i` and `j` are different places in `files` and
the key of `files[i]` covers the key of `files[j]`.

| Production code | Proved | Stated as |
|---|---|---|
| `BuildAction::products` | It returns exactly `products(action)`, in order. | its `ensures` |
| `lower()`, through `edge` | Every field of the edge but its command and description is the one its table gives: nothing is missing, added, or reordered.  So the edge has the action's depfile, except an MSVC compile without Clang's depfile flags (`cl` reports through `/showIncludes`) and an MSVC assemble (`ml64` reports nothing), which have none; and it has a dyndep file exactly when a compile other than a scan belongs to a build of C++ modules. | `lowers` |
| `output_conflict` | It returns a pair exactly when one exists.  `None` means no `i`, `j` satisfy `conflict(all_products(actions), fold_case, i, j)`.  `Some` means its two paths are `files[i]` and `files[j]` for such a pair, and `nested` says whether their keys differ. | its `ensures`, `reports` |
| the three together | When `output_conflict` returns `None` for the planned actions, no output or depfile of any edge lowered from actions with the same products is, or lies beneath, another output or depfile of the same or another edge. | `lemma_edges_write_apart` |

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

- **The Ninja writer.**  `cabin-ninja` copies an edge's fields into `build.ninja`, adds what
  is its own (the toolchain stamp every edge depends on, the wrappers around some commands,
  response files), and writes the stub and source of a precompiled header; its tests cover
  that.  It lowers some compiles with `clang_depfile` cleared, which
  `lemma_products_whatever_clang_depfile` shows leaves their products the planned ones, as
  `lemma_edges_write_apart` asks.
- **Commands.**  `lower()` picks the argument vector with unverified code and hands it to the
  verified `edge`, which only stores it.  Nothing is proved about flags, their order, quoting,
  or what a compiler does with them, so nothing ties an edge's fields to its command: that the
  command reads the inputs, writes the outputs and the depfile, or prints the report the edge
  says it does.
- **What a command reads.**  The tables are what an edge declares, not everything its command
  reads.  Headers, a precompiled header's among them, are left to the depfile or
  `/showIncludes`, and nothing here shows that every file a command reads which another edge
  writes is declared.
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

`src/trusted.rs` is the crate's `trusted` module, and it may not refer to the rest of the
crate.  It assumes that:

- the foreign types in action fields (camino's paths and four `cabin-core` types) are values
  the proofs learn nothing about except through the functions below, and
  `cabin_core::SourceLanguage` is the enum its source declares;
- `Utf8PathBuf::clone` returns the path it was given;
- `Utf8PathBuf`'s `==`, a path's bytes (lowercased or not), `std::path::is_separator`, and
  `LanguageStandard::language` are functions: one answer for one input.  The proofs never learn
  which answer, and nothing ties `==` to the bytes;
- `<[u8] as Ord>::cmp` is lexicographic, as `std` documents.

The `std` calls in verified code (`Vec`, slices, `Option`) use `vstd`'s contracts, among them
`slice::sort_by` (a permutation, sorted by the comparator) and `slice::starts_with`.
