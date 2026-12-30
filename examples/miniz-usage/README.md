# miniz-usage

A C program that compresses a string with miniz, decompresses it and prints the result and
`mz_version()`.  The `cabin-ports/miniz` package is prepared from [its
recipe](https://github.com/cabin-ports/ports/tree/main/ports/mi/miniz/3.1.2/), out of the
single-file sources that miniz publishes with each release.

## Build and run

Needs `cabin-ports/miniz`: see [Registry dependencies](../README.md#registry-dependencies).

```sh
cd examples/miniz-usage
cabin run
```

Expected output (`mz_version()` reports a version number of its own, `11.3.2` for release 3.1.2):

```
miniz roundtrip: Cabin compresses with miniz
miniz version: 11.3.2
```
