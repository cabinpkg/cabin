# How we would like patches made

Follow the code, test, comment, and documentation rules in `AGENTS.md` at the
repository root and in the scoped `AGENTS.md` of every path the patch changes
(`crates/AGENTS.md`, `crates/cabin/AGENTS.md`, `api/AGENTS.md`,
`website/AGENTS.md`); their worktree, branch, pull-request, and merge steps do
not apply to a patch sent with a report. This file adds what a security fix
needs.

## Size and scope of a fix

- Fix the root cause once, in the crate or module that owns the behavior (the
  crate-level `//!` docs and the module table in `api/AGENTS.md` say which), so
  every caller gets the fix. Do not patch one call site or filter the
  reproducer's input.
- Make the smallest coherent change. No refactoring, renaming, reformatting, or
  cleanup of unrelated code; no new dependency, option, or configuration.
- Prefer a simpler invariant to an added check. Do not add guards, state, or
  retries for cases the defect does not reach.
- Keep public diagnostic codes, serialized field names, on-disk formats, and
  the wire protocol unless changing one is the fix; then say so.
- Where client, server, and verifier must agree (archive rules, metadata,
  paths), change every side the defect spans: the shared crate where one owns
  the rule (`cabin-package`, `cabin-artifact`, `cabin-core`, `cabin-fs`), and
  `api/src/publish.rs`, which re-implements the server's checks.
- Cover C and C++ alike, and every platform the code runs on. Keep platform
  policy in the crates that own it (`cabin-sandbox`, `cabin-driver`,
  `cabin-toolchain`).

## Formally verified code

- In a crate that sets `package.metadata.verus.verify` (the threat model
  lists them), keep every `ensures` at least as strong and every `requires` at
  least as permissive. To make a patch verify, do not weaken an `ensures`,
  narrow a `requires` to exclude the failing input, move a function out of
  verification, add or widen a `verus::trusted` item, or call a function with
  a `requires` from unverified code.
- If the fix must change a contract, state the old and the new property, and
  for a narrower `requires`, how every caller, verified or not, meets it.
- `cargo verify` downloads Verus and does not run offline; say that it was not
  run.

## Code style

- Format with `cargo fmt --all` in each workspace the patch changes (the
  repository root and `api/` are separate). No new warnings from
  `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`
  at the root, or, for `api/`, from the host and `wasm32-unknown-unknown`
  clippy runs that `api/AGENTS.md` lists.
- Comment only a non-obvious contract or the reason for a check. Do not
  restate the code or mention the report.
- Return typed errors from the owning crate, as the surrounding code does.

## Tests

- Add one focused regression test at the lowest layer that shows the defect: a
  unit test in the owning module, or a CLI test in `crates/cabin/tests/` only
  when end-to-end behavior is the contract. Follow the test rules in
  `crates/AGENTS.md`.
- Confirm that the test fails without the fix and passes with it, and say so;
  where it cannot run in the image (another platform), say that instead.
- Run the tests of every crate the patch touches, and for `api/` the offline
  commands in `api/AGENTS.md`. List the commands run and any relevant check
  that could not run (a test for another platform, `cargo verify`).

## Documentation

- When the fix changes user-visible behavior or a documented contract, update
  the document that states it (`docs/`, `api/docs/`, or a crate's `//!` docs)
  in the same patch.

## Commit message

- One commit in Conventional Commits form, such as
  `fix(<crate or area>): <what changed>`, with a header of at most 100
  characters.
- Keep the commit body empty when the subject is sufficient.
  Otherwise, briefly explain why the change is necessary.
  Keep detailed findings and validation results in the accompanying report.
