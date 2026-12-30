# stb-usage

A C program that formats a string with `stb_sprintf.h`.  stb's headers hold the function bodies too:
exactly one source of a program defines `STB_SPRINTF_IMPLEMENTATION` before it includes the header,
and compiles them.  The `cabin-ports/stb` package is prepared from [its
recipe](https://github.com/cabin-ports/ports/tree/main/ports/st/stb/2026.4.15/).

stb has no releases, so the package takes one commit and has its date as its version, `2026.4.15`.

## Build and run

Needs `cabin-ports/stb`: see [Registry dependencies](../README.md#registry-dependencies).

```sh
cd examples/stb-usage
cabin run
```

Expected output:

```
stb_sprintf formatted: Cabin scores 42
```
