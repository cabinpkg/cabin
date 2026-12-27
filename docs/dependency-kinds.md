# Dependency kinds

Cabin classifies every dependency into one of three **kinds**, each declared under its own manifest
section:

| Section                  | Kind     | What it means                                                  |
|--------------------------|----------|-----------------------------------------------------------------|
| `[dependencies]`         | `normal` | Linked into ordinary builds.                                    |
| `[dev-dependencies]`     | `dev`    | For tests / examples / local development tasks.                 |
| `[build-dependencies]`   | `build`  | Tools built for the build machine; never linked into the dependent. |

A library the machine already holds, such as one an OS package manager installed, is not a kind of
its own: a package's build script supplies it, and that package is declared under whichever section
fits.  See [`system-dependencies.md`](system-dependencies.md).

Every kind also accepts the platform-conditional form `[target.'cfg(...)'.<kind>]`.  Resolution
and the lockfile include the declaration whatever its condition; the build evaluates the condition
for the platform it builds for (the build machine, or the `--target` platform) and leaves
non-matching declarations out.  The full grammar and
evaluation rules live in [`target-dependencies.md`](target-dependencies.md).

## Manifest syntax

```toml
[package]
name = "demo"
version = "0.1.0"

[dependencies]
fmt = ">=10 <11"

[dev-dependencies]
gtest = "^1.14"

[build-dependencies]
gen = { path = "../gen" }
```

`[dependencies]`, `[dev-dependencies]`, and `[build-dependencies]` accept the following value forms:

- bare version-requirement string (`name = ">=10"`),
- `{ version = "..." }`,
- `{ path = "../local" }`,
- `{ workspace = true }` (looks up `[workspace.dependencies]` - see
  [Workspace dependency inheritance](#workspace-dependency-inheritance)).

## Resolver behavior

The Cabin resolver runs over the union of dependency kinds that participate in *ordinary* commands:

- **Normal** dependencies - included.
- **Build** dependencies - included, with everything they reach, so `cabin.lock`, `fetch`, `vendor`,
  `--locked`, and `--offline` cover build tools.  A package used as a build tool and as a library
  resolves to one version for both.
- **Dev** dependencies - **excluded by default**.  Declaration only for ordinary commands.  They
  round-trip through metadata but are not resolved, fetched, or built.  `cabin test`, and a `cabin
  build`, `cabin check`, or `cabin run` that selects a test or an example, activate them as real graph
  edges for the *selected* primary packages so tests and examples can link against test-only
  packages - see [`docs/testing.md`](testing.md).  The activation never propagates: a
  transitive dep's own dev-deps stay declaration-only.

The same package name may appear under multiple kinds (e.g. a package used both as a normal dep and
as a dev dep).  The resolver sees the normal- and build-kind requirements during ordinary commands;
`cabin test` joins the selected packages' dev-kind requirements on top.

## Build dependencies

A build dependency is a tool for the build machine, such as a code generator.  Cabin builds its
package in the **build context**, apart from the packages it links for the platform it builds for
(the **target context**):

- The build dependency's default targets (libraries and executables), or the targets its entry
  lists in `targets`, and the packages they link are built for the build machine, under
  `<build-dir>/<profile>/build-machine/packages/<pkg>/`.
  A package both contexts use is built twice, once per context, and the two never share objects.
- Features unify per package within a context, never across: an edge in one context cannot turn on
  a feature of the other context's copy.
- A `[features]` entry that names a build dependency reaches the build machine's copy: `dep:gen`
  enables an [optional](#optional-dependencies) `gen`, and `gen/x` requests feature `x` of it.  When
  the package also lists the name under `[dependencies]`, the entry applies to both declarations,
  each in its own context.
- A `[target.'cfg(...)'.build-dependencies]` condition is evaluated for the platform of the package
  that declares it; everything inside the build context evaluates `cfg(...)` for the build machine.
- `links` uniqueness applies per context: a build tool and the program may each link one package
  claiming an identity, but neither may link two.
- Without `--target`, the build context uses the build's compilers and environment flags
  (`CFLAGS` and friends).  With `--target`, it uses the build machine's own toolchain, chosen by
  `HOST_CC`, `HOST_CXX`, and `HOST_AR`, and no environment flags.  See
  [toolchains](toolchains.md#building-for-another-platform).

A build-dependency entry may name the targets to build with `targets`:

```toml
[build-dependencies]
gen = { path = "../gen", targets = ["gen"] }
```

The build machine then builds the listed targets, and the libraries a listed executable links,
instead of the dependency's other targets.  Each name must be a library, header-only, or executable target of that dependency
(the build machine does not build a `shared-library` or `plugin` target yet);
an unknown name, a test or example target, or a target whose `required-features` the build context
leaves off is an error.  When several edges reach one dependency, the build machine builds every
listed target, plus the default targets if any edge omits `targets`.  A member's
`{ workspace = true }` entry may add `targets`.  `targets` is rejected on `[dependencies]` and
`[dev-dependencies]`, and an empty list is an error.  `cabin metadata` reports the list as the
dependency's `targets`.

`cabin build`, `run`, and `test` build build dependencies.  What runs a build dependency's
executable, or links its library, is the package's [build script](build-scripts.md); without one,
the build runs nothing.  A package taken from a registry has its build dependencies resolved,
fetched, and built the same way, for the build script its index entry
[declares](build-scripts.md#which-build-scripts-run).  `cabin check` checks
only the selected packages' own sources, and builds build dependencies only when a build script has
to run first.

## Lockfile behavior

The lockfile records resolved package versions; dependency-kind metadata is not duplicated there
because the resolver re-runs from the manifest on every command and re-decides which kinds to
include.

## Workspace dependency inheritance

A `[workspace]` root declares shared dependencies in one table, `[workspace.dependencies]`:

```toml
[workspace]
members = ["packages/*"]

[workspace.dependencies]
fmt = ">=10"
gtest = "^1.14"
gen = "^1"
mathlib = { path = "components/mathlib" }
```

An entry is a version requirement, as a string or as `{ version = "..." }`, or a local package, as
`{ path = "..." }`.  The path is relative to the workspace root, whichever member uses it; a path a
member writes itself is relative to that member.

A member opts into a shared dependency with `{ workspace = true }`.  The section it writes the entry
in decides the kind, so one shared entry can serve several sections:

```toml
[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = { workspace = true }
gen = { workspace = true }
mathlib = { workspace = true }

[dev-dependencies]
gtest = { workspace = true }

[build-dependencies]
gen = { workspace = true }
```

A shared entry may also set `features` and `default-features`.  A member's own `features` are added
to the shared ones, and its own `default-features`, when present, replaces the shared value:

```toml
# Workspace root
[workspace.dependencies]
codec = { version = "^1", features = ["base"], default-features = false }

# Member: features `base` and `extra`, without the defaults
[dependencies]
codec = { workspace = true, features = ["extra"] }
```

The other fields stay in the member's entry, next to `workspace = true`: `optional`,
`ignore-interface-standard`, and, on build dependencies, `targets`.  The shared entry accepts none
of them.

A section that needs another requirement for a shared name writes it (`gen = "^1.2"`) instead of the
marker.  One version still has to satisfy every requirement a command resolves for that name (see
[Resolver behavior](#resolver-behavior)).  If `[workspace.dependencies]` does not declare the name,
Cabin reports an error naming the dependency, the package, and the section.

## Command behavior

| Command                              | Behavior                                                                                                |
|--------------------------------------|----------------------------------------------------------------------------------------------------------|
| `cabin add`                          | Adds an entry for each named dependency to `[dependencies]`, `[dev-dependencies]` with `--dev`, or `[build-dependencies]` with `--build`, preserving the manifest's formatting and comments. `--platform 'cfg(...)'` picks the table for the [platforms that match](target-dependencies.md) instead. Writes registry deps (`<scope>/<name>@<req>`), local path deps (`--path <dir>`), and, for a name alone, [the source it finds](#a-name-without-a-requirement). Changes nothing if it cannot add one of them; `--dry-run` reports the change without writing it.  `--features`, for one dependency at a time, and `--no-default-features` set those fields; `--default-features` (which conflicts with `--no-default-features`) removes an existing `default-features` key, or writes `true` in a `workspace = true` entry, whose shared entry may disable them.  `--optional` makes the dependency [optional](#optional-dependencies); `--no-optional` undoes that and removes the `dep:<name>` entries of `[features]` that need it.  An entry the table already has is updated in place: its source and the fields the command names are replaced, except that `--features` adds the names the entry's list lacks to its end (an entry that changes between a registry, path, or workspace source takes the named features alone), and its other fields (such as `ignore-interface-standard` and `targets`) stay, as do the comments on them and around the entry.  Except with `--build`, prints a note reminding you to add each dependency to a target's `deps` to link it (declaring it here only makes it *available* - see [Target dependencies](manifest.md#target-dependencies)). |
| `cabin remove`                       | Deletes the named entries from `[dependencies]`, `[dev-dependencies]` with `--dev`, or `[build-dependencies]` with `--build`, or with `--platform 'cfg(...)'` from the table for that condition; removes the table when it becomes empty (it stays if the [order](target-dependencies.md#order-of-the-conditions) of the `cfg(...)` keys that hold more than dependencies would otherwise change; a removal that changes it even so is refused).  Also deletes the `[features]` entries and target `deps` that no declaration left makes work: `dep:<name>` needs an optional normal or build declaration, `<name>/<feature>` a normal or build one, and `deps` a normal one, or a dev one in a `test` or `example` target.  A conditional declaration counts as one.  A comment directly above a header or entry that goes is deleted with it; one that an empty line separates from a header stays.  Changes nothing if a name is absent.  `--dry-run` reports the change without writing it. |
| `cabin metadata`                     | Reports each dependency with its `dependency_kind`.                                                      |
| `cabin resolve` / `update` / `fetch` | Walks normal and build deps; excludes dev deps.                                                          |
| `cabin build`                        | Same resolution as above.  Only **normal**-kind edges link into ordinary C/C++ targets - dev and build deps cannot resolve through `target.<X>.deps`.  Build deps build for the build machine (see [Build dependencies](#build-dependencies)).  With `--test <NAME>`, `--example <NAME>`, `--tests`, `--examples`, or `--all-targets` (also on `cabin check`, and `cabin run --example`), dev deps are walked as under `cabin test`. |
| `cabin test`                         | Walks normal deps **plus** `[dev-dependencies]` of the selected primary packages, so `test` targets can depend on test-only packages.  Dev-dep activation never propagates to transitive deps. |
| `cabin tidy`                         | Activates the same dev dependencies as `cabin test`, because it analyzes `test` and `example` targets.  Registry dependencies are not supported. |
| `cabin vendor`                       | Follows normal and build dependencies by default. On main, [`--include-dev`](vendoring-offline.md#selection) adds the same dev dependencies as `cabin test`. |
| `cabin package`                      | Includes per-kind dependency tables in the canonical metadata document.                                  |
| `cabin publish --dry-run`            | Validates the same metadata; never modifies a registry.                                                   |
| `cabin publish --registry-dir`       | Publishes the per-kind metadata into the local file registry.                                             |

`cabin add` and `cabin remove` keep a manifest's LF or CRLF line endings. If the file mixes
the two, they write LF. Both commands check the [manifest size limit](manifest.md#validation)
after applying the line endings, even during a dry run.

Output ordering is deterministic in every command: dependency kinds iterate in canonical order
(`normal`, `dev`, `build`), and names sort ascending within each kind.

### A name without a requirement

`cabin add <name>` writes the first source it finds for the name:

1. The one the edited table, or else another dependency table of the manifest, already gives it.
2. `workspace = true`, when `[workspace.dependencies]` has the name.
3. The path of the workspace member of that name, or of a package that a member depends on by path.
   The workspace is the one [every command finds](workspaces.md#workspace-root-discovery), also with
   `--manifest-path`.
4. The newest release in the index, as a requirement for compatible versions: `"1.10.0"` allows every
   1.x from 1.10.0 on.  The newest release is the greatest version without a pre-release tag, or the
   greatest pre-release when the package has nothing else.  Yanked versions are passed over.  A
   [`[patch]`](patch-overrides.md) entry for the name does not change the requirement.
   While the path dependency of a test does not load, `cabin add` cannot tell what is local and stops here.

Only the last one reads an index: the one [resolution uses](remote-registry.md#the-default-registry),
or the one `--index-path` or `--index-url` names, and only this package's entry, without its archive.
`<name>@<req>`, `<name>@*` for any version, and `--path` never read one.

`cabin add` checks `--features` against the package it finds by path (including `--path`) or the
newest release it looks up in the index.  The package must declare each name except
[`default`](features.md#optional-dependencies-and-the-feature-resolver).  When you give a version
requirement or reuse a source from the manifest or workspace dependency tables, `cabin add` leaves
that check to dependency resolution.

`cabin add` leaves `cabin.lock` unchanged.  A registry dependency enters it once a command that
[writes the lockfile](lockfile.md#cabin-resolve) resolves it.

## Package and index metadata

`cabin package` emits a canonical per-version metadata document that round-trips dependency kinds.
The on-disk shape is:

```json
{
  "schema": 1,
  "name": "demo",
  "version": "0.1.0",
  "dependencies":      { "fmt":     ">=10 <11" },
  "dev-dependencies":  { "gtest":   "^1.14" },
  "build-dependencies": { "gen":    "^2" },
  "yanked":   false,
  "checksum": "sha256:...",
  "source":   { "type": "archive", "path": "...", "format": "zip" }
}
```

Empty kind tables are omitted, so manifests that only use `[dependencies]` produce the exact
byte-for-byte metadata they always did.

An index version entry carries the document's dependency tables, except that a file registry
(`cabin publish --registry-dir`) records only `dependencies` and `build-dependencies`, the tables
resolution follows; the hosted registry keeps `dev-dependencies` as well.  The archive identity also
moves: an index version entry replaces the document's top-level `checksum` / `source` with the
per-revision map described in [`package-index.md`](package-index.md#packaging-revisions).

## Optional dependencies

Cabin package dependencies in `[dependencies]` and `[build-dependencies]` may declare
`optional = true`:

```toml
[dependencies]
openssl = { version = "^3", optional = true }
```

Optional dependencies only enter ordinary resolution / fetch / build when a feature enables them via
`dep:<name>` or `<name>/<feature>` from `[features]`.  Until then they appear in package / index
metadata, but the declaration selects, fetches and locks nothing.  Per-edge `features = [...]`
and `default-features = false` are also supported and are applied additively across all dependency
edges that include the same package - see [`features.md`](features.md) for the full feature-resolution
behavior.  Naming an optional dependency in a target's `deps` does not enable it; see
[Targets that use an optional dependency](features.md#targets-that-use-an-optional-dependency).

An optional build dependency is built for the build machine, and offered to the package's
[build script](build-scripts.md), only once enabled.  `optional = true` is **not** supported on
`[dev-dependencies]`.  The manifest layer reports the violation as `OptionalNotSupportedForKind`.

## Scope

- **Registry optional dependencies follow feature requests.** Dependency resolution unifies the
  feature requests on every selected edge, local or registry, and enables a registry package's
  optional dependencies exactly when those features do (see [`features.md`](features.md)).
