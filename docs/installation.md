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

On Windows the default toolchain is MSVC.  `clang-cl` and MinGW-w64 GCC work too; other GCC and
Clang toolchains are untested there (see [Windows / MSVC](toolchains.md#windows--msvc)).

## Runtime Requirements

The prebuilt binaries need:

- **Linux:** glibc 2.39 or newer (Ubuntu 24.04, Debian 13).  On an older distribution, build from
  source with `cargo install cabinpkg` instead.
- **macOS:** macOS 11 or newer on Apple silicon.
- **Windows:** Windows 10 or newer and the [Microsoft Visual C++
  Redistributable](https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist), which
  Visual Studio and its Build Tools install with the C++ toolset.

Install the tools needed by your commands on `$PATH`.  In the table, the build commands are `cabin
build`, `check`, `run`, `test`, `tidy`, `install` except with `--list`, and `publish` unless
[`--no-verify` or `--verified`](package-format.md#publish-verification) makes it skip the build.
The sources that count are those of the targets that you build and of every library that they
[use](manifest.md#target-dependencies), also from other packages, and for `check` and `tidy` too.
The [build scripts](build-scripts.md#how-a-script-is-built) of these packages, and what the scripts
use, count as well, except for `tidy`: a `build.cpp` needs a C++ compiler.  For `tidy`, the tests
and examples of the selected packages count too.

| Tool | Required by | Override |
| --- | --- | --- |
| C++ compiler - GCC/Clang (`c++`, `clang++`, `g++`) on Unix; MSVC (`cl`) on Windows | the build commands, when there are C++ sources, or [Objective-C++](targets.md) with a compatible driver | `CXX` |
| C compiler - GCC/Clang (`cc`, `clang`, `gcc`) on Unix; MSVC (`cl`) on Windows | the build commands, when there are `.c` sources, or [Objective-C](targets.md) with a compatible driver | `CC` |
| At least one of the two compilers | the build commands even for a header-only library, `cabin metadata` and `cabin explain build-config` | |
| Static-library archiver - `ar` on Unix; `lib` on Windows | the build commands even for a header-only library, `cabin metadata` and `cabin explain build-config` | `AR` |
| Ninja (≥ 1.10; ≥ 1.11 to build [C++ modules](targets.md#c-modules)) | the build commands except `cabin tidy` | `NINJA` |
| `pkg-config` | builds in which a build script reports a [`pkg-config` line](system-dependencies.md) | `CABIN_PKG_CONFIG` |
| `clang-format` | [`cabin fmt`](fmt.md) | `CABIN_FMT` |
| Git | `cabin package` and `cabin publish` with [default file selection](package-format.md#include--exclude-policy) in a Git checkout | — |
| `run-clang-tidy` | [`cabin tidy`](tidy.md) | `CABIN_TIDY` |

Cabin 0.18.0 stops when it finds no C++ compiler, even if a project has only C sources.  To build
such a project without one, set `CXX` to the C compiler, for example `CXX=cc`.  That release has no
`cabin install`, and its `cabin publish` never builds the package, not even with `--dry-run`.

On **Windows**, Cabin finds an installed Visual Studio or its Build Tools by itself, so you need no
Developer Command Prompt.  In one, Cabin uses the toolset that it selects (see [Toolchain
discovery](toolchains.md#toolchain-discovery)).  `cabin fmt` and `cabin tidy` need LLVM's
`clang-format` and `run-clang-tidy`, as on other systems.  Windows cannot start `run-clang-tidy` by
its name, because it is a Python script: set `CABIN_TIDY` to an executable that starts it.

Commands that the table does not name, such as `cabin resolve` and `cabin tree`, need none of these
tools, and neither does `cabin explain` for a `package`, `target`, `source`, or `feature`.  See
[Toolchains](toolchains.md) for how Cabin chooses the compiler.
