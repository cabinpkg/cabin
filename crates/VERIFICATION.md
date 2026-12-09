# Verified code

[Verus](https://github.com/verus-lang/verus) proves, for every input, contracts of some of the
functions Cabin runs.  The proofs are annotations on those functions: there is no second
implementation or model of Cabin's code, and no generated file.  The three hand-written models
are of programs Cabin does not own: the part of Ninja's lexer that `cabin-ninja`'s escaping is
proved against, and the Microsoft C runtime's rules for splitting a command line and GCC's and
LLVM's for splitting a response file, which `cabin-driver`'s spelling of arguments is proved
against.

```sh
cargo verify
```

| Crate | Proved about | Document |
|---|---|---|
| `cabin-core` | what a language-standard requirement accepts, and what joining two means | `cabin-core/VERIFICATION.md` |
| `cabin-driver` | what each Ninja edge declares for its action, which files a build writes, that a checked build's files do not collide, and that arguments spelled for a Windows command line or a response file are read back as those arguments | `cabin-driver/VERIFICATION.md` |
| `cabin-ninja` | that the spellings of a path and of a variable's value in Ninja syntax are read back by Ninja's lexer as the text they came from, and that the command line it writes for Windows is read back as the command's arguments | `cabin-ninja/VERIFICATION.md` |
| `cabin-workspace` | the order dependencies are visited in, that a reported dependency cycle is one, and which levels a requirement composed over public dependencies accepts | `cabin-workspace/VERIFICATION.md` |

Each document states its crate's contracts, what it leaves unproved, and what it assumes.

## How the proofs stay attached

`cargo verify` runs Verus on the sources of every crate that opts in
(`[package.metadata.verus]`), the same ones `cargo build` compiles; Verus erases the `spec` and
`proof` code and leaves the rest unchanged.  A change to a verified function that breaks its
contract fails `cargo verify`, with no file to regenerate.  The command fetches the Verus
release pinned in `crates/xtask-verify` (digest-checked, into `target/verus/`), runs it on that
release's own Rust toolchain, and fails if the download, the `vstd` version, the toolchain, or
any obligation does, if no crate opts in, or if a crate depends on `vstd` without opting in.
`cargo ci` runs it on Rust changes, and so does the `verify` job of `rust.yml`, which the
required `build-and-test-required` check gates on.

Verus runs with `--no-cheating`: outside a crate's `trusted` module, an assumed specification,
an unchecked body, or an `assume` fails verification.  Beyond what each document lists, the
proofs rest on `vstd`'s contracts for the `std` calls in verified code, on Verus and Z3, and on
`rustc` compiling the code as Verus read it.

What review must still catch: weakening an `ensures`, taking a function out of verification
(out of `verus!`, without its `#[verus_spec]`, marked external, or in a crate that does not opt
in and takes `verus!` from a crate other than `vstd`), calling a function that has a `requires`
from unverified code, and additions to a `trusted` module all verify.  Treat them as changes to
the theorem.

Arguments after `cargo verify` go to Verus (`cargo verify --expand-errors`), so only a run
without arguments, which is what `cargo ci` and the `verify` job do, is the whole check.  To
move to a new Verus release, change `VERUS`, `TOOLCHAIN`, and the digests in
`crates/xtask-verify`, and the `vstd` requirement in the workspace manifest to the version that
release names.

## Why Verus

Verus and Aeneas were both tried on `cabin-driver`'s lowering and conflict check.

- **Verus** verifies the source `cargo` builds, on the Rust toolchain Cabin already pins, and
  ships a contract for `sort_by`.  One 30-40 MB download includes the solver.  Its cost is
  `vstd` as a dependency of each verified crate: the `verus!` macro has to expand in ordinary
  builds.
- **Aeneas with Lean** extracts a Lean model from compiled Rust.  Extraction stopped on
  `tracing::instrument` and on iterator closures in that crate, there is no model of `sort_by`,
  so the central step would have been a hand-written axiom, and CI would have to regenerate
  the model on a nightly toolchain to keep it from going stale.
- **Creusot** was ruled out before a trial: it needs `creusot-std` linked into the product,
  which is LGPL-2.1-or-later, and it has no prebuilt release.
