# nlohmann-json-usage

A consumer example for the `cabin-ports/nlohmann_json` registry
package, published from the curated
[`ports/nl/nlohmann_json/3.12.0/`](https://github.com/cabin-ports/ports/tree/main/ports/nl/nlohmann_json/3.12.0/)
package directory.  The program includes the header-only JSON for Modern C++
library, parses a small document, and prints two fields plus the
compiled-in library version.

This is **not** itself a port and does not vendor or copy any
sources.  It demonstrates depending on a curated header-only C++
library through an ordinary scoped registry package.  The first
`cabin build` resolves the dependency against the registry index,
downloads the package's [recipe](../../docs/artifacts.md#recipes)
and the upstream archive it pins, verifies both checksums,
rebuilds the source tree under Cabin's cache, and then builds
normally; subsequent builds reuse the cache.

## Build and run

```sh
cd examples/nlohmann-json-usage
cabin build
cabin run
```

Expected output (the version is whatever the resolved package pins):

```
json parsed name: Cabin
json parsed answer: 42
nlohmann_json version: 3.12.0
```

## Offline

The first `cabin build` needs the registry.  Reads resolve through the
hosted registry by default, which during its private alpha serves
packages only to the accounts it admits, signed in with `cabin login`
(see [`docs/remote-registry.md`](../../docs/remote-registry.md)).  Once
the package is cached, later builds reuse the downloaded archive without
re-fetching it.  Resolving still consults the registry index, or its
saved copy with `--offline`.  To depend on neither, see
[`docs/vendoring-offline.md`](../../docs/vendoring-offline.md) for the
`cabin vendor` + `--offline --index-path` workflow.

The integration test for this example
(`crates/cabin/tests/cabin_examples.rs::nlohmann_json_usage_builds_and_runs`)
is `#[ignore = "requires external network"]`: it stages the
ports in `FOUNDATION_PORTS_DIR` into a local file registry through the publisher
pipeline and builds this example against it with `--index-path`.
