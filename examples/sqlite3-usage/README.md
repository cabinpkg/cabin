# sqlite3-usage

A C program that opens a SQLite database in memory, runs a query, and prints the library's version
and threading mode.  The `cabin-ports/sqlite3` package is prepared from [its
recipe](https://github.com/cabin-ports/ports/tree/main/ports/sq/sqlite3/3.53.2/), out of SQLite's
single-file sources.

## Build and run

Needs `cabin-ports/sqlite3`: see [Registry dependencies](../README.md#registry-dependencies).

```sh
cd examples/sqlite3-usage
cabin run
```

Expected output:

```
sqlite version: 3.53.2
sqlite threadsafe: 1
sqlite query result: 42
```

## Threading mode is a feature

The package builds a thread-safe SQLite by default.  On Linux that needs `-lpthread -ldl -lm`, which
the package declares as `link-libs`, so Cabin adds them to this program's link.

For a single-threaded SQLite (`SQLITE_THREADSAFE=0`), enable the package's `single-threaded`
feature:

```toml
[dependencies]
"cabin-ports/sqlite3" = { version = "=3.53.2", features = ["single-threaded"] }
```

`sqlite3_threadsafe()` then returns `0`.
