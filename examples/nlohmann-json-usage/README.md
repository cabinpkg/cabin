# nlohmann-json-usage

A C++ program that parses a small document with JSON for Modern C++ and prints two fields and the
library's version.  The header-only `cabin-ports/nlohmann_json` package is prepared from [its
recipe](https://github.com/cabin-ports/ports/tree/main/ports/nl/nlohmann_json/3.12.0/).

## Build and run

Needs `cabin-ports/nlohmann_json`: see [Registry dependencies](../README.md#registry-dependencies).

```sh
cd examples/nlohmann-json-usage
cabin run
```

Expected output:

```
json parsed name: Cabin
json parsed answer: 42
nlohmann_json version: 3.12.0
```
