# Installation

## Install Methods

The installed command is `cabin`.  Building a project takes more tools, such as Ninja and a compiler:
[Runtime Requirements](#runtime-requirements) lists them.

### Release archive

Download the archive for your platform from the
[releases page](https://github.com/cabinpkg/cabin/releases), unpack it, and put the binary (`cabin`,
or `cabin.exe` on Windows) in a directory on your `PATH`.  There are archives for Linux and Windows
on x86-64 and 64-bit Arm, and for macOS on Apple silicon.  [Runtime
Requirements](#runtime-requirements) lists what the binaries need to run.

On macOS, download the archive with `curl -LO <url>` instead of a browser.  macOS refuses to run a
program from a browser download that Apple has not notarized, and Cabin's binary is not notarized.

The release archives ship no checksum files; each carries a GitHub artifact attestation instead,
which `gh attestation verify <archive> --repo cabinpkg/cabin` checks.

### cargo-binstall

With [`cargo-binstall`](https://github.com/cargo-bins/cargo-binstall) installed, run:

```sh
cargo binstall cabinpkg
```

This uses Cabin's release archives when a matching binary is available, and builds from source
otherwise.  It installs only the binary; `LICENSE` and, from 0.19.0 on, the notices for third-party
code stay in the release archive.

### crates.io

Cabin is published as the `cabinpkg` package on crates.io.  With a Rust toolchain (1.99 or newer) and
a C compiler and archiver (see the
[INSTALL.md](https://github.com/cabinpkg/cabin/blob/main/INSTALL.md#prerequisites) prerequisites) on
`$PATH`, build it from source:

```sh
cargo install cabinpkg
```

### Third-party package managers

Community-maintained packages are not provided or endorsed by the Cabin maintainers.
[Repology](https://repology.org/project/cabin-cpp-package-manager/versions) tracks downstream
availability as it appears.

### Git checkout

See [INSTALL.md](https://github.com/cabinpkg/cabin/blob/main/INSTALL.md) for the prerequisites and
build steps.  Use this when you need an unreleased revision or want to verify a build locally.

## Supported Operating Systems

- Linux (GCC / Clang)
- macOS (Clang / Apple Clang)
- Windows (MSVC - `cl.exe` / `lib.exe`; MinGW-w64 GCC with `--target x86_64-w64-mingw32`)

On Windows the default toolchain is MSVC.  MinGW-w64 GCC is tested through `--target
x86_64-w64-mingw32`; other GCC/Clang-style toolchains there are best-effort (see
[toolchains.md](toolchains.md#windows--msvc) for the dialect model, what is supported, and the
known limitations).

## Runtime Requirements

The prebuilt binaries need:

- **Linux:** glibc 2.39 or newer (Ubuntu 24.04, Debian 13).  On an older distribution, build from
  source with `cargo install cabinpkg` instead.
- **macOS:** macOS 11 or newer on Apple silicon.
- **Windows:** Windows 10 or newer and the [Microsoft Visual C++
  Redistributable](https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist), which
  Visual Studio and its Build Tools install with the C++ toolset.

Install the tools needed by your commands on `$PATH`.

| Tool | Required by | Override |
| --- | --- | --- |
| C++ compiler - GCC/Clang (`c++`, `clang++`, `g++`) on Unix; MSVC (`cl`) on Windows | `cabin build` / `cabin run` / `cabin test` / `cabin tidy` when the selected targets contain C++ sources, or [Objective-C++](targets.md) with a compatible driver | `CXX` |
| C compiler - GCC/Clang (`cc`, `clang`, `gcc`) on Unix; MSVC (`cl`) on Windows | the same commands for `.c` sources, or [Objective-C](targets.md) with a compatible driver | `CC` |
| Static-library archiver - `ar` on Unix; `lib` on Windows | `cabin build` / `cabin run` / `cabin test` / `cabin tidy` / `cabin metadata` / `cabin explain build-config` | `AR` |
| Ninja (≥ 1.10; ≥ 1.11 to build [C++ modules](targets.md#c-modules)) | `cabin build` / `cabin run` / `cabin test` | `NINJA` |
| `pkg-config` | builds in which a build script reports a [`pkg-config` line](system-dependencies.md) | `CABIN_PKG_CONFIG` |
| `clang-format` | [`cabin fmt`](fmt.md) | `CABIN_FMT` |
| Git | `cabin package` and `cabin publish` with [default file selection](package-format.md#include--exclude-policy) in a Git checkout | — |
| `run-clang-tidy` | [`cabin tidy`](tidy.md) | `CABIN_TIDY` |

Cabin 0.18.0 stops when it finds no C++ compiler, even if a project has only C sources.  To
build such a project without one, set `CXX` to the C compiler, for example `CXX=cc`.

On **Windows**, Cabin defaults to the MSVC toolchain and **auto-discovers** it: if `cl.exe` /
`lib.exe` and the `INCLUDE` / `LIB` environment are not already present, Cabin locates the installed
Visual Studio toolchain (via the [`find-msvc-tools`](https://crates.io/crates/find-msvc-tools)
crate) and supplies them for the build.  A stock Visual Studio / Build Tools install therefore works
**without** a Developer Command Prompt.  You may still run from a *Developer Command Prompt* or a
shell activated by `vcvarsall.bat` (or the
[`ilammy/msvc-dev-cmd`](https://github.com/ilammy/msvc-dev-cmd) GitHub Action) to pin a specific
toolset - Cabin uses an already-active environment as-is.  `cabin fmt` and `cabin tidy` still shell
out to `clang-format` / `run-clang-tidy` from an LLVM install, exactly as on Unix.

`cabin resolve`, `cabin update`, `cabin tree`, and the graph-only `cabin explain` subcommands
(`package`, `target`, `source`, and `feature`) do not require a compiler, archiver, or Ninja.

The archiver and at least one compiler (C or C++) are resolved when Cabin renders or plans a build
configuration.  Each compiler becomes required only when a build compiles sources of its language,
so a C-only project needs no C++ compiler.  `cabin metadata` and `cabin explain build-config` report toolchain details, so they need
the required tool slots for that build configuration to be resolvable; their `--version` capability
probes are fail-soft after resolution succeeds.  Ninja is only invoked by commands that run the
Ninja backend.  See [toolchains.md](toolchains.md) for compiler selection precedence and capability
detection.
