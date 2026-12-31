# `cabin new` and `cabin init`

Both commands create a package: a `cabin.toml`, a first source file in `src/`, a `.gitignore` and,
for a library without `--modules`, a public header.  `cabin init` can also [use the program you
have](#binary-scaffold-default).

- `cabin new <path>` creates the directory `<path>`, which must not exist yet.  Its parent must.
- `cabin init` uses the current directory.  It never overwrites a file, and refuses a directory that
  already has a `cabin.toml`.

The default is a C++17 program.  Pass `--lib` for a library, `--c` for C17, or `--modules` for C++20
modules.  Cabin 0.18.0 lacks `--c` and `--modules`, and its `cabin init` uses no existing program
but `src/main.cc`.

## Binary scaffold (default)

`cabin new hello` creates

```
hello/
  cabin.toml
  src/
    main.cc
  .gitignore
```

with one `executable` target, named after the package:

```toml
[package]
name = "hello"
version = "0.1.0"
cxx-standard = "c++17"

[target.hello]
type = "executable"
sources = ["src/main.cc"]
```

`src/main.cc` prints a greeting.  To run it, enter `hello/` and run `cabin run`.

When the directory already has a program, `cabin init` leaves it unchanged and lists it in `sources`
instead.  It takes the first of `main.cc`, `main.cpp`, `main.cxx` and `main.c` that is in `src/`, or
else beside `cabin.toml`; with `--c` only `main.c` counts, and with `--modules` it always uses
`src/main.cc`.  For a C program the manifest declares `c-standard = "c17"`.  Add the program's other
source files to `sources` yourself, and [the second standard](language-standards.md) when it mixes C
and C++.

## Library scaffold (`--lib`)

`cabin new --lib greeter` creates

```
greeter/
  cabin.toml
  include/
    greeter/
      greeter.hpp
  src/
    greeter.cc
  .gitignore
```

with one `library` target:

```toml
[package]
name = "greeter"
version = "0.1.0"
cxx-standard = "c++17"

[target.greeter]
type = "library"
sources = ["src/greeter.cc"]
include-dirs = ["include"]
```

The header and the source define `add(int, int)` in a namespace named after the package.  A target
that depends on the library includes `<greeter/greeter.hpp>`.  [Add a
dependency](index.md#add-a-dependency) shows how.

Where the package name is no C++ identifier, the namespace differs from it: `hello-world` becomes
`hello_world` (a run of underscores becomes one), `9lives` becomes `lib_9lives`, and a C++ keyword
or `main` gets a trailing underscore, such as `class_`.  File names keep the package name.

## C17 scaffolds (`--c`)

```sh
cabin new --c hello
cd hello
cabin run
```

The program is `src/main.c`.  For a library, `cabin new --c --lib quick-math` creates
`include/quick-math/quick-math.h` and `src/quick-math.c`; include `<quick-math/quick-math.h>` from C
or C++ to call `cabin_add_quick_math(1, 2)`.

Both manifests set `c-standard = "c17"`, and neither needs a C++ compiler.  `--c` cannot be combined
with `--modules`.

## Module scaffolds (`--modules`)

`--modules` writes the package's code as a [C++ named module](targets.md#c-modules) in
`src/<package>.cppm`, and the manifest declares `cxx-standard = "c++20"`, the oldest standard a
module compiles as.  The module is named as the namespace is, with a trailing underscore for a
name the language refuses a module (`std`, `std23`, `module`, `import`).

```
cabin new --modules hello          cabin new --lib --modules greeter

hello/                             greeter/
  cabin.toml                         cabin.toml
  src/                               src/
    main.cc                            greeter.cppm
    hello.cppm                       .gitignore
  .gitignore
```

- A program's `src/main.cc` imports the module, calls its `add(int, int)` and returns 0 when the sum
  is right.  It includes no header, because a package may have the name of something that a header
  declares (`log`, `time`), and a source with both does not compile.
- A library is the module alone, without `include/`: a target that depends on it imports the module.

Not every compiler can build modules, Apple Clang for example: see the [table of
toolchains](targets.md#toolchains-for-user-defined-modules).  With another one, `cabin build` stops
with the reason before it compiles anything.

## `.gitignore`

The generated `.gitignore` ignores Cabin's default output directories:

```
/build/
/dist/
```

`cabin init` leaves an existing `.gitignore` as it is, so add the two lines yourself.  The first
build with a registry dependency writes a [`cabin.lock`](lockfile.md).  Commit it, so that everyone
and CI build with the same versions.

## Package name

Without `--name`, the package is named after the directory, in lower case: `cabin new Boa` creates
the directory `Boa` with the package `boa`.  When that is no [valid package
name](manifest.md#package), or is a Windows device name such as `con`, the package is named
`cabin-package`.

`--name <name>` sets another name, without a scope.  It must be valid as you write it: lower-case
ASCII letters, digits, `_` and `-`, beginning with a letter or a digit, and no Windows device name.

To publish the package, add a `<scope>/` to its name and a [`license`](manifest.md#license) first.
