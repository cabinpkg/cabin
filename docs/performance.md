# Performance

How to see where a Cabin command spends its time: trace capture, the timings summary, and
profiling the compilers it runs.

## Capturing a trace

Set `CABIN_TRACE_DIR` to a directory outside the package for any command:

```console
$ CABIN_TRACE_DIR=/tmp/cabin-traces cabin build
   Compiling hello v0.1.0 (/home/me/hello)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.46s
cabin: wrote trace /tmp/cabin-traces/build-1793401315036-85031-0.trace.json
```

Each invocation writes two files whose names start with the subcommand, the Unix time in
milliseconds, the process id, and a sequence number, so concurrent or repeated invocations never
share a file:

- `<stem>.trace.json`: every span the command recorded, in Chrome trace-event format.  Open it in
  [Perfetto](https://ui.perfetto.dev) (or `chrome://tracing`); Perfetto's UI processes the file
  inside the browser.
- `<stem>.timings.json`: the [timings summary](#timings-summary).

The `cabin: wrote trace` line goes to stderr and is suppressed by `--quiet`; stdout, exit status,
and everything the command writes are the same with and without capture.  Keep the directory
outside the package: `cabin package` and `cabin publish` archive every file under the package
root, a trace directory there included.

Capture costs about 1 ms per invocation, for creating the files, starting and joining the writer
thread, and the renames; with `CABIN_TRACE_DIR` unset it is within noise of a binary built without
tracing.  Measured with `hyperfine` 2.0 (5 warmups, 60 interleaved runs per command) on macOS 27.2
on Apple silicon, over a warm `cabin fetch` of one file-registry dependency, with release builds of
`16e100991` (before tracing) and #2068 (adding it):

| Binary and capture | Wall time (mean ± σ) | Trace size |
| --- | --- | --- |
| `16e100991`, no instrumentation | 6.5 ± 0.6 ms | - |
| #2068, capture disabled | 6.4 ± 0.5 ms | - |
| #2068, `CABIN_TRACE_DIR` (`info`) | 7.4 ± 1.1 ms | 3.4 KB, 22 events |
| #2068, `CABIN_TRACE_FILTER=debug` | 7.5 ± 1.1 ms | 7.6 KB, 48 events |

`CABIN_TRACE_FILTER` selects detail with `tracing-subscriber`
[`Targets`](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/targets/struct.Targets.html)
directives:

| Filter | Records |
| --- | --- |
| `info` (default) | Command phases: workspace load, feature resolution, index loading, solving, artifact fetching, toolchain detection, build planning, writing `build.ninja` and `compile_commands.json`, the Ninja run, and test planning and running |
| `debug` | Also each manifest, index document, lockfile read and write, HTTP request, cache lookup, archive extraction, tool `--version` probe, rendering and comparing each generated build file, and each target's usage requirements and link closure |
| `trace` | Also each build action's lowering to a command line |
| `cabin_resolver=debug,info` | `debug` for one crate, `info` elsewhere |

A directive without a bare default level (`cabin_resolver=debug` alone) records only that crate,
which drops the root `cabin` span too.

### Reading a trace

Timestamps are microseconds from the start of the capture on a monotonic clock.  A span's length
is its wall-clock lifetime and includes the spans inside it and any time it spent waiting on the
file system, the network, or a child process: a long span is not necessarily CPU work.  Span
arguments carry counts and sizes (`roots`, `packages`, `bytes`, `rounds`) and cache results
(`hit` = 1 or 0).

Two more processes show work that runs beside Cabin, at every filter level; overlapping bars go on
separate rows:

- `ninja`: one bar per action the command's Ninja run performed, named by its output relative to
  the profile's build directory.  It comes from Ninja's `.ninja_log`, cut to the entries this run
  appended, so a no-op build shows none and a failed build shows the actions that finished.
  Ninja times actions from its own start, so the bars sit early by Ninja's startup time.  When
  Ninja compacts its log on load (it does once the log holds many stale entries), the run's
  entries are those after the compacted ones.  When Ninja rewrote its log any other way (it
  upgrades or starts over on a log of another format), the lane lacks that run's actions and the
  summary's `ninja_actions` is `null`.
- `tests`: one bar per test executable `cabin test` ran, named `<package>:<target>`, ending when
  the runner reported it.

## Timings summary

`<stem>.timings.json` is a versioned summary meant for comparing runs.  Its fields keep their
names, units, and meanings for a given `format_version`; which phases appear and their field
names follow the code and can change between commits.

| Field | Meaning |
| --- | --- |
| `format_version` | Schema version, currently `3`: before it, `ninja_actions` counted the command's last Ninja run alone, and before `2`, Linux's `self_peak_rss_bytes` could be the spawning process's peak |
| `cabin_version` | The binary's package version |
| `command` | The subcommand, or `cabin` when none was given |
| `outcome` | `success` when the command exited with status 0, else `failure` |
| `trace_complete` | Whether the trace file was written completely |
| `wall_time_us` | From the start of argument handling to the end of the command; excludes process creation |
| `startup_us` | Argument parsing and terminal setup before the capture started, covered by no span |
| `ninja_actions` | The actions the command's Ninja runs performed, or `null` when it ran no Ninja or Ninja rewrote its log other than by compacting it in any run |
| `phases[]` | Per span name: `target`, `name`, `count`, `total_us` (sum of inclusive lifetimes, which exceeds elapsed time when occurrences overlap), `max_us`, and `fields` (each integer field summed over occurrences) |
| `process` | `getrusage` at exit, or `null` on Windows: `self_peak_rss_bytes`, `self_user_us`, `self_system_us` for Cabin alone (the peak from `/proc/self/status` `VmHWM` on Linux, where `getrusage` starts at the spawning process's peak); `children_user_us`, `children_system_us` summed over the child processes Cabin waited for; `children_largest_peak_rss_bytes`, the largest single child's peak, which on Linux is never below Cabin's own when that child started - child peaks are not simultaneous, so they are never added |

## When capture fails

- An invalid `CABIN_TRACE_FILTER`, or a `CABIN_TRACE_DIR` that cannot be created or written,
  stops the command before it runs.
- A write error during the command (a full disk) leaves `<stem>.trace.json.partial`, prints a
  warning, and records `"trace_complete": false`; the command's own exit status is unchanged.
- An interrupted command (Ctrl-C, a killed process) leaves only the `.partial` file and no
  summary.  Perfetto can usually still open what was flushed.

## Sharing a trace

A trace records span names, counts, sizes, HTTP status codes, the outputs Ninja built (relative to
the profile's build directory, so they name packages, targets, and source files), the tests run,
and, at `debug`, the names of the packages being loaded or fetched.  It records no absolute paths,
URLs, command lines, environment variables, headers, credentials, or response bodies.  The file
names contain only the subcommand, a timestamp, and a process id.  Package, target, and source file
names can still be private: check a trace of a private project before attaching it to a public
issue.

## Profiling

A compiler's time is not Cabin's: build execution spans wait on Ninja.  To see what a compile
costs, ask the compiler through the standard flag variables, for example `CXXFLAGS=-ftime-trace`
with Clang (one `.json` per object beside it, viewable in Perfetto) or `CFLAGS=-ftime-report` with
GCC.  Changing the flags rebuilds everything once.
