# Patch, override, and source replacement

Cabin's typed local-policy layer lets a developer or workspace swap a registry-resolved package for
a local working copy (*patches*) and redirect one supported index source to another (*source
replacement*).  Both features are deliberately narrow: they cover developer / CI flows that already
worked with hand- edited paths, but they do **not** introduce new package semantics, new registry
protocols, credentials, vendoring, or publication of override state.

This document is the canonical specification.

## Patch syntax

Patches replace a *registry-resolved package candidate* with a local source.  Today only local-path
patches are supported.

### Workspace-root manifest

```toml
[patch]
fmt = { path = "../fmt" }
spdlog = { path = "../forks/spdlog" }
```

The `[patch]` table only applies on the *entry-point* manifest: either a single-package project's
`cabin.toml` or the workspace root's `cabin.toml`.  Member manifests that declare `[patch]` are
rejected with `patch declarations may only appear in the workspace root manifest`.

### `.cabin/config.toml`

```toml
[patch]
fmt = { path = "../forks/fmt" }
```

Config-supplied patches follow the same shape.  Relative paths resolve against the *config file's
directory* (not the manifest's).  Multiple config files may declare patches: higher- priority files
override lower files on overlap, mirroring the rest of the config layer's precedence ladder.

### Supported source kinds

| Kind   | Manifest / config syntax                  |
| ------ | ----------------------------------------- |
| `path` | `{ path = "../fmt" }`                     |

`path` is the only patch source kind today.  Any other key is rejected as an unknown field.  New
kinds would extend [`PatchSource`] explicitly.

## Patch precedence

For each patched package name, Cabin walks the following layers top-down and keeps the first that
declares an entry.  Higher layers fully replace lower layers on overlap.

1. `[patch]` in the file pointed at by `CABIN_CONFIG` (`explicit-config`).
2. `[patch]` in the project-local `<root>/.cabin/config.toml` (`package-config`).
3. `[patch]` in the workspace-level `<workspace-root>/.cabin/config.toml` (`workspace-config`).
4. `[patch]` in `$XDG_CONFIG_HOME/cabin/config.toml` (or its `$HOME` fallback) (`user-config`).
5. `[patch]` in the workspace-root `cabin.toml` (`manifest`).
6. No patch.

The resolved provenance label appears verbatim under `patches[].provenance` in `cabin metadata` so
the chosen layer is auditable.

## Patch validation

Choose a fork that meets these requirements.

- The patch path must point at a directory containing a `cabin.toml`.  Missing files surface `patch
  for package <name> points to <path>, but that path does not contain a cabin.toml`.
- The patched package's `[package].name` must equal the patch table key.  Mismatches surface `patch
  for package <name> points to package <actual>; patch package name must match <name>`.
- The patched package must declare its own `version`.  One that it inherits surfaces `patch package
  <name> sets version = { workspace = true }; a patch must declare its own version`.  Other values
  it inherits come from [its own workspace](workspaces.md#the-workspace-a-package-inherits-from).
- For every active dependency edge that requests the patched name with a SemVer constraint, the
  patched package's `[package].version` must satisfy that constraint.  Mismatches surface `patch
  package <name> has version <ver>, which does not satisfy dependency requirement <req>`.
- Within a single layer the same name cannot appear twice (TOML table-key uniqueness already handles
  this); across layers the higher layer wins (documented above).

Only the selected packages and their dependencies constrain the fork's version.
If `app` requires `^1` and an unrelated member requires `^2`, `cabin resolve -p app`
accepts a fork at `1.0.0`. Selecting both members with `cabin resolve --workspace`
rejects that fork.

When resolving dependencies, Cabin checks an optional dependency's version requirement
if a feature enables it. A dev dependency constrains the fork when the command activates it.
For example, a fork at `1.0.0` can pass `cabin build` when only a dev dependency needs
`^2`, but `cabin test` for that package rejects it. Use a fork that satisfies all active
requirements, even when every dependency is available locally.

## Resolver / fetch / build integration

An unpatched workspace member can satisfy a version requirement during `cabin resolve`.
To build against that member, use a path dependency or add a `[patch]` entry for it.

Once patches are validated, Cabin treats them as *synthesized local-path packages*:

- The workspace loader stitches each patched manifest into the package graph as a local package.
  Existing workspace-loader behaviors (cycle detection, name uniqueness, dependency edges) apply
  unchanged.
- The artifact pipeline filters patched names from versioned- dep closure detection and from the
  registry-fetch pass; the patched working copy never enters the artifact cache.
- Feature resolution, dependency-kind handling, and target-conditioned dependencies flow through the
  patched manifest exactly as they would for any path dependency.
- Dependency resolution offers every local package - members, path dependencies, and patch forks
  - as the only candidate for its name, with the manifest's own dependencies and features.  The
  build links a registry package's edge only to a registry package or a patch, so such an edge onto
  a local name that is not patched fails resolution, naming the `[patch]` entry to add.  A registry
  edge onto a patched name selects the fork, and the fork's edges resolve like
  any package's: its version must satisfy every selected dependent's requirement (a mismatch is a
  resolution conflict whose explanation names the local supply), the edge's feature requests apply
  to the fork, and the optional dependencies those features enable are selected and checked for
  [`links`](manifest.md#links) collisions like any other, the versioned ones fetched and locked
  too.  A patch nothing local references is activated only when the solution selects its fork; a
  patched name that only a version the solution rejected would reach stays dormant and contributes
  nothing.

## Source replacement syntax

Source replacement redirects one supported index source to another. **Config-only** - manifests
cannot declare source replacements.

```toml
# .cabin/config.toml
[source-replacement]
"https://example.com/index" = { index-path = "../mirror" }
"/abs/old-index" = { index-url = "https://new.example.com/index" }
```

Each row carries exactly one of `index-path` or `index-url`.  Other fields (including `git` and
`replace-with = "<name>"`) are rejected with stable error messages.  A relative `index-path`
resolves against the directory of the config file that declares it, like `[registry] index-path`;
the lockfile, `cabin metadata`, and `cabin explain` keep it as written.

URLs containing `userinfo` (e.g., `https://user:pw@example.com/index`) are rejected at parse time so
credentials never leak into the lockfile, log output, or the metadata view.

A replacement declared in a project's own `.cabin/config.toml` takes effect only when the chain ends
at an existing directory inside the project or the project is in the user config's
[`[trust]`](config.md#trust) table; otherwise resolving against the index fails.

### Replacement chain + cycle detection

When the orchestration layer opens the configured index source, it walks the replacement map once:
each hop replaces the current locator with the entry's `replacement` value, until a locator with no
replacement is reached (the *terminal* source).  Keys and replacements match as written; only the
terminal `index-path` resolves against its config file's directory.  Cycles surface `source replacement cycle detected:
<hop-1> -> <hop-2> -> ...` before any index is opened.

## Per-command precedence

For each command that consults a patch / source-replacement policy:

1. `--no-patches` short-circuits patch application and source- replacement resolution for the
   command's dependency / index inputs.  Manifest `[patch]` and config `[patch]` entries do not add
   replacement packages, and config `[source-replacement]` entries do not rewrite the selected index
   source.  Ordinary `path = "..."` dependency declarations and ordinary dependency edges remain
   active.
2. Otherwise the merged manifest + config policy applies as described above.

Observability commands may still render configured policy as configuration data.  In particular,
`cabin explain source --no-patches <name>` still lists the merged `[source-replacement]`
declarations under `source_replacements`; the flag means they were not applied to resolve package
inputs.

`--no-patches` is available on `cabin metadata`, `cabin build`, `cabin run`, `cabin test`, `cabin
resolve`, `cabin update`, `cabin fetch`, `cabin vendor`, `cabin tree`, and `cabin explain`.

## Lockfile behavior

The lockfile records active patch policy and active source- replacement policy as deterministic
top-level arrays:

```toml
[[patch]]
package = "fmt"
version = "10.2.1"
kind = "path"
provenance = "manifest"
path = "../fmt"

[[source-replacement]]
original = "https://example.com/index"
original-kind = "index-url"
replacement = "../mirror"
replacement-kind = "index-path"
provenance = "user-config"
```

Old lockfiles without these arrays remain valid (the parser treats the missing fields as empty).
When preparing dependencies with `--locked` or `--frozen`, Cabin rejects a lockfile whose
arrays differ from the active policy.  To refresh it, omit both flags and keep the same policy.
Include the required packages and features.  Run `cabin resolve` for regular dependencies.
For example, if a locked install needs an optional dependency enabled by `ssl`, use
`cabin resolve --features ssl` to keep its lockfile entry.  To keep dev dependencies that
`cabin resolve` would omit, run `cabin test` for tests or `cabin build --example <name>`
for an example.

These commands leave the lockfile alone if the selected packages and features have no
versioned dependencies left to resolve.  If `--no-default-features` disabled the only
versioned dependency, omit that option on the command that includes it.

[`cabin update`](lockfile.md#cabin-update) refreshes only the policy when its own selection
has no versioned dependencies left to resolve.  It enables default features and may change
locked versions whenever it has dependencies to resolve.

[`cabin install --path`](installing-programs.md#the-lockfile) never writes the lockfile and
ignores project configuration files.  For a locked install, refresh the lockfile without any
patches or source replacements from those files.

## Metadata view

`cabin metadata --format json` adds two top-level arrays:

```json
"patches": [
  {
    "package": "fmt",
    "version": "10.2.1",
    "kind": "path",
    "path": "../fmt",
    "provenance": "manifest"
  }
],
"source_replacements": [
  {
    "original": "https://example.com/index",
    "original_kind": "index-url",
    "replacement": "../mirror",
    "replacement_kind": "index-path",
    "provenance": "user-config"
  }
]
```

Both arrays are sorted (patches by package name, replacements by `original`) and contain only
entries that survived validation.  `--no-patches` empties both arrays.

## Package + publish behavior

Patches are local development policy.  They never enter:

- the canonical per-version package metadata (`cabin package` derives metadata from the typed
  `Package`, which strips patch tables before serialization);
- the source archive (`cabin package` *rejects* manifests with a non-empty `[patch]` table - see
  below);
- the file / sparse-HTTP registry index;
- the lockfile's `[[package]]` array (only the orthogonal `[[patch]]` array reflects patch state).

`cabin package` returns `package <name> declares a [patch] table; patches are local development
policy and not publishable.  Remove the [patch] table from this manifest before packaging, or move
the patches to a .cabin/config.toml file.`

Config-derived patches and source replacements live entirely inside `.cabin/`, which `cabin package`
already excludes from deterministic source archives via `EXCLUDED_DIR_NAMES`.

## Layer boundaries

These responsibilities live outside this layer and are intentionally not handled here:

- **Vendor materialization.** `cabin vendor` may consume patch / source-replacement state during
  resolution, but writing the vendored tree is `cabin vendor`'s job, not the patch layer's.
- **Offline-mode enforcement.** `--offline` / `CABIN_NET_OFFLINE` are enforced by the CLI / config
  network policy, not by the patch layer.
- **Source replacement** swaps between the existing local-path and sparse-HTTP index source kinds;
  it does not add new registry protocols, authentication, or credential handling.

## Examples

### Local fork during development

```toml
# <workspace-root>/cabin.toml
[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"

[patch]
fmt = { path = "../forks/fmt" }
```

The fork at `../forks/fmt` ships a `cabin.toml` with `name = "fmt"` and a version that satisfies
`^10`.  `cabin build` resolves `fmt` to the fork without contacting the registry.  If another
registry dependency causes `cabin build` to write a lockfile, it also
[records the patch](lockfile.md#patch-and-source-replacement-arrays) so `--locked` re-runs see the
same state.

### Workspace-wide local index mirror

```toml
# <workspace-root>/.cabin/config.toml
[source-replacement]
"https://example.com/index" = { index-path = "../mirror" }
```

Every `cabin resolve / fetch / build / update` for this workspace uses
`<workspace-root>/.cabin/../mirror` as the effective index source.  Local config never leaks into
published metadata.

### Disabling patches for one invocation

```sh
cabin build --no-patches
```

The active manifest / config patch policy is ignored for this one run; ordinary dependency
declarations stay in effect.
