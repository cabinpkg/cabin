# Source Artifacts

Cabin downloads the source archive of each registry package, checks its SHA-256, and keeps the
archive and its extracted files in a cache.  This page describes the archives, the cache, and `cabin
fetch`, which fills the cache without building.

## Source archive format

Every registry package source archive must be a `.zip` whose root contains the package's
`cabin.toml`.  `cabin package` produces archives in exactly this shape.  See
[`package-format.md`](package-format.md) for the producer contract, including the determinism rules
and the include / exclude policy.  `cabin publish --registry-dir` writes those archives into a local
file registry under
`<registry>/archives/<scope>/<name>/<scope>-<name>-<version>-<revision>.zip` (publish
requires a scoped name; the trailing segment is the
[packaging revision](package-index.md#packaging-revisions)), matching what the artifact fetcher
reads back; see [`registry-design.md`](registry-design.md).

```
fmt-10.2.1-0123456789abcdef.zip
|-- cabin.toml
|-- include/
|   `-- fmt.h
`-- src/
    `-- fmt.cc
```

Rules:

- the archive root must contain a file named `cabin.toml`;
- the extracted manifest's `[package].name` must equal the resolved package name;
- the extracted manifest's `[package].version` must equal the resolved package version;
- archives whose root is a single top-level directory are **not** supported - `cabin.toml` must sit
  at the very top.

Anything else is an error, such as ``source archive for `fmt 10.2.1` does not contain cabin.toml at
its root`` or `` source archive for `fmt 10.2.1` contains package `fmt 10.1.0` ``.

## Index reference

In the local JSON index, each [packaging revision](package-index.md#packaging-revisions) of a
version carries a [`source` block](package-index.md#source-artifact) that names its archive,
alongside the archive's `checksum`.

`checksum` is the `sha256:<hex>` digest of that revision's archive bytes, and its leading 16 hex
characters are the revision id.  A version needs at least one revision before Cabin can fetch or
build it.  Cabin fetches the revision that the lockfile pins, else the version's current one.

## Recipes

A revision whose `source` has `"type": "recipe"` stores a recipe in place of the package's source
tree: the package's `cabin.toml`, which declares
[`[package.upstream]`](manifest.md#packageupstream), the patch files that table lists, and the
package's root `build.c` or `build.cpp` when it has one.  The archive follows the format above, and
its `checksum` - the digest the lockfile pins - is the recipe's.  Each of those files is the one
spelled exactly so: `Build.c` is not a build script on any host, and of two entries that differ
only by case or Unicode normalization the first is the one extracted, as for an
[upstream archive](foundation-ports.md#materialization-pipeline).

A recipe holds no other file, and only a recipe declares `[package.upstream]`.  Cabin refuses a
`recipe` whose archive holds anything else, and refuses an `archive` whose manifest declares
`[package.upstream]`.  The checksum a lockfile pins therefore pins which of the two the archive is,
whatever an index calls it.

Cabin rebuilds the source tree on the machine that builds the package:

1. Find the upstream archive the manifest pins: in the cache, else at
   `upstream/sha256/<hex>.<format>` under the root of a local index, else by downloading the pinned
   URL as [`foundation-ports.md`](foundation-ports.md#materialization-pipeline) step 1 describes.
   Wherever the bytes come from, they enter the cache only once they hash to the pinned SHA-256.
2. Extract the archive and apply the declared `strip-prefix`, `copy` steps (filling the templates
   of those with a `fill` table), `empty-files`, and patches, through the same pipeline.
3. Refuse a root `build.c` or `build.cpp` that the upstream archive, a copy step, an empty file, or
   a patch supplied: a build script is a file of the recipe.
4. Place the recipe's patch files, its build script, and last its `cabin.toml` in the tree.  The
   manifest replaces a root `cabin.toml` the upstream archive ships; a directory of that name, or
   another spelling of it, is refused.
5. Keep the files `cabin package` would archive from that tree - the manifest's
   [`include`](manifest.md#package) applies - and require what packaging requires: every declared
   source and patch is among them.

`--offline` never downloads, so the upstream archive has to be in the cache or in a local index.
`cabin vendor` copies a recipe as it is, and its upstream archive to `upstream/sha256/` of the
vendor directory ([`vendoring-offline.md`](vendoring-offline.md#what-cabin-vendor-produces)).

## Cache layout

All projects of a user share one cache, by default `~/.cache/cabin/` on a Unix-like system:

```
<cache>/
  archives/
    sha256/
      <hex>.zip
  sources/
    sha256/
      <hex>/
        cabin.toml
        include/
        src/
  upstream/
    sha256/
      <upstream hex>.tar.gz
  recipes/
    sha256/
      <hex>/
        cabin.toml
        include/
        src/
  index/
    <hex>/
      config.json
      packages/
```

- The archive cache key is the lower-case hex of the archive's SHA-256.
- The source cache key is the same hex; the extracted tree lives at `sources/sha256/<hex>/`.
- The tree rebuilt from a [recipe](#recipes) lives at `recipes/sha256/<hex>/` instead, under the
  recipe archive's hex.  The upstream archive it pins is kept under that archive's own SHA-256 and
  declared format (`.tar.gz` or `.zip`), and is hashed again before each use.
- Cabin saves HTTP index documents at `index/<hex>/` under the SHA-256 of the effective index
  URL. [Repeat builds](package-index.md#when-builds-contact-the-registry) and
  [offline runs](package-index.md#offline-and-frozen-runs) can reuse them.
- If a cached archive's bytes still hash to the expected value, it is reused as-is.
- Cabin reuses an extracted source tree when the `<hex>.ok` file beside it marks extraction as
  complete and its `cabin.toml` validates against the resolved package name and version.  If either
  check fails, `--frozen` stops with an error.  Without `--frozen`, Cabin tries to rebuild the tree.

Cabin does not check the other extracted files on reuse.  If a file is missing or damaged, wait
until the cache is idle and remove the tree's `<hex>.ok` file.  Repeat the command that needs the
package with the same cache and features.  If you used `--frozen`, replace it with
`--locked --offline` to let Cabin use the cached archive without changing the lockfile or
contacting the registry.

The cache directory is `--cache-dir <path>`, else `CABIN_CACHE_DIR`, else
[`[paths] cache-dir`](config.md#paths), else the per-user cache home: `CABIN_CACHE_HOME` used
verbatim, or the platform user cache directory with a `cabin` suffix
([`environment-variables.md`](environment-variables.md#read-side-variables)).

An empty or relative `XDG_CACHE_HOME` counts as unset.

Cabin creates, reads, and writes no cache entry through a symlink below the cache directory, in
any cache, your own included: the `sha256` directories, each archive and source tree, and its `.ok`
and `.lock` files.  It fails instead.  The saved index documents follow the same rule, except that a
run with the network only warns that it cannot save them, and one without it fails only when it
[needs the document](package-index.md#offline-and-frozen-runs).  To keep part of a
cache on another disk, put the whole cache there with `--cache-dir`, `CABIN_CACHE_DIR`, or
`CABIN_CACHE_HOME`.  Links inside an extracted source tree are not checked.

Cabin removes each `..` from the cache directory's path together with the name before it, and uses
the result.  The directory itself may be a link, or be reached through one, with one exception.  If
the path passes through the workspace root, or, for a relative `--cache-dir`, `CABIN_CACHE_DIR`, or
`CABIN_CACHE_HOME`, through the current directory, then nothing below that may be a symlink.
`cabin publish` verifies packages from a temporary directory and fetches upstream archives for them
outside any workspace, so only the current-directory rule applies to the cache it uses.  A project's
own config needs [`[trust]`](config.md#trust) for some
directories ([`[paths]`](config.md#paths)).

## HTTP artifact downloads

A command that fetches packages from an HTTP index, such as `cabin fetch --index-url <url>`, uses
the same artifact cache.
1. Cabin resolves each version's `source.path` into an absolute URL and rejects it unless it stays
   on the same origin as the package metadata URL and contains no `userinfo` credentials.  A
   registry that declares `dl` then serves that path from its `dl` host
   ([`package-index.md`](package-index.md#sparse-http-index)).
2. Cabin requests an archive only when the cache lacks it.  A download that is cut off, exceeds 64
   MiB, or does not hash to the indexed checksum is an error and leaves nothing in the cache but the
   download's lock file.  Extraction into `<cache>/sources/sha256/<hex>/` then follows the local
   path.

## Checksum verification

Cabin hashes every archive it reads, from the cache, a local index or the network, and compares it
with the expected `sha256` digest.  An archive enters the cache only when they match; otherwise the
run fails with `checksum mismatch for ...: the archive does not hash to sha256:...`.  For a recipe's
upstream archive the code is `cabin::artifact::upstream_checksum_mismatch`, but when a
[mirror](config.md#upstream) serves the wrong bytes, Cabin warns and asks the next source.

A damaged archive in the cache is fetched again, or with `--frozen` counts as not cached.  A command
that needs only a recipe's source tree, such as `cabin fetch`, reads the upstream archive to
assemble that tree: while the tree is intact, it does not notice that the archive is damaged or
gone.  A command that needs the archive itself, such as `cabin vendor`, always reads it.

There is no way to skip this check.

## Safe extraction

Cabin treats every archive as hostile.  It refuses links and special files, paths that leave the
target directory, duplicate files, and archives over its size and entry limits, and never leaves a
partly extracted source tree.  Symlinks in the upstream archive of a [recipe](#recipes) are left out
instead.  See the [extraction safety contract](package-format.md#extraction-safety-contract).

Errors look like `` refusing to extract unsafe archive entry `../escape.txt` `` or `` refusing to
extract unsupported archive entry `evil` ``.

## `cabin fetch`

```sh
cabin fetch \
  [--manifest-path <path>] \
  [--index-path <path> | --index-url <url>] \
  [--cache-dir <path>] [--offline] \
  [--include-dev] [--features <names>] [--all-features] [--no-default-features] \
  [--locked | --frozen] \
  [--format human|json]
```

To prepare an offline build or test, [select the same packages and features](vendoring-offline.md#selection).
Add `--include-dev` for test and example dependencies. The JSON `packages` array lists the
artifacts for this selection, including cache hits. The lockfile may also retain other pins.

`cabin fetch` resolves dependencies as [`cabin resolve`](lockfile.md#cabin-resolve) does and updates
`cabin.lock` unless `--locked` or `--frozen` forbids it.  It then downloads, checks and extracts
what the cache lacks, and prints the packages.  `-v` also reports each archive's checksum match on
stderr.

### `cabin fetch` workflow

```sh
# Fetch every resolved registry package: write cabin.lock, verify
# checksums, copy archives into the cache, and extract sources.
cabin fetch --manifest-path app/cabin.toml --index-path index

# Use a non-default cache directory.
cabin fetch --manifest-path app/cabin.toml --index-path index --cache-dir /tmp/cabin-cache

# CI mode: require existing cache + lockfile; refuse to populate.
cabin fetch --frozen --manifest-path app/cabin.toml --index-path index
```

`cabin build` accepts the same index, `--cache-dir`, `--locked`, and `--frozen` flags and fetches in
the same way before it builds, except that with an HTTP index it can [skip the
requests](package-index.md#when-builds-contact-the-registry).  See [`lockfile.md`](lockfile.md) for
the `--locked` / `--frozen` contract.

Cabin fetches up to four packages at once.  When one fails beside others, for any reason but a wrong
checksum, Cabin tries it a second time on its own, with the limits and retries of a first try.
Cabin stops at the first package that still fails, and reports that error.  When `cabin publish`
verifies several packages at once, it fetches the dependencies of each package one at a time.

### `--frozen`

`--frozen` does not write the lockfile and does not populate the artifact cache.  Already-cached,
already-extracted artifacts may be reused.  If a required archive or source tree is not already
cached, the run fails with ``cannot fetch artifact for `fmt 10.2.1` because --frozen was specified
and the artifact is not cached``.

With an HTTP index, `--frozen` reads the
[copy that an earlier run saved](package-index.md#offline-and-frozen-runs), as `--offline` does.

To run frozen from a [vendor directory](vendoring-offline.md) with an empty cache, use
`--locked --offline` instead: it fills the cache from the vendor directory.

## Limitations

Source-artifact fetching does **not** support:

- Git / OCI / GHCR transports;
- a binary artifact cache or remote build cache;
- artifact signing or trust configuration.

See [`registry-design.md`](registry-design.md#out-of-scope) for what else is out of scope.
