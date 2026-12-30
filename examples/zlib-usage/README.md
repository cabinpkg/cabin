# zlib-usage

A C++ program that links zlib and prints `zlibVersion()`.  The `cabin-ports/zlib` package is
prepared from [its recipe](https://github.com/cabin-ports/ports/tree/main/ports/zl/zlib/1.4.0/).

## Build and run

Needs `cabin-ports/zlib`: see [Registry dependencies](../README.md#registry-dependencies).

```sh
cd examples/zlib-usage
cabin run
```

Expected output (the authors name the release 1.4; its package version is 1.4.0):

```
zlib version: 1.4
```
