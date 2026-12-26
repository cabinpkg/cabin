# zlib-usage

A consumer example for the `cabin-ports/zlib` registry package,
published from the curated
[`ports/zl/zlib/1.4.0/`](https://github.com/cabin-ports/ports/tree/main/ports/zl/zlib/1.4.0/)
package directory.  The program links against zlib and prints
`zlibVersion()`.

This is **not** itself a port and does not vendor or copy zlib
sources.  It demonstrates how to depend on a published registry
package from a normal Cabin package.  The first `cabin build`
resolves `"cabin-ports/zlib" = "=1.4.0"` against the registry
index, downloads the package's
[recipe](../../docs/artifacts.md#recipes) and the upstream
archive it pins, verifies both checksums, rebuilds the source
tree under Cabin's cache, and then builds normally; subsequent
builds reuse the cache.

## Build and run

```sh
cd examples/zlib-usage
cabin build
cabin run
```

Expected output (upstream names the release 1.4; its package version is
1.4.0):

```
zlib version: 1.4
```

## Offline

Registry dependencies resolve through the hosted registry by default,
which during its private alpha serves packages only to the accounts it
admits, signed in with `cabin login` (see
[`docs/remote-registry.md`](../../docs/remote-registry.md)).  Once the
package is cached, later builds reuse the downloaded archive without
re-fetching it.  Resolving still consults the registry index, or its
saved copy with `--offline`.  To depend on neither, see
[`docs/vendoring-offline.md`](../../docs/vendoring-offline.md) for the
`cabin vendor` + `--offline --index-path` workflow.

The integration test for this example
(`crates/cabin/tests/cabin_examples.rs::zlib_usage_builds_and_runs`)
runs only with `--ignored` and needs outbound network: it stages
the ports in `FOUNDATION_PORTS_DIR` into a local file registry through the
publisher pipeline and builds against that with `--index-path`,
downloading the pinned upstream archives on the way.
