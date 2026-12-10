# AGENTS.md - Rust workspace crates

These rules apply under `crates/`. Read the crate-level `//!` documentation
of every crate you touch, and keep its stated responsibility and boundaries
current when one moves. Cross-crate rules that are easy to violate:

- New behavior lands in the owning crate behind a typed API, then threads
  through the CLI. Keep public APIs small: raw serde structs stay private to
  parser crates; PubGrub
  never appears in `cabin-resolver`'s public API; `clap` appears only in
  `cabin` and the `xtask-*` binaries; workspace graph algorithms stay in
  `cabin-workspace`.
- Keep manifest, config, package, index, registry, and lockfile metadata
  free of local machine state: detected tools, env-derived selections,
  effective config, pkg-config results, and CLI-only choices.
- Keep C and C++ separate: source classification, `CFLAGS`/`CXXFLAGS`,
  standards, compiler capabilities, and link-driver choice must not collapse
  into C++-only assumptions.
- Keep `cabin_core::BuildConfiguration::fingerprint` complete for every
  build-affecting input. Add a focused fingerprint test with new fields.
- Keep machine-readable stdout clean; diagnostics stay in typed domain
  errors and render to stderr through `cabin-diagnostics`.
- Every `CABIN_*` read-side env-var name belongs in `cabin-env`; no string
  literals elsewhere.
- Treat public diagnostic codes and serialized JSON/TOML field names as
  stable user-facing API.

## Repository automation (xtasks)

- Repository-owned automation and orchestration belongs in private,
  `publish = false` `crates/xtask-*` crates exposed through aliases in
  `.cargo/config.toml`. Extend the owning xtask; add one only for a new
  responsibility with a new dependency set. Run aliases from the repository
  root because `api/` is a separate workspace.

## Formal verification (Verus)

- `cargo verify` checks the Verus contracts of every crate that sets
  `package.metadata.verus.verify`; `cargo ci` and the required `verify`
  job run it. The proved functions are the ones `cargo build` compiles:
  keep no model or generated copy of Cabin's own code.
- The contracts (`requires`, `ensures`) are the record of what is proved.
  Do not add documents that restate them; state an assumption or a caller
  obligation in a comment at its declaration.
- Assumed specifications live only in code marked `verus::trusted`, by
  convention a crate's `trusted` module; `cargo verify` rejects them
  elsewhere.
- Verification can still pass on a weaker `ensures`, a function moved out
  of verification, a new `verus::trusted` mark or item under one, and an
  unverified call to a function with a `requires`. Treat each as a change
  to the theorem and name it in the final reply.

## Test portability

- No host-specific absolute paths (`/tmp/...`, `/usr/bin/...`) in
  integration tests; use `assert_fs::TempDir`. Fake POSIX absolute paths are
  acceptable only in pure planner/model tests that never execute them.
- Prefer structural assertions for generated Ninja and link-driver
  selection; compare resolved driver paths only when the actual path
  matters. Normalize temp paths before comparing output or snapshots.
- Use `assert_fs` for filesystem fixtures, `assert_cmd` for command
  execution, and `predicates` for stdout/stderr/path assertions.
- No external internet access; protocol tests use a local `tiny_http`
  server on `127.0.0.1:0`.

## Platform portability

- Keep paths and tool assumptions portable across Linux and macOS.
- Windows/MSVC is supported. MSVC/GNU command-dialect and discovery
  differences live in `cabin-driver` / `cabin-toolchain` (see
  `../docs/toolchains.md`); avoid scattering `cfg(windows)` command policy
  in higher layers.
