# Environment variables

This page lists the `CABIN_*` variables and the compiler flag variables that Cabin reads, and those
it sets for the programs that `cabin run` and `cabin test` start.  The page on toolchains describes
[`CC`, `CXX` and `AR`](toolchains.md#environment-variables), and
[`SDKROOT`](toolchains.md#building-for-another-platform).  `NINJA` names the Ninja executable to use
([Runtime Requirements](installation.md#runtime-requirements)).  In GitHub Actions, a [verification
record](package-format.md#verification-records) also needs variables that the runner sets.

Cabin itself ignores any other `CABIN_*` variable, but a later version may give the name a meaning.
For variables of your own, use another prefix.  Of the `CABIN_*` names, only those that start with
[`CABIN_SDK_`](#variables-a-build-script-sees) stay yours.

## Read-side variables

| Name | Default | Meaning |
|---|---|---|
| `CABIN_CONFIG` | unset | Path of the only [config file](config.md#file-locations) to load. |
| `CABIN_CONFIG_HOME` | platform user config home with `cabin` suffix | Override for the per-user config home.  Used as given, without a further `cabin` directory.  The default is `$XDG_CONFIG_HOME/cabin` or `$HOME/.config/cabin` on Linux and macOS, and `%APPDATA%\cabin` on Windows. |
| `CABIN_NO_CONFIG` | unset | When truthy, no config files load at all |
| `CABIN_BUILD_DIR` | `build` in the workspace root | Build output directory.  A relative value is taken against the current directory. |
| `CABIN_CACHE_DIR` | unset | Artifact cache directory for this invocation.  Wins over `CABIN_CACHE_HOME` and the platform fallback. |
| `CABIN_CACHE_HOME` | platform user cache home with `cabin` suffix | Per-user cache home (the directory the global cache lives under).  Used as given, without a further `cabin` directory.  The default is `$XDG_CACHE_HOME/cabin` or `$HOME/.cache/cabin` on Linux and macOS, and `%LOCALAPPDATA%\cabin` on Windows. |
| `CABIN_NET_OFFLINE` | unset | Forbid network access this invocation |
| `CABIN_REGISTRY_TOKEN` | unset | Bearer token for registry access.  When set and non-empty it wins over the stored login session for the default hosted registry's origin and for a loopback origin the user chose (`--index-url` or user-level config); other registries - and a loopback origin a checked-out project's config or a `[source-replacement]` hop picked - always use the stored session.  See [`remote-registry.md`](remote-registry.md#environment-override). |
| `GITHUB_ACTIONS`, `ACTIONS_ID_TOKEN_REQUEST_URL`, `ACTIONS_ID_TOKEN_REQUEST_TOKEN` | set by the GitHub Actions runner | Read (never set) by `cabin publish` to run the [trusted-publishing auto-exchange](remote-registry.md#publishing-from-github-actions) when no explicit token is set.  `ACTIONS_ID_TOKEN_REQUEST_TOKEN` is a credential and is scrubbed from spawned tools like `CABIN_REGISTRY_TOKEN`. |
| `CABIN_GITHUB_OAUTH_URL` | `https://github.com` | For tests only: the host that `cabin login`'s [device flow](remote-registry.md#cabin-login-and-cabin-logout) contacts. |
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

An empty `CABIN_TERM_COLOR` counts as unset.  Any other value is an error:

```text
$ CABIN_TERM_COLOR=sometimes cabin build
error: invalid CABIN_TERM_COLOR value 'sometimes'; expected one of: auto, always, never
```

What Cabin relays from Ninja and the compiler during a build has its control characters escaped
(ESC prints as `\u{1b}`), since it quotes source files and manifests.  When `CLICOLOR_FORCE` is set
and not `0`, color sequences pass, and a line that holds one ends with a color reset.

Machine-readable output (`cabin metadata --format json`, `cabin tree --format json`, etc.) is always
emitted without color regardless of the selected mode, so you can pipe it into `jq`.

### Terminal verbosity (`CABIN_TERM_VERBOSE`, `CABIN_TERM_QUIET`, `-v`, and `-q`)

Choose either `-q` / `--quiet` or `-v` / `--verbose`.  They conflict even on opposite sides of
a command name, as in `cabin -q build -v`.

These flags override `CABIN_TERM_QUIET` and `CABIN_TERM_VERBOSE`, which, when truthy, override the
user config's [`[term] quiet` and `verbose`](config.md#term); the default is normal status output.
The two environment variables use the truthy / falsy spellings listed above.  Both truthy at once is
an error, unless one of the flags is given; `cabin metadata` fails even then.

### Build jobs (`CABIN_BUILD_JOBS` and `--jobs`)

Cabin lets the user cap the number of parallel jobs the build backend runs.  `-j` / `--jobs <N>` (on
`cabin build`, `cabin check`, `cabin run`, `cabin test`, and `cabin tidy`) overrides
`CABIN_BUILD_JOBS`, which overrides [`[build] jobs`](config.md#build); with none of them, Ninja
picks a count derived from the host's CPU count, and `cabin tidy` leaves it to `run-clang-tidy`.
`cabin publish` [verifies](package-format.md#publish-verification) as many packages at once as
`CABIN_BUILD_JOBS` or `[build] jobs` sets, one per CPU when neither does.  `<N>` must be a positive
integer.  Anything else is an error, but an empty `CABIN_BUILD_JOBS` counts as unset:

```text
$ cabin build --jobs 0
error: invalid value '0' for '--jobs <N>': expected a positive integer, got 0
$ CABIN_BUILD_JOBS=many cabin build
error: invalid CABIN_BUILD_JOBS value "many": invalid jobs value "many"; expected a positive integer
```

Cabin passes the value to Ninja as `-jN`, with two exceptions.  The builds `cabin publish` verifies
side by side also pass Ninja `-l` with the CPU count, on Windows just under one more ([package
format](package-format.md#publish-verification)).  And the compiler flag
[`-save-temps`](#the-compiler-flag--save-temps) can limit a build to one job at a time.  For `cabin
test` the job count limits the build phase only; how many test executables run at once is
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

The flag also counts in a [response file](profiles.md#files-that-flags-name) or a configuration
file of Clang's (`--config=<file>`).  When a flag names one, Cabin asks the compiler which flags it
reads, and adds this one to the command.  That happens when a Cabin command plans the build, so run
`cabin build` rather than Ninja after you edit such a file.  If Cabin cannot run the compiler for
this, as when the flags beside the file make the command too long for Windows, the Cabin command
fails.  Move flags into the file then.

Set `CABIN_BUILD_JOBS=1` when Cabin does not see the flag, as in the `CL` or `_CL_` variable of
`clang-cl`, a configuration file that Clang loads by itself, a specs file of GCC's, or any file with
Clang 6 or older.  Cabin does none of what follows for such a flag either, so leave it out of a
project with precompiled headers, modules or header units.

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
  so, because the kept text of a header has lost each `#pragma once`.  It refuses the command if
  Clang still reads the flag from a file.  Remove it there.

### Standard-aware version preference (`CABIN_RESOLVER_INCOMPATIBLE_STANDARDS`)

Chooses whether resolution prefers package versions that support your language standard.  The
variable overrides [`[resolver] incompatible-standards`](config.md#resolver); no flag sets it, and
the default is `fallback`.

`fallback` prefers versions that support it and reports a version it holds back.  `allow` looks at
the version requirements only.  A blank value counts as unset, and any other value is an error.  See
[Version selection](language-standards.md#version-selection).

### `CPPFLAGS` / `CFLAGS` / `CXXFLAGS` / `LDFLAGS`

Cabin adds the flags in these variables to those of the manifest:

| Variable | Reaches |
|---|---|
| `CPPFLAGS` | every C and every C++ compile command |
| `CFLAGS` | every C compile command |
| `CXXFLAGS` | every C++ compile command |
| `LDFLAGS` | every link command |

#### Parsing

Cabin splits each value into arguments as a POSIX shell splits words, with quotes and backslash
escapes, but runs no shell and expands nothing.  Two things differ from a shell: `#` starts no
comment, and a carriage return outside quotes separates arguments, so a value with Windows line
endings works.

An empty value adds nothing.  An unfinished quote or a backslash at the end is an error:

```text
$ CXXFLAGS="'oops" cabin build
error: invalid CXXFLAGS: could not parse shell words
```

#### Layer order

The flags of a command come in this order ([Toolchains](toolchains.md#layer-order) also has
inherited and conditional named profiles).  A later layer adds to the earlier ones and removes none,
but the last definition of a name in `defines` counts:

1. Cabin's own flags: the target's [language standard](language-standards.md) and the profile's
   `-O`, `-g` and so on.
2. The package's own `[profile]` table.
3. The package's matching `[target.'cfg(...)'.profile]` blocks.
4. The selected profile's `[profile.<name>]` block.
5. `CPPFLAGS`, `CFLAGS`, `CXXFLAGS`, `LDFLAGS`.

The order holds separately for the flags of both languages, the flags of one language, and the link
flags.  A compile command has the flags of both languages before those of its own.  So where the
last of two options counts, a `cflags` entry of the manifest overrides `CPPFLAGS`, and `CFLAGS`
overrides both.

The variables apply to **primary** packages only, that is, to your workspace's members.  They do not
reach registry packages or path dependencies outside the workspace, so a `-Werror` in `CXXFLAGS`
cannot break those.  With `--target` they do not reach build dependencies and build scripts either.

#### Commands and reproducibility

`cabin build`, `cabin check`, `cabin run`, `cabin test`, `cabin tidy`, and `cabin install` read the
four variables, and so does the build with which `cabin publish` verifies a package.  The flags are
part of the build configuration, so a changed value rebuilds what it affects.

`cabin fmt`, `cabin clean`, `cabin new`, and `cabin init` ignore them.

#### Output policy

- At the normal [verbosity](#terminal-verbosity-cabin_term_verbose-cabin_term_quiet--v-and--q), a
  build prints these flags only when something fails: in the command of the compile or link, or in
  an error about a flag.  The compiler can print them too, for example when one of them is its own
  `-v`.
- With `-v`, `CABIN_TERM_VERBOSE` or `[term] verbose`, it prints how many flags each variable adds,
  such as `cabin: applying CPPFLAGS (2 args)`, and every command that Ninja runs, flags included
  unless they are in a [response file](toolchains.md#long-command-lines).
- With `-vv` it prints the flags of each variable instead of their number.
- All of this goes to stderr, not to [stdout](cargo-inspired-interface.md#output-streams), so JSON
  output stays parseable.
- `cabin metadata` and `cabin explain build-config <name> --format json` print the flags to stdout
  as part of their result.  `cabin metadata` lists those of each package that has any, under
  `toolchain.build_flags_per_package`.
- Every build, at any verbosity, writes the flags into `build.ninja` files in the build directory,
  and those of compiles into `compile_commands.json` too.  Such a file can keep the flags of an
  earlier build.
- Flags can contain local paths or secrets, so check a log, such a result or a build directory
  before you share it.

#### `LD` is not honored

Cabin links with the C or C++ compiler and ignores `LD`.  To choose a linker, use the compiler's
option, such as `LDFLAGS=-fuse-ld=lld` with GCC or Clang.

## Variables Cabin sets for `cabin run` and `cabin test`

The program that `cabin run` starts, and each test of `cabin test`, gets your environment and these
variables:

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

In Rust, `env!("CARGO_PKG_VERSION")` reads such a value while it compiles.  C and C++ have no
equivalent.  A macro in every compile command would rebuild all objects whenever the version
changes, and could leak into public headers.  Cabin therefore gives these values to the programs it
runs and not to the compiler.  If your code needs one at compile time, add it to `defines` in the
manifest.

## See also

- [`cargo-inspired-interface.md`](cargo-inspired-interface.md) - how Cabin compares with Cargo.
- [`config.md`](config.md) - config-file precedence and `[paths] build-dir` syntax.
- [`toolchains.md`](toolchains.md) - how Cabin chooses compilers.
