# uthash-usage

A C program that adds an entry to a hash table with a string key, looks it up, and prints the value
and the library's version.  The header-only `cabin-ports/uthash` package is prepared from [its
recipe](https://github.com/cabin-ports/ports/tree/main/ports/ut/uthash/2.4.0/).

## Build and run

Needs `cabin-ports/uthash`: see [Registry dependencies](../README.md#registry-dependencies).

```sh
cd examples/uthash-usage
cabin run
```

Expected output:

```
uthash lookup: cabin = 42
uthash version: 2.4.0
```
