# System dependencies

A system dependency is a library that is already installed on the machine, for example by its
package manager.  Cabin does not install it.  A build uses one through a package whose [build
script](build-scripts.md#supplying-a-library) finds the library, with `pkg-config` or in a directory
that you name, and reports it to Cabin.

Cabin 0.18.0 has no build scripts.  With that release, set the
[`system` key](#the-removed-system-key) on a dependency entry instead, as [its
documentation](https://github.com/cabinpkg/cabin/blob/0.18.0/docs/system-dependencies.md) describes.

## Using a system library

Depend on a package that supplies the library, as on any other package, and name its target in
`deps`.

- A package that offers both the system's copy and its own sources chooses between them by a
  [feature](features.md) it documents; see
  [A package for a system library](build-scripts.md#a-package-for-a-system-library).
- The library is looked for only by a build that needs the build script of the package that supplies
  it, whether the script runs or Cabin reuses its result; see
  [which build scripts run](build-scripts.md#which-build-scripts-run).
  A package under `[dev-dependencies]` is needed only by a command that builds tests or examples,
  and one under `[target.'cfg(...)'.dependencies]` only on the platforms its condition matches; see
  [dependency kinds](dependency-kinds.md) and [target dependencies](target-dependencies.md).
- A library that is missing, or is older than the package's script accepts, fails the build.
  Cabin never leaves it out of the build, and builds no other copy in its place.

## Writing a package for a system library

When no package supplies the library, write one.  It needs no source of its own, only a `library`
target for dependents to name and a build script that says where the library is:

```toml
# zlib-sys/cabin.toml
[package]
name = "zlib-sys"
version = "0.1.0"
interface-c-standard = "c89"
interface-cxx-standard = "c++98"

[target.z]
type = "library"
sources = []
links = "z"
```

```c
/* zlib-sys/build.c */
#include <stdio.h>
#include <stdlib.h>

int main(void) {
    FILE *file = fopen(getenv("CABIN_RESULT_FILE"), "w");
    if (!file) return 1;
    fputs("external z\npkg-config z zlib >=1.2\n", file);
    return fclose(file) != 0;
}
```

A package that needs zlib depends on it:

```toml
# app/cabin.toml
[dependencies]
zlib-sys = { path = "../zlib-sys" }

[target.app]
type = "executable"
sources = ["src/main.c"]
deps = ["zlib-sys"]
```

- `external z` says Cabin builds nothing for the target, and the `pkg-config` line names the module
  whose flags stand for it and the version it has to have.
  [Supplying a library](build-scripts.md#supplying-a-library) lists everything a script may report.
- A library with no listed source declares the [interface standards](language-standards.md) its
  headers need, so that Cabin can check them against the C and C++ dependents.
- [`links`](manifest.md#links) claims the native library.  Only one package can claim `"z"` for the
  program.  Its build tools can use a different package claiming `"z"`.
- The package that supplies the library can be a workspace member, a `path` dependency, or a
  published package.
- pkg-config's flags are a GNU toolchain's, so a `pkg-config` line is refused in a build with an
  MSVC toolchain.  A script that supports one reports `include-dir` and `link-file` lines for a
  directory it is given through a `CABIN_SDK_*` variable, as the `build-script-sdk` example does.

## What Cabin asks pkg-config

For each `pkg-config` line that a build script reported and that Cabin
[accepts](build-scripts.md#supplying-a-library), it invokes `pkg-config` to:

1. verify the module is present at an accepted version (`pkg-config --exists 'name op version'`),
2. retrieve compile-time flags (`pkg-config --cflags name`),
3. retrieve link-time flags (`pkg-config --libs name`).

What depends on the library compiles and links with those flags:

- Include directories from `--cflags` reach the compile commands as `-isystem <dir>`, so the
  compiler does not warn about the library's headers (see [System include
  directories](toolchains.md#system-include-directories)).  `/usr/include` and `/usr/local/include`
  stay a plain `-I`, which the compiler ignores for directories it already searches.
- Every other `--cflags` token is passed to those compile commands as written, and every `--libs`
  token to the link, in the order `pkg-config` emitted them.
- In a target with both C and C++ sources, the `--cflags` of a library reach only the sources that
  [see the library](manifest.md#edge-visibility).

Cabin asks on every command that [runs build scripts](build-scripts.md#which-commands-run-build-scripts),
whether or not the script itself runs again, so a module that is gone or answers other flags is
seen at once.  `cabin metadata`, `cabin tree`, and `cabin explain` run no build script and ask
nothing.  [`cabin tidy`](tidy.md) runs no build script either: it analyzes what depends on a
system library without pkg-config's flags, so the library's headers are found only where the
compiler looks by itself.

## Version requirements

Write the requirement of a `pkg-config` line like any version requirement in Cabin.  Cabin converts
it to comparisons for `pkg-config`, which compares the versions:

| Cabin requirement | pkg-config form                |
|-------------------|--------------------------------|
| `^1.2`            | `>= 1.2`, `< 2`                |
| `~1.2.3`          | `>= 1.2.3`, `< 1.3`            |
| `>=1.2 <2`        | `>= 1.2`, `< 2`                |
| `=1.0.0`          | `= 1.0.0`                      |
| `=1.2`            | `>= 1.2`, `< 1.3`              |
| `>1.2`            | `>= 1.3`                       |
| `<=1.2`           | `< 1.3`                        |

A partial version names its whole series, as in SemVer: `=1.2` accepts `1.2.12`, and `>1.2` does
not.  Cabin reads an installed version with fewer segments as zero-padded (`1.2` is `1.2.0`).  For
that, it drops trailing zeros from `>=` and `<` bounds, because `pkg-config` sorts `1.2` below
`1.2.0`: `>=1.2.0` becomes `>= 1.2`.  An exact `=1.2.0` stays as it is, and an installed `1.2` does
not satisfy it.  A pre-release in a requirement is compared as written, because `pkg-config` does
not order pre-releases as SemVer does.

Requirements that do not parse as SemVer are forwarded to `pkg-config` as one or more explicit
`operator version` pairs, with the module name repeated before each pair (`>= 1.0.1f < 3.0.0z`
becomes `name >= 1.0.1f name < 3.0.0z`).  The operator is `=`, `!=`, `<`, `<=`, `>` or `>=`, with a
space after it (`>=1.0.1f` is an error), and the version starts with an ASCII letter or digit, and
contains only those and `.`, `_`, `+`, `-`, and `~`.  Anything else is an error, such as a version
without an operator (`vendor-special`).

## Building for another machine

pkg-config reports the build machine's libraries, so a `--target` build for another machine that
asks it fails unless `PKG_CONFIG_LIBDIR` points pkg-config into the target sysroot (usually
together with `PKG_CONFIG_SYSROOT_DIR`) or `CABIN_PKG_CONFIG` names a pkg-config for the target,
such as `aarch64-linux-gnu-pkg-config`.  A triple naming another `env` counts as another machine,
and Cabin assumes `gnu` for every Linux build machine: on a musl host, an explicit
`--target x86_64-unknown-linux-musl` needs `CABIN_PKG_CONFIG=pkg-config`.

## Executable resolution

Cabin runs the `pkg-config` on `PATH`.  Set `CABIN_PKG_CONFIG` to use another path or command name:

```sh
CABIN_PKG_CONFIG=/opt/pkgconf/bin/pkg-config cabin build
```

Only builds that use a `pkg-config` line of a build script need it, also when Cabin reuses the
script's saved report.

## Pkg-config environment

`PKG_CONFIG_PATH`, `PKG_CONFIG_LIBDIR`, and `PKG_CONFIG_SYSROOT_DIR` work as usual, for example to
add a directory with `.pc` files.

## Diagnostics

| Code                                            | When                                                                |
|-------------------------------------------------|---------------------------------------------------------------------|
| `cabin::system_deps::executable_not_found`      | Cabin tried to spawn pkg-config but the binary was missing.         |
| `cabin::system_deps::package_not_found`         | `pkg-config --exists` finds no such module, or refuses it for a reason other than its version, for example because something the module requires is missing or too old. |
| `cabin::system_deps::version_mismatch`          | The installed version does not satisfy the requirement.             |
| `cabin::system_deps::invalid_version_requirement` | The requirement string could not be interpreted.                  |
| `cabin::system_deps::pkg_config_failed`         | `pkg-config` exited non-zero for `--cflags` / `--libs`.             |
| `cabin::system_deps::invocation_failed`         | A `pkg-config` invocation failed for a reason other than not-found. |
| `cabin::system_deps::malformed_output`          | `pkg-config` produced output Cabin could not split into argv tokens. |

## The removed `system` key

Cabin 0.18.0 reads `system = true` on a dependency entry, and asks pkg-config for a module of the
entry's name:

```toml
[dependencies]
zlib = { version = ">=1.2", system = true }
```

Current Cabin does not.  A dependency entry that sets `system`, to either value, is an error
(`cabin::manifest::system_dependency_removed`): if Cabin ignored `system = true`, the entry would
name a package of the registry.  Delete the key if it is `false`.  If it is `true`, replace the
entry with a dependency on a package that supplies the library, such as the `zlib-sys` package
[above](#writing-a-package-for-a-system-library), and add that package to the `deps` of the targets
that use the library.  That differs from the key:

- The module name and the version requirement move from the entry into the supplying package's
  build script.  A dependent no longer states a requirement on the system's copy.
- The library reaches the targets that list the package in `deps`, and their dependents by the
  ordinary [visibility rules](manifest.md#edge-visibility).  The key gave the flags to every target
  of the declaring package, and only when that package was one the command selected: a dependency's
  own `system = true` entries were never applied.
- A supplying package that comes from a registry is resolved, fetched, and recorded in
  `cabin.lock` like any other.  The system's copy is still not recorded.
- `cabin metadata` no longer has `system_dependencies` in a package, and neither it nor
  `cabin explain` asks pkg-config.  `cabin tidy` no longer adds pkg-config's flags.
- `cabin -v` no longer prints a line for each module.
- A build with an MSVC toolchain can now take a system library, from a package whose script
  reports the library's files.
- The build flags that `cabin metadata` and `cabin explain build-config` print for a package no
  longer have a `system_include_dirs` list.

A package's metadata no longer has a `system-dependencies` field.  A version published earlier with
one stays in the registry unchanged, but nothing now supplies the modules that it lists.  Where
the registry's index carries the field, as the hosted registry's does, resolving to such a version
is an error that names it and those modules; require a version published without them.  A file
registry's index never carried the field, so there the version is refused when its own manifest is
read, by the error above.

## The removed `[system-provided]` table

Cabin 0.18.0 reads a `[system-provided]` table, in the workspace root manifest and in config files,
that takes a registry package from a pkg-config module.  Current Cabin does not, and a manifest or
config file that has the table is an error.  Remove the table.

A package now offers the system's copy of its library itself, as
[A package for a system library](build-scripts.md#a-package-for-a-system-library) describes, and a
build asks for it the way that package documents, usually by a [feature](features.md).  That
differs from the table:

- Only a package written to offer the system's copy has one to offer.  A build can no longer name
  a pkg-config module to stand in for a package of its choosing, and a feature or a wrapper package
  does not do that for a package that was not written for it.  [`[patch]`](patch-overrides.md)
  still replaces a package with a copy of it that you keep, a whole package with its own manifest;
  it is not a table of system libraries.
- The package is fetched either way, since the build script that finds the system's copy is part
  of it.  The table skipped the fetch.
- The package's script names the pkg-config module and the version it accepts.  The table checked
  the module against the versions the dependents asked of the package.
- The choice is a feature, made in a manifest or with `--features`, not an entry of a config file.

## What Cabin does not do

Cabin does not install system packages: use your package manager (`apt`, `dnf`, `brew`, `pacman`,
...) for that.  It has no integration with vcpkg or Conan, but can use a library that they
installed, through its `.pc` file (see [Pkg-config environment](#pkg-config-environment)) or its
directory.
