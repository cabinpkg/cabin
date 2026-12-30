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

## Purpose and maintenance

Foundation ports are meant to bootstrap the Cabin ecosystem.  Each version is verified when it is
[published](#publishing-ports-as-registry-packages): the maintainers review its sources for
distribution, and it has to build and pass the port's own
[consumer tests](package-format.md#consumer-tests).  That says nothing about later: there is no
commitment to maintain a port after publication, to follow new upstream versions, or to keep a
version compatible with future toolchains.  Before you rely on a port, check the upstream project
for newer versions and security fixes.

## Consuming a foundation port

Foundation ports are consumed as ordinary registry packages under the `cabin-ports` scope:

```toml
[dependencies]
"cabin-ports/zlib" = "=1.4.0"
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
directory when it has tests.  A version cleared for publication also has a `package.sha256`.

```
ports/<prefix>/<name>/<version>/
  cabin.toml - the manifest: scoped identity,
                   [package.upstream] provenance, and the
                   upstream sources described as Cabin targets
  patches/    - optional unified-diff files declared by
                   [package.upstream].patches
  build.c     - optional build script (or build.cpp)
  package.sha256 - the checksum of the source package, once the
                   maintainers have cleared it; never published
  tests/      - consumer tests and consumer packages
                   `cabin publish` runs before it publishes;
                   never published
```

`<prefix>` is the first two characters of `<name>`, as in `ports/zl/zlib/1.4.0/`.

The manifest's identity must agree with the directory layout: `<name>/` fixes `[package].name` at
exactly `cabin-ports/<name>`, so the directory is itself a valid package name, and `<version>/`
fixes `[package].version`; that repository's CI refuses a manifest that disagrees.  A port depends
on registry packages only: packaging refuses a path dependency, as for any package
([Package validation](package-format.md#package-validation)).

### Provenance

Every port declares [`[package.upstream]`](manifest.md#packageupstream): the pinned archive URL,
its algorithm-prefixed checksum, the container format, an optional `strip-prefix`, declarative
`[[package.upstream.copy]]` placements and template fills, declared `empty-files`, and declared
`patches`.  There is no port-specific provenance vocabulary - that table is the whole of it, and
[`manifest.md`](manifest.md#packageupstream) is its normative reference.

Zip support exists for upstreams whose only official release artifact is a zip (miniz's
amalgamation, for example); prefer `.tar.gz` when the upstream publishes one.

### Manifest

[`ports/zl/zlib/1.4.0/cabin.toml`](https://github.com/cabin-ports/ports/blob/main/ports/zl/zlib/1.4.0/cabin.toml)
is a typical port manifest: the pinned upstream archive, the package identity and
[`license`](manifest.md#license), an [`include`](manifest.md#package) list that keeps upstream's
`contrib/` out of the package, one `library` target keyed `z` that compiles zlib's C sources with
the archive root on the include path and claims the `"z"` [`links`](manifest.md#links) identity,
and the defines its sources need on each platform.  [Publishing ports as registry
packages](#publishing-ports-as-registry-packages) gives the rules a port manifest must meet.

## Materialization pipeline

A port is a [recipe](artifacts.md#recipes): its source tree is assembled from the upstream archive
it pins by Cabin's one upstream materialization pipeline.  The
[source package](#publishing-ports-as-registry-packages) the ports' maintainers publish holds the
tree Cabin's code assembled this way, so building it downloads nothing from upstream.  For a
revision published as a recipe instead, the Cabin that builds it and the hosted registry's external
verifier run the pipeline:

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
   tells the two apart.  An entry at or below `.git`, `git~1`, or a name whose last extension starts with `gch` (in any
   letter case) is left out as well: a submodule marker or a stray build product in a release is
   not source.
4. Apply the declared `[[package.upstream.copy]]` steps, placing prebuilt files under their
   build-time names inside the extracted tree, or a template filled from a step's `fill` table.
   Paths are matched by their exact spelling on every host: `from` names a file of the tree, and
   `to` replaces a file of that spelling or is a path the tree holds under no spelling.
5. Create the declared `empty-files` with zero bytes: each must be a path the tree holds under no
   spelling, below no regular file, and below no directory the tree spells differently.
6. Apply the declared `patches` as byte-exact unified diffs.

The recipe's own files then go on top, as [Recipes](artifacts.md#recipes) describes: its patch
files, its build script, and last its `cabin.toml`, so an upstream archive shipping its own root
manifest can never displace the port's.

Every step is declarative: no commands run, and the only inputs are the pinned archive and the
port's own committed files - its `cabin.toml`, its declared patches, and its build script.  The
result is an ordinary Cabin package directory.  A port whose upstream
archive carries documentation or test trees consumers never build lists the paths they need in
[`[package] include`](manifest.md#package) (for example `include = ["include", "src"]`, plus
`"patches"` when it declares patches), which keeps the rest out of the rebuilt tree.

### Configured headers

A header that upstream's CMake build configures from a template - a version string, a few
`#cmakedefine` switches - is filled by a copy step rather than written out in a patch.
Suppose a library's build configures `src/config.h` from these lines of `src/config.h.in`:

```c
#define SAMPLE_VERSION "@PROJECT_VERSION@"
#cmakedefine HAVE_STRNLEN
#cmakedefine HAVE_QSORT_R
```

A port fills them with one step:

```toml
[[package.upstream.copy]]
from = "src/config.h.in"
to = "src/config.h"
fill = { PROJECT_VERSION = "1.0.3", HAVE_STRNLEN = true, HAVE_QSORT_R = false }
```

The rebuilt tree's `src/config.h` then reads `#define SAMPLE_VERSION "1.0.3"`,
`#define HAVE_STRNLEN`, and `/* #undef HAVE_QSORT_R */`.  When a later upstream template
adds a placeholder the table does not fill, or no longer uses a key, the rebuild fails and names
it, so an upgrade revisits the table.  [Filling a template](manifest.md#filling-a-template) is the
reference.

## Cache layout

Rebuilding a port keeps the upstream archive it pins in Cabin's artifact cache, as
`<cache>/upstream/sha256/<hex>.tar.gz` (or `<hex>.zip` for zip sources), keyed by the declared
SHA-256 ([`artifacts.md`](artifacts.md#cache-layout)).

By default on a Unix-like system ([cache location](artifacts.md#cache-layout)), such an archive
lives at
`~/.cache/cabin/upstream/sha256/<hex>.tar.gz`.  The cache is shared across projects on the
same machine - content is checksum-addressed, and every entry is re-hashed against the declared
pin before use, so a stale or corrupt entry is a miss, never a substitution.

## What foundation ports are **not**

- Not Cabin's public registry.  Cabin's registry layer is documented in
  [`registry-design.md`](registry-design.md) and evolves independently.
- Not a private metadata dialect.  A port's provenance is the `[package.upstream]` table of the
  manifest reference ([`manifest.md`](manifest.md#packageupstream)), which `cabin publish` and the
  hosted registry accept from the `cabin-ports` scope alone.  A source package no longer has the
  table, so the registry does not compare its sources with upstream's: that they are the reviewed
  ones rests on that repository's workflows and its `package.sha256`.
- Not a submission queue.  New foundation ports require a curated review.
- Not a vehicle for binary distribution.  Only source archives are supported.
- Not a license clearance.  A port's `license` is a best effort that no review certifies
  ([`manifest.md`](manifest.md#license)).  Before publishing a version, the ports' maintainers
  review its files for permission to redistribute them and for the license texts and notices that
  must accompany them.  That review relies on what upstream states and can miss something.  The
  [Usage Policy](https://cabinpkg.com/policies#license-information) says what every publisher, the
  maintainers included, is responsible for.  Whoever uses or redistributes those sources or a build
  of them meets their licenses.
- Not a place for a build script where a manifest can describe the library.  Most ports describe
  a library whose source layout already fits Cabin's target model (a fixed list of sources plus
  include directories), optionally placing a prebuilt file with a static
  `[[package.upstream.copy]]` step, filling a [configured header](#configured-headers) with one,
  or correcting one with a declared byte-exact patch.  A port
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

A port version committed to [`cabin-ports/ports`](https://github.com/cabin-ports/ports) is
published as an ordinary registry package under the **`cabin-ports`** scope once the maintainers
have reviewed its complete sources for distribution.  What is published is a source package: the
tree the port's recipe [rebuilds](#materialization-pipeline), patches applied, with the port's
manifest less its `[package.upstream]` table.  That repository's `tools/prepare-source` makes it,
and its workflow uploads it with `cabin publish` ([Publish automation](#publish-automation)).  The
rules a port's manifest must meet:

- **Identity.**  `cabin-ports/<name>` and the upstream version, spelled as SemVer (zlib's 1.4 is
  `1.4.0`), fixed by the port's directories ([Anatomy](#anatomy-of-a-foundation-port)): `cjson/`
  declares `cabin-ports/cjson`, and the upstream `cJSON` spelling stays in the upstream URL and
  sources.
- **Target keys.**  A target key directly determines its artifact stem, so a port states the
  intended native artifact name directly: `cabin-ports/zlib` keys its sole library target `z`
  (producing `libz.a` / `z.lib`), `cabin-ports/googletest` keys its target `gtest`.  No target
  mangling and no output-name mechanism exist; the key *is* the stem.
- **Links identities.**  A library port claims the native identity it embodies with
  [`links`](manifest.md#links), judged against upstream conventions and only where a real native
  library exists.  The claim is independent of the target key: the two often coincide (`z`,
  `png`) but need not - `cabin-ports/catch2` keys its target `catch2` while claiming `"Catch2"`,
  upstream's case-sensitive library name.  Header-only ports claim nothing, and an alternative
  implementation with its own symbol namespace claims its own identity (`miniz` claims `"miniz"`,
  not `"z"`: its objects export miniz's own symbols, not zlib's).  The post-resolution uniqueness check reads
  the published claims from the index.
- **Provenance.**  A port declares `[package.upstream]`, `[[package.upstream.copy]]`, and
  `[package.upstream].patches` itself, and its sources are rebuilt from them alone.  The source
  package leaves out the table and the patch files, whose result its tree already holds.
- **Dependencies.**  A published port names its dependencies as scoped registry packages
  (`cabin-ports/libpng` depends on `"cabin-ports/zlib" = "^1.3"`), and target `deps` references use
  the bare-package shorthand when [it means the library they need](manifest.md#target-dependencies),
  or an explicit `package:target` selector otherwise.
- **Order.**  The workflows upload a version after what it depends on.

Provenance-shape diagnostics - an unparsable or non-HTTPS URL, a malformed SHA-256, an unsafe
`strip-prefix`, copy, empty-file, or patch path, an inapplicable patch - come from the manifest parser and the
shared materializer, and are catalogued with [`[package.upstream]`](manifest.md#packageupstream)
itself.

Each version stands alone, verified on its own targets, so two versions of one port may expose
different library targets.  That repository's CI has `cabin publish --dry-run` rebuild a port from
its recipe and run its consumer tests.  For a version cleared for publication, it runs them again on
the source package.  The tests are a `tests/main.c` or `tests/main.cc` for each interface language
of the libraries the port builds by default, and the consumer packages under `tests/` that apply to
the build machine, which is how a non-default feature, or the port as a
[build dependency](dependency-kinds.md#build-dependencies), is checked
([Consumer tests](package-format.md#consumer-tests)).  `tests/` is never published: editing a test
changes no archive bytes.

### Publish automation

Official foundation ports are published only by the `cabin-ports/ports` repository's
`publish.yml` workflow on `main`, the one publisher the `cabin-ports` scope's
[trusted publishing](remote-registry.md#trusted-publishing) registration admits, and only to
`https://registry.cabinpkg.com`.  The `cabin-ports` GitHub organization owns that repository and
is the scope's authority.  No long-lived credential is involved: each run exchanges its GitHub
OIDC token for short-lived registry tokens confined to the `cabin-ports` scope.

Verification and upload run in separate jobs.  A job with no registry credential makes the source
packages from the pinned upstream archives.  Another without one builds each version a run would
upload, runs its consumer tests, and writes a
[verification record](package-format.md#verification-records) through `cabin publish`'s
`--dry-run --record <path>` options.  The upload job builds nothing and runs no port code: through
the `--verified <path>` option, it uploads a version only as that record lists it, and only when the
archive has the checksum in the version's `package.sha256`.  A change to the archive therefore needs
a new review before it can be published.  An uploaded port then still passes the
registry's own [verification](remote-registry.md#verification-lifecycle) before it becomes
resolvable.

### Packaging revisions

A published version always preserves the upstream version, and the bytes published under it are
immutable.  A packaging-only correction that changes the source package - a manifest fix, a
`[[package.upstream.copy]]` addition, a new or revised patch under `[package.upstream].patches` -
therefore reaches the registry as a new
[packaging revision](package-index.md#packaging-revisions) of the same version: the archive's
changed bytes give it a new revision id, and both revisions stay listed.  A comment in
a port's `cabin.toml` can reach the published one, so editing it can be such a change too.

A lockfile that pins the old revision keeps its graph and requires exactly those bytes.
If the registry [blocks the old archive](package-index.md#sparse-http-index), a new download
fails.  Cabin can still reuse a cached copy that matches the checksum.  A fresh resolution
or an explicit [`cabin update`](lockfile.md#cabin-update) picks up the correction if it
selects that version.  A correction does not lift a version's yank.

A respin may also correct what resolution consumes - the published package's `dependencies`,
`build-dependencies`, `build-script`, `features`, `standards`, or `links`: each revision keeps its
own, so the old revision's pins keep their graph.  The package's index document then becomes
schema 2, which earlier clients refuse rather than misread.

## Retiring a foundation port

When an upstream project ships and maintains a native `cabin.toml`, the corresponding foundation
port should be retired.  Switch downstream `[dependencies]` entries from `"cabin-ports/<name>"` to
the appropriate `path` / `version` / `workspace` form pointing at the new upstream-maintained
package.
