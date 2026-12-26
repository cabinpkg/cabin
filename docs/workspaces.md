# Workspaces

Cabin treats a workspace as a package graph rooted at one `cabin.toml` that declares a `[workspace]`
table.  The root manifest may itself be a package (`[package]` is allowed alongside `[workspace]`)
or a pure workspace root (`[workspace]` only).

Use the `members`, `exclude` and `default-members` arrays in `[workspace]` to choose which
directories belong to the workspace and which packages commands select by default. Members
can opt into shared language standards, [package fields](#workspace-package-fields), and
[dependency requirements, local paths and features](dependency-kinds.md#workspace-dependency-inheritance).
Cabin can [find the root](#workspace-root-discovery) from a member directory, where you can
use the same [package-selection flags](#package-selection-flags) as at the root.

## Manifest syntax

```toml
[workspace]
members = [
  "libs/*",
  "tools/driver",
]
exclude = [
  "libs/experimental",
]
default-members = [
  "libs/core",
  "tools/driver",
]

[workspace.dependencies]
fmt    = ">=10 <11"
spdlog = "^1.12"
```

A member `cabin.toml` opts into a shared dependency with:

```toml
[dependencies]
fmt = { workspace = true }
```

### Rules

- `members`, `exclude`, and `default-members` entries are paths in which any component can be a glob
  of `*`, `?`, and `[...]`, such as `libs/*`, `libs/net-*`, or `plugins/*/core`.  A glob stands for
  the matching directories at its own level.  `**` is an error.  In a directory name that contains
  one of these characters, write it as a class, such as `v[[]1]` for `v[1]`.
- Excluded paths are removed from the candidate set before any member is loaded.  An exclude pattern
  that does not drop at least one member is an error.
- A `default-members` entry stands for the members it matches: a package that `members` does not name,
  or that `exclude` removes, is not one.  An entry that matches no member is an error.
- A member whose directory or `cabin.toml` is a symlink is the package that the link leads to.  It
  may lie outside the workspace directory and builds like any other, but `cabin add`,
  `cabin remove`, `cabin fmt` (without `--check`), and `cabin tidy --fix` refuse to modify it from
  the workspace, `--package` included; run them in the directory that holds the package's own
  `cabin.toml`.  `cabin fmt` and `cabin tidy` cannot load a package there that inherits from the
  workspace, unless another workspace there lists it.  A root `cabin.toml` that is a symlink to
  elsewhere is refused in the same way.  Run without `--package` in a directory whose `cabin.toml` is
  a symlink, `cabin add` and `cabin remove` replace the symlink and leave its target alone.
- Duplicate member paths are deduplicated deterministically; the resulting member order is sorted.
- Two workspace members may not share a `[package].name`.
- Nested workspaces are rejected.  The loader rejects the case where a member directory's
  `cabin.toml` declares its own `[workspace]` table; the upward discovery walk additionally errors
  when a `cabin.toml` with `[workspace]` sits above another `cabin.toml` with `[workspace]`
  regardless of whether the outer claims the inner as a member (see "Workspace root discovery"
  below).
- `dep = { workspace = true }` in a member's `[dependencies]`, `[dev-dependencies]`, or
  `[build-dependencies]`, or in their `[target.'cfg(...)'.*]` forms, takes its requirement or local
  path, and any shared features, from `[workspace.dependencies]`.  See
  [Workspace dependency inheritance](dependency-kinds.md#workspace-dependency-inheritance).
- `workspace = true` cannot be combined with `path = "..."` or `version = "..."`; pick exactly one
  source.  `workspace = false` is an error; leave the field out.
- Published members are self-contained: `cabin package` rewrites `{ workspace = true }` entries in
  the archived `cabin.toml` to the workspace table's literal requirement strings, so a consumer
  never re-resolves them against its own workspace.  An entry that is a local path is refused, as a
  path the member writes itself is.  See [`package-format.md`](package-format.md).

### The workspace a package inherits from

A package takes its `workspace = true` values from its own workspace, never from the workspace of a
package that depends on it:

- A member of the workspace that the command loads, the root's own package included, takes them from
  that root.
- Any other local package that it uses, such as a path dependency or a
  [patched package](patch-overrides.md), takes them from its own `cabin.toml` when that has a
  `[workspace]` table, and otherwise from the nearest directory above its own whose `cabin.toml` has
  one.  Symlinks are followed first, so what counts is where the package's own `cabin.toml` lies.  A
  workspace root that the command loads under another file name counts as the `cabin.toml` of its
  directory.
- A package that the command [loads alone](#workspace-root-discovery) has no workspace, so
  `workspace = true` in it is an error.

The workspace need not list the package.  Cabin passes over one that excludes it, which is when
`exclude` names the package's directory or one above it and the package is not a member.  It also
passes over a root that [another user could have written](#workspace-root-discovery), unless the
command loads it.  If it finds no workspace, or the one it finds does not declare the value, it
reports an error that names the package and the value.

Only these values come from the package's own workspace.  Its root's other settings, such as
`[profile.*]`, `[toolchain]` and `[patch]`, apply when a command loads that workspace itself.

### Workspace standard defaults

The `[workspace]` table also accepts the four language-standard fields as shared defaults:

```toml
[workspace]
members = ["packages/*"]
cxx-standard = "c++20"
```

```toml
# packages/core/cabin.toml
[package]
name = "core"
version = "0.1.0"
cxx-standard = { workspace = true }
```

- `c-standard`, `cxx-standard`, `interface-c-standard`, and `interface-cxx-standard` are accepted on
  `[workspace]` with literal values only.
- A member opts in per field with `<field> = { workspace = true }` on `[package]`.  Opting in
  counts as declaring; a member that does not opt in inherits nothing, and - since Cabin has no
  built-in standard defaults - must declare its own standard for every language it compiles.
- The lookup is field-specific.  If the workspace root does not declare the opted-into field, Cabin
  reports a clear error naming the package, the field, and the expected `[workspace]` location.
- The marker is only valid on `[package]`-level fields; a `{ workspace = true }` on a
  `[target.<name>]` standard field is rejected.
- The workspace root's own `[package]` may opt into the root's `[workspace]` values.
- See [`language-standards.md`](language-standards.md) for the full semantics: precedence, the
  escape-hatch conflict rule, interface enforcement, and publish-time archive normalization.

### Workspace package fields

`[workspace.package]` holds the fields that the packages of a workspace can share: `version`,
`license`, `description`, `repository`, `homepage`, `documentation`, and `keywords`.  `readme` and
`license-file` name files of one package, so each package declares its own.

```toml
# Workspace root
[workspace.package]
version = "1.2.0"
license = "MIT"
repository = "https://example.org/code"
```

```toml
# packages/core/cabin.toml
[package]
name = "core"
version.workspace = true
license.workspace = true
repository.workspace = true
```

- A package, the root's own included, takes a field only where it says `workspace = true`;
  `{ workspace = true }` means the same.  A package that says nothing inherits nothing.
- If `[workspace.package]` does not declare the field, Cabin reports an error naming the package and
  the field.
- `cabin package` writes the values into the archived `cabin.toml`.
- A [patched package](patch-overrides.md#patch-validation) must declare its own `version`.

## Workspace root discovery

Cabin walks **upward** from the current directory, or from the directory of the package whose
manifest `--manifest-path` names, and looks for a `cabin.toml` whose root declares a `[workspace]`
table.

- **Zero** workspace roots -> use the package whose `cabin.toml` is nearest.
- **Exactly one** workspace root -> use it as the entry point.
- **Two or more** stacked workspace roots that pass the first rule below -> discovery errors out with
  `nested workspace detected: nearest workspace is <inner> but outer workspace is <outer>`.  This rule strict: previous releases
  either silently picked the outer or let the loader's member-list rejection produce a
  similar-looking error only when the outer happened to claim the inner as a member.  The strict
  rule means stacking workspaces is always surfaced to the user, regardless of how the outer's
  `[workspace]` table is configured.

A manifest found **above the starting directory** is the trust boundary for every setting discovery
applies on the user's behalf (`[toolchain]`, `[patch]`, the `.cabin/config.toml` beside it), so it is
honored only under these rules.  The first also holds for a package, workspace member or not, found
from one of its subdirectories: when `src/` has another owner than the package, run from the
package's own directory or pass `--manifest-path`.

- The root manifest (the file itself, not a symlink target or, on Unix, a hard-link target) and its
  directory must have the same owner as the nearest package manifest below it, or as the current
  directory when no package manifest lies between, and neither may be a symlink (on Windows, a
  junction either) or, on Unix, world-writable; the root's `.cabin/config.toml` and `.cabin/`
  directory, when present, pass the same owner, mode and no-symlink checks.  A root that fails one, or
  that cannot be inspected, does not count.  When no other root is found, or no package manifest lies
  below it, discovery refuses it as `owned by a different user`.  This stops a world-writable ancestor
  such as `/tmp` or a shared drop directory from planting a root, and a world-writable manifest or
  config file from being edited into one, whose toolchain would run for every package below it.  Group-writable team checkouts pass: anyone who can write to the root
  directory is trusted as its owner is.  On Windows the owner is the file's owner SID, the check
  Git's `safe.directory` makes, so a root another user created where anyone may create files (such
  as `C:\ProgramData`) is refused, and so is any root on a FAT or exFAT drive, which reports every
  file as owned by Everyone.  Windows has no access-list check: a root you own in a folder whose
  access list lets other users modify your files (such as a folder made directly under `C:\`) is
  still trusted.
- A package the root lists as a member (directly or through a glob) adopts the root, from the package
  directory or any subdirectory of it.
- A package the root `exclude`s builds standalone, as if no root were above it.
- A package the root neither lists nor excludes errors with `is not a member of the workspace`; add it
  to `members` (or, when a `members` glob already matches it, to `exclude`), or pass `--manifest-path`.
- A directory with no package manifest of its own (a workspace's `docs/`, say) adopts the nearest root
  above it, subject to the owner rule.

When these rules refuse a manifest, pass `--manifest-path` to say which one is meant.  A workspace
root loads as that workspace.  A member loads its workspace, as from the member's directory.  Any
other package, including one below a root that these rules refuse, loads alone.  Symbolic links in
the path are resolved first, so a member that is a link to a directory outside the workspace loads
alone too; select it with `--package` from the workspace.

Discovery never touches the network and never crosses unusual filesystem boundaries (it stops at the
filesystem root).

## Package-selection flags

Commands that work on the packages of a workspace, such as `cabin build`, `cabin test` and
`cabin metadata`, share these selection flags, with three exceptions:

- For [`cabin fmt`](fmt.md) and [`cabin tidy`](tidy.md), `--exclude` takes a file or directory path
  instead of a package name.
- `cabin add`, `cabin remove`, `cabin package` and `cabin publish` take at most one `--package` and
  none of the other flags.  Outside a workspace it can only name the package itself.
- For `cabin update`, `--package` names a [dependency to refresh](#per-command-notes).

```
--workspace                      operate on every workspace member
-p, --package <PACKAGE>          operate on the named member; repeatable
--default-members                operate on the members listed in workspace.default-members
--exclude <PACKAGE>              drop a member from --workspace or --default-members
```

### Default behavior with no flags

| Context | Selected packages |
|---|---|
| Single-package project | That package. |
| Workspace root, or a directory below it outside every member, with `[workspace.default-members]` | The declared default-members. |
| The same without `[workspace.default-members]` | **All** workspace members, unless the root manifest has a `[package]` of its own.  That package is then the member the command is in. |
| Inside a member's directory, or `--manifest-path` names a member | That member for `build`, `check`, `run`, `test`, `fmt`, `tidy`, `tree`, `explain`, `package`, `publish`, `add`, and `remove`.  Every other command acts on the workspace as at its root. |

### Constraints

- `--workspace`, `-p / --package`, and `--default-members` are mutually exclusive.
- `--exclude <PACKAGE>` requires `--workspace` or `--default-members`.
- An unknown package name, selected or excluded, is an error.
- `--default-members` requires a non-empty `default-members` array, and a selection that
  `--exclude` leaves empty is an error.

### Per-command notes

- **`cabin add`** and **`cabin remove`** edit one manifest.  Without `--package` that is the current
  package's.  At a workspace root without a `[package]` table, `--package` is required.
- **`cabin metadata`** reports `workspace.members`, `workspace.default_members`,
  `workspace.excluded_members`, and `workspace.selected_packages`.  All four lists are sorted by
  package name (or path, for `excluded_members`) so the JSON shape is deterministic.  An empty
  `default_members` or `excluded_members` list is left out, and `workspace` is `null` for a
  standalone package.
- **`cabin build`** builds the [requested C/C++ targets](targets.md) in the selected
  packages and any targets they depend on. For example, if `cli` links against `util`,
  `cabin build --workspace --exclude util` still builds the `util` library for `cli`.
- **`cabin resolve`** walks the **selected package closure** - the resolved selection plus every
  local path-dependency reachable from it - and unions every reachable member's versioned
  dependencies into a single resolution, so a registry dep declared by a path-dep `lib` reaches
  the resolver when the user picks `app`.  The
  selection-aware closure extends all the way down into *registry materialization*: when the loader
  expands versioned dependencies into the package graph, it only requires registry entries for
  packages reachable from the selected closure.  Versioned deps of unrelated workspace members (or
  unrelated path-deps) are silently skipped, so `cabin resolve -p app` does not require the index
  to know about an unrelated member's dependency on `spdlog`.  The lockfile, by contrast, is still
  workspace-wide once produced - a member-scoped run rewrites the entries its closure resolves and
  keeps the rest (only a selection covering every member, root package included, prunes), so
  selection only affects what the loader has to materialize *for this command*.

Pure workspace roots (no `[package]`) work too: `cabin resolve --workspace` over a workspace root
that only has members with `[dependencies]` produces a lockfile rooted at a synthetic
`cabin/workspace` 0.0.0 identity.  The hosted registry reserves the `cabin` scope, and resolving
a pure workspace against any other index that carries or depends on `cabin/workspace` fails.  Member-level requirements on one name are intersected, so
conflicting ones (`fmt = "^10"` and `fmt = "^11"` in two members) fail resolution because no version satisfies both.
- **`cabin update`** uses `--workspace`, `--default-members` and `--exclude` to select members.
  Its [`--package <name>`](lockfile.md#cabin-update---package-name) option refreshes a direct
  registry dependency of the selected local graph.
- **`cabin fetch`** validates the workspace selection up-front (so `cabin fetch -p missing` errors
  even when the workspace has no versioned deps) and then unions selected members' versioned deps
  for the resolution.  The artifact cache itself remains workspace-flat - every required artifact is
  downloaded exactly once.
- **`cabin package`** and **`cabin publish`** act on one package: the one `--package <name>`
  selects, or else the member that `--manifest-path` names or that they run in.  At the workspace
  root `--package` is required, unless the root has a `[package]` of its own, the workspace lists no
  `default-members`, and no other workspace encloses it.  Then they act on that package.  `cabin
  publish` without `--package` also takes several manifests, as a
  [batch](remote-registry.md#publishing-from-the-client).

`-p / --package <name>` always matches by package name (the `[package].name` declared by the
member).  Workspace member paths (`libs/core`) are never accepted by `--package`; they live only
inside the manifest's `[workspace] members = [...]` list.

## Worked examples

### LLVM-style monorepo

```toml
# cabin.toml at the repository root
[workspace]
members = [
  "llvm",
  "lld",
  "lldb",
  "clang",
  "clang-tools-extra",
  "compiler-rt/*",
]
default-members = [
  "llvm",
  "clang",
]

[workspace.dependencies]
fmt = "^11"
```

```sh
# Build the default (llvm + clang).
cabin build

# Select every member except LLDB.
cabin build --workspace --exclude lldb

# Build two components by name.
cabin build -p llvm -p clang

# Inspect what Cabin sees.
cabin metadata
```

### Per-team monorepo with shared dependencies

```toml
[workspace]
members = ["services/*", "libs/*"]

[workspace.dependencies]
fmt    = ">=10 <11"
spdlog = "^1.12"
```

```toml
# services/api/cabin.toml
[package]
name = "api"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
fmt    = { workspace = true }
spdlog = { workspace = true }

[target.api]
type = "executable"
sources = ["src/main.cc"]
```

Bumping `fmt` from `>=10 <11` to `^12` then becomes a one-line change at the workspace root rather
than a dozen individual member edits.

## Boundaries

Workspace support covers the local package graph and the workspace-aware command surfaces documented
above: dependency kinds, feature unification, target-conditioned dependencies, profiles, toolchain
settings, compiler-cache settings, config discovery, patches, source replacement, vendoring /
offline mode, and dev / test / example target kinds all participate in workspace selection where
their owning feature requires it.

Registry access is not workspace-specific: [`remote-registry.md`](remote-registry.md) covers
reading from, publishing to, and logging in to a remote registry.  Cabin has no remote build cache.
