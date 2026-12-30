# sqlite-todo

A small todo list in C on the `cabin-ports/sqlite3` package: it opens a database, creates and fills
a table with `sqlite3_exec`, then reads it with a prepared statement.  See
[`sqlite3-usage/`](../sqlite3-usage) for the smallest program that uses SQLite.

The database is in memory (`:memory:`), so a run leaves no files.  To keep the data, open a file
path instead, and create and fill the table only when it is not there yet.

## Build and run

Needs `cabin-ports/sqlite3`: see [Registry dependencies](../README.md#registry-dependencies).

```sh
cd examples/sqlite-todo
cabin run
```

Expected output:

```
todo list:
  [x] #1 write the manifest
  [ ] #2 add a lockfile
  [ ] #3 ship v0.1.0
open todos: 2
```
