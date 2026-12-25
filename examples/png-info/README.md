# png-info

A tiny PNG inspector built on the `cabin-ports/libpng` registry package, published from the
curated [`ports/li/libpng/`](https://github.com/cabin-ports/ports/tree/main/ports/li/libpng) package
directory.  The
program encodes a 2x2 RGBA image to an in-memory PNG with libpng's simplified write API, decodes
it back, and prints the dimensions, channel count, and encoded size - the information a `png-info`
tool would report for a file on disk.

The point of the example is the **transitive C dependency**: the published libpng package declares
`"cabin-ports/zlib" = "^1.3"` (see [`zlib`](https://github.com/cabin-ports/ports/tree/main/ports/zl/zlib)), and this package
declares only `cabin-ports/libpng`.  The DEFLATE stream inside the PNG is produced and consumed by
zlib code whose archive joins the final link through the `libpng -> zlib` dependency edge.  That
edge is private - `png.h` never includes `zlib.h` - so this package compiles against libpng's
headers alone.  Where [`libpng-usage/`](../libpng-usage) calls zlib directly, this example pushes
real image data through both libraries without naming zlib.

This is **not** itself a port and does not vendor any sources.  The first `cabin build` resolves
both packages against the registry index, downloads each package's
[recipe](../../docs/artifacts.md#recipes) and the upstream archive it pins, verifies their
checksums, rebuilds the source trees under Cabin's cache, and then builds normally; subsequent
builds reuse the cache.

## Build and run

```sh
cd examples/png-info
cabin build
cabin run
```

Expected output (the encoded byte count may vary with the zlib version):

```
png-info: 2x2, 4 channel(s), 84 byte(s) encoded
roundtrip pixels match: yes
libpng version: 1.6.59
```

## Offline

The first `cabin build` needs the registry.  Reads resolve through the hosted registry by default,
which during its private alpha serves packages only to the accounts it admits, signed in with
`cabin login` (see [`docs/remote-registry.md`](../../docs/remote-registry.md)).  Once the package is
cached, later builds reuse the downloaded archive without re-fetching it.  Resolving still consults
the registry index, or its saved copy with `--offline`.  To depend on neither, see
[`docs/vendoring-offline.md`](../../docs/vendoring-offline.md) for the `cabin vendor` +
`--offline --index-path` workflow.

The integration test for this example
(`crates/cabin/tests/cabin_examples.rs::png_info_builds_and_runs`) is
`#[ignore = "requires external network"]`: it stages the ports in `FOUNDATION_PORTS_DIR` into a local file
registry through the publisher pipeline and builds this example against it with `--index-path`.
