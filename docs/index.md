# Cabin Docs

Cabin is a package manager and build system for C and C++.  A project can mix both languages: each
has its own standard and its own compiler.

Cabin is inspired by Cargo, not compatible with it.  [Cargo-inspired
interface](cargo-inspired-interface.md) lists what is the same and what differs.

These pages describe Cabin's `main` branch, which can have features that no release has yet.  The
pages for a release are in the `docs/` directory of its tag, such as
[0.18.0](https://github.com/cabinpkg/cabin/tree/0.18.0/docs).

## Quickstart

[Install Cabin](installation.md) and [the tools it needs](installation.md#runtime-requirements),
then create and run a C++ program:

```sh
cabin new hello
cd hello
cabin run
```

Besides `src/main.cc`, `cabin new` writes this `cabin.toml`:

```toml
[package]
name = "hello"
version = "0.1.0"
cxx-standard = "c++17"

[target.hello]
type = "executable"
sources = ["src/main.cc"]
```

List each further source in `sources`.  For a C program, a library or a C++ module, see [`cabin new`
and `cabin init`](new-and-init.md).

## Add a dependency

Create a library next to the program and add it as a dependency.  In `hello`:

```sh
cabin new --lib ../greeter
cabin add --path ../greeter
```

`cabin add` writes `greeter` under `[dependencies]`, which makes the package available.  To use its
library, name it in the `deps` of the target:

```toml
[target.hello]
type = "executable"
sources = ["src/main.cc"]
deps = ["greeter"]

[dependencies]
greeter = { path = "../greeter" }
```

`src/main.cc` can now include the library's header:

```cpp
#include <greeter/greeter.hpp>
#include <iostream>

int main() {
    std::cout << greeter::add(1, 2) << "\n";
    return 0;
}
```

`cabin run` builds the library and the program, and prints `3`.

A dependency can also come [from a registry](foundation-ports.md#consuming-a-foundation-port).  To
build several packages together, see [Workspaces](workspaces.md).

## Where to start

- [Targets](targets.md): libraries, programs, tests, and what each target compiles and links.
- [Dependency kinds](dependency-kinds.md): dependencies for the build, for tests and for build
  scripts.
- [Testing](testing.md): test targets and `cabin test`.
- [Build profiles](profiles.md): `dev`, `release` and your own.
- [Toolchains](toolchains.md): how Cabin chooses and runs compilers.
- [`cabin.toml` reference](manifest.md): the manifest's tables and keys.
- [Configuration files](config.md) and [environment variables](environment-variables.md): settings
  outside the manifest.
- [Metadata, tree, and explain](metadata-tree-explain.md): ask Cabin what it resolved and why.
