# tinyxml2-usage

A C++ program that parses a small XML document with TinyXML-2 and prints an element's text and the
library's version.  The `cabin-ports/tinyxml2` package is prepared from [its
recipe](https://github.com/cabin-ports/ports/tree/main/ports/ti/tinyxml2/11.0.0/).

## Build and run

Needs `cabin-ports/tinyxml2`: see [Registry dependencies](../README.md#registry-dependencies).

```sh
cd examples/tinyxml2-usage
cabin run
```

Expected output:

```
tinyxml2 parsed to: Cabin
tinyxml2 version: 11.0.0
```
