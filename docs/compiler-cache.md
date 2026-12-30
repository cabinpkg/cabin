# Compiler wrappers

Cabin can prefix every C and C++ compile command with an executable such as
`ccache`, `sccache`, or `icecc`. The wrapper sits in front of the selected
compiler:

```text
<compiler-wrapper> <actual-compiler> <compiler-args...>
```

Cabin skips the wrapper for link and archive commands, C++ compiles it scans for [named
modules](targets.md#c-modules), and compiles that build or import [header
units](targets.md#header-units).  With GCC, only `ccache` wraps the compile that writes a
[precompiled header](targets.md#precompiled-headers) and the sources that read it.
`compile_commands.json` names the compiler without the wrapper, so that clangd and other tools
recognize it.

## Configuration

Your package's `cabin.toml` may select a wrapper in `[build]`, or in a workspace the root's
`cabin.toml`:

```toml
[build]
compiler-wrapper = "ccache"
```

The value names one executable, without arguments: a name to look up on `PATH`, or a path.  Cabin
uses a path from the manifest or a project's `.cabin/config.toml` only when the user [trusts the
project](config.md#trust). On Windows a wrapper that resolves to a `.bat` or `.cmd` file is
rejected, as compilers and archivers are (see [Windows
limitations](toolchains.md#known-limitations)).

Leave it out of a package that you publish: it is for the package or workspace at the root of a
build.  In a member or a path dependency it is an error, and in a dependency from a registry it has
no effect.  [Config files](config.md) have the same `[build] compiler-wrapper` field for your own
builds.  The setting cannot depend on the platform.

## Selection precedence

Cabin selects one wrapper for the build, from highest to lowest precedence:

1. `--compiler-wrapper <executable>` or `--no-compiler-wrapper`
2. `CABIN_COMPILER_WRAPPER`
3. merged config-file `[build] compiler-wrapper`
4. workspace-root manifest `[build] compiler-wrapper`
5. no wrapper

`none`, `off`, and `disabled` explicitly disable wrapping. An explicit disable
at a higher layer prevents lower layers from selecting a wrapper.

Examples:

```sh
cabin build --compiler-wrapper ccache
cabin build --compiler-wrapper /opt/tools/icecc
cabin build --no-compiler-wrapper
```

## Detection, metadata, and fingerprints

Cabin runs `<wrapper> --version`, and `cabin metadata` reports under `toolchain.compiler_wrapper`
which wrapper it found, its version (`null` if Cabin cannot tell), and what selected it.  A build
fails when the wrapper is missing, cannot be started, or does not answer within 60 seconds.  `cabin
metadata` then only warns, and `toolchain.compiler_wrapper` is `null`.

The wrapper, and its version if known, are part of the [build configuration
fingerprint](toolchains.md#build-configuration-fingerprint).

`cabin package` and `cabin publish` record the wrapper that the package's own manifest sets in the
package metadata, but not the one that a member gets from its workspace root, nor one chosen on the
command line, in the environment or in a config file.

## Wrapper-specific settings

Cabin only selects and invokes the wrapper.  Configure it through its own files or environment
variables, such as `CCACHE_DIR`, `CCACHE_MAXSIZE`, and `SCCACHE_*`.  ccache can reuse an old object
although a new header [comes first now](toolchains.md#a-header-that-comes-first-now).  It caches a
compile that reads a [precompiled header](targets.md#precompiled-headers) only with the settings
that page names.

Cabin makes one exception, for the compile that writes a precompiled header with
GCC, because ccache could restore one from before an edit.  Cabin sets
`CCACHE_DEPEND=1` for it, and ccache then caches it only in its direct mode,
which is on by default.  If `-MMD`, a specs file or a response file is among the
flags, GCC may not report every header, so Cabin sets `CCACHE_DISABLE=1`
instead.  A clean build then compiles that header again, and usually the sources
that read it too, because GCC seldom writes the same file twice.  Use ccache 4.2
or later with these headers: an older one can also reuse an object from before
an edit.
