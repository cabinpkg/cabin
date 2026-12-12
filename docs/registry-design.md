# Registry Interface

This repository contains the local registry interface used by Cabin's
public OSS core:

- a deterministic local JSON package index;
- a local file-registry write path for `cabin publish --registry-dir`;
- a read-only sparse HTTP client that consumes the same static layout;
- package archive metadata that preserves the manifest-declared fields
  the resolver and build pipeline need.

It does **not** contain the registry service itself: account systems,
ownership workflows, token issuance, hosted storage, signing policy, and
other server-side control planes are outside the OSS core's boundary
(the hosted service is developed under the repository's separate
`api/` workspace, not in the Cabin crates).
The *client* side of the remote registry protocol has stable reads and
experimental (`-Z remote-registry`-gated) mutations; see
[`remote-registry.md`](remote-registry.md).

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
`../../archives/fmtlib/fmt/fmtlib-fmt-10.2.1-0123456789abcdef.zip`.  Legacy
bare-name registries (`packages/<name>.json`,
`archives/<name>/<name>-<version>-<revision>.zip`) remain readable and
vendorable; only new publication requires a scope.

The file-registry writer:

- stages package archives and canonical metadata through the same
  package code used by `cabin package`;
- requires a scoped name and validates each name component before it
  becomes a path component;
- treats `(name, version, revision)` as the immutable unit: republishing
  byte-identical bytes is a no-op onto the recorded revision; different
  bytes for a version that already has one require the `--new-revision`
  opt-in; a respin that changes the resolution metadata (`dependencies`,
  `features`, `standards`, `links`) records each superseded revision's
  own as its `resolution` (schema 2); and two different archives whose
  digests share a revision id fail loudly;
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

The existing read path (`cabin resolve`, `cabin fetch`,
`cabin build --index-path`) accepts either a registry root with
`config.json` or the legacy flat-fixture layout described in
[`package-index.md`](package-index.md), so a registry written by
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
registry serves scoped routes only.  Which revision a read requests
comes from the lockfile's checksum pin, not from resolution.

The client is read-only.  It does not publish packages, mutate registry
state, or persist HTTP metadata for offline use.  Commands that need an
index source use `--index-path`, `--index-url`, a local config default,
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

The local OSS core deliberately excludes:

- registry account or ownership services (the server side of the
  remote-registry protocol above);
- artifact signing policy;
- Git repository indexes;
- persistent HTTP metadata caching;
- binary artifact caches or remote build caches.

See [`package-index.md`](package-index.md),
[`package-format.md`](package-format.md), and
[`artifacts.md`](artifacts.md) for the concrete on-disk documents and
archive rules.
