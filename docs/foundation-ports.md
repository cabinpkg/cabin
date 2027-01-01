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

Foundation ports help bootstrap the Cabin ecosystem.  Before publishing a package under the
`cabin-ports` scope, the maintainers review it for redistribution permissions and required license
notices.  This review does not guarantee completeness or accuracy.

Before a version is published, it also has to build and pass the port's own [consumer
tests](package-format.md#consumer-tests) on Linux and on macOS, each with the tests that apply
there.  The ports repository's CI runs them on Windows as well.

None of this says anything about later: there is no commitment to maintain a port after publication,
to follow new upstream versions, or to keep a version compatible with future toolchains.  Before you
rely on a port, check the upstream project for newer versions and security fixes.

## Consuming a foundation port

Foundation ports are consumed as ordinary registry packages under the `cabin-ports` scope:

```toml
[dependencies]
"cabin-ports/zlib" = "=1.4.0"

[target.app]
type = "executable"
c-standard = "c11"
sources = ["src/main.c"]
deps = ["cabin-ports/zlib"]
```

Name the port in the `deps` of each target that uses it.  Of a port with several libraries, name the
library too: `"cabin-ports/openssl:ssl"` (see [target references](manifest.md#target-dependencies)).
The dependency key needs quotes (scoped names contain `/`), and the requirement names the plain
upstream version: [packaging revisions](package-index.md#packaging-revisions) are not part of the
version string, and consumers pin them through the lockfile's checksum instead.  Registry
dependencies resolve through the hosted registry by default (no flag; see
[remote-registry.md](remote-registry.md#the-default-registry)).  The hosted registry is in private
alpha: it is restricted to its maintainer, so hosted foundation ports are not available to the
public yet, and resolving one fails with an explanation of that status.  The recipes in
`cabin-ports/ports` stay public, and local builds and local file registries (`--index-path`) are
unaffected.

You can also build a port from a registry on your own machine.  Cabin 0.18.0 cannot read these
recipes, so install Cabin from a [Git checkout](installation.md#git-checkout).  In a checkout of
`cabin-ports/ports`, publish the ports that yours requires, and then the port itself, to a [local
file registry](package-format.md#file-registry-publish).  Then build your project with
`--index-path`.  Its lockfile pins your copies: to change to another registry, run [`cabin
update`](lockfile.md#cabin-update) with that one, and with `--workspace` in a workspace, or [make a
new lockfile](lockfile.md#updating-omitted-pins) if you use ports in tests or optional dependencies.
Publishing a port builds and runs its [consumer tests](package-format.md#consumer-tests) with your
permissions.  They can need more tools than your project, such as a C++ compiler for a C library.  A
recipe in the checkout may not have had the maintainers' [review](#purpose-and-maintenance) yet:
check its license terms yourself.

There is no port-specific dependency form.  A port is an ordinary registry package, and a manifest
that tries to name one specially (`port = true`, `port-path = "..."`) is rejected as an unknown
dependency field.

A port's options are its ordinary [features](features.md), such as `single-threaded` of
`cabin-ports/sqlite3`.  A few ports run a [build script](build-scripts.md) on the machine that
builds them, because upstream's build configures or generates what it compiles, or to find a system
library that no port provides.  OpenSSL's links [the system's
copy](build-scripts.md#a-package-for-a-system-library) by default, and builds its own sources with
the feature `vendored`, which needs `perl` and `make` and works only when you build for Linux or
macOS on x86-64 or AArch64.

## Anatomy of a foundation port

Before you rely on a port, you can read what it builds, and from what: it is an ordinary Cabin
package directory, `ports/<prefix>/<name>/<version>/` in the ports repository.  `<prefix>` is the
first two characters of `<name>`, as in `ports/zl/zlib/1.4.0/`.

| File | Content |
| --- | --- |
| `cabin.toml` | The [manifest](#manifest), with the port's [provenance](#provenance). |
| `patches/` | The unified diffs the manifest declares, if any. |
| `build.c` or `build.cpp` | The [build script](build-scripts.md), if the port has one. |
| `tests/` | The [consumer tests](package-format.md#consumer-tests).  Never published. |
| `package.sha256` | The checksum of the source package the maintainers cleared for publication.  A version without this file is not published. |

### Provenance

Every port declares [`[package.upstream]`](manifest.md#packageupstream): the URL, checksum and
format of the upstream archive, and the steps that turn it into the package's source tree.  Only
packages of the `cabin-ports` scope can be published with this table.  The archive is a `.tar.gz` or
a `.zip`.

### Manifest

A port's `cabin.toml` shows what to write in yours.
[zlib's](https://github.com/cabin-ports/ports/blob/main/ports/zl/zlib/1.4.0/cabin.toml) is typical.

- **Name and version.**  The version is upstream's, spelled as SemVer: zlib's 1.4 is `1.4.0`.  For
  an upstream without releases, it can be the version that the sources state, as asmjit's `1.21.0`,
  or the date of the pinned commit, as stb's `2026.4.15`.  The name can be spelled differently:
  `cabin-ports/cjson` is upstream's cJSON.
- **Targets.**  The key of a library target names the library file that Cabin builds for it: zlib's
  target `z` becomes `libz.a`, or `z.lib` with MSVC, and googletest's is `gtest`.  In your `deps` it
  [picks one library](manifest.md#target-dependencies) of the port.  Two versions of one port may
  have different targets.
- **Native identity.**  A port that builds a well-known native library [claims](manifest.md#links)
  upstream's name for it, so that a program cannot get the library from two packages that claim it.
  An alternative with its own symbols claims its own name: miniz claims `"miniz"`, not `"z"`, so a
  program can use both miniz and zlib.  A header-only port claims nothing.
- **Dependencies.**  The packages that a port requires come from the registry too:
  `cabin-ports/libpng` requires `"cabin-ports/zlib" = "^1.3"`.  Cabin does not install what a port
  takes [from the system](system-dependencies.md).

## Materialization pipeline

Cabin assembles a port's source tree from the upstream archive its manifest pins.  The maintainers
do this before they publish: a published [source package](#publishing-ports-as-registry-packages)
holds the finished tree, so building one downloads nothing from upstream.  A revision published as a
[recipe](artifacts.md#recipes) instead holds the port's own files only.  Then the Cabin that builds
it assembles the tree, and so does the hosted registry's verifier.

1. Get the upstream archive from the cache or a [local index](artifacts.md#recipes), or [download
   it](#downloading-the-archive).
2. Verify its SHA-256 against the manifest.
3. Extract it, removing the declared `strip-prefix`, under the [extraction safety
   contract](package-format.md#extraction-safety-contract).  Symlinks are left out, and so are two
   other kinds of entries.  Where the paths of two entries, or directories above them, differ only
   by case or Unicode normalization, only the first is extracted, on every host.  An entry at or
   below `.git`, `git~1`, or a name whose last extension starts with `gch`, in any letter case, is
   not source.
4. Apply the `[[package.upstream.copy]]` steps, which place a file under another name or [fill a
   template](manifest.md#filling-a-template).
5. Create the declared `empty-files`.
6. Apply the declared `patches`, byte-exact unified diffs.
7. Add the port's own files: its patches, its build script, and last its `cabin.toml`, which
   replaces one that upstream ships.
8. Keep the files that [packaging](package-format.md#include--exclude-policy) the tree would keep.
   A manifest with an [`include`](manifest.md#package) list keeps those files, its `cabin.toml` and
   its build script.

Cabin runs no code from the archive or the port in these steps.  The only inputs are the pinned
archive and the port's own files.  [`[package.upstream]`](manifest.md#packageupstream) has the rules
for each key.

### Downloading the archive

The URL must be `https`, and so must each of the at most ten redirects.  Cabin sends none of your
credentials.  Configured [mirrors](config.md#upstream) are asked before the URL, each once.

An archive may be at most 256 MiB.  The download, retries included, gets ten minutes, and a transfer
that receives nothing for one minute has failed.  Cabin makes up to three requests to the URL, with
a warning before each retry, when the connection or the transfer fails or the host answers `408`,
`429`, `500`, `502`, `503`, or `504`.  It pauses for about two and then four seconds, or for the
host's `Retry-After` in seconds when that is longer.  A host that asks for more than a minute, and
any other failure, ends the download at once.  These limits are for one try: a package that fails
beside others can get [a second one](artifacts.md#cabin-fetch-workflow).

The hosted registry's [verifier](remote-registry.md#the-verifiers-checks) asks no mirrors and gives
each download two minutes at most.  If that fails, a later pass tries again, unless another check
rejects the revision.  One that is still pending after the limit of the
[verification lifecycle](remote-registry.md#verification-lifecycle) is rejected.

The first line of Cabin's own error is its code alone:

| Code | Cause | What to do |
| --- | --- | --- |
| `cabin::artifact::upstream_unreachable` | A failure that may pass, after any retries. | Run the command again later. |
| `cabin::artifact::upstream_not_found` | The host answered `404` or `410`. | The archive is gone from the port's URL, so the port needs maintenance. |
| `cabin::artifact::upstream_checksum_mismatch` | The bytes do not hash to the pin. | Investigate.  Do not retry, and do not change the pin to match. |
| `cabin::artifact::error` | Any other failure. | Read the message. |

## Cache layout

Cabin keeps each upstream archive it downloads in its artifact cache, under the declared SHA-256:
`~/.cache/cabin/upstream/sha256/<hex>.tar.gz` by default on a Unix-like system, or `<hex>.zip`.  All
projects of a user share it.  Cabin hashes an archive again before each use, and one that no longer
matches counts as missing.  [Cache layout](artifacts.md#cache-layout) says how to move the cache.

## What foundation ports are **not**

- **Not a license clearance.**  A port's `license` states upstream's terms on a best-effort basis
  ([`manifest.md`](manifest.md#license)).  Whoever uses or redistributes the sources, or a build of
  them, has to meet their licenses.  The [Usage
  Policy](https://cabinpkg.com/policies#license-information) says what every publisher, the
  maintainers included, is responsible for.
- **Not compared with upstream by the registry.**  A published source package has no
  `[package.upstream]` table to compare with.  That its sources are the reviewed ones rests on the
  ports repository's workflows and its `package.sha256`.
- **Not a submission queue.**  The maintainers choose which libraries become ports.
- **Not binaries.**  Only sources are published.
- **Not a choice of linkage.**  A port has no setting that selects a shared or a static build.

## Publishing ports as registry packages

A port version that the maintainers have cleared can be published as an ordinary package of the
`cabin-ports` scope.  What is published is a source package: the [assembled
tree](#materialization-pipeline), patches applied, with the port's manifest less its
`[package.upstream]` table.  It leaves out the patch files, whose result the tree already holds, and
the `include` entries for files that this removes.

The [consumer tests](package-format.md#consumer-tests) build that package as a registry consumer
does.  They cover the libraries the port builds by default: from C++, unless a library declares that
it has no C++ interface, and from C, if it declares that or a C interface.  A feature that is off by
default, or the port as a [build dependency](dependency-kinds.md#build-dependencies), is tested only
where the port has a consumer package for it.  A port can also be tested with a corrected dependency
that is not published yet, so passing tests do not guarantee that it builds with the revisions that
the registry serves.

### Publish automation

The maintainers publish foundation ports only to `https://registry.cabinpkg.com`, and only from the
`main` branch of [`cabin-ports/ports`](https://github.com/cabin-ports/ports), through the one
workflow that the scope's [trusted publishing](remote-registry.md#trusted-publishing) registration
admits.  In another registry, the name `cabin-ports/...` alone does not show that a package is
theirs.

A version is uploaded only when its archive has the checksum in `package.sha256`, so an archive that
changes needs a new review, and only with a [record](package-format.md#verification-records) that it
built and passed its tests on Linux.  The port's own code runs in those tests and could forge the
record.  An uploaded version can be resolved only after it passes the registry's own
[verification](remote-registry.md#verification-lifecycle).

### Packaging revisions

The bytes published under a version never change.  A correction to the packaging, such as a manifest
fix or a new patch, is published as a new [packaging revision](package-index.md#packaging-revisions)
of the same upstream version, and the old revision stays listed.

- Your lockfile pins one revision by its checksum, so a correction does not change your build.
- To take a correction, run [`cabin update`](lockfile.md#cabin-update), with the same `--index-path`
  or `--index-url` as your builds if they use one.  The update can also move the port to a newer
  version that your requirement allows (with `=1.4.0` it stays at that version), and your other
  dependencies too.  For a port in your own `[dependencies]`, `cabin update --package
  cabin-ports/<name>` updates that port, and moves another package only if it has to.  In a
  workspace, add `--workspace` to either.  Both leave out dev dependencies and disabled optional
  ones: see [updating omitted pins](lockfile.md#updating-omitted-pins).  A project without a
  lockfile gets the current revision.
- A [vendor directory](vendoring-offline.md) holds only the revisions you had.  Run the update
  against the registry, in every project that [shares the
  directory](vendoring-offline.md#several-projects-in-one-directory).  Then repeat the `cabin
  vendor` command that made it, without `--frozen` or `--offline` but with the same selection: it
  can delete what you do not select.
- A correction may also change the port's dependencies, features, language standards, `links` or
  build script.  Each revision keeps its own, so an older pin still resolves as it did.  An [older
  Cabin](package-index.md#package-file-shape) may refuse the package's index instead.
- If the registry [blocks the old archive](package-index.md#sparse-http-index), a new download of it
  fails.  A cached copy that matches the checksum still works.
- A correction does not lift a version's yank.  `cabin update` fails when every version that your
  requirement allows is yanked, while your lockfile keeps working.

## Retiring a foundation port

A port should be retired once its upstream project ships and maintains its own `cabin.toml`.  To
move, replace `"cabin-ports/<name>"` with upstream's package in your dependency tables, in the
`deps` of your targets, and in your `[features]`.
