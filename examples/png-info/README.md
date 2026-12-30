# png-info

A C program that writes a 2x2 RGBA image to a PNG in memory with libpng, reads it back, and prints
its size, its channels and the number of bytes.

The program declares only `cabin-ports/libpng`.  Cabin builds and links zlib, which libpng needs,
but does not give the program zlib's headers.  [`libpng-usage/`](../libpng-usage) shows what to
declare when a program calls both.

## Build and run

Needs `cabin-ports/libpng` and `cabin-ports/zlib`: see [Registry
dependencies](../README.md#registry-dependencies).

```sh
cd examples/png-info
cabin run
```

Expected output (the number of bytes may change with the version of zlib):

```
png-info: 2x2, 4 channel(s), 95 byte(s) encoded
roundtrip pixels match: yes
libpng version: 1.6.59
```
