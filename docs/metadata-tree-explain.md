# Metadata, tree, and explain

Cabin gives you three complementary observability commands for the loaded workspace state:

- `cabin metadata` - full deterministic JSON document covering workspace, packages, lockfile,
  patches, source replacements, profile, toolchain, config, and the resolved build configuration
  of each selected package that declares features or language standards.  Each local package
  reports its declared [license](manifest.md#license) and [catalog fields](manifest.md#catalog-fields)
  in `packages`.  File references are package-relative declarations.  Packaging checks inclusion.
- `cabin tree` - the loaded workspace / local-path dependency graph, rooted at the selected primary
  packages, as either a Unicode-drawing tree (`--format human`, the default) or a structured JSON
  document.
- `cabin explain` - typed answers to "why is X selected?" / "where does X come from?" / "what does
  the build configuration for X look like?", available as five subcommands: `package`, `target`,
  `source`, `feature`, `build-config`.

All three commands load the same workspace + lockfile + patch set + source-replacement state.  They
load the current manifests on each invocation, but do not resolve registry versions or touch the
network: you can interleave metadata / tree / explain queries against a project without altering the
lockfile, the artifact cache, or the working copy.  None of these commands materialize
registry-versioned dependencies.  The graph-shaped views (`cabin tree` and `cabin explain
package/source`) reflect the workspace closure (workspace members + local-path edges) plus any
active `[patch]` overrides.  Registry packages appear in `cabin metadata` through the lockfile
section only; they are not turned into tree nodes and their dependency edges are not walked.

[`cabin info`](#cabin-info) is the exception: it shows one package, and reads its registry entry when
the package is not a local one.

## When to use which

| Want to... | Use |
|---|---|
| Pipe the full state into `jq` or another tool | `cabin metadata --format json` |
| See how the local packages depend on each other | `cabin tree` |
| See the locked registry packages and their versions | `cabin.lock`, or `lockfile.packages` in `cabin metadata` |
| Filter the tree to one dependency kind | `cabin tree --kind normal` |
| See what depends on a package | `cabin tree --invert <name>` |
| See why a package is in the closure | `cabin explain package <name>` |
| See where a package's source bytes come from | `cabin explain source <name>` |
| See a target's kind, language, and deps | `cabin explain target <name>` |
| See whether a feature is enabled and what it implies | `cabin explain feature <package>/<feature>` |
| See the resolved build configuration for a package | `cabin explain build-config <name>` |
| See a package's license, libraries, and features before depending on it | `cabin info <scope>/<name>` |

`cabin metadata` is the contract for tooling.  `cabin tree` and `cabin explain` are layered on top:
their JSON output shares schema fragments with metadata where appropriate (for example, `cabin
explain build-config <pkg>` emits exactly the same build-configuration shape that appears under
a package's `configuration` key in metadata).

To find dependencies that declare an [interface standard override](manifest.md#ignore-interface-standard),
look for `"ignore_interface_standard": true` in `packages[].dependencies[]`.  The field is omitted
when false or unset.  Check `dependency_kind` as well as the name.  The same dependency can have
different settings for normal use and for tests.

## `cabin tree`

```
$ cabin tree
app v0.1.0 (workspace)
|-- lib v0.1.0 [normal] (workspace)
`-- codegen v0.1.0 [normal] (workspace)
```

Rules:

- Roots are the selected primary packages.  `cabin tree --package <name>` narrows the roots,
  `--workspace` widens them.  Without a selection flag, they follow the
  [default selection](workspaces.md#default-behavior-with-no-flags).
- Children sort by `(dependency_kind, name, version)`.  Normal edges sort before build edges.
- A repeated `(name, version)` node is pruned and marked `(*)`: what is below it is shown where the
  package first appears.  A package that is also a build dependency, or below one, is shown once
  more for the [build for the build machine](target-dependencies.md#evaluation-context), whose
  features can differ.
- Provenance labels are surfaced in parentheses: `workspace` for workspace members, `local path` for
  `path = "..."` dependencies outside the workspace, and `patched via <layer>` for active `[patch]`
  overrides.  Registry-versioned dependencies are not materialized into `cabin tree` nodes; inspect
  `cabin metadata` lockfile entries for their checksums.
- Edges show their dependency kind in `[brackets]`.  Roots carry no edge label.

`--format json` emits the same forest as a structured document.  Each node carries `name`,
`version`, `edge_kind` (omitted for roots), `source` (a tagged union matching the human label),
`repeated` (omitted when false), and `children`.
[Determinism guarantees](#determinism-guarantees) lists what the output depends on.

`--kind {all|normal}` restricts the walk to one edge kind.  `all` (the default) walks every kind.
Dev edges are declaration-only and never appear in the tree.  Only a command that builds or
analyzes tests or examples activates dev-dependencies, for the selected primary packages.  The
filter therefore exposes no `dev` value.

`--invert <name>` (`-i`) roots the tree at the named package instead, and shows the packages that
depend on it, directly and through others, below it.  They are the ones the tree without `--invert`
shows, so selection, kind, and feature flags narrow them the same way.  An edge label, and
`edge_kind` in the JSON document, is then the kind under which that package declares the one above
it.  A package that nothing in the tree depends on, or that the tree does not show, is shown alone.
One that is in both builds roots a tree for each.  Further down, such a package can stand twice
below the same dependency, once for each build.

`--depth <n>` shows at most `n` levels below the roots, and `--depth 0` only the roots.  Where the
limit cuts off what is below a package, a later place that shows more of it is not pruned, and `(*)`
means only that an earlier place shows as much.

Feature flags (`--features`, `--all-features`, and `--no-default-features`) go through the same
feature resolver used by `cabin metadata`, so unknown features and invalid `dep:` entries surface
here too, and an optional dependency is shown below a package only where an enabled feature turns it
on.

## `cabin explain`

`cabin explain` runs the same workspace / config / patch / lockfile preamble `cabin metadata` runs,
then dispatches to the selected subcommand.  Every subcommand accepts workspace selection
(`--package`, `--workspace`, `--exclude`), feature selection (`--features`, `--all-features`,
`--no-default-features`), and `--no-patches`.  `--format human` (the default) prints a concise
summary; `--format json` prints a tagged document for tooling.

Five subcommands:

### `cabin explain package <name>`

Reports the resolved package's source provenance plus the minimal paths from selected roots that
reach it, through the package dependencies active in each build: once a path takes a build
dependency, it continues with the features and for the platform of the
[build for the build machine](target-dependencies.md#evaluation-context).  A path shows that the
package is available there; a normal dependency is compiled only when a target lists it in
[`deps`](targets.md#manifest-syntax).  Paths are sorted by length, then by their package names
compared step by step, so the answer is deterministic.  At most 64 shortest paths are kept per
selected root (diamond-shaped graphs otherwise double the count with every layer); when a root had
more, the human output says so and the JSON carries `"paths_truncated": true` (the field is omitted
otherwise).  The `is_selected_root` flag distinguishes "this package is itself a root" from "this
package was pulled in by a root".

The JSON shape is `{ "kind": "package", "name", "version", "source", "paths": [ [ { "name",
"version", "edge_kind" }, ... ] ], "is_selected_root", "paths_truncated"? }`.

### `cabin explain target <name>`

Reports a target's owning package, kind (the same string the manifest uses: `library`, `executable`,
`test`, ...), source-language summary (any subset of `c`, `cxx`), declared deps (in
declaration order), declared `required-features` (omitted when the target is not feature-gated),
and three classification flags (`is_buildable`, `is_test`, `is_dev_only`).

The JSON shape uses `"target_kind"` for the target's kind so it does not collide with the outer
`Explanation` discriminator field `"kind"`.

If the name is ambiguous within the selected packages, every declaring package is listed in the
diagnostic.

### `cabin explain source <name>`

Reports where a package's source bytes come from.  The provenance shape is the same
`SourceProvenance` enum `cabin tree` uses.  Active source-replacement entries from the merged
effective config are listed alongside, since one chain may rewrite many packages.

With `--no-patches`, `explain source` does not apply source-replacement policy to dependency / index
inputs, but it still lists the configured source-replacement declarations as observability data.
Use `cabin metadata --no-patches` when you need a metadata document whose `source_replacements`
array is empty for that invocation.

### `cabin explain feature <package>/<feature>`

Reports a feature's enablement on a specific package: whether the resolver enabled it for the
current selection, what other features it implies, and whether it is in the package's default group.
A package can build in two contexts with different features; the answer is for
[the one `cabin metadata` reports](target-dependencies.md#evaluation-context).  A package the
selection does not reach has no feature enabled, where `cabin metadata` shows its declared defaults.
The query splits on its *last* `/`, so a scoped package's feature is `fmtlib/fmt/json`; querying
`default` is supported.

### `cabin explain build-config <name>`

Reports the resolved build configuration for the package: profile, toolchain (with the same
per-tool source labels metadata uses, and an explicit sysroot as written), build flags (with profile / manifest / condition overlays),
enabled features, and the SHA-256 fingerprint of the configuration.  A future cache layer would key
on this value.  For a package that build dependencies reach,
[the evaluation context](target-dependencies.md#evaluation-context) says which of its builds the
configuration describes.

The JSON shape wraps the per-package `configuration` document under a top-level
`{"kind": "build-config", "package", "configuration": ...}` envelope so the inner shape matches what
`cabin metadata` already emits per package.

## `cabin info`

```
$ cabin info example/mathlib
example/mathlib
version: 1.2.3 (locked, latest 1.10.0, from https://registry.cabinpkg.com)
license: MIT
libraries:
  mathlib (interface-cxx-standard: c++17 or newer)
features:
  default = [simd]
  simd = []
```

`cabin info` prints one version of one package, the first of these that exists:

1. A local package of that name: a workspace member, a path dependency, or the fork a `[patch]`
   puts in its place.  No index is read.
2. The version `cabin.lock` selects.
3. The newest release: the greatest version without a pre-release tag, or the greatest pre-release
   when the package has nothing else.  Yanked versions are passed over.

`cabin info <scope>/<name>@<version>` prints that version instead, even a yanked one.  The version may
leave out its last parts: `@1.2` is the newest 1.2.z that is not yanked, or the newest one when all of
them are.  `--index-path` or `--index-url` asks that index even about a local `<scope>/<name>`.

Outside a package only the last one applies.  The index is the one
[resolution uses](remote-registry.md#the-default-registry), under the same `[source-replacement]` and
`--offline` rules, and only the package's own entry is read: no archive is downloaded.  A line whose
value the entry does not record is left out.  `libraries` names the targets a consumer can link,
with the language standards their headers ask for.

## Interactions with the rest of the toolchain

| Subject | Behavior |
|---|---|
| Workspace selection | `--package` / `--workspace` / `--exclude` apply uniformly across `metadata`, `tree`, and `explain` and constrain the closure both commands inspect |
| Feature selection | Feature flags run the cross-package feature resolver, so unknown features / `dep:` errors surface from `cabin metadata`, `cabin tree`, `cabin explain`, and `cabin build`. |
| Dependency kinds | Tree's `--kind` filter walks all edges (default) or `normal` edges only; explain's `package` view reports edge kind on each step.  Build edges and the packages they reach show with kind `build`.  Dev edges stay declaration-only - `cabin metadata` lists them, but tree and explain do not walk them |
| Patches | `[patch]` entries (manifest + config) light up `patched via <layer>` provenance in tree and explain. `--no-patches` disables patch application and source-replacement resolution for package inputs |
| Source replacements | Surfaced in `cabin explain source` and `cabin metadata`; `explain source --no-patches` still lists configured declarations as observability data |
| Vendoring / offline | `cabin tree` and `cabin explain` never reach the network and accept no `--index-path` / `--offline` flag of their own; they operate on the workspace closure plus active patches |
| C/C++ | The language summary in `cabin explain target` reports `c`, `cxx`, or both, classified through the same `classify_source` helper Cabin uses elsewhere |

## Determinism guarantees

With the same Cabin version, the same invocation, and unchanged inputs, each of these commands
prints the same bytes, in the human and the JSON format.  Ordering never varies: tree children sort
by `(dependency_kind, name, version)`, explanation paths sort by length and then by package names
step by step, and JSON object keys are emitted in a fixed order.  Different output for unchanged
inputs is a bug.

The manifests, the lockfile, and the config files are not the only inputs, so matching them alone
does not make two machines, or two checkouts, print the same output:

- **Platform.**  `cfg(...)` predicates test the build machine or the `--target` platform (see
  [Evaluation context](target-dependencies.md#evaluation-context)), which changes the conditional
  dependencies a command follows or reports active and the conditional build settings that apply.
  `cabin metadata --format json` also reports the platform itself.  `cabin tree` takes no
  `--target`.
- **Environment.**  [Environment variables](environment-variables.md) override config and choose
  [tools](toolchains.md#environment-variables) and flags.  `cabin metadata --format json` and
  `cabin explain build-config --format json` report the tools and per-package flags they resolve,
  and those values enter each package's configuration fingerprint.
- **Detected tools.**  `cabin metadata` and `cabin explain build-config` probe the selected
  compilers, the archiver, and any configured compiler wrapper, and under `--target` the build
  machine's compilers and archiver when a package they report builds only as a build dependency.
  [Compiler-conditioned flags](toolchains.md#compiler-conditioned-flags) follow what the probes
  find, and `cabin metadata --format json` reports the selected tools' results, along with any
  Apple SDK path it detects.
- **Paths.**  In JSON, `cabin metadata` prints absolute paths, and `cabin tree`,
  `cabin explain package`, and `cabin explain source` include the directory of a patched package in
  its provenance.  Relative build and cache directories resolve as [`[paths]`](config.md#paths)
  describes.
