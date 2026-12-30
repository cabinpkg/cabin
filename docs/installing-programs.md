# Installing programs and libraries with `cabin install`

`cabin install` builds a package's `executable` targets and copies them into a directory you run
programs from.  With `--lib` it installs a library with its headers, for builds that do not use
Cabin.  `cabin uninstall` removes them again.

It is for programs you use yourself.  A package that needs a program to build - a code generator,
say - declares it under `[build-dependencies]` and is built with exactly that one, whatever is
installed (see [`build-scripts.md`](build-scripts.md)).

## Usage

```text
cabin install <PACKAGE>[@<REQ>] [--bin <NAME>]... [--lib <NAME>]... [--root <DIR>] [OPTIONS]
cabin install --path <DIR> [--bin <NAME>]... [--lib <NAME>]... [--root <DIR>] [OPTIONS]
cabin install --list [--root <DIR>]
cabin uninstall <PACKAGE> [--bin <NAME>]... [--root <DIR>]
```

`<PACKAGE>` names a package in the registry your [configuration](config.md#registry) names.
`cabin install acme/tool` installs the newest version, and `cabin install acme/tool@1.2` the newest
one that [version requirement](manifest.md#version-requirement-syntax) allows, read as a manifest
reads it: `acme/tool@=1.2.0` installs that version only.  A yanked version is never installed, and
a pre-release only when the requirement names one.  The package and its dependencies are fetched
and built as a project that depends on them builds them: each archive is checked against the
checksum its index entry records, and a package's [build script](build-scripts.md) runs when its
index entry declares one.

`--path` names the directory that holds the package's `cabin.toml`.  A member of a
[workspace](workspaces.md) is built as its workspace builds it: with what it inherits from the
workspace root, and the root's `[patch]` and `[profile]` tables.

## What is installed, and where

Every `executable` target of the package that its enabled features allow is installed, or only
those named with `--bin`, which can be repeated.  A library is installed for other builds to use
only when `--lib` names it (see [Installing a library](#installing-a-library)); a `shared-library`
target that an installed program loads is [copied with it](#how-the-package-is-built).  A `test`
or `example` target is never installed.
Without `--lib`, a package without an `executable` target is an error.

Executables go into `<root>/bin`.  The root is `--root <DIR>`, or `.cabin` in your home directory:
`~/.cabin/bin`, or `%USERPROFILE%\.cabin\bin` on Windows.  Cabin does not edit `PATH` or a shell
profile.  When an installed executable's directory is not on `PATH`, it warns and says what to
add: the line for the startup file of your login shell (`SHELL`) when that is zsh, bash, or fish,
and on Windows the entry for your user `Path` variable.

Cabin keeps its record of what it installed in `<root>/.cabin-install/`.  The directory is Cabin's
own: its files are not an interface.

## Installing a library

These examples use Cabin built from [`main`](installation.md).  The 0.18.0 release does not
include `cabin install`.

`--lib <NAME>` installs a `library`, `shared-library`, or `header-only` target of the package for a
build that does not use Cabin, and can be repeated.  With `--lib` and no `--bin`, no executable is installed.

```text
$ cabin install --path . --lib greet --root /opt/greet
$ cc main.c -I/opt/greet/include /opt/greet/lib/libgreet.a
```

- `<root>/lib` gets the library's archive and the archive of every library it depends on, in the
  package and in its dependencies: a static library does not hold the libraries it uses, so a
  link with it names them all, the library first.  A
  [`shared-library` target](targets.md#shared-libraries) is one file there, with every shared
  library of the build it loads and without the static libraries it has linked into itself, apart
  from those it declares `public`, which a link with it names too.  On Windows the DLLs go to
  `<root>/bin` and their import libraries to `<root>/lib`.
- `<root>/include` gets the headers a target that depends on the library compiles with: the files
  under the library's `include-dirs` and under those of the dependencies it declares
  [`public`](manifest.md#target-dependencies), each at the path an `#include` names it by.  A
  file there is a header when its extension is `.h`, `.hh`, `.hpp`, `.hxx`, `.h++`, `.H`, `.inc`,
  `.inl`, `.ipp`, `.tcc`, `.tpp`, or `.def`, or when it has no extension and is not beside a
  `cabin.toml`, where a `README` or `LICENSE` is: an include directory that is the package's root
  holds more than headers.  Nothing is taken from a directory whose name starts with `.` or from a
  Cabin build directory.

Two different files that would be installed at one path stop the command, as does an include
directory that is a link, or holds a link to a directory or to a header: such a link may lead out
of the package, so it is not followed.  All the libraries of one command go into one `lib` and one
`include`, so two of them cannot have archives of one name or different headers at one path;
neither can a later `cabin install` into the same root without `--force`, such as of another
library that uses the same dependency. Cabin also refuses to install a library if it or a
library it links is supplied by a [build script](build-scripts.md).

### Using installed C++ modules

For a library with [named modules](targets.md#c-modules), run the same `cabin install --lib`
command. Cabin installs the public interface sources under `<root>/lib/cabin/modules`, including
interface partitions, sources generated by a build script and interfaces passed on through
`public` dependencies. A `header-only` target can pass on a module too. The producer's binary
module interfaces (BMIs) stay in its build directory. Each consumer builds BMIs for its own
configuration and links the installed library for the definitions.

For example, if the `greet` target in package `acme/greet` exports a module named `hello`, put
`import hello;` in `main.cc` and use the [CMake project below](#finding-the-library-from-cmake-and-pkg-config)
with `cmake_minimum_required(VERSION 3.28)`. Select the same compiler family that built the
library and use Ninja 1.11 or newer.

```text
$ CXX=g++-14 cmake -S . -B build -G Ninja -DCMAKE_PREFIX_PATH=/opt/greet
$ cmake --build build --parallel
```

Use GCC 14 or newer, LLVM Clang 16 or newer with its matching `clang-scan-deps`, or MSVC
`cl.exe` 19.34 or newer. With CMake 4.4 or newer, `clang-cl` 19.1 or newer with its matching
`clang-scan-deps` works too. On Windows, build in a developer shell, and before `find_package`
set `CMAKE_MSVC_RUNTIME_LIBRARY` to
[the C runtime of the library](#finding-the-library-from-cmake-and-pkg-config).
[CMake's module scanning](https://cmake.org/cmake/help/latest/manual/cmake-cxxmodules.7.html)
must be enabled. The `Ninja Multi-Config` generator also works. Debug and Release build
separate BMIs from the same sources. These tool requirements apply when any target in
the installed CMake package exports a module. All configurations link the same installed library.

Your own CMake library can import an installed module in the interfaces it exports, and be
installed with `install(EXPORT)`. A project that uses such a library through
`Ninja Multi-Config` needs CMake 4.4.1 or newer. Older versions find the library's imports only
for the first configuration in `CMAKE_CONFIGURATION_TYPES`, `Debug` by default, and the others
fail with a missing module. With an older version, use the `Ninja` generator, or put the one
configuration you build at the front of that list.

If you install a module provider and a target that forwards it in one command, you can link
both CMake targets. They share one copy of the library on the link line.

Cabin records the minimum C++ standard and restores each interface's definitions, including its
`NDEBUG` setting. Choose compatible ABI, language dialect and runtime settings. If the interface
depends on strict ISO mode, set `CMAKE_CXX_EXTENSIONS` to `OFF` before creating your target.

If CMake reports `IMPORTED_LOCATION not set` after you override the
[configuration mapping](https://cmake.org/cmake/help/latest/prop_tgt/MAP_IMPORTED_CONFIG_CONFIG.html),
include `NOCONFIG` in that mapping. For example, use
`-DCMAKE_MAP_IMPORTED_CONFIG_DEBUG=NOCONFIG` for Debug.

Keep every project header an interface can use under a public `include-dirs` directory, even
headers it uses only in another configuration. Cabin preserves the header layout within each
package and rebuilds each interface with its own include search order. When the installation
exports modules, CMake and pkg-config search each target's public directories in order. These
directories share one copy of each header, even when two targets expose it under different
names. You can still use `<root>/include` directly. A build script can report nested directories
under `CABIN_SDK_*`. Keep relative includes within a common public SDK directory. Use include
names or relative paths because Cabin copies sources verbatim.

Cabin checks the inputs the compiler reports for the installation build. Headers outside the
package, build and include directories are assumed to be system inputs available to the
consumer. Each module an interface imports must also be available through that target's public
dependencies or its own interfaces. Cabin leaves out implementation units and internal
partitions. If an interface imports an internal partition, move that import to an
implementation unit or make the partition part of the public interface.

Cabin refuses interfaces that need an unavailable local input, a precompiled
header, extra compiler flags or target-specific instruction sets. Use object-like definitions
without path separators. Private definitions used to compile an interface stay with its source.
Use `interface-defines` for macros the consumer's own sources need. Use printable ASCII
in definitions and module paths. Keep commas and equals signs out of module source paths,
including the installation prefix, because CMake uses them as mapping separators.

### Finding the library from CMake and pkg-config

An archive alone does not tell a consumer which headers, defines or other libraries it needs.
Cabin exports those requirements from its build graph when it installs the library.  The
downstream project keeps its own build graph.

After installing version 0.2.0 of the `greet` package as above, put this `CMakeLists.txt` next
to the consumer's `main.cc`.  Link the imported target to get the library's usage requirements.

```cmake
cmake_minimum_required(VERSION 3.19)
project(consumer LANGUAGES CXX)
find_package(greet 0.2 CONFIG REQUIRED)
add_executable(app main.cc)
target_link_libraries(app PRIVATE greet::greet)
```

```text
$ cmake -S . -B build -DCMAKE_PREFIX_PATH=/opt/greet
$ cmake --build build
```

For the same static library, ask pkg-config for the compile and link flags.  Choose the
language standard and link driver yourself.

```text
$ PKG_CONFIG_PATH=/opt/greet/lib/pkgconfig pkg-config --static --cflags --libs greet
```

- **CMake**: `<root>/lib/cmake/<package>/` holds a package named as the Cabin package, without its
  scope (`acme/greet` is `greet`).  It defines one imported target `<package>::<target>` for each
  installed library. A shared library normally has a `SHARED` target. In a package with
  modules and multiple installed targets, an `INTERFACE` target can forward the library.
  Each target carries the include directories, the library's
  [`interface-defines`](targets.md) and those its public dependencies pass on, every library file
  and [`link-libs`](profiles.md#link-libs), `frameworks` or `weak-frameworks` name a link takes,
  `-Wl,-ObjC` if an Apple link has to
  [load Objective-C categories](targets.md#cc-source-languages), and the oldest C and C++ standard
  the headers and module interfaces need as `c_std_*` and `cxx_std_*` compile features.
  `find_package(<package> <version>)` accepts an installed version that is not older than the one
  asked for and starts with the same number, and not one past the end of a range; a pre-release
  counts as older than its release.  If any installed target brings C++ objects into the
  consumer's link, even a C program needs the C++ runtime.  Name `CXX` in `project()` or call
  `enable_language(CXX)` before `find_package`.  C++ code linked privately into a shared
  library does not by itself require this.
- **pkg-config**: `<root>/lib/pkgconfig/<package>.pc` describes the target named as the package,
  and `<package>-<target>.pc` any other.  `Cflags` holds the include directory and the defines,
  `Libs` the library alone, and `Libs.private` what it links.  A link with an archive needs them
  all, so ask with `--static`.  A shared library has linked what it uses, so its `Libs` holds all
  a link with it names.  So does that of a header-only library, whose code is compiled into the
  program.  Meson and other build systems that read pkg-config files find the library the same way.

Both name every file relative to where they are found, so the root can be moved or renamed, and
what was installed into a staging directory works from its final place.  Neither names a file of
the build or of the package's sources.

What the files do not say:

- On Windows, the other build must compile with the C runtime the library was compiled with: the
  static one (`/MT`, CMake's `MultiThreaded`), or the DLL one (`/MD`, `MultiThreadedDLL`) when
  the build that installed it [built a shared library or a plugin](targets.md#windows-c-runtime)
  too.
- Whether the library's C++ compiles passed `/Zc:__cplusplus` to `cl`, as Cabin does but for the
  cases in [Windows / MSVC](toolchains.md#windows--msvc).  Without it `cl` defines `__cplusplus`
  as `199711L`, so a header that tests it can take another branch in the other build than in the
  library.
- Where a program of the other build finds an installed shared library when it runs.  CMake
  records the library's directory in the programs it builds; with pkg-config, pass a run path or
  install into a directory the loader searches.  On Windows the DLL is in `<root>/bin`.
- Cabin's pkg-config files supply include paths, public definitions and link flags. They
  omit module source mappings and BMI build order. Use CMake for imports. Select the language
  standard yourself and use the C++ compiler driver to link a C program that takes C++ objects
  from an archive.
- An upper bound on the standard (`interface-cxx-standard = { max = ... }`) is not written.
- Whether another library needs a framework that this one names in `weak-frameworks`.  Apple's linker
  takes the framework as weak for the whole link if one of them does.
- A define, `link-libs` name, or framework name that holds `$`, `\`, `[`, `]`, `#`, or a control
  character, or ends in a space, stops the installation, since the two files cannot both hold it
  as data.
- Defines and link names that would make a line of a pkg-config file longer than 32 KiB stop the
  installation, since pkg-config does not read such a line as one.
- When two packages name the same library in `link-libs`, `Libs` can hold it twice, since a linker
  that searches left to right may need it after both.  pkgconf can drop the first mention, so a
  static system library can come after one that it needs, which GNU `ld` then does not search again.
  Name the needed library again after pkg-config's flags.
- pkgconf prints a `(` or `)` of a define as it is, so a Makefile that hands the flags to a shell
  again has to quote them.
- freedesktop's `pkg-config` splits the paths of a root whose path holds a space; pkgconf does not.
  CMake splits them at a `;`, as it does those of the packages it writes itself.
- GNU `ld` leaves such a space unescaped in the dependency file it writes for CMake, which then
  links again on every build.  Configure with `-DCMAKE_LINK_DEPENDS_USE_LINKER=OFF` to avoid that.

Cabin resolves [package dependencies](manifest.md#dependencies) from `cabin.toml` and plans
its own targets.  It does not search for CMake packages.  To use a
[system library](system-dependencies.md) or run another build system, a package can
[supply a library from a build script](build-scripts.md#supplying-a-library).
[`cabin package`](package-format.md) makes the source archive a registry holds.

## How the package is built

As `cabin build` builds it, build scripts confined the same way, with these differences:

- The profile is `release`, unless `--profile <NAME>` names another.
- The build directory is a temporary one, deleted afterwards.  Nothing is written into the
  package's directory, and the directory the command runs from plays no part.
- Only your user-level [configuration](config.md) applies.  No project's `.cabin/config.toml` is
  read, the package's own included, so the package index is the one your configuration names and
  a `[patch]` entry in such a file does not apply.
- The build is for the machine it runs on.

`--features` and `--no-default-features` choose the package's features, and so does
`--all-features` with `--path`.  `--offline` forbids network access: a registry package then
installs from a registry that your configuration names by `index-path`, such as a
[vendored](vendoring-offline.md) one, or from what
[earlier runs left in your cache](package-index.md#offline-and-frozen-runs).

A registry package is built as a dependency is, so less of its manifest applies than with `--path`:

- A package that declares `[profile.<name>]` tables, a `[toolchain]` table, or
  `[build] compiler-wrapper` is refused: those belong to the root of a build.
- The raw `cflags`, `cxxflags`, and `ldflags` it declares are dropped, and the
  [environment's flags](environment-variables.md#cppflags--cflags--cxxflags--ldflags) do not reach
  it.
- `--profile` names `dev` or `release`.

Install such a package from a copy of its sources with `--path`.

A `library` target is linked into the program, so the program does not need its build.  A
[`shared-library` target](targets.md#shared-libraries) the program loads is installed with it: in
`<root>/lib`, or on Windows beside the program in `<root>/bin`.  The program and each such library
record where the others are from where they are themselves (`$ORIGIN/../lib` on ELF,
`@loader_path/../lib` on macOS), so the root can be moved as a whole, and a program moved out of
its `bin` alone no longer finds them.  Like every installed file, such a library belongs to the
package it was installed with: a second package whose programs load the same library is refused in
that root, and `--force` hands the file over to it, so uninstalling that package then takes the
library from the first.  No other shared library is copied:

- One a [build script supplies](build-scripts.md#supplying-a-library) from outside the build, such
  as an SDK's, is the platform's loader's to find when the program runs.  Cabin's record of the
  installation names it, and Cabin does not check that the loader finds it.
- One a build script wrote in the build directory would be gone with that directory, so a program
  or a `shared-library` target that links it is not installed.
- One a package names through raw `ldflags` is found only where those flags said.

A [`plugin` target](targets.md#plugins) the program names in `deps` is not copied either; the
`shared-library` targets that plugin loads are, as they count among those the program loads.

Cabin knows its own `shared-library` targets.  It tells any other such library by its file's
header (an ELF shared object, a Mach-O dynamic library, a DLL, an import library in MSVC's format)
or, for an Apple text stub, by the name `.tbd`.  It does not recognize a MinGW import library
(`.dll.a`) or a linker script that names a shared library, so neither rule above reaches a program
linked to a build script's file through one.

## The lockfile

With `--path`, the `cabin.lock` next to the package's `cabin.toml`, or next to its workspace
root's for a workspace member, is read and never written.  The versions it names are used where
they still satisfy the manifest; the rest are resolved as if there were no lockfile.  A pin that the
installation needs and that the index no longer lists, or that Cabin cannot read, is
[an error](lockfile.md#packaging-revisions).

A registry package's archive holds no lockfile, so the versions of its dependencies are resolved at
each installation, and `--locked` is for `--path` only.

`--locked` takes every version from the lockfile.  It fails when the package has registry
dependencies and the file is missing or no longer matches the manifest, and when the file was
written with a `[patch]` or source replacement from a project's `.cabin/config.toml`, which an
installation does not read.

The command reports how many registry dependencies it resolved and how many of them at the
versions the lockfile names.  The record keeps each dependency's version and the checksum of its
archive, and whether the lockfile chose it.

## Installing again, and files in the way

Installing a package again replaces what was installed from it: its files are replaced, whatever
is at their paths now, and those the new installation does not have are removed, so a second
command with other `--bin` or `--lib` names leaves only what it names.  One of those that changed
since Cabin installed it is left in place with a warning, and Cabin no longer tracks it.

A path in the root that belongs to another installed package, or to a file Cabin did not install,
stops the command before it changes anything.  `--force` replaces those files and makes them the
package's.

Two files whose paths differ only in the case of their letters do not go into one root, on any
file system: uninstall the package that has the other one first.

The build finishes before the root is touched, so a failed build changes nothing.  One command at
a time changes a root, and a second one waits.  When changing the root fails partway, Cabin puts
the files back.  When the command itself is interrupted, run it again; when it then reports files
that the interrupted command had added as in the way, add `--force`.  A directory in the way is
never replaced.

The root may be a link, as `~/.cabin` can be, but no link below it is followed: a command that
would write or remove a file through one, such as a linked `<root>/bin` or `<root>/.cabin-install`,
stops and names the link. Replace the link with the directory it leads to. A link where Cabin
installed a file counts as a change to that file.

On Windows, a running program's file cannot be overwritten or deleted.  Cabin moves it aside, and
deletes it during a later `cabin install` or `cabin uninstall` once the program has exited.

## Listing

```text
$ cabin install --list
acme/tool v1.2.0 (sha256:9f2c...):
    tool
hello v0.1.0 (/home/me/src/hello):
    hello
```

Each installed package is listed with its version, its executables, and the directory it was
installed from or, for a registry package, the checksum of its archive.  An installed library's
files are listed by their path in the root (`lib/libgreet.a`), its headers aside.

## Uninstalling

`cabin uninstall <PACKAGE>` removes the package's files, or only the executables named with
`--bin`.  A directory the removal empties goes with them, but for the root's own `bin`, `lib`, and
`include`.

It removes only files that are still the ones Cabin installed.  When one has changed, the command
names it and removes nothing: delete or restore that file, then run the command again.  A file
that is already gone is not an error.
