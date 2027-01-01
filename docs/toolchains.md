# Toolchains and conditional build flags

Cabin builds with tools that are installed on your machine: a static-library archiver, and a C
compiler, a C++ compiler or both, as the languages of your sources require.  This page says how
Cabin finds and chooses them, how to build for another platform, which flags it passes, and what is
special on Windows.

## Tool kinds

| Kind  | Manifest key | CLI flag  | Env var | Default fallback list (Unix) | Default fallback list (Windows) |
| ----- | ------------ | --------- | ------- | --------------------- | --------------------- |
| `cc`  | `cc`         | `--cc`    | `CC`    | `cc`, `clang`, `gcc`  | `cl`, `clang`, `gcc`  |
| `cxx` | `cxx`        | `--cxx`   | `CXX`   | `c++`, `clang++`, `g++` | `cl`, `clang++`, `g++` |
| `ar`  | `ar`         | `--ar`    | `AR`    | `ar`                  | `lib`, `llvm-lib`, `llvm-ar`, `ar` |

Cabin looks for the tools of a list in that order, so on Windows it uses MSVC if it finds one (see
[Windows / MSVC](#windows--msvc)).

A compiler chosen for one language above the defaults (CLI, environment, config, or manifest; the
C++ compiler if both are) also leads the slots left to the defaults: each first tries the tool
beside it, with the same directory, target prefix, and version suffix.  Beside
`x86_64-w64-mingw32-g++` the C compiler is `x86_64-w64-mingw32-gcc` and the archiver
`x86_64-w64-mingw32-ar`; beside `clang++-18` they are `clang-18` and `llvm-ar-18`; beside `g++` the
archiver is `ar`; `cl` and `clang-cl` compile both languages and archive with `lib` and `llvm-lib`.
Beside GCC, and beside any compiler with a target prefix, the name of the archiver has no version:
it is `ar` beside `g++-14`.  Without such a tool the fallback list applies, minus `cl`, `lib`, and
`llvm-lib` beside a GCC-style compiler, so a defaulted slot does not mix in MSVC tools.

The C and the C++ compiler are **separate** choices.  The [extension of a
source](targets.md#cc-source-languages) says which one compiles it.

A C-only build needs no C++ compiler.  If you have none and use Cabin 0.18.0, [set `CXX` to the C
compiler](installation.md#runtime-requirements).  A build fails if Cabin finds neither compiler (`no
usable C or C++ compiler found on PATH`), or not the one that a source needs.  A compiler that you
choose, and the archiver, must exist in any case.  The **lead** compiler is the C++ compiler, or the
C compiler when there is no C++ compiler.

There is no option for the linker: the C or the C++ compiler [links each
program](targets.md#cc-source-languages), and Cabin ignores the `LD` environment variable.  To
choose a linker with GCC or Clang, pass the compiler's own flag in `ldflags`, such as
`-fuse-ld=lld`.  With `cl` and `clang-cl`, `ldflags` go to the linker itself.

Compilers take their flags in one of two styles: MSVC's for `cl` and `clang-cl`, or that of GCC and
Clang for all others.  The tools of one build must all be of the same style as the lead compiler
(see [Validation](#validation-against-the-c-backend)).

## System include directories

The include directories of registry packages, and of libraries that build scripts take from
`pkg-config`, are *system* directories for whoever uses them: `-isystem <dir>` with GCC and Clang,
`/external:W0 /external:I <dir>` with MSVC.  Only `/usr/include` and `/usr/local/include` from
`pkg-config` stay a plain `-I`.  Compilers do not warn about code in such headers, so strict
warnings (`-Wall -Wextra -Werror`) in your own code do not fail on them.  Put such flags in
`[profile]`: those in `[profile.<name>]` [reach the sources of dependencies
too](profiles.md#workspace-scope).  Pass `-Wsystem-headers` (GCC/Clang) through `cxxflags` /
`cflags` to see those warnings again.

Your own code keeps plain `-I`: the package's own `include-dirs`, workspace members, `path`
dependencies, and `[patch]`ed packages.  The compiler searches system directories after those and
before its own default ones, so a dependency's header wins over an older copy installed on the
machine.

An edit to a header in a system directory still rebuilds what includes it, except where [Ninja
ignores the header](#paths-ninja-cannot-spell) on Windows.  A `cl` older than 19.29, or a `clang-cl`
older than 13, has no `/external:I`; there Cabin passes `/I`, and warnings from dependencies appear.

### A header that comes first now

A compiler reports the headers it read, but not the directories it searched before it found them. So
Cabin looks, in every command that builds, for headers that have the same relative name in more than
one directory of a compile: those of its `include-dirs`, of its dependencies, and the source's own.
When such a header appears or goes away, Cabin compiles again what searches these directories.  The
same goes for a header directly in one of them that is named like one of the C or C++ standard
library.  `ninja` started by hand does not look.  If it compiled while a header was gone, Cabin can
miss that the header is back.

Cabin does not see every new header that matters to a compile.  For example, it can miss one:

- beside a source that has no include directories, such as a `src/math.h` for `#include "math.h"`;
- in the directory of another header, for a quoted include in that header, unless it is one of the
  directories above;
- with `cl` or `clang-cl`, for a quoted include in a header, because they also look beside the files
  that include this header;
- in a directory that a raw flag names, such as `-I` in `cflags`, or a variable, such as `CPATH`;
- that hides one of the system, such as `/usr/include/zlib.h`, which is not in the standard library;
- with a name that starts with `.` or is not UTF-8, or in a subdirectory with such a name;
- behind a link to a directory if Cabin cannot find its real path, or if this path is not UTF-8;
- in a directory that Cabin may not list;
- in a directory from pkg-config that is given below the sysroot, as in `-I=/include`, or through
  another one that is missing, as in `-I/missing/../include`;
- if something older takes the place of a header that was read, as behind a link that now leads
  elsewhere;
- in a subdirectory of a directory that has a `.cabin-workspace` file, as build directories do;
- for an include whose path has `..` in it, or differs from the path of the file in letter case or
  Unicode form where the file system ignores that, as macOS and, for letter case, Windows do by
  default;
- in place of a link in a [system include directory](#system-include-directories): GCC can report
  the file that the link led to, so Cabin can also miss that the link is gone;
- that a source only asks for with `__has_include`, or a file with `__has_embed`.  Cabin can also
  miss that such a file goes away;
- for an assembly source (`.S`).

After such a change, build in a new directory, or run `cabin clean`, with the `--build-dir` of your
build if it has one.  ccache, as it is set by default, can reuse an old object although a new header
comes first.  With it, do so after adding any header that hides another one, and after adding or
removing a file that a source asks for with `__has_include` or `__has_embed`, and [empty the cache
first](#changes-that-a-build-misses).

### Standard header shadowing

A compiler searches the include directories of dependencies before its own standard headers.  A file
named `stdint.h` or `version` directly inside such a directory is therefore what `#include
<stdint.h>` or `#include <version>` opens, in your sources and inside other standard headers.  On a
file system that ignores letter case, as those of macOS and Windows do by default, an upstream file
named `VERSION` is enough.

So a build refuses a registry package when an include directory of a library that another target
uses, or one that its [build script](build-scripts.md) reports, directly holds a file with the name
of a standard header of C (through C23) or C++ (through C++26).  Letter case is ignored on every
platform.  The error names the package, target, directory, file and header.  Files in subdirectories
(`<foo/string.h>`) are fine, and so are your own packages: workspace members, `path` dependencies
and `[patch]`ed packages are not checked.

The check does not cover the internal headers of a standard library (`__config`, `bits/*`,
`sys/cdefs.h`) or platform headers such as `<unistd.h>`.  It catches accidents and gives no
protection from a malicious dependency, whose code becomes part of the build anyway.

To allow a package that is meant to provide standard headers, such as a polyfill, name it in the
workspace root's [`[standard-header-shadowing]`](manifest.md#standard-header-shadowing) table.

## Precedence

For each tool, the first of these that names one wins:

1. **Command line** - `--cc`, `--cxx`, `--ar`.
2. **Environment variable** - `CC`, `CXX`, `AR`.  An empty value is treated as unset; values are not
   shell-split.
3. **`[toolchain]` config-file layer** - `[toolchain]` in `<root>/.cabin/config.toml` (workspace or
   project) or `~/.config/cabin/config.toml` (user).  See [`config.md`](config.md) for the full
   file-discovery rules.
4. **Matching `[target.'cfg(...)'.toolchain]`** - the first conditional toolchain block, in the
   [order of the conditions](target-dependencies.md#order-of-the-conditions), that sets the tool and
   whose predicate evaluates to `true` for the platform the build is for (the build machine, or the
   `--target` platform).
5. **`[toolchain]`** - the workspace root manifest's general toolchain table.
6. **Built-in defaults** - the tool beside the compiler chosen for the other language, if any (see
   [Tool kinds](#tool-kinds)), then Cabin's documented fallback list.

`cabin metadata` reports where each tool came from, as `toolchain.tools.<kind>.source`.

## CLI surface

```sh
cabin build --cxx clang++
cabin build --cc /opt/llvm/bin/clang --cxx /opt/llvm/bin/clang++
cabin metadata --cxx clang++         # report the toolchain a build *would* pick
```

`--cc` / `--cxx` / `--ar` accept either a bare command name (resolved against `PATH`) or an explicit
filesystem path, relative to the current directory.  They apply to this command only.

`cabin build`, `cabin check`, `cabin run`, `cabin test`, `cabin metadata`, and `cabin explain`
accept the flags, along with `--target`.  The toolchain has no effect on dependency resolution, the
lockfile, or a published archive.

## Building for another platform

`--target <triple>` builds for the platform a target triple names (`aarch64-unknown-linux-gnu`,
`x86_64-apple-macos13`, `x86_64-pc-windows-msvc`) instead of the build machine:

```sh
cabin build --target x86_64-apple-macos13
cabin build --target aarch64-unknown-linux-gnu \
  --cc aarch64-linux-gnu-gcc --cxx aarch64-linux-gnu-g++
```

- **Platform.**  `cfg(...)` conditions evaluate for the triple's `os`, `arch`, `family`, `env`,
  `abi`, and `endian` (see [the evaluation context](target-dependencies.md#evaluation-context));
  `cabin metadata --target <triple>` reports them under `target_platform`.  A triple with an
  operating system Cabin does not recognize, or with characters other than ASCII letters, digits,
  `-`, `_`, and `.`, is a usage error.  `--target` never selects a manifest target.
- **Compilers.**  Clang and Apple Clang build any triple: every compile, assemble, and link command
  passes `--target=<triple>` right after the driver.  GCC, MSVC, and clang-cl build one fixed
  target, which must name the triple's machine (same `arch`, byte order, and `os`, and the same
  `env` when both name one): GCC's `-dumpmachine`, the MSVC banner's architecture.  Select the
  cross compiler with
  `--cc` / `--cxx` (or `CC` / `CXX`); the C and C++ compilers must both be Clang-family or both
  not.  Cabin does not guess: a compiler that it cannot classify fails the build.  A Windows GNU
  triple (`x86_64-w64-mingw32`) builds with MinGW-w64 GCC (see
  [Known limitations](#known-limitations)); a MinGW compiler does not build an MSVC triple, nor
  MSVC a GNU one.  Executables for any Windows triple are named `<name>.exe`.
- **Output.**  The build writes under `<build-dir>/.targets/<triple>/<profile>/`, apart from the
  build machine's `<build-dir>/<profile>/`, so the two builds never share an object, even with a
  profile named like the triple; `cabin clean --target <triple>` cleans that tree.  The triple
  names a directory, so it must be lowercase, must not end with `.`, and its part before the first
  `.` must not be a Windows device name (`nul.x-linux`); any of those would let two triples, or a
  triple and a device, share one on some platform.
- **Running.**  `cabin run --target` and `cabin test --target` run each executable through the
  [`[runner]`](config.md#runner) configured for the triple, such as an emulator:

  ```toml
  [runner]
  aarch64-unknown-linux-gnu = ["qemu-aarch64", "-L", "/usr/aarch64-linux-gnu"]
  ```

  Without one, a triple with the build machine's `os` and `arch` runs as usual, as does x86 on
  Windows x64; for another machine they build, then fail with an error naming what they built:
  Cabin never runs a binary built for another machine on its own.
- **Build dependencies and build scripts.**
  [Build dependencies](dependency-kinds.md#build-dependencies) and
  [build scripts](build-scripts.md) build for
  the build machine under `<build-dir>/.targets/<triple>/<profile>/build-machine/`, with the build machine's
  own toolchain: `HOST_CC`, `HOST_CXX`, and `HOST_AR` in place of `CC`, `CXX`, and `AR`, then the
  manifest's `[toolchain]` tables evaluated for the build machine, then the defaults.  `--cc`,
  `--cxx`, `--ar`, `CC`, `CXX`, `AR`, and config's `[toolchain]` choose the target's tools only.
  These units pass no `--target=`, so each build-machine compiler must already build for the build
  machine. Cabin compares `arch` and `os` with GCC's `-dumpmachine` or the other compilers'
  banners. For targets that share an `arch` across byte orders, such as `powerpc64` and
  `powerpc64le`, it also checks byte order. A cross compiler from an unconditional `[toolchain]`
  table is an error naming `HOST_*`. Both toolchains must take the same command-line
  dialect, so an MSVC or clang-cl build machine
  with a GCC-style target, or the reverse, is an error, and an MSVC or clang-cl build for another
  machine cannot build them at all: both contexts would link against the one `LIB` environment.  `CFLAGS` and the other environment flags
  describe the target and do not reach these units.
- **Sysroots.**  `--sysroot <dir>`, or the [`[sysroot]`](config.md#sysroot) entry for the
  `--target` triple, names the directory holding the target's headers and libraries; `--sysroot`
  wins.  Every GCC and Clang compile, assemble, and link command passes `--sysroot=<dir>`, or
  `-isysroot <dir>` for an Apple triple, right after `--target=`.  MSVC and clang-cl take the
  Windows SDK from `INCLUDE` and `LIB`, so a sysroot with either is an error.  Without a choice,
  an Apple Clang build for macOS or iOS, and the compile database that `cabin tidy` writes for Apple
  Clang, pass the platform's SDK: `SDKROOT` if it is an existing absolute path other than
  `/`, else what `xcrun --sdk <sdk> --show-sdk-path` names
  (`macosx`, `iphoneos`, or `iphonesimulator`).  A sysroot is part of every command line, so
  switching it, or switching Xcode's SDK, rebuilds.  `cabin metadata` reports it under
  `toolchain.sysroot`, with a `source` of `cli`, the config file's source, or `detected`.  Build
  dependencies build with the compilers' own default.  A build script's `pkg-config` line needs a
  [pkg-config for the target](system-dependencies.md#building-for-another-machine).

Without `--target`, a compiler whose `--version` banner names another machine draws a warning,
including when only the byte order differs. `cfg(...)` conditions still evaluate for the build
machine, so pass `--target` to match them to the compiler.

## Environment variables

`CC`, `CXX`, and `AR` each hold one path or command name, without arguments.  An empty value counts
as unset.  Under `--target`, `HOST_CC`, `HOST_CXX`, and `HOST_AR` choose the build machine's tools
for [build dependencies and build scripts](#building-for-another-platform) the same way.

`CFLAGS`, `CXXFLAGS`, and `LDFLAGS` add flags after those of the manifest, and `CPPFLAGS` adds flags
before its `cflags` and `cxxflags`.  See [`environment-variables.md`](environment-variables.md) for
how Cabin splits them and which commands and packages they apply to.

## Manifest syntax

The workspace root manifest may have a `[toolchain]` table, and `[target.'cfg(...)'.toolchain]`
tables for some platforms.  In a member or a path dependency they are an error: `toolchain selection
may only appear in the workspace root manifest`.  In a dependency from a registry they have no
effect.  As with `--cxx`, a relative tool path resolves against the current directory.  Like a
project's `.cabin/config.toml`, the manifest may name a tool by path only when the user [trusts the
project](config.md#trust); a bare name is looked up on `PATH`.

```toml
[toolchain]
cc = "clang"
cxx = "clang++"
ar = "llvm-ar"

[target.'cfg(os = "linux")'.toolchain]
ar = "llvm-ar-18"
```

A [profile](profiles.md) cannot select tools.

## Compiler wrappers

`[build] compiler-wrapper`, for example `ccache`, runs in front of the C and C++ compiler.  See
[Compiler wrappers](compiler-cache.md).

## `[profile]` flags

`[profile]` holds flags for all targets of a package, in addition to each target's own `defines` and
`include-dirs`:

```toml
[profile]
defines = ["MY_LIB_BUILD"]
include-dirs = ["include"]
cflags = ["-Wstrict-prototypes"]
cxxflags = ["-fno-rtti"]
ldflags = ["-Wl,--no-undefined"]

[target.'cfg(os = "linux")'.profile]
defines = ["USE_EPOLL"]

[profile.release]
defines = ["NDEBUG_LITE"]

[target.'cfg(os = "linux")'.profile.release]
ldflags = ["-static"]
```

| Field | Type | Notes |
| --- | --- | --- |
| `defines` | `Array<String>` | `"NAME"` or `"NAME=value"`.  One entry per macro across layers, sorted by name; emitted as `-DNAME[=value]`.  A target's own `defines` entry for the same macro wins.  Applied to both C/C++ compiles. |
| `include-dirs` | `Array<Path>` | Relative paths only.  Absolute or `..`-traversal is rejected.  Duplicates collapse to first-occurrence order.  Emitted as `-I<path>`.  Applied to both C/C++ compiles. |
| `cflags` | `Array<String>` | Passed as written to **C** compiles only. |
| `cxxflags` | `Array<String>` | Passed as written to **C++** compiles only (e.g. `-fno-rtti`). |
| `ldflags` | `Array<String>` | Passed as written to the link command. |
| `link-libs` | `Array<String>` | Validated bare system-library names.  Propagated transitively to final link commands. |
| `frameworks` | `Array<String>` | Validated bare Apple framework names.  Propagated like `link-libs`, emitted as `-framework <name>`; ignored for non-Apple platforms. |
| `weak-frameworks` | `Array<String>` | Like `frameworks`, for those the program can run without; the linker gets `-weak_framework <name>` ([details](profiles.md#weak-frameworks)). |

Cabin ignores the `cflags`, `cxxflags` and `ldflags` that a registry package declares, since a flag
can make a compiler or linker run code from the package.  The other fields work there too.

Fields that are not in the table are an error.  Select a language standard with [`c-standard` and
`cxx-standard`](language-standards.md), not with a flag.  [Build profiles](profiles.md) describes
`[profile.<name>]` and the conditional tables.

### Layer order

The flags of a package come from these places, in this order.  A later one adds to an earlier one or
replaces it, as the next section says:

1. The package's own `[profile]` table.
2. The package's matching `[target.'cfg(...)'.profile]` tables, in the [order of the
   conditions](target-dependencies.md#order-of-the-conditions).
3. For each profile in the selected inheritance chain, starting at the built-in one:
   1. the workspace root's `[profile.<name>]` table;
   2. the package's matching `[target.'cfg(...)'.profile.<name>]` tables, in the same order.
4. For the packages you build, the [environment's flags](environment-variables.md).  Those of
   `CPPFLAGS` come before the `cflags` and `cxxflags` of all layers.

The flag for the language standard and the profile's `-O0`, `-g` and `-DNDEBUG` come before all of
these.  There is no command-line option for a single flag or define.

### Field-level merging

| Field | Merge rule |
| --- | --- |
| `defines` | One entry per macro name, sorted by name.  A later layer's entry replaces an earlier one for the same macro, whatever the spelling (`LEVEL`, `LEVEL=1`). |
| `include-dirs` | Concatenated in layer order, deduplicated keeping the first occurrence.  Order matters for include search. |
| `cflags` | Concatenated in layer order, preserving user-given order within each layer.  No deduplication. |
| `cxxflags` | Same as `cflags`, applied only to C++ compiles. |
| `ldflags` | Same as `cflags`, applied only to link commands. |
| `link-libs` | Concatenated in layer order, deduplicated keeping the first occurrence, then propagated to final link commands in link order ([`link-libs`](profiles.md#link-libs)). |
| `frameworks`, `weak-frameworks` | Same as `link-libs`. |

A package's `include-dirs` in these tables are relative to its own manifest.

### Compiler-conditioned flags

The conditions of `profile` tables can test the compiler that Cabin **detected**, with the `cc` /
`cxx` (family) and `cc_version` / `cxx_version` (SemVer requirement) keys:

```toml
[target.'cfg(all(cxx = "clang", cxx_version = ">=18"))'.profile]
cxxflags = ["-stdlib=libc++"]
```

The family names are those [below](#recognized-compiler-families), and [target
dependencies](target-dependencies.md) describes the keys.  For a build dependency they test [the
build machine's compiler](target-dependencies.md#evaluation-context).  Where a command
[goes on without detecting the compiler](target-dependencies.md#compiler-conditions), the family is
`unknown` and there is no version.

## Compiler / tool capability detection

Cabin runs each tool with `--version` to find out what it is, and refuses a tool that it cannot
drive [before it compiles with it](#validation-against-the-c-backend).  `cabin metadata` shows the
result under `toolchain.detected`.  A tool that does not answer within 60 seconds counts as a
failure.

### Recognized compiler families

These are also the values for `cfg(cc = "...")` and `cfg(cxx = "...")`.

| `kind` | How Cabin recognizes it | Notes |
| --- | --- | --- |
| `clang` | `clang version <semver>` | |
| `apple-clang` | `Apple clang version <semver>`, or `Apple LLVM version <semver>` before Xcode 10 | |
| `clang-cl` | `clang version <semver>` and the program name `clang-cl` or `clang-cl-<suffix>` | takes flags in MSVC's style |
| `gcc` | the banner of `g++` or `gcc`, `(GCC)`, or the `Free Software Foundation` line | |
| `msvc` | `Microsoft (R) C/C++ Optimizing Compiler ...` | takes flags in MSVC's style |
| `unknown` | anything else | `cabin metadata` lists it, but a build that [needs it](#validation-against-the-c-backend) refuses it |

### Recognized archiver families

The output of `--version` decides.  The program name, with or without `.exe`, counts only when the
output fits none of the kinds.

| `kind` | How Cabin recognizes it |
| --- | --- |
| `ar` | the banner `GNU ar` or `GNU Binutils`, or the program name `ar` or `ar-<suffix>`, as for the `ar` of macOS and the BSDs |
| `llvm-ar` | `LLVM version`, or the program name `llvm-ar` or `llvm-ar-<suffix>` |
| `lib` | `Microsoft (R) Library Manager`, or the program name `lib`, `llvm-lib` or `llvm-lib-<suffix>` |
| `unknown` | anything else; a build refuses it |

### Capability set

`toolchain.detected` in `cabin metadata` also lists what each tool can do.  Each entry has
`supported` and a `source`:

- `version`: the kind of tool that Cabin recognized decides it, and the version where it matters.
  The version itself can still be missing;
- `assumed-default`: Cabin assumed the answer: for a version that it cannot read, that the tool can;
  for a tool that it does not recognize, and for `msvc_style_flags` of GCC and Clang, that it
  cannot;
- `unsupported`: the tool that Cabin recognized cannot do it.

| Tool | Entry | Meaning |
| --- | --- | --- |
| compiler | `gcc_style_flags` | takes flags in the style of GCC and Clang |
| compiler | `msvc_style_flags` | takes flags in MSVC's style |
| compiler | `depfile_mmd_mf` | takes `-MD -MF` to write the headers it read to a dependency file; `clang-cl` has other flags for that |
| compiler | `external_include_dirs` | can mark include directories as [system directories](#system-include-directories) |
| archiver | `ar_crs` | is run as `ar crs <lib> <objs>` |
| archiver | `static_library_output` | can write a static library |

### Validation against the C++ backend

Cabin checks the tools before it compiles with them.  When a [build script](build-scripts.md)
generates every source of a target, the script runs before the check for that target.  The build
fails when:

- Cabin does not recognize the lead compiler, the C compiler when the build has a C source, or the
  archiver;
- a compiler is too old for a [language standard](language-standards.md#toolchain-validation) that
  the build needs;
- the tools do not all take the same style of flags, such as `cl` with a GNU `ar`, or `c++` with
  `lib`.

A C compiler that no source needs may be missing if you did not choose one, and may be unknown, too
old or of the other style.  But one that Cabin finds must run, and under `--target` it must [fit the
target and the C++ compiler](#building-for-another-platform).

`cabin metadata` only warns when it cannot detect a tool, and then prints `null` for
`toolchain.detected`.  It still needs the tools to exist: set `CC` or `CXX`, `AR`, or `[toolchain]`
on a machine without the usual names.  Under `--target`, missing tools for the build machine are a
warning too, and the configuration of a package that is only a build dependency then lists none.

### Determinism and network access

To detect the tools, Cabin runs only `<tool> --version`, and GCC's `-dumpmachine` under `--target`.
It compiles nothing for this and does not use the network.

### Probes

When a build that links something with a configured sysroot (`--sysroot` or `[sysroot]`) fails,
Cabin compiles and links a minimal program with each compiler that links, using the flags of one of
its compiles in that build.  If a compiler or the linker rejects that too, a `help:` line names the
sysroot.  A compiler that only links is not tried.

For a target with [`import-std`](targets.md#importing-the-standard-library), Cabin asks the C++
compiler where the modules of its standard library are.  Use headers and module sources of the same
installation: Cabin compares only the macros of `<version>`, so it can miss that a directory in the
search path replaces another header, such as `<vector>`.

## Build configuration fingerprint

`cabin explain build-config <name>` prints a fingerprint of a package's build configuration, a
SHA-256.  `cabin metadata` has it for each [package it lists](metadata-tree-explain.md) that
declares features or a language standard, so not for registry packages.  It covers:

- the enabled features, and what each one enables;
- the [profile](profiles.md): its name, `debug`, `opt-level` and `assertions`;
- the tools as you named them (`clang++`, not the path that Cabin found), and the [compiler
  wrapper](compiler-cache.md) with its version;
- the `--target` triple, and the `--sysroot` or `[sysroot]` value;
- the flags, each list by itself: `defines`, `include-dirs`, `cflags`, `cxxflags`, `ldflags`,
  `link-libs`, `frameworks` and `weak-frameworks`, those of the environment included, and the ones
  of `CPPFLAGS`, which the JSON output has as `extra_compile_args`;
- the [language standards](language-standards.md) of the package and its targets;
- the declared dependencies: name, table, `targets`, `optional` and `ignore-interface-standard`;
- the declarations of every target, except [`links`](manifest.md#links), and those of the
  platform-conditional `sources` and `interface-defines` tables.  Under `--no-pch`, precompiled
  headers do not count.

A package that only [build dependencies](target-dependencies.md#evaluation-context) reach is built
for the build machine: its fingerprint has no sysroot, and under `--target` no triple and no flags
of the environment.

### Inputs that are *not* part of the fingerprint

- Paths of config files, the cache directory, and the path at which Cabin found a tool on `PATH`,
  since these differ between machines that build the same way.
- The version of a compiler or the archiver, and the versions of dependencies that the resolution
  selected.
- An Apple SDK that Cabin found by itself.  `cabin metadata` reports it as `toolchain.sysroot`, and
  another SDK still rebuilds.
- `links`, which only decides whether two packages can be in one build, and `LD`, which Cabin
  ignores.

### Direct `ninja` invocation

You can run `ninja -C <build-dir>/<profile>` yourself, as some editors do, or `ninja -C
<build-dir>/.targets/<triple>/<profile>` for a build with `--target`.  It rebuilds what depends on
an edited source, on a header that [Cabin can track](#paths-ninja-cannot-spell), or on a [file that
a flag names](profiles.md#files-that-flags-name).  It does not see changes to `cabin.toml`, the
configuration, the environment, the tools, or a [build script](build-scripts.md) and the files it
reads: repeat your `cabin build` command after those.  With MSVC, run `ninja` in a Developer Command
Prompt with `VSLANG=1033` set, as Cabin does for the Ninja that it starts.  Without `VSLANG`, an
MSVC in another language than English makes Ninja miss changed headers.  With `-save-temps`, you may
need [`-j1`](environment-variables.md#the-compiler-flag--save-temps).  With [C++
modules](targets.md#c-modules), use `cabin build` after a `cabin check` or a build of a part of the
project: `ninja` alone can then miss a changed header, or stop with a failed `Assertion`.

Do not run `ninja` and a `cabin` command in the same build directory at the same time.  [Cabin's
locks](profiles.md#concurrent-commands) do not cover `ninja`, and later builds can keep an old
result.  If the two overlapped, wait until both have ended.  Then:

1. If your compiles go through a compiler cache, [empty it](#changes-that-a-build-misses).  A wrong
   object from the overlap can be in the cache, and a build without the cache leaves it there.
2. Repeat your `cabin build` command with a new `--build-dir`, or first run `cabin clean` with the
   same manifest and build directory as your build.

`cabin build` rebuilds everything when a compiler or the archiver reports another version, even at
the same path, or when one of these variables changes: `INCLUDE`, `EXTERNAL_INCLUDE`, `LIB`, `CL`,
`_CL_`, `LINK` or `_LINK_`, which MSVC's tools read, or `CPATH`, `C_INCLUDE_PATH`,
`CPLUS_INCLUDE_PATH`, `OBJC_INCLUDE_PATH`, `LIBRARY_PATH`, `SDKROOT` or `MACOSX_DEPLOYMENT_TARGET`,
which GCC or Clang read.  It does not notice other variables that a tool reads, such as
`SOURCE_DATE_EPOCH`.

### Changes that a build misses

Ninja compares commands and the times of files, so a build can keep an old result after you:

- put a file that is older than the last build in the place of a source or a header, as with `mv
  main.c.orig main.c`, or with a symbolic link that now leads to one;
- install another linker or assembler, or a compiler that reports the same version as before, or
  edit a script that you use as the compiler or as a [compiler wrapper](#compiler-wrappers);
- edit a file that only the assembler reads ([Assembly sources](targets.md#assembly-sources));
- change the flags, sources or dependencies of a target, have a build of it stopped, for example by
  `kill` or a power failure, and undo the change.

After such a change, build with a new `--build-dir`, or run `cabin clean`, with the `--build-dir` of
your build if it has one.

With [C++ modules](targets.md#c-modules), a stopped `cabin check` or `cabin build` can also make the
other command fail with Ninja's `no build statement exists for` or `not mentioned in its dyndep
file`.  Repeat the stopped command, or run `cabin clean`.

If a source that you have to compile again goes through a compiler cache, the cache can give back
its old object, in this build and in later ones.  Empty the cache first, or build without it until
its old objects are gone.  For ccache, `ccache --clear` empties the local storage, for all your
projects, but no remote storage, and `CCACHE_DISABLE=1` turns ccache off.

Other sections name more changes: [a header that comes first now](#a-header-that-comes-first-now),
[paths Ninja cannot spell](#paths-ninja-cannot-spell), and [files that flags
name](profiles.md#files-that-flags-name).

### Paths Ninja cannot spell

Ninja cannot handle every character in a path.  Two kinds of paths fail the build:

- a path with a newline, carriage return or NUL;
- in a build of [C++ modules](targets.md#c-modules), a `|` in the path of the build directory or of
  a source below the package.  With GCC, a `?` there fails too, and both paths must be ASCII for a
  module interface, as must the names of modules and the headers that a scanned source includes.

Other paths build, except some in a build with [header units](targets.md#header-units) or a [shared
library](targets.md#finding-a-shared-library-at-run-time).  But Cabin can compile a source again on
every build because it cannot track one of its headers for Ninja:

- with GCC and Clang, a header with one of ``; | * < > ^ ` ' " & ?``, a tab or a control character
  in its name or in its path below an include directory, or one whose path ends in a colon.  In the
  directories that Cabin passes to the compiler, these characters alone do no harm, but
  `include-dirs` in a manifest cannot hold a tab or a control character;
- when such a character is in another path of the compile command, as that of the source, the
  object, the compiler, or a directory or file that a flag names, also a header whose path contains
  `program files` or `microsoft visual studio`, in any letter case, as the headers of Visual Studio
  and the Windows SDK normally do, or on Windows one whose path is longer than 260 bytes;
- on Unix, a path with `..` after a symbolic link that leads elsewhere;
- a GCC or Clang compile for which a compiler wrapper wrote no dependency file, or an empty one;
- a command whose output path contains a tab.

Cabin can also miss a change:

- With `cl`, and with `clang-cl` behind a compiler wrapper or with one of the characters above in
  such a path of its command, Ninja ignores headers whose path contains `program files` or
  `microsoft visual studio`, where the headers of Visual Studio and the Windows SDK are by default.
  After you edit one, run `cabin clean`, with the `--build-dir` of your build if it has one, because
  a build then compiles only some of what includes it, or nothing.  With `clang-cl`, a scan of a
  [C++ module](targets.md#c-modules) and a system [header unit](targets.md#header-units) miss no
  such edit: with one of those characters they run again on every build instead, and so do the
  sources that import the unit.  A new version of a compiler or of the archiver, or another
  `INCLUDE` or `LIB`, as for another Windows SDK, rebuilds everything; a prompt that is already open
  keeps its `INCLUDE` and `LIB` when you install one.  Only the part of the path below the directory
  that it shares with the build directory counts, so a workspace inside `Program Files` works with
  the default build directory.  If you set `--build-dir` or `CABIN_BUILD_DIR` there, neither that
  path nor, when it is relative, the working directory may use an 8.3 short name (`PROGRA~1`).
- It does not track the files that a MASM source includes ([Assembly
  sources](targets.md#assembly-sources)).
- On Linux and macOS, Clang writes a `\` in a path as `/`.  Do not use backslashes in file names.
- When every build compiles a source of a target with [C++ modules](targets.md#c-modules) again, for
  one of the reasons above, Ninja can miss that you edited a header of the target, or stop in each
  build with a failed `Assertion`.  Run `cabin clean`, and rename the file or directory that is
  the reason.
- Run `cabin clean`, with the same `--build-dir`, when an earlier build tracked the wrong header,
  and after you remove a directory, or redirect a symbolic link, that an include path with `..` goes
  through.

On Windows, keep the path of the build directory short: Ninja fails for some headers whose path is
longer than 260 characters, and for some compiles when the path of the
[profile's directory](profiles.md#build-directories) has 233 characters or more.

Do not create a file named `cabin-untracked-dependency` in a profile's directory.  Cabin relies on
its absence.

### Long command lines

Cabin puts the arguments of a long archive or link command in a response file beside the output (`ar
@libfoo.a+.rsp`, `cl @app.exe+.rsp`), when it is longer than 24 KiB on Windows or 120 KiB on Linux,
where the system limits a command to 32,767 characters and 128 KiB.  On Windows it does the same for
compiles with `cl.exe`, and with `clang-cl` for the sources that it [scans for C++
modules](targets.md#c-modules), whether they are modules or only import them.

These still have a limit:

- MSVC's tools reject a line of 128 KiB or more in a response file (LNK1170).  Cabin writes one
  input on each line, but has to write all of them on one line when a path contains a Unicode space,
  such as U+3000.
- On Windows, compiles behind a compiler wrapper, other compiles with `clang-cl`, those with other
  compilers, and any compile whose flags already name an `@file` stay on the command line.
- On Windows, an `llvm-ar` older than LLVM 11 whose version Cabin cannot read rejects the option
  `--rsp-quoting=windows`, which Cabin passes with the response file.
- On Linux, compiles always stay on the command line.  One that is too long fails with `Argument
  list too long`.
- Elsewhere, as on macOS, only the system's own limit applies.

## Package + index metadata

A published package keeps the `[toolchain]` and `[profile]` tables of its manifest, and the package
metadata and the index hold them too.  **What you choose in the environment or on the command line
is never published.**  The resolver ignores these tables.

Leave the `[toolchain]` tables, `[profile.<name>]` and `[build] compiler-wrapper` out of a package
that you publish: they are for the package or workspace at the root of a build, and `cabin install`
refuses a package from a registry that has them.  Your [config files](config.md#toolchain) can hold
a toolchain and a wrapper for your own builds.

## Windows / MSVC

On Windows, Cabin builds with MSVC by default.  Its CI builds, runs and tests packages with MSVC of
Visual Studio 2022 and 2026, and with MinGW-w64 GCC.

### What works

- **MSVC without setup.**  Cabin [finds](#toolchain-discovery) an installed Visual Studio or its
  Build Tools by itself.
- **All commands.**  Executables are `.exe` files.  Static libraries are `<name>.lib` and objects
  `.obj` with MSVC, and `lib<name>.a` and `.o` with MinGW-w64.
- **Sources.**  The [file extension](targets.md#cc-source-languages) decides the language, as
  elsewhere.  `ml64.exe` beside `cl.exe` assembles `.asm` sources.  Objective-C and Objective-C++
  sources are an error with `cl` and `clang-cl`.
- **`clang-cl`.**  Select it with `CXX=clang-cl AR=lib`.  It takes flags in the style of `cl`, but
  not [C++23](language-standards.md#toolchain-validation), and reports errors as Clang does.  [C++
  modules](targets.md#c-modules) need the `clang-scan-deps` of the same LLVM release.

Cabin passes these flags to `cl`, and all but `/Zc:__cplusplus` to `clang-cl`, in addition to those
of the profile and the manifest:

| Flag | Effect |
| --- | --- |
| `/utf-8` | Sources and strings are UTF-8, as with GCC and Clang.  Without it, `cl` uses the code page of the machine, and headers such as {fmt}'s fail. |
| `/bigobj` | An object file can hold more than 65,279 sections (error C1128).  Pass it yourself when another build system compiles the same headers. |
| `/EHsc` | C++ exceptions work as the standard says. |
| `/Zc:__cplusplus` | `__cplusplus` names the selected standard instead of `199711L`.  `cl` has it from version 19.14 (Visual Studio 2017 15.7) on.  To keep the old value in your own package, add `/Zc:__cplusplus-` to its [`cxxflags`](#profile-flags). |
| `/MD` | Only in a build with a [shared library or a plugin](targets.md#windows-c-runtime). |
| `/SUBSYSTEM:CONSOLE` | Programs are console programs.  For a `WinMain` program, pass `/SUBSYSTEM:WINDOWS` in `ldflags`.  That applies to every program of the package; see [Flags for one target](profiles.md#flags-for-one-target) to set it for one. |

A path or flag that is not ASCII needs Ninja 1.11 or newer and Windows 10 version 1903 or newer.
Cabin stops when `build.ninja` contains one and Ninja would read it in another encoding than UTF-8.
It does not check the paths of headers that only the compiler reports.

`cl` must be new enough for each [language standard](language-standards.md#toolchain-validation)
that the build uses (19.11 is in Visual Studio 2017 15.3, 19.28 in 2019 16.8, 19.29 in 2019 16.11,
and 19.52 in 2026 18.12), and version 19.30 (Visual Studio 2022 17.0) for [`fp-contract =
"off"`](targets.md#floating-point-contraction).  Cabin refuses an older one before it compiles with
it.

### Toolchain discovery

To use MSVC, Cabin needs an installed Visual Studio or its Build Tools, but no Developer Command
Prompt: it finds `cl`, `lib` and `link`, and sets `INCLUDE`, `LIB` and `PATH` for the build.

If `INCLUDE` and `LIB` are already set, as in a Developer Command Prompt or after `vcvarsall.bat` or
the [`ilammy/msvc-dev-cmd`](https://github.com/ilammy/msvc-dev-cmd) GitHub Action, Cabin uses that
environment as it is.  Do this to select a certain toolset: a path to its `cl` in `--cxx` alone does
not set them.

### Known limitations

- **MinGW-w64 GCC is the only tested toolchain in the style of GCC and Clang.**  Pass `--target
  x86_64-w64-mingw32` with it, as in `cabin run --target x86_64-w64-mingw32 --cxx g++`.  Without
  `--target`, `cfg(env = ...)` is `msvc` on Windows whatever the compiler.  With it, conditions
  match MinGW, and build dependencies and build scripts need [tools for the build
  machine](#building-for-another-platform) in the same style, as with `HOST_CXX=g++`, because the
  default there is `cl` if Cabin finds it.  Clang for MinGW, MSYS2 environments other than UCRT64,
  and `pkg-config` under MinGW are untested.
- **Batch-file tools are rejected.** A C compiler, C++ compiler, archiver, or compiler wrapper that
  resolves to a `.bat` or `.cmd` file (such as a `zig-cc.cmd` shim) is an error, because `cmd.exe`
  could run commands that are hidden in an argument.  Use an executable (`.exe`) instead.
- **A registry package needs ASCII names for a GCC-style toolchain on Windows.** The GNU tools read
  their command line in the system code page, for which Windows can replace a character by another
  one.  Cabin therefore refuses to build a target of a registry package if its table or the
  package's `[profile]` has text that is not ASCII.  Build it for an MSVC target with `cl` or
  `clang-cl` instead.  A local package is not checked, so keep its names, and those of the
  directories it is in, to characters of the system code page.  For an archive or link command that
  needs a [response file](#long-command-lines) they have to be ASCII.
- **A long link with `clang-cl` cannot have every character.** `clang-cl` writes some characters
  wrongly for the linker when the command is long.  Cabin therefore refuses a link by `clang-cl`
  whose command has more than 24,576 characters if one of them has a byte `0A` in UTF-16, such as
  U+4E0A, U+300A, or U+200A.  Compile and link with `cl` instead, or rename the file or directory.
- **pkg-config is not asked under MSVC.** A build script's `pkg-config` line is an error in a build
  with `cl` or `clang-cl`, whose tools do not take the flags that pkg-config reports.  A package
  supplies a [system library](system-dependencies.md#writing-a-package-for-a-system-library) there
  by reporting the library's files.

## Deferred / out of scope

Cabin has none of these:

- checks of the compiler that a manifest declares, such as those behind a generated configuration
  header;
- a search for sysroots other than Apple's SDKs, and a sysroot for the build machine;
- its own output format for compiler diagnostics, such as SARIF or JSON;
- a `[toolchain]` for one package, or command-line options for single compile or link flags;
- a setting for the linker (see [Tool kinds](#tool-kinds)).
