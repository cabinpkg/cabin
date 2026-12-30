# picohttpparser-usage

A C program that parses an HTTP request with `phr_parse_request` and prints the method, the path and
the number of headers.  The `cabin-ports/picohttpparser` package is prepared from [its
recipe](https://github.com/cabin-ports/ports/tree/main/ports/pi/picohttpparser/2026.4.6/).

picohttpparser has no releases, so the package takes one commit and has its date as its version,
`2026.4.6`.

## Build and run

Needs `cabin-ports/picohttpparser`: see [Registry dependencies](../README.md#registry-dependencies).

```sh
cd examples/picohttpparser-usage
cabin run
```

Expected output:

```
picohttpparser method: GET
picohttpparser path: /hello
picohttpparser headers: 1
```
