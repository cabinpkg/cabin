# Checking for errors with `cabin check`

`cabin check` catches C and C++ compile errors without linking the selected targets.  It uses the
toolchain, profile, include paths, defines, and per-package flags of [`cabin
build`](targets.md#default-build-vs-explicit-selection), and like it needs [Ninja, a compiler and an
archiver](installation.md#runtime-requirements).  Most sources need only a syntax check, but Cabin
[builds some things](#what-gets-checked) that the check needs.

A check runs in parallel.  It skips a source when nothing changed: the source, the headers it
includes, those that [could come first](toolchains.md#a-header-that-comes-first-now), the C++
modules it imports, and the way it is compiled.  If a compiler wrapper omits a dependency file or
Ninja [cannot track a header path](toolchains.md#paths-ninja-cannot-spell), Cabin may check the
affected source on every run.

## Usage

```text
cabin check [OPTIONS]
```

`cabin check` accepts the same options as `cabin build`.  `cabin check --help` lists them all.

### Default invocation

```text
cabin check
```

Compiler errors cause `cabin check` to exit with a non-zero status.  Like `cabin build`, it writes
`compile_commands.json`, normally to `build/<profile>/`, and replaces the `build.ninja` there with
one that only checks: run `cabin build` again before you run `ninja` yourself.  Run `cabin build`
also to catch assembly and link errors in the selected targets.  For formatting and static analysis,
see [`cabin fmt`](fmt.md) and [`cabin tidy`](tidy.md).

### Build profiles

```text
cabin check --release
cabin check --profile <name>
```

The profile is chosen as for `cabin build` (see [Build profiles](profiles.md)).  It matters for a
check too: its flags, such as `-DNDEBUG` under `release`, can change which `#if` branches compile.

### Parallel jobs

```text
cabin check -j 8
cabin check --jobs 8
```

`-j` / `--jobs` caps how many checks run concurrently, falling back to `CABIN_BUILD_JOBS` and
`[build] jobs` as for [`cabin build`](environment-variables.md#build-jobs-cabin_build_jobs-and---jobs).

### Workspace selection

`cabin check` accepts Cabin's standard workspace selection flags:

| Flag | Behavior |
|---|---|
| `--workspace` | Check every workspace member |
| `--package <name>`, `-p <name>` | Check the named workspace package; repeat for multiple |
| `--default-members` | Check `[workspace.default-members]` |
| `--exclude <name>` | Omit a member from `--workspace` or `--default-members` |

Without a package selection flag, `cabin check` uses the
[workspace defaults](workspaces.md#default-behavior-with-no-flags).  It checks the same
[targets](targets.md#default-build-vs-explicit-selection) that `cabin build` selects.  Use
`--lib`, `--bin`, `--test`, or `--example` to name particular targets, `--bins`, `--tests`, or
`--examples` for every target of a kind, or `--all-targets` to check tests and examples too.

## What gets checked

Cabin syntax-checks the sources in the selected packages, except assembly.  Headers from header-only
targets, dependencies, and [foundation ports](foundation-ports.md) are checked where those sources
include them.  Cabin skips ordinary implementation files of unselected dependencies.

Some inputs must be built even for a check:

- Cabin compiles [C++ module interfaces](targets.md#c-modules) to objects, including those in
  dependencies, so importers can read the compiled interfaces.
- Cabin builds the [C++ header units](targets.md#header-units) the selected sources import.
- A source that a build compiles with a [precompiled header](targets.md#precompiled-headers) gets
  the header as text when Cabin only checks it, or the compiled form if it needs that one for
  modules.  Use `--no-pch` to omit the prefix header.
- Cabin builds and runs the [build scripts](build-scripts.md) needed by the selected targets and
  their dependencies.  It also builds the scripts'
  [build dependencies](dependency-kinds.md#build-dependencies).

## Relationship to `cabin build`

Use `cabin check` for compiler diagnostics and `cabin build` to produce archives and linked
artifacts.  For editor tools such as clangd, `compile_commands.json` preserves the target build's
object compilation commands even for sources checked in syntax-only mode.  The database can differ
between commands.  For example, if a project has build dependencies but no build scripts,
`cabin build` includes compilation commands for those tools and `cabin check` omits them.
The check also omits commands for skipped dependency implementations that import header units,
since it does not build their private compiled headers.

Each command writes the database for the targets it selects, so building one executable replaces a
database that also covered the tests.  To keep a complete one for an editor, write it to a build
directory of its own and point the editor there.  From the workspace root, with the default build
directory:

```text
cabin build --workspace --all-targets
cabin check --workspace --all-targets --build-dir build/.ide
```

The database is `build/.ide/<profile>/compile_commands.json`, where the profile is `dev` unless your
configuration sets another one.  Later builds in `build` leave it alone, and `cabin clean` removes
it.  Run the second command again after you add or remove a source, or change `cabin.toml`, your
configuration, the compiler or its flags, or a build script.

- The first command matters only in a fresh checkout: Cabin
  [refuses](profiles.md#build-directory-ownership) a `build` directory that already holds
  subdirectories when it first builds there.
- Keep the directory inside `build`, which `cabin package` leaves out.  A directory with another
  name can end up in the archive, even one that Git ignores: see the [include / exclude
  policy](package-format.md#include--exclude-policy).
- `build/.ide/<profile>` is one level deeper than `build/<profile>`, so a [relative path in a
  compiler flag](profiles.md#files-that-flags-name), such as `@../../flags.txt`, names another file
  there.  For such a project, write the database to `build` itself with `cabin check --workspace
  --all-targets`, and again after a build that replaced it.

## Toolchain support

`cabin check` works with the same [toolchains](toolchains.md) as `cabin build`.  It passes `/Zs` to
`cl` and `clang-cl`, and `-fsyntax-only` to compilers with GCC-style options.
