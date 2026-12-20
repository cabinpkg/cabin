# Cabin examples

User-facing runnable Cabin example projects, one per subdirectory.  Each example has its own
`cabin.toml`, sources, and `README.md`.

## What lives here vs. elsewhere

- `examples/` (this directory) - **user-facing Cabin (C/C++) example projects.** Each one is a real
  Cabin package that you can `cd` into and run `cabin build` against.  Cargo does not look at this
  directory.
- `crates/<name>/examples/` - **Cargo example targets for the Rust crates.** None exist today; this
  is where they would go if added.
- [`cabin-ports/ports`](https://github.com/cabin-ports/ports) - **curated foundation ports.**
  Port directories that adapt real upstream C/C++ libraries that do not yet ship a native
  `cabin.toml`, and the source the `cabin-ports/*` registry packages these examples depend on are
  published from.  A separate repository, not example projects; see
  [`docs/foundation-ports.md`](../docs/foundation-ports.md).

## Available examples

| Directory | What it demonstrates |
|---|---|
| [`hello-c/`](hello-c) | Smallest useful C project: one `executable` target with a `.c` source. |
| [`hello-cpp/`](hello-cpp) | Smallest useful C++ project: one `executable` target with a `.cc` source. |
| [`library-and-app/`](library-and-app) | A library target consumed by an executable target in the same package, with `include-dirs` propagation. |
| [`named-modules/`](named-modules) | A C++20 application that imports a named module from a local path dependency. |
| [`library-with-tests/`](library-with-tests) | A library plus two `test` targets, run with `cabin test`.  The example to read for unit testing. |
| [`header-only-lib/`](header-only-lib) | Authoring a `header-only` target (include-dirs, nothing compiled) consumed by an executable in the same package. |
| [`workspace-basic/`](workspace-basic) | A virtual workspace root with two members (`util` library, `cli` executable depending on `util` via a path dependency). |
| [`workspace-app-and-lib/`](workspace-app-and-lib) | A workspace whose internal `greeter` library depends on the `cabin-ports/fmt` registry package; the `app` member reaches fmt transitively through its path dependency. |
| [`feature-gated-targets/`](feature-gated-targets) | A feature-gated optional library: `required-features` on `[target.tls]`, the `tls` feature enabled on the dependency edge, and explicit `deps = ["netlib:net", "netlib:tls"]` links. |
| [`zlib-usage/`](zlib-usage) | Consuming the `cabin-ports/zlib` registry package. |
| [`cjson-usage/`](cjson-usage) | Consuming the `cabin-ports/cjson` registry package. |
| [`xxhash-usage/`](xxhash-usage) | Consuming the `cabin-ports/xxhash` registry package. |
| [`tinyxml2-usage/`](tinyxml2-usage) | Consuming the `cabin-ports/tinyxml2` C++ registry package. |
| [`sqlite3-usage/`](sqlite3-usage) | Consuming the `cabin-ports/sqlite3` registry package (SQLite amalgamation), including a `single-threaded` feature. |
| [`libpng-usage/`](libpng-usage) | Consuming the `cabin-ports/libpng` registry package, which itself depends on `cabin-ports/zlib`; the app calls zlib too, so it declares zlib directly. |
| [`fmt-usage/`](fmt-usage) | Consuming the `cabin-ports/fmt` C++ registry package. |
| [`spdlog-usage/`](spdlog-usage) | Consuming the header-only `cabin-ports/spdlog` C++ registry package. |
| [`googletest-usage/`](googletest-usage) | A `test` target linking the `cabin-ports/googletest` registry package, run with `cabin test`. |
| [`catch2-usage/`](catch2-usage) | A `test` target linking the `cabin-ports/catch2` registry package (amalgamation, package-supplied `main`), run with `cabin test`. |
| [`nlohmann-json-usage/`](nlohmann-json-usage) | Consuming the header-only `cabin-ports/nlohmann_json` registry package. |
| [`cli11-usage/`](cli11-usage) | Consuming the header-only `cabin-ports/cli11` registry package. |
| [`miniz-usage/`](miniz-usage) | Consuming the `cabin-ports/miniz` registry package (zip-sourced amalgamation). |
| [`stb-usage/`](stb-usage) | Consuming the header-only `cabin-ports/stb` registry package (implementation-macro pattern). |
| [`uthash-usage/`](uthash-usage) | Consuming the header-only `cabin-ports/uthash` registry package. |
| [`inih-usage/`](inih-usage) | Consuming the `cabin-ports/inih` C registry package. |
| [`picohttpparser-usage/`](picohttpparser-usage) | Consuming the `cabin-ports/picohttpparser` C registry package. |
| [`cli-with-spdlog/`](cli-with-spdlog) | A CLI app combining three `cabin-ports` packages - CLI11 flags, {fmt} formatting, spdlog logging - including the `SPDLOG_FMT_EXTERNAL` opt-in to the external fmt package. |
| [`unit-test-gtest/`](unit-test-gtest) | A library unit-tested with GoogleTest through `cabin test`: a fixture, value assertions, and exception assertions.  The example to read for framework-based testing. |
| [`json-cli/`](json-cli) | A JSON round trip on the header-only `cabin-ports/nlohmann_json` package: parse a document, read typed values, emit a derived summary. |
| [`sqlite-todo/`](sqlite-todo) | An in-memory todo list on the `cabin-ports/sqlite3` package: DDL/DML through `sqlite3_exec`, then a prepare/step/finalize query loop. |
| [`png-info/`](png-info) | An in-memory PNG encode/decode roundtrip on the `cabin-ports/libpng` package, pushing real image data across the transitive `libpng -> zlib` C package edge. |
| [`platform-cfg/`](platform-cfg) | Per-platform `[target.'cfg(...)']` defines and sources: one C++ source that compiles a different macro, and one C source per platform, on Windows (MSVC) vs.  Unix (GCC/Clang). |
| [`assembly/`](assembly) | Assembly sources in a C target: GNU `.S` through the GCC/Clang driver on Linux and macOS, MASM `.asm` through `ml64.exe` on Windows, selected per platform. |
| [`simd-dispatch/`](simd-dispatch) | Per-source instruction sets: one C source compiled with SSE4.1 on x86, called only after a run-time CPU check, and a baseline fallback everywhere else. |
| [`precompiled-headers/`](precompiled-headers) | A C++ and a C precompiled header (`cxx-pch`, `c-pch`) for one program's sources, with one source in `pch-exclude`; the program builds the same with `--no-pch`. |
| [`build-script-header/`](build-script-header) | A build script: `build.c` in the package's root generates a header before the C program compiles. |
| [`build-script-helper-lib/`](build-script-helper-lib) | A build script in C++ (`build.cpp`) that links a helper library from `[build-dependencies]` to generate a C source; the program stays C. |
| [`build-script-generator/`](build-script-generator) | A build script that runs a code generator declared in `[build-dependencies]`, by the path Cabin gives it. |
| [`build-script-sdk/`](build-script-sdk) | A package for zlib whose build script takes the library from the system (an SDK directory or `pkg-config`) or, with its `vendored` feature, leaves Cabin to build the sources it carries; a C and a C++ program use it. |

## Running an example manually

```sh
cd examples/hello-cpp
cabin build
cabin run
```

(`cabin run` builds and launches the package's `executable` target.  Each example's README spells
out the exact command if it differs.)

## Running every example's tests through Cargo

The repository ships integration tests that build and run each example using the in-tree `cabin`
binary.  From the repository root:

```sh
cargo test --test cabin_examples
cargo test --test cli cxx_modules:: -- --show-output
```

The second command runs the [module tests](../crates/cabin/tests/cli/cxx_modules.rs).
They require Ninja 1.11 or later. Look for `checked, built and ran the named module example`
for each compiler tested. A skip for lack of a supported compiler or `running 0 tests`
(as on Windows builds without the module tests) means the example did not run.

The tests copy each example into a temporary directory before building, so the source tree never
accumulates build output.  Tests that compile real sources fail with a clear message when Ninja or
a C/C++ compiler is missing.  The tests
for the examples consuming `cabin-ports/*` packages are `#[ignore]`d because they need outbound
network.  They take the `ports/` directory of a checkout of the
[`cabin-ports/ports`](https://github.com/cabin-ports/ports) commit that the repository-root
`ports-revision` file pins, which must be on that repository's `main`:

```sh
git clone https://github.com/cabin-ports/ports ../cabin-ports
git -C ../cabin-ports merge-base --is-ancestor "$(cat ports-revision)" origin/main
git -C ../cabin-ports checkout --detach "$(cat ports-revision)"
FOUNDATION_PORTS_DIR=../cabin-ports/ports cargo test --test cabin_examples -- --ignored
```

They publish those ports into a local file registry as recipes, beside the pinned upstream archives
they download, and build each example against that registry with `--index-path`.
`cargo perf run --ports` and `cargo fuzz-seeds --ports` take the same directory; neither the `cabin`
CLI nor the website reads the pin, which moves only through a pull request to a newer commit on that
`main`.
