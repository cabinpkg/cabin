# Cabin examples

Small C and C++ projects that you can build, run and change, one per directory.  Start with
[`hello-c/`](hello-c) or [`hello-cpp/`](hello-cpp).

The examples on this branch follow Cabin's development version.  With the 0.18.0 release, use [the
examples of that release](https://github.com/cabinpkg/cabin/tree/0.18.0/examples).

## Running an example manually

```sh
cd examples/hello-cpp
cabin run
```

`cabin run` builds the project first.  Each example's README has its commands and the output to
expect.

## Available examples

These depend on no registry package.

| Directory | What it demonstrates |
|---|---|
| [`hello-c/`](hello-c) | The smallest C project: one `executable` target with a `.c` source. |
| [`hello-cpp/`](hello-cpp) | The smallest C++ project: one `executable` target with a `.cc` source. |
| [`library-and-app/`](library-and-app) | A library and a program in one package.  The library's `include-dirs` reach the program. |
| [`header-only-lib/`](header-only-lib) | A `header-only` library and a program in one package. |
| [`library-with-tests/`](library-with-tests) | A library with two `test` targets, run with `cabin test`.  No test framework. |
| [`workspace-basic/`](workspace-basic) | A workspace of two packages: a library, and a program that depends on it by path. |
| [`feature-gated-targets/`](feature-gated-targets) | A library that can be built only when a feature is enabled, and a program that enables it. |
| [`platform-cfg/`](platform-cfg) | Defines and sources that depend on the platform. |
| [`assembly/`](assembly) | Assembly in a C program: GNU `.S` on Linux and macOS, MASM `.asm` on Windows. |
| [`simd-dispatch/`](simd-dispatch) | One C source compiled for SSE4.1, called only when the CPU has it. |
| [`precompiled-headers/`](precompiled-headers) | A precompiled header for C++ and one for C. |
| [`named-modules/`](named-modules) | A C++20 program that imports a named module from a local package. |
| [`build-script-header/`](build-script-header) | A build script that generates a header for a C program. |
| [`build-script-helper-lib/`](build-script-helper-lib) | A build script in C++ that uses a helper library to generate a C source. |
| [`build-script-generator/`](build-script-generator) | A build script that runs a code generator from another package. |
| [`build-script-sdk/`](build-script-sdk) | A package for zlib that uses the system's library or builds its own copy, for a C and a C++ program. |

## Registry dependencies

These examples use packages of the `cabin-ports` scope, the [foundation
ports](../docs/foundation-ports.md).  Each one names its package in two places of `cabin.toml`: with
a version under `[dependencies]` or `[dev-dependencies]`, and in the `deps` of the target that uses
it.

| Directory | Packages | What it demonstrates |
|---|---|---|
| [`zlib-usage/`](zlib-usage) | `zlib` | A C library. |
| [`cjson-usage/`](cjson-usage) | `cjson` | A C library. |
| [`xxhash-usage/`](xxhash-usage) | `xxhash` | A C library. |
| [`miniz-usage/`](miniz-usage) | `miniz` | A C library. |
| [`picohttpparser-usage/`](picohttpparser-usage) | `picohttpparser` | A C library whose version is the date of a commit. |
| [`inih-usage/`](inih-usage) | `inih` | A C library with an optional C++ interface. |
| [`sqlite3-usage/`](sqlite3-usage) | `sqlite3` | A C library and its feature `single-threaded`. |
| [`sqlite-todo/`](sqlite-todo) | `sqlite3` | A todo list in memory: `sqlite3_exec`, then a prepared query. |
| [`libpng-usage/`](libpng-usage) | `libpng`, `zlib` | A package that depends on another one, which the program also uses directly. |
| [`png-info/`](png-info) | `libpng` | A PNG image written and read in memory, with zlib only as libpng's dependency. |
| [`stb-usage/`](stb-usage) | `stb` | A header-only C library whose functions are compiled in one source of the program. |
| [`uthash-usage/`](uthash-usage) | `uthash` | A header-only C library. |
| [`fmt-usage/`](fmt-usage) | `fmt` | A C++ library. |
| [`tinyxml2-usage/`](tinyxml2-usage) | `tinyxml2` | A C++ library. |
| [`spdlog-usage/`](spdlog-usage) | `spdlog` | A header-only C++ library. |
| [`nlohmann-json-usage/`](nlohmann-json-usage) | `nlohmann_json` | A header-only C++ library. |
| [`json-cli/`](json-cli) | `nlohmann_json` | A JSON document read and summarized. |
| [`cli11-usage/`](cli11-usage) | `cli11` | A header-only C++ library. |
| [`cli-with-spdlog/`](cli-with-spdlog) | `cli11`, `fmt`, `spdlog` | A command-line program that makes spdlog use the separate fmt package. |
| [`googletest-usage/`](googletest-usage) | `googletest` | A `test` target that uses GoogleTest, a dev-dependency. |
| [`unit-test-gtest/`](unit-test-gtest) | `googletest` | A fixture, value assertions and exception assertions. |
| [`catch2-usage/`](catch2-usage) | `catch2` | A `test` target that uses Catch2 and the `main` it brings. |
| [`workspace-app-and-lib/`](workspace-app-and-lib) | `fmt` | A workspace in which only the library depends on a registry package. |

Cabin looks for the packages in the hosted registry unless you name another one.  During its private
alpha, that registry serves packages only to the accounts it admits, signed in with `cabin login`
(see [Remote registry protocol](../docs/remote-registry.md)).

Without such an account, publish the packages' recipes from the
[`cabin-ports/ports`](https://github.com/cabin-ports/ports) repository into a registry in a local
directory.  The 0.18.0 release cannot read these recipes, so use a Cabin [built from
`main`](../INSTALL.md).  From the root of this repository, for zlib:

```sh
git clone https://github.com/cabin-ports/ports ../cabin-ports
cabin publish --manifest-path ../cabin-ports/ports/zl/zlib/1.4.0/cabin.toml --registry-dir ../registry
cd examples/zlib-usage
cabin run --index-path ../../../registry
```

`cabin publish` downloads the library's sources from its project and tests the package before it
adds it.  Publish `zlib` before `libpng`, which depends on it.

The READMEs of the examples show the commands for the hosted registry.  With a local one, add
`--index-path ../../../registry` to each `cabin build`, `run` and `test`, before any `--`.

Cabin caches the packages it downloads and uses them again in later builds.  To build without the
network, see [Vendoring and offline mode](../docs/vendoring-offline.md).

## Running every example's tests through Cargo

This section is for work on Cabin itself.  Its integration tests copy each example into a temporary
directory, then build and run it with the `cabin` of the same checkout.  From the repository root:

```sh
cargo test --test cabin_examples
cargo test --test cli cxx_modules:: -- --show-output
```

The tests need Ninja and a C/C++ compiler.  The second command runs the [module
tests](../crates/cabin/tests/cli/cxx_modules.rs), which need Ninja 1.11 or later.  Look for
`checked, built and ran the named module example` for each compiler tested.  A skip for lack of a
supported compiler or `running 0 tests` (as on Windows builds without the module tests) means the
example did not run.

The tests of the examples under [Registry dependencies](#registry-dependencies) are `#[ignore]`d,
because they download the sources of the packages.  They take the `ports/` directory of a checkout
of [`cabin-ports/ports`](https://github.com/cabin-ports/ports) at the commit that the file
`ports-revision` in the repository root names, which must be on that repository's `main`:

```sh
git clone https://github.com/cabin-ports/ports ../cabin-ports
git -C ../cabin-ports merge-base --is-ancestor "$(cat ports-revision)" origin/main
git -C ../cabin-ports checkout --detach "$(cat ports-revision)"
FOUNDATION_PORTS_DIR=../cabin-ports/ports cargo test --test cabin_examples -- --ignored
```

The tests publish those recipes into a local file registry and build each example with
`--index-path`.  `cargo perf run --ports` and `cargo fuzz-seeds --ports` take the same directory.
Neither the `cabin` CLI nor the website reads the pin, which moves only through a pull request to a
newer commit on that `main`.
