# Cabin

![demo](https://cabinpkg.com/demo.gif)

Cabin is a package manager and build system for C and C++, inspired by Cargo.  You declare a
project's targets and dependencies in `cabin.toml`.  Cabin resolves the dependencies, plans the
build and runs it with Ninja.

Cabin suits conventional projects that want a simple, explicit, package-oriented workflow.  It is
not a fully programmable build system, and it
[differs from Cargo](https://cabinpkg.com/docs/cargo-inspired-interface/) where C and C++ need
different semantics.

Cabin is pre-1.0.  Some features may be incomplete, experimental, or subject to redesign.

## Installation

[Installation](https://cabinpkg.com/docs/installation/) covers the release archives,
`cargo binstall cabinpkg`, `cargo install cabinpkg` and
[the tools Cabin needs](https://cabinpkg.com/docs/installation/#runtime-requirements), such as a
compiler and Ninja.  To build Cabin from a Git checkout, see
[INSTALL.md](https://github.com/cabinpkg/cabin/blob/main/INSTALL.md).

## Quick start

Create and run a C++ program:

```sh
cabin new hello
cd hello
cabin run
```

[Creating a new package](https://cabinpkg.com/docs/new-and-init/) covers C programs, libraries and
C++ modules.  [Cabin Docs](https://cabinpkg.com/docs/) is the full documentation.

## Examples

[`examples/`](https://github.com/cabinpkg/cabin/blob/main/examples/README.md) has small C and
C++ projects that you can build, run and change.

## Community

See [GitHub Discussions](https://github.com/orgs/cabinpkg/discussions).

## Sponsorship

Support Cabin's ongoing development by [becoming a sponsor](https://github.com/sponsors/cabinpkg).

This project was initially funded in 2018 by the
[MITOU IT Program](https://www.ipa.go.jp/en/it-talents/mitou/index.html)
([project page (ja)](https://www.ipa.go.jp/jinzai/mitou/it/2018/gaiyou_t-2.html)),
with additional financial support from
[Shigeru Urushibara of ULS Consulting, Inc.](https://www.ulsconsulting.co.jp/company/message.html).

In 2026, Cabin's development is also supported by Anthropic's
[Claude for Open Source](https://claude.com/contact-sales/claude-for-oss) program.

Cabin's macOS CI is supported by Groundbox's
[Free CI for Open Source](https://groundbox.dev/open-source)
[![CI sponsored by Groundbox](https://groundbox.dev/brand/ci-sponsor.svg)](https://groundbox.dev).

## Contributing

See [CONTRIBUTING.md](https://github.com/cabinpkg/cabin/blob/main/CONTRIBUTING.md).

## Security

See [SECURITY.md](https://github.com/cabinpkg/cabin/blob/main/SECURITY.md).

Cabin is regularly scanned by Anthropic's
[OSS Scanner](https://red.anthropic.com/oss-scanner/).

## License

Cabin is licensed under the terms of the Apache License version 2.0.

See [LICENSE](https://github.com/cabinpkg/cabin/blob/main/LICENSE) for details.
