# Package Archive And Canonical Metadata

`cabin package` and `cabin publish --dry-run` run the same staging pipeline:

1. Validate the package's `cabin.toml`.
2. Walk the source tree under the include / exclude policy.  A package that declares
   [`[package.upstream]`](manifest.md#packageupstream) is archived as a
   [recipe](artifacts.md#recipes) instead: its `cabin.toml`, the patches the manifest declares and
   its root build script, and nothing else of the directory.
3. Build a deterministic `.zip` archive whose root holds `cabin.toml`.
4. Compute the archive's SHA-256 digest.
5. Generate the canonical per-version JSON metadata that a registry derives its index entry from.
6. Write both files into `--output-dir` (default `dist/`).

`cabin publish --dry-run` adds a "no registry was modified" report.  The dry-run path writes to
**no registry**: nothing is uploaded, no registry mutation happens, and `cabin publish` without
`--dry-run` exits with a clear error unless a local `--registry-dir` is provided or, behind
`-Z remote-registry`, an HTTP index source is in effect
([`remote-registry.md`](remote-registry.md)).

## Source archive format

Archives are zip files in the [strict zip archive profile](archive-format.md), conforming to the
extractor contract:

- the archive root contains a file named `cabin.toml`;
- only regular files are emitted (directories are implied, never stored); symlinks, hard links, and
  other non-file entries are rejected with a clear error;
- all entry paths are relative; a path containing `..`, an absolute path, one that would escape the
  package root, or a non-portable component (`\`, `:`, a control character, `< > " | ? *`, a
  trailing dot or space, a reserved Windows device name, or another name in the
  [portability set](archive-format.md)) is rejected;
- an archive holds at most 10 000 files, each at a path of at most 256 bytes, the limits every
  [extraction](#extraction-safety-contract) applies: `cabin package` and `cabin publish` refuse a
  package past either.

The default `<output-dir>/<stem>-<version>.zip` filename is conventional - the stem flattens a
scoped name (`fmtlib/fmt` -> `fmtlib-fmt`) so the file stays self-identifying; the in-archive path
layout is what registries and extractors care about.

## Extraction safety contract

Cabin downloads registry archives, verifies their SHA-256 against the lockfile or index, and
extracts them.  Extraction assumes the archive is **hostile**.  The trust model is bidirectional:
the hosted registry inspects what it serves (see
[`remote-registry.md`](remote-registry.md#the-verifiers-checks)), but a client also talks to
third-party registries, local file registries, and — if a registry were ever compromised — to an
attacker.  The rules below are the ones that *must* hold, because the client cannot assume a
well-behaved registry.  They are not gated behind any `-Z` flag.

An archive is refused, with a typed error naming the offending entry, when any entry:

| Rejected | Why |
| --- | --- |
| has an absolute path, a `..` component, or a joined destination outside the target | directory traversal |
| is not a regular file or a directory | symlinks, hard links, devices, fifos, and sparse entries can redirect writes outside the target or materialize special files.  Foundation ports opt into *skipping* symlink entries (never materializing them); see [`foundation-ports.md`](foundation-ports.md) |
| resolves to a destination another entry already claimed | a duplicate would silently "last-win", so the bytes a reviewer read are not the bytes the build gets |
| is a regular file that another entry uses as a parent directory (`foo` plus `foo/bar`) | no consistent extraction exists |
| declares a header `size` that disagrees with the bytes the archive holds | a short read would silently truncate a source file |
| (tar) carries a global PAX `path` or `size`, or one that differs from the name or size read, a `GNU.sparse.` record, a PAX key starting with a space or tab, a `path`, `size` or sparse record read after a fragment that does not parse, a global header between a record and its file, a long-name or PAX record in neither GNU nor ustar format, or a `ustar` header with a prefix and a version other than `00` | tar readers disagree on the name or extent of what follows |
| (tar) is not a regular file yet declares a size | readers disagree on where the next entry starts |
| contains a component that a Windows filesystem aliases to a different destination — a trailing `.`, a leading or trailing space, a `:` (drive or NTFS alternate-data-stream separator), or a reserved DOS device name (`NUL`, `CON`, `COM1`, the superscript `COM¹`/`LPT²` forms, …) | two such entries collide, or the write routes to a device instead of a file.  Rejected on every platform so a Linux-built archive cannot smuggle them to a Windows client.  Case-only collisions (`a.c` vs `A.C`) are the one alias *not* rejected — they would refuse archives legitimate on case-sensitive Linux, and both entries still land inside the target (content confusion, not escape) |
| contains a component that is `.git` or `git~1` (any ASCII case), has an extension starting with `gch`, has the form of an 8.3 short name, or holds a code point HFS+ ignores ([portability set](archive-format.md)) | an extracted tree is not a Git repository, carries no precompiled header, and names each file once.  In a recipe's upstream archive, `.git` and precompiled header entries are left out instead |

Every extraction is bounded by these named limits:

| Limit | Value | Bounds |
| --- | --- | --- |
| entry path length | 256 bytes | per-entry allocation, and nesting depth transitively |
| entry count | 10 000 | inodes materialized from cheap-to-ship headers |
| directory count | 10 000 | the directories entry paths make, listed as entries or only implied; a recipe's copy steps, empty files, and patches count toward it |
| per-entry decompressed bytes | 256 MiB | one bomb entry |
| aggregate decompressed bytes | 1 GiB | total disk written |
| whole decompressed stream | `min(max(32 x compressed size, 64 MiB), 1 GiB + framing)` (a zip omits `+ framing`) | amplification: a small download cannot inflate toward the absolute cap.  The 64 MiB floor exists because small legitimate archives can exceed the ratio: in either format, repetitive sources such as a generated table compress hundreds of times over, and a tar.gz also counts its mostly-zero framing in the decompressed stream, so a small tar.gz of tiny files can exceed the ratio on framing alone |
| tar framing and metadata records | 4 KiB x the entry count (40 MiB) | **memory**.  The tar reader buffers a GNU long-name or PAX record in full before the entry it decorates, and therefore before any type or path check can reject it |

These rules refuse the common ambiguities; they do not promise that every tar tool unpacks an
accepted archive into the same tree.  A tree rebuilt from an upstream archive is what Cabin reads,
so a review of one inspects that tree rather than another tool's unpacking of the archive.

One duplicate shape is deliberately *not* caught: two entries whose paths differ only by case
(`foo.c` and `FOO.c`).  They are distinct files on a case-sensitive filesystem, and rejecting them
would refuse archives that are legitimate on Linux; on a case-insensitive filesystem (the default
on macOS and Windows) the second overwrites the first.  Both still land inside the extraction
target, so this is a content-confusion hazard, not a containment one.  The upstream archive a
package pins is extracted differently, because its tree is rebuilt on more than one host and has to
come out the same on each: an entry whose path, or a directory above it, differs from an earlier
entry's only by case or Unicode normalization (the paths are equal once case-folded, which also
equates `ß` with `ss`, and normalized to NFC) is skipped, so the first spelling is the one extracted
([`foundation-ports.md`](foundation-ports.md#materialization-pipeline)).

The caps are enforced against the bytes actually decompressed, never the sizes an archive's headers
claim.  The byte caps are a *consumer* contract: `cabin package` enforces the entry count, the directory count, and
the path length and none of the others, so a pathological hand-built source tree (a 300 MiB file,
or sources that compress a thousand times over) can produce an archive that this extractor — and
the registry verifier — rejects.  What is guaranteed is that
every archive produced from a *conventional* source tree passes with wide margin: a real C/C++
package sits orders of magnitude below every limit.

Extraction is atomic within a run.  The tree is built in a sibling scratch directory reserved for the
build and renamed into place only after it extracts and validates.  A rejected archive therefore leaves
no partial source tree, no completion marker, and no scratch directory behind.  This is the
guarantee that matters for the hostile-archive threat model, and it holds regardless of concurrency.

Builds of one cache entry take turns, by threads of one process or by processes sharing the cache,
and so do downloads of one archive: each holds a lock file beside the entry (`<entry>.lock`, left in
place) while it builds or downloads, and one that waited takes the entry an earlier one completed
instead of building or downloading it again.  On a file system
without file locks only the builds of one process take turns; those of processes sharing the cache
do not: each builds its own scratch tree, and one that finds the entry completed meanwhile takes it.
Otherwise one wins the rename; the loser's rename fails, it discards its scratch, and it surfaces
the error so its caller retries (finding the winner's now-complete entry on the retry).  A torn interleaving there can still leave
a completion marker beside a directory another build was rebuilding or removing, which deleting the
entry recovers; no hostile archive escapes through it.

Zip archives - the registry package format, and some foundation-port upstreams - obey the same
rules, including the header-size and duplicate checks and the whole-stream ratio cap above, which
bounds the total decompressed size of all entries together on top of the per-entry caps.  The symlink and
special-file rejections apply to zip exactly as to tar, driven by the Unix mode field of the
central-directory record; an entry without mode bits is a directory or a regular file by its name.  No two entries may share file data, so the compressed
bytes decompressed never exceed the archive.  A zip reader holds its central directory in memory, at
many times its size on disk, so reading it is limited to 10 MiB; the archive file itself is capped at
the aggregate limit.
A zip with a ZIP64 end record is refused: nothing within the entry and size caps needs one.
So is one whose last end record is incomplete or does not directly follow its central directory;
the last end-record signature in the file counts, one inside the archive comment included.

The "whole decompressed stream" cap and the framing/metadata budget apply to the bytes the tar
reader actually pulls.  A valid tar ends at its terminator, and the reader stops there, so content
appended *after* the terminator is neither decompressed nor materialized — the client does not
inspect it (the hosted verifier does, since it is checking archives it will serve). This is why the
cap bounds real memory and disk regardless of any trailing bytes.

## Determinism

The same logical input always produces byte-identical archives, on any platform: entries are
sorted by path, and the timestamps, permission bits, and other bytes the archive profile leaves
open are fixed, so the archive embeds nothing about when or where it was built.  The profile's
[Determinism](archive-format.md#determinism) section lists every pinned field.

`cabin package` re-running with identical input leaves the files as they are, because the on-disk
artifact already matches what the current run would produce.  If the on-disk archive or metadata file
has different bytes the run fails with `output file already exists with different bytes`; remove the
file and re-run.

## Include / exclude policy

By default Cabin considers every regular file under the package root except for these fixed
exclusions.  An ignored, untracked input can stop packaging, as described below.

| Excluded | Reason |
| --- | --- |
| `.git/`, `.hg/`, `.svn/` | VCS state. |
| `.git` files | The marker of a submodule or linked worktree (also `git~1`, and any letter case). |
| `.cabin/` | Package-local Cabin caches plus the typed `.cabin/config.toml` file (config patches and `[source-replacement]` declarations live here).  Local config is *user policy*, not package source spec, so it never enters published archives.  See [`config.md`](config.md) and [`patch-overrides.md`](patch-overrides.md). |
| `build/` | Default `cabin build` output directory. |
| `dist/` | Default `cabin package` output directory. |
| `node_modules/` | Convention for JavaScript-style dependencies. |
| `.DS_Store` | macOS Finder metadata. |
| `compile_commands.json` | Generated tooling index. |
| `build.ninja` | Generated Ninja build file. |
| `cabin-toolchain.json` | Toolchain identity stamp written beside `build.ninja`. |
| `cabin.lock` | Generated lockfile. |
| `credentials.toml` | Cabin registry bearer credentials. This filename is matched case-insensitively and excluded anywhere in the tree, including when `CABIN_CONFIG_HOME` points inside a package root. |

Cabin matches directory names anywhere in the tree.  It skips the `.git` marker in a nested
checkout.  The checkout’s source files are still candidates for the archive.

A manifest can narrow the walk with [`[package] include`](manifest.md#package): the archive then
holds the root `cabin.toml`, the root [build script](build-scripts.md) (`build.c` or `build.cpp`)
when there is one, and only the files at or below a listed path, matched by whole path
components and exact spelling (`include` matches neither `includes/` nor `Include/`).  The walk
never enters a directory outside the list and skips every unlisted entry, so nothing outside the
listed paths can refuse the package, while the exclusions above still apply inside them.  An entry that matches no file, and a list that leaves out
a declared source or patch, fail staging.  For a [recipe](artifacts.md#recipes) the list cuts the
tree rebuilt from it instead: staging refuses only a list that leaves out a declared patch, and an
entry that matches no file or a declared source the tree lacks is refused where the tree is rebuilt.

With no `include` entries, `cabin package` and `cabin publish` refuse to archive an **untracked**
file that matches the repository's `.gitignore` rules or local `.git/info/exclude`.  They name up
to five such files.  This check also runs for `--dry-run` and `--no-verify`.  One refusal stops
the whole publish batch before Cabin writes or uploads any archive.

For example, to keep a local `.env` out of the archive and ship a generated header, add
`include = ["src", "generated/version.h"]` to `[package]` in `cabin.toml`.  List every other
input you need too.  A listed directory includes its ignored descendants, so name individual
files when only some belong in the package.  Inspect the ZIP from `cabin package` before publishing.

Ignore rules never remove files from the archive.  Tracked files remain eligible even when a
pattern matches them.  When the repository ignores the package directory itself or one of its
parents, only rules that independently match files or directories **inside** the package count.
Global Git ignore rules do not count.

For default selection, Cabin runs `git ls-files` for inputs in a Git checkout.  Each input uses
its nearest checkout, including a nested repository in an otherwise non-Git project.  Git can
warn and skip an unreadable ignore file, so Cabin stops if Git fails or writes to stderr.
Check that Git is on `$PATH` and can read the index and ignore rules without warnings, or set
`include`.  Files outside any checkout, explicit selections and recipes need no Git lookup.

A `.cabinignore` file format is **not** part of the current local archive format.

## Package validation

Before archive bytes are written, the packager validates:

- the manifest parses;
- the selected package's manifest resolves to a file named `cabin.toml` and contains a `[package]`
  table.  At a workspace root without that table, [select a member](workspaces.md#per-command-notes)
  with `cabin package --package <name>`.
- the package name follows the [package name grammar](manifest.md#package): a bare `name` or a
  scoped `<scope>/<name>` with exactly one `/`.  Bare names stage locally but cannot be published -
  `cabin publish` (including `--dry-run`) rejects them with a diagnostic showing the `name = "..."`
  line to change;
- no declared dependency uses `path = "..."`, itself or through `{ workspace = true }`.  Path
  dependencies are not publishable and produce `cannot package path dependency `foo`; path
  dependencies are not publishable`;
- when the package is itself a workspace root, no `[workspace.dependencies]` path leads outside the
  package, whether or not the package uses the entry: the archived `cabin.toml` keeps that table;
- no declared dependency uses `{ workspace = true }` without workspace context.  A workspace member
  is packaged as resolved within its workspace, so the inherited requirement is baked into the
  canonical metadata and the archived `cabin.toml` is normalized: `{ workspace = true }` dependency
  entries are rewritten to the literal requirement string from `[workspace.dependencies]`, in the
  workspace root's original spelling.  Sibling keys such as `features` are preserved, and the
  `features` and `default-features` of the shared entry are written out.  An entry left with only a
  requirement collapses to the bare-string form (`fmt = ">=10 <11"`).  For a package outside any
  workspace, `cabin package` errors with `dependency 'foo' uses workspace = true, but package metadata
  was generated without workspace resolution`;
- no `[package]` field uses `{ workspace = true }` without workspace context.  With workspace
  context, the inherited value is baked into the canonical metadata and the marker-bearing fields in
  the archived `cabin.toml` are rewritten to their resolved literals (see
  [`language-standards.md`](language-standards.md) and
  [Workspace package fields](workspaces.md#workspace-package-fields)).  For a package outside any
  workspace, a marker-bearing manifest errors with `` `cxx-standard` uses workspace = true, but
  package metadata was generated without workspace resolution``;
- target source paths stay inside the package root (lexically - `..` walking is rejected).  Target
  `include-dirs` are held to the same rule earlier, when the manifest loads, so every consumer of a
  published package gets it too and not only its publisher.
- the manifest does not declare a `[patch]` table.  Patches are local development policy; `cabin
  package` returns `package "<name>" declares a [patch] table; patches are local development policy
  and not publishable.  Remove the [patch] table from this manifest before packaging, or move the
  patches to a .cabin/config.toml file.` See [`patch-overrides.md`](patch-overrides.md);
- an optional `[package.upstream]` table, when present, already passed the manifest parser's
  provenance rules (credential-free HTTPS URL, `sha256:`-prefixed 64-hex `checksum`, `"tar.gz"` /
  `"zip"` format,
  single-component `strip-prefix`, canonical portable copy paths and valid `fill` tables, safe
  non-conflicting `patches` and `empty-files` entries - see [`manifest.md`](manifest.md#packageupstream)); packaging carries it into the
  canonical metadata (the URL in its normalized serialization) and never fetches it.  Every
  declared `patches` entry must additionally name a file of the package directory that
  `[package] include`, when the manifest has one, keeps - the patch
  files ship inside the recipe and stay in the tree rebuilt from it - or staging fails with
  `manifest declares upstream patch <path> but the package archive would not contain it`; and each
  such file must be at most 1 MiB (the same cap the verifier applies), or staging fails with
  `upstream patch <path> is <n> bytes; at most <limit> are supported`.

The two workspace-marker rewrites above (dependency entries and `[package]` fields) are the only
case where an archived `cabin.toml` differs from the on-disk bytes; packaging a workspace-inheriting
member produces an archive byte-identical to a literal-declaring twin.  The rewrite ends lines with
LF and writes a shared [standard alias](language-standards.md#accepted-values) as the standard it
stands for (`c90` as `c89`).

Symlink / hard-link / unsupported file-type errors are raised later, during archive enumeration:

- `refusing to package symlink `<path>` because symlinks are not supported`
- `refusing to package `<path>` because only regular files and directories are supported`

If the archive enumeration yields no `cabin.toml` at the root the run fails with `package archive
would not contain cabin.toml`.  Every target source must be a file the enumeration collected, so a
source that is absent, or that sits under an excluded directory such as `build/`, fails staging with
`target "<name>" declares source <path> but the package archive would not contain it` instead of
publishing a version the registry verifier rejects as `missing_source`.  A recipe's sources are in
the upstream archive, which packaging never fetches, so they are checked where the tree is rebuilt.

## Canonical metadata

```json
{
  "schema": 1,
  "name": "fmt",
  "version": "10.2.1",
  "dependencies": {
    "cabin-ports/zlib": ">=1.2.0, <2.0.0"
  },
  "dev-dependencies": {
    "cabin-ports/googletest": "^1.17"
  },
  "build-dependencies": {
    "cabin-ports/re2c": "^4"
  },
  "features": {
    "default": ["simd"],
    "features": { "simd": [], "ssl": [] }
  },
  "yanked": false,
  "checksum": "sha256:<archive-sha256>",
  "source": {
    "type": "archive",
    "path": "../archives/fmt/fmt-10.2.1-0123456789abcdef.zip",
    "format": "zip"
  }
}
```

| Field | Description |
| --- | --- |
| `schema` | Always `1`. |
| `name`, `version` | From `[package].name` and `[package].version`. |
| `dependencies` | Normal-kind versioned registry dependencies (`[dependencies]`).  Path / workspace dependencies cause validation to fail before metadata is generated. |
| `dev-dependencies` *(optional)* | `[dev-dependencies]` versioned dependencies.  Omitted when empty. |
| `build-dependencies` *(optional)* | `[build-dependencies]` versioned dependencies.  Omitted when empty. |
| `target` *(optional, per-entry)* | Canonical inner-expression form of a `cfg(...)` predicate copied from `[target.'cfg(...)'.<kind>]`.  Present on entries declared under a target table; absent otherwise.  The wrapping `cfg(...)` is implicit.  See [`target-dependencies.md`](target-dependencies.md). |
| `features` *(optional)* | The package's `[features]` declarations.  Omitted from the JSON when no features are declared. |
| `toolchain` *(optional)* | The workspace root's `[toolchain]` plus any `[target.'cfg(...)'.toolchain]` overrides, exactly as written in the manifest.  Environment- or CLI-derived selections are deliberately not written here.  Omitted when no `[toolchain]` table was declared.  See [`toolchains.md`](toolchains.md). |
| `build` *(optional)* | The package's `[profile]` plus any general `[target.'cfg(...)'.profile]` and named `[target.'cfg(...)'.profile.<name>]` overrides.  Named entries carry an optional profile-name discriminator.  Omitted when empty. |
| `compiler_wrapper` *(optional)* | The workspace root's `[build] compiler-wrapper` declaration, written as the typed compiler-wrapper request. Environment- or CLI-derived wrapper selections are deliberately not written here. Omitted when no wrapper was declared. See [`compiler-cache.md`](compiler-cache.md). |
| `links` *(optional)* | Declared per-target [`links`](manifest.md#links) claims, as a `{ "<target>": "<identity>" }` map sorted by target name.  A pure projection of the manifest so index consumers can run the post-resolution uniqueness check without downloading the archive.  Omitted when no target declares one. |
| `upstream` *(optional)* | The manifest's `[package.upstream]` provenance declaration: `url` (in its normalized `url`-crate serialization - lowercased scheme and host), the upstream archive's algorithm-prefixed `checksum` (distinct from the document's own published-archive `checksum` below), `format`, optional `strip-prefix`, the `patches` list, the `empty-files` list, and the `copy` steps, each `from`, `to`, and a `fill` object with its keys sorted, omitted for a plain copy (`patches`, `empty-files`, and `copy` are each omitted when empty; `patches` then `empty-files` render between `strip-prefix` and `copy`: in the manifest, both plain keys must precede the `copy` tables).  What a [recipe](artifacts.md#recipes) is rebuilt from; the hosted registry's external verifier rebuilds it the same way ([`remote-registry.md`](remote-registry.md#the-verifiers-checks)).  Omitted when the manifest declares none. |
| `license` *(optional)* | The manifest's [`license`](manifest.md#license) SPDX expression, exactly as written.  Omitted when the manifest declares none, which only local staging with `cabin package` allows: every publish requires it ([`manifest.md`](manifest.md#license)). |
| [Catalog fields](manifest.md#catalog-fields) *(optional)* | Individual top-level keys with the manifest spelling.  Links are normalized.  File references name files in this ZIP. |
| `build-script` *(optional)* | The [build script](build-scripts.md) in the archive's root, `"build.c"` or `"build.cpp"`.  Omitted when the archive holds none.  A package whose root holds both is not packaged. |
| `yanked` | Always `false` from `cabin package`. |
| `checksum` | `sha256:<hex>` digest of the archive bytes the run produced.  Its leading 16 hex characters are the [packaging revision](package-index.md#packaging-revisions) this document describes. |
| `source.type` | `"recipe"` when the manifest declares `[package.upstream]`, otherwise `"archive"`. |
| `source.format` | Always `"zip"`. |
| `source.path` | File-registry relative reference: `../archives/<name>/<name>-<version>-<revision>.zip` for a bare name, `../../archives/<scope>/<name>/<scope>-<name>-<version>-<revision>.zip` for a scoped one (the index document nests one scope directory deeper, and the filename embeds the scope and the packaging revision).  Dry-run staging records this value for parity with the package-index `source` block.  It does not publish that path. |

The metadata document is rendered with `serde_json::to_string_pretty` in struct-declaration order,
dependencies sorted by name, and a trailing newline.  Repeated runs over the same input produce the
same bytes.

## CLI surface

```sh
cabin package \
  [--manifest-path <path>] \
  [--output-dir <path>] \
  [--format human|json]
```

Default `--manifest-path` is `cabin.toml`, default `--output-dir` is `dist`, default `--format` is
`human`.  A default `dist` that is a symlink is refused; to write through one, name it with
`--output-dir`.

```sh
cabin publish --dry-run \
  [--manifest-path <path>... | --manifest-path-file <path>] \
  [--output-dir <path>] \
  [--no-verify | [--consumer-tests <path>] [--record <path>] [--keep-going] [--fetch-first]] \
  [--format human|json]
```

Same defaults.  `--manifest-path-file` names the manifests of a batch, one path a line, in place
of repeated `--manifest-path`, for a batch no command line has room for.  Unlike `cabin package`,
every `cabin publish` first builds the staged archive
([Publish verification](#publish-verification)).  `cabin publish` without `--dry-run`, without `--registry-dir`, and without an
effective HTTP index source exits with a clear error naming both options.  Behind
`-Z remote-registry`, an HTTP index source (`--index-url` or the `[registry] index-url` config
setting) publishes the same staged bytes remotely; see
[`remote-registry.md`](remote-registry.md).

## Output layout

```
dist/
  <stem>-<version>.zip
  <stem>-<version>.json
```

`<stem>` is the bare name, or `<scope>-<name>` for a scoped package - the two files always sit flat
in the output directory.

`cabin publish --registry-dir` refuses a symlink at `packages/`, `archives/`, and every index and
archive path below them that it reads or writes.  The registry directory may itself be one.

Re-running with identical input is idempotent: if the on-disk file already matches the current run's
bytes, the file is left alone and the run succeeds.  If the bytes differ, the run fails with `output
file already exists with different bytes`; the user is expected to remove the file and re-run.

## File-Registry Publish

File-registry publish runs on top of the same staging pipeline.  `cabin publish --registry-dir
<path>` stages the same archive bytes and canonical metadata as `cabin package`, then writes the
archive and an index entry derived from the metadata into a local file registry.  The registry layout is described in
[`registry-design.md`](registry-design.md), and how a per-package index file differs from the
canonical metadata in [`package-index.md`](package-index.md#relationship-to-cabin-package).

Behavioral notes specific to registry publish:

- Registry packages are always scoped: the publish is rejected (before any lint or write) when the
  `[package]` name has no `<scope>/` prefix, with a diagnostic showing the `name = "..."` line to
  change.  Local-only builds and path dependencies keep bare names.
- Published packages always declare a license: the publish is rejected at the same point when the
  manifest has no [`[package] license`](manifest.md#license).  Local-only builds, path
  dependencies, and `cabin package` may omit it.
- [`[package.upstream]`](manifest.md#packageupstream) belongs to the `cabin-ports` scope: the
  publish is rejected at the same point when a package of another scope declares it.
  `cabin package` stages it.
- `source.path` in the registry's package index file is the registry-relative reference described
  above, regardless of what the dry-run metadata happened to carry.  The registry crate normalizes
  this so static sparse-HTTP serving can read the same layout without rewriting.
- The immutable unit is `(name, version, revision)`.  Republishing byte-identical bytes is a no-op
  onto the recorded revision; changed bytes for an already-published version require
  `--new-revision`.  A respin may change `dependencies`, `build-dependencies`, `build-script`, `features`, `standards`, or `links`;
  every superseded revision keeps resolving as it was published.  See
  [`package-index.md`](package-index.md#packaging-revisions).
- Existing artifact bytes are never silently overwritten; if an artifact file is present without a
  matching index entry, the publish run refuses.

## Publish verification

Before `cabin publish` writes a registry entry, the files of a dry-run, or an upload, it builds
every package of the invocation from the archive it staged, or tests it through its
consumers ([below](#consumer-tests)), as it does every port.  The archive is extracted into a
temporary directory outside the checkout and built there with the default target selection of
`cabin build`, so a file the archive lacks fails the publish however complete the checkout is.  The
packages of one invocation verify side by side, as many at once as the user's configuration sets
[build jobs](environment-variables.md#build-jobs-cabin_build_jobs-and---jobs) (one per CPU when it
sets none), each in build directories of its own; each of their builds runs as many jobs as it
would alone, but under a load limit of the CPU count, on Windows just under one more (Ninja's `-l`,
tuned for Ninja 1.12 or later; on Windows an older Ninja seldom holds back).  Each build applies its
own limit; Cabin sets no job limit shared by them all.  A package's consumer
tests run one at a time.  With more than one at once, what each verification prints comes in one
piece once it is done, and a failure whose diagnostic does not name its package is preceded by a
line that does.  A failed build publishes nothing, of any package of the invocation.

A dry-run starts no package after the first that fails, lets those under way finish, and fails
with the first of them in the invocation's order, unless `--keep-going` is given; it then
verifies the other packages, after the packages of the invocation they depend on.  A package is
skipped when one of its dependencies names a package of the invocation that failed or was
skipped, whatever version it would resolve to; optional and platform-specific dependencies count,
dev-dependencies do not, and a published package in between is not looked through, so a package
behind one is verified, and fails, instead.  It ends by listing each package that failed, with
the code of its error (`no code` when there is none), and each that was skipped, and fails.
Nothing is written, the `--record` file included, unless every package verified.

A [port](#consumer-tests) otherwise downloads the upstream archive it pins when its turn to be
verified comes, so one that cannot be had may fail a long batch at its end.  With `--fetch-first`,
a dry-run puts the upstream archive of every port of the invocation in the artifact cache the
user's configuration names before it verifies any package, and the verifications then read that
cache; a consumer package whose own `.cabin/config.toml` names another cache still downloads into
it.  An archive the cache already holds is not downloaded.  Each other is downloaded as a build
downloads it ([mirrors](config.md#upstream) first, then its URL, under the retries and limits of
the [materialization pipeline](foundation-ports.md#materialization-pipeline)), once for the ports
that declare the same URL, checksum, and format.  Ports that pin the same bytes at different URLs
are downloaded separately, so with a cold cache and no mirror every declared URL is asked.  Up
to eight archives download at once, four of them from one host, going by the hosts of the
declared URLs.  A failed archive stops none of the others.  When any failed, nothing is
verified: the dry-run reports each failure, lists every port whose archive failed with the code
of its error, a line for each as `--keep-going` lists a package that failed, and fails.
[Offline](environment-variables.md), an archive the cache lacks is such a failure, even where a
build would find the tree it rebuilt from that archive still in the cache.  Packages the ports
depend on in the registry are still fetched as their builds need them.

- No test target of the package is built or run, and dev-dependencies are not resolved.  With
  `--consumer-tests <path>`, a directory relative to that of each manifest, every package of the
  invocation is verified by [consumer tests](#consumer-tests) instead of a build alone.
- Registry dependencies are read from the registry the publish targets: the `--registry-dir`
  registry, the remote registry, or - for `--dry-run` without `--registry-dir` - the index source a
  build of the package reads.  A `--registry-dir` the publish is about to create holds nothing, so
  a package published into it can depend only on packages of the same invocation.
- The packages of one invocation (repeated `--manifest-path`, the lines of a
  `--manifest-path-file`, or a workspace selection), which
  may not name one version twice, are verified together: a dependency on another package of the invocation resolves to the archive the
  invocation staged, never to a version the registry already serves under that name.
- The archive carries neither the project's `.cabin/config.toml` nor its `cabin.lock`, so of the
  configuration only the user's files apply, and no lockfile pins a version.  `[patch]` entries
  there are not applied.  `[source-replacement]` has its usual part in choosing the registry when
  the command line names none - the remote registry a publish targets, the index a `--dry-run`
  reads - and no other: the build reads the registry so chosen, or the one the command line
  names, as it is.
- The package's [build script](build-scripts.md) and those of its dependencies are built and
  run, as in any build.
- A package `cabin build` refuses to build as it stands - one without a target, or whose every
  target requires a feature outside the default set - fails this step.
- `--no-verify` skips the build and nothing else: the rules of
  [File-Registry Publish](#file-registry-publish) and the
  [publish checks](language-standards.md#publish-checks) still apply.  A package that declares
  `[package.upstream]` cannot skip it.

### Consumer tests

`--consumer-tests <path>` verifies a package through packages that depend on it, built against the
staged archive as a registry consumer builds it.  Keep the directory out of the published files
where a consumer has no use for it.

A package that declares [`[package.upstream]`](manifest.md#packageupstream) - a
[foundation port](foundation-ports.md) - is always verified this way, by default with the `tests/`
directory beside its manifest.  It is published as a [recipe](artifacts.md#recipes), which holds
no source tree and does not carry its tests, so they build what the recipe rebuilds: the upstream
archive it pins, read from the artifact cache or downloaded, with its patches and `include`
applied.

- A generated consumer depends on exactly the staged version and builds every target the package
  builds by default.  For the libraries among them it compiles the directory's `main.cc` as a C++
  test program, unless every one declares `interface-cxx-standard = "none"`, and its `main.c` as a C
  test program when one declares an `interface-c-standard` other than `"none"` or no C++ interface.
  Each program links the libraries with an interface in its language and is compiled at C11 /
  C++17, moved into the range their declared interfaces admit, and again at the least level that
  range admits when that is lower, since the package claims every level from its declared minimum.
  `cl.exe` has no `/std:` flag below C11 / C++14, so with an MSVC-dialect compiler that second
  compile is at least C11 / C++14.  A library whose public dependency requires more declares that
  requirement, or the build refuses the consumer.  A file the package's libraries need that is
  missing, or one they do not need, fails the publish.
- Each directory in it that holds a `cabin.toml`, other than a dotfile, is a consumer package: its
  root package must depend on the tested package and have a `test` target, and those `test` targets
  are built and run as `cabin test --package <root>` runs them, with no `cabin.lock` of its own;
  its other workspace members are not tested.  One whose dependency on the tested package does not
  apply on the build machine is skipped; one that does not build it - its dependency on it optional
  and left off - or builds another version of it, or a local copy of a package of the invocation,
  fails the publish.
- The tests run as `cabin test` runs them, unconfined, with the access of whoever publishes.  A
  test can read what the process that runs it can, so a package they verify reaches a
  [remote registry](remote-registry.md), whose upload needs a credential, only through a
  [verification record](#verification-records).
- Every test runs, one at a time; a non-zero exit fails the publish, and so does a test still
  running after `--test-timeout <SECONDS>`.  At least one test must run, so a package without a
  library needs a consumer package that runs on the build machine.

### Verification records

Verification runs code a credential should not be exposed to, so it can run apart from the upload.
`cabin publish --dry-run --record <path>` writes a JSON record of what it verified, and
`cabin publish --verified <path>` uploads to a [remote registry](remote-registry.md) without
building, testing or downloading anything.  The upload stages every package again from its own
sources and uploads only when the record lists each one with what it stages:

- the checksum of its archive and of its canonical metadata;
- a digest of the directory of [consumer tests](#consumer-tests) that verified it, if any, so an
  upload names the same tests with `--consumer-tests`;
- for a port, the checksum of the upstream archive it pins;
- the registry its dependencies were read from, which must be the registry the upload targets.

The record must also come from the same version of Cabin and the same GitHub Actions run: the
repository, commit and run id the runner sets (`GITHUB_REPOSITORY`, `GITHUB_SHA`, `GITHUB_RUN_ID`)
must match, while a re-run's attempt number may differ.  Outside GitHub Actions, neither side may
name a run.  Otherwise nothing is uploaded.  The record never changes the bytes uploaded, but the
code verification runs could have written it, so it shows that verification passed only as far as
the job that ran it is trusted.  Keep it outside the packages it lists, or in `dist/`, since a
file added to a package changes its archive.

The record also says what the verifying builds were, which an upload, building nothing, does not
check: `host`, the operating system and architecture; and under each package's `built`, its
`toolchains`, the kind, version and target of each distinct set of C compiler, C++ compiler and
archiver among them, the `features` of the package that were enabled, the checksum of each other
archive they read as `dependencies`, from the registry or from the packages verified with it, and
for a package its consumer tests verified the `tree` digest of the source tree they built, which for
a port is rebuilt from its recipe unless the cache already holds it.  That digest and the one of
the consumer tests are the SHA-256 of one line per file, in byte order of the file's `/`-separated
path: the path, a NUL byte, the file's `sha256:<hex>` checksum and a newline.
