# Vendoring and offline mode

`cabin vendor` materializes the external versioned dependencies the selected packages need into a
deterministic local file-registry directory.  The output is an ordinary Cabin file registry, the
same shape `cabin publish --registry-dir` writes, with the upstream archives its recipes pin beside
it, so every existing read-path command knows how to consume it without any new protocol.

The core offline-consumption workflow is:

```sh
cabin vendor                                   # populate ./vendor
cabin build  --offline --index-path ./vendor   # build with no network
cabin fetch  --offline --index-path ./vendor   # populate the cache offline
```

`cabin vendor` reads the same [index sources](package-index.md#index-sources) as `cabin fetch`:
`--index-path`, `--index-url`, the `[registry]` config setting, or else the
[default registry](remote-registry.md#the-default-registry).  Vendoring from a URL is on main;
Cabin 0.18.0 vendors only from a local index.

```sh
cabin vendor --locked --index-url https://index.example.com
```

On main, use `--include-dev` to prepare for offline tests.  Use the same package and feature
selection for both commands.  Cabin 0.18.0 lacks this flag.

```sh
cabin vendor --include-dev --index-path ./index
cabin test --offline --locked --index-path ./vendor
```

## What `cabin vendor` produces

The default vendor directory is `vendor/` next to the project manifest.  On main, name another one
with `cabin vendor <path>`; Cabin 0.18.0 takes `--vendor-dir <path>` instead.

The directory layout is the existing Cabin file registry:

```
vendor/
  config.json                                 # {"schema":2, "kind":"file-registry", ...}
  packages/<scope>/<name>.json                # per-package version index
  archives/<scope>/<name>/                    # verified source archives
    <scope>-<name>-<version>-<revision>.zip
  upstream/sha256/<hex>.<format>              # the upstream archive each recipe pins
  cabin-vendor.json                           # deterministic summary of this run
```

A bare-name package (from a legacy source registry) keeps the flat shape: `packages/<name>.json`
and `archives/<name>/<name>-<version>-<revision>.zip`.

Current Cabin refuses a vendor directory written by 0.18.0.  Follow the
[file registry migration](package-index.md#registry-root-layout) for its index and archives.
To vendor again, first update the [lockfile](lockfile.md#upgrading-from-0180) to revisions
with a license in each archived manifest.  Run
`cabin vendor --locked --index-path ./index ./vendor-new` against the updated
local index and check the build offline before replacing the old directory.

`cabin-vendor.json` records the `(name, version, checksum, artifact)` set this invocation wrote, in
stable `(name, version)` order.  Re-running `cabin vendor` against the same inputs produces a
byte-identical summary.  After a failed run it may also list files the next run still has to write
or remove.

On main, a later run into the same directory removes the package files and source archives the
previous `cabin-vendor.json` lists and the new selection no longer needs.  It keeps every other file,
including upstream archives.  A listed package file belongs to `cabin vendor`: anything published
into it since goes with it.  A separate run for a second project would therefore remove what only
the first one needs: name both projects [in one run](#several-projects-in-one-directory).

A summary with a schema or field that this Cabin does not know, which a later Cabin can have written,
makes the run remove nothing.  Later runs then remove only files that this run or a later one vendored:
to drop the others, vendor into a new directory.

A vendor directory reproduces **exactly the [packaging revision](package-index.md#packaging-revisions)
the lockfile pins**, including one that has since been superseded upstream.  Each vendored version
entry therefore lists only the fetched revision, as its current one, with `source.path` rewritten to
the vendored artifact; the superseded siblings' archives are not in the directory, so nothing there
can silently resolve to different bytes.  The index records `license` and `upstream` for the
current revision only, so each vendored entry takes `license` from the vendored archive's own
`cabin.toml`, and a superseded revision's entry carries no `upstream`: a recipe is rebuilt from
the pin in its own manifest.

The metadata written for each package comes from the index document that resolution read, so a
package published while `cabin vendor` runs cannot mix into the directory.  Vendoring the same
lockfile from a registry's directory and from its URL writes the same files.

Every archive is re-verified against the checksum recorded in the source index; a checksum mismatch
surfaces as an explicit error and never overwrites the destination.  The vendor directory is
written only after every archive has been fetched and verified, so a failed download leaves it as
it was.

A [recipe](artifacts.md#recipes) is vendored unchanged, together with the upstream archive its
manifest pins, which is held to that pin in the same way.  A build that reads the vendor directory
as its index finds the upstream archive there and rebuilds the package without the network.

## Selection

To prepare an offline build of one workspace member, name it with `-p`.  Even in that member's
directory or with `--manifest-path` pointing to its manifest, `cabin vendor` and `cabin fetch` use
the [workspace defaults](workspaces.md#default-behavior-with-no-flags) unless you select packages
explicitly.  The default vendor directory is at the workspace root.  From a member one level
below it, use `--index-path ../vendor` for the offline build.

Use the same [feature flags](features.md#cli-selection) when you prepare dependencies and
when you build or test. Without flags, both `cabin fetch` and `cabin vendor` use each selected
package's default features and follow normal and build dependencies. Add `--include-dev`
for [tests](testing.md) and examples. `--all-features` alone does not enable dev dependencies.

On main, you can prepare the local cache for offline tests without building anything.
For example, if `app` declares the feature `ssl`, run these commands at the workspace root.

```sh
cabin fetch -p app --include-dev --features ssl
cabin test -p app --offline --locked --features ssl
```

Cabin 0.18.0 lacks these flags on `fetch` and cannot use an HTTP index offline. With that
version, pass `--index-path` to `cabin test` and supply a local index containing the test
dependencies and their archives.

For a directory you can copy to another machine, use `cabin vendor`.

```sh
cabin vendor --workspace
cabin vendor -p app --features ssl
cabin vendor --workspace --exclude lldb
cabin vendor --features simd,ssl
cabin vendor --no-default-features
cabin vendor --no-patches
```

Both commands include dev dependencies only for the selected primary packages. If a local
test helper needs a registry library, `--include-dev` brings in that library too. Keep the helper
on disk. Cabin skips the helper's own dev dependencies and unrelated workspace members unless
you select those packages too.

## Several projects in one directory

On main, `-s <PATH>` or `--sync <PATH>` adds the project of another `cabin.toml` to the same vendor
directory.  Repeat the flag for more projects:

```sh
cabin vendor --sync ../tools/cabin.toml ../third-party
```

Cabin resolves each project by itself, with its own `cabin.lock`, config, and patches, as if
`cabin vendor` ran there.  `--locked`, `--frozen`, `--offline`, the index and cache flags, and the
selection flags apply to every project.  `--package`, `--exclude`, and `--features` name things in
one project, so `--sync` refuses them.  Without a path argument the directory is `vendor/` next to
the first project's manifest.

Name every project in every run, since a run removes what the projects it names no longer need.
Commit the lockfiles and build with `--locked`: without a pin, a project may resolve to a newer
version that only another project needed.

The directory holds one packaging revision per version, with one index entry.  When two projects
need different revisions of the same version, `cabin vendor` fails. If both use the same index,
`cabin update` in each project can align the revisions of the dependencies it selects. For
dependencies it skips, see [updating omitted pins](lockfile.md#updating-omitted-pins).
You can also use separate directories. Vendoring fails if different indexes disagree about
what the same archive needs, such as its dependencies or features. Use one index for all
projects or separate directories.
A version that any of the indexes lists as yanked is yanked in the vendor directory.  Fields that do
not affect a build, such as the publish time, come from the first project that needs the package,
starting with the current one.

A run that fails for one project, or for such a conflict, leaves the vendor directory as it was, but
keeps the lockfiles it already updated.  With `--locked` it updates none.

## Locked, frozen, and offline semantics

| Flag         | Lockfile       | Artifact cache | Vendor directory          | Network / HTTP index source |
| ------------ | -------------- | -------------- | ------------------------- | --------------------------- |
| (default)    | written        | populated      | written                   | allowed                     |
| `--locked`   | required, kept | populated      | written                   | allowed                     |
| `--frozen`   | required, kept | not populated  | written (explicit output) | not used; HTTP index read from its saved copy |
| `--offline`  | written        | populated      | written                   | not used; HTTP index read from its saved copy |

`--locked` and `--frozen` require a lockfile
[when `cabin resolve --locked` requires one](lockfile.md#cabin-resolve---locked).

A local index leaves one download: the upstream archive a [recipe](artifacts.md#recipes) pins, when
neither the artifact cache nor the index directory holds it.  `--frozen` and `--offline` never
download it, so with either flag `cabin vendor` fails for a recipe whose upstream archive is in
neither place - under `--frozen`, in the cache.

Without the network, the index at a URL is
[what an earlier run saved of it](package-index.md#offline-and-frozen-runs).  The flags apply to the
index source left after `[source-replacement]`, so a URL that a replacement maps to a local
`index-path` needs no saved copy.

`cabin vendor --frozen` is the documented "rebuild a vendor directory from the existing artifact
cache without touching the lockfile or refreshing the cache" flow.  The vendor directory is the
*explicit user-requested output* of the command, so it is still written under `--frozen`; the
lockfile and the artifact cache are not.

`--offline` and `--frozen` compose: `cabin vendor --offline --frozen` succeeds when the closure is
fully cached and the lockfile passes `--frozen`, and fails with an actionable diagnostic otherwise.

## Patches and source replacement

`cabin vendor` honors every patch / override mechanism:

- **Manifest `[patch]`** entries point at a local working copy.  Patched packages do not flow
  through the resolver and are therefore not vendored - the vendor directory is for the
  registry-supplied versions only.  Consumers of the vendor directory still see the patched local
  copy because the manifest's `[patch]` table is read from the consuming project, not from the
  vendor directory.
- **Config `[patch]` / `[source-replacement]`** is honored identically.
- **`--no-patches`** disables the entire local-policy layer for the vendor invocation - the resolver
  picks the registry versions and Cabin vendors those.

Local path dependencies (`dep = { path = "../local" }`) are **not** copied into the vendor
directory.  They remain local references; the consuming project must continue to provide them on
disk.  `cabin vendor` does not invent a packaging path for local sources because publishing them
would require a different identity contract (no checksum / no index entry).

## C/C++ first-class support

Vendored builds preserve every C/C++ contract documented in `docs/toolchains.md` and
`docs/targets.md`:

- CC and CXX remain separate;
- `cflags` / `cxxflags` / `ldflags` keep their argv-space separation;
- C/C++ standard flags do not leak across language slots;
- the link driver is selected per target by the planner regardless of how the dependency's archive
  was sourced;
- public include directories propagate from a vendored dependency to its consumers exactly as they
  would from a registry consumer;
- a [system library](system-dependencies.md) is not vendored: the build script of the package that
  supplies it still looks for the library on the machine when the build runs.

Because vendoring re-uses the existing artifact pipeline, every input of the
[build-configuration fingerprint](toolchains.md#build-configuration-fingerprint) applies to vendor
builds unchanged.

## Direct `ninja` invocation

`cabin build --offline --index-path ./vendor` regenerates `build.ninja` and `compile_commands.json`
from the vendored inputs every time.  Direct `ninja -C <build-dir>` invocations still work for
incremental rebuilds.  Ninja reads the generated files; it does not re-read `cabin.toml`, config
files, or environment changes.  Run `cabin build` after manifest / config / toolchain edits so the
build configuration fingerprint and the generated commands reflect the new inputs.

## Environment variables

`cabin vendor` shares the fetch / index / artifact-cache / offline environment policy used by the
dependency-fetching pipeline.  It does not resolve a compiler toolchain or build anything, so `CC`,
`CXX`, `AR`, `CFLAGS`, `CXXFLAGS`, `LDFLAGS`, and `LD` are not consumed by `cabin vendor` itself.
Subsequent build commands that use the vendored index still honor their normal toolchain and profile
environment policy.

## Troubleshooting

| Symptom                                                                         | Likely cause                                                               | Fix                                                                                       |
| ------------------------------------------------------------------------------- | -------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------- |
| ``this run may not use the network, and `<document>` of the index `<url>` was not saved …`` | The index is a URL (the default registry if nothing names an index), and no earlier run with this cache directory read that document. | Pass `--index-path <vendor-dir>`, or run the command [once with the network](package-index.md#offline-and-frozen-runs). |
| `vendor directory already contains <path> with checksum sha256:… which does not match …` | A previous run left a stale archive on disk.                               | Delete the file the message names and re-run. |
| `refusing to vendor through symlink <path> inside the vendor directory …`       | A symlink inside the vendor directory, or a default `vendor/` that is itself a symlink (for example one a checkout shipped). | Remove the symlink and re-run.  To vendor into a symlinked directory on purpose, [name it](#what-cabin-vendor-produces). |
| `checksum mismatch while vendoring …`                                           | The artifact in the cache no longer matches the index's recorded checksum. | Clear the cache (`--cache-dir <new-dir>`) or refresh the index, then re-run `cabin vendor`. |
