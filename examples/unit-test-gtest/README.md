# unit-test-gtest

A C++ statistics library tested with GoogleTest: a fixture (`TEST_F`), value assertions
(`EXPECT_DOUBLE_EQ`) and exception assertions (`EXPECT_THROW`).  See
[`library-with-tests/`](../library-with-tests) for tests without a framework, and
[`googletest-usage/`](../googletest-usage) for the smallest use of the package.

## Run the tests

Needs `cabin-ports/googletest`: see [Registry dependencies](../README.md#registry-dependencies).

```sh
cd examples/unit-test-gtest
cabin test
```

Expected output ends with:

```
test unit-test-gtest:stats_gtest ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
```

Cabin shows what GoogleTest prints, and counts the whole test program as one test.
