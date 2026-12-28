# Features

Cabin features are public, additive, named-boolean capabilities the user (or a downstream consumer)
selects at build time.  Features may imply other features and may enable optional dependencies on
the same package.  They are declared in the `[features]` table of `cabin.toml`.

## Manifest syntax

```toml
[package]
name = "demo"
version = "0.1.0"

[features]
default = ["simd"]
simd = []
ssl = []
full = ["simd", "ssl"]
```

### Identifier grammar

Feature names are:

- non-empty;
- ASCII letters, digits, `_`, `-`;
- no whitespace, `/`, `.`, or `:`.

This keeps ordinary feature identifiers separate from the feature-entry syntax described below.

### Rules

- The reserved `default` key holds the list of features enabled when the user does not pass
  `--no-default-features`.  It may be omitted.
- A feature value is a list of *feature entries*, each of which is one of:
 - `"feature_name"` - enables another local feature on the same package (transitive feature
   implication).
 - `"dep:dependency_name"` - enables an optional Cabin package dependency declared by this package's
   `[dependencies]` or `[build-dependencies]` table.  The dependency name may be scoped:
   `"dep:fmtlib/fmt"`.
 - `"dependency_name/feature_name"` - requests a feature on a Cabin package dependency.  If the
   dependency is optional this form also enables it.  The split is on the *last* `/` (feature names
   never contain one), so `"fmtlib/fmt/json"` requests feature `json` of the scoped dependency
   `fmtlib/fmt` and the legacy `"fmt/json"` keeps its meaning.
- An entry naming a build dependency reaches the copy built for the build machine; see
  [build dependencies](dependency-kinds.md#build-dependencies).
- Local feature references must point at another declared feature in the same package.  Unknown
  local references are rejected with a clear error.
- Cycles between local features are rejected with a clear `feature definitions contain a cycle: a ->
  b -> a` error.
- Declaring a normal feature called `default` is rejected (the key is reserved for the default
  group).
- Feature entries may only use ASCII letters, digits, `_`, `-`, `.`, plus the leading `dep:`
  prefix, the scope separator inside a scoped dependency name, and the `/` before a feature name.
  Anything else is rejected with a clear error.

## Optional dependencies and the feature resolver

Features can also turn Cabin package dependencies on and off, and can request features on dependency
packages that are present.  This layers cleanly on top of the dependency-kind model:

```toml
[dependencies]
fmt = { version = "^10", features = ["compile"], default-features = false }
openssl = { version = "^3", optional = true }

[features]
default = []
ssl = ["dep:openssl"]
full = ["ssl", "openssl/legacy"]
```

- `optional = true` declares an optional Cabin package dependency (supported in `[dependencies]`
  and `[build-dependencies]`; rejected in `[dev-dependencies]`).
- `features = ["..."]` requests features on the dependency.  You can always request `default`.
  This group is empty if the dependency omits `[features].default`.  The dependency must
  declare every other name you request.
- `default-features = false` drops this edge's automatic request for `default`.  An explicit
  `features = ["default"]` on the same edge still enables the dependency's defaults.  So does a
  request for `default` from another active edge in the same build context.

Feature resolution starts from the selected packages and the CLI feature flags and computes the
*additive* closure of:

- enabled features per package;
- enabled optional dependencies per package;
- per-edge feature requests applied to the depended-on package.

Local feature resolution is deterministic and needs no network access.  When resolving active
requests, Cabin reports unknown features and `dep:` on non-optional dependencies with stable
error messages.

Effects on commands:

- **`cabin resolve` / `vendor`** carry the same feature state into dependency resolution (see
  [Registry packages](#registry-packages)); **`update` / `fetch`** take no feature flags and use the
  default features.  A disabled optional dependency, local or registry, adds nothing to the
  resolver's selection or the fetch plan.  Whether an entry that the lockfile already has for it
  stays is described under [`cabin resolve`](lockfile.md#cabin-resolve).  Dev
  dependencies remain excluded by default.
- **`cabin build`** sees the same filtered dep set, so a disabled optional dependency never enters
  the build graph or links into a target.  A build that reaches a target naming one in `deps`
  fails instead; see
  [Targets that use an optional dependency](#targets-that-use-an-optional-dependency).
- **`cabin package`** preserves `optional`, `features`, and `default-features` per dependency in the
  canonical metadata document.  Bare entries without overrides serialize as plain
  version-requirement strings so older readers stay happy.

### Targets that use an optional dependency

A `deps` entry never enables a dependency.  A target that names an optional dependency of its own
package links it only in a build where a feature has enabled the dependency for that package.  A
build that reaches the target without it stops before anything compiles:

```
target `app:app` lists `lib` in `deps`, but `lib` is an optional dependency of package "app" that
no enabled feature turns on
```

Cabin neither drops the link nor enables the dependency on its own, so the manifest has to say
which of these the target means:

- **The target exists only with the feature.**  Gate it on the feature that enables the
  dependency, and builds without the feature skip the target
  (see [Feature-gated targets](#feature-gated-targets)):

  ```toml
  [dependencies]
  lib = { path = "../lib", optional = true }

  [features]
  with-lib = ["dep:lib"]

  [target.core]
  type = "library"
  sources = ["core.cpp"]

  [target.app]
  type = "executable"
  sources = ["main.cpp"]
  deps = ["core", "lib"]
  required-features = ["with-lib"]
  ```

  `cabin build` now builds `core` and skips `app`, and `cabin build --features with-lib` builds
  both and links `lib` into `app`.  When only part of a target needs the dependency, move that
  part into a gated target of its own.
- **This build should have the dependency.**  Enable the feature: `--features with-lib` for the
  one package a command selects, since a feature flag must name a feature of every selected
  package; `[features].default` in the package's own manifest; or `features = ["with-lib"]` on the
  dependency entry that reaches the package when it is someone's dependency.
- **The target always needs the dependency.**  Remove `optional = true` from the dependency.  A
  `dep:lib` entry in `[features]` needs an optional `lib`, so remove those too unless another
  declaration of `lib`, such as a build dependency, stays optional.

Where a package's dev dependencies are active, as `cabin test` makes them for the packages it
selects, a test or example links a dependency the package also declares under
`[dev-dependencies]` through that declaration, with no feature.

What a target may link is decided per package and per build context.  Another package that depends
on `lib` unconditionally does not enable it for `app`, and a feature requested for a
[build dependency](dependency-kinds.md#build-dependencies)'s copy of a package does not enable it
for the copy the program links, or the reverse.

## Feature-gated targets

A target may declare `required-features`: package features that must all be enabled for the target
to be built or used.  Entries name features declared in the *same* package's `[features]` table;
unknown names are rejected when the manifest loads.

```toml
[package]
name = "foo"
version = "1.0.0"
cxx-standard = "c++17"

[features]
default = []
ssl = []

[target.http]
type = "library"
sources = ["src/http.cc"]

[target.tls]
type = "library"
sources = ["src/tls.cc"]
deps = ["http"]
required-features = ["ssl"]
```

The gating rules are:

- **Default enumeration skips gated targets.**  `cabin build`, also with `--bins`, `--tests`,
  `--examples`, or `--all-targets` (and `cabin test`'s no-`--test`
  enumeration, `cabin run`'s single-executable pick, and `cabin tidy`) simply does not select a
  target whose required features are not all enabled.  When *every* candidate is gated off, the
  command fails with an error naming the gated targets and their missing features instead of
  claiming nothing exists.
- **Explicit requests hard-error.**  A `deps` entry, a manifest-target selector, `cabin run
  --bin`, or `cabin test --test` naming a gated target fails with the missing features and the
  concrete fix (`--features <name>`, or a `features = [...]` request on the consumer's dependency
  edge).

Features stay purely additive capabilities: enabling a feature makes a gated target *available*
but never adds a `deps` entry to any consumer.  A consumer that wants an optional target does both
things explicitly - enables the feature on its dependency edge and names the target in `deps`:

```toml
[dependencies]
foo = { version = "1.0.0", features = ["ssl"] }

[target.app]
type = "executable"
sources = ["src/main.cc"]
deps = ["foo:http", "foo:tls"]
```

Dropping the `features = ["ssl"]` request fails the build with the `required-features` error
above; dropping the `"foo:tls"` entry simply never links `tls`.  `"foo:http"` can also be written
`"foo"`, because `http` is the package's only library without `required-features`.  Such a package
can add more gated libraries without changing
[what its bare name means](manifest.md#target-dependencies).  A gated library can also be a
replacement for the ungated one, such as the same library built with TLS, instead of an addition to
it like `tls` here.  The bare name still means the ungated one, so link the replacement as
`package:target`.  The runnable
[`feature-gated-targets`](https://github.com/cabinpkg/cabin/tree/main/examples/feature-gated-targets)
example shows the full workspace shape.

`required-features` gates *whether the target builds*; to vary compile flags by feature on a
target that always builds, use `[target.'cfg(feature = "...")'.profile]` layers instead (see
[Target / platform-specific dependencies](target-dependencies.md)).

## CLI selection

`cabin build` / `cabin resolve` / `cabin metadata` accept the same selection flag bundle:

```
--features <names>          # repeatable; each value may be comma-separated
--all-features              # enable every declared feature
--no-default-features       # drop the [features].default set
```

`cabin tree` and the graph-only `cabin explain` subcommands (`package`, `target`, `source`, and
`feature`) also run the feature-selection part of this bundle so unknown features and invalid `dep:`
feature entries surface consistently.

Default behavior:

- without `--no-default-features`, the names listed under `[features].default` are enabled and
  expanded transitively;
- `--all-features` overrides everything else and enables every declared feature;
- CLI selections apply to the selected root / primary packages.  Dependency feature requests
  declared on edges are then resolved additively through the graph.

Errors are validated up-front and reported with a clear message:

```
$ cabin build --features missing
unknown feature "missing" for package "demo"
```

## `cabin metadata`

`cabin metadata --format json` includes a per-package `features` block (omitted when empty so older
consumers see the same JSON shape they always have) and a resolved `configuration` block whenever
the package declared features:

```json
{
  "configuration": {
    "features": ["simd"],
    "fingerprint": "<64 hex chars>"
  }
}
```

Selection flags passed to `cabin metadata` flow into the configuration block exactly the way they do
for `cabin build`.  A package the selection reaches carries the features enabled on it - the
selection flags on selected packages plus every local dependency edge's requests; a package outside the
selection, such as an unselected workspace member, shows its declared defaults.  A package that
build dependencies reach can build twice with different features;
[the evaluation context](target-dependencies.md#evaluation-context) says which build the block
describes.

## Package metadata and registry preservation

`cabin package` writes feature declarations into the `<name>-<version>.json` document next to the
archive.  `cabin publish --registry-dir <path>` carries them through the registry's per-package
index file.  The local and sparse HTTP index readers both read the optional `features` field of
every version entry, and older registry entries that omit the field continue to load.

The lockfile records resolved registry versions only; per-build-configuration state lives in the
run-time fingerprint and is not persisted to `cabin.lock`.

## Registry packages

Features on registry packages resolve together with versions.  The feature resolver above settles
the local packages first and hands dependency resolution, per versioned dependency, the features
the local edges request (`default` unless an edge sets `default-features = false`, plus the edge's
`features` and any `<dep>/<feature>` entries an enabled feature adds).  Dependency resolution then
treats "package `P` with feature `f`" as a requirement in its own right, `P[f]` in conflict
explanations:

- a candidate version qualifies for `P[f]` only when its index entry declares `f` (every version
  qualifies for `default`, and an entry without a `features` table declares nothing else), so a
  request can select an older version than the newest in range.  A local request no in-range
  version satisfies fails with `no version of "P" ... declares feature "f"`; a registry package's
  request fails as a conflict whose explanation names the requester and `P[f]`;
- an enabled feature contributes its entries: implied features, the optional dependencies `dep:`
  and `<dep>/<feature>` entries enable, and feature requests on dependencies;
- requests are additive across edges, so one edge with `default-features = false` does not turn off
  defaults another edge requests;
- target-conditioned edges participate whatever their condition, since the lockfile serves every
  platform, and only the selected version's edges count, so backtracking away from a version also
  drops the features and optional dependencies it enabled.

The selection carries each registry package's enabled features (`cabin resolve --format json`
lists them under `packages[].features`), and every command that fetches or builds consumes that one
selection: an optional dependency nothing enables is never downloaded, and its package does not
even have to exist in the registry.  Over a sparse HTTP index, Cabin fetches an optional
dependency's metadata only once resolution enables it.  The building commands refuse a feature pass over the fetched manifests
that enables a dependency the selection lacks.
If a locked version lacks a requested feature, repeat the same selection without `--locked`
or `--frozen` to let the resolver choose another version. See
[updating omitted pins](lockfile.md#updating-omitted-pins) if you need a different packaging revision.
