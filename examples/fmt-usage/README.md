# fmt-usage

A C++ program that formats a greeting with `fmt::format` and prints `FMT_VERSION`.  The
`cabin-ports/fmt` package is prepared from [its
recipe](https://github.com/cabin-ports/ports/tree/main/ports/fm/fmt/12.2.0/).

## Build and run

Needs `cabin-ports/fmt`: see [Registry dependencies](../README.md#registry-dependencies).

```sh
cd examples/fmt-usage
cabin run
```

Expected output:

```
fmt version: 120200
Hello, Cabin!
```
