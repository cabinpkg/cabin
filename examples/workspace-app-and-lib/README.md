# workspace-app-and-lib

A workspace in which one package depends on a registry package:

- `packages/greeter` - a C++ `library` that formats its greeting with `cabin-ports/fmt`.
- `packages/app` - an `executable` that depends on `greeter` by path and prints the greeting.

`app` declares only `greeter`.  Cabin builds and links fmt for it, but does not give it fmt's
headers, because fmt is a private dependency of `greeter`'s target.  That is enough here: only
`greeter.cc` includes them.  If `greeter.hpp` did, `greeter`'s `deps` entry for fmt would need
[`public = true`](../../docs/manifest.md#edge-visibility).  See
[`workspace-basic/`](../workspace-basic) for a workspace without registry packages.

The workspace root has no package of its own.  With `default-members = ["packages/app"]`, `cabin
run` and `cabin build` without a package flag use only `app` and what it depends on.

## Build and run

Needs `cabin-ports/fmt`: see [Registry dependencies](../README.md#registry-dependencies).

```sh
cd examples/workspace-app-and-lib

# Build every member
cabin build --workspace

# Run the app (selected by default-members)
cabin run
```

Expected output:

```
Hello, Cabin! (formatted by fmt 120200)
```
