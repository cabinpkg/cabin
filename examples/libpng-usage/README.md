# libpng-usage

A C program that creates a libpng read struct and prints the versions of libpng and zlib.  The
`cabin-ports/libpng` package
([recipe](https://github.com/cabin-ports/ports/tree/main/ports/li/libpng/1.6.59/)) depends on
`cabin-ports/zlib`.

## Build and run

Needs `cabin-ports/libpng` and `cabin-ports/zlib`: see [Registry
dependencies](../README.md#registry-dependencies).

```sh
cd examples/libpng-usage
cabin run
```

Expected output (the authors name the zlib release 1.4; its package version is 1.4.0):

```
libpng version: 1.6.59
zlib version: 1.4
```

## Using a dependency of a dependency

libpng declares `"cabin-ports/zlib" = "^1.3"`, so Cabin adds zlib to the build and to the link.  It
does not give this program zlib's headers: libpng's own dependency on zlib is private, because
`png.h` does not include `zlib.h`.  `src/main.c` includes `zlib.h` itself, so the program declares
zlib too:

```toml
[dependencies]
"cabin-ports/libpng" = "=1.6.59"
"cabin-ports/zlib" = "^1.3"
```

Both requirements resolve to one version of zlib, with one entry in `cabin.lock`:

```toml
[[package]]
name = "cabin-ports/libpng"
version = "1.6.59"
source = "index"
checksum = "sha256:..."
dependencies = ["cabin-ports/zlib"]

[[package]]
name = "cabin-ports/zlib"
version = "1.4.0"
source = "index"
checksum = "sha256:..."
```

[`png-info/`](../png-info) uses libpng without naming zlib.
