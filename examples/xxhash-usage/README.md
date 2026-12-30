# xxhash-usage

A C program that prints xxHash's version and the `XXH64` digest of a short string.  The
`cabin-ports/xxhash` package is prepared from [its
recipe](https://github.com/cabin-ports/ports/tree/main/ports/xx/xxhash/0.8.3/).

## Build and run

Needs `cabin-ports/xxhash`: see [Registry dependencies](../README.md#registry-dependencies).

```sh
cd examples/xxhash-usage
cabin run
```

Expected output:

```
xxHash version: 803
XXH64("Cabin") = 002d85a6f376e171
```
