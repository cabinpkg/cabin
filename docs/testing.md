# Testing with `cabin test`

`cabin test` builds the selected `test` targets, runs each executable, and prints a summary.  A test
is one whole executable, and its exit status decides whether it passes.  Cabin has no test framework
of its own and does not look at the cases inside an executable.  Use any framework, or none.

## Declaring a test target

```toml
[target.demo_test]
type = "test"
sources = ["tests/lib_test.cc"]
deps = ["demo"]
```

[Targets](targets.md#manifest-syntax) describes the fields of a target.

## Running tests

```sh
cabin test                           # every test in the default selection
cabin test --workspace               # every test in every workspace member
cabin test -p demo                   # only demo's tests
cabin test --test demo_test          # only the named test target
cabin test --test a --test b         # several named test targets
cabin test --release                 # release profile: by default, assert() does nothing
cabin test --features simd          # forward features to the test build
cabin test -- --gtest_filter='Suite.*'  # pass arguments to every test executable
cabin test --test-jobs 4             # run up to four test executables at once
cabin test --test-timeout 60         # kill a test still running after 60 seconds
cabin test --junit report.xml        # also write a JUnit XML report
```

The built-in `release` profile [defines `NDEBUG`](profiles.md), which turns the standard `assert()`
into nothing, so a test that checks its results with `assert()` alone passes whatever they are.
Rust's `assert!` stays in a release build; C and C++ have no such macro. Use a test framework's
macros, or return a non-zero exit code from `main`. To keep `assert()` working in optimized tests,
declare a profile for them in the manifest of the workspace root and run `cabin test --profile
release-test`:

```toml
[profile.release-test]
inherits = "release"
assertions = true
```

`--test <NAME>` runs individual `test` targets, mirroring `cargo test --test <name>`.  The flag may
be repeated; repeated names are deduplicated.  Each requested name must match a `test` target
declared by a selected package - an unknown name (or a name that matches a target of another kind)
is an error, even under `--allow-no-tests`.  Every match across the selected packages runs, so two
workspace members may share a test name.  Package selection composes with `--test`: names are looked
up in the selected packages only.

Without `--test`, `cabin test` skips a target whose
[`required-features`](features.md#feature-gated-targets) are not all enabled, and counts it as
`filtered out` in the summary.  Naming it with `--test <NAME>` is an error that lists the missing
features.  If every declared test is skipped this way, `cabin test` fails with an error that names
them, or with `--allow-no-tests` prints how many there are.

`cabin test` also takes the options of `cabin build` for packages, features, the profile, the
toolchain, the lockfile, the index and the number of build jobs; `cabin test --help` lists them.
With [`--target`](toolchains.md#building-for-another-platform) naming another machine, it runs the
tests through the triple's configured [`[runner]`](config.md#runner), or builds them and fails
without running them when none is configured.

When the selected packages declare no `test` target, `cabin test` fails, so that CI does not pass
without running a test.  Pass `--allow-no-tests` where having none is expected.

## Passing arguments to tests

Everything after `--` is passed to every selected test executable as its argument list, in order
and without a shell: an empty argument, an argument with spaces or quotes, a second `--`, and (on
Unix) bytes that are not UTF-8 reach the test unchanged.  On Windows, where a process receives one
command line, the list is quoted so that the C runtime's parsing recovers it; a narrow `main`
receives that list in the ANSI code page, so characters outside it reach only a `wmain`.  The test
framework applies its own filters and options:

```sh
cabin test --test unit_test -- --gtest_filter='Parser.*' --gtest_repeat=3
cabin test -- --success "[tag]"           # Catch2
```

Without `--`, a bare argument is rejected rather than taken as a test filter.  The arguments go to
every selected executable, so combine a framework-specific option with `--test <NAME>` when the
selection mixes frameworks.

## Concurrency and timeouts

`--test-jobs <N>` runs up to `N` test executables at once; the default is `1`, one after another.
Tests run in their package's directory and may share fixture files there, so raise it once the
tests are independent of each other.  It is separate from `-j` / `--jobs`, which limits the build
exactly as for [`cabin build`](environment-variables.md#build-jobs-cabin_build_jobs-and---jobs),
including the `CABIN_BUILD_JOBS` and `[build] jobs` fallbacks.  Every selected test runs, whatever
the others do.

`--test-timeout <SECONDS>` kills a test executable still running after that many seconds and
reports it as failed.  Only the test process itself is killed; processes it started are not
tracked.  Once a test exits, Cabin waits at most a second for its output to close: if a process the
test started still holds its stdout or stderr, Cabin stops reading, and output written after that
is not shown.

Interrupting `cabin test` (Ctrl-C) stops it without a summary.  The interrupt also reaches the
running tests, which share the terminal with Cabin.

## Output and exit status

The status lines mirror `cargo test`'s shape.  A run prints the `running N tests` header, one result
line per executable as it finishes, and a summary line:

```
running 2 tests
test <pkg>:<target> ... ok
test <pkg>:<target> ... ok

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.04s
```

Cabin cannot ignore tests or run benchmarks, so `ignored` and `measured` are always 0; they keep the
summary line in the form of `cargo test`'s.  `filtered out` counts the `test` targets in the
selected packages that the invocation deselected via `--test <NAME>` or skipped because their
[`required-features`](features.md#feature-gated-targets) are not enabled.  `finished in` is the
wall-clock time of the test run (the build is not included).

A test executable's stdout / stderr appear under `---- stdout: <pkg>:<target> ----` / `----
stderr: <pkg>:<target> ----` headers.  With `--test-jobs 1` they stream live while the test runs;
unlike `cargo test`, output is not buffered until the end of the run.  With more test jobs, each
executable's output is printed in one piece when it finishes, just before its result line, so
output from concurrent tests never interleaves.  Result lines appear in the order tests finish.

A test that does not pass is reported with the reason:

```
test <pkg>:<target> ... FAILED (exit 17)
test <pkg>:<target> ... FAILED (terminated by signal 11)
test <pkg>:<target> ... FAILED (timed out after 60s)
test <pkg>:<target> ... FAILED (could not start: Permission denied (os error 13))
```

Signals are reported on Unix only.  A result line ends in `(output cut off)` when Cabin stopped
reading output that a leftover process held open (see [timeouts](#concurrency-and-timeouts)).

If any test fails, `cabin test` itself exits non-zero.  A `failures:` recap lists the failed test
names before the summary, followed by the top-level error on stderr:

```
failures:
    <pkg>:<target>

test result: FAILED. P passed; F failed; 0 ignored; 0 measured; FO filtered out; finished in T.TTs
error: test failures: F of N test executables failed
```

## JUnit reports

`--junit <PATH>` writes a JUnit XML report once the tests have run, whether or not they passed; CI
services that read JUnit can show it next to the job.  Cabin sees test executables, not the test
cases inside them, so each executable is one `testcase` (named after the target, with the package as
`classname`) and each package one `testsuite`.  Each case carries the executable's run time and its
stdout and stderr as `system-out` and `system-err`.  A test that fails, is terminated by a signal,
or times out is a `failure` whose message is the reason the result line shows (`exit 17`, `timed out
after 60s`); a test that cannot start is an `error`.  Output is decoded as UTF-8, with replacement
characters for invalid bytes and for U+FFFE and U+FFFF, which XML cannot carry.  ANSI escapes and
the C0 and C1 control characters other than the line feed are dropped, tabs and carriage returns
included, and an escape sequence that never ends hides the rest of that stream; the terminal output
keeps everything.  A test whose output was cut off has the property `output-cut-off` set to `true`.
No report is written when no test runs.

For a report per test case, pass the test framework its own reporting arguments after `--`, such as
GoogleTest's `--gtest_output=xml:<dir>/`, which names each file after its executable; a relative
path resolves against each package's directory, and `--test` limits the run to the executables that
accept the argument.

## Working directory and environment

Each test executable runs with its working directory set to the **owning package's manifest
directory**.  Tests that read fixture data from paths relative to the package root therefore see the
same files in CI and on a developer's machine.

See [the test environment](environment-variables.md#variables-cabin-sets-for-cabin-run-and-cabin-test)
for the package variables Cabin sets, the registry credentials it removes and the directories it
adds to `PATH` on Windows.  Set any variables your test framework needs in the parent process.
Standard input is empty: tests that run at the same time cannot share a terminal.

## Determinism

Tests start in `(package_name, target_name)` ascending order, regardless of the order targets appear
in `cabin.toml`, and the `failures:` recap uses the same order.  With `--test-jobs 1` each test runs
to completion before the next starts.

## Dev-dependencies

`cabin test` uses the `[dev-dependencies]` of the selected packages, so a test target may depend on
packages declared only there:

```toml
[dependencies]
demo = { path = "../demo" }

[dev-dependencies]
"cabin-ports/googletest" = "=1.17.0"

[target.demo_test]
type = "test"
sources = ["tests/lib_test.cc"]
deps = ["demo", "cabin-ports/googletest"]
```

An entry of `[dev-dependencies]` takes the same [forms](dependency-kinds.md#manifest-syntax) as one
of `[dependencies]`, and `cabin test` resolves, fetches and locks registry packages from it in the
same way.  The
[`unit-test-gtest`](https://github.com/cabinpkg/cabin/tree/main/examples/unit-test-gtest) example
links the `cabin-ports/googletest` registry package from `[dev-dependencies]`.

Only `test` and `example` targets may list dev dependencies in `deps`.  Any other target that names
one is an error, so a library or program cannot link test-only code by accident.

`cabin build`, `cabin check` and `cabin run` use dev dependencies only [when a flag selects tests or
examples](dependency-kinds.md#command-behavior).  No command resolves or builds the
`[dev-dependencies]` of a package that is only a dependency of the selected ones.

## Lockfile behavior

`--locked` and `--frozen` apply to `cabin test` as they do to `cabin build`.  With `--locked`, a run
that has tests to build fails if [the lockfile](lockfile.md#features-and-the-selected-closure) lacks
a registry package that the tests need, pins a version that a requirement no longer allows, or
records [other patches or source replacements](lockfile.md#patch-and-source-replacement-arrays).
[`--frozen`](lockfile.md#cabin-resolve---frozen) also keeps Cabin from fetching anything.  Keep the
build directory writable all the same, so that Cabin can compile and link the tests.

Because `cabin test` includes `[dev-dependencies]` in resolution, projects that have never run
`cabin test` may need one un-`--locked` invocation to add dev-deps to the lockfile.  The same holds
for a `cabin build`, `cabin check`, or `cabin run` that names a test or an example, and for
`--tests`, `--examples`, and `--all-targets`.

## What `cabin test` is *not*

- It does not run examples.  `cabin run --example <NAME>` builds and runs one, and `cabin build
  --example <NAME>` builds one without running it.
- It does not parse GoogleTest / Catch2 / doctest output; its [JUnit report](#junit-reports) has one
  test case per executable.
- It does not filter test cases inside an executable itself - `--test <NAME>` selects whole `test`
  targets; arguments after `--` let the test framework filter its own cases.
