# C++20 named modules

The application imports `greeter` from a local library. The root manifest finds the
package with `path = "greeter"` and makes its library visible to the application
with `deps = ["greeter"]`. The library exports `greeting()` from `greeter.cppm`.

Use a [compiler with named module support](../../docs/targets.md#c-modules) and Ninja
1.11 or later. From this directory, run

```sh
cabin build
cabin run
cabin check
```

The application prints `Hello, Cabin!`. Change the message in
[`greeter.cppm`](greeter/src/greeter.cppm) and run `cabin run` again to see the change.
