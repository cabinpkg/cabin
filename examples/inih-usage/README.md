# inih-usage

A C program that parses an INI document with `ini_parse_string` and prints the two values its
handler received.  The `cabin-ports/inih` package is prepared from [its
recipe](https://github.com/cabin-ports/ports/tree/main/ports/in/inih/62.0.0/); the library's authors
name this release `r62`.

The name `cabin-ports/inih` in `deps` stands for the C library.  The package also has the C++
interface, as the target `cabin-ports/inih:INIReader`, under its default feature `inireader`.

## Build and run

Needs `cabin-ports/inih`: see [Registry dependencies](../README.md#registry-dependencies).

```sh
cd examples/inih-usage
cabin run
```

Expected output:

```
inih parsed name: Cabin
inih parsed port: 8080
```
