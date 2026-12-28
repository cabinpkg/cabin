# Cargo-inspired interface

Cabin is *Cargo-inspired*, not Cargo-compatible.  The interface borrows Cargo's vocabulary where the
semantics line up - so a Cargo user picks Cabin up quickly - and deliberately diverges where Cargo's
terminology would be misleading for C/C++.

This page is the audit checkpoint for that contract: it lists what Cabin adopts, what it renames,
what it intentionally leaves out, and where to look for the rule when in doubt.

## What Cabin adopts from Cargo

### Subcommands

| Cabin command | Cargo analogue | Notes |
|---|---|---|
| `cabin init` | `cargo init` | Create a [binary or library](new-and-init.md) in the current directory. C++17 is the default. Use `--c` for C17 or `--modules` for a C++20 module on `main`. |
| `cabin new` | `cargo new` | Create a [binary or library](new-and-init.md) in a new directory with the same options as `cabin init`. |
| `cabin add` | `cargo add` | Adds dependencies to `cabin.toml`, editing the manifest format-preservingly. Covers registry dependencies (`<scope>/<name>@<req>`), local path dependencies (`--path`), and [a name alone](dependency-kinds.md#a-name-without-a-requirement), whose source is looked up in the workspace and then the index.  A registry package is always `<scope>/<name>`.  With `--path`, give no name: Cabin takes it from the package there. |
| `cabin remove` | `cargo remove` | Removes `[dependencies]` (or, with `--dev` or `--build`, `[dev-dependencies]` or `[build-dependencies]`) entries from `cabin.toml`, or with `--platform` those for some platforms, and the [features and target `deps`](dependency-kinds.md) that no longer work without them. |
| `cabin build` | `cargo build` | Plans + invokes Ninja |
| [`cabin check`](check.md) | `cargo check` | Checks C, C++ and Objective-C sources without linking the selected targets. Module interfaces and build scripts can still require compilation. |
| `cabin clean` | `cargo clean` | Removes Cabin-generated build artifacts; `--gc` removes only those unused for a while (see [`profiles.md`](profiles.md#unused-build-outputs)) |
| `cabin run` | `cargo run` | Builds and runs an `executable` target, or an `example` with `--example`; `--` forwards args.  If a signal ends the process Cabin started (the [`[runner]`](config.md#runner), when one is configured), Cabin names that process and the signal on stderr and exits with 1. |
| [`cabin test`](testing.md) | `cargo test` | Builds + runs `test` targets; `--` forwards args to each. A target is one test: `--test <name>` picks targets, and only the test's own framework can pick cases in it. All selected targets run even when one fails, and having none is an error without `--allow-no-tests`. |
| `cabin install` | `cargo install` | Builds a package's `executable` targets and copies them into `<root>/bin`, with the `shared-library` targets they load: a registry package by name, or the package in `--path <dir>`.  `--lib <name>` installs a library with its headers into `<root>/lib` and `<root>/include`, with a CMake package and a pkg-config file that find it, which Cargo has no counterpart for.  `acme/tool@1.2.0` picks the newest compatible version, where `cargo install tool@1.2.0` picks exactly 1.2.0; write `acme/tool@=1.2.0` for that.  See [`installing-programs.md`](installing-programs.md). |
| `cabin uninstall` | `cargo uninstall` | Removes the files `cabin install` put there |
| `cabin fetch` | `cargo fetch` | Downloads + verifies registry artifacts |
| [`cabin update`](lockfile.md#cabin-update) | `cargo update` | Re-resolves, refreshes lockfile. To refresh one dependency write `--package <name>` ([which it takes](lockfile.md#cabin-update---package-name)): the name alone and `-p` are errors. |
| `cabin metadata` | `cargo metadata` | Deterministic JSON state, in a [format of its own](metadata-tree-explain.md) |
| [`cabin tree`](metadata-tree-explain.md#cabin-tree) | `cargo tree` | The tree of the selected packages, their path dependencies and patches. Unlike Cargo's, it leaves out dev-dependencies and registry packages; `cabin.lock` lists the registry packages that are locked. |
| [`cabin info`](metadata-tree-explain.md#cabin-info) | `cargo info` | Shows a package's version, license, libraries, and features from its manifest or registry entry, without downloading the archive |
| [`cabin search`](remote-registry.md#search) | `cargo search` | Lists the registry's packages whose name or description contains a text |
| [`cabin explain`](metadata-tree-explain.md) | (no direct analogue) | Typed answers about packages, targets, sources, features and the build configuration |
| [`cabin vendor`](vendoring-offline.md) | `cargo vendor` | Copies the locked registry closure into a file registry, from a local or an HTTP index; `--sync` adds more projects |
| `cabin package` | `cargo package` | Source-archive + canonical metadata. Unlike Cargo, it does not build the archive to check it; `cabin publish` does. |
| `cabin publish` | `cargo publish` | Local file-registry publish; remote publish behind `-Z remote-registry` |
| `cabin fmt` | `cargo fmt` | Formats the selected packages' C/C++ sources with `clang-format` |
| `cabin tidy` | `cargo clippy` | Lints the selected packages' C/C++ sources with `run-clang-tidy` via `compile_commands.json`.  See [`tidy.md`](tidy.md). |
| `cabin version` | `cargo version` | `cabin version`, `cabin --version` and `cabin -V` print one line. Add `-v` for the `release` and `os` fields. The version flags conflict with subcommands and `--list`. Use `cabin run -- --version` or `cabin test -- --version` to pass the flag to a program. |

The built-in aliases are `b`, `r` and `t`. Cabin has no `[alias]` table for others, and does not
run a `cabin-<name>` program as a subcommand.

### Flags / options

A package or target is selected by its exact name: patterns, as in `cargo build -p 'app-*'` or
`cargo build --bin 'gen-*'`, and package IDs, as in `cargo build -p app@1.0.0`, work in Cargo only.
The flags of a subcommand go after it: write `cabin build --locked`, not `cabin --locked build`.
Only `-q`, `-v`, `--color` and `-Z` also work before it.

| Flag | Semantics | Cargo analogue |
|---|---|---|
| `-p`, `--package <name>` | Workspace package selection | same flag, by name only |
| `--workspace` / `--exclude <name>` | Workspace-wide selection | same flags, with [exceptions](workspaces.md#package-selection-flags): `cabin package` and `cabin publish` take neither, and `cabin fmt` and `cabin tidy` exclude paths. Cabin refuses an `--exclude` that names no package, where `cargo build` warns, and `--workspace` with `-p`, which `cargo build` accepts |
| `-m`, `--manifest-path <path>` | Select a manifest, e.g. `cabin build -m cabin.toml` | Use `Cargo.toml` with Cargo. `cabin fmt` and `cabin info` accept both spellings. `cargo fmt` takes only the long form and `cargo info` takes neither. |
| `-F`, `--features <names>` | Enable named features | same flag; to select features of workspace packages, put commas between the names, where Cargo also takes spaces and `<package>/<feature>`. Every selected package must [declare the feature](features.md), unless it is `default`; Cargo's current resolvers ask for one package that does |
| `--all-features` / `--no-default-features` | Enable all features or skip the defaults. On `add`, `--no-default-features` applies to the dependency. | `cabin vendor` accepts both flags. `cargo vendor` accepts neither. Only Cargo accepts them on `package` and `publish`. For [`cabin install`](installing-programs.md), `--all-features` requires `--path`. |
| `-r`, `--release` | Select `--profile release` | same shorthand on `build`, `check`, `clean`, `run` and `test` |
| `--profile <name>` | Build profile | same flag; Cabin has `dev` and `release` built in, and not Cargo's `test`, `bench` and `debug` |
| `-n`, `--dry-run` | Report what `cabin add`, `cabin remove`, or `cabin clean` would change, or check what `cabin publish` would publish, and stop there | same flag; Cabin has it on these commands only, and `cabin clean --dry-run` always lists the paths on stdout, where Cargo does with `-v` |
| `-f`, `--force` | Let `cabin install` replace files in the way: another package's, or ones Cabin did not install ([`installing-programs.md`](installing-programs.md)) | matches Cargo's `cargo install --force` |
| `-j`, `--jobs <N>` | Number of parallel jobs for the build backend | same flag, for a positive number; Cargo also takes `default` and negative numbers |
| `--locked` / `--frozen` | Lockfile policy | same flags; what each requires of the lockfile is [Cabin's own](lockfile.md#commands) |
| `--platform <cfg>` | Edit the dependencies for the platforms that match `cfg(...)` (`cabin add` / `cabin remove`) | `cargo add --target`; in Cabin, `--target` only names the platform to build for |
| `--offline` | Forbid network access | same flag; [`cabin fetch`](package-index.md#offline-and-frozen-runs) with the network, or [vendor](vendoring-offline.md) and pass `--index-path`, first |
| `--bin <name>` | Pick an `executable` to run (`cabin run`), or the executables to build, check, install, or remove (`cabin build` / `cabin check` / `cabin install` / `cabin uninstall`; repeatable) | matches Cargo's `cargo run --bin`; Cabin does *not* offer a Cargo-style `--target <name>` manifest-target selector on `cabin build` / `cabin test` (see below) |
| `--test <name>` | Run only the named `test` target(s) (`cabin test`), or build or check them (`cabin build` / `cabin check`); repeatable | matches Cargo's `--test` |
| `--example <name>` | Pick an `example` to run (`cabin run`), or the examples to build or check (`cabin build` / `cabin check`; repeatable) | matches Cargo's `--example` |
| `--lib <name>` | Build or check only the named `library` / `shared-library` / `plugin` / `header-only` target(s) (`cabin build` / `cabin check`; repeatable), or install a `library` / `shared-library` / `header-only` target with its headers (`cabin install`) | Cargo's `--lib` takes no name: a Cargo package has one library, a Cabin package any number |
| `--bins` / `--tests` / `--examples` | Build or check every `executable`, `test`, or `example` target of the selected packages (`cabin build` / `cabin check`) | each selects by target kind alone, and fails when no target is left, where Cargo warns |
| `--all-targets` | Build or check every target of the selected packages, tests and examples included (`cabin build` / `cabin check`) | matches Cargo's `--all-targets`, but fails when `required-features` leave no target, where Cargo warns |
| `--color <when>` | Choose `auto`, `always` or `never`, overriding `CABIN_TERM_COLOR` | Same choices where supported. `cabin fmt` accepts `--color` and `cargo fmt` rejects it. |
| `-v`, `--verbose` | Show more detail. Use `-vv` for very verbose output. | `cabin fmt` accepts `-vv`. `cargo fmt` accepts `-v` only once. |
| `-q`, `--quiet` | Suppress Cabin's status messages | As with `cargo run -q`, `cabin run -q` still shows [program output and errors](#output-streams). |
| `--list` | `cabin --list` and `cabin ...` list all top-level commands, including those hidden from `cabin --help`. `cabin install --list` lists installed packages and their files, except headers. | `cargo --list` also lists external commands. `cargo package --list` lists files. `cabin package` rejects `--list`. |

### Output streams

Stdout holds what a command was asked for: the output of the program `cabin run` starts, the results
of `cabin test`, and what commands like `cabin metadata` and `cabin tree` list.  Cabin's status
lines, warnings and errors, and what the compilers and linkers of a build print go to stderr, so
`cabin run > out.txt` keeps only the program's own output, and a failing build still explains itself
on the terminal.  What a build script prints
[goes to files](build-scripts.md#when-a-script-runs).  Two exceptions: `cabin tidy` also leaves what
`run-clang-tidy` prints on stdout there, its progress with the findings, and a command that prints
JSON may list its warnings [in the document](language-standards.md#publish-checks) instead.

When saving help to a file, check the exit status before using it. If Cabin cannot write the
help text to stdout, it reports the error on stderr and exits with status 1. The file may be
incomplete.

### Environment variables

Read-side and write-side `CABIN_*` env vars mirror Cargo's `CARGO_*` shape (see
[`environment-variables.md`](environment-variables.md) for the full list).  Highlights:

- `CABIN_BUILD_DIR` analogous to `CARGO_TARGET_DIR`, but spelled with Cabin's own name to match the
  `--build-dir` flag.
- `CABIN_NET_OFFLINE` analogous to `CARGO_NET_OFFLINE`.
- `CABIN_TERM_COLOR` analogous to `CARGO_TERM_COLOR`.

### Workspace inheritance

Cabin adopts Cargo's per-field `{ workspace = true }` opt-in for shared workspace values: `dep = {
workspace = true }` against `[workspace.dependencies]` from each of the three dependency tables,
the [shared package fields](workspaces.md#workspace-package-fields) against `[workspace.package]`,
and the four language-standard fields (`c-standard`, `cxx-standard`, `interface-c-standard`,
`interface-cxx-standard`) against literals declared directly on `[workspace]`.  The shared standard
values stay on the `[workspace]` table itself, not in `[workspace.package]`.  As in Cargo, a path
dependency takes them from
[its own workspace](workspaces.md#the-workspace-a-package-inherits-from).  Two details differ.  In
nested workspaces that is the nearest root, unless the loaded workspace lists the package, where
Cargo prefers a root it has already read.  And Cabin looks above the place that symlinks lead to,
where Cargo goes by the path as written.  As with Cargo's manifest normalization, `cabin package`
rewrites the archived manifest so published packages are self-contained: `{ workspace = true }`
dependency entries and the marker-bearing `[package]` fields are rewritten to the workspace literals,
with the dependency requirement spelling preserved exactly as the workspace table wrote it - as Cargo
does.
There is no `Cargo.toml.orig` analog.  See [`language-standards.md`](language-standards.md) and
[`workspaces.md`](workspaces.md).

## What Cabin deliberately diverges on

### Targets and members are declared

Cargo finds the targets in `src/main.rs`, `src/bin/*.rs`, `tests/*.rs`, and `examples/*.rs` by
itself. Cabin finds only a [build script](build-scripts.md) by its name; every other target is
declared in [`cabin.toml`](targets.md). A new file under `tests/` needs a `[target.<name>]` entry
before `cabin test` runs it. A path dependency below the workspace root is likewise no member until
[`members`](workspaces.md) names it, where Cargo makes it one.

### Compiler warnings appear once

Cargo prints the compiler's warnings about an unchanged local crate again on every build.  Cabin
shows the compiler's output when it compiles a file, and a later build that has nothing to compile
shows none of it.  To see every warning again, run `cabin clean` first, with the `--build-dir` of
the build if it has one.

### An unused `[patch]` entry is silent

Cargo warns about a [`[patch]`](patch-overrides.md) entry that nothing uses. Cabin does not, so
check yourself that an entry is still needed when you change the dependencies around it.

### `--build-dir` instead of `--target-dir`

Cabin keeps the word *target* for **platform / toolchain targets** (`x86_64-unknown-linux-gnu`,
...).  Cargo's `--target-dir` would be ambiguous in C/C++ where "target" also means a
manifest-declared library / executable target.  The build output directory flag is therefore
`--build-dir`, the config key is `[paths] build-dir`, and the env var is `CABIN_BUILD_DIR`.

Default build directory: `build/` in the workspace root.

### No `--target` overload for manifest-target selection

Cargo overloads `--target` for binary selection in some contexts.  Cabin does not offer a `--target
<name>` manifest-target selector on any command: `--target <triple>` names the platform to build
for, as `cargo build --target` does (see
[Building for another platform](toolchains.md#building-for-another-platform)).

Selection works through three other surfaces:

- **`cabin run --bin <name>`** picks an `executable` to build and run, and **`cabin run --example
  <name>`** an `example` - the same shapes Cargo uses for `cargo run`.
- **`cabin test`** builds every `test` target in the selected packages by default; **`cabin test
  --test <name>`** (repeatable) narrows the run to the named `test` targets - the same shape Cargo
  uses for `cargo test --test`.  Package selection narrows where the names are looked up.
- **`cabin build`** builds every default-buildable target (`library`, `shared-library`, `plugin`,
  `header-only`, `executable`) in the selected packages.  Dev-only kinds (`test`, `example`) are
  excluded from this default.  **`--lib <name>`**, **`--bin <name>`**, **`--test <name>`**, and
  **`--example <name>`** (each repeatable, and combinable) build only the named targets instead,
  **`--bins`**, **`--tests`**, and **`--examples`** every target of their kind, and
  **`--all-targets`** every kind; `cabin check` takes the same flags.

Each explicit-kind selector uses a distinct flag name (`--lib`, `--bin`, `--test`, `--example`),
keeping `--target` for the platform triple.  A name is looked up in the selected packages, and a
command given `--test`, `--tests`, `--example`, `--examples`, or `--all-targets` activates their
`[dev-dependencies]`, as `cabin test` does.

Targets may declare `required-features` - the same feature-gating knob Cargo puts on `[[bin]]` /
`[[test]]` sections.  Enumeration skips a gated target; explicitly selecting one without its
features is a hard error (see [Feature-gated targets](features.md#feature-gated-targets)).  One
deliberate difference from Cargo: linking is always explicit through each target's `deps` list, so
enabling a feature never changes what a consumer links - it only makes the gated target available
to name.

### Per-language separation

Cabin keeps CC vs.  CXX, and CFLAGS vs.  CXXFLAGS (whether passed via manifest, profile, or env
vars) strictly separated.  Cargo's `RUSTFLAGS` is single-language by definition; C/C++ has two
language slots and they do not share argv space.  The fingerprint distinguishes the two, so a flag
moved between slots has a distinct build identity even when the argv string is identical.

### Package-metadata as compile-time macros

Cargo exposes `CARGO_PKG_*` to Rust code as compile-time env vars through `env!()`.  C/C++ has no
`env!()`: turning package metadata into compiler `-D` flags by default would (a) leak into public
headers, (b) change ABI when the version bumps, and (c) churn every affected object file.  Cabin's
default is therefore **no automatic `-DCABIN_PACKAGE_*` macros**.  `cabin run` and `cabin test`
receive a scoped subset of the metadata as env vars; compile commands stay clean.

### `cabin explain`

`cabin explain` has no direct Cargo equivalent.  Its `package`, `target`, `source`, `feature` and
`build-config` queries each [describe one thing](metadata-tree-explain.md).  Like `cabin tree`, they
leave out registry packages.

### `links` is per-target and uniqueness-only

Cargo's `links` is a package-level key coupled to build scripts: it feeds `DEP_<LINKS>_*` metadata
between build scripts and gates who may wrap a native library.  Cabin's [`links`](manifest.md#links)
is declared on the `library` or `shared-library` target that embodies the native library (a package
may carry several libraries).  The program and its [build tools](dependency-kinds.md#build-dependencies)
can use different providers of the same native library.  Within each context, only one package may
claim a given identity, even through private dependencies.  The key passes no metadata between
[build scripts](build-scripts.md).

## What Cabin intentionally does not have

These are Cargo / Rust concepts that do not (yet) translate to Cabin's C/C++ scope:

- `cargo doc` - Cabin has no doc generator yet; rustdoc has no C/C++ equivalent that would justify
  the surface.
- `cargo owner` - the hosted registry's [scopes](remote-registry.md#scopes) carry ownership.
  (`cabin login` / `cabin logout` are stable; `cabin yank` exists behind the experimental
  `-Z remote-registry` flag; see [`remote-registry.md`](remote-registry.md).)
- `cargo rustc` / `cargo rustdoc` / `cargo fix` - Rust-specific.
- `cargo bench` - Cabin has no benchmark target kind and no benchmark harness model.  Users who need
  to time a binary declare an `executable` and run it themselves.
- Doctest / book / fix / miri analogues.
