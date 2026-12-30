# Cargo-inspired interface

Cabin borrows Cargo's commands, flags and words where they mean the same for C and C++, so what you
know from Cargo mostly carries over.  It is not Cargo-compatible.  This page starts with the
differences that can surprise a Cargo user, then compares the commands and flags one by one.

## What Cabin deliberately diverges on

### Targets and members are declared

Cargo finds the targets in `src/main.rs`, `src/bin/*.rs`, `tests/*.rs`, and `examples/*.rs` by
itself. Cabin finds only a [build script](build-scripts.md) by its name; every other target is
declared in [`cabin.toml`](targets.md). A new file under `tests/` needs a `[target.<name>]` entry
before `cabin test` runs it. A path dependency below the workspace root is likewise no member until
[`members`](workspaces.md) names it, where Cargo makes it one.

### Linking is explicit

A dependency in `[dependencies]` is available to the package, but a target links it only when its
[`deps`](manifest.md#target-dependencies) list names it, or when a target named there needs it.
Enabling a feature never adds an entry to a target's `deps`.  A target with
[`required-features`](features.md#feature-gated-targets) is available only with those features: a
command that builds several targets skips one whose features are off.  Naming such a target is an
error, but `--all-targets` ignores the names beside it.

### `--build-dir` instead of `--target-dir`

In Cabin, *target* on the command line is the platform to build for, such as
`x86_64-unknown-linux-gnu`.  The output directory is `--build-dir`, `[paths] build-dir` in the
config, or `CABIN_BUILD_DIR`, and defaults to `build/` in the workspace root.

### No `--target` overload for manifest-target selection

`--target <triple>` names [the platform to build for](toolchains.md#building-for-another-platform),
as in `cargo build --target`.  To pick a target of the manifest, use `--bin`, `--lib`, `--test` or
`--example` with its name ([Flags](#flags--options)).  `--bins`, `--tests`, `--examples` and
`--all-targets` pick all of a kind, or all.  Without any of these flags, `cabin build` builds every
`library`, `shared-library`, `plugin`, `header-only` and `executable` target of the selected
packages, and leaves out `test` and `example` targets.  A command given `--test`, `--tests`,
`--example`, `--examples` or `--all-targets` also uses the packages' `[dev-dependencies]`, as `cabin
test` does.

### Per-language separation

C and C++ have a compiler and flags each: `CC` and `CFLAGS`, `CXX` and `CXXFLAGS`.  Neither language
sees the other's, whether they come from the manifest, a profile or the environment, where Rust has
one `RUSTFLAGS`.

### Package metadata as compile-time macros

Cargo gives Rust code its package's metadata at compile time, as in `env!("CARGO_PKG_VERSION")`.
Cabin [defines no such
macros](environment-variables.md#why-cabin-does-not-auto-inject--dcabin_package_-macros).  `cabin
run` and `cabin test` pass the package's name and version to the program [as environment
variables](environment-variables.md#variables-cabin-sets-for-cabin-run-and-cabin-test).

### Compiler warnings appear once

Cargo prints the compiler's warnings about an unchanged local crate again on every build.  Cabin
shows them only when it compiles the file.  To see every warning again, run `cabin clean` first,
with the `--build-dir` of the build if it has one.

### An unused `[patch]` entry is silent

Cargo warns about a [`[patch]`](patch-overrides.md) entry that nothing uses. Cabin does not, so
check yourself that an entry is still needed when you change the dependencies around it.

### `links` is per-target and uniqueness-only

Cargo's `links` is a key of the package, and passes metadata between build scripts.  Cabin's
[`links`](manifest.md#links) is a key of the `library` or `shared-library` target that holds the
native library, and all it does is let one target supply a given library: a second one, in the same
package or another, is an error.  The program and its [build
tools](dependency-kinds.md#build-dependencies) are checked separately, so each can use another
provider.

## What Cabin adopts from Cargo

### Subcommands

Cabin 0.18.0 has no `info`, `install`, `search` or `uninstall`.

| Cabin | Cargo | What differs in Cabin |
|---|---|---|
| [`cabin new`](new-and-init.md), [`cabin init`](new-and-init.md) | `cargo new`, `cargo init` | Creates a C++17 program unless you pass `--lib`, `--c` or `--modules`; 0.18.0 has only `--lib`.  `cabin init` keeps an existing [`main.cc`, `main.c` or similar](new-and-init.md) in `src/` or beside `cabin.toml`, and declares C17 for a C one; it finds no other name.  0.18.0 finds only `src/main.cc` and otherwise writes that file. |
| [`cabin add`](dependency-kinds.md) | `cargo add` | A registry package is always `<scope>/<name>`, with an optional `@<req>`.  Cabin looks up [a name alone](dependency-kinds.md#a-name-without-a-requirement) in the workspace and then the index.  With `--path`, give no name. |
| [`cabin remove`](dependency-kinds.md) | `cargo remove` | Also removes the entries of features and target `deps` that no longer work.  Without a flag it takes the entry from `[dependencies]`: pass `--dev` or `--build` for the other kinds, and `--platform` too for an entry of some platforms only. |
| `cabin build` | `cargo build` | Runs Ninja. |
| [`cabin check`](check.md) | `cargo check` | Does not link the targets you check.  It can still compile module interfaces, and build and run build scripts. |
| `cabin clean` | `cargo clean` | [`--gc`](profiles.md#unused-build-outputs) removes only outputs that have been unused for a while. |
| `cabin run` | `cargo run` | If a signal ends the process Cabin started (the [`[runner]`](config.md#runner), when one is configured), Cabin names both on stderr and exits with 1. |
| [`cabin test`](testing.md) | `cargo test` | One `test` target is one test, and `--test <name>` picks targets.  Only the test's own framework can pick cases in it.  All selected targets run even when one fails.  Having none is an error without `--allow-no-tests`. |
| [`cabin install`](installing-programs.md) | `cargo install` | `acme/tool@1.2.0` picks the newest compatible version, where Cargo picks exactly 1.2.0; write `acme/tool@=1.2.0` for that.  `--lib <name>` installs a library with its headers, a CMake package and a pkg-config file. |
| [`cabin uninstall`](installing-programs.md) | `cargo uninstall` | |
| [`cabin fetch`](artifacts.md#cabin-fetch) | `cargo fetch` | |
| [`cabin update`](lockfile.md#cabin-update) | `cargo update` | To refresh one dependency write [`--package <name>`](lockfile.md#cabin-update---package-name): the name alone and `-p` are errors. |
| [`cabin metadata`](metadata-tree-explain.md) | `cargo metadata` | The JSON has a format of its own. |
| [`cabin tree`](metadata-tree-explain.md#cabin-tree) | `cargo tree` | Shows local packages and patches.  Add `--resolved` to follow cached registry dependencies.  Dev-dependencies are left out. |
| [`cabin info`](metadata-tree-explain.md#cabin-info) | `cargo info` | Downloads no archive. |
| [`cabin search`](remote-registry.md#search) | `cargo search` | |
| [`cabin explain`](metadata-tree-explain.md) | none | Answers one question about a package, target, source, feature or the build configuration.  Leaves out registry packages, like plain `cabin tree`. |
| [`cabin vendor`](vendoring-offline.md) | `cargo vendor` | Writes a file registry, to use with `--index-path`. |
| [`cabin package`](package-format.md) | `cargo package` | Does not compile the archived sources to check them.  `cabin publish` does. |
| [`cabin publish`](package-format.md#file-registry-publish) | `cargo publish` | Publishes to a local file registry.  Publishing to a [remote one](remote-registry.md#publishing-from-the-client) is experimental and needs `-Z remote-registry`. |
| [`cabin login`, `cabin logout`](remote-registry.md#cabin-login-and-cabin-logout) | `cargo login`, `cargo logout` | Signs in to an existing account on the hosted registry through GitHub.  There is no token to create or paste. |
| [`cabin yank`](remote-registry.md#yank) | `cargo yank` | Experimental: needs `-Z remote-registry`. |
| [`cabin fmt`](fmt.md) | `cargo fmt` | Runs `clang-format`. |
| [`cabin tidy`](tidy.md) | `cargo clippy` | Runs `run-clang-tidy`. |
| `cabin version` | `cargo version` | `cabin version`, `cabin --version` and `cabin -V` print one line, and `-v` adds the `release` and `os` fields.  To pass the flag to a program, write `cabin run -- --version`. |

### Flags / options

A package or target is selected by its exact name: patterns, as in `cargo build -p 'app-*'` or
`cargo build --bin 'gen-*'`, and package IDs, as in `cargo build -p app@1.0.0`, work in Cargo only.
The flags of a subcommand go after it: write `cabin build --locked`, not `cabin --locked build`.
Only `-q`, `-v`, `--color` and `-Z` also work before it.  In Cabin 0.18.0, `cabin build` and `cabin
check` have no flag that picks targets, and `cabin run` has only `--bin`: it passes `--example
<name>` to the program.

| Flag | Semantics | Cargo analogue |
|---|---|---|
| `-p`, `--package <name>` | Workspace package selection | same flag, by name only |
| `--workspace` / `--exclude <name>` | Workspace-wide selection | same flags, with [exceptions](workspaces.md#package-selection-flags): `cabin package` and `cabin publish` take neither, and `cabin fmt` and `cabin tidy` exclude paths. Cabin refuses an `--exclude` that names no package, where `cargo build` warns, and `--workspace` with `-p`, which `cargo build` accepts |
| `-m`, `--manifest-path <path>` | Select a manifest, e.g. `cabin build -m cabin.toml` | Use `Cargo.toml` with Cargo. `cabin fmt` and `cabin info` accept both spellings. `cargo fmt` takes only the long form and `cargo info` takes neither. |
| `-F`, `--features <names>` | Enable named features | same flag; to select features of workspace packages, put commas between the names, where Cargo also takes spaces and `<package>/<feature>`. Every selected package must [declare the feature](features.md), unless it is `default`; Cargo's current resolvers ask for one package that does |
| `--all-features` / `--no-default-features` | Enable all features or skip the defaults. On `add`, `--no-default-features` applies to the dependency. | `cabin fetch` and `cabin vendor` accept both flags. `cargo fetch` and `cargo vendor` accept neither. Only Cargo accepts them on `package` and `publish`. For [`cabin install`](installing-programs.md), `--all-features` requires `--path`. |
| `-r`, `--release` | Select `--profile release` | same shorthand on `build`, `check`, `clean`, `run` and `test` |
| `--profile <name>` | Build profile | same flag; Cabin has `dev` and `release` built in, and not Cargo's `test`, `bench` and `debug` |
| `-n`, `--dry-run` | Report what `cabin add`, `cabin remove`, or `cabin clean` would change, or check what `cabin publish` would publish, and stop there | same flag; Cabin has it on these commands only, and `cabin clean --dry-run` always lists the paths on stdout, where Cargo does with `-v` |
| `-f`, `--force` | Let `cabin install` replace files in the way: another package's, or ones Cabin did not install ([`installing-programs.md`](installing-programs.md)) | matches Cargo's `cargo install --force` |
| `-j`, `--jobs <N>` | Number of parallel jobs for the build backend | same flag, for a positive number; Cargo also takes `default` and negative numbers |
| `--locked` / `--frozen` | Lockfile policy | same flags; what each requires of the lockfile is [Cabin's own](lockfile.md#commands) |
| `--platform <cfg>` | Edit the dependencies for the platforms that match `cfg(...)` (`cabin add` / `cabin remove`) | `cargo add --target`; in Cabin, `--target` only names the platform to build for |
| `--offline` | Forbid network access | same flag; [`cabin fetch`](package-index.md#offline-and-frozen-runs) with the network, or [vendor](vendoring-offline.md) and pass `--index-path`, first |
| `--bin <name>` | Pick an `executable` to run (`cabin run`), or the executables to build, check, install, or remove (`cabin build` / `cabin check` / `cabin install` / `cabin uninstall`; repeatable) | matches Cargo's `--bin` |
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

Cabin's own [environment variables](environment-variables.md) start with `CABIN_`, often with
Cargo's name after it: `CABIN_NET_OFFLINE` and `CABIN_TERM_COLOR`, for example.  `CARGO_TARGET_DIR`
is `CABIN_BUILD_DIR`, after the `--build-dir` flag.

### Workspace inheritance

`{ workspace = true }` works per field, as in Cargo:

- for a dependency in any of the three dependency tables, from `[workspace.dependencies]`;
- for the [shared package fields](workspaces.md#workspace-package-fields), from
  `[workspace.package]`;
- for the four [language standards](workspaces.md#workspace-standard-defaults), from `[workspace]`
  itself.

A path dependency takes the values from [its own
workspace](workspaces.md#the-workspace-a-package-inherits-from).  In nested workspaces that is the
nearest root, unless the loaded workspace lists the package, where Cargo prefers a root it has
already read.  Cabin looks above the place that symlinks lead to, where Cargo goes by the path as
written.

`cabin package` writes the inherited values into the archived manifest, so a published package needs
no workspace.  Cabin keeps no copy of the original, where Cargo adds `Cargo.toml.orig`.

## What Cabin intentionally does not have

- `cargo doc`: Cabin generates no documentation.
- `cargo bench`: there is no benchmark target.  Declare an `executable` and time it yourself.
- `cargo owner`: the hosted registry's [scopes](remote-registry.md#scopes) say who may publish a
  package.
- `cargo rustc`, `cargo rustdoc`, `cargo fix`, `cargo miri` and doctests are specific to Rust.
- `[alias]` tables and external subcommands: the only aliases are `b`, `r` and `t`, and Cabin does
  not run a `cabin-<name>` program as a subcommand.
