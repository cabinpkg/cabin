# `cabin new` and `cabin init`

`cabin new` and `cabin init` generate a single-package project.  In an empty directory both
generate identical files for the same name and options: a `cabin.toml`, a `src/` tree and a
`.gitignore`.  Libraries also get public headers unless you use `--modules`.  `cabin init` can
[take a program that is already there](#binary-scaffold-default) instead of a new one.

- `cabin new <path>` creates a new directory at `<path>` and fills it with the scaffold.  `<path>`
  must not already exist.
- `cabin init` initializes the current directory.  The directory may already contain user files; the
  scaffold never overwrites them.

The default is a **C++17 binary** (an `executable` target). Pass `--lib` for a library.
Cabin rejects `--bin --lib` and `--c --modules` before creating any directories or files.

## C17 scaffolds (`--c`)

On `main`, use `--c` with either command. Cabin 0.18.0 lacks this option.

```sh
cabin new --c hello
cd hello
cabin run
```

The executable uses `src/main.c`. For a library, run `cabin init --c --lib --name quick-math`
in an existing directory. It creates `include/quick-math/quick-math.h` and `src/quick-math.c`.
Include `<quick-math/quick-math.h>` from C or C++ to call `cabin_add_quick_math(1, 2)`.
Both templates set `c-standard = "c17"`. Neither requires a C++ compiler.

## Binary scaffold (default)

```
<dest>/
  cabin.toml
  src/
    main.cc
  .gitignore
```

The manifest declares a single `executable` target named after the package:

```toml
[package]
name = "hello"
version = "0.1.0"
cxx-standard = "c++17"

[target.hello]
type = "executable"
sources = ["src/main.cc"]
```

`src/main.cc` is a minimal `int main` that prints a greeting and returns zero.

When the directory already has a program, `cabin init` leaves it unchanged and lists it in `sources`
instead.  It takes the first of `main.cc`, `main.cpp`, `main.cxx` and `main.c` that is in `src/`, or
else beside `cabin.toml`; with `--c` only `main.c` counts, and with `--modules` it always uses
`src/main.cc`.  For a C program the manifest declares `c-standard = "c17"`.  Add the program's other
source files to `sources` yourself, and [the second standard](language-standards.md) when it mixes C
and C++.

## Library scaffold (`--lib`)

```
<dest>/
  cabin.toml
  include/
    <package>/
      <package>.hpp
  src/
    <package>.cc
  .gitignore
```

The manifest declares a single `library` target with a public `include/` directory:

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

The generated header (`include/<package>/<package>.hpp`) and the implementation source
(`src/<package>.cc`) define a minimal `add(int, int)` function inside a namespace derived from the
package name.  Hyphens in the package name are mapped to underscores when forming the C++ namespace
identifier (so `hello-world` becomes `namespace hello_world`), and a run of underscores collapses to
one.  A name starting with a digit gains a `lib_` prefix (`9lives` becomes `namespace lib_9lives`),
and a C++ keyword gains a trailing underscore (`class` becomes `namespace class_`), as does `main`,
which a program that includes the header defines as a function; the on-disk file paths keep the
original package name.

Existing header / source files at those paths are preserved unchanged.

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

- A binary's `src/main.cc` imports the module and exits with whether its `add(int, int)` adds; the
  `executable` target lists both sources.  The program includes no header, so that a package may
  be named as something a header declares (`log`, `time`): a source that includes that header
  beside the namespace does not compile.
- A library is the module alone: its `library` target lists `src/<package>.cppm` and has no
  `include/` tree, since a target that depends on it imports the module instead of including a
  header.

Building a module needs a toolchain from the
[table of those that build them](targets.md#c-modules); with another, such as Apple Clang,
`cabin build` stops with the reason before it compiles anything.

## `.gitignore`

Both `cabin new` and `cabin init` create a `.gitignore` at the destination when one does not already
exist.  An existing `.gitignore` is preserved verbatim - Cabin never appends to it or rewrites it.

The generated file ignores Cabin's default build-output directories:

```
/build/
/dist/
```

`cabin.lock` is intentionally **not** ignored.  Cabin recommends committing the lockfile so
collaborators and CI converge on the same resolution; see [`lockfile.md`](lockfile.md).

## Package name

Package names follow the [package-name grammar](manifest.md#package): `[a-z0-9][a-z0-9_-]*`.
`cabin new` and `cabin init` scaffold a bare name and no license; add a `<scope>/` to
`[package].name` and a [`license`](manifest.md#license) before publishing.

When `--name` is omitted, the package name is derived from the final path component, lowercased
(`cabin new path/to/hello-world` produces `hello-world`; `cabin new Boa` creates the directory
`Boa` with the package `boa`); this is the only place Cabin lowercases a package name.  If the
lowercased component is not a valid bare package name, Cabin falls back to `cabin-package`.
This includes Windows device names such as `con`, even on other platforms.

Pass `--name <name>` to override the derived name.  The override is used verbatim: `--name Boa` is
rejected with a suggestion of `boa`, as is any other name outside the grammar.

## Errors

`cabin new` and `cabin init` produce actionable diagnostics for:

- `--bin` used together with `--lib`;
- `--c` used together with `--modules`;
- an invalid or scoped `--name` (the message names the grammar and suggests the lowercase spelling
  when that alone would make it valid);
- a destination that already exists (for `cabin new` - the message suggests `cabin init` for that
  case);
- a parent directory that does not exist (for `cabin new`);
- a pre-existing `cabin.toml` (rejected; nothing is overwritten).

When validation fails, `cabin new` removes the destination directory it created so a partially
scaffolded layout does not survive a validation error.
