# json-cli

A C++ program on the header-only `cabin-ports/nlohmann_json` package that parses a JSON document,
reads typed values out of nested objects and arrays, and writes a summary as JSON.  See
[`nlohmann-json-usage/`](../nlohmann-json-usage) for the smallest program that uses the library, and
[`cjson-usage/`](../cjson-usage) for JSON in C.

## Build and run

Needs `cabin-ports/nlohmann_json`: see [Registry dependencies](../README.md#registry-dependencies).

```sh
cd examples/json-cli
cabin run
```

Expected output:

```
package: json-cli v0.1.0
dependency count: 3
  dep: fmt
  dep: spdlog
  dep: sqlite3
summary: {"deps":["fmt","spdlog","sqlite3"],"name":"json-cli"}
```
