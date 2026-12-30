# catch2-usage

A small C++ library `calc` and a `test` target that tests it with Catch2.  The `cabin-ports/catch2`
package is prepared from [its
recipe](https://github.com/cabin-ports/ports/tree/main/ports/ca/catch2/3.15.1/).

The package has Catch2 as its two amalgamated files, so a test includes `<catch_amalgamated.hpp>`
and not `<catch2/...>`.  It brings a `main`, so the test source only has `TEST_CASE`s.  To write
your own `main`, enable the feature `custom-main`:

```toml
"cabin-ports/catch2" = { version = "=3.15.1", features = ["custom-main"] }
```

## Run the tests

Needs `cabin-ports/catch2`: see [Registry dependencies](../README.md#registry-dependencies).

```sh
cd examples/catch2-usage
cabin test
```

Expected output ends with:

```
test catch2-usage:calc_catch2 ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in ...
```
