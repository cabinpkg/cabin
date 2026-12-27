# Configuration files

Cabin reads typed TOML configuration files for *local policy* - defaults the user, the workspace, or
a single project want to apply across many invocations of `cabin build`, `cabin metadata`, and the
resolution / fetch family.  Config is **not** package source spec: it never enters the manifest, the
lockfile, the published package metadata, or the registry index.

This document is the canonical specification for config discovery, parsing, merging, precedence, and
validation.

## File locations

A single command consults at most three files.  The discovery order is intentionally short so the
precedence stays auditable.

| Source     | Location                                                                        |
| ---------- | ------------------------------------------------------------------------------- |
| User       | `$CABIN_CONFIG_HOME/config.toml`; otherwise the platform user config home with the `cabin` suffix - Linux and macOS: `$XDG_CONFIG_HOME/cabin/config.toml` (fallback `$HOME/.config/cabin/config.toml`); Windows: `%APPDATA%\cabin\config.toml` |
| Workspace  | `<workspace-root>/.cabin/config.toml` when the entry-point manifest declares `[workspace]` |
| Package    | `<package-root>/.cabin/config.toml` when the entry-point manifest is a single-package project |
| Explicit   | `$CABIN_CONFIG=<path>` - exactly one file, missing files are a hard error      |

When `CABIN_CONFIG_HOME` is unset, Cabin computes the user config home via the
[`etcetera`](https://crates.io/crates/etcetera) crate - the platform's user config directory
with a `cabin` suffix - and looks for `config.toml` there.  Cargo's `$CARGO_HOME` model is not used.
On Linux and macOS the lookup follows the XDG Base Directory specification (`$XDG_CONFIG_HOME`,
falling back to `$HOME/.config`); empty or relative values are treated as unset.  Cabin does not read system-wide
XDG config directories (`/etc/xdg`, `$XDG_CONFIG_DIRS`).

Discovery does **not** walk arbitrary parent directories beyond the workspace root.  Member-local
`.cabin/config.toml` files inside a workspace are ignored - only the workspace-root file applies.

`cabin install` consults the User file only, or the Explicit one: no Workspace or Package file.  See
[`installing-programs.md`](installing-programs.md).

If `CABIN_CONFIG` is set to a non-empty value, it short-circuits discovery: only that one file
loads, and a missing file is an explicit `config file <path> was requested explicitly but could not
be read` error rather than a silent fallback.

If `CABIN_NO_CONFIG=1` is set, no files load at all.  The metadata view still reports an empty
`config.loaded_files = []` block so consumers can distinguish "config absent" from "config silent".

## Precedence

For every setting Cabin's config layer can supply (registry source, paths, build defaults,
toolchain, compiler wrapper) the precedence order is, highest to lowest (`[term]` skips the
package-local and workspace layer, which cannot set it; see [`[term]`](#term)):

1. **CLI flag** - e.g., `--profile`, `--cxx`, `--compiler-wrapper`, `--index-path`, `--cache-dir`.
2. **Environment variable** - e.g., `CXX`, `AR`, `CABIN_COMPILER_WRAPPER`.  Empty values are treated
   as unset.
3. **Package-local or workspace config** - `<root>/.cabin/config.toml`.  Workspace files when
   `[workspace]` is declared, project files otherwise.
4. **User config** - the platform user config home (on Linux `$XDG_CONFIG_HOME/cabin/config.toml` or
   its `$HOME/.config/` fallback) unless `CABIN_CONFIG_HOME` overrides it.
5. **Manifest-declared package defaults** - e.g., `[toolchain]`, `[profile]`, `[profile.<name>]`,
   and `[build] compiler-wrapper` on the entry-point manifest.
6. **Built-in defaults** - Cabin's documented fallbacks (`dev` profile, `c++`/`clang++`/`g++` for
   the C++ compiler, `ar` for the archiver).

A `CABIN_CONFIG` file slots in at the same precedence as a workspace / project config - Cabin treats
the explicit file as the sole config layer.  The metadata view reports its provenance label as
`explicit-config`.

A setting skips the layers that cannot supply it; the tables below name the flags and environment
variables that override their keys.

`cabin metadata` reports every effective config value paired with its `value_source` (one of `cli`,
`env`, `user-config`, `workspace-config`, `package-config`, `explicit-config`, `manifest`,
`builtin-default`) so the precedence is auditable without re-deriving it.

## Schema

Config files use TOML.  The supported tables are listed below; `[term]` and `[trust]` load only
from the user config or `CABIN_CONFIG`; a project `.cabin/config.toml` that sets either fails (see
[`[term]`](#term) and [`[trust]`](#trust)).

```toml
[registry]
index-path = "registry"   # or index-url = "https://example.com/index", not both

[paths]
cache-dir = ".cabin/cache"
build-dir = "build"

[build]
profile = "release"
jobs = 8
compiler-wrapper = "ccache"

[gc]
max-age = 30
max-size = "10 GiB"

[resolver]
incompatible-standards = "fallback"

[toolchain]
cc = "clang"
cxx = "clang++"
ar = "llvm-ar"

[term]
color = "auto"
verbose = false
quiet = false

[trust]
projects = ["/home/me/src/app"]

[upstream]
mirrors = ["https://mirror.example.com/sha256/{sha256}"]

[patch]
fmt = { path = "../forks/fmt" }

[source-replacement]
"https://example.com/index" = { index-path = "../mirror" }

[runner]
aarch64-unknown-linux-gnu = ["qemu-aarch64", "-L", "/usr/aarch64-linux-gnu"]

[sysroot]
aarch64-unknown-linux-gnu = "/opt/sysroots/aarch64"
```

Every other top-level table - and every unknown field inside a known table - is rejected at parse
time with a clear error.

### `[registry]`

Selects the index source for the resolver / fetch family when neither `--index-path` nor
`--index-url` is supplied on the CLI.  When the config declares nothing either, commands that
need an index fall back to Cabin's default hosted registry,
`https://registry.cabinpkg.com` ([`remote-registry.md`](remote-registry.md#the-default-registry));
the full precedence is CLI flag > config `[registry]` > built-in default.

| Key          | Type    | Notes                                                                 |
| ------------ | ------- | --------------------------------------------------------------------- |
| `index-path` | path    | Local-filesystem index.  Relative paths resolve against the config file's directory. |
| `index-url`  | URL     | Sparse HTTP index URL: `https`, or `http` only to a loopback host ([sparse HTTP index](package-index.md#sparse-http-index)). |

A single config file may declare *either* `index-path` or `index-url`, never both - the parser
rejects the combination with ``config key `registry.index-path` conflicts with `registry.index-url`;
choose only one at the same precedence level``.  Across precedence levels, the higher-priority
file's variant replaces the lower file's value entirely (so a workspace-level `index-url` overrides
a user-level `index-path`).

A project's own `.cabin/config.toml` may name an `index-path` to an existing directory inside the
project, such as a vendor directory; any other index it names, a URL above all, needs the project in [`[trust]`](#trust).
Otherwise `cabin resolve`, `cabin update`, and any command that opens the index fail with an error
naming the index and the table, before any connection, since a checkout must not choose which registry the user's dependencies come from.

`cabin metadata` does not contact the configured `index-url`; network access still happens only when
a command (like `cabin resolve --index-url ...` or a build with versioned dependencies) needs the
index.

### `[paths]`

Defaults for local filesystem paths Cabin already accepts as CLI flags.  Relative paths resolve
against the config file's directory.

| Key         | Type | Notes                                                              |
| ----------- | ---- | ------------------------------------------------------------------ |
| `cache-dir` | path | Cache for downloaded [artifacts](artifacts.md#cache-layout) and for the documents of an HTTP index.  `--cache-dir` and `CABIN_CACHE_DIR` override it; the per-user cache home ([`CABIN_CACHE_HOME`](environment-variables.md)) applies when none is set. |
| `build-dir` | path | Override the build-output directory for commands that plan, run, or remove build outputs (`build`, `check`, `clean`, `run`, `test`, `tidy`, `fmt`).  `--build-dir` and `CABIN_BUILD_DIR` override it; the default, `build` in the workspace root, applies when none is set. |

Absolute paths pass through unchanged.  Cabin never serializes absolute local paths into package or
index metadata.

A project's own `.cabin/config.toml` may set `cache-dir` to a directory inside the project that is
reached without a symlink, through names that are portable in a [package
archive](archive-format.md): `.git` and its other spellings are not.  Any other directory it names
needs the project in [`[trust]`](#trust); without that, a command that fetches into the cache fails
before writing there.  A `cache-dir` from your own config, `--cache-dir`, and `CABIN_CACHE_DIR` need
no trust.  Trust never allows a symlink that [Cache layout](artifacts.md#cache-layout) refuses,
inside the project included.

`cabin metadata` reports the directories a command without `--build-dir` or `--cache-dir` uses as
`config.paths.build_dir` and `config.paths.cache_dir`: `{"value", "absolute", "value_source"}`, with
`value_source: "env"` and `absolute` taken against the current directory when `CABIN_BUILD_DIR` or
`CABIN_CACHE_DIR` sets it, a config source when `[paths]` does, and `null` when neither does and the
default applies.

### `[build]`

Persistent defaults for build-time selectors that Cabin already exposes as CLI flags.

| Key                | Type    | Notes                                                                 |
| ------------------ | ------- | --------------------------------------------------------------------- |
| `profile`          | string  | Default profile. Overridden by `--profile <name>` and `--release`. Must reference a built-in (`dev`, `release`) or a custom profile declared in the workspace root manifest. |
| `jobs`             | integer | Default number of parallel jobs for the build backend. Must be a positive integer; `0` and negative values are rejected at parse time. |
| `compiler-wrapper` | string  | Executable name or path that prefixes C and C++ compile commands. Empty and whitespace-only values are rejected.  A path from a project's own config needs [`[trust]`](#trust). |

`--profile <name>` or `--release` (not both) overrides `profile`; the default is `dev`.  `-j` /
`--jobs <N>` and `CABIN_BUILD_JOBS` override `jobs`; when nothing sets it, the build backend picks
the count.  The compiler flag
[`-save-temps`](environment-variables.md#the-compiler-flag--save-temps) can limit a build to one job.
For `cabin test` the job count limits the build only; `--test-jobs` limits how many tests run at once.

`cabin metadata` reports the configured profile as `config.build.profile` (`{"name",
"value_source"}`, from config files only; the profile the command itself resolved, including
`--profile`, is `profiles.selected`).  It reports the configured job count as
`config.build.jobs`: `{"value": 8, "value_source": "env"}` when `CABIN_BUILD_JOBS` sets it, a config
source when `build.jobs` does, and `null` when neither does.
`-j` belongs to one `build`, `check`, `run`, `test`, or `tidy` invocation, so it never appears there,
and an invalid `CABIN_BUILD_JOBS` fails `cabin metadata` the way it fails a build.

`compiler-wrapper` accepts any single executable name or path and is not
shell-split; [`compiler-cache.md`](compiler-cache.md#selection-precedence) lists
the flags, variable, and manifest key that also select a wrapper.

### `[gc]`

Policy for removing [unused build outputs](profiles.md#unused-build-outputs).

| Key        | Type    | Notes                                                                 |
| ---------- | ------- | --------------------------------------------------------------------- |
| `auto`     | boolean | Whether `build`, `check`, `run`, and `test` collect on their own.  Default `true`; `false` leaves collection to `cabin clean --gc`. |
| `max-age`  | integer | Active days an output may go unused before it is removed.  Default `30`; must be positive. |
| `max-size` | string  | Size budget for the recorded outputs, such as `"10 GiB"`: a whole number with an optional `B`, `KB`, `MB`, `GB`, `TB`, `KiB`, `MiB`, `GiB`, or `TiB` unit.  No budget by default. |

`cabin clean --gc --max-age <DAYS>` and `--max-size <SIZE>` override `max-age` and `max-size` for
one run.  `cabin metadata` reports the effective values under `config.gc`, with `max_size` in bytes.

### `[resolver]`

Standard-aware version preference for the resolver.  The value vocabulary is **deliberately
identical to Cargo's `resolver.incompatible-rust-versions`**.

| Key                      | Type   | Notes                                                       |
| ------------------------ | ------ | ----------------------------------------------------------- |
| `incompatible-standards` | string | `fallback` (default) or `allow`. Any other value is rejected at parse time. |

- `fallback` prefers candidate versions whose declared interface standards the workspace
  satisfies, ranks a declared-incompatible version last, and never filters - so it never
  introduces a resolution failure `allow` would not also produce.  When it selects an older
  version than `allow` would for a standard reason, `cabin update` / `cabin resolve` report it (see
  [`language-standards.md`](language-standards.md#version-selection)).
- `allow` makes selection a pure function of semver constraints; standards influence only the
  post-resolution enforcement.  The strict / deterministic mode - lockfiles never move when a
  workspace standard changes.

`CABIN_RESOLVER_INCOMPATIBLE_STANDARDS` overrides it; no flag does.  See
[`language-standards.md`](language-standards.md#version-selection) for the full policy.

### `[patch]` and `[source-replacement]`

Local-development override policy.  The `[patch]` table replaces a registry-resolved package
candidate with a local working copy; the `[source-replacement]` table redirects one supported index
source to another supported index source.  Both tables are *config-only* surfaces (manifest
`[patch]` tables are also supported but live in `cabin.toml`); both follow the same
config-precedence ladder as the rest of this file.

```toml
[patch]
fmt = { path = "../forks/fmt" }

[source-replacement]
"https://example.com/index" = { index-path = "../mirror" }
```

The full schema, validation rules, and lockfile / metadata behavior live in
[`patch-overrides.md`](patch-overrides.md).  Important guarantees:

- `git`, `url`, and `version` patch source kinds are rejected at parse time.
- URLs containing `userinfo` (e.g., `https://user:pw@example.com/index`) are rejected so credentials
  never leak.
- Replacement chains are walked once with cycle detection.
- A chain that walks an entry from a project's own `.cabin/config.toml` must end at an index the
  project may name itself, as for `[registry]`, so a project cannot redirect an index the user chose.
- Member manifests cannot declare `[patch]` tables.
- `cabin package` rejects manifests with a non-empty `[patch]` table; config patches and source
  replacements are excluded from package archives by `.cabin/`'s existing exclusion rule.

### `[term]`

Persistent defaults for terminal color and Cabin's status output.

| Key       | Type    | Notes                                                       |
| --------- | ------- | ----------------------------------------------------------- |
| `color`   | string  | One of `auto`, `always`, `never`.  Other values are rejected at parse time. |
| `verbose` | boolean | `true` selects verbose status output.                       |
| `quiet`   | boolean | `true` silences status output.  Setting both `verbose` and `quiet` to `true` is rejected at parse time. |

`--color <when>` and `CABIN_TERM_COLOR` override `color` (default `auto`); `-q` / `-v` and
a truthy `CABIN_TERM_QUIET` / `CABIN_TERM_VERBOSE` override `quiet` / `verbose`.  See
[`environment-variables.md`](environment-variables.md) for the values and their behavior.

Cabin settles these before it locates the workspace, so only the user config, or the `CABIN_CONFIG`
file when that is set, can hold `[term]`.  A workspace or package `.cabin/config.toml` with a
`[term]` table, even an empty one, fails every command that reads it, naming the file, instead of
being ignored: a command finds the project config only once it has located its workspace, after
its terminal output is already configured.  When `CABIN_CONFIG_HOME` names the project's `.cabin`
directory, that file is the user config too, and its `[term]` applies.

`cabin metadata` reports, under `config.term`, the color and verbosity a command run without
`--color`, `-v`, or `-q` uses, each with the environment variable, config file, or default it came
from.  Like `-j`, those flags belong to one invocation and never appear there.  `quiet` and
`verbose` fold into the single verbosity level (`quiet`, `normal`, `verbose`, or `very-verbose`):

```json
"term": {
  "color": { "value": "auto", "value_source": "builtin-default" },
  "verbosity": { "value": "verbose", "value_source": "user-config" }
}
```

### `[trust]`

Projects whose own configuration may choose an executable by path, a package index outside the
project ([`[registry]`](#registry), [`[source-replacement]`](#patch-and-source-replacement)), or a
`cache-dir` outside it or under a name that is not portable ([`[paths]`](#paths)).

| Key        | Type             | Notes                                                    |
| ---------- | ---------------- | -------------------------------------------------------- |
| `projects` | array of strings | Absolute directories.  A workspace whose root is one of them, or below one, is trusted.  Relative entries are rejected at parse time. |

A project's `.cabin/config.toml` and its root manifest may set `cc`, `cxx`, `ar`, and
`compiler-wrapper` to a bare command name, which Cabin looks up on `PATH`.  Naming an executable by
path - typically one shipped in the checkout - fails with an error that names the setting and this
table, unless the project is trusted: Cabin runs the chosen tools even for `cabin metadata`, which an
editor may run on opening a folder.  A choice on the command line or in the environment needs no
trust and outranks the project's (for a `--target` build's build-machine tools, `HOST_CC`,
`HOST_CXX`, and `HOST_AR`); one in the user config needs no trust either, but a project's
`.cabin/config.toml` outranks it.  For executables, trust governs only which ones Cabin starts by
name: a bare name runs whatever `PATH` finds, including a launcher such as a rustup proxy that honors the
checkout's own toolchain files, and a project's own build flags can still make the compiler load
code (`-fplugin`, `-B`), so building an untrusted project is no safer than running its makefile.

Only the user config, or the `CABIN_CONFIG` file when that is set, can hold `[trust]`, since a
project cannot trust itself; a workspace or package `.cabin/config.toml` with the table fails every
command that reads it.  Entries and the workspace root are compared after resolving symlinks.

On Windows, a project's files may not name a network location or a device, and neither may the
`source.path` of a local index, however the index was chosen: a path that begins with two
separators, such as `//server/share` or `\\?\UNC\server\share`, or with `\??\`, is refused before
anything opens it, trusted or not.  A relative path still works in a project or an index that itself
lives on a share.  The user config, the command line, and the environment may name a share, but
`cabin add --path` refuses a package that the manifest could reach only by naming one.

### `[upstream]`

Checksum-addressed mirrors of the upstream archives that recipes pin
([`foundation-ports.md`](foundation-ports.md#materialization-pipeline)).  None is configured by
default.

| Key       | Type             | Notes                                                       |
| --------- | ---------------- | ----------------------------------------------------------- |
| `mirrors` | array of strings | URL templates, asked in order.  `{sha256}`, the only placeholder, stands for the archive's lowercase hex SHA-256.  Each must be an `https` URL with no credentials, query, or fragment; an error names an entry that is not by its position. |

```toml
[upstream]
mirrors = [
  "https://mirror.example.com/sha256/{sha256}",
  "https://archive.example.org/sources/{sha256}",
]
```

When neither the cache nor the file registry holds an archive a recipe pins, Cabin asks each
mirror once, in order, and then the recipe's own URL.  A mirror is held to upstream's rules:
`https` for every redirect, the 256 MiB cap, and the stall timeout.  The mirrors share half of
the download's ten minutes, each getting an equal part of what is left of that half when its turn
comes, so a slow mirror leaves the later ones their time and upstream the other half and its
retries; a mirror is not retried.  A mirror that answers `404` or `410` is passed over silently.  One that fails
otherwise, or serves bytes that do not hash to the pin, is named in a warning - with the SHA-256 of
what it served - and its bytes are discarded before the next source is asked.  When no source
delivers, the error and its code are upstream's.  `--offline` asks no mirror.  A higher-priority
config file's list replaces a lower one's, and `cabin metadata` reports the list in effect under
`config.upstream`.

A mirror is not trusted with the build.  Its bytes are kept only when they hash to the pin, which
comes from the recipe the registry served, so a mirror can withhold an archive or spend half of a
download's time, but cannot change what builds; it does learn which archives a run fetches.
Warnings name a failing mirror's URL, so keep secrets out of the template.  The registry's verifier
asks no mirror: what a published version attests is that its own URL served the archive.  Cabin
neither runs nor fills a mirror: one is a read-only `https` store that someone else operates, serving
each archive under its SHA-256, and whether its operator may redistribute those sources is theirs
to settle.

### `[toolchain]`

Persistent defaults for the C/C++ tool selection from [`toolchains.md`](toolchains.md).

| Key   | Type   | Notes                                                              |
| ----- | ------ | ------------------------------------------------------------------ |
| `cc`  | string | Bare command name searched on `PATH`, or an explicit filesystem path, relative to the current directory.  A path from a project's own config needs [`[trust]`](#trust). |
| `cxx` | string | Same shape as `cc`, for the C++ compiler driver.                   |
| `ar`  | string | Same shape as `cc`, for the static-library archiver.               |

Per-tool precedence: `--cc` / `--cxx` / `--ar` - > `CC` / `CXX` / `AR` env - > `[toolchain]` config
- > workspace-root manifest `[target.'cfg(...)'.toolchain]` overlays - > workspace-root manifest
`[toolchain]` - > the tool beside the compiler chosen for the other language, then Cabin's
documented fallback list.

The same `--cxx` / `CXX` / `[toolchain].cxx` value is read at every layer; the resolver's source
label distinguishes which layer ultimately won (`user-config`, `workspace-config`, `package-config`,
or `explicit-config` for the config layer).

### `[runner]`

The program `cabin run --target <triple>` and `cabin test --target <triple>` run each executable
through, keyed by that triple (see [`toolchains.md`](toolchains.md#building-for-another-platform)).

| Key        | Type             | Notes                                                       |
| ---------- | ---------------- | ----------------------------------------------------------- |
| `<triple>` | array of strings | The program (bare command name searched on `PATH`, or a filesystem path, relative to the current directory) and its leading arguments.  The executable's path follows them, then the arguments for the executable. |

Cabin runs the array as given, with no shell.  A key that is not a target triple, or an array
without a non-empty first element, is rejected at parse time.  A higher-priority config file's entry
for a triple replaces a lower one's.  Without `--target`, no runner applies.  `cabin metadata`
reports the entries under `config.runners`.  The table plays the role of Cargo's
`[target.<triple>].runner`, keyed at the top level because config has no `[target]` tables.

### `[sysroot]`

The sysroot GCC and Clang build `--target <triple>` against, keyed by that triple (see
[`toolchains.md`](toolchains.md#building-for-another-platform)).

| Key        | Type | Notes                                                                       |
| ---------- | ---- | --------------------------------------------------------------------------- |
| `<triple>` | path | Relative paths resolve against the config file's directory.                  |

A key that is not a target triple, or an empty path, is rejected at parse time.  A higher-priority
config file's entry for a triple replaces a lower one's.  Without `--target`, no entry applies, and
`--sysroot <dir>` overrides the entry.  `cabin metadata` reports the entries under
`config.sysroots`, and the sysroot in use under `toolchain.sysroot`.

## What config does **not** do

These items are explicitly out of scope for the config layer and will not be added here.

- **No credentials, tokens, registry authentication, or credential-helper integration.** Cabin's
  config file is not a secrets store.  Tables named `auth`, `credentials`, `tokens`, `token`, or
  `registries` are rejected with a dedicated error so a typo never silently smuggles a credential
  into a published archive.  Registry sessions live in the platform keychain, falling back to a
  separate `credentials.toml` next to the user-level `config.toml`; see
  [`remote-registry.md`](remote-registry.md#client-side-token-handling).
- **No vendoring policy table.** `cabin vendor` may consume the configured registry/path defaults,
  but config does not declare vendored entries or a `[vendor]` table.
- **No offline config key.** Offline mode is controlled by `--offline` / `CABIN_NET_OFFLINE`, not by
  a persistent config setting.
- **No new registry protocols.** `index-path` and `index-url` remain the only supported flavors.
- **No remote-cache configuration.** Compiler-cache server settings (`SCCACHE_*`, `CCACHE_DIR`,
  `CCACHE_MAXSIZE`, ...) belong to the wrapper's own configuration mechanism.
- **No target-conditioned config tables.** Encountering `[target.'cfg(...)'.<...>]` in a config file
  produces `target-conditioned config tables are not supported`.  The equivalent feature lives in
  the package manifest.
- **No new package semantics.** The config file may not declare dependencies, features,
  target-conditioned build flags, or any other field the package manifest already owns.
- **No network publish, account, ownership, or website support.**

## Package + index metadata

Config is local policy.  Cabin never:

- writes the contents of `.cabin/config.toml` into the canonical per-version package metadata
  (`<name>-<version>.json`);
- writes config-derived effective values into `cabin.lock` or any registry index file;
- includes `.cabin/` in deterministic source archives (`cabin package` excludes the directory).

Manifest declarations remain the only source-spec surface for published packages.  `cabin
metadata`'s `config` block is intended for human / tool consumption of *the local environment* and
is not serialized to the registry.

## Examples

### Minimal user config - pick a fixed compiler

```toml
# ~/.config/cabin/config.toml
[toolchain]
cxx = "clang++"
ar = "llvm-ar"
```

Every `cabin build` and `cabin metadata` invocation picks `clang++` and `llvm-ar` unless overridden
by `CXX` / `AR` / `--cxx` / `--ar`.

### Workspace-level cache and wrapper defaults

```toml
# <workspace-root>/.cabin/config.toml
[paths]
cache-dir = "cache"

[build]
compiler-wrapper = "ccache"
```

Cabin resolves `cache` relative to the config file, so it caches downloaded artifacts and HTTP
index documents in `<workspace-root>/.cabin/cache`.  With `ccache` on your `PATH`, `cabin build`
uses it as the [compiler wrapper](compiler-cache.md).  Override these settings with
`--cache-dir` and `--compiler-wrapper`.

### Workspace-level registry default

```toml
# <workspace-root>/.cabin/config.toml
[registry]
index-path = "vendor/index"
```

Resolves the index path against the config file's directory (`.cabin/vendor/index` here).  `cabin
resolve --index-path ...` overrides the default; `--index-url ...` is rejected against the
configured `index-path` only when both are passed on the same command line.

### Build profile default

```toml
# .cabin/config.toml
[build]
profile = "release"
```

`cabin build` defaults to `--profile release`.  CLI `--profile dev` or `--release` still wins.

### Disabling all config for a single command

```sh
CABIN_NO_CONFIG=1 cabin build --release
```

Useful in CI when a developer's workspace config might mask the intended behavior.
