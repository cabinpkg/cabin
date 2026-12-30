# cli11-usage

A C++ program that declares one option with a default, parses `argv` with CLI11, and prints the
value and the library's version.  The header-only `cabin-ports/cli11` package is prepared from [its
recipe](https://github.com/cabin-ports/ports/tree/main/ports/cl/cli11/2.6.2/).

## Build and run

Needs `cabin-ports/cli11`: see [Registry dependencies](../README.md#registry-dependencies).

```sh
cd examples/cli11-usage
cabin run
```

Expected output:

```
CLI11 parsed count: 3
CLI11 version: 2.6.2
```
