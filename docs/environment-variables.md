# Environment variables

This page lists every runtime `CABIN_*` environment variable Cabin reads and the small fixed set Cabin
sets on a child process (`cabin run` / `cabin test`).  Cabin itself ignores any other `CABIN_*`
variable, but a later version may give the name a meaning.  For variables of your own, use another
prefix.  Of the `CABIN_*` names, only those that start with
[`CABIN_SDK_`](#variables-a-build-script-sees) stay yours.

## Read-side variables

| Name | Default | Meaning |
|---|---|---|
| `CABIN_CONFIG` | unset | Path to one explicit config file.  Disables the normal config-discovery walk. |
| `CABIN_CONFIG_HOME` | platform user config home with `cabin` suffix | Override for the per-user config home.  Used verbatim (no extra `cabin` segment).  When unset, Cabin resolves the user config home via the [`etcetera`](https://crates.io/crates/etcetera) crate (`$XDG_CONFIG_HOME/cabin` / `$HOME/.config/cabin` on Linux and macOS, `%APPDATA%\cabin` on Windows). |
| `CABIN_NO_CONFIG` | unset | When truthy, no config files load at all |
| `CABIN_BUILD_DIR` | `build` in the workspace root | Build output directory.  A relative value is taken against the current directory. |
| `CABIN_CACHE_DIR` | unset | Artifact cache directory for this invocation.  Wins over `CABIN_CACHE_HOME` and the platform fallback. |
| `CABIN_CACHE_HOME` | platform user cache home with `cabin` suffix | Per-user cache home (the directory the global cache lives under).  Used verbatim (no extra `cabin` segment).  When unset, Cabin resolves the user cache home via the `etcetera` crate (`$XDG_CACHE_HOME/cabin` / `$HOME/.cache/cabin` on Linux and macOS, `%LOCALAPPDATA%\cabin` on Windows). |
| `CABIN_NET_OFFLINE` | unset | Forbid network access this invocation |
| `CABIN_REGISTRY_TOKEN` | unset | Bearer token for registry access.  When set and non-empty it wins over the stored login session for the default hosted registry's origin and for a loopback origin the user chose (`--index-url` or user-level config); other registries - and a loopback origin a checked-out project's config or a `[source-replacement]` hop picked - always use the stored session.  See [`remote-registry.md`](remote-registry.md#environment-override). |
| `GITHUB_ACTIONS`, `ACTIONS_ID_TOKEN_REQUEST_URL`, `ACTIONS_ID_TOKEN_REQUEST_TOKEN` | set by the GitHub Actions runner | Read (never set) by `cabin publish` to run the [trusted-publishing auto-exchange](remote-registry.md#publishing-from-github-actions) when no explicit token is set.  `ACTIONS_ID_TOKEN_REQUEST_TOKEN` is a credential and is scrubbed from spawned tools like `CABIN_REGISTRY_TOKEN`. |
| `CABIN_GITHUB_OAUTH_URL` | `https://github.com` | Test seam: the GitHub OAuth host `cabin login`'s [device flow](remote-registry.md#cabin-login-and-cabin-logout) contacts; there is no production reason to set it. |
| `CABIN_COMPILER_WRAPPER` | unset | Compiler-wrapper executable name or path. `none` (aliases `off`, `disabled`) disables wrapping. |
| `CABIN_TERM_COLOR` | unset | Terminal-color choice (`auto` / `always` / `never`) |
| `CABIN_TERM_VERBOSE` | unset | Enable verbose Cabin-owned status output when truthy |
| `CABIN_TERM_QUIET` | unset | Suppress Cabin-owned status output when truthy |
| `CABIN_FMT` | unset | Override for the `clang-format` executable `cabin fmt` spawns |
| `CABIN_TIDY` | unset | Override for the `run-clang-tidy` executable `cabin tidy` spawns |
| `CABIN_PKG_CONFIG` | unset | Override for the `pkg-config` executable Cabin spawns; see [system dependencies](system-dependencies.md#executable-resolution) |
| `CABIN_BUILD_JOBS` | unset | Number of parallel jobs the build backend should use |
| `CABIN_RESOLVER_INCOMPATIBLE_STANDARDS` | unset | Standard-aware version preference (`allow` / `fallback`) |
| `CABIN_TRACE_DIR` | unset | Write a performance trace and timings summary for this invocation into this directory; see [`performance.md`](performance.md) |
| `CABIN_TRACE_FILTER` | `info` | Which spans a trace records (`tracing-subscriber` `Targets` directives); read only with `CABIN_TRACE_DIR` |
| `CPPFLAGS` | unset | Conventional preprocessor flags appended to **both** C/C++ compile commands |
| `CFLAGS` | unset | Conventional flags appended only to C compile commands |
| `CXXFLAGS` | unset | Conventional flags appended only to C++ compile commands |
| `LDFLAGS` | unset | Conventional flags appended only to link commands |

### Precedence

Where a variable has a config or manifest counterpart, it overrides that setting, and the matching
CLI flag overrides the variable; [`config.md`](config.md#precedence) gives the full order.  The
exceptions are
[`CPPFLAGS` / `CFLAGS` / `CXXFLAGS` / `LDFLAGS`](#cppflags--cflags--cxxflags--ldflags), which
append to the manifest's flags and have no flag or config key; the verbosity variables, which
override only when [truthy](#terminal-verbosity-cabin_term_verbose-cabin_term_quiet--v-and--q); and
tool executable overrides such as `CABIN_FMT`, which are environment-only.

### Truthy / falsy spellings

For boolean env vars (`CABIN_NET_OFFLINE`, `CABIN_NO_CONFIG`, `CABIN_TERM_VERBOSE`,
`CABIN_TERM_QUIET`, ...) Cabin recognizes:

- truthy: `1`, `true`, `yes`, `on` (case-insensitive)
- falsy: empty string, `0`, `false`, `no`, `off`

Anything else is an error.

### Terminal color (`CABIN_TERM_COLOR` and `--color`)

Cabin emits ANSI color in human-readable diagnostic output.  `--color <when>` overrides
`CABIN_TERM_COLOR`, which overrides the user config's [`[term] color`](config.md#term); the default
is `auto`.  `<when>` is one of:

| Value | Meaning |
|---|---|
| `auto` | Emit color only when the output stream is a terminal, `NO_COLOR` is unset, and `TERM` is not `dumb`.  Help and usage errors follow clap's detection instead, which also honors `CLICOLOR` and lets a non-empty `CLICOLOR_FORCE` color redirected output. |
| `always` | Always emit color, even when output is redirected. |
| `never` | Never emit color, regardless of terminal detection. |

Invalid values produce a clear error.  Example:

```text
$ CABIN_TERM_COLOR=sometimes cabin build
error: invalid CABIN_TERM_COLOR value 'sometimes'; expected one of: auto, always, never
```

What Cabin relays from Ninja and the compiler during a build has its control characters escaped
(ESC prints as `\u{1b}`), since it quotes source files and manifests.  When `CLICOLOR_FORCE` is set
and not `0`, color sequences pass, and a line that holds one ends with a color reset.

Machine-readable output (`cabin metadata --format json`, `cabin tree --format json`, etc.) is always
emitted without color regardless of the selected mode, so piping into `jq` stays deterministic.

### Terminal verbosity (`CABIN_TERM_VERBOSE`, `CABIN_TERM_QUIET`, `-v`, and `-q`)

Choose either `-q` / `--quiet` or `-v` / `--verbose`.  They conflict even on opposite sides of
a command name, as in `cabin -q build -v`.

These flags override `CABIN_TERM_QUIET` and `CABIN_TERM_VERBOSE`, which,
when truthy, override the user config's [`[term] quiet` and `verbose`](config.md#term); the default
is normal status output.  The two environment variables use the truthy / falsy spellings listed
above.  If both are truthy in
the same invocation, Cabin rejects the conflict instead of guessing which level the user intended.
CLI flags still take precedence, so `cabin -q build` does not inspect a conflicting
`CABIN_TERM_VERBOSE`.

### Build jobs (`CABIN_BUILD_JOBS` and `--jobs`)

Cabin lets the user cap the number of parallel jobs the build backend runs.  `-j` / `--jobs <N>`
(on `cabin build`, `cabin check`, `cabin run`, `cabin test`, and `cabin tidy`) overrides
`CABIN_BUILD_JOBS`, which overrides [`[build] jobs`](config.md#build); with none of them, Ninja
picks a count derived from the host's CPU count, and `cabin tidy` leaves it to
`run-clang-tidy`.  `cabin publish` [verifies](package-format.md#publish-verification) as many
packages at once as `CABIN_BUILD_JOBS` or `[build] jobs` sets, one per CPU when neither does.
`<N>` must be a positive integer.  Cabin rejects `0`, negatives, and non-numeric values with a clear
error before spawning anything:

```text
$ cabin build --jobs 0
error: invalid value '0' for '--jobs <N>': expected a positive integer, got 0
$ CABIN_BUILD_JOBS=many cabin build
error: invalid CABIN_BUILD_JOBS value "many": invalid jobs value "many"; expected a positive integer
```

Cabin passes the resolved value to Ninja as `-jN` and does not otherwise modify the parallelism
story for compilers or linkers, with two exceptions.  The builds `cabin publish` verifies side by
side also pass Ninja `-l` with the CPU count, on Windows just under one more
([package format](package-format.md#publish-verification)).  And the compiler flag
[`-save-temps`](#the-compiler-flag--save-temps) can limit a build to one job at a time.
For `cabin test` the job count limits the build phase only; how many test executables run at once is
`--test-jobs`, which no environment variable or config setting changes (see
[testing](testing.md#concurrency-and-timeouts)).

`cabin tidy` forwards the resolved value to `run-clang-tidy` as `-j N`.

#### The compiler flag `-save-temps`

Compilers can name the files that `-save-temps` keeps after the source's file name alone, and
compile what they read back from them.  Two compiles at once could then swap their sources, and a
check could pass an invalid source.  When a compile gets this flag, Cabin prevents that:

- With GCC 11 or newer, each compile keeps its files beside its own object in the build directory,
  also with `-save-temps=cwd` or a `-dumpbase` of yours.  Beside `foo.cc.o` that is `foo.cc.ii`
  and `foo.cc.s` for a build, and `foo.cc.o.syntax.ii` for a check.
- Cabin cannot name the files of other compilers.  It runs one job at a time, whatever job count was
  asked for, if two of their compiles would name them alike, as for `one/foo.c` and `two/foo.cc`.
  In a build with `-save-temps=obj` that takes two sources in one directory, except with `clang-cl`.
  Pass `-j1` yourself when you run Ninja directly.

Set `CABIN_BUILD_JOBS=1` when Cabin does not see the flag, as in a response file or the `CL`
variable of `clang-cl`.  Cabin does none of what follows for such a flag either, so leave it out of
a project with precompiled headers, modules or header units.

With this flag, GCC and Clang (`clang-cl` with `/clang:-save-temps`) lose the macros of a header
that they precompile, and may report nothing.  Cabin refuses a command that would precompile a
[precompiled header](targets.md#precompiled-headers) that way.  Remove the flag, or pass `--no-pch`
to a command that has it.

When a source imports a [module](targets.md#c-modules) or a [header unit](targets.md#header-units),
Clang reads again the text that it compiled that interface from.  With this flag that is the kept
file, which another target can replace, so Cabin does the following with Clang:

- It adds `-Xclang -fmodules-embed-all-files` to the compile of a module interface, which stores the
  text with the result.
- It refuses a command that would keep the text of two module interfaces in one file, as for
  `one/calc.cppm` and `two/calc.cppm`, because Clang mixes up two texts with one name.  With
  `-save-temps=obj` that takes two in one directory, except with `clang-cl`.  Give the two names
  that differ before the extension, or remove the flag.
- It compiles a header unit without this flag, and without `-no-integrated-cpp` beside it, and says
  so, because the kept text of a header has lost each `#pragma once`.

### Standard-aware version preference (`CABIN_RESOLVER_INCOMPATIBLE_STANDARDS`)

Controls whether the resolver orders candidate versions by language-standard compatibility.  The
value vocabulary is **Cargo's `resolver.incompatible-rust-versions` verbatim**.  The variable
overrides [`[resolver] incompatible-standards`](config.md#resolver); no flag sets it, and the
default is `fallback`.

`<mode>` is `allow` or `fallback`; any other value is rejected before resolution:

```text
$ CABIN_RESOLVER_INCOMPATIBLE_STANDARDS=warn cabin update
error: invalid CABIN_RESOLVER_INCOMPATIBLE_STANDARDS value "warn": invalid incompatible-standards value "warn"; expected one of: allow, fallback
```

`fallback` prefers standard-compatible versions and reports a version it holds back; `allow` makes
selection a pure function of semver constraints.  See
[`language-standards.md`](language-standards.md#version-selection) and
[`config.md`](config.md#resolver) for the full policy.

### `CPPFLAGS` / `CFLAGS` / `CXXFLAGS` / `LDFLAGS`

Cabin honors the conventional C/C++ build-flag environment variables alongside its typed manifest
`[profile]` fields.  Each variable is read at command start, parsed once, and merged into the
per-package compile / link command-lines.

| Variable | Routes to | Reaches |
|---|---|---|
| `CPPFLAGS` | language-neutral compile bucket | every C and every C++ compile command |
| `CFLAGS` | C-only compile bucket | every C compile command |
| `CXXFLAGS` | C++-only compile bucket | every C++ compile command |
| `LDFLAGS` | link bucket | every link command |

Cabin keeps the four buckets strictly separated.  A `CFLAGS` token never reaches a C++ compile line,
a `CXXFLAGS` token never reaches a C compile line, and neither reaches the link command.  `CPPFLAGS`
is preprocessor-shaped so it lands on both compile languages, but is never treated as a linker flag.

#### Parsing

Each variable's value is split into argv tokens using POSIX shell-style word splitting via the
[`shlex`] crate.  No shell process is invoked.  Quoted runs (`' ...'` and `" ..."`), backslash
escapes (`\<char>`), and whitespace separation all behave as a POSIX shell would when reading a
single command line.

Two adjustments make the parser fit the flag-env-var role rather than a shell command line:

- an unquoted `#` is preserved as a literal character (it does not start a comment), so a value like
  `CFLAGS="-DFOO=1 #r1 -O2"` reaches the compiler with every token intact;
- `\r` outside quotes is treated as a token separator, so CRLF-contaminated values from
  Windows-formatted tooling do not carry a stray `\r` into an argument.

Empty and whitespace-only variables are no-ops.  Malformed shell words - for example, an
unterminated quote or a trailing backslash - are rejected with a clear error that names the
offending variable:

```text
$ CXXFLAGS="'oops" cabin build
error: invalid CXXFLAGS: could not parse shell words
```

```text
$ LDFLAGS='-L/lib\' cabin build
error: invalid LDFLAGS: could not parse shell words
```

[`shlex`]: https://crates.io/crates/shlex

#### Layer order

Environment flags merge with Cabin's existing build-flag sources in this documented order (later
layers append to earlier ones; nothing replaces or erases an earlier layer):

1. Built-in backend defaults (the effective per-target standard flag from the manifest-declared
   standards, see [Language standards](language-standards.md) - and the profile's `-O ...` /
   `-g`, ...).
2. The package's own `[profile]` table.
3. The package's matching `[target.'cfg(...)'.profile]` blocks.
4. The selected profile's `[profile.<name>]` block.
5. `CPPFLAGS`, `CFLAGS`, `CXXFLAGS`, `LDFLAGS` - the environment layer described above.

The order holds within each bucket of the table above.  A command carries the language-neutral
bucket before the one of its language.  So where the last of two options counts, a `cflags` entry of
the manifest overrides `CPPFLAGS`, and `CFLAGS` overrides both.

Environment flags only contribute to **primary** packages - the workspace members the user owns.
Registry and path dependencies still observe their own `[profile]` declarations but are not
augmented by the user's environment, so a `-Werror` in `CXXFLAGS` cannot break a third-party dep.

#### Commands and reproducibility

`cabin build`, `cabin run`, `cabin test`, and `cabin tidy` read the four variables and pass the
parsed tokens through to the generated `build.ninja` and `compile_commands.json`.  The build
configuration fingerprint folds in the per-bucket values, so changing a relevant variable moves the
fingerprint exactly the way changing the matching `[profile]` field would; Ninja rebuilds are driven
by the changed command lines.

`cabin fmt`, `cabin clean`, `cabin new`, and `cabin init` do **not** participate.  These commands
either do not invoke the C/C++ build at all (`fmt`, `new`, `init`) or only touch the on-disk build
directory (`clean`), so the four environment variables have no effect on them.

#### Output policy

- Quiet and normal modes do not print the env flags in Cabin-owned status output.
- Verbose mode prints one Cabin-owned line per active variable on stderr with arg counts only (e.g.
  `cabin: applying CPPFLAGS (2 args)`).
- Commands that invoke the Ninja backend (`cabin build`, `cabin run`, and `cabin test`) also pass
  `-v` to Ninja when Cabin verbosity is verbose or higher.  Cabin writes the compile, archive, and
  link commands that Ninja then shows to stderr.  They can hold tokens contributed by these
  environment variables.
- Very-verbose mode additionally prints the parsed argv tokens on stderr before the build backend
  runs.
- Be careful: environment flag values can contain local include paths or sensitive tokens.  Treat
  verbose and very-verbose logs as command-line output.
- None of this goes to [stdout](cargo-inspired-interface.md#output-streams), so `cabin metadata
  --format json` stays parseable.  The metadata JSON view reflects the applied flags
  through the per-package `toolchain.build_flags_per_package` block.

#### `LD` is not honored

The conventional `LD` environment variable selects a linker binary.  Cabin does not honor `LD` -
linker selection would require a linker-command abstraction the C++ backend does not expose.  Use
`LDFLAGS` to extend the link command line (via the C/C++ driver Cabin already picked); the driver is
what controls whether the C++ runtime is pulled in.

## Variables Cabin sets for `cabin run` and `cabin test`

`cabin run` spawns the selected `executable`, and `cabin test` spawns each `test` executable, with
the user's environment **plus** a small, deterministic, identical `CABIN_*` package-execution
overlay:

| Name | Meaning |
|---|---|
| `CABIN_MANIFEST_DIR` | Absolute path to the owning package's manifest directory |
| `CABIN_MANIFEST_PATH` | Absolute path to the owning package's `cabin.toml` |
| `CABIN_PACKAGE_NAME` | Package name as the manifest declares it |
| `CABIN_PACKAGE_VERSION` | Resolved package version |
| `CABIN_PROFILE` | Active profile (`dev`, `release`, ...) |
| `CABIN_BUILD_DIR` | Resolved build directory, under `--target` too, so a `cabin` the program runs uses the same build directory.  A `cabin` for another workspace needs its own `--build-dir`, since a build directory [serves one workspace](profiles.md#build-directory-ownership) |
| `CABIN_PROFILE_DIR` | Absolute path to the directory holding the profile's outputs: `$CABIN_BUILD_DIR/$CABIN_PROFILE`, or `$CABIN_BUILD_DIR/.targets/<triple>/$CABIN_PROFILE` under `--target` |
| `CABIN_BUILD_DIRS_IN_USE` | The build directories that this and any enclosing `cabin run` or `cabin test` keep in use until the program exits, one per line.  A `cabin clean` of one fails instead of waiting for them forever |

A program whose target names [`plugin` targets](targets.md#plugins) in `deps` is also given the path
of each in `CABIN_PLUGIN_<NAME>`.  On Windows, both commands prepend the program's
[shared library directories](targets.md#finding-a-shared-library-at-run-time) to its inherited
`PATH` so Windows can find the DLLs.

Cabin removes `CABIN_REGISTRY_TOKEN` and `ACTIONS_ID_TOKEN_REQUEST_TOKEN` from the child
environment to keep these credentials out of the programs it runs.  Cabin also removes them
when it starts other tools (Ninja and the compile / wrapper commands it runs,
the compiler / archiver / wrapper detection probes, `clang-format`, `run-clang-tidy`, `pkg-config`
and [Git during packaging](package-format.md#include--exclude-policy)).  `cabin run`'s working
directory is the user's invoking cwd (matching `cargo run`).  `cabin test` runs each executable in
its owning package's manifest directory so tests can reach repository-relative fixture data
deterministically.

## Variables a build script sees

A package's build script runs with an environment Cabin builds from scratch: a fixed set of
`CABIN_*` variables, a short list of yours (`PATH` among them), and every variable whose name starts
with `CABIN_SDK_`, which is how you point a build script at an SDK.  Every build script of the
build may read the directories those name.  Nothing else of your environment reaches it.  See
[What a script is given](build-scripts.md#what-a-script-is-given).

## Why Cabin does not auto-inject `-DCABIN_PACKAGE_*` macros

Cargo's `CARGO_PKG_*` env vars are compile-time constants in Rust because `env!()` reads them during
compilation.  C/C++ has no equivalent: turning package metadata into compiler `-D` flags would
change every translation unit's preprocessor state, leak into public headers if surfaced via
`usage-requirements`, and churn every affected object file whenever the version bumps.

The default is therefore: **run/test executables receive the metadata as env vars; compile commands
do not receive `-DCABIN_PACKAGE_*` macros**.  Users who want the macro form can add explicit
`defines` to their target in the manifest.

## See also

- [`cargo-inspired-interface.md`](cargo-inspired-interface.md) - full Cabin-vs-Cargo audit.
- [`config.md`](config.md) - config-file precedence and `[paths] build-dir` syntax.
- [`toolchains.md`](toolchains.md) - toolchain inputs that participate in the build-configuration
  fingerprint.
