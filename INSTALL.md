# Installing Cabin from Source

To install a release, follow [Installation](https://cabinpkg.com/docs/installation/).  Build from
source if you need an unreleased revision or want to verify a build yourself.

## Prerequisites

- A [Rust toolchain](https://www.rust-lang.org/tools/install) (1.99 or newer) on the stable channel.
- A C compiler and archiver for the build script of `ring` (TLS), which compiles bundled C sources.
  GCC or Clang with `ar` on Linux, the Xcode Command Line Tools on macOS, or the Visual Studio Build
  Tools on Windows.  Windows on Arm also needs Clang.
- `git`.

These build Cabin itself.  [Runtime
requirements](https://cabinpkg.com/docs/installation/#runtime-requirements) lists the tools that
Cabin runs: C and C++ compilers, Ninja, and the tools behind `cabin fmt` and `cabin tidy`.

## Build

```sh
git clone https://github.com/cabinpkg/cabin
cd cabin
cargo build --release
```

The built binary lands at `target/release/cabin`.  Copy it onto a directory on your `$PATH`, or run
it directly:

```sh
./target/release/cabin --version
```

## Updating

```sh
git pull
cargo build --release
```
