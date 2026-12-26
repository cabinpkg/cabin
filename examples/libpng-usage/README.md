# libpng-usage

A consumer example for the `cabin-ports/libpng` registry package, published from the curated
[`ports/li/libpng/1.6.59/`](https://github.com/cabin-ports/ports/tree/main/ports/li/libpng/1.6.59/)
package directory.
The program creates a libpng read struct, prints the libpng version, and prints the zlib version
it calls directly.

This is **not** itself a port and does not vendor or copy libpng or zlib sources.  It demonstrates
depending on a registry package that itself depends on another registry package.

## A transitive registry dependency

libpng depends on zlib: the published libpng package declares `"cabin-ports/zlib" = "^1.3"`, so the
resolver pulls zlib in transitively and its archive joins the final link.  libpng's target edge
onto zlib is private - `png.h` never includes `zlib.h` - so zlib's headers stop at libpng.  Because
`src/main.c` includes `zlib.h` and calls `zlibVersion()` itself, the app declares zlib too:

```toml
[dependencies]
"cabin-ports/libpng" = "=1.6.59"
"cabin-ports/zlib" = "^1.3"
```

Both edges resolve to one zlib version.  After a build, `cabin.lock` holds one entry for it, and
lists the edge of libpng:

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

## Build and run

```sh
cd examples/libpng-usage
cabin build
cabin run
```

Expected output (upstream names the zlib release 1.4; its package version is 1.4.0):

```
libpng version: 1.6.59
zlib version: 1.4
```

## Prebuilt configuration, no configure step

libpng normally generates `pnglibconf.h` during its build.  Cabin never runs a port's upstream build
system, so the libpng package uses a declarative `[[package.upstream.copy]]` step to place the
upstream **prebuilt**
config (`scripts/pnglibconf.h.prebuilt`) at `pnglibconf.h`.  Per-architecture `sources` and defines
in the package's manifest add the SIMD code that upstream's CMake build enables by default, such as
SSE2 on x86 and NEON on AArch64.

## Caching and offline

Registry dependencies resolve through the hosted registry by default, which during its private alpha
serves packages only to the accounts it admits, signed in with `cabin login` (see
[`docs/remote-registry.md`](../../docs/remote-registry.md)).  The first `cabin build` downloads the
libpng and zlib [recipes](../../docs/artifacts.md#recipes) and the upstream archive each pins,
verifies their checksums, rebuilds the source trees under Cabin's cache, and builds.  Subsequent
builds reuse the cached archives without re-fetching them.  Resolving still consults the registry
index, or its saved copy with `--offline`.  To depend on neither, see
[`docs/vendoring-offline.md`](../../docs/vendoring-offline.md) for the `cabin vendor` +
`--offline --index-path` workflow.

The integration test for this example
(`crates/cabin/tests/cabin_examples.rs::libpng_usage_builds_and_runs`) runs only with `--ignored`
and needs outbound network: it stages the ports in `FOUNDATION_PORTS_DIR` into a local file registry through the
publisher pipeline and builds against that with `--index-path`, downloading the pinned upstream
archives on the way.  The hermetic cache-lifecycle coverage lives in
`crates/cabin/tests/cli/registry_ports.rs`.
