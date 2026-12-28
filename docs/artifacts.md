# Source Artifacts

Cabin source-artifact fetching takes a resolved package set plus an index that points at source
archives.  It verifies SHA-256 checksums, copies archives into a checksum-addressed cache, safely
extracts them, validates the extracted manifests, and feeds the result into the build planner.

Local indexes provide a filesystem path, and the sparse HTTP client streams the archive into the
same verifier and extractor.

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

Any deviation produces a clear error such as `source archive for `fmt 10.2.1` does not contain
cabin.toml at its root` or `source archive for `fmt 10.2.1` contains package `fmt 10.1.0``.

## Index reference

In the local JSON index, each [packaging revision](package-index.md#packaging-revisions) of a
version carries a `source` block alongside its `checksum`:

```json
"source": {
  "type": "archive",
  "path": "../archives/fmt/fmt-10.2.1-0123456789abcdef.zip",
  "format": "zip"
}
```

| Field | Allowed values | Description |
| --- | --- | --- |
| `type` | `"archive"`, `"recipe"` | What the archive holds: the package's source tree, or a [recipe](#recipes) for it. |
| `format` | `"zip"` | Zip archive. |
| `path` | non-empty string | Filesystem path to a file inside the index root.  Relative paths resolve against the directory containing the `<package>.json` index file. |

`checksum` is the `sha256:<hex>` digest of that revision's archive bytes, and its leading 16 hex
characters are the revision id.  A version `cabin fetch` or `cabin build` is asked to materialize
must carry at least one revision; resolver-only fixtures may omit the axis entirely.  Which revision
is fetched comes from the lockfile's pin, falling back to the version's current one.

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

Cabin uses a user-global checksum-addressed cache by default (`~/.cache/cabin/` on a Unix-like
system; see the precedence chain below):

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

Cabin's cache home fallback is XDG-native: Cargo's `$CARGO_HOME` model is not used.  Standard XDG
environment variables follow the XDG spec - empty or relative `XDG_CACHE_HOME` is treated as unset
and the `$HOME/.cache` fallback applies.

The default on a Unix-like system with no overrides is `~/.cache/cabin/`.  The cache is shared
across projects on the same machine - content is checksum-addressed, so identical downloads
materialize at the same on-disk path regardless of which project triggered them.

Cabin creates, reads, and writes no cache entry through a symlink below the cache directory, in
any cache, your own included: the `sha256` directories, each archive and source tree, and its `.ok`
and `.lock` files.  It fails instead.  The saved index documents follow the same rule, except that a
run with the network only warns that it cannot save them.  To keep part of a cache on another disk,
put the whole cache there with `--cache-dir`, `CABIN_CACHE_DIR`, or `CABIN_CACHE_HOME`.  Links
inside an extracted source tree are not checked.

Cabin removes each `..` from the cache directory's path together with the name before it, and uses
the result.  The directory itself may be a link, or be reached through one, with one exception.  If
the path passes through the workspace root, or, for a relative `--cache-dir`, `CABIN_CACHE_DIR`, or
`CABIN_CACHE_HOME`, through the current directory, then nothing below that may be a symlink.
`cabin publish` verifies packages from a temporary directory and fetches upstream archives for them
outside any workspace, so only the current-directory rule applies to the cache it uses.  A project's
own config needs [`[trust]`](config.md#trust) for some
directories ([`[paths]`](config.md#paths)).

## `cabin fetch` workflow

```sh
# Fetch every resolved registry package: write cabin.lock, verify
# checksums, copy archives into the cache, and extract sources.
cabin fetch --manifest-path app/cabin.toml --index-path index

# Use a non-default cache directory.
cabin fetch --manifest-path app/cabin.toml --index-path index --cache-dir /tmp/cabin-cache

# CI mode: require existing cache + lockfile; refuse to populate.
cabin fetch --frozen --manifest-path app/cabin.toml --index-path index
```

`cabin build --index-path <path>` accepts the same `--cache-dir`, `--locked`, and `--frozen` flags.
With versioned dependencies the build path runs the same fetch pipeline, then plans and runs a
unified build over local and registry packages.  See [`lockfile.md`](lockfile.md) for the `--locked`
/ `--frozen` contract.

## HTTP artifact downloads

`cabin fetch` and `cabin build` use the same artifact cache with `--index-url <url>`.
When an archive needs downloading, Cabin checks both its location and its contents.

1. The HTTP index loader resolves each version's `source.path` into an absolute URL and rejects the
   result unless it stays on the same origin as the package metadata URL and contains no `userinfo`
   credentials.  A registry that declares `dl` then serves that path from its `dl` host
   ([`package-index.md`](package-index.md#sparse-http-index)).
2. Cabin requests an archive only when the cache lacks it.  The response is
   written to a staging file beside `<cache>/archives/sha256/<hex>.zip` while its SHA-256 is
   computed, so memory use does not grow with the archive, and the file is renamed into place
   only when the digest matches.  A download that is cut off, exceeds 64 MiB, or does not hash to
   the indexed checksum is an error and leaves nothing in the cache but the download's lock file.  Extraction into
   `<cache>/sources/sha256/<hex>/` then follows the local path.

An archive whose SHA-256 is already present in the artifact cache is verified and reused; it is
neither read again from a local source path nor requested again over HTTP.

## Checksum verification

Cabin always hashes the archive bytes it reads:

- on a cache hit, the cached archive is hashed and compared against the expected `sha256` digest
  before being reused;
- on a cache miss (and not `--frozen`), the source archive is copied into a randomly named staging
  file beside `<hex>.zip` while being hashed, and renamed into place only when the bytes match the
  expected digest.  The staging file belongs to that one run alone, so a concurrent run populating the
  same entry from a different source cannot alter the bytes that were verified.  On a mismatch the
  staging file is discarded and the run fails with `checksum mismatch for ...: the archive does not
  hash to sha256:...`.

There is no way to skip checksum verification.

## Safe extraction

Source archives are extracted with fail-closed rules, on the assumption that the archive is
hostile.  The full contract - what is rejected, the named limits, and the atomicity guarantee - is
[`package-format.md`](package-format.md#extraction-safety-contract).  In summary:

- entries with absolute paths, `..` components, or destinations escaping the source directory are
  rejected;
- only `Regular` files and `Directory` entries are written to disk; symlinks, hard links, char/block
  devices, fifos, sparse, and continuation entries are rejected with a clear error; GNU long-name,
  GNU long-link, and pax extension records are read as part of the entry they describe, and pax
  global headers are skipped;
- duplicate destinations, over-long paths, entries conflicting with a parent directory, and headers
  whose declared size disagrees with the archive's bytes are rejected;
- decompressed bytes, entry count, path length, and buffered tar metadata are each capped, so a
  decompression bomb cannot exhaust disk or memory;
- symlinks are never followed; nothing is written outside the destination directory;
- the tree is extracted into a sibling scratch directory and renamed into place only once it
  extracts and validates, so a rejected archive leaves no partial source tree.

Errors look like `refusing to extract unsafe archive entry `../escape.txt`` or `refusing to extract
unsupported archive entry `evil``.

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

Behavior:

1. Load manifest / workspace.
2. Resolve versioned dependencies with the same lockfile-aware semantics as `cabin resolve`.
3. Write or update `cabin.lock` unless `--locked` or `--frozen` forbids it.
4. For each resolved registry package, build a fetch entry from the pinned revision's `source` and
   `checksum` in the index.
5. Verify checksums and copy archives into the cache.
6. Safely extract sources into the cache and validate each extracted package's `cabin.toml`.
7. Print the fetched packages.  `-v` also reports each archive's checksum match on stderr.

`cabin build --index-path <path>` runs the same pipeline before planning the build.

### `--frozen`

`--frozen` does not write the lockfile and does not populate the artifact cache.  Already-cached,
already-extracted artifacts may be reused.  If a required archive or source tree is not already
cached, the run fails with `cannot fetch artifact for `fmt 10.2.1` because --frozen was specified
and the artifact is not cached`.

With an HTTP index, `--frozen` reads the
[copy that an earlier run saved](package-index.md#offline-and-frozen-runs), as `--offline` does.

To run frozen from a [vendor directory](vendoring-offline.md) with an empty cache, use
`--locked --offline` instead: it fills the cache from the vendor directory.

## Limitations

Source-artifact fetching does **not** support:

- Git / OCI / GHCR transports;
- a binary artifact cache or remote build cache;
- artifact signing or trust configuration.

See [`registry-design.md`](registry-design.md) for what is deferred and what is out of scope.
