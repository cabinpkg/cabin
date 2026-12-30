# spdlog-usage

A C++ program that logs one message with `spdlog::info` and prints spdlog's version.  The
header-only `cabin-ports/spdlog` package is prepared from [its
recipe](https://github.com/cabin-ports/ports/tree/main/ports/sp/spdlog/1.17.0/).

## Build and run

Needs `cabin-ports/spdlog`: see [Registry dependencies](../README.md#registry-dependencies).

```sh
cd examples/spdlog-usage
cabin run
```

Expected output (the log line starts with the current time):

```
[2026-07-02 12:34:56.789] [info] Hello from spdlog!
spdlog version: 1.17.0
```
