# stb-usage

A consumer example for the `cabin-ports/stb` registry package,
published from the curated
[`ports/st/stb/2026.4.15/`](https://github.com/cabin-ports/ports/tree/main/ports/st/stb/2026.4.15/)
package directory.  The program includes `stb_sprintf.h` with
`STB_SPRINTF_IMPLEMENTATION` defined - the stb single-file pattern,
where exactly one translation unit hosts the function bodies - and
prints a formatted string.

stb publishes no tagged releases, so the port pins one upstream
commit by its immutable tarball URL and SHA-256, and the published
package's version is that commit's date spelled as SemVer
(`2026.4.15`).

This is **not** itself a port and does not vendor or copy stb
sources.  It demonstrates depending on a curated header-only C
library through an ordinary scoped registry package.  The first
`cabin build` resolves the dependency against the registry index,
downloads the package's [recipe](../../docs/artifacts.md#recipes)
and the upstream archive it pins, verifies both checksums,
rebuilds the source tree under Cabin's cache, and then builds
normally; subsequent builds reuse the cache.

## Build and run

```sh
cd examples/stb-usage
cabin build
cabin run
```

Expected output:

```
stb_sprintf formatted: Cabin scores 42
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
(`crates/cabin/tests/cabin_examples.rs::stb_usage_builds_and_runs`)
is `#[ignore = "requires external network"]`: it stages the
ports in `FOUNDATION_PORTS_DIR` into a local file registry through the publisher
pipeline and builds this example against it with `--index-path`.
