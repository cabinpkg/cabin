# cjson-usage

A C program that parses a small JSON document with cJSON and prints one field and the library's
version.  The `cabin-ports/cjson` package is prepared from [its
recipe](https://github.com/cabin-ports/ports/tree/main/ports/cj/cjson/1.7.18/).

## Build and run

Needs `cabin-ports/cjson`: see [Registry dependencies](../README.md#registry-dependencies).

```sh
cd examples/cjson-usage
cabin run
```

Expected output:

```
cJSON parsed name: Cabin
cJSON version: 1.7.18
```
