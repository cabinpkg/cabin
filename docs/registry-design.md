# Registry Interface

Cabin reads packages from registries and can publish to them.  It provides:

- a deterministic local JSON package index;
- a local file-registry write path for `cabin publish --registry-dir`;
- a read-only sparse HTTP client that consumes the same static layout;
- package archive metadata that preserves the manifest-declared fields
  the resolver and build pipeline need.

Cabin is a registry client, not a registry server: accounts, ownership,
token issuance, hosted storage, and signing policy belong to the server.
An HTTP registry that Cabin can use implements the
[remote registry protocol](remote-registry.md): its reads are stable,
and its mutations (publishing, yanking) are experimental, gated behind
`-Z remote-registry`.  `cabin login` signs in only to the hosted
registry or a loopback one
([Minting a session token](remote-registry.md#minting-a-session-token)).

## Local File Registry

`cabin publish --registry-dir <dir>` writes a deterministic file registry
that the resolver can read back through `--index-path <dir>`.

```text
<registry>/
  .cabin-registry.lock
  config.json
  packages/
    fmtlib/
      fmt.json
    gabime/
      spdlog.json
  archives/
    fmtlib/
      fmt/
        fmtlib-fmt-10.2.1-0123456789abcdef.zip
    gabime/
      spdlog/
        gabime-spdlog-1.13.0-9a93b2b7dfdac77c.zip
```

`config.json` identifies the registry layout and the relative `packages`
and `archives` directories.  Registry packages are always scoped
(`<scope>/<name>`), so each package's index file nests one scope
directory deep and its artifact filename embeds the scope and the
[packaging revision](package-index.md#packaging-revisions)
(`<scope>-<name>-<version>-<revision>.zip`, self-identifying outside the
tree, and one file per revision).
Each `packages/<scope>/<name>.json` file contains the deterministic
per-package version list.  Each revision points at its source archive by
a registry-relative path such as
`../../archives/fmtlib/fmt/fmtlib-fmt-10.2.1-0123456789abcdef.zip`.  A
registry assembled by hand can hold bare names instead
(`packages/<name>.json`,
`archives/<name>/<name>-<version>-<revision>.zip`): Cabin reads and
vendors it too, but publishes only scoped names.

The file-registry writer:

- stages package archives and canonical metadata through the same
  package code used by `cabin package`;
- requires a scoped name and validates each name component before it
  becomes a path component;
- treats `(name, version, revision)` as the immutable unit: republishing
  byte-identical bytes is a no-op onto the recorded revision; different
  bytes for a version that already has one require the `--new-revision`
  opt-in; a respin that changes the
  [resolution metadata](package-index.md#packaging-revisions) records
  each superseded revision's own as its `resolution` (schema 2); and two
  different archives whose digests share a revision id fail loudly;
- makes the newly written revision the version's current one while
  keeping superseded revisions listed and their artifacts in place;
- writes version entries in deterministic semver order;
- replaces the artifact and the per-package index atomically: each
  file is staged in a sibling temporary file and only renamed onto
  its destination after a successful write, so an interrupted
  publish leaves the previous artifact and index in place;
- uses an OS advisory lock on `.cabin-registry.lock` to avoid concurrent
  mutation (released automatically when the publishing process exits);
- keeps each revision's archive checksum in the index so the artifact
  pipeline can verify bytes before extraction.

The read commands (`cabin resolve`, `cabin fetch`,
`cabin build --index-path`) accept either a registry root with
`config.json` or the flat layout described in
[`package-index.md`](package-index.md#flat-layout), so a registry written by
`cabin publish --registry-dir` can be consumed end to end without
any conversion step
([end-to-end example](package-index.md#end-to-end-example)).

## Sparse HTTP Read Path

The sparse HTTP client reads the same file-registry shape over plain
`GET` requests:

- `GET <url>/config.json`
- `GET <url>/packages/<scope>/<name>.json`
- `GET <url>/archives/<scope>/<name>/<scope>-<name>-<version>-<revision>.zip`

A bare name (legal only in locally-produced file registries) reads
from the flat `packages/<name>.json` /
`archives/<name>/<name>-<version>-<revision>.zip` shape; the hosted
registry serves scoped routes only.  A read requests the revision that
the lockfile's checksum pins, or the version's current one when nothing
is pinned.  `--locked` and `--frozen` refuse a selected lockfile entry
that lacks the checksum if its version has revisions.

The client is read-only.  It does not publish packages or mutate
registry state.  It saves the documents it read
[for repeat builds and offline use](package-index.md#when-builds-contact-the-registry).
Commands that need an index source use `--index-path`, `--index-url`, a local config default,
or - when none of those apply - Cabin's default hosted index origin
([`remote-registry.md`](remote-registry.md#the-default-registry)).

HTTP archive bytes still flow through the artifact cache.  Cabin hashes
the bytes, checks them against the revision's `sha256:<hex>` value, stores
the archive under the content-addressed cache path, and extracts it with
the same path-traversal protections used for local archives.

## Remote Registry Client

An HTTP registry may require a token for its reads as well as for
publishing and yanking: [`remote-registry.md`](remote-registry.md)
specifies that protocol, the `config.json` fields that declare it, and
`cabin login`.  The hosted registry at `registry.cabinpkg.com` is such a
registry during its private alpha: it serves package metadata and
archives only to the accounts it admits.

## Out Of Scope

Cabin does not provide:

- a registry server: accounts, ownership, and the rest of the server
  side of the remote registry protocol above;
- artifact signing policy;
- Git repository indexes;
- binary artifact caches or remote build caches.

See [`package-index.md`](package-index.md),
[`package-format.md`](package-format.md), and
[`artifacts.md`](artifacts.md) for the concrete on-disk documents and
archive rules.
