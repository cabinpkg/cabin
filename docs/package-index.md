# Local JSON Package Index

A package index lists packages, their versions, and for each version what Cabin needs to resolve,
download and check it.  It is a set of JSON files: a directory on disk, or the same layout served
over HTTP ([Sparse HTTP index](#sparse-http-index)).  Read this page to write or serve an index, or
to find out why Cabin refuses one.

## Index sources

`cabin resolve / fetch / vendor / build / update` reaches the package index through one of two
flags.  They are mutually exclusive - passing both fails with `use either --index-path or
--index-url, not both`.

| Flag | Backend | Section |
| --- | --- | --- |
| `--index-path <path>` | local filesystem directory | [Directory layouts](#directory-layouts) |
| `--index-url <url>` | sparse HTTP | [Sparse HTTP index](#sparse-http-index) |

Local-only projects require neither flag. When the selection has no registry dependencies,
`cabin fetch` and `cabin vendor` skip index access. They still reject conflicting flags before
changing the lockfile, cache or vendor directory.

## Directory layouts

`--index-path <path>` accepts two on-disk shapes:

### Flat layout

```
index/
  fmt.json
  spdlog.json
  ...
```

Every file whose name ends in `.json` is treated as a package metadata file; other files
(`README.md`, `.gitignore`, ...) are ignored.  Source paths in package metadata resolve relative to
this directory.

### Registry-root layout

```
registry/
  config.json
  packages/
    fmt.json
    spdlog.json
  archives/
    fmt/
      fmt-10.2.1-0123456789abcdef.zip
      fmt-10.2.1-9a93b2b7dfdac77c.zip
    spdlog/
      spdlog-1.13.0-9a93b2b7dfdac77c.zip
```

When a `config.json` is present at the index root the loader uses the registry-root layout:
`config.packages` (default `"packages"`) points at the directory holding `<name>.json` files, and
source paths in those files resolve relative to that directory - i.e.
`"../archives/fmt/fmt-10.2.1-0123456789abcdef.zip"` lands at
`registry/archives/fmt/fmt-10.2.1-0123456789abcdef.zip`.  The trailing segment of every archive
filename is the [packaging revision](#packaging-revisions), so each revision of a version keeps its
own file.

In both layouts a scoped package `<scope>/<name>` nests exactly one level deeper as
`<scope>/<name>.json` (e.g. `packages/fmtlib/fmt.json`); its declared `name` must be the full
`<scope>/<name>`, and its source paths resolve relative to the scope directory, matching the
published `"../../archives/<scope>/<name>/<scope>-<name>-<version>-<revision>.zip"` form.  Anything
nested deeper than one scope directory is ignored.

In both layouts a source path must name a regular file inside the index root (the directory
`--index-path` or `[registry] index-path` names), reached without a symlink: `..` is resolved
textually and may climb out of the packages or scope directory, never out of the root, no component
may fall in the [portability set](archive-format.md) (such as one ending in a space or a dot,
which Windows would drop, or naming a Windows device such as `NUL`), and an absolute path is read only when it
spells a path inside it.  Fetch refuses any other path with the
error it gives a missing file (`is not a file inside the registry root`), so a source path cannot
make fetch read, hash, or probe a file elsewhere.  That covers source paths only: the loader
reads `config.json` and the metadata files as it finds them, symlinks included.

`config.json` itself must satisfy `schema = 2`, `kind = "file-registry"`, and reject `..` or
absolute paths in the configured subdirectories.  Over the sparse HTTP index the subdirectories must
additionally resolve, once joined onto the index URL, to the same origin as that URL, at or below its
path, and with no `userinfo` - so a subdirectory cannot move metadata or archive fetches to another
host; only `dl` names another host, and only for archives.  A subdirectory containing `%`, `\`, `?`, or `#` is rejected outright, because a URL parser and
a filesystem path disagree about what those characters mean.  See
[`registry-design.md`](registry-design.md) for the full layout contract.

To use a local registry from Cabin 0.18.0 with current Cabin, keep a copy for old clients and
update both the registry configuration and the package files.

1. In `config.json`, change `"schema": 1` to `"schema": 2` and rename the `artifacts` key to
   `archives`.  Keeping its value (for example, `"archives": "artifacts"`) leaves the directory
   and each `source.path` in place.  Neither client accepts the other's configuration.
2. Each package version now needs `license`, including in a flat index.  Obtain the current
   revision's license expression from the package provider.  The package file's own `schema`
   can stay at 1 unless it needs [per-revision resolution data](#packaging-revisions).

These changes let Cabin read the index.  Check the archives too.  A full source archive
declaring `[package.upstream]` now fails fetch because only a [recipe](artifacts.md#recipes)
may declare it, and so does an archived manifest whose `cfg(feature = "...")` tests a feature it does
not declare.  `cabin vendor` requires `[package] license` in the archived manifest,
which 0.18.0 did not support. For any of these failures, obtain a compatible packaging revision.
For dependencies the update selects, run
[`cabin update --offline --index-path ./index`](lockfile.md#packaging-revisions)
against the updated local index. For other dependencies, follow the steps for
[updating omitted pins](lockfile.md#updating-omitted-pins). Review all version and checksum
changes. Never change the bytes of an existing revision.

`config.json` may also carry three optional fields belonging to the remote-registry protocol:
`auth-required` (bool; every request to the registry except the always-public `config.json`
itself must carry `Authorization: Bearer <token>`), `api` (string; absolute `http(s)` base URL of the registry
web/API origin, rejecting non-`http(s)` schemes and `userinfo` credentials), and `dl` (string;
absolute base URL of the host that serves the archives over HTTP, see
[Sparse HTTP index](#sparse-http-index)).  Both index loaders -
this local loader and the sparse HTTP client - recognize the fields unconditionally, so a
vendored or mirrored copy of a hosted registry loads like any other file registry; the read
routes never consult `api` (only `cabin login`, `cabin search`, and the experimental mutation
commands do), and this local loader
reads archives from the directory whatever `dl` says.  See
[`remote-registry.md`](remote-registry.md) for the full protocol.

In both layouts the filename stem (`fmt` for `fmt.json`) must equal the package's declared `name`
field.  Mismatches produce a clear error.

## Package file shape

```json
{
  "schema": 1,
  "name": "fmt",
  "versions": {
    "10.2.1": {
      "dependencies": {},
      "license": "MIT",
      "yanked": false,
      "revision": "9a93b2b7dfdac77c",
      "revisions": {
        "0123456789abcdef": {
          "checksum": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
          "published-at": "2026-01-14T09:12:33Z",
          "source": {
            "type": "archive",
            "path": "../archives/fmt/fmt-10.2.1-0123456789abcdef.zip",
            "format": "zip"
          }
        },
        "9a93b2b7dfdac77c": {
          "checksum": "sha256:9a93b2b7dfdac77c9a93b2b7dfdac77c9a93b2b7dfdac77c9a93b2b7dfdac77c",
          "published-at": "2026-02-02T18:40:07Z",
          "source": {
            "type": "archive",
            "path": "../archives/fmt/fmt-10.2.1-9a93b2b7dfdac77c.zip",
            "format": "zip"
          }
        }
      }
    }
  }
}
```

| Field | Required | Description |
| --- | --- | --- |
| `schema` | yes | Schema version: `1`, or `2` when a revision carries its own [`resolution`](#packaging-revisions).  Other values produce a clear error, and a reader that predates schema 2 refuses such a file rather than resolve a pinned revision with another revision's metadata. |
| `name` | yes | Package name.  Must equal the file's stem. |
| `versions` | yes | Map from SemVer version string to version metadata.  May be empty.  Keys are plain upstream versions; a key carrying SemVer build metadata (`10.2.1+anything`) is rejected. |

Each version's metadata:

| Field | Required | Default | Description |
| --- | --- | --- | --- |
| `dependencies` | no | `{}` | Map each package name to a [version requirement](manifest.md) as in `cabin.toml`, or to an object with a required `version` field.  The object also accepts `optional`, `features`, `default-features`, and `target`.  Write `target` as the inner [platform condition](target-dependencies.md) without the `cfg(...)` wrapper. |
| `build-dependencies` | no | `{}` | The version's [build dependencies](dependency-kinds.md#build-dependencies), in the encoding of `dependencies`.  They resolve with `dependencies` into one lockfile.  A Cabin older than this field rejects a package document that carries it. |
| `build-script` | no | none | The [build script](build-scripts.md) the version's archive holds in its root: `"build.c"` or `"build.cpp"`, and no other value.  A build runs a registry package's script only when this field declares it.  A Cabin older than this field rejects a package document that carries it. |
| `yanked` | no | `false` | When `true`, the resolver selects this version only for a lockfile that [already pins it](lockfile.md#yanked-versions). |
| `revision` | no | `null` | The version's **current** packaging revision: the one a fetch uses when no lockfile pins another.  Must name a key of `revisions`. |
| `revisions` | no | `{}` | The current and superseded packaging revisions of this version, keyed by revision id.  See [Packaging revisions](#packaging-revisions). |
| `features` | no | omitted | Declared `[features]`, validated like a manifest's table.  Resolution selects a version for a feature request only when this table declares the feature; an entry that omits the field loads and declares only an empty `default`. |
| `standards` | no | omitted | Declared per-target language-standard table (interface requirements plus `header-only` / `gnu-extensions` flags).  Absence, at any granularity, means unconstrained, so older entries that omit the field continue to load.  See [Standard metadata](#standard-metadata). |
| `links` | no | omitted | Declared per-target [`links`](manifest.md#links) claims, keyed by target name.  Absence means the version claims nothing, so older entries that omit the field continue to load.  See [Links metadata](#links-metadata). |
| `upstream` | no | omitted | Declared `[package.upstream]` provenance: `url`, the algorithm-prefixed upstream `checksum` (`sha256:<hex>`, distinct from a revision's archive `checksum`), `format`, optional `strip-prefix`, optional `patches` list, optional `empty-files` list, optional `copy` steps (each with an optional `fill` table).  Loaded into the typed provenance model, whose validation rules match the manifest's ([`manifest.md`](manifest.md#packageupstream)).  Inert for resolution and fetching - a [recipe](artifacts.md#recipes) is rebuilt from the manifest it stores, not from this field; older entries that omit the field continue to load. |
| `license` | yes | - | Declared [`license`](manifest.md#license) SPDX expression of the current revision, as the publishing Cabin validated it.  Metadata only: resolution and fetching never read it, and the index reader does not validate it, so an identifier newer than the reading Cabin's SPDX lists still loads.  Every publish declares one, and a version entry without one fails to load.  A [vendored](vendoring-offline.md) entry records the vendored revision's own license, read from its archived manifest. |

A field this Cabin does not know is never ignored.  Beside `versions` it makes the file unreadable,
and inside a version entry it makes [that version unreadable](#unreadable-versions), or only the
superseded revision it stands in.  The entry's `profiles`, `toolchain`, `build`, `compiler_wrapper` and
`language` record how the package itself is built.  Cabin reads none of them, so they can hold anything.

## Packaging revisions

The immutable unit of a registry is the triple **`(name, version, revision)`**.  A version is a
plain upstream version and never changes meaning; a *packaging revision* is one set of archive bytes
published under it, so a correction to how a version is packaged lands as a new revision rather than
as a new version or as replaced bytes.

A revision id is the **first 16 lowercase hex characters of the archive's SHA-256 digest**, so
publishing the identical archive again yields the revision that already exists, and the
`sha256:<hex>` checksum of an archive gives its revision id.  Resolution picks a version, and the
lockfile's `checksum` picks its revision.

A respin may change what resolution reads - `dependencies`, `build-dependencies`, `build-script`,
`features`, `standards`, and `links` - because a revision's archive and the graph resolved for it always agree.
The version-level fields belong to the current revision; a revision whose resolution metadata
differs carries its own in a `resolution` object (schema 2), so a lockfile that pins it keeps
resolving exactly what its archive declares:

| Mode | Revision whose metadata resolution reads |
| --- | --- |
| first resolution, `cabin update` | the current revision |
| plain resolution with a lockfile | the pinned revision; a pin the index no longer lists is an error naming `cabin update` |
| `cabin update --package <name>` | the current revision for `<name>`; the pinned revision for every other package |
| `--locked`, `--frozen` | the pinned revision; a pin the index no longer lists is an error |

Plain resolution never moves a listed pin to another revision of its version: for that lockfile,
the pinned revision's metadata is what the version declares.  When a manifest change needs what only
a later revision declares, plain resolution chooses another version or fails.
[`cabin update`](lockfile.md#cabin-update) moves the pins of dependencies it resolves.
For a dev or disabled optional dependency, see [updating omitted pins](lockfile.md#updating-omitted-pins).

The version-level fields resolution does not read, such as `license` and `upstream`, are recorded
for the current revision only.  A respin that changes one replaces the version's value without
adding a `resolution`; a superseded revision's own declaration remains in its archive's
`cabin.toml`.

Yanking stays per version: a yanked version is never a new candidate, whatever its revisions.  A
hosted registry lists only verified revisions, so a pin to one that is not listed behaves like any
unlisted pin.

Each entry of a version's `revisions` map takes this exact shape:

```json
"9a93b2b7dfdac77c": {
  "checksum": "sha256:9a93b2b7dfdac77c9a93b2b7dfdac77c9a93b2b7dfdac77c9a93b2b7dfdac77c",
  "published-at": "2026-02-02T18:40:07Z",
  "source": {
    "type": "archive",
    "path": "../archives/fmt/fmt-10.2.1-9a93b2b7dfdac77c.zip",
    "format": "zip"
  }
}
```

| Field | Required | Description |
| --- | --- | --- |
| `checksum` | yes | `sha256:<hex>` digest of this revision's archive bytes, parsed strictly (exactly `sha256:` followed by 64 lowercase hex characters; any other spelling makes this revision [unreadable](#unreadable-versions)).  The revision id must be this digest's leading hex prefix. |
| `published-at` | yes | Non-empty timestamp recorded by the registry that accepted this revision.  Carried verbatim; Cabin never orders revisions by it (the `revision` pointer names the current one). |
| `source` | yes | Where this revision's archive lives.  See [Source artifact](#source-artifact). |
| `resolution` | no | This revision's `dependencies`, `build-dependencies`, `build-script`, `features`, `standards`, and `links`, in the version entry's encoding and with the same omission defaults, when they differ from the version's.  Absent: the revision resolves exactly as the version does.  Schema 2 only, and never on the current revision. |

Superseded revisions stay listed so existing lockfiles can resolve them.  The archives stay
in place, but a registry can [block a download](#sparse-http-index).

`revision` and `revisions` may be **absent together** for a version without archives.  Such a
version resolves, but Cabin cannot fetch or build it.

## Source artifact

Each revision's `source` block must take this exact shape:

```json
"source": {
  "type": "archive",
  "path": "../archives/fmt/fmt-10.2.1-9a93b2b7dfdac77c.zip",
  "format": "zip"
}
```

| Field | Allowed values | Description |
| --- | --- | --- |
| `type` | `"archive"`, `"recipe"` | `archive`: the archive holds the package's source tree.  `recipe`: it holds a [recipe](artifacts.md#recipes) the tree is rebuilt from.  The archive's contents have to agree with the value ([`artifacts.md`](artifacts.md#recipes)).  Other values (HTTP, OCI, Git, ...) produce a clear error. |
| `path` | non-empty string | Filesystem path to the `.zip` archive, which must lie [inside the index root](#directory-layouts).  Relative paths are resolved against the directory containing the `<package>.json` file at load time. |
| `format` | `"zip"` | Zip archives. |

Published artifact filenames are `<scope>-<name>-<version>-<revision>.zip` for a scoped package and
`<name>-<version>-<revision>.zip` for a bare one, inside a per-package directory.  Embedding the
revision keeps a downloaded archive self-identifying and lets superseded revisions coexist.

`cabin fetch` and `cabin build` copy each archive into the artifact cache, hashing as they go, and
reject any archive whose bytes do not match the revision's `checksum`.  The cache layout is
documented in [`artifacts.md`](artifacts.md).

## Standard metadata

The optional `standards` block records each library-like target's **declared** language-standard
interface requirement, so index consumers can read a version's per-target requirements without
downloading the source archive:

```json
"standards": {
  "targets": {
    "fmt": { "interface": { "c": "none", "c++": { "min": "c++17" } } },
    "fmt-header-only": {
      "header-only": true,
      "interface": { "c": "none", "c++": { "min": "c++20" } }
    }
  }
}
```

- `targets` is keyed by the version's **library-like** target names (`library`, `shared-library`
  and `header-only` kinds); executables, tests, and examples never constrain consumers and are omitted.
- `interface` maps a language key (`"c"`, `"c++"`) to a requirement cell.  A **missing** key is
  unconstrained; `"none"` marks the target's headers as not consumable from that language; a
  `{ "min": "<level>" }` table is a minimum-only requirement, and
  `{ "min": "<level>", "max": "<level>" }` a bounded inclusive range the consuming code must sit
  inside (`min <= max`, validated on read).  A missing `standards` block, or a missing target, is
  unconstrained everywhere - so every pre-`standards` entry stays valid unchanged.
- `header-only` is a per-target boolean, omitted when `false`.  `gnu-extensions` is the target's
  effective [`gnu-extensions`](language-standards.md#manifest-fields) value - `true` or the string
  `"if-available"`, omitted when `false` - and never affects a requirement.  A Cabin older than
  `"if-available"` rejects a package document with the string in a `standards` row, and fails to
  load the archived manifest of any package that declares it.

The stored value is each target's **own** declared requirement, not a transitively composed one;
`max` is written exactly when the requirement is bounded.  `cabin publish` derives each cell from
the resolved manifest by the rules of
[post-resolution compatibility](language-standards.md#post-resolution-compatibility-errors), so a
header-only target's inferred minimum is stored like a declared one, and a target that implements
no C stores `"none"` for C unless it declares `interface-c-standard`.  It writes a row for every
library-like target, `{}` when the row is empty, in target-name order with `"c"` before `"c++"`.

## Links metadata

The optional `links` block records each target's declared native-library identity claim
([`manifest.md`](manifest.md#links)), so the post-resolution uniqueness check can read a version's
claims without downloading the source archive:

```json
"links": { "z": "z" }
```

- Keys are target names (only `library` and `shared-library` targets may claim); values are the
  claimed identities.  Keys satisfy the target-name grammar, values the links identity grammar, and
  each identity appears at most once - the manifest and publish rules, re-validated on load.
- Each claimed target must also have a [standard metadata](#standard-metadata) row that is not
  `header-only`.  Publishing writes a row for every library-like target, so a missing row (or a
  header-only one) marks a claim the manifest's library-only rule would have rejected; the loader
  refuses such entries.
- A missing `links` block means the version claims nothing, so every pre-`links` entry stays valid
  unchanged.  An empty block is never written - absence is the empty encoding.

## Package with dependencies

```json
{
  "schema": 1,
  "name": "spdlog",
  "versions": {
    "1.13.0": {
      "dependencies": { "fmt": ">=10.0.0 <11.0.0" },
      "license": "MIT",
      "yanked": false,
      "revision": "9a93b2b7dfdac77c",
      "revisions": {
        "9a93b2b7dfdac77c": {
          "checksum": "sha256:9a93b2b7dfdac77c9a93b2b7dfdac77c9a93b2b7dfdac77c9a93b2b7dfdac77c",
          "published-at": "2026-02-02T18:40:07Z",
          "source": {
            "type": "archive",
            "path": "../archives/spdlog/spdlog-1.13.0-9a93b2b7dfdac77c.zip",
            "format": "zip"
          }
        }
      }
    }
  }
}
```

## Yanked version

Yanking is version-level: it covers every revision of the version at once.

```json
{
  "schema": 1,
  "name": "fmt",
  "versions": {
    "10.2.1": { "dependencies": {}, "license": "MIT", "yanked": true },
    "10.1.0": { "dependencies": {}, "license": "MIT", "yanked": false }
  }
}
```

Without a lockfile, `cabin resolve` will pick `10.1.0` from this index.  If every matching version
is yanked and [no lockfile pins one](lockfile.md#yanked-versions), the resolver returns "all
matching versions of `fmt` are yanked".  The entries here have no `revisions`, so they resolve but
cannot be fetched.

## Validation

Resolution reads only the package documents it needs: those of the manifest's versioned
dependencies and the dependencies they reach, an optional dependency's only once a feature enables
it.  No other document is read, so a damaged document for an unrelated package cannot fail
the run.  The same is true of the [sparse HTTP index](#sparse-http-index).

Loading fails when the index path is not a directory, or when a document it reads violates one of
these rules. In the [saved copy](#offline-and-frozen-runs) of an HTTP index, that matters only once
the command needs the document:

- the document has unknown fields beside `versions`
- `schema` is neither `1` nor `2`
- the declared `name` doesn't equal the filename stem
- a version key is not a valid SemVer string, or carries SemVer build metadata

### Unreadable versions

Every other rule holds for one version entry at a time.  An entry that breaks one is unreadable as a
whole, never read in part, and the package's other versions load as they would without it.  A package
therefore stays usable with this Cabin after a later one publishes a version whose metadata this one
does not know:

- A new selection, as in a first resolution, `cabin update`, `cabin add` or `cabin info`, does not
  consider the version.  `cabin add` and `cabin info` warn when they would otherwise have taken it.
  When resolution selects versions anew, a warning on stderr names, for each package it read whose
  version the lockfile did not keep, the newest such version that is not yanked, unless the one
  selected is newer.  It does not mean that Cabin would otherwise have selected that version.
- When a lockfile pins the version, a run that needs the package fails with the reason and leaves
  `cabin.lock` as it was, even if a requirement rules the version out.  To move the pin, use `cabin
  update` if it selects the package or [regenerate the lockfile](lockfile.md#updating-omitted-pins).
- A run fails when no solution goes without the version.  Update Cabin, or require another version.

A superseded [packaging revision](#packaging-revisions) is held to the rules by itself.  An
unreadable one fails only a run whose lockfile pins it.  One that carries its own `resolution` stays
readable for such a lockfile when its version is not, provided that `revision` names another listed
revision.  So a registry that adds a field to a version entry gives the version's superseded
revisions a `resolution`, even one that repeats the entry's.

Cabin 0.18.0 and earlier refuse the whole file for one entry that they cannot read.

These make a version entry, or a superseded revision, unreadable:

- it has unknown fields, or a field has a value this Cabin does not know
- a version entry has no `license`
- a dependency requirement is not parseable
- a dependency’s `target` tests a feature or compiler, even inside `all`, `any`, or `not`
- a revision id is not exactly 16 lowercase hex characters
- a revision id is not the leading hex prefix of its own `checksum`
- a revision's `published-at` is empty
- `revisions` lists any without a `revision` pointer, or the pointer does not name a listed revision
- a revision carries `resolution` in a schema-1 file, or the current revision carries one
- a `source.type` is anything other than `"archive"` or `"recipe"`
- a `source.format` is anything other than `"zip"`
- a `source.path` is empty
- a `standards` interface cell carries an empty range (`max` older than `min`), or is a bare
  standard string (`"c++17"`) rather than `"none"` or a `{ "min": "<level>", "max": "<level>" }`
  table
- a `links` entry has a key outside the target-name grammar, a value outside the links identity
  grammar (non-empty ASCII letters, digits, `.`, `_`, `+`, and `-`), or an identity claimed by more
  than one target of the version
- an `upstream` block violates the provenance rules: a non-HTTPS or credential-bearing `url`, a
  `checksum` that is not `sha256:` followed by 64 lowercase hex characters, a `format` other than
  `"tar.gz"` / `"zip"`, a
  multi-component `strip-prefix`, an unsafe copy path, an invalid copy `fill` table, a `patches`
  entry that is unsafe or conflicts with a copy path, another patch, or the root manifest, or an
  `empty-files` entry that is unsafe or conflicts with a copy path, a patch, another entry, or the
  root manifest

## Not supported yet

The index format does not support:

- OCI / GHCR or other remote-archive transports;
- Git sources;
- account or credential handling beyond the bearer-token protocol of
  [`remote-registry.md`](remote-registry.md);
- append-only / immutable indexes;
- artifact signing or trust configuration;
- platform-specific dependency data beyond the current serialized dependency records;
- a published JSON schema (`$schema`): this page describes the format.

## Sparse HTTP index

`--index-url <url>` consumes the same registry-root layout served as static HTTP files.  The base
URL may include or omit a trailing slash; the loader normalizes it.  It must be `https`, or plain
`http` to a loopback host (`localhost`, `127.0.0.0/8`, `::1`) for local testing: the index decides
which bytes a fresh resolution pins, so a cleartext index beyond the local machine would let the
network choose the dependencies.  The rule covers every entry point - `--index-url`, `[registry]
index-url`, and a `[source-replacement]` URL - and every download: artifacts come from the index
origin, or from a `dl` the same rule covers.

A live lookup uses these requests. [A repeat build](#when-builds-contact-the-registry)
can skip all three.

| Step | URL | Purpose |
| --- | --- | --- |
| 1 | `GET <url>/config.json` | Validates `schema = 2`, `kind = "file-registry"`, and the configured `packages` / `archives` subdirectories. |
| 2 | `GET <url>/<config.packages>/<name>.json` (bare name) or `GET <url>/<config.packages>/<scope>/<name>.json` (scoped name) | One request per package referenced by the manifest's versioned dependencies and their transitive non-optional dependencies; an optional dependency's metadata is requested only once resolution enables it. |
| 3 | `GET <artifact-url>` | Source archive for each selected revision that needs downloading. |

The `config.json` fetched in step 1 recognizes the same optional `auth-required` / `api` / `dl`
fields as the local loader (see [Registry-root layout](#registry-root-layout)); when a credential
is stored for the index origin and the registry declares `auth-required`, steps 2 and 3 carry it
on requests to that origin, so an artifact served from a `dl` on another origin is requested
without it.  A registry that does not declare `auth-required` serves its reads without a
credential; the hosted registry declares it during its private alpha and refuses reads from
accounts it does not admit ([`remote-registry.md`](remote-registry.md#read-routes)).

Source-path resolution for each revision:

- `source.path` is resolved against the package metadata URL using RFC 3986 rules.  The standard
  `"../archives/<name>/<name>-<version>-<revision>.zip"` therefore resolves to
  `<url>/archives/<name>/<name>-<version>-<revision>.zip` - the literal path components are joined
  per RFC 3986; the `config.archives` field is not substituted into the URL.  A scoped package's
  document sits one directory deeper, so its canonical
  `"../../archives/<scope>/<name>/<scope>-<name>-<version>-<revision>.zip"` climbs one extra level
  and lands on the same registry root.
- Absolute or scheme-relative `http://` / `https://` values are accepted only when the final
  artifact URL has the same origin (scheme, host, and effective port) as the package metadata URL.
  Cross-origin artifact URLs and URLs containing `userinfo` credentials are rejected before any
  download is attempted.
- A registry whose `config.json` declares `dl` serves its archives from that host instead.  The
  URL resolved above must name a file in the index's `archives` directory and carry no query or
  fragment; its path below the index URL is then appended to `dl`.  With the index at
  `https://index.example.com` and `"dl": "https://static.example.com"`, the canonical scoped path
  downloads from
  `https://static.example.com/archives/<scope>/<name>/<scope>-<name>-<version>-<revision>.zip`:
  `dl` names the root the directory hangs from, so the directory name is not repeated in it.
  `dl` must be `https`; only an index that is itself a plain-`http` loopback URL may name a
  plain-`http` loopback `dl`, so a remote index cannot aim cleartext requests at services on the
  local machine.  It carries no `userinfo`, and may carry a path but no query or fragment.  A credential
  stored for the index origin is not sent to a `dl` on another origin.

Error mapping:

- `404` on a package metadata URL -> the package has no versions: a direct dependency on it fails
  with ``package "<name>" was not found in index``, a transitive requirement surfaces as a
  resolution conflict, and an unselected version's dependency on it does not fail the run.
- If an archive download returns `403` without a recognized registry code, check whether the
  registry has blocked that revision, even if it is still listed.  If the request used a token,
  also check its scope.  The status alone does not explain the refusal.  Keep any pinned
  checksum until you have verified a replacement.
- For redirects and other unrecognized HTTP errors, Cabin reports the status code.  It never
  follows redirects.
- Malformed JSON -> ``invalid package metadata from HTTP index for `<name>`: ...``.
- Mismatched checksum on a downloaded archive -> the same artifact error (`checksum mismatch for
  ...`).

### When builds contact the registry

On main, `cabin build`, `check`, `run` and `test` can reuse an HTTP index without sending a
request, including after you edit C or C++ sources. Cabin saves the `config.json` and package
documents it reads from the registry in the [cache directory](artifacts.md#cache-layout).
An ordinary build skips these requests when all these checks pass.

- The saved documents for the index URL **after source replacement** resolve the selected
  packages, features and dependencies to the same `cabin.lock`, including patches and replacements.
- The index lists each selected version and the revision pinned by its checksum.
- The [archive and extracted source checks](artifacts.md#cache-layout) pass for each selected
  registry dependency.
- The saved normal dependencies, build dependencies and feature declarations agree with the
  selected registry packages' manifests. Each [build script](build-scripts.md#which-build-scripts-run)
  declared for a pinned revision must appear under that name in the extracted package.

With no lockfile, an out-of-date lockfile or missing inputs, Cabin consults the registry.
For example, running tests can require dev dependencies that a plain build did not fetch.
An unusable saved document or a damaged archive also prompts a live lookup. A failed live
lookup stops the build.

A build that reuses the saved index cannot see later registry changes. To check the selected
pins against the live index, use `cabin build --locked` or
[`cabin fetch --locked` with the same selection](vendoring-offline.md#selection).
Online `fetch`, `vendor`, `resolve` and `update` still read the registry. Use
[`cabin update`](lockfile.md#cabin-update) to move pins deliberately.

### Offline and frozen runs

Use `--offline` or `--frozen` to guarantee that Cabin sends no request even if inputs are
missing. On main, Cabin reads the saved index under either flag. Cabin 0.18.0 refuses an HTTP
index under either flag.

The copy belongs to one index URL, the one left after source replacement, and to one cache
directory. If resolution asks for a document that no live lookup saved, or for a copy that Cabin
cannot load, the run reports it. A package document that resolution does not ask for may be missing.

```
this run may not use the network, and `packages/fmtlib/fmt.json` of the index `https://registry.example.com/` was not saved
```

To prepare for offline work, [fetch the same packages and features](vendoring-offline.md#selection)
while connected. For example, use `cabin fetch -p app` for a plain build of the workspace member
`app` and `cabin fetch -p app --include-dev` for its tests. Without package-selection flags,
`cabin fetch` uses the [workspace defaults](workspaces.md#default-behavior-with-no-flags)
even when run from that member's directory.
`cabin resolve`, `cabin update`, `cabin add`, and `cabin info` leave no archives.

An offline run knows each package as it was when a run last read it from the registry.  It does not
see later releases or yanks, and without a lockfile it can select a version whose archive is not in
the cache, which then fails. A lockfile written offline pins checksums like any other. A later
live check fails if the registry does not list those archives.

To move a project to a machine without the network, or to keep its dependencies with it, use
[`cabin vendor`](vendoring-offline.md) instead.

`--locked` alone allows the network. Combine it with `--offline` to require the existing pins
and use the saved index. [`--frozen`](artifacts.md#--frozen) also prevents cache population.

### End-to-end example

A registry written by `cabin publish --registry-dir` can be consumed locally with `--index-path`
or served as static HTTP and consumed with `--index-url` - the reads are the same either way.
(A *bare-name* registry assembled by hand stays readable over both, too.)

```sh
# 1. Publish a package into a local file registry.
cabin publish --manifest-path fmt/cabin.toml --registry-dir registry

# 2. Consume it locally...
cabin resolve --manifest-path app/cabin.toml --index-path registry
cabin fetch \
  --manifest-path app/cabin.toml --index-path registry --cache-dir cache
cabin build \
  --manifest-path app/cabin.toml --index-path registry --cache-dir cache \
  --build-dir build

# ...or serve the same directory over static HTTP:
python3 -m http.server --directory registry 8000  # any static server works
cabin resolve --manifest-path app/cabin.toml --index-url http://localhost:8000
```

## Relationship to `cabin package`

The [catalog fields](manifest.md#catalog-fields) stay out of the sparse index.  Read them from
the archived manifest, or for a version's current revision from the hosted
[catalog](remote-registry.md#the-catalog), which leaves out yanked versions.

`cabin package` and `cabin publish --dry-run` produce a canonical metadata document next to the
archive.  That document describes exactly **one packaging revision**: it carries the archive's
`checksum` and a `source.path` whose filename already embeds the revision derived from that
checksum, alongside the same `schema`, `dependencies`, `yanked`, and `standards` shape as an index
entry.  File-registry publish splices it into a `<package>.json` - adding it to the version's
`revisions` map, stamping `published-at`, and recording the earlier revisions' `resolution` when the
new one changes it - without re-deriving anything else.  Packaging and dry-run
publishing do **not** modify any index - see [`package-format.md`](package-format.md).
