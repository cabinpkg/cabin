# Static analysis with `clang-tidy` (`cabin tidy`)

`cabin tidy` runs `clang-tidy` on the C and C++ sources of the selected packages, through LLVM's
[`run-clang-tidy`](https://clang.llvm.org/extra/clang-tidy/index.html#using-clang-tidy), which runs
several at once.  Cabin writes the compilation database that they need.

## Usage

```text
cabin tidy [--fix] [--exclude <PATH>]... [--no-ignore-vcs] [-j <N>] [SELECTION]
```

`cabin tidy --help` lists every flag with its short description.

### Default invocation

```text
cabin tidy
```

Cabin writes `build/dev/compile_commands.json` for the selected packages and runs `run-clang-tidy -p
build/dev -quiet <files>`.  It always uses the `dev` [profile](profiles.md), whatever your
configuration sets.  The findings go to stdout and Cabin's own status lines to stderr.

`cabin tidy` neither runs [build scripts](build-scripts.md) nor applies what they reported: the
compilation database lacks the include directories, definitions, and sources a script adds, so a
source that includes a generated header fails to compile under `clang-tidy`.  So does a source that
imports a [header unit](targets.md#header-units) when a script gives it an include directory or a
definition, directly or through a library it uses, since the build compiled the header with that
setting.

A library that lists no source for the platform, in a package with a build script, is taken as one the script
[supplies](build-scripts.md#supplying-a-library): nothing of it is analyzed, and what depends on it
is analyzed without the library's `include-dirs` and `interface-defines` and without what the
script would report.  An executable, test, or example whose every source a build script generates
is refused as having no source.

`cabin tidy` exits non-zero whenever `run-clang-tidy` does: for a compile error, and for a finding
of a check that `WarningsAsErrors` in `.clang-tidy` names. Other findings are printed as warnings,
and the exit code stays 0. For a CI job that must fail on every finding, set `WarningsAsErrors:
'*'`.

### Applying fixes

```text
cabin tidy --fix
```

`--fix` applies the changes that clang-tidy suggests to your files, once all sources are analyzed.
It also needs `clang-apply-replacements`, which belongs to the same LLVM tools.

### Parallel jobs

```text
cabin tidy -j 8
cabin tidy --jobs 8
```

`-j` / `--jobs` controls how many `clang-tidy` instances `run-clang-tidy` runs in parallel.  It
falls back to `CABIN_BUILD_JOBS` and `[build] jobs` as for [`cabin
build`](environment-variables.md#build-jobs-cabin_build_jobs-and---jobs), and then to
`run-clang-tidy`'s own default, the number of CPUs.

### Excluding paths

```text
cabin tidy --exclude src/generated.cc --exclude vendored/
```

`--exclude` may be repeated.  Each argument is a file or directory path resolved against the current
working directory; a directory entry skips every descendant.  A path that does not exist is an error.

`--exclude` and the ignore rules choose the sources to analyze.  A header that such a source
includes can still get diagnostics: `HeaderFilterRegex` and, from clang-tidy 19 on,
`ExcludeHeaderFilterRegex` in `.clang-tidy` choose which headers do.  **An older clang-tidy ignores
the whole `.clang-tidy` when it contains `ExcludeHeaderFilterRegex`, and `cabin tidy` can then
succeed without running your checks.** Use the key only if every clang-tidy that reads the file, in
CI too, is version 19 or newer.  With `--fix`, any header can change, because the fix for a
diagnostic in a source can edit the headers it includes.

### Including VCS-ignored files

```text
cabin tidy --no-ignore-vcs
```

By default `cabin tidy` skips the files that `.gitignore`, `.ignore` and Git's other excludes hide,
[as `cabin fmt` does](fmt.md#including-vcs-ignored-files).  `--no-ignore-vcs` turns off only those
rules; Cabin's built-in build and cache exclusions still apply.  `cabin tidy` does not read
`.clang-format-ignore`: pass `--exclude` for the sources that one names.

### Workspace selection

`cabin tidy` accepts Cabin's standard workspace selection flags:

| Flag | Behavior |
|---|---|
| `--workspace` | Analyze every workspace member |
| `--package <name>`, `-p <name>` | Analyze the named workspace package; repeat for multiple |
| `--default-members` | Analyze `[workspace.default-members]` |

Without any of these flags, `cabin tidy` analyzes the [workspace
defaults](workspaces.md#default-behavior-with-no-flags).

## Compile database generation

`cabin tidy` updates `compile_commands.json` when the selected packages have targets, at the path
that `cabin build --profile dev` uses (see [`[paths] build-dir`](config.md#paths)).  Each entry
holds its command as an `arguments` array, not as a `command` string.

- It builds nothing, and ordinary sources need no build.  First build each target that uses [C++
  modules](targets.md#c-modules), `import std;` included, or [header
  units](targets.md#header-units).  `cabin build --profile dev --all-targets` builds all enabled
  targets of the selected packages, tests and examples included: pass it the same `--workspace`,
  `-p`, `--default-members`, `--manifest-path` and `--build-dir` flags as `cabin tidy`.
- On macOS, Cabin names the SDK to `clang-tidy` only when the compiler is Apple Clang.  With another
  one, such as LLVM Clang, `clang-tidy` may not find the SDK that the compiler found by itself.  It
  then misses system headers or reports a configuration mismatch for a module file.  Set `SDKROOT`
  to the SDK the compiler uses, which `clang++ -v` shows after `-isysroot` when it compiles a file.
- A source that reads its target's [precompiled header](targets.md#precompiled-headers) gets the
  header itself ahead of it (`-include`, `/FI`), which clang-tidy can read whatever compiler
  precompiled it.  `cabin tidy --no-pch` analyzes each source without it.

To analyze C++ modules, [set `CXX`](toolchains.md#environment-variables) to the same
LLVM Clang release as `clang-tidy` for both `cabin build` and `cabin tidy`. This also
applies when using `clang-cl` on Windows. With `cl.exe`,
Cabin names the target that needs modules and stops before writing the database
because `clang-tidy` cannot read MSVC compiled module interfaces.  It also stops when a target
imports [header units](targets.md#header-units) and the compiler is GCC or MSVC.

Strict checks can also report the library's own sources behind `import std;`. Leave them out in
`.clang-tidy` with `ExcludeHeaderFilterRegex: '/libc\+\+/v1/'`, which [needs clang-tidy
19](#excluding-paths).

## Choosing the tidy driver executable

Cabin runs the `run-clang-tidy` on `PATH`.  Set [`CABIN_TIDY`](environment-variables.md) to use
another one:

```text
CABIN_TIDY=/opt/llvm/bin/run-clang-tidy cabin tidy
```

`CABIN_TIDY` is a path, or a command name to look up on `PATH`.  On Windows, set it to an executable
that starts LLVM's `run-clang-tidy`: that is a Python script, which Windows cannot start by its
name.  If there is no such program, Cabin says so:

```text
error: run-clang-tidy was not found on PATH.
  install `clang-tidy` (LLVM toolchain) and re-run, or set
  `CABIN_TIDY=/path/to/run-clang-tidy` to a specific binary
```

## `.clang-tidy` discovery

`clang-tidy` takes its checks from the nearest `.clang-tidy` file in the directory of the source or
above it.  Commit one to your repository for a project-wide configuration; Cabin does not write one
or pass any checks.  Without one, `clang-tidy` uses its default checks.

## What gets analyzed

`cabin tidy` finds sources by [the same rules as `cabin fmt`](fmt.md#what-gets-formatted), and
analyzes those that a target compiles.  It does not analyze headers on their own, or sources that no
target lists.

It uses the default [features](features.md) and has no flag to change them.  Without a message, it
leaves out each target whose [`required-features`](features.md#feature-gated-targets) are off, with
the sources that only such targets compile.  It fails if that leaves no target, or if the `deps` of
a target it keeps name one that it leaves out.

## Verbosity

`cabin tidy` accepts Cabin's usual verbosity flags:

- `-q` / `--quiet` suppresses Cabin's status output but not what `run-clang-tidy` prints.
- `-v` / `--verbose` also prints the selected packages, the number of files, the path of the
  database and the number of jobs if you set one, and runs `run-clang-tidy` without `-quiet`.
- `-vv` (or `-v -v`) also prints the `run-clang-tidy` command line.

## Dev dependencies

Tests and examples are analyzed too, so the local path packages under `[dev-dependencies]` of the
selected packages are loaded as `cabin test` loads them, whether or not a target uses them.  One
that `cabin test` cannot load, such as one whose directory is missing, fails `cabin tidy` as well.

## Versioned dependencies

`cabin tidy` does not work with dependencies from a registry.  When a package it needs, a local dev
dependency included, has an entry with a version in `[dependencies]`, it fails, even if a
[patch](patch-overrides.md) supplies that package from a local directory.  It ignores entries for
another platform, and optional ones that are not enabled, but a patch must still [meet the
requirement](patch-overrides.md#patch-validation) of an entry for another platform that is not
optional.  The error reads:

```text
error: package `hello` declares versioned registry dependencies; `cabin tidy` does not run
the artifact pipeline, so registry-backed selections are not supported
```

Running `cabin build` or `cabin fetch` first does not help.  A versioned entry in the
`[dev-dependencies]` of a selected package is an error only when a test or example uses it and no
patch supplies it.
