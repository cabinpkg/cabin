# googletest-usage

A small C++ library `calc` and a `test` target that tests it with GoogleTest.  The
`cabin-ports/googletest` package is prepared from [its
recipe](https://github.com/cabin-ports/ports/tree/main/ports/go/googletest/1.17.0/).

GoogleTest is under `[dev-dependencies]`, so `cabin test` builds it and a plain `cabin build`
ignores it.

The package has GoogleTest and GoogleMock in one library, and no `gtest_main`: the test has a `main`
that calls `InitGoogleTest` and `RUN_ALL_TESTS`.

## Run the tests

Needs `cabin-ports/googletest`: see [Registry dependencies](../README.md#registry-dependencies).

```sh
cd examples/googletest-usage
cabin test
```

Expected output ends with:

```
test googletest-usage:calc_gtest ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in ...
```
