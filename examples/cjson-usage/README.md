# cjson-usage

A consumer example for the `cabin-ports/cjson` registry package,
published from the curated
[`ports/cj/cjson/1.7.18/`](https://github.com/cabin-ports/ports/tree/main/ports/cj/cjson/1.7.18/)
package directory.  The program links against cJSON, parses a small JSON
document, and prints a field plus `cJSON_Version()`.

This is **not** itself a port and does not vendor or copy cJSON
sources.  It demonstrates depending on a published registry package
from a normal Cabin package.  The first `cabin build` resolves
`"cabin-ports/cjson" = "=1.7.18"` against the registry index,
downloads the package's [recipe](../../docs/artifacts.md#recipes)
and the upstream archive it pins, verifies both checksums, rebuilds
the source tree under Cabin's cache, and then builds normally;
subsequent builds reuse the cache.

## Build and run

```sh
cd examples/cjson-usage
cabin build
cabin run
```

Expected output (the version is whatever the resolved package pins):

```
cJSON parsed name: Cabin
cJSON version: 1.7.18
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
(`crates/cabin/tests/cabin_examples.rs::cjson_usage_builds_and_runs`)
runs only with `--ignored` and needs outbound network: it stages
the ports in `FOUNDATION_PORTS_DIR` into a local file registry through the
publisher pipeline and builds against that with `--index-path`,
downloading the pinned upstream archives on the way.
