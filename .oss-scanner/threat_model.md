# Threat model

Cabin is a package manager and build system for C/C++: the `cabin` CLI
(`crates/`), a hosted registry (`api/`, one Cloudflare Worker), and an
archive verifier run from GitHub Actions (the driver
`crates/xtask-registry-admin/src/verify.rs` and the inspector
`crates/cabin-registry-verify`). All three, the static website's browser
clients, and their interactions are in scope, including code covered by
formal proofs; `SECURITY.md` is the disclosure policy. The contracts are
documented, so this file points rather than restates: the crate-level `//!`
docs and `crates/AGENTS.md` (crate ownership and boundaries),
`docs/package-format.md` ("Extraction safety contract"), `docs/artifacts.md`
("Recipes"), `docs/build-scripts.md` ("Confinement"), `docs/config.md`
(`[trust]`), `docs/remote-registry.md` (the protocol, its routes,
authentication, and caps), `docs/archive-format.md`, `api/README.md`
("Data policy", "Launch checklist", "The cost governor"), and the module table
in `api/AGENTS.md`. Where this file, those documents, and the code disagree,
judge the code against the documented contract; the disagreement itself may be
the finding.

## Assets

- The user's machine: files, the environment, and the processes `cabin` starts.
- Credentials: registry session tokens (keychain, `credentials.toml`,
  `CABIN_REGISTRY_TOKEN`), the browser session cookie, trusted-publishing and
  verifier tokens, Actions OIDC JWTs, and the Worker's secrets.
- What a user builds: index documents, archives, lockfile pins, and the tree
  rebuilt from a recipe and its pinned upstream archive.
- Registry state: scopes and their members, the publish and verification
  lifecycle (D1 rows, R2 objects), quotas, and the operator's Cloudflare bill.
- Account data the registry holds: GitHub ids and logins, notification
  addresses.

## Threat actors

A hostile or compromised registry or index, or the network path to one; a
package author, who controls an archive, its manifest, patches, build script,
and the upstream URL a recipe pins (and so that host); the author of a project
the user clones; an anonymous client of the Worker; an account holder acting
beyond their grant; and a cross-site attacker targeting a signed-in browser.
Not attackers here: the user's own configuration, environment, and toolchain;
the operator's Cloudflare and GitHub accounts; GitHub itself; the operating
system and kernel.

## Trust boundaries and attacker-controlled input

**CLI.** Trusted: the user config (or `CABIN_CONFIG`), environment, command
line, and toolchain. The workspace the user builds is code the user chose to
run: a member's or `path` dependency's raw flags reach the compiler, and a
bare tool name runs whatever `PATH` finds, so building an untrusted project is
no safer than running its makefile (`docs/config.md`, `[trust]`). Within that,
one boundary is enforced: unless the user config's `[trust] projects` lists
it, a project's `.cabin/config.toml` and root manifest can neither name a
compiler, archiver, or compiler wrapper by path nor choose a registry or
source replacement outside the project, and this holds for `cabin metadata`,
which an editor may run on opening a folder. A `cache-dir` of that config which
lies outside the project, or under a name that is not portable, needs the same
trust (`docs/config.md`, `[paths]`). (`[runner]` is not gated: only
`cabin run` and `cabin test` use it, and they run the project's own programs
anyway.) Hostile: every byte from an index, a registry, a `dl` host,
or an upstream host (`crates/cabin-index-http`, `crates/cabin-registry-api`);
archives and the manifests, patches, and build scripts inside them
(`crates/cabin-artifact`); GitHub's responses during `cabin login`. A registry
dependency's `cflags`, `cxxflags`, and `ldflags` are dropped; its include
directories, link libraries, and defines are validated and reach the compiler
as single arguments (`resolve_build_flags` in `crates/cabin-core`).
Semi-trusted: lockfiles, local indexes, and `vendor/` in a cloned project;
they choose versions and pins, but an archive must still hash to its pin
before use. Secrets: the keychain or `credentials.toml`
(`crates/cabin-credentials`) and `CABIN_REGISTRY_TOKEN`; the client sends a
token, over https or loopback and never across a redirect, only to the index
origin it is stored under, for reads and only when that registry's
`config.json` declares `auth-required`, and to the `api` origin that
`config.json` declares, for mutations; never to a `dl` host on another origin
or to an upstream host (`docs/remote-registry.md`, "When the token is sent").

**Source acquisition.** A registry archive is streamed to a staging file and
enters the cache only if its SHA-256 matches the lockfile or index; a cached
archive is re-hashed before each use, and extraction follows the "Extraction
safety contract". A package with `[package.upstream]` is published as a recipe
(its manifest, declared patches, and root build script); the client downloads
the pinned upstream archive (`cabin_index_http::upstream::fetch`: https on
every hop, a separate agent with no credential, size, redirect, and time
caps), checks its pin, and rebuilds the tree with `cabin_artifact::recipe`,
`materialize_upstream`, and the patch applier in
`crates/cabin-artifact/src/patch.rs`, whose module docs state its grammar and
the one construct through which a crafted patch can still hide code. The
verifier and the ports publisher's preflight run the same code, so a defect
there reaches every client and the verifier cannot catch it. The upstream
fetch filters no destination address; that is documented in its module docs.

**Build scripts and confinement.** `cabin build`, `run`, `test`, `check`,
and `install`, and `cabin publish` when it verifies a package, build and run
the build scripts of the packages they reach, a registry package's when its
index entry declares one, without asking. Only the script and the programs it
starts are confined (`crates/cabin-sandbox`, which `crates/cabin-build-script`
calls): Landlock (ABI 3 or newer) and a seccomp filter on 64-bit x86 and Arm
Linux, `sandbox-exec` on macOS, an AppContainer in a job object on Windows;
where the mechanism is unavailable the build fails rather than running the
script unconfined. The script's environment is an allowlist
(`crates/cabin-env/src/build_script.rs`), and what it reports is a closed
grammar that carries no raw flags and whose paths must lie under a directory
the script was given, which ones per directive (`docs/build-scripts.md`;
`crates/cabin-build-script`). Not
confined: compilers, archivers, linkers, the `pkg-config` Cabin runs for a
script, test and `run` binaries, and code a script generates, which compiles
like the package's own sources. The platform gaps listed in
`docs/build-scripts.md` ("Confinement") and the `crates/cabin-sandbox` module
docs are the baseline; Cabin is not meant to run as root or administrator.
`cabin install` builds a package, a registry package by name included, in a
temporary directory, and places files and its records only below its install
root, refusing a path another package or the user owns unless `--force`
(`docs/installing-programs.md`).

**Registry.** Every request is untrusted. `registry.cabinpkg.com` serves only
the read plane (`config.json`, package documents, the catalog, archives,
`/healthz`); on `cabinpkg.com` the Worker owns only `/api/*`: the GitHub OAuth
flows under `/api/auth/*`; the session plane under `/api/v1/user`
(`api/src/session.rs`); the bearer plane (publish, yank, the `verify`-scoped
admin and verifier routes, stats); and the pre-credential routes, whose
credential is the body or an OIDC JWT (session-token mint, trusted-publishing
exchange, verdict). Token scopes are `publish`, `yank`, and `verify`, which also
opens the admin routes. The trusted-publishing exchange yields a publish-only
token limited to its configuration row's scope (`scope_limit`), or a `verify`
token for the workflow identity the `VERIFIER_*` vars pin. There are no
organizations: a scope has owners and members (`api/src/user_api.rs`), both of
whom may publish and yank; only owners list, add, or remove members, and the
last owner cannot be removed. A user may claim the scope of their own GitHub
login, or of a GitHub organization they actively administer, checked once at
claim time; claims are permanent, reserved names are refused, and so is a name
whose confusable skeleton matches a reserved project name or a claimed scope,
unless the operator exempts it (`api/src/claim.rs`). Stored rows read back
later, including into notification mail, are untrusted. `wrangler.jsonc` vars
and secrets are operator input, and so is the deploy toolchain: the deploy job
installs `wrangler` through npm, locked by `api/package-lock.json`, so its
dependency closure runs with the deploy token. That is an accepted boundary, not
a hardened one.

**Verifier.** `cargo registry-verify` (run by
`.github/workflows/registry-verify.yml`) downloads each pending archive with a
`verify`-scoped token and inspects it in memory. For a recipe it downloads the
publisher-pinned upstream archive before that inspection, then rebuilds the tree
on disk with the client's code, extracting the recipe only after the in-memory
scan accepted it; it extracts no other registry archive. It PATCHes each verdict
with a fresh Actions OIDC JWT that the Worker accepts only from the workflow
identity the `VERIFIER_*` vars pin, once per `jti`, and only for the listing's
checksum and `published_at`. Both archives are hostile, and the token must never
reach the upstream host or the inspector's environment.

**Browser.** `website/` is a static site; on its origin only `/api/*` reaches
the Worker. `website/src/lib/account.ts` and `website/src/scripts/source.ts`
are the browser clients (same-origin credentials, the CSRF header pair,
registry data rendered as text); `website/public/_headers` carries the CSP.
In scope: the session cookie, CSRF, logout, and redirect
posture, and any path by which registry-controlled data (names, metadata,
archive bytes through the source viewer) reaches the DOM as markup or a
navigation target. The site is not built in this image, so review it
statically; the session API itself runs under `wrangler dev` (below).

**Cross-component.** `crates/cabin-package`, which client and verifier share,
owns canonical metadata and the archive rules;
`api/src/publish.rs` re-implements the metadata checks independently and never
parses archive contents, kept in step by frozen fixtures plus `cargo
gen-fixtures` and the `publish_validation` conformance test. A disagreement
between client, server, and verifier that changes what gets verified, served,
or extracted is a finding. The documented asymmetries are the baseline, not an
exemption: the server's container check admits archives the verifier rejects;
the verifier is stricter than client extraction (a lower ratio cap, a strict
zip profile, and paths that collide by case or
Unicode normalization, which `cabin package` also refuses but the client
extracts side by side, a documented content-confusion hazard).

## Formal verification

`cargo verify` (CI's required `verify` job) checks Verus contracts in every
crate that sets `package.metadata.verus.verify`; the proved functions are the
ones `cargo build` compiles, and the `requires` and `ensures` clauses are the
record of what is proved. Among the security-relevant ones: `cabin-ninja`'s
escapes refuse a newline, carriage return, or NUL (a dyndep path also `|`) and
otherwise yield text Ninja's lexer reads back as the input; `cabin-driver`'s
Windows quoting and response-file joins read back as the given arguments (for
the GNU form, under the per-reader conditions on newlines and empty arguments
in `join_args`'s `ensures`); `cabin-driver`'s output-conflict check reports a
pair of outputs that are equal or nested as written whenever one exists; the
catalog collection in `cabin-build` never selects a recently used entry;
`cabin-fs`'s checks of paths given as text (one component, a portable file
path, a network or device path) decide exactly what their `ensures` say;
`cabin-registry-verify` accepts a published archive only if each of its bytes
has a place in the strict profile's layout and the names, types, sizes, and
checksums of its files keep the profile's rules, provided that the Unicode
folding and the decoder that it calls answer correctly (an upstream archive goes
through the extractor instead); `cabin-artifact` decides for each entry that it
reads from a zip or a tarball, once the raw headers of a tarball have passed
checks of their own, whether it is refused, left out, or written, and to which
path below the destination, and counts it against the limits; a package that the
verifier accepts with its default limits breaks none of the extractor's rules
(`cabin-registry-verify`'s `scan/client.rs` states the premises);
`cabin-artifact` reads the lines of a patch hunk as the numbers of its header
announce, and applies them as written; and `cabin-core` takes only definitions,
include directories, libraries, and frameworks from a set of flags that its
caller marks as untrusted. The rest (dependency orders, standard requirements,
command lowering) are correctness properties.

Each proof holds only under its assumptions: the hand-transcribed models of
Ninja's lexer, the C runtime's argument splitting, and response-file readers
(each cross-checked by a test against the real tool, the Windows one only on a
Windows host; the response-file model stops at the split, and the real readers
take an argument that begins with `@` as another response file); the items in
each crate's `verus::trusted` module; and each `requires`, which unverified
callers must meet. Nothing proves the `zip` and `tar` crates, decompression, the
checks of raw tar headers, what extraction does to the file system, how a
patch's headers are read and its files found and written, `cabin-fs`'s
`is_safe_relative_path`, that `resolve_build_flags` marks every layer of an
untrusted package as untrusted, the sandbox, credential handling beyond finding
where the user name and password of a URL end, or any I/O, and comparisons are
of paths as written, not as the filesystem resolves them. `api/` adds Kani
harnesses for the publish quota and ranged source reads, and a TLA+ model of the
publish and verification lifecycle whose abstractions `api/proofs/README.md`
lists.
Verified code is reviewed like any other: an input that violates an `ensures`,
a real tool that disagrees with its model, a caller that breaks a `requires`,
or a harmful behavior outside what is proved is a finding.

## What to look for

Roughly in priority order:

- **Archive and source handling.** Extraction, recipe rebuilding, or patch
  application writing outside its target, materializing a symlink or hard
  link, or inflating past a documented cap, on the client or the verifier; a
  rebuilt tree that differs between hosts or from what the verifier checked;
  the verifier admitting an archive the client would refuse.
- **Code execution at build time.** A build script escaping its confinement
  (writing outside its grants, reading what it is denied, reaching the
  network, outliving its run); a registry package running
  code or passing a raw compiler or linker flag without a build script, through
  its manifest, Ninja or response-file escaping, or what its script reports; an
  untrusted project naming an executable or a registry the `[trust]` rule
  denies it; `cabin install` placing a file outside its root or replacing a
  file it does not own.
- **Integrity.** Bytes cached, extracted, or served under a checksum they do not
  hash to; an upstream archive used off its pin; a lockfile pin silently moved;
  a published revision changing; a verdict landing on a revision it did not
  judge; anything resolvable without a `verified` verdict; the read plane
  serving pending or rejected content to anyone the lifecycle does not allow.
- **Authorization.** Publish, yank, verdict, membership change, or scope claim
  without a credential, or with one acting beyond its grant (`scope_limit`, a
  member acting as an owner, another scope's membership, one plane's
  credential accepted by the other, the verdict route accepting an unpinned
  identity, an OIDC `jti` accepted twice, a non-admitted account getting
  through the private-alpha gate); forging a token, OAuth state, or cookie;
  claiming a scope without controlling the GitHub account or organization.
- **Credential leakage.** A session token, device-flow grant, or
  `credentials.toml` sent anywhere the protocol does not name (another origin,
  including an `api` origin that a different index's `config.json` declares;
  cleartext beyond loopback; a build script; a package archive; logs; `Debug`
  output); a GitHub token persisted by the Worker; the verifier's token
  reaching an upstream URL or the inspector.
- **Browser boundary.** CSRF on session mutations, open redirects in the OAuth
  or claim flows, registry data reaching the DOM as markup.
- **Oracles, cost, availability.** Scope-existence or lifecycle oracles the
  documents promise away; governor, quota, or storage-accounting bypasses that
  make the operator pay; a Worker-side fetch of a publisher-controlled URL;
  input that crashes or hangs the CLI, the verifier, or the Worker.

## Severity

Rate by demonstrated exploitability, attacker prerequisites, and impact; the
anchors below yield to both, in either direction (a CSRF that can only log the
victim out is low, not high).

- **Critical.** With no user action beyond building or fetching, hostile
  registry, index, archive, or upstream input running code on a user's machine
  outside confinement, writing outside the cache, a build directory, or the
  install root, or obtaining a credential; an unauthenticated request
  publishing, yanking, delivering a verdict, changing membership, or forging a
  credential; serving pending or rejected content to the public; leaking a
  credential with no user action.
- **High.** A credential acting beyond its grant; an integrity bypass; a
  leaked credential; a confined build script writing outside its grants,
  reading what it is denied, or reaching the network; a registry package
  passing a raw compiler or linker flag; an untrusted project bypassing
  `[trust]`; CSRF on a session mutation; a Worker-side fetch of a
  publisher-controlled URL; a cost bypass that makes the operator pay; registry
  data reaching the DOM as markup.
- **Medium.** A bomb past a cap, an oracle, an open redirect, or a crash or hang
  (the services fail safe), unless stored state is left inconsistent, which
  rates by what the inconsistency allows.
- **Low.** Denial of service without amplification, disclosure of non-secret
  state, and hardening gaps with no demonstrated impact.

A counterexample to a proved property rates by what it enables, not by being a
proof gap. A violated crate-boundary rule is a finding only when you can show
what it lets an attacker do; otherwise report it as a correctness issue.
Out of scope: anything needing the attacker to control the user's config,
environment, or toolchain, the operator's Cloudflare credentials, an edited
`wrangler.jsonc`, or GitHub itself; a confinement escape that works only
while Cabin runs as root or administrator (one that also works unprivileged is
in scope, even if first seen as root); code a project the user builds runs
through its own manifests, flags, or `PATH` tools, beyond the `[trust]` rule;
and what a package's code does when the user runs a program or test built from
it. Context rather than exemptions: a cap at a value
you would set differently; an allowlisted user exhausting their own quota; the
smoke test's placeholder secrets and `api/tests/fixtures/`; RUSTSEC-2023-0071
(the Worker only verifies RS256 with public keys; see `api/Cargo.toml`); and
the documented residuals (the confinement gaps above; per-colo rate-limit
counters; the `Sec-Fetch-Site: none` arm of claim initiation, through which a
mailed link can spend one of a signed-in user's lifetime claim slots on a name
that user owns; GitHub organization administration checked only at claim time;
the upstream fetch's unfiltered destinations).
Documentation does not make a defect acceptable: report behavior worse than
documented, and the concrete harm a documented residual allows, naming the
residual.

## Private alpha: current versus future conditions

Sign-in is allowed only for the GitHub ids in `ALLOWED_GITHUB_IDS`
(`api/wrangler.jsonc`; today one maintainer account), checked on sign-in, scope
claims, session-token minting, every session-plane and bearer request, every
read except `config.json` and `/healthz`, and the account behind a
trusted-publishing exchange. Trusted publishing needs an operator-seeded
`trustpub_configs` row (today only the `cabin-ports/ports` publish workflow);
the verdict route accepts only the workflow identity the `VERIFIER_*` vars pin.
`config.json` declares `auth-required`. `meta.launched` is `'false'`, so stored
data may be wiped. `cabin publish` against an HTTP index and `cabin yank` sit
behind `-Z remote-registry`. Launch is the same service with public reads
reopened (a code change), the write-access policy decided (a wider allowlist or
open sign-up), and the steps in `api/README.md`'s "Launch checklist". The anonymous
archive host the website's source viewer names (`website/src/lib/constants.ts`)
is not deployed.

Reachable now: the anonymous Worker surface (`config.json` and `/healthz` on
`registry.cabinpkg.com`; the OAuth flows and the pre-credential routes under
`cabinpkg.com/api/*`), the whole CLI against a hostile index, archive, upstream
host, build script, or project, and the verifier against hostile archives. A
finding that needs one valid credential doing what it should not is current,
including a token acting on another scope its account belongs to, and so is any
bypass of the gates above. Findings whose precondition is a launch change
(anonymous reads reopened, a second admitted account, wider sign-up) are
**"requires future deployment conditions"**: report them with the severity they
would have after launch, marked as not currently exploitable.

## Reproduce offline

No network at scan time; `cargo` resolves from its cache and wrangler from
`/src/api/node_modules`. `/src` is the checkout; put `/src/target/debug`
(the `cabin` binary) on `PATH`.

- `cargo test --workspace --all-targets --all-features --locked --no-fail-fast`:
  unit tests and the CLI integration tests (`crates/cabin/tests/`), which serve
  hostile-registry fixtures from an in-process HTTP server, the pattern for a
  reproducer; `crates/cabin/tests/cli/remote_registry.rs` drives `cabin login`
  and publishing against mocks. As root,
  `permission_denied_manifest_emits_unreadable_diagnostic` fails; the
  `#[ignore]`d tests in `crates/cabin/tests/cabin_examples.rs` need the
  network. Build scripts and `crates/cabin-sandbox/tests/confinement.rs` need
  Landlock ABI 3 (Linux 6.2 or newer, enabled) and a kernel and container that
  permit it; without that, `cabin` refuses to run a build script ("cannot
  confine the program on this system") and those tests fail, which is the
  fail-closed contract, not a finding. The image runs as root, so confirm a
  confinement escape as an unprivileged user.
- `cabin build` in `examples/hello-c` or `examples/hello-cpp`; `cabin package`
  writes a conforming archive to mutate; `cabin publish --registry-dir <dir>`
  publishes into a local file registry.
- `cd /src/api && cargo test --locked`; `cargo clippy --target
  wasm32-unknown-unknown --locked -- -D warnings`; `worker-build --release`.
  From `/src`, `cargo check-sql`, `cargo check-r2`, and `cargo check-deploy
  --require-bundle` are the repository's own guards for the SQL and R2 admission
  invariants, and `cargo gen-fixtures /tmp/fixtures && cd api &&
  CABIN_REGISTRY_FIXTURES=/tmp/fixtures cargo test --locked --test
  publish_validation -- --include-ignored` runs archives the in-tree `cabin`
  built through the server's publish validation.
- `CABIN_REGISTRY_SMOKE_TOKEN=cabin_smoke cargo registry-smoke` from `/src`: the
  whole write path end to end against two `wrangler dev` instances with GitHub
  and Cloudflare mocks. To probe by hand, keep a dev server up the way
  `crates/xtask-registry-smoke/src/servers.rs` does (`render_dev_vars`,
  `seed_sql`, `node_modules/.bin/wrangler dev`); its `.dev.vars` values are
  local fixtures, not secrets.
- `cargo verify` downloads Verus, so it does not run offline; CI runs it. The
  `fuzz/` workspace (its targets state the oracles for extraction, patch
  application, and the pack, verify, and fetch round trip) needs a nightly
  toolchain the image does not install.

The best reproducer is a `curl` transcript against `wrangler dev`, a Rust test
in the owning module, or a crafted archive, recipe, or project plus the `cabin`
command that consumes it.
