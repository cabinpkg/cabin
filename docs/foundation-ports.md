# Foundation ports

Foundation ports are **curated packages** that adapt important existing C/C++ libraries - libraries
that do not yet ship a native `cabin.toml` - to Cabin's build model.  Their sources live in the
[`ports/`](https://github.com/cabin-ports/ports/tree/main/ports/) directory of the
[`cabin-ports/ports`](https://github.com/cabin-ports/ports) repository and are explicitly **not** a
public registry; that repository is closed to arbitrary submissions and its ports are intended to
be retired incrementally as upstreams adopt native `cabin.toml`.

[cabinpkg.com](https://cabinpkg.com) lists the packages the hosted registry serves to everyone
([The catalog](remote-registry.md#the-catalog)); during the registry's private alpha it lists
none.

## Consuming a foundation port

Foundation ports are consumed as ordinary registry packages under the `cabin-ports` scope:

```toml
[dependencies]
"cabin-ports/zlib" = "=1.3.1"
```

The dependency key needs quotes (scoped names contain `/`), and the requirement names the plain
upstream version: [packaging revisions](package-index.md#packaging-revisions) are not part of the
version string, and consumers pin them through the lockfile's checksum instead.  Registry
dependencies resolve through the hosted registry by default (no flag; see
[remote-registry.md](remote-registry.md#the-default-registry)).  The hosted registry is in private
alpha: it is restricted to its maintainer, so hosted foundation ports are not available to the
public yet, and resolving one fails with an explanation of that status.  The recipes in
`cabin-ports/ports` stay public, and local builds and local file registries (`--index-path`) are
unaffected.

There is no port-specific dependency form.  A port is an ordinary registry package, and a manifest
that tries to name one specially (`port = true`, `port-path = "..."`) is rejected as an unknown
dependency field.

## Anatomy of a foundation port

A port is an ordinary Cabin package directory: one `cabin.toml`, plus a `patches/` subdirectory
when it declares any, a root `build.c` or `build.cpp` when it has a build script, and a `tests/`
directory when it has tests.

```
ports/<prefix>/<name>/<version>/
  cabin.toml - the published manifest: scoped identity,
                   [package.upstream] provenance, and the
                   upstream sources described as Cabin targets
  patches/    - optional unified-diff files declared by
                   [package.upstream].patches
  build.c     - optional build script (or build.cpp)
  tests/      - consumer tests and consumer packages
                   `cabin publish` runs before it publishes;
                   never published
```

`<prefix>` is the first two characters of `<name>`, as in `ports/zl/zlib/1.3.1/`.

The manifest publishes **verbatim**, so its committed bytes are the published bytes - a comment
edit changes the published archive.  Its identity must agree with the directory layout: `<name>/`
fixes `[package].name` at exactly `cabin-ports/<name>`, so the directory is itself a valid package
name, and `<version>/` fixes `[package].version`; that repository's CI refuses a manifest that
disagrees.  A port depends on registry packages only: packaging refuses a path dependency, as for
any package ([Package validation](package-format.md#package-validation)).

### Provenance

Every port declares [`[package.upstream]`](manifest.md#packageupstream): the pinned archive URL,
its algorithm-prefixed checksum, the container format, an optional `strip-prefix`, declarative
`[[package.upstream.copy]]` placements, and declared `patches`.  There is no port-specific
provenance vocabulary - that published table is the whole of it, and
[`manifest.md`](manifest.md#packageupstream) is its normative reference.

Zip support exists for upstreams whose only official release artifact is a zip (miniz's
amalgamation, for example); prefer `.tar.gz` when the upstream publishes one.

### Manifest

`zlib`'s manifest declares a single `library` target with the 15 canonical zlib C sources and the
archive root on the include path.  The target key is the artifact stem, so it is `z` (producing
`libz.a` / `z.lib`), not `zlib`.  A port is a published package, so it declares a
[`license`](manifest.md#license), the terms upstream states for the files the package includes:

```toml
[package.upstream]
url = "https://github.com/madler/zlib/releases/download/v1.3.1/zlib-1.3.1.tar.gz"
checksum = "sha256:9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23"
format = "tar.gz"
strip-prefix = "zlib-1.3.1"

[package]
name = "cabin-ports/zlib"
version = "1.3.1"
license = "Zlib"

[target.z]
type = "library"
sources = [
    "adler32.c", "compress.c", "crc32.c", "deflate.c",
    "gzclose.c", "gzlib.c", "gzread.c", "gzwrite.c",
    "infback.c", "inffast.c", "inflate.c", "inftrees.c",
    "trees.c", "uncompr.c", "zutil.c",
]
include-dirs = ["."]
c-standard = "c11"
links = "z"
```

Library ports claim the native identity they embody via [`links`](manifest.md#links) (`zlib`
claims `"z"`, `libpng` claims `"png"`), judged against upstream conventions - the identity, not the
target key, and only where a real native library exists.  Header-only ports claim nothing, and an
alternative implementation with its own symbol namespace claims its own identity (`miniz` claims
`"miniz"`, not `"z"`: its objects export only `mz_*` symbols).

## Materialization pipeline

A port is published as a [recipe](artifacts.md#recipes), and its source tree is assembled from
the upstream archive it pins by `cabin_artifact::materialize_upstream` - the one upstream
materialization pipeline, which the Cabin that builds the port runs and the hosted registry's
external verifier runs on the same recipe.  What builds is therefore assembled by exactly what
verifies:

1. Fetch the pinned archive.  Published provenance pins a credential-free `https://` URL, and the
   download sends none of the user's.  It follows at most ten redirects, each of which must lead to an
   `https://` URL: upstream release archives commonly hop from a forge (e.g. GitHub) to a CDN, and
   the declared SHA-256 is verified against the final response bytes.  An archive larger
   than 256 MiB is refused, the cap the registry's verifier downloads under
   ([`manifest.md`](manifest.md#packageupstream)).  A failure that may pass - the connection or
   the transfer fails, or the host answers `408`, `429`, `500`, `502`, `503`, or `504` - is
   retried with a warning, three requests in all.  The pauses are about two and then four
   seconds, drawn at random around those, or the host's `Retry-After` in seconds when that is
   longer; a host asking for more than a minute fails the download at once.  A transfer that
   receives nothing for a minute has failed, so a stalled host costs one retry rather than the
   whole download, while a slow transfer that keeps moving runs on.  A missing archive
   (`404` or `410`), any other answer, and bytes that do not hash to the pin fail at once too.
   The download, retries included, gets ten minutes.  A cached archive already hashing to the
   pin short-circuits the download, so repeat invocations stay network-free, and configured
   [mirrors](config.md#upstream) are asked before the URL.  A run that cannot get the archive
   ends with an error whose first line is its code alone:
   `cabin::artifact::upstream_unreachable` for a failure that may pass, after any retries,
   `cabin::artifact::upstream_not_found` for a `404` or `410`, and
   `cabin::artifact::upstream_checksum_mismatch` for bytes that do not hash to the pin.  Any
   other failure to get it is `cabin::artifact::error`.  The first may pass on a later run; the
   second means the archive is gone from the port's URL, which needs maintenance; the third is an
   integrity failure to investigate, never a reason to retry or to change the pin.
2. Verify the archive's SHA-256 against the declaration.
3. Safely extract the archive with the declared `strip-prefix`, under the full
   [extraction safety contract](package-format.md#extraction-safety-contract) - decompression-bomb
   caps, path-traversal protection, duplicate and conflicting entries - applied identically to
   both formats.  An entry whose path, or a directory above it, differs from an earlier entry's
   only by case or Unicode normalization (the paths are equal once case-folded, which also
   equates `ß` with `ss`, and normalized to NFC) is skipped: the first spelling is the one extracted, whether or not the host's filesystem
   tells the two apart.
4. Apply the declared `[[package.upstream.copy]]` steps, placing prebuilt files under their
   build-time names inside the extracted tree.  Paths are matched by their exact spelling on
   every host: `from` names a file of the tree, and `to` replaces a file of that spelling or is a
   path the tree holds under no spelling.
5. Apply the declared `patches` as byte-exact unified diffs.

The recipe's own files then go on top, as [Recipes](artifacts.md#recipes) describes: its patch
files, its build script, and last its `cabin.toml`, so an upstream archive shipping its own root
manifest can never displace the published one.

Every step is declarative: no commands run, and the only inputs are the pinned archive and the
port's own committed files - its `cabin.toml`, its declared patches, and its build script.  The
result is an ordinary Cabin package directory.  A port whose upstream
archive carries documentation or test trees consumers never build lists the paths they need in
[`[package] include`](manifest.md#package) (for example `include = ["include", "src"]`, plus
`"patches"` when it declares patches), which keeps the rest out of the rebuilt tree.

## Cache layout

A build keeps the upstream archive a port pins in Cabin's artifact cache, as
`<cache>/upstream/sha256/<hex>.tar.gz` (or `<hex>.zip` for zip sources), keyed by the declared
SHA-256 ([`artifacts.md`](artifacts.md#cache-layout)).

The cache root resolution follows the documented chain: `--cache-dir` - > `CABIN_CACHE_DIR` - >
`CABIN_CACHE_HOME` - > `$XDG_CACHE_HOME/cabin` - > `$HOME/.cache/cabin`.  The default on a Unix-like
system with no overrides is `$HOME/.cache/cabin/`, so such an archive lives at
`~/.cache/cabin/upstream/sha256/<hex>.tar.gz`.  The cache is shared across projects on the
same machine - content is checksum-addressed, and every entry is re-hashed against the declared
pin before use, so a stale or corrupt entry is a miss, never a substitution.

## What foundation ports are **not**

- Not Cabin's public registry.  Cabin's registry layer is documented in
  [`registry-design.md`](registry-design.md) and evolves independently.
- Not a private metadata dialect.  A port's provenance is the `[package.upstream]` table of the
  manifest reference ([`manifest.md`](manifest.md#packageupstream)), which the hosted registry's
  external verifier checks against the pinned upstream archive.  `cabin publish` and the hosted
  registry accept the table from the `cabin-ports` scope alone, and require it there.
- Not a submission queue.  New foundation ports require a curated review; this directory is
  intentionally small.
- Not a vehicle for binary distribution.  Only source archives are supported.
- Not a license clearance.  A port's `license` is a best effort that no review certifies
  ([`manifest.md`](manifest.md#license)).  The ports' maintainers publish the recipe and answer
  for it; whoever uses or redistributes the package's sources or a build of them meets their
  licenses.
- Not a place for a build script where a manifest can describe the library.  Most ports describe
  a library whose source layout already fits Cabin's target model (a fixed list of sources plus
  include directories), optionally placing a prebuilt file with a static
  `[[package.upstream.copy]]` step or correcting one with a declared byte-exact patch.  A port
  carries a [build script](build-scripts.md), which runs for whoever depends on it, only when that
  model cannot build the library: its upstream build configures or generates what it compiles.
  The script is the port's own file, at the root of the port directory.  Such a port, where systems also
  install the library, links
  [the system's copy](build-scripts.md#a-package-for-a-system-library) by default and builds its
  own sources under a feature named `vendored`; a library a manifest can describe is built from
  its sources, whether or not systems install it.  A port whose upstream archive ships a root
  `build.c` or `build.cpp` deletes that file with a declared patch: Cabin and the verifier
  refuse a build script the upstream tree supplies (`upstream_build_script`).
- Not a variant-selection mechanism.  A published port carries whatever `[features]` its manifest
  declares (`cabin-ports/sqlite3` ships a `single-threaded` feature), but nothing in the port
  vocabulary selects a shared or static build.

## Publishing ports as registry packages

Every port committed to [`cabin-ports/ports`](https://github.com/cabin-ports/ports) is published
as an ordinary registry package under the **`cabin-ports`** scope, as a
[recipe](artifacts.md#recipes) made from the manifest committed in it, by `cabin publish` run from
that repository's workflows ([Publish automation](#publish-automation)).  The rules that manifest
must meet:

- **Identity.**  `cabin-ports/<name>`, declared by the manifest itself, with `<name>` spelled
  exactly as the port directory (`cjson/` declares `cabin-ports/cjson`; the upstream `cJSON`
  spelling stays in the upstream URL and sources).  That repository's CI refuses a manifest whose
  name or version disagrees with its directories.  The published version is the upstream version,
  verbatim.
- **Target keys.**  A target key directly determines its artifact stem, so a port states the
  intended native artifact name directly: `cabin-ports/zlib` keys its sole library target `z`
  (producing `libz.a` / `z.lib`), `cabin-ports/googletest` keys its target `gtest`.  No target
  mangling and no output-name mechanism exist; the key *is* the stem.
- **Links identities.**  A declared [`links`](manifest.md#links) claim is independent of the target
  key.  The two often coincide (`z`, `png`) but need not - `cabin-ports/catch2` keys its target
  `catch2` while claiming `"Catch2"`, upstream's case-sensitive library name.  The
  post-resolution uniqueness check reads the published claims from the index.
- **Provenance.**  A port declares `[package.upstream]`, `[[package.upstream.copy]]`, and
  `[package.upstream].patches` itself and publishes them verbatim, so the hosted registry's
  verifier and each user's Cabin rebuild the same tree from the upstream archive.  The patch
  files themselves ship inside the published recipe at their declared paths.
- **Dependencies.**  A published port names its dependencies as scoped registry packages
  (`cabin-ports/libpng` depends on `"cabin-ports/zlib" = "^1.3"`), and target `deps` references use
  the bare-package shorthand when the dependency exposes exactly one library-like target, or an
  explicit `package:target` selector otherwise.
- **Order.**  The workflows upload a version after what it depends on.

Provenance-shape diagnostics - an unparsable or non-HTTPS URL, a malformed SHA-256, an unsafe
`strip-prefix`, copy, or patch path, an inapplicable patch - come from the manifest parser and the
shared materializer, and are catalogued with [`[package.upstream]`](manifest.md#packageupstream)
itself.

Each version stands alone - published verbatim and verified on its own targets - so two versions of
one port may expose different library targets.  Before it publishes a port, `cabin publish`
rebuilds it from its recipe, as a consumer's build does, and runs its consumer tests
([Port consumer tests](package-format.md#port-consumer-tests)): a generated consumer compiles and
runs `tests/main.cc` and `tests/main.c`, as the languages of their interfaces call for, against
the libraries the port builds by default, at C11 / C++17 moved into the range those interfaces
admit and again at the declared minimum when that is lower (no lower than C11 / C++14 with MSVC),
and each consumer package under `tests/` whose use of the port applies to the build machine is
built and its `test` targets run.  A consumer package is how a non-default feature, or
the port as a [build dependency](dependency-kinds.md#build-dependencies), is checked; a port
without a library needs one.  Packaging copies only the manifest, its declared patches, and its
build script, so `tests/` is never published: editing a test changes no archive bytes.  That
repository's `CONTRIBUTING.md` ("Checks") has the commands that verify a port locally with the
pinned `cabin`.

### Publish automation

The `cabin-ports/ports` workflows run `cabin publish` with a `cabin` built from the Cabin commit
that repository pins.  That pin moves only when a ports maintainer adopts a newer Cabin commit
through a pull request there (that repository's `docs/maintaining.md`, "Cabin revision").  Every
pull request and merge-queue run there runs `cabin publish --dry-run` with no secrets, on Linux,
macOS, and Windows (`ci.yml`), over the ports the change selects: a change inside port version
directories selects those versions, every port that depends on one of them, and what all of
those depend on; a change to nothing but its `README.md`, `AGENTS.md`, `CONTRIBUTING.md`,
`docs/maintaining.md`, and `docs/publishing.md` selects nothing; any other change, the Cabin pin,
the workflows, and a removed version included, selects every port (its `docs/maintaining.md`,
"Selective verification").  Cabin's own CI runs no full-catalog dry-run - its scheduled
real-upstream example tests and benchmarks build only the ports they use - so a Cabin change is
checked against every port only once that pin adopts it: a green Cabin CI run promises nothing
about building every port.

Only `main` publishes, through `publish.yml`, and only to `https://registry.cabinpkg.com` (a run
on any other ref publishes nothing).  Nothing uploads unless that repository's
`PORTS_PUBLISH_ENABLED` variable is exactly `true` (its `docs/publishing.md`, "Enabling and
disabling").  A dispatch in its default mode publishes every port with `--new-revision`, so a
correction to an already-published port reaches the registry at the next such dispatch as a new
packaging revision (below), and a rerun over an unchanged tree changes nothing.  While that
repository's `PORTS_AUTO_PUBLISH` variable is also `true`, a schedule uploads the versions its
receipts log records no upload of, holding back a version whose upload failed and what depends on
it, and never a packaging revision (its `docs/publishing.md`, "Automatic
publishing").  A run first waits for a registry deploy whose Cabin commit contains the pinned one,
so the client never sends metadata the running registry does not accept.  Dispatching with the
`exchange-check` input instead exchanges and immediately revokes a trusted-publishing token,
proving the registered binding end to end while publishing nothing.  Upload jobs are serialized
and queued, never cancelled.  When its upload starts, a default-mode dispatch whose commit is no
longer `main`'s head skips it, and a scheduled run uploads nothing if `main` has changed what it
would upload; a commit landing during the upload itself is not detected (its
`docs/publishing.md`, "Ordering" and "Freshness").  Once that repository's receipts log exists, a
run whose upload failed keeps the log's lock, and nothing uploads again until an operator
reconciles the log (its `docs/publishing.md`, "Failures" and "Reconciling the log").

Verification and upload run in separate jobs (its `docs/publishing.md`, "Execution boundaries").
A job with no OIDC token and no permission to push rebuilds the versions a run would upload and
runs their consumer tests with `cabin publish --dry-run --record`, which writes a
[verification record](package-format.md#verification-records).  The upload job builds nothing and
runs no port code: `cabin publish --verified` stages the same commit again and uploads a version
only as that record lists it, in batches of 50.  Each batch is one invocation, which exchanges the
run's OIDC token for its own short-lived registry token confined to the `cabin-ports` scope and
revokes it, best-effort, on exit (see
[Trusted publishing](remote-registry.md#trusted-publishing); which workflows may exchange is
operator-registered registry data), so no long-lived credential is involved.  The `cabin-ports`
GitHub organization owns that repository and is the registry scope's authority; registered trusted
publishing admits only its `publish.yml` on `main`.

### Packaging revisions

A published version always preserves the upstream version, and the bytes published under it are
immutable.  A packaging-only correction - a manifest fix, a `[[package.upstream.copy]]` addition, a
new or revised patch under `[package.upstream].patches` - therefore reaches the
registry as a new [packaging revision](package-index.md#packaging-revisions) of the same version:
the archive's changed bytes give it a new revision id, and both revisions stay listed and
fetchable.  There is no version-string marker and no sidecar file to maintain; edit the port's
committed `cabin.toml` and merge it.  It publishes verbatim, so a comment is a byte change like
any other.

Consumers are unaffected until they ask to be.  A lockfile that already pins the old revision keeps
resolving its graph and fetching exactly those bytes; a fresh resolution, or an explicit
`cabin update`, picks up the corrected revision.

Because a default-mode dispatch always passes `--new-revision`, the merged change *is* the intent
signal - including an edit to the committed manifest itself, which publishes verbatim.  A correction landing on `main` is by construction a deliberate respin,
and a rerun over an unchanged tree still produces byte-identical archives and stays a no-op.  A
respin may also correct what resolution consumes - the published package's `dependencies`,
`build-dependencies`, `build-script`, `features`, `standards`, or `links`: each revision keeps its
own, so the old revision's pins keep
their graph.  The package's index document then becomes schema 2, which earlier clients refuse
rather than misread.

## The pinned catalog

The repository-root `ports-revision` file pins one commit on the `main` branch of
[`cabin-ports/ports`](https://github.com/cabin-ports/ports) as a test input: the real-upstream
example tests, `cargo perf run --ports`, and `cargo fuzz-seeds` read the ports of that commit, and
neither the `cabin` CLI nor the website reads it.  They take the `ports/` directory of a checkout of
the pinned commit, which must be on `main`:

```console
$ git clone https://github.com/cabin-ports/ports ../cabin-ports
$ git -C ../cabin-ports merge-base --is-ancestor "$(cat ports-revision)" origin/main
$ git -C ../cabin-ports checkout --detach "$(cat ports-revision)"
$ FOUNDATION_PORTS_DIR=../cabin-ports/ports cargo test --test cabin_examples -- --ignored
$ cargo perf run --ports ../cabin-ports/ports
$ cargo fuzz-seeds --ports ../cabin-ports/ports
```

The catalog those consumers see changes only through a pull request that moves the pin to a newer
commit on that repository's `main`.

## Retiring a foundation port

When an upstream project ships and maintains a native `cabin.toml`, the corresponding foundation
port should be retired.  The retirement steps are:

1. Switch downstream `[dependencies]` entries from `"cabin-ports/<name>"` to the appropriate
   `path` / `version` / `workspace` form pointing at the new upstream-maintained package.
2. Delete the `ports/<prefix>/<name>/<version>/` directory.
3. Note the retirement in the relevant release notes.
