# Patch, override, and source replacement

A *patch* builds a local copy of a package instead of the one from the registry, for example to try
a fix in a dependency.  *Source replacement* uses one package index in place of another, such as a
mirror.  Both are local settings: they change nothing for those who depend on a package you publish.

## Patch syntax

A patch names a package and the local directory that supplies it.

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

A patch in a [configuration file](config.md) looks the same.  A relative path starts at the
directory of that file, so `../forks/fmt` here is `forks/fmt` in the project.

### Supported source kinds

| Kind   | Manifest / config syntax                  |
| ------ | ----------------------------------------- |
| `path` | `{ path = "../fmt" }`                     |

Any other key is an error.

## Patch precedence

For each patched package name, Cabin walks the following layers top-down and keeps the first that
declares an entry.

1. `[patch]` in the file pointed at by `CABIN_CONFIG` (`explicit-config`).  With `CABIN_CONFIG` set
   and not empty, Cabin does not read the files of the next three layers.
2. `[patch]` in the project-local `<root>/.cabin/config.toml` (`package-config`).
3. `[patch]` in the workspace-level `<workspace-root>/.cabin/config.toml` (`workspace-config`).
4. `[patch]` in `$XDG_CONFIG_HOME/cabin/config.toml` (or its `$HOME` fallback) (`user-config`).
5. `[patch]` in the workspace-root `cabin.toml` (`manifest`).
6. No patch.

`cabin metadata` shows the chosen layer, by the name in parentheses, under `patches[].provenance`.

## Patch validation

Choose a fork that meets these requirements.

- The patch path must point at a directory containing a `cabin.toml`.  Otherwise the error is `patch
  for package <name> points to <path>, but that path does not contain a cabin.toml`.
- The patched package's `[package].name` must equal the patch table key.  Otherwise the error is
  `patch for package <name> points to package <actual>; patch package name must match <name>`.
- The patched package must declare its own `version`.  For one that it inherits, the error is `patch
  package <name> sets version = { workspace = true }; a patch must declare its own version`.  Other
  values it inherits come from [its own
  workspace](workspaces.md#the-workspace-a-package-inherits-from).
- Unless it is the root package itself, the patched package must not declare `[patch]`,
  `[profile.<name>]`, `[toolchain]` or `[build] compiler-wrapper`: [only the root manifest
  may](profiles.md#workspace-scope).  Cabin ignores the last three in a package from a registry, so
  remove them from a copy of one.
- For every active dependency edge that requests the patched name with a SemVer constraint, the
  patched package's `[package].version` must satisfy that constraint.  A requirement for another
  platform counts too.  Otherwise the error is `patch package <name> has version <ver>, which does
  not satisfy dependency requirement <req>`, or a resolver conflict when the edge is reached through
  a registry package.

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

Cabin builds a fork as a local package, like a path dependency.  Its own dependencies, also those
for some platforms, and its own features apply, and nothing of it is downloaded.

A fork also replaces the package for registry packages that depend on it.  Its version must meet the
requirement of each selected dependent; otherwise resolution fails and the message names the fork.
The features that a dependent requests apply to the fork.  An optional registry dependency that they
enable is resolved and locked, an optional path dependency is available to the build but not locked,
and both are checked for [`links`](manifest.md#links).

Registry packages can use a workspace member or path dependency only when a `[patch]` entry points
to its directory.  Without one, a command fails when a registry package that it uses depends on that
name, even if the registry has the package and even if the selected packages do not use the local
one.  Resolution already reports it: either no version fits, since Cabin considers only the local
one, or the message says which `[patch]` entry to add.  In two cases `cabin resolve` can succeed and
a later command still fail.  One is the name of the root package.  A `[patch]` entry for it, such as
`path = "."`, helps unless the root package itself uses that registry package, which is a dependency
cycle.  The other is a package that is no workspace member and comes in only through a path in
`[dev-dependencies]`, directly or as a path dependency of such a package.  Only the commands that
use dev dependencies refuse that one, such as `cabin test`.

A patch that no local package refers to is used only when the resolution needs that package.  Cabin
loads every fork all the same: one that is not valid is an error even when nothing uses it, and so
is one with the name of a workspace member, or of a path dependency that the command loads, in
another directory.

## Source replacement syntax

Source replacement works in configuration files only, not in a manifest.

```toml
# .cabin/config.toml
[source-replacement]
"https://example.com/index" = { index-path = "../mirror" }
"/abs/old-index" = { index-url = "https://new.example.com/index" }
```

Each row carries exactly one of `index-path` or `index-url`.  Any other field, such as `git` or
`replace-with`, is an error.  A relative `index-path` resolves against the directory of the config
file that declares it, like `[registry] index-path`; the lockfile, `cabin metadata`, and `cabin
explain` keep it as written.

A URL with a user name or password (`https://user:pw@example.com/index`) is an error, because the
URL is written to the lockfile and to the output.  Cabin does not look for secrets in the rest of
the URL, so put none in a query parameter either.

A replacement declared in a project's own `.cabin/config.toml` takes effect only when the chain ends
at an existing directory inside the project or the project is in the user config's
[`[trust]`](config.md#trust) table; otherwise resolving against the index fails.

### Replacement chain + cycle detection

The key is the index that Cabin would otherwise use, spelled the same:

- a URL as the configuration or `--index-url` gives it, a trailing slash included, or
  `https://registry.cabinpkg.com` for the default registry;
- a path as `--index-path` gives it, though a `/` at its end makes no difference;
- for a [`[registry]`](config.md#registry) `index-path`, the path that `cabin metadata` shows as
  `config.registry.value`.  Cabin puts a relative path after the directory of the config file and
  keeps the `..` in it: `../reg` in `/home/me/app/.cabin/config.toml` is
  `/home/me/app/.cabin/../reg`.

Cabin warns, before it opens the index, about two likely mistakes:

- a key that names an index of the chain, but in another spelling, so that it does not apply: a URL
  with another scheme, letter case in the host, spelling of the default port or `/` at the end, or a
  path written another way, such as one relative to the config file;
- keys in the project's configuration that all name some other index, when nothing replaces the one
  in use and neither `--index-path`, `--index-url` nor the user's configuration chose it.

A key that leads to that index is no mistake, nor is one that, spelled like the index, would make no
difference or lead into a cycle.  Cabin does not warn about a path with a `:` in it either, the
directories above it included and the `:` of a Windows drive aside: that is most likely a URL given
by mistake, which fails with an error of its own.

A warning changes nothing about which index Cabin uses, and of a URL it shows only the scheme, the
host and the port.  A key in the user's configuration for some other index gets no warning, because
other projects may need it.

**A replacement also redirects writes.**  When the registry comes from the configuration, `cabin
publish` and `cabin yank` with [`-Z remote-registry`](remote-registry.md) go to its replacement, and
fail if that is an `index-path`.  `cabin search`, `login` and `logout` use the replacement too, and
fail in the same case, but `login` and `logout` [read only the user-level
configuration](remote-registry.md#cabin-login-and-cabin-logout), so they miss one that the project
declares.  With `--index-url`, these five commands use exactly the registry that it names, whatever
the replacements say.  `cabin login` signs in [only to the hosted registry or a loopback
one](remote-registry.md#minting-a-session-token), however it was chosen.

A replacement can itself be a key, again as written, and Cabin follows the chain to its end.  A
chain that returns to an earlier source is an error: `source replacement cycle detected: <hop-1> ->
<hop-2> -> ...`.

## Per-command precedence

`--no-patches` turns off every patch and source replacement, from the manifest and from the
configuration, for one command.  Path dependencies stay as they are.  `cabin explain source
--no-patches --format json <name>` still lists the configured replacements under
`source_replacements`, but does not use them.

`--no-patches` is available on `cabin metadata`, `cabin build`, `cabin check`, `cabin run`, `cabin
test`, `cabin resolve`, `cabin update`, `cabin fetch`, `cabin vendor`, `cabin tree`, and `cabin
explain`.

## Lockfile behavior

The lockfile records the patches and source replacements in effect, also those that this resolution
did not need:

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

When preparing dependencies with `--locked` or `--frozen`, Cabin rejects a lockfile whose arrays
differ from the active ones.  To refresh it, omit both flags and keep the same patches and
replacements.  Include the required packages and features.  Run `cabin resolve` for regular
dependencies.  For example, if a locked install needs an optional dependency enabled by `ssl`, use
`cabin resolve --features ssl` to lock it.  `cabin resolve` does not lock dev dependencies: run
`cabin test` for tests or `cabin build --example <name>` for an example.

These commands leave the lockfile alone if the selected packages and features have no
versioned dependencies left to resolve.  If `--no-default-features` disabled the only
versioned dependency, omit that option on the command that includes it.

[`cabin update`](lockfile.md#cabin-update) refreshes only these arrays when its own selection has no
versioned dependencies left to resolve.  It enables default features and may change locked versions
whenever it has dependencies to resolve.

[`cabin install --path`](installing-programs.md#the-lockfile) never writes the lockfile and
ignores project configuration files.  For a locked install, refresh the lockfile without any
patches or source replacements from those files.

## Metadata view

`cabin metadata --format json` has two arrays for them:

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

Patches are sorted by package name, and replacements by `original`, those of an `index-path` first
and compared directory by directory.  `--no-patches` empties both arrays.

## Package + publish behavior

Patches and source replacements never enter a package's metadata or a registry index.

`cabin package` refuses a manifest with an entry in `[patch]`: `package <name> declares a [patch]
table; patches are local development policy and not publishable.  Remove the [patch] table from this
manifest before packaging, or move the patches to a .cabin/config.toml file.`

Patches in `.cabin/config.toml` do not stop `cabin package`, and archives leave out the whole
`.cabin/` directory.  A [`CABIN_CONFIG`](config.md#file-locations) file elsewhere in the package is
archived like any other file.

## Examples

### Local fork during development

```toml
# <workspace-root>/cabin.toml
[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
fmt = ">=10.0.0 <11.0.0"

[patch]
fmt = { path = "../forks/fmt" }

[target.app]
type = "executable"
sources = ["src/main.cc"]
deps = ["fmt"]
```

The fork at `../forks/fmt` ships a `cabin.toml` with `name = "fmt"` and a version that satisfies
`>=10.0.0 <11.0.0`.  Builds of `app` use the fork, without contacting the registry for `fmt`.

### Workspace-wide local index mirror

```toml
# <workspace-root>/.cabin/config.toml
[source-replacement]
"https://registry.cabinpkg.com" = { index-path = "../mirror" }
```

Commands that resolve, fetch or build the workspace's dependencies read `<workspace-root>/mirror`
instead of the default registry.  [`cabin install`](installing-programs.md) ignores this file.

### Disabling patches for one invocation

```sh
cabin build --no-patches
```
