# Targets

A *target* is one thing that a package builds: a library, a program, a test or an example.  A
package may declare any number of them, each in a `[target.<name>]` table.

The kind of a target does not limit its language: one target may mix C and C++ sources.  Cabin does
not check that a target stays C-only.

## Supported target kinds

| Type             | Output                              | Built by `cabin build` (default) | Run by `cabin test` |
| ---------------- | ----------------------------------- | -------------------------------- | ------------------- |
| `library`        | static archive (`.a`)               | yes                              | no                  |
| `shared-library` | [shared library](#shared-libraries) | yes                              | no                  |
| `plugin`         | [plugin](#plugins)                  | yes                              | no                  |
| `header-only`    | none                                | nothing to build                 | no                  |
| `executable`     | linked executable                   | yes                              | no                  |
| `test`           | linked executable                   | no, only when explicit           | yes                 |
| `example`        | linked executable                   | no, only when explicit           | no                  |

`header-only` libraries declare `include-dirs` instead of `sources`: a source file in a
`header-only` target is an error.  The other kinds list C, C++, `.m`, `.mm` and
[assembly](#assembly-sources) files in `sources`, and a [build script](build-scripts.md) can add
more.

### C/C++ source languages

The extension of a source file decides its language:

| Extension                                   | Language                                    |
| ------------------------------------------- | ------------------------------------------- |
| `.c`                                        | C                                           |
| `.m`                                        | Objective-C                                 |
| `.cc`, `.cpp`, `.cxx`, `.c++`, `.C`         | C++                                         |
| `.mm`                                       | Objective-C++                               |
| `.cppm`, `.ccm`, `.cxxm`, `.c++m`, `.ixx`   | C++, declaring a [module](#c-modules)       |

- `.c` and `.m` sources compile with the **C compiler** (`cc`, `clang`, `gcc`) as the target's C
  standard, which is required (see [Language standards](language-standards.md)).
- C++ and `.mm` sources compile with the **C++ compiler** (`c++`, `clang++`, `g++`) as the target's
  C++ standard, also required.
- The C++ compiler links a target when its own objects or those of a static library in the link (see
  [What gets linked](#what-gets-linked)) include one from C++ or Objective-C++.  Otherwise the C
  compiler links it, so a pure C program does not need the C++ runtime.  A link with assembly
  objects alone uses the C++ compiler if there is one.

List Objective-C and Objective-C++ sources explicitly: the file discovery of `cabin fmt` and
`cabin tidy` skips `.m` and `.mm`, which other files use too.  They need a GCC or Clang driver that
supports the language, so keep them off MSVC and `clang-cl` with
[platform-conditional sources](#platform-conditional-sources), and declare the
[frameworks](profiles.md#frameworks) and libraries the final link needs.  An Objective-C++ source
cannot import a [C++ module](#c-modules), `std` included, or a [header unit](#header-units): neither
GCC nor Clang supports it.

On Apple platforms, a link that takes in a static library with Objective-C or Objective-C++ sources
passes `-Wl,-ObjC`, so the program finds the categories of the library, which no symbol refers to.
With that option the linker takes each object that defines a class or category from every static
library of the link, used or not:

- Declare the frameworks and libraries that all of those objects need.
- A class can have only one definition among the objects and static libraries of a link.
- A program and a shared library that both depend on the static library each get a copy of its
  classes.  If the program reaches it only through the shared library, as that library's public
  dependency, Cabin leaves the option out and the program uses the shared library's copy, unless
  another static library with Objective-C sources brings the option back for the whole link.  To have
  one copy, make the static library a private dependency of the shared library and of nothing else.
- If the classes are hidden in the shared library (`-fvisibility=hidden` for the static library's
  sources), such a program takes its own copy of each class that it names, without the categories in
  objects that it needs for nothing else.  Name the static library in the program's own `deps` then.

Linkers for other platforms have no such option: there, put a category in a source that also defines
a function or class the program uses.

Set `objc-arc = true` on a target whose Objective-C and Objective-C++ sources rely on automatic
reference counting.  Its own compiles of them get `-fobjc-arc`, before the flags a build adds, so
that `-fno-objc-arc` in `cflags` or `cxxflags` overrides the setting.  GCC rejects the flag, and so
does Clang off Apple's platforms unless its flags select a runtime that supports the feature, such as
`-fobjc-runtime=gnustep-2.0`.

Any extension that is neither in the table above nor under [Assembly sources](#assembly-sources) is
an `unrecognized extension` error.

### C++ modules

A source with a module extension declares a C++ named module, or a partition of one, that other
sources `import`:

```toml
[package]
name = "greet"
version = "0.1.0"
cxx-standard = "c++20"

[target.greet]
type = "library"
sources = ["src/greet.cppm", "src/greet_part.cppm", "src/greet.cc"]

[target.app]
type = "executable"
sources = ["src/main.cc"]
deps = ["greet"]
```

```cpp
// src/greet.cppm           // src/greet_part.cppm        // src/greet.cc
export module greet;        export module greet:part;     module greet;
export import :part;        export int part();            int part() { return 2; }
```

The extension is what tells Cabin a source is one others import, and it is checked both ways: a
source with a module extension must declare a module or a partition (`export module greet;`,
`export module greet:part;`, `module greet:part;`), and a source with another extension must not.
A unit that implements a module (`module greet;`) and a source that only imports keep an ordinary
C++ extension.  A module source needs `cxx-standard` `c++20` or later.

Cabin asks the compiler to scan a target's C++20-or-later sources, except Objective-C++ ones, when
the target has a module source, depends on one directly or transitively (a [plugin](#plugins)
aside), or enables [`import-std`](#importing-the-standard-library). The scan identifies module
declarations and imports so Cabin can compile sources in dependency order. Other builds run no
scan.

- **What a source may import.**  The modules of its own target, and those of the targets whose
  headers it may include: the target's `deps`, and what those pass on through
  [public edges](manifest.md#edge-visibility).  Importing a module that only a private dependency
  of another target declares is an error that names the `deps` entry to add.
- **One declaration of a name.**  A target and the targets it depends on declare each module name
  once.  Cabin reports a second declaration when it builds a target that has sources.  A
  `header-only` target has none, so two of its dependencies that declare one name are reported
  when a target that depends on it is built. Installation also checks the names the
  `header-only` target passes on to consumers.
- **One C++ standard.**  A module and a source that imports it compile as the same C++ standard,
  GNU extensions included (`c++20` and `gnu++20` differ, as do `c++20` and `c++23`): compilers
  refuse a compiled module interface built as another.  The other flags that compilers require to
  agree, such as `-fno-exceptions`, are not checked by Cabin; the compiler reports them.
- **Other imports.**  For `import "config.h";` or `import <config.h>;`, see
  [Header units](#header-units).  For `import std;` and `import std.compat;`, see
  [Importing the standard library](#importing-the-standard-library).
- **Installing modules.**  [`cabin install --lib`](installing-programs.md#using-installed-c-modules)
  installs public interface sources for CMake to compile in the consuming build.

#### Toolchains for user-defined modules

| C++ compiler | C++ modules |
| --- | --- |
| LLVM Clang 16 or later, with its `clang-scan-deps` beside `clang++` or beside the file `clang++` links to | Built.  Tested with Clang 18 on Linux and Clang 20 on macOS. |
| GCC 14 or later | Built.  CI tests GCC 14 on Linux. |
| MSVC `cl.exe` 19.34 or later (Visual Studio 2022 17.4 or later) | Uses `/scanDependencies`. Tested with MSVC 19.44 on Windows x64, and 19.52 on x64 and ARM64. |
| Apple Clang | Refused: Xcode ships no `clang-scan-deps`. |
| `clang-cl` 20 or later on Windows | Requires the same LLVM release of `clang-scan-deps` beside the driver. |

A refusal is a planning error that names the target and the reason before anything compiles.
On Windows, prefer the [default MSVC toolchain](installation.md). Cabin must be able to read
its version. MinGW-w64 GCC and the `clang++` driver take the same path as on Unix.  CI tests
modules with MinGW-w64 GCC 15, but not with `clang++` on Windows.

With `cl.exe`, set `cxx-standard = "c++20"`, or `"c++23"` from version 19.52. Use `.ixx` or `.cppm` for interfaces, including
interface partitions. Use `.cppm` for internal partitions (`module greet:part;`). MSVC
reserves `.ixx` for interfaces and rejects an internal partition in that file with C7622.
Cabin writes a compiled interface (`.obj.ifc`) beside each provider's object in the selected
build profile. The compiler's scan identifies internal partitions and determines which
interfaces a source needs. Leave `/ifcOutput` and `/reference` to Cabin.

With [`clang-cl`](toolchains.md#windows--msvc), set `cxx-standard = "c++20"`.
Use `.cppm` or `.ixx` for interfaces and partitions. Cabin checks the scanner version
before building and writes Clang's compiled interfaces (`.obj.pcm`) beside the objects.
Use the same compiler for every package that shares these interfaces.

What else changes for a target whose sources are scanned:

- The build needs Ninja 1.11 or later.
- The compiles of its scanned sources are not prefixed with the
  [compiler wrapper](compiler-cache.md): a compiler cache keys a compile on its command line and
  the headers it reads, not on the compiled module interfaces it reads.
- [`cabin check`](check.md) still compiles each module source to an object, in dependencies too,
  since a check of a source that imports a module reads the compiled interface only that compile
  writes.  For the same reason a build of a `library` alone compiles the module sources of its
  dependencies, which its archive holds nothing of.
- `compile_commands.json` names a module map that the build writes for each compile
  (`@<object>.modmap` with Clang and MSVC, `-fmodule-mapper=<object>.modmap` with GCC).
  [`cabin tidy`](tidy.md#compile-database-generation) requires a prior build with the
  same LLVM Clang release as `clang-tidy`. Neither `clang-tidy` nor `clangd` can use MSVC
  compiled module interfaces.

#### Importing the standard library

Set `import-std = true` on each target that uses `import std;` or `import std.compat;`. The setting
asks Cabin to scan for imports even when the target has no module interface.
For example, this package needs just `cabin.toml` and `main.cc`.

```toml
[package]
name = "answer"
version = "0.1.0"
cxx-standard = "c++23"

[target.answer]
type = "executable"
sources = ["main.cc"]
import-std = true
```

```cpp
import std;

int main() {
    std::vector<int> values{40, 2};
    std::printf("%d\n", std::accumulate(values.begin(), values.end(), 0));
}
```

`import std.compat;` provides everything `import std;` does and also the C library's functions
and types in the global namespace, such as `::printf` and `::size_t`. Neither module provides
macros such as `assert` or `INT_MAX`: include their headers.

Both modules are standard in C++23 and later. You can also use them in C++20
as a library extension. Cabin keeps the target's language mode. Use Ninja 1.11
or later and an installation that includes the standard library's headers,
module sources and module metadata.

- **LLVM Clang 18.1.2 or later with [libc++](https://libcxx.llvm.org/Modules.html)**
  needs `clang-scan-deps` and libc++ from the same LLVM release. If Clang
  defaults to libstdc++, select libc++ explicitly, for example with
  `CXX=clang++ CXXFLAGS=-stdlib=libc++ cabin run`. Cabin selects libc++ at
  link time too. With the same target and sysroot flags, either
  `clang++ -print-file-name=libc++.modules.json` or
  `clang++ -print-file-name=c++/libc++.modules.json` must print an absolute
  path to the installed metadata.
- **GCC 15 or later with its own
  [libstdc++](https://gcc.gnu.org/onlinedocs/libstdc++/manual/using.html)** needs no
  flags. `g++ -print-file-name=libstdc++.modules.json` must print an absolute path to the
  installed metadata. With MinGW-w64, use version 14 or
  later. GCC cannot build `std` with the thread headers of version 13 and reports that they
  expose a "TU-local entity".
- **MSVC of Visual Studio 2022 17.8 or later with its own
  [STL](https://learn.microsoft.com/cpp/cpp/tutorial-import-stl-named-module)** needs no
  flags. C++20 leaves out the parts of the library that are new in C++23, such as
  `std::println`. `cxx-standard = "c++23"` needs
  [`cl` 19.52 or later](language-standards.md#toolchain-validation). The installed metadata is
  `modules\modules.json` in the directory that `%VCToolsInstallDir%` names.

In each source, put the `#include`s of standard headers before these imports,
because GCC and MSVC can reject them after it.

Cabin refuses `import-std` with `clang-cl` and Apple Clang, even
where it supports [user-defined modules](#toolchains-for-user-defined-modules).

Cabin builds both modules inside the profile's build directory, position-independent
where [shared libraries](#position-independent-code) need it. Targets that
import either one and link together must use the same C++ mode, the same compiler
flags other than warnings, and the same macros with a leading underscore, such
as `_LIBCPP_HARDENING_MODE`, `_GLIBCXX_ASSERTIONS` or `_ITERATOR_DEBUG_LEVEL`, which can
configure the library. The same rule
applies to archives installed together for one library and to imports through a
user module, even across a shared library boundary. Linked targets can differ in
`include-dirs`, warning flags, [instruction sets](#per-source-instruction-sets),
[floating-point settings](#floating-point-settings) and every other macro, because the modules compile
without those. To build against a libc++ that the compiler does not find itself,
name it in compiler flags rather than in `include-dirs`.

Cabin plans links before scanning. If a shared library exposes a module, Cabin
reserves its C++ runtime for targets that can import it (a visible dependency
and a scanned source in the same C++ mode), even if they only call its C API.

Relative paths in raw compiler flags resolve from the profile's build directory. Prefer
absolute paths when sharing flags across profiles.

All C++ objects in the same link need the same standard library, including
ordinary sources in static dependencies. Put shared flags in the workspace
root's [named profile](profiles.md), for example
`cxxflags = ["-stdlib=libc++"]` under `[profile.dev]` for a dev build with Clang.
[Environment flags](environment-variables.md) such as `CPPFLAGS` and
`CXXFLAGS` apply only to primary packages.

The modules also compile after a header named by an `-include` flag, but without the
target's `include-dirs`. Name that header by its absolute path and let it only
define macros. Use [`cxx-pch`](#precompiled-headers) for one that declares
anything or includes other headers.

A library that imports `std` or `std.compat` can be installed unless a
[public module interface](installing-programs.md#using-installed-c-modules) imports it, because
the consumer's build would have to provide it. Move that import to an implementation unit.
A public module interface in such a library also cannot depend on compiler flags like
`-stdlib=libc++`, so the library is installable only where the compiler already uses libc++.
For static libraries, use the
[installed link metadata](installing-programs.md#finding-the-library-from-cmake-and-pkg-config)
to include the companion `+std` archive once. Link with the matching C++ runtime.
For a whole-archive link with pkg-config, request the top-level library with
`--static --libs`. Naming its dependencies again can repeat the companion archive.

### Assembly sources

A target may also list assembly sources, which Cabin assembles rather than compiles:

| Extension | Syntax                     | Assembler                                         |
| --------- | -------------------------- | ------------------------------------------------- |
| `.S`      | GNU assembly, preprocessed | the GCC or Clang lead compiler (C++, else C)      |
| `.asm`    | MASM                       | `ml64.exe` from the directory holding `cl.exe` (x64 MSVC; not `clang-cl`) |

Only the target's defines and include dirs reach the assembler: standards, optimization, and the
escape-hatch flags (`cflags` / `cxxflags`, `CPPFLAGS` / `CFLAGS` / `CXXFLAGS`) are compiler flags.
Each syntax assembles only on its own toolchain, so a portable target lists its assembly in
[platform-conditional sources](#platform-conditional-sources), and a source the active toolchain
cannot assemble is a build error.  `cabin check` skips assembly sources, and `compile_commands.json` lists only C and
C++ translation units.  `ml64` reports no included files, so editing a file a MASM source pulls in
with `INCLUDE` does not re-assemble it.  The GNU driver tracks `#include`s like a C compile, but not
the files that the assembler itself reads, with `.include` or `.incbin`.  The same goes for inline
assembly in C and C++.  After you edit such a file, save each source again that Cabin assembles or
compiles with it.  If that source goes through a compiler cache, [empty the cache
first](toolchains.md#changes-that-a-build-misses).

## Shared libraries

A `shared-library` target links its objects into a shared library, which other targets link and
programs load when they run.  It is declared as a `library` is: it lists `sources`, hands its
`include-dirs`, `interface-defines` and interface standards to its consumers, and may claim
[`links`](manifest.md#links).  `library` still means a static archive.  A package that offers both
forms declares two targets, and a consumer names the one it links (`deps = ["z:z_shared"]`).

```toml
[target.greet]
type = "shared-library"
sources = ["src/greet.c"]
include-dirs = ["include"]
defines = ["GREET_BUILD"]    # this target's own compiles only
```

| Platform                      | Built file        | What a dependent links               |
| ----------------------------- | ----------------- | ------------------------------------ |
| Linux and other ELF platforms | `lib<name>.so`    | the same file                        |
| macOS                         | `lib<name>.dylib` | the same file                        |
| Windows, MSVC                 | `<name>.dll`      | the import library `<name>.lib`      |
| Windows, MinGW-w64            | `lib<name>.dll`   | the import library `lib<name>.dll.a` |

### What gets linked

A link takes what its target reaches through `deps`, private edges included, and that holds for the
link of a shared library as for a program's: the static libraries reached go into the file being
linked.  A shared library met on the way is linked as it is.  Of what lies beyond it, the link
takes only what that shared library's [public edges](manifest.md#edge-visibility) lead to: the
targets whose headers the dependent may include itself.

- A private static dependency stays inside the shared library.  Its consumers do not link it.
- A public static dependency is given to the link of the shared library and to the link of each of
  its consumers, with every library that static library itself depends on.  A consumer's linker
  takes from the archive the code the shared library does not already give it, and on Apple platforms
  sometimes [all of its Objective-C classes](#cc-source-languages), so the consumer can
  end up with its own copy of that code and of any global state in it.  Keep a static library with
  state private, and reach it through the shared library's own functions.
- A public shared dependency is linked by each consumer as well.

A C program that links a C++ shared library links with the C compiler driver: the shared library
brings its own language runtime.  A C++ static library the shared library passes on through a public
edge is the program's own to link, with the C++ driver.

### Exported symbols

Cabin passes no visibility flag.  GCC and Clang export every external symbol unless the sources
or a `cflags` entry (`-fvisibility=hidden`) say otherwise.  A Windows DLL exports what is marked
`__declspec(dllexport)` (MinGW-w64 exports everything when nothing is marked), and its consumers
should see `__declspec(dllimport)`.  Select the exporting form with a macro in `defines`, which
reaches the library's own compiles and not its consumers':

```c
#if !defined(_WIN32)
#  define GREET_API __attribute__((visibility("default")))
#elif defined(GREET_BUILD)
#  define GREET_API __declspec(dllexport)
#else
#  define GREET_API __declspec(dllimport)
#endif
```

`link.exe` writes an import library only for a DLL that exports a symbol, so a Windows shared
library that exports nothing cannot be linked by another target.

### Position-independent code

With GCC and Clang, off Windows, the sources of a shared library and of every static library linked
into one compile with `-fPIC`.  Other targets compile as before.  An assembly source is preprocessed
with `-fPIC`, which defines `__PIC__`; whether what it assembles to is position-independent is the
source's matter, as it is for an archive a [build script supplies](build-scripts.md#supplying-a-library).

### Finding a shared library at run time

A shared library is recorded under its file name alone: `SONAME` `lib<name>.so` on ELF, install name
`@rpath/lib<name>.dylib` on macOS.  On those platforms every program and shared library Cabin links
records, as its run path, the build directories of the shared libraries it loads, so a built
program runs on the machine that built it without `LD_LIBRARY_PATH` or `DYLD_LIBRARY_PATH`.  An ELF
run path separates its directories with `:` and gives `$` a meaning, so there a build with a shared
library is refused when the path of the build directory contains either.

Windows has no run path.  `cabin run` and `cabin test` put those directories at the front of the
program's `PATH`; a program started another way needs the same.

[`cabin install`](installing-programs.md) copies the shared libraries with the programs and
libraries that load them, which then find each other from where they are installed.

Each shared library is built in a directory of its own,
`<build-dir>/<profile>/packages/<package>/.shared/<target>/`, so a directory a program searches
holds that one library and nothing an earlier build left.

A process finds a shared library by its file name, so a build is refused when one program would
load two `shared-library` targets of the same name from different packages, or one whose file has
the name of a [plugin](#plugins)'s.  Names that differ only in the case of their letters count as
the same.

### Windows C runtime

With `cl` and `clang-cl`, a build that builds a shared library or a [plugin](#plugins) compiles
every source with `/MD`, so that a program and its DLLs share one C runtime and memory one of them
allocates can be freed by another.  A build with neither keeps the compiler's default, the static
runtime.  Cabin
does not check a library built elsewhere, such as one a build script supplies: it must use the same
runtime.

### Not supported yet

- A build script, and a tool it runs from `[build-dependencies]`, cannot link a `shared-library`
  target.
- A [build script](build-scripts.md) cannot supply a `shared-library` target's file: the libraries
  it reports are `library` targets.
- Versioned file names (`libgreet.so.1`) and compatibility versions.

## Plugins

A `plugin` target is a file a program loads while it runs, with `dlopen`, `LoadLibrary`, or an
interpreter's `import`, and that no link takes.  The file is `<name>.so` on Linux and macOS and
`<name>.dll` on Windows, without a `lib` prefix.

```toml
[target.answer]
type = "plugin"
sources = ["src/answer.cc"]
deps = ["base"]              # linked into the plugin

[target.host]
type = "executable"
sources = ["src/host.c"]
deps = ["answer"]            # built with `host`, not linked
```

A plugin is linked as a [shared library](#shared-libraries) is.  Its link takes
[the same libraries](#what-gets-linked), its sources and those of the static libraries it links
compile [position-independent](#position-independent-code), it
[finds the shared libraries](#finding-a-shared-library-at-run-time) it links the same way, and a
build with one uses the same [Windows C runtime](#windows-c-runtime) rule.  On Windows the program
looks up only what the plugin [exports](#exported-symbols).  On macOS the file is a bundle
(`-bundle`).  A plugin is built in a directory of its own,
`<build-dir>/<profile>/packages/<package>/.plugins/<target>/`.

A symbol the plugin uses and does not define is left for the program that loads it to define, as
an interpreter does for its extensions.  A Linux link does that by itself, and on macOS Cabin
links the plugin with `-undefined dynamic_lookup`.  A Windows link resolves every symbol, so there
the plugin links what defines them.

A plugin has no interface: it takes no `interface-*` field and no `public` entry in `deps`, and a
target that names one in `deps` neither links it nor compiles with its `include-dirs`.  Its
[C++ modules](#c-modules), and those of the libraries only it links, are its own too: the target
that names it cannot import them, and two plugins may declare one module name.  For an `executable`, `test`, or `example`
target the entry does two things:

- The plugin is built whenever that target is.
- `cabin run` and `cabin test` tell the program where the plugin is, in the environment variable
  `CABIN_PLUGIN_<NAME>`: the plugin target's name in upper case, with `_` for every character
  that is not an ASCII letter or digit (`CABIN_PLUGIN_ANSWER`; `CABIN_PLUGIN_MY_CODEC` for
  `my-codec`).  The value is the file's absolute path in the build directory.  Two plugins of one
  target that would share a variable stop the command.

Only the `deps` of the target that runs count, not those of the libraries it links.  A program
started another way is told nothing.  The shared libraries a named plugin loads count among those
the program loads: their directories are in its run path, and on its `PATH` on Windows under
`cabin run` and `cabin test`.

Not supported yet:

- Another file name.  Python on Windows loads an extension only as `<name>.pyd`.
- `cabin install` does not install a plugin.
- A build script, and a tool it runs from `[build-dependencies]`, cannot use a `plugin` target.

## Manifest syntax

Every target is a `[target.<name>]` table, and its `type` selects the kind:

```toml
[target.demo]
type = "library"
sources = ["src/lib.cc"]
include-dirs = ["include"]

[target.demo_test]
type = "test"
sources = ["tests/lib_test.cc"]
deps = ["demo"]

[target.hello_example]
type = "example"
sources = ["examples/hello.cc"]
deps = ["demo"]
```

The reference lists [every field](manifest.md#targetname), and what [an entry of
`deps`](manifest.md#target-dependencies) can name.  For the fields that need more explanation, see
the sections below.

- `[dependencies]` only makes a package available.  A target uses it when its `deps` names it, and
  an optional one only where a feature [enables
  it](features.md#targets-that-use-an-optional-dependency).  When a compile fails on a missing
  header, or a link fails, a `help:` note names the dependencies of this build that the target does
  not list.
- A target that names a library in `deps` compiles with its `include-dirs` and `interface-defines`,
  or, when a build script supplies the library as
  [`external`](build-scripts.md#supplying-a-library), with what that script reports instead.  Its
  own consumers do so only if the entry says `public = true` (see [Edge
  visibility](manifest.md#edge-visibility)).
- The include directories of a package from a registry reach other packages as *system* directories,
  so that warnings in its headers do not fail a strict build (see [System include
  directories](toolchains.md#system-include-directories)).

Cross-package deps must reach the consumer through a `[dependencies]` edge.  `[dev-dependencies]`
are never linked into ordinary targets; the dev-only kinds (`test`, `example`) may additionally
reference the owning package's `[dev-dependencies]`, which `cabin test`, `cabin tidy`, and a
`cabin build`, `cabin check`, or `cabin run` that selects a test or an example, activate for the
selected packages (see [`testing.md`](testing.md)).  An ordinary target referencing a dev dependency, itself
or through a `test` or `example` in its `deps` - or a dev-only target referencing one outside that
activation - fails with a diagnostic naming the dependency.

### Platform-conditional sources

A target compiles some sources only on particular platforms through `[target.'cfg(...)'.sources]`
tables.  Each key names a target of the same package, and its value lists the sources that target
adds when the predicate matches the platform the build is for (the build machine, or the
`--target` platform):

```toml
[target.thread]
type = "library"
sources = ["src/future.cc"]

[target.'cfg(family = "windows")'.sources]
thread = ["src/win32/thread.cc"]

[target.'cfg(family = "unix")'.sources]
thread = ["src/pthread/thread.cc"]
```

The build compiles the target's `sources` plus the list of every matching table, in the
[order of the conditions](target-dependencies.md#order-of-the-conditions).  Predicates may test only
the platform keys (`os`, `arch`, `family`, `env`, `abi`, `endian`, `target`; see
[the `cfg` grammar](target-dependencies.md#supported-cfg-grammar)), because a target's sources must
not depend on its features or the detected compiler.  A table that names an unknown target, or a
`header-only` one, is a manifest error.

Only the build selects by platform.  `cabin package` archives the files of every list, the registry
verifier requires them, and the language-standard checks count them, on every platform.  A
[recipe](artifacts.md#recipes) takes them from its upstream archive instead.

### Platform-conditional interface defines

A `[target.'cfg(...)'.interface-defines]` table adds `interface-defines` entries on particular
platforms.  Each key names a `library`, `shared-library` or `header-only` target of the same
package, and its value is a list of the `interface-defines` form:

```toml
[target.asock]
type = "header-only"
include-dirs = ["include"]

[target.'cfg(os = "windows")'.interface-defines]
asock = ["WIN32"]
```

A compile that sees the target's interface ([Edge visibility](manifest.md#edge-visibility)) gets its
`interface-defines` followed by the list of every table whose predicate matches the platform that
compile is for, in the [order of the conditions](target-dependencies.md#order-of-the-conditions);
when two of these define one macro, the later entry's value applies.  A table that names an unknown
target or another kind, or lists an entry `interface-defines` would refuse, is a manifest error.  As
for [platform-conditional sources](#platform-conditional-sources), predicates may test only the
platform keys, and only the build selects by platform.

Use it for a macro upstream's own build defines for consumers on that platform, such as the `WIN32`
that CMake's default MSVC flags pass and that neither `cl` nor GCC and Clang under a strict `-std=`
predefine; it is not a way to configure the library.

### Per-source instruction sets

A source that uses SIMD intrinsics past the platform baseline names the instruction sets in its
target's `instruction-sets` table, keyed by the source's path:

```toml
[target.sum]
type = "library"
sources = ["src/sum.c"]

[target.'cfg(any(arch = "x86", arch = "x86_64"))'.sources]
sum = ["src/sum_sse41.c", "src/sum_avx2.c"]

[target.sum.instruction-sets]
"src/sum_sse41.c" = ["sse4.1"]
"src/sum_avx2.c" = ["avx2"]
```

The names are `sse2`, `sse3`, `ssse3`, `sse4.1`, `sse4.2`, `avx`, `f16c`, `fma`, `avx2`, `avx512f`,
`avx512cd`, `avx512bw`, `avx512dq`, and `avx512vl`, and each key must be one of the target's C or
C++ sources, from `sources` or a conditional list.  The instruction sets reach that source's compile
only, never the target's other sources or its consumers, so code built with them must run only
after a runtime CPU check: here `src/sum.c` would pick a variant by the CPU it runs on.  In C++,
keep such a source out of inline functions and templates that other sources also use: the linker
keeps one copy of each, and it may be the one built with the instruction set.  GCC, Clang, and
`clang-cl` compile the source with `-m<name>` (`-msse4.1`); `cl.exe` compiles it with the highest
`/arch:` the list calls for, and with no flag for SSE alone: `/arch:AVX512` for any `avx512` name,
which turns on all five, so the CPU check must cover them all; `/arch:AVX2` for `avx2`; and
`/arch:AVX` for `avx`, and for `f16c` and `fma`, which have no `/arch:` of their own.  Off x86 (an
`arch` other than `x86` and `x86_64`) the table is ignored, like a non-matching `cfg`, so a source
that guards its intrinsics with `#ifdef` builds on every platform.  The names are typed, so registry
packages keep them, unlike raw `cflags`.

### Floating-point settings

Two fields change how a target's own C and C++ compiles evaluate floating-point code:
[`fp-contract`](#floating-point-contraction) and [`float-store`](#excess-precision).  Each covers
the target's sources, conditional and build-script-generated ones included, the precompiled-header
and header-unit compiles, and the C++ module scans and interface compiles.  The settings are the
target's own: its consumers' compiles, and a build script's compile, keep their own.  An inline
function or template that a header or a module interface offers is compiled by every target that
uses it, each with its own settings: a call inlined into a consumer follows the consumer's, and of the out-of-line copies
the linker may keep any one.  Where such code must give the same results everywhere, set the field
on every target that compiles it.  The values are typed, so registry packages keep them, unlike raw
`cflags`.

#### Floating-point contraction

A target whose results must not depend on whether the compiler fused `a * b + c` into one
fused multiply-add (FMA) instruction sets `fp-contract`:

```toml
[target.blas]
type = "library"
sources = ["src/gemm.c", "src/gemv.cc"]
fp-contract = "off"
```

`"off"` is the only value.  Each of the target's own C and C++ compiles then keeps the compiler from
fusing floating-point operations.  The setting does not override an explicit `fma()` call, an FMA
intrinsic, or a source's own contraction pragma where the compiler honors one (Clang's
`FP_CONTRACT`, `cl.exe`'s `fp_contract`), and changes no rounding mode, floating-point exception
mode, fast-math option, or x87 excess precision.  Without the field each compiler keeps its own
default, which may contract.

| Compiler | Flag |
| --- | --- |
| GCC, Clang, Apple Clang | `-ffp-contract=off` |
| `clang-cl` | `/clang:-ffp-contract=off` |
| `cl.exe` | none |

`cl.exe` gets no flag because from version 19.30 (Visual Studio 2022 17.0) its default `/fp:precise`
contracts nothing; an older `cl` may contract, so a build that compiles such a target with a `cl` it
detects as older than 19.30 is refused, naming that version.  The flag comes right after the
instruction-set flags and before the flags a build adds: a local package's `cflags` or `cxxflags`,
those of the workspace root's [`[profile.<name>]`](profiles.md) table, which reach registry packages
too, and [`CPPFLAGS`, `CFLAGS` and `CXXFLAGS`](environment-variables.md) from the environment.  One
of these that allows contraction therefore overrides the setting: `-ffp-contract=fast` with GCC or
Clang, `-ffast-math` with Clang, `/fp:fast` or `/fp:contract` with `cl.exe`.  With `clang-cl` a
plain `/fp:` switch does not, while `/clang:-ffp-contract=fast` does; `/fp:precise` or `/fp:fast`
there draws a warning that the setting overrides it (`-Woverriding-option`), an error under `/WX`.

#### Excess precision

When GCC does `double` arithmetic in the x87 registers, its default for most 32-bit x86 targets
(`-mfpmath=387`), those hold more precision than a `double`.  Under `-fexcess-precision=fast` a
value keeps the extra precision for as long as it stays in a register, so whether a variable is
rounded to its type depends on register allocation, and so on the optimization level.  That is GCC's
mode under `gnu-extensions = true`, for C++ before GCC 13, and with `-ffast-math`; otherwise the
strict `-std=` Cabin passes selects `-fexcess-precision=standard`, under which assignments and casts
already round.  A target that needs a value assigned to a variable rounded to its type, whatever the
mode, sets `float-store`:

```toml
[target.geos]
type = "library"
sources = ["src/dd.cc", "src/orientation.c"]
fp-contract = "off"
float-store = true
```

The value is a boolean; `false` is the same as leaving the field out.  With `true`, GCC compiles
each of the target's own C and C++ sources with `-ffloat-store`, which keeps floating-point
variables in memory, so a value stored in a variable is rounded to its type in either mode.  It does
not round the intermediate results within one expression, nor, under `-fexcess-precision=fast`, the
result of a cast: store an intermediate result that must be rounded in either mode in a variable.
It changes no contraction, rounding mode, floating-point exception mode, or fast-math option.

| Compiler | Architecture | Flag |
| --- | --- | --- |
| GCC | `x86` | `-ffloat-store` |
| GCC | any other | none |
| Clang, Apple Clang, `clang-cl`, `cl.exe` | any | none |

The flag comes right after the instruction-set flags and `-ffp-contract=off`, and before the flags a
build adds that [`fp-contract`](#floating-point-contraction) lists.  `-fno-float-store` among those
therefore overrides the setting, while `-ffast-math` does not.

The architecture is the `arch` that [`cfg(...)` conditions](target-dependencies.md#evaluation-context)
evaluate: the `--target` triple's, else the build machine's.  Without `--target`, a GCC that builds
for 32-bit x86 on an x86-64 build machine (`-m32`) therefore gets no flag: use a GCC for 32-bit x86
with `--target`, or add `-ffloat-store` to the build's own flags.  A build dependency is built for
the build machine, with its compiler, so under `--target` it follows the build machine's
architecture.

Most other architectures, x86-64 included, do `double` arithmetic in `double`, so there is no excess
precision to discard and the flag would only slow the code; GCC for m68k with a 68881 FPU keeps
excess precision too, and the setting does not address it.  Clang has no such option (it ignores
`-ffloat-store` with a warning), so a Clang build that does its arithmetic on the x87 is not
addressed either.  `clang-tidy` gives the same warning when it reads the flag in the compile
database of a GCC build, an error under `-Werror`.

### Strict aliasing

C and C++ let a compiler assume that pointers of unrelated types, such as `int *` and `float *`,
never address the same object.  Code that breaks this rule can fail once it is optimized.  A target
with such code sets `strict-aliasing`:

```toml
[target.pq]
type = "library"
sources = ["src/fe-connect.c"]
strict-aliasing = false
```

The value is a boolean; `true` is the same as leaving the field out.  With `false`, GCC and Clang
compile each of the target's own C, C++, Objective-C and Objective-C++ sources with
`-fno-strict-aliasing`.  `cl.exe` and `clang-cl` get no flag: they do not make the assumption by
default.  The setting reaches the same compiles as a [floating-point setting](#floating-point-settings),
and like one it stays off consumers' compiles, inline functions of the target's headers included.
The flag comes before the flags a build adds, so `-fstrict-aliasing` among those overrides it.

### Signed overflow

C leaves it undefined what happens when signed integer arithmetic overflows, so a compiler may
remove a test that looks for an overflow after the fact, such as `size *= 2; if (size > 0)`.  A
target with such code sets `wrapv`:

```toml
[target.pq]
type = "library"
sources = ["src/fe-misc.c"]
wrapv = true
```

The value is a boolean; `false` is the same as leaving the field out.  With `true`, GCC and Clang
compile each of the target's own C and Objective-C sources with `-fwrapv`, which makes the result
wrap around.  `clang-cl` gets no flag, because it does this by default, and neither does `cl.exe`,
which documents none.  Consumers' compiles never get the flag, and `-fno-wrapv` among the flags a
build adds overrides it.

The setting does not cover C++ or Objective-C++, partly because Clang refuses to import a C++ module
compiled with the other setting.  A build is refused if a target that sets `wrapv` compiles such a
source on the platform the build is for, a generated one included.  Move the C sources that need the
setting into a target of their own.

### Header units

With GCC 15 or later, LLVM Clang 18 or later, Apple Clang 21 or later, `clang-cl` 20 or later, or
MSVC `cl.exe` 19.44 or later (Visual Studio 2022 17.14), a C++20 or newer source can import a
package header.  What this section says of Clang also applies to `clang-cl`, except that Cabin
refuses `import std;` there, and what it says of MSVC is about `cl.exe` alone.  Microsoft's C++
library can need a newer `clang-cl` for its own headers: that of MSVC 14.52 needs version 22.
Declare each direct import under the file that imports it.
A compiler's scan for named modules can omit header imports or need the compiled headers itself,
so these declarations also work in a program with no named module and no scanner.

```toml
[target.app]
type = "executable"
cxx-standard = "c++20"
sources = ["src/main.cc", "src/other.cc"]
include-dirs = ["include"]

[target.app.header-units]
"src/main.cc" = ["src/local.hpp", "include/answer.hpp", "@system/vector"]
"src/other.cc" = ["include/answer.hpp"]
"include/answer.hpp" = ["include/detail.hpp"]
```

Here `main.cc` can write `import "local.hpp";`, `import <answer.hpp>;` and
`import <vector>;`.  The header `answer.hpp` can write `import "detail.hpp";`.

- For a package header, list the file the compiler finds with its usual search order, relative
  to the manifest.  List it once even if a source imports it under two spellings, and in only
  one of these three forms: Clang rejects a second compiled copy of a file.
  The compiler searches beside the declared path for quoted includes inside the header, so a
  symlink in another directory can change which files it finds.
  GCC and MSVC look a compiled header up by its path, so do not import it through a symlink to
  the declared file.  With GCC, also import it without `.` or `..` components.
- For a [build script](build-scripts.md) output, use `@out/` followed by the path under
  `CABIN_OUT_DIR`.  The script still needs to report the include directory.
- For a system header, use `@system/` followed by the name inside the angle brackets.
  The compiler looks it up with the target's include paths.  The name cannot start with `-` or `@`.
  Cabin tracks new matches in declared include directories. Run `cabin clean` if a file
  added to a compiler's built-in search path or a directory in raw flags changes the lookup.
  With GCC, a directory or response file in raw flags must be absolute for this lookup.
  With MSVC, Cabin itself looks in the directories of `/I` and `/external:I`, in the order of
  the command, and then in those of `INCLUDE`.  It reads no response file in raw flags and not
  the `CL` variable, and a directory in raw flags must be absolute.

Use forward slashes and omit `.` and `..` components.  With Clang, the path of a compiled header,
which starts with the build directory, cannot contain `=`.  With MSVC, neither can the path of the
header.  With GCC, that path and the paths of
the header and of a source that imports it can contain only ASCII characters other than a blank
and `?`.

A source that imports header units and [named modules](#c-modules) needs `g++-mapper-server` with
GCC.  It is part of GCC, and GCC finds it by itself.  GCC 16 or later cannot
build such a source when its path below the package or that of the build directory contains a
single or double quotation mark, or a backslash outside Windows.

Two kinds of source cannot import header units, because of how Clang loads them.  Cabin refuses
them with every compiler:

- A C++ [module interface or partition](#c-modules).  Clang refuses to load two compiled forms of
  one header, and an interface would pass its own to every importer.  Write `#include` in the
  interface's global module fragment.  Its importers can still import the same header.
- A source that compiles after a [precompiled header](#precompiled-headers).  Clang can fail to
  import a header whose text it has already read.  List the source in `pch-exclude`.

For the same reason, put imports of header units before the `#include`s in a source, or it does
not compile with Clang.  An
`#include` of another header can bring in the same text: `#include <string>` before
`import <vector>;` fails.

A source can use header units together with [`import std;`](#importing-the-standard-library).
Clang 20 and older can reject that when a header unit contains standard library headers, as
`@system/vector` does.  The errors name different definitions or an ambiguous reference in `std`.
Clang 23 accepts it.  With an older version, leave such a header out of the table: `import std;`
already provides the standard library.

A header in this table cannot itself import `std` or another named module, so write `#include`
there.

Cabin compiles each header separately with the importing source's settings.  Targets in one
package with the same settings share the compiled header and must agree on its direct imports.
Put a definition the header needs in the target's `defines`.  A macro defined in the importing
file cannot configure a header unit.  Its macros become visible at the import.  Keep ordinary
`#include`s out of this table.  The compiler can translate an include of an available header unit
into an import.

A build or check writes a `.pcm` (Clang), `.gcm` (GCC) or `.ifc` (MSVC) for each needed unit.  MSVC
also writes an object, which Cabin links into the target or archives into its library.  The units of
the other compilers add nothing to the link.

With MSVC, only that object initializes an `inline` variable of the header, and a program takes the
object from a static library only if it uses such a variable.  Calling an `inline` function of the
header is not enough.  If a constructor must run although nothing uses its variable, for example to
register something, `#include` the header instead of importing it, in a library source that the
program uses.

Clang treats header units as experimental.  With `-Werror`, disable that warning with
`-Wno-experimental-header-units`.  If Clang warns about a system header pragma in the
main file, use `-Wno-pragma-system-header-outside-header`.  Use [`cabin tidy`](tidy.md)
after a build with the same LLVM release as `clang-tidy`, which cannot read what GCC or MSVC compiled.

### Precompiled headers

A target whose sources share a heavy set of includes can name a header that collects them, and
Cabin precompiles it once instead of parsing it again for every source:

```toml
[target.app]
type = "executable"
sources = ["src/main.cc", "src/parse.cc", "src/legacy.cc", "src/hash.c"]
cxx-pch = "src/pch.h"
c-pch = "src/c_pch.h"
pch-exclude = ["src/legacy.cc"]
```

The key names the language: `cxx-pch` serves the target's C++ sources, `c-pch` its C sources.
The value is a path inside the package, relative to `cabin.toml`.  `pch-exclude` lists sources
that compile without it, each exactly as `sources` or a
[conditional list](#platform-conditional-sources) names it; there are no globs.  Each source that
reads the header compiles as if `#include "src/pch.h"` came ahead of its first line.  The header
belongs to the target alone: it never reaches the target's dependents, and a `header-only` target
cannot declare one.

The header is a forced prefix, so keep every source buildable without it.  A source still
includes what it uses, and each builds with `--no-pch`, which compiles the target with no
precompiled header and no prefix.  What the header defines is visible in every source that reads
it, and a source cannot define a macro the header reads ahead of it.  A compile that reads the
header refuses flags that force an include or manage a precompiled header themselves, since the
header comes first: flags that start with `-include`, `-imacros` or `-chain-include`, `--include`
and `--imacros` with or without `=`, and flags that start with `/FI`, `/Yc`, `/Yu` or `/Fp` (or
`-FI`, `-Yc`, `-Yu`, `-Fp`).  A flag for GCC or Clang also counts behind `-Wp,` or `-Xclang=`, and,
when Cabin precompiles the header, in a [response file](profiles.md#files-that-flags-name) or a file
that `--config` names.  Run `cabin build` rather than Ninja after you edit such a file.  Cabin can
miss a flag in a configuration file that Clang loads by itself, in a file named behind `-Wp,` or
`-Xclang=`, or behind `-Wp,` or `-Xpreprocessor` in a file that GCC reads.  Include such a header
from the precompiled one instead.  GCC and Clang cannot precompile the header with
[`-save-temps`](environment-variables.md#the-compiler-flag--save-temps) either, nor can GCC with
`-no-integrated-cpp` or, for a C header, `-traditional-cpp`, or Clang with `-ignore-pch`.  Cabin
does not see `-ignore-pch` in a response or configuration file, since Clang does not list it.

Cabin precompiles the header once for each set of compile flags the target's sources of that
language share; the flags a source's `instruction-sets` add are part of its set.
The header and what it includes are dependencies of the precompile: editing any of them
precompiles again and recompiles the sources that read it.  Sources a build script generates read
the header like declared ones, and the header may include a header a build script generates.  The
build script itself, and a library a build script supplies as `external`, compile without it.

| Compiler | What Cabin passes |
|----------|-------------------|
| GCC | Cabin passes `-x c-header` for C or `-x c++-header` for C++ to produce a `.gch`. Cabin forces the header into a generated file to avoid a warning for `#pragma once`. A source reads the `.gch` through `-include` of a stub beside it. When GCC rejects the `.gch`, `-Winvalid-pch` says why and the stub stops the compile with `#error`, so a source never quietly compiles without it. |
| Clang, Apple Clang | `-x c-header` for C or `-x c++-header` for C++ writes a `.pch`. A source reads it with `-include-pch`, and Clang stops the compile when it does not match. |
| MSVC `cl.exe`, `clang-cl` | `/Yc` writes the `.pch` from a generated source; a source reads it with `/Yu`, `/FI`, and `/Fp`. The object the precompile writes is linked into the target, or archived into its library. |

Some compiles do without the header:

- a source in `pch-exclude`;
- an Objective-C or Objective-C++ source, which cannot read a header precompiled as C or C++;
- a C++ module source (`.cppm` and the other module extensions), including internal partitions,
  since forcing a header before the module source can make it ill-formed;
- with GCC, C++ sources compiled with [modules](#c-modules) enabled.  GCC can still use the C
  precompiled header for C sources in the same target.  With Clang and MSVC, a source that
  imports a module reads the precompiled header, and so does its scan;
- every compile, when Cabin does not know how the compiler precompiles a header.

`--verbose` names each source that compiles without the declared header and why.  A header that
no compile reads at all is a warning, and nothing is precompiled for it.

`cabin check` and `compile_commands.json` give each source the header itself (`-include`,
`/FI`) rather than the precompiled form, which only the compiler that wrote it can read.  A check
of a target that uses C++ modules is the exception: its C++ sources compile with the precompiled
form, as the build does.  So does what a build script needs, which a check builds.  Under `--no-pch` neither has a prefix.

With GCC, a build uses only precompiled headers that Cabin built: a hand-made `.gch` beside a header
is not used.

Cabin skips the [compiler wrapper](compiler-cache.md) for sources it scans for
[C++ modules](#c-modules), even when they read a precompiled header.  With GCC,
a wrapper other than `ccache` (one whose file name, less `.exe`, is not `ccache`) is left off the
compile that writes a precompiled header and off the sources that read it, in `cabin check` too.
What GCC preprocesses for such a source names the precompiled file and holds none of it, and
ccache alone reads that file, so another cache would reuse an object from before the header
changed.  ccache does not cache a compile that reads a precompiled header unless it is configured
for them (`sloppiness = pch_defines,time_macros`, and for Clang `-Xclang -fno-pch-timestamp`),
which Cabin leaves to you.

`cabin package` archives the header, and the registry verifier requires it, like a source.

## Default-build vs. explicit selection

Without a flag that selects targets, `cabin build` and `cabin check` take every target of the
selected packages except tests and examples.  These flags select others and combine, and those that
take a name can be repeated:

| Flag | Selects |
| --- | --- |
| `--lib <NAME>` | that `library`, `shared-library`, `plugin`, or `header-only` target |
| `--bin <NAME>`, `--test <NAME>`, `--example <NAME>` | that `executable`, `test`, or `example` target |
| `--bins`, `--tests`, `--examples` | every target of the kind |
| `--all-targets` | every target; Cabin then ignores the flags above and does not check their names |

- Cabin looks for a name in the [selected packages](workspaces.md#package-selection-flags) and takes
  it from every one that has a target of that name and the flag's kind.  If none has, that is an
  error.
- `--all-targets` selects no more packages (combine it with `--workspace` for every member) and
  enables no features, though the dev dependencies it activates can request some, as under `cabin
  test`.
- A target whose [`required-features`](features.md#feature-gated-targets) are not all enabled is
  skipped.  Naming it, with a flag or in the `deps` of another target, is an error, and so is a
  selection that leaves no target.
- To get the program of a `test` or `example` target, select that target.  Naming it in the `deps`
  of another is not enough.
- `cabin build` does not run the tests: `cabin test` builds and runs them, all or those that `--test
  <NAME>` names (see [`testing.md`](testing.md)).  `cabin run --example <NAME>` builds and runs one
  example.

## Output paths

Programs, tests and examples are written to:

```
<build-dir>/<profile>/packages/<pkg>/<target>
```

For Windows, the name ends in `.exe`.

`<build-dir>` defaults to `build/` in the workspace root, or beside the manifest of a package loaded
without a workspace; `<profile>` is the name of the [profile](profiles.md), `dev` by default.  A
`--target <triple>` build puts the same tree under `<build-dir>/.targets/<triple>/`.

Cabin resolves a relative `--build-dir` or `CABIN_BUILD_DIR` against the current directory, and a
relative `[paths] build-dir` against the directory of its config file.  On Linux and macOS, `..` in
the path follows symlinks; on Windows it does not.

A build refuses two outputs that would share a path, before it writes either (see [target
names](manifest.md#targetname)).

## Dependency-kind policy summary

| Kind                 | `cabin build` | `cabin test` |
| -------------------- | ------------- | ------------ |
| `[dependencies]`     | included      | included     |
| `[dev-dependencies]`   | declaration-only | included for selected packages |

`cabin tidy` includes dev dependencies as `cabin test` does, and so does a `cabin build`, `cabin
check`, or `cabin run` that selects a test or an example.  A test or example that uses a [registry
package](tidy.md#versioned-dependencies) is an error in `cabin tidy`.  The dev dependencies of a
dependency are not included, unless it is a selected package too.

## Packaging behavior

`cabin package` archives the sources that every target lists, tests and examples included, so that
whoever gets the package can build them.  It does not run build scripts: if you set
[`include`](manifest.md#package), list the files that they read too.  The archive of a
[recipe](artifacts.md#recipes) has none: Cabin gets them from the upstream archive.

The package metadata and the index do not list the targets; the archived `cabin.toml` does.  They
hold only the [`standards` table](package-index.md#standard-metadata) and the [`links`
claims](package-index.md#links-metadata) of the targets, which Cabin needs before it downloads the
archive.

## Limitations

- Cabin does not look inside test programs: one `test` target is one test, in JUnit reports (`cabin
  test --junit <path>`) too.
- Cabin does not find targets in `tests/` or `examples/` by itself.
