# cli-with-spdlog

A small command-line program in C++ on three packages: `cabin-ports/cli11` parses `--name` and
`--count`, `cabin-ports/fmt` formats the greetings, and `cabin-ports/spdlog` logs what the program
is about to do.

spdlog is header-only and contains a copy of {fmt}.  The target's `defines =
["SPDLOG_FMT_EXTERNAL"]` makes spdlog's headers use the separate fmt package instead, so the program
has one {fmt}.

## Build and run

Needs `cabin-ports/cli11`, `cabin-ports/fmt` and `cabin-ports/spdlog`: see [Registry
dependencies](../README.md#registry-dependencies).

```sh
cd examples/cli-with-spdlog
cabin run
```

Expected output (the log line starts with the current time):

```
[2026-07-02 12:34:56.789] [info] preparing 2 greeting(s) for Cabin
1/2: Hello, Cabin!
2/2: Hello, Cabin!
spdlog version: 1.17.0
fmt version (external): 120200
```

Give the program its own arguments after `--`:

```sh
cabin run -- --name you --count 3
```
