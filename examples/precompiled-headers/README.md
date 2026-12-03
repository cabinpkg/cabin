# precompiled-headers

Demonstrates precompiled headers.  The target's C++ sources compile after `src/pch.h`, which
collects the standard headers they share, and its C source after `src/c_pch.h`; Cabin
precompiles each header once instead of parsing it for every source.  `src/banner.cc` is listed in
`pch-exclude` and compiles on its own includes.  Every source still includes what it uses, so the
package builds the same with `--no-pch`.

## Build and run

```sh
cd examples/precompiled-headers
cabin run
cabin run --no-pch
```

Expected output, either way:

```
word counts:
build 1
fast 1
pch 2
checksum 844
```
