# Dependency kinds

A dependency is declared in the section for its **kind**:

| Section | Kind | Use |
| --- | --- | --- |
| `[dependencies]` | `normal` | Libraries that your targets link. |
| `[dev-dependencies]` | `dev` | Packages that only tests and examples need, such as a test framework. |
| `[build-dependencies]` | `build` | Tools that run on the build machine, such as a code generator.  Never linked into your targets. |

Each kind also has a form for some platforms only, `[target.'cfg(...)'.<kind>]` ([Target
dependencies](target-dependencies.md)).  The condition decides what is built, and what `cabin tree`
and `cabin explain` show.  Cabin loads and resolves the dependencies of every platform, so the
directory of a conditional `path` dependency must exist everywhere; one in `[dev-dependencies]`,
only for commands that use dev dependencies.  A library that the machine already has, such as one
from an OS package manager, is not a kind of its own: a package's build script supplies it, and that
package goes into the section that fits ([System dependencies](system-dependencies.md)).

## Manifest syntax

```toml
[dependencies]
"cabin-ports/fmt" = ">=10, <13"
util = { path = "../util" }

[dev-dependencies]
"cabin-ports/googletest" = "^1.17"

[build-dependencies]
gen = { path = "../gen" }
```

A dependency is one of these:

- a registry package, by its `"<scope>/<name>"` (a name without a scope exists only in a registry
  that somebody assembled as files, not in the hosted one) and a version requirement: a string, or
  `{ version = "..." }` when the entry has other fields;
- a local package, `{ path = "..." }`;
- a package that the workspace shares, `{ workspace = true }` ([Workspace dependency
  inheritance](#workspace-dependency-inheritance)).

Declaring a dependency makes it available to the package.  To link it, name it in the
[`deps`](manifest.md#target-dependencies) of a target.  It then also links the libraries that this
one needs, except those that a `shared-library` or `plugin` keeps to itself.

## Resolver behavior

- Every command that resolves dependencies resolves the **normal** and **build** ones, with
  everything they depend on, except [optional](#optional-dependencies) ones that no feature enables.
  So `cabin.lock`, `cabin fetch`, `cabin vendor`, `--locked` and `--offline` cover build tools too.
  A package used as a library and as a build tool has one version for both.
- **Dev** dependencies are resolved only for `cabin test`, `cabin tidy`, a `cabin build`, `cabin
  check` or `cabin run` that selects a test or an example, and a `cabin fetch` or `cabin vendor`
  with `--include-dev`, and only those of the packages you
  [select](workspaces.md#package-selection-flags).  `cabin publish` resolves those of the packages
  in its [consumer tests](package-format.md#consumer-tests).  The dev-dependencies of a dependency
  are not used, unless it is a selected package too.

A package may be declared under several kinds.  One version then has to satisfy every requirement
that the command resolves, and a [pre-release](lockfile.md#pre-release-versions) needs each of them to
ask for it.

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
(the build machine does not build a `shared-library` or `plugin` target);
an unknown name, a test or example target, or a target whose `required-features` the build context
leaves off is an error.  When several edges reach one dependency, the build machine builds every
listed target, plus the default targets if any edge omits `targets`.  A member's
`{ workspace = true }` entry may add `targets`.  `targets` is rejected on `[dependencies]` and
`[dev-dependencies]`, and an empty list is an error.  `cabin metadata` reports the list as the
dependency's `targets`.

A command that builds, such as `cabin build`, builds the packages in `[build-dependencies]`.  What
runs a build dependency's executable, or links its library, is the package's [build
script](build-scripts.md); without one, the package uses neither.  A package taken from a registry
has its build dependencies resolved, fetched, and built the same way, for the build script its index
entry [declares](build-scripts.md#which-build-scripts-run).  `cabin check` checks only the selected
packages' own sources, and builds build dependencies only when one of those packages, or one that
their other dependencies reach, has a build script.

## Lockfile behavior

`cabin.lock` records versions, not kinds.  Cabin reads the kinds from your manifests and the package
index each time.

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

| Command | Dependencies it uses |
| --- | --- |
| `cabin build`, `check`, `run` | Normal and build.  Also dev with `--test <name>`, `--example <name>`, `--tests`, `--examples` or `--all-targets`, where the command has the flag (Cabin 0.18.0 has none of them). |
| `cabin test` | Normal, build and dev.  With `--allow-no-tests` and without `--test`, it resolves none if the selected packages declare no test target. |
| `cabin tidy` | Normal and dev, because it reads test and example sources.  Registry packages among them [do not work](tidy.md#versioned-dependencies).  It builds no build dependencies, because it runs no [build script](tidy.md), so what one generates is missing.  The directory of a local one must exist all the same.  Cabin 0.18.0 fails when a test links a dev dependency. |
| `cabin resolve`, `cabin update`, `cabin install` | Normal and build. |
| `cabin fetch`, `cabin vendor` | Normal and build.  Also dev with [`--include-dev`](vendoring-offline.md#selection), which Cabin 0.18.0 lacks. |
| `cabin metadata` | Lists all three, each with its `dependency_kind`: normal, then dev, then build, and by name within a kind. |
| `cabin package`, `cabin publish` | Write all three into the package's [metadata](#package-and-index-metadata).  `cabin publish` also [builds the package](package-format.md#publish-verification) by default, with normal and build dependencies. |

### `cabin add`

```sh
cabin add cabin-ports/zlib@^1.4              # a registry package, with a requirement
cabin add cabin-ports/zlib                   # the source Cabin finds
cabin add --path ../util                     # a local package, whose name Cabin reads there
cabin add --dev cabin-ports/googletest@^1.17
```

`cabin add` writes to `[dependencies]`, or with `--dev` or `--build` to the section for that kind.
`--platform 'cfg(...)'` picks the table for the [platforms that match](target-dependencies.md).
Except with `--build`, it then reminds you to name the dependency in a target's `deps`.  [Cabin
0.18.0 can do less](#cabin-add-and-cabin-remove-in-0180).

- `--features <names>`, for one dependency at a time, and `--no-default-features` set those fields.
  `--default-features` turns the defaults on again: it removes `default-features`, or writes `true`
  in a `workspace = true` entry, whose shared entry may turn them off.
- `--optional` makes the dependency [optional](#optional-dependencies).  `--no-optional` undoes
  that, and removes the `dep:<name>` entries of `[features]` that need it.

An entry that the table already has is updated in place.  The command replaces its source and the
fields you name, and keeps the other fields with their comments.  The comments above a field that it
removes go too, and so does the one on its line, unless the line holds another field.  `--features`
adds to the names the entry lists, unless the entry changes between a registry, a path and a
workspace source: then it takes only the names you give.

`cabin add` leaves `cabin.lock` unchanged.  A registry dependency enters it once a command that
[writes the lockfile](lockfile.md#cabin-resolve) resolves it.

### A name without a requirement

`cabin add <name>` writes the first source it finds for the name:

1. The one the edited table, or else another dependency table of the manifest, already gives it.
2. `workspace = true`, when `[workspace.dependencies]` has the name.
3. The path of the workspace member of that name, or of a package that a member depends on by path.
   The workspace is the one [every command finds](workspaces.md#workspace-root-discovery), also with
   `--manifest-path`.
4. The newest release in the index, as a requirement for compatible versions: `"1.10.0"` allows
   every 1.x from 1.10.0 on.  The newest release is the greatest version without a pre-release tag,
   or the greatest pre-release when the package has nothing else.  Yanked versions, and those this
   Cabin [cannot read](package-index.md#unreadable-versions), are passed over.  A
   [`[patch]`](patch-overrides.md) entry for the name does not change the requirement.  Without such
   an entry, Cabin stops before this lookup if a `path` dependency in `[dev-dependencies]` does not
   load, because it then cannot tell whether the name is that of a local package.

Only the last one reads an index: the one [resolution uses](remote-registry.md#the-default-registry),
or the one `--index-path` or `--index-url` names, and only this package's entry, without its archive.
`<name>@<req>`, `<name>@*` included, and `--path` never read one.

`cabin add` checks `--features` against the package it finds by path (including `--path`) or the
newest release it looks up in the index.  The package must declare each name except
[`default`](features.md#optional-dependencies-and-the-feature-resolver).  When you give a version
requirement or reuse a source from the manifest or workspace dependency tables, `cabin add` leaves
that check to dependency resolution.

### `cabin remove`

`cabin remove <name>...` deletes the entries from `[dependencies]`, or from the section that
`--dev`, `--build` or `--platform 'cfg(...)'` selects.  It also deletes what no longer works without
them:

- a `dep:<name>` entry of `[features]`, unless an optional normal or build declaration is left;
- a `<name>/<feature>` entry of `[features]`, unless a normal or build declaration is left;
- the name in a target's `deps`, unless a normal declaration is left, or a dev one for a `test` or
  `example` target.

A declaration for some platforms counts as one that is left.

A comment directly above a deleted header or entry goes with it.  One that an empty line separates
from a header stays.  A table that becomes empty is removed, unless that would change the
[order](target-dependencies.md#order-of-the-conditions) of the `cfg(...)` keys that hold more than
dependencies.  A removal that would change the order even so is refused.

### What both commands keep

`cabin add` and `cabin remove` keep the formatting and comments of everything they do not remove,
except the spacing inside a `{ ... }` entry that they update, and the line endings (LF in a file
that mixes LF and CRLF).  In a dependency table written as `{ ... }` over several lines, `cabin
remove` can also delete the comment at the end of the line above the entry, or put that of the
deleted entry in its place.  Both commands change nothing when they cannot add or find one of the
names, and `--dry-run` reports the change without writing it.  The [manifest size
limit](manifest.md#validation) applies to the result, also in a dry run.

### `cabin add` and `cabin remove` in 0.18.0

In Cabin 0.18.0:

- Both commands take one name and have no `--build`, `--platform` or `--dry-run`.  In a workspace
  they need `--package`, except with the `--manifest-path` of a member, which refuses it.  They
  change every line ending to LF.
- `cabin add` needs a requirement or `--path`, which is relative to the manifest, and has no
  `--optional`, `--no-optional`, `--default-features`, `--index-path` or `--index-url`.  It does not
  check the names in `--features`.
- `cabin add` replaces an existing entry whole, so its features and other fields are lost.
- `cabin remove` leaves the name in `[features]` and in the `deps` of your targets.  When it empties
  a table, it also deletes the comments above the table, even after an empty line.

## Package and index metadata

A package's [metadata document](package-format.md#canonical-metadata) has a table per kind:
`dependencies`, `dev-dependencies` and `build-dependencies`, the last two only when they are not
empty.  The hosted registry's index keeps all three.  A file registry (`cabin publish
--registry-dir`) records only `dependencies` and `build-dependencies`, the ones that resolution
follows.

## Optional dependencies

An entry of `[dependencies]` or `[build-dependencies]` may be optional:

```toml
[dependencies]
"cabin-ports/zlib" = { version = "^1.4", optional = true }

[features]
compression = ["dep:cabin-ports/zlib"]
```

Cabin resolves, fetches, locks and builds it only once a feature enables it, through `dep:<name>` or
`<name>/<feature>`.  This holds for the optional dependencies of registry packages too.  The
directory of an optional `path` dependency must exist, with its `cabin.toml`, even when no feature
enables it.  Naming an optional dependency in a target's `deps` does not enable it: see [Targets
that use an optional dependency](features.md#targets-that-use-an-optional-dependency).

An optional build dependency is built for the build machine, and offered to the package's [build
script](build-scripts.md), only once enabled.  An entry of `[dev-dependencies]` cannot be optional.

Every entry also accepts `features = [...]` and `default-features = false`.  When several packages
depend on the same one, it gets all the features any of them asks for, separately for the program
and for [build dependencies](#build-dependencies) ([Features](features.md)).  Resolution takes both
together: a feature that only a build tool asks for can add dependencies to `cabin.lock` and to the
check of [`links`](manifest.md#links) for the program.
