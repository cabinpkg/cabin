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

- Prove new or materially changed Cabin-owned decision logic in the same
  PR, including decisions added to existing functions. Opt the crate into
  verification if needed. Give the production function that `cargo build`
  compiles a meaningful contract for the changed behavior. Reuse an
  existing contract if it covers the change. Keep no separate model or
  generated copy of Cabin's implementation. A vacuous postcondition, a
  passing test or a promise of later proof is insufficient.
- Separate pure decisions from filesystem, process, network, FFI and
  third-party effects. Prove the decisions and test the real boundary.
  For an unsupported boundary, identify the exact item, why Verus cannot
  check it, the remaining assumption and the test covering it.
- In review, both author and reviewer must identify the production function
  and property for each changed decision or give the narrow boundary
  justification above. Keep evidence proportional to the change. Keep
  contract details in code and comment on assumptions and caller obligations
  at their declarations.
- `cargo ci` and the required Rust CI path run `cargo verify` for Rust
  changes. It checks the Verus contracts of every crate that sets
  `package.metadata.verus.verify`. Reviewers must still check contract
  strength and look for decisions hidden in glue.
- Assumed specifications live only in code marked `verus::trusted`, by
  convention a crate's `trusted` module. `cargo verify` rejects them
  elsewhere. Never add a trust annotation just to pass verification.
- In review and in the final reply, call out weakened guarantees,
  strengthened preconditions, changes to trusted assumptions, newly
  trusted items (including additions under an existing trust mark),
  lost verification and caller obligations (including unverified calls
  with `requires`).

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
