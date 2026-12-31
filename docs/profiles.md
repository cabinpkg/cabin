# Build profiles

A **profile** is a named set of compile-time settings, such as debug information, optimization level
and assertions.  Cabin has one for development and one for release, and a manifest can change them
or add others.

## Built-in profiles

Cabin always provides two profiles, even when the manifest has no `[profile.*]` tables:

| Profile   | `debug` | `opt-level` | `assertions` | C compile flags       | C++ compile flags          |
| --------- | ------- | ----------- | ------------ | --------------------- | -------------------------- |
| `dev`     | `true`  | `0`         | `true`       | `-std=<c-standard> -O0 -g`     | `-std=<cxx-standard> -O0 -g`        |
| `release` | `false` | `3`         | `false`      | `-std=<c-standard> -O3 -DNDEBUG` | `-std=<cxx-standard> -O3 -DNDEBUG` |

`dev` is the default, except for `cabin install`, which uses `release`.

The `-std=` flag does not come from the profile: `<c-standard>` and `<cxx-standard>` are the
target's [language standards](language-standards.md), which the manifest must declare.

## CLI selection

```sh
cabin build --profile dev
cabin build --profile release
cabin build --profile relwithdebinfo
```

`cabin build`, `check`, `run`, `test`, and `clean` accept `--profile <name>`, and `--release` as a
short form of `--profile release`, but not both at once.  `cabin install`, `metadata`, and `explain`
accept `--profile`.

Commands that only resolve, download, package or publish take no profile: it has no effect on
dependency resolution, the lockfile, or the archive.

`[build] profile = "<name>"` in `.cabin/config.toml` sets the default, but not for `cabin install`,
nor for `cabin tidy`, which always uses `dev`.  Without a profile flag, `cabin clean` covers every
profile.  See [`config.md`](config.md) for where Cabin looks for that file and what overrides it.

## Manifest syntax

Change a built-in profile or add your own with a `[profile.<name>]` table:

```toml
[profile.dev]
opt-level = 1            # override built-in: a faster dev cycle

[profile.release]
debug = true             # override built-in: keep debug info on

[profile.relwithdebinfo]  # custom: must declare `inherits`
inherits = "release"
debug = true
```

A [compiler wrapper](compiler-cache.md) such as `ccache` is not part of a profile.  Set it in
`[build]`.

### `[profile.<name>]`: selectable profile definition

Only `[profile.<name>]` defines a selectable profile.  Custom profiles must declare `inherits`;
the built-in `dev` and `release` profiles exist without manifest entries.

| Field        | Type                                    | Notes                                                         |
| ------------ | --------------------------------------- | ------------------------------------------------------------- |
| `inherits`   | string (profile name)                   | Required on custom profiles; rejected on `dev` / `release`.   |
| `debug`      | `true` / `false`                        | Whether `-g` is added to C/C++ compile commands.          |
| `opt-level`  | `0` / `1` / `2` / `3` / `"s"` / `"z"`   | Maps directly onto `-O0` … `-O3` / `-Os` / `-Oz`.             |
| `assertions` | `true` / `false`                        | When `false`, `-DNDEBUG` is added to C/C++ compile commands. |
| `defines` | array of strings | Preprocessor definitions, without control characters, applied to the package's own C and C++ compiles; consumers' interface definitions are target [`interface-defines`](manifest.md#edge-visibility). |
| `include-dirs` | array of paths | Relative include directories, without control characters, applied to the package's own C and C++ compiles - the producer-only counterpart of target `include-dirs`, which consumers inherit. |
| `cflags` | array of strings | Arguments applied only to C compilation. |
| `cxxflags` | array of strings | Arguments applied only to C++ compilation. |
| `ldflags` | array of strings | Arguments applied to package link commands. |
| `link-libs` | array of strings | Validated bare system-library names. |
| `frameworks` | array of strings | Validated bare Apple framework names. |
| `weak-frameworks` | array of strings | Those the program can run without. |

Any other key is an error.  Select compilers and other tools in [`[toolchain]`](toolchains.md)
instead.  [Inheritance and array flags](#inheritance-and-array-flags) says how the arrays of several
profiles combine.

### `[target.'cfg(...)'.profile]`: general conditional flag layer

These flags apply under every profile when the condition matches:

```toml
[target.'cfg(os = "linux")'.profile]
defines = ["USE_EPOLL"]
link-libs = ["pthread", "dl"]
```

It accepts only `defines`, `include-dirs`, `cflags`, `cxxflags`, `ldflags`, `link-libs`,
`frameworks`, and `weak-frameworks`.  They apply to the package's own sources, so workspace members
and dependencies may have such tables too.

### `[target.'cfg(...)'.profile.<name>]`: named conditional flag overlay

These flags apply only when both conditions hold:

- the `cfg(...)` condition matches; and
- the selected profile is `<name>` or inherits from it.

The table does not define a profile.  A package can add flags for a profile that only a workspace
using it defines, so an undeclared name is not an error.

It accepts the same eight arrays as the general table above, and rejects `inherits`, `debug`,
`opt-level`, `assertions`, `toolchain`, and unknown fields.  Of those settings, only the toolchain
can depend on a condition, in [a table of its own](toolchains.md#manifest-syntax).

A custom profile and its conditional flags therefore need two tables:

```toml
[profile.release-lto]
inherits = "release"

[target.'cfg(os = "linux")'.profile.release-lto]
cxxflags = ["-fno-semantic-interposition"]
ldflags = ["-flto"]
```

Without `[profile.release-lto]`, `cabin build --profile release-lto` fails.

Cabin passes `-fno-lto` to a GNU or Clang link unless a profile or environment flag asks for
link-time optimization (`-flto` or `-flto=...`).  A library built as LTO-only objects needs that
flag, except LLVM bitcode with a linker that reads it itself (LLD, ld64).

### Flags for one target

A target has no `cflags`, `cxxflags`, or `ldflags` of its own.  To give one program or library its
own optimization level, warning flags, or linker arguments, make it a [workspace](workspaces.md)
member of its own, and write the flags in that member's `[profile]` table, or in a
`[target.'cfg(...)'.profile]` or `[target.'cfg(...)'.profile.<name>]` one.  `[profile.<name>]` does
not serve here: only the workspace root [may hold it](#workspace-scope), and its flags reach every
package.

```toml
# hot/cabin.toml
[package]
name = "hot"
version = "0.1.0"
c-standard = "c11"

[target.'cfg(any(cc = "gcc", cc = "clang", cc = "apple-clang"))'.profile]
cflags = ["-O3", "-Wconversion"]

[target.'cfg(any(cc = "msvc", cc = "clang-cl"))'.profile]
cflags = ["/O2", "/W4"]

[target.hot]
type = "library"
sources = ["src/hot.c"]
```

The flags come after the optimization level of the selected profile, so theirs applies.  For C++
sources, use `cxxflags` and test `cxx`.

### Linux-only static linking

Define a profile that inherits from `release`, and put the flag in the conditional table for
`release`:

```toml
[profile.static]
inherits = "release"

[target.'cfg(os = "linux")'.profile.release]
ldflags = ["-static"]
```

On Linux, `--profile release` and `--profile static` both get `-static`, because `static` inherits
from `release`.  A `dev` build does not, and neither does any build for macOS or Windows.

Cabin passes `ldflags` as they are to the compiler that links.  The build succeeds only if that
compiler supports `-static` and static versions of every required library are available.

### Files that flags name

After an edit to a file that `cflags`, `cxxflags`, `ldflags`, or the
[environment's flags](environment-variables.md#cppflags--cflags--cxxflags--ldflags) name, Cabin
compiles or links again what the flag applies to.  So does `ninja` started by hand in the build
directory, within the limits below.  Cabin sees a file named in one of these ways, inside `-Wl,` and
after `-Xlinker` too:

- as a response file: `@flags.rsp`;
- as the value of an option that reads a file, such as `-specs=`, `--config=`, `-fprofile-use=`,
  `-fsanitize-ignorelist=`, `-fplugin=`, `--version-script=`, `--dynamic-list=`, `-T`, `/DEF:`, or
  `/ORDER:@`;
- as a word of its own, such as an object file, or the linker script of `-Wl,-T,layout.ld`.

The tools run in `<build-dir>/<profile>/`, and read a relative path from there.  From the default
build directory of a package that is its own workspace, `-Wl,-T,../../layout.ld` names a file in the
package's root.  Under `--target` that directory is two levels deeper.  Do not set another
directory with a flag, such as Clang's `-working-directory`: Cabin does not follow it, and most
compiles fail.

Linkers such as GNU ld look for a linker script, a version script or a dynamic list in the
directories of `-L` too.  So Cabin looks there for each name in the linker flags, and links again
when a file that it finds changes, even if the linker does not read it.  If every build writes such
a file, such as a link map, every build links again: give the file another name.  Cabin leaves out
what targets build, so do not call a script like a program that lies in one of these directories.
Cabin can miss a file in another directory that a tool searches, such as one of `-I`, of an `-L`
below the sysroot (`-L=lib` or `-L$SYSROOT/lib`), or of `-Llink/../lib` with mold, which takes that
for `lib`.

To Cabin, a leading `@` always marks a response file and a leading `-` an option.  If the name of a
file starts with one of them, put its directory first, as in `--version-script=./@exports.map`.  On
Windows, do not name a file by its drive without a root, as in `@C:flags.rsp`: Cabin can look for it
in another directory than the tools and miss its changes.  Write `@flags.rsp` or the full path.

Saving such a file builds again even if its content stays the same.  Every Cabin command that
builds, `cabin check` too, also looks for a regular file under each name.  When a name leads to
another path, to a file with another modification time or size, or to none, the compiles and links
with that flag run again once a command needs them.  If the tool needs the missing file, it reports
an error.  Cabin does not notice when a directory comes or goes that the name only passes, such as
`tmp` in `../tmp/../flags.rsp`, or one of `-L` for a name that starts with `..`.  As for source
edits, the clock must distinguish a change from the build before it.  If a file changes while Cabin
runs, Cabin can miss a later change of it.

Do not replace a file below `packages/` or `build-machine/packages/` in `<build-dir>/<profile>/`,
where Cabin and build scripts put what they make: Cabin may not notice.  Names in
`<build-dir>/<profile>/` that start with `.cabin-` are Cabin's own, so give no file of yours such a
name.  If a flag names a file that a target builds and that is not there yet, Cabin does not know to
build that target first.  Build it on its own before the target with the flag.

`ninja` started by hand knows only the files that the last Cabin command found, and none whose path
is not UTF-8.  After a build that succeeded it misses an older file put in the place of one, and a
file that was not there before.  It stops with an error when a file that it knows and cannot build
is deleted.  Cabin in turn does not know which files that `ninja` read.  If `ninja` built with an
edited file and you put the old one back with its old time, save the file again.  If `ninja` linked
again and found a new linker script, version script or dynamic list, and you then delete that file,
build with a new `--build-dir`, or run `cabin clean`, with the `--build-dir` of your build if it has
one.

Cabin does not read the files, so it can miss changes to what they name in turn, such as a script
that a linker script includes, or what only an `-L` in a response file finds.  Nor does it see a
library that only `-l` finds, a linker script that only `-B` or `LIBRARY_PATH` finds, a profile that
`-fprofile-use=` finds in a directory, a file behind `/clang:`, or the file of a rare option it does
not know, such as `-fbasic-block-sections=list=`.  A build script can [watch such a
file](build-scripts.md#a-file-the-linker-reads) for the linker.  Otherwise run `cabin clean` after
changing one.

### `link-libs`

`link-libs` is an array of **bare system-library names** - e.g.  `["pthread", "dl", "m"]` - that the
declaring package's objects require at link time.  It differs from `ldflags` in two ways:

- **It propagates.** A package's `link-libs` are added to the final link command of every executable
  whose link reaches any of the package's targets, through private edges too, as `-l<name>`
  (`<name>.lib` with MSVC) *after* every archive, where GNU `ld` needs it.  `ldflags` apply only to
  the declaring package's own link.  So a static library (such as sqlite3, which needs `-lpthread
  -ldl -lm` on Linux) brings its system libraries along, and its consumers need not name them.
- **It also works in registry packages.** Cabin drops the `cflags`, `cxxflags`, and `ldflags` of a
  dependency from a registry, but keeps its `link-libs`, because an entry can only be a library
  name: an ASCII letter, a digit or `_`, then ASCII letters, digits and `_ . + -`, with no spaces.

On the link line, packages contribute in link order: the executable's own package first, and every
package before the packages its linked targets depend on.  Each package's list stays in full, so a
name two packages list repeats: a linker that searches libraries left to right needs it after both.
Apple's linker resolves libraries in any order and warns on a repeated `-l`, so links for Apple
platforms keep only each name's first occurrence.

Pair it with `[target.'cfg(...)'.profile]` to scope libraries to the platforms that need them, e.g.

```toml
[target.'cfg(family = "unix")'.profile]
link-libs = ["pthread", "dl", "m"]
```

### `frameworks`

`frameworks` is an array of **bare Apple framework names** that the declaring package's objects
require, such as `["CoreFoundation", "Security"]`.  It follows the same rules as `link-libs`, and
reaches the linker as `-framework <name>` after the system libraries.  Only Apple platforms (`os =
"macos"` or `"ios"`) have frameworks; links for any other platform ignore the list.  A condition
still states the intent:

```toml
[target.'cfg(os = "macos")'.profile]
frameworks = ["CoreFoundation"]
```

### `weak-frameworks`

A program may not start on a system that lacks one of its `frameworks`.  If the package's code
checks at run time whether a framework is there, for example because only newer systems have it,
name the framework in `weak-frameworks` instead:

```toml
[target.'cfg(os = "macos")'.profile]
frameworks = ["Cocoa"]
weak-frameworks = ["CoreHaptics"]
```

The list follows the rules of `frameworks`, and reaches the linker as `-weak_framework <name>`.
Cabin 0.18.0 does not have it.  The build itself still needs the framework, which the SDK normally
has.  Where the system has no such framework, the program still starts, unless a shared library that
it loads needs the framework, and the addresses of the framework's functions and its Objective-C
classes are null.  A compiler drops the null check of a function unless its declaration is weak or
marked as newer than the deployment target, as Apple's headers do with `API_AVAILABLE`.

If any package in a link names the framework in `frameworks`, Cabin does not pass it as weak,
whatever the other packages say.  Cabin does not read flags in `ldflags` or from pkg-config for
this.  Among all mentions of a framework in a link, Apple's linker needs only one weak one to take
it as weak.

### Inheritance

- `[profile.dev]` and `[profile.release]` change only the fields they set; the others keep the
  built-in values.
- A custom profile **must** have `inherits`, which names a built-in or another custom profile.  A
  cycle is an error.
- A field that a profile does not set comes from the profile it inherits from.

### Inheritance and array flags

- **Scalar fields** (`opt-level`, `debug`, `assertions`) replace the inherited value.
- **Array fields append**: the values of the inherited profiles come first, those of the selected
  profile last.  In `include-dirs`, `link-libs`, `frameworks` and `weak-frameworks`, only the first
  of several equal entries counts, so you cannot repeat a library on the link line this way.  In
  `defines`, the last definition of a macro wins ([Field-level
  merging](toolchains.md#field-level-merging)).

The flags reach the command line in this order:

```text
[profile]
[target.'cfg(...)'.profile]

[profile.<root>]
[target.'cfg(...)'.profile.<root>]

[profile.<child>]
[target.'cfg(...)'.profile.<child>]
```

`<root>` is the profile at the start of the inheritance chain, and `<child>` the next one, down to
the selected profile.  When several conditions match, their tables apply in the [order of the
conditions](target-dependencies.md#order-of-the-conditions).

For example, with

```toml
[profile]
cxxflags = ["-Wall"]

[profile.release]
cxxflags = ["-O3"]

[profile.profiling]
inherits = "release"
cxxflags = ["-pg"]
```

selecting `profiling` resolves to

```
cxxflags = ["-Wall", "-O3", "-pg"]
```

Flags that exclude each other, such as `-O0` and `-O3`, `-fno-rtti` and `-frtti`, or `-flto` and
`-fno-lto`, then both reach the compiler, which decides what happens; usually the last one wins.
Keep such flags out of profiles that others inherit from.

### Workspace scope

Only the workspace root's `cabin.toml` may define `[profile.<name>]` tables.  In a member or a path
dependency they are an error: `profile tables may only appear in the workspace root manifest`.  In a
dependency from a registry they have no effect.  Flags in the root's tables reach every package in
the build, registry dependencies included, so keep warnings-as-errors and other strict flags out of
them.  Leave the tables out of a package that you publish: they are for the package or workspace at
the root of a build.

`[profile]`, `[target.'cfg(...)'.profile]`, and `[target.'cfg(...)'.profile.<name>]` belong to a
package: each package may have its own.  A workspace root without `[package]` has no sources, so
there they are an error; put them in the members that need them.

## Build directories

Each profile has its own output tree, so `dev` and `release` builds never overwrite each other:

```text
<build-dir>/<profile>/build.ninja
<build-dir>/<profile>/.cabin-build-scripts/<n>/build.ninja
<build-dir>/<profile>/compile_commands.json
<build-dir>/<profile>/.cabin-build.lock
<build-dir>/<profile>/cabin-toolchain.json
<build-dir>/<profile>/packages/<package>/<target>/...
<build-dir>/<profile>/build-machine/packages/<package>/<target>/...
<build-dir>/.targets/<triple>/<profile>/...
<build-dir>/.cabin-gc/...
<build-dir>/.cabin-build.lock
<build-dir>/.cabin-workspace
```

The `build-machine` tree holds [build dependencies](dependency-kinds.md#build-dependencies), built
for the build machine.  Each `.cabin-build-scripts/<n>` is a step that builds
[build scripts](build-scripts.md) before the rest.  A
[`--target <triple>`](toolchains.md#building-for-another-platform) build writes the same profile
trees under `.targets/<triple>/`; profile names cannot start with `.`, so a profile named like a
triple keeps a tree of its own.  `.cabin-gc` and `.cabin-build.lock` serve
[unused-output collection](#unused-build-outputs); `.cabin-workspace` names the
[workspace the directory serves](#build-directory-ownership).

`cabin clean` refuses a build directory that is, or holds, your home directory, the workspace root,
or a package root, and one that holds or lies within a declared source, precompiled header, or
include directory.

`cabin clean` also refuses, even with `--dry-run`, when the build directory or a directory between
it and something it would remove is a symlink, since a link could point the removal outside the build
directory.

To remove only selected members' outputs, use `cabin clean -p <name>`,
`cabin clean --default-members`, or `cabin clean --workspace`.  The last two accept
`--exclude <name>`.  These commands remove the selected package directories across known
profiles unless you choose one with `--profile` or `--release`.  Plain `cabin clean` cleans the
whole build directory even when the workspace declares default members.

A package name can also be a scope.  For example, removing `packages/fmtlib` would remove
`packages/fmtlib/fmt` too.  Cabin refuses `cabin clean -p fmtlib` if it finds
a package or dependency in the `fmtlib` scope.  It also refuses to clean `fmtlib/obj` when it
finds a package named `fmtlib`, since both can use `packages/fmtlib/obj`.  Package selection
leaves regular files at package directory paths alone, since they can be another package's
executables.

For this it reads the manifests of the workspace members and of their normal and build path
dependencies, and compares the name of every dependency declared there: a registry package, an
optional one or one of a member that you did not select counts too.  It can miss names found only
inside registry packages, patches, dev dependencies or older builds.  To remove a whole profile,
replace the package selection with `--profile <name>` and keep your manifest, build directory and
target options.

Cabin releases before `.targets` wrote `--target` builds to `<build-dir>/<triple>/<profile>/`.  Such
a build directory also predates the [owner record](#build-directory-ownership), so every command
refuses it until you remove it.  Should a release that old write one into a recorded build directory,
Cabin refuses to remove it as part of a profile or package selection when the profile name matches
the triple.  Plain `cabin clean` removes it.

A profile name is not empty, uses only ASCII letters, digits, `_`, `-`, and `.`, and does not start
with `.`.  It is a directory name on every platform, so it also must not:

- end with `.`, which Windows drops, so `dev.` would build into `dev`;
- be a Windows device name - `CON`, `PRN`, `AUX`, `NUL`, `COM1` to `COM9`, or `LPT1` to `LPT9` - in
  any letter case, with or without an extension (`nul.fast`);
- have a last extension that starts with `gch`, in any letter case (`ci.gch`), as precompiled
  headers of GCC do;
- differ from another profile name, built-in or declared, only in letter case: a case-insensitive
  filesystem (the Windows and macOS default) would give `Fast` and `fast`, or `Release` and
  `release`, one build directory.

Mixed-case names and internal dots are fine (`RelWithDebInfo`, `ci.fast`).  Names are
case-sensitive: `--profile Release` does not select `release`.

### Build directory ownership

A build directory belongs to the workspace that first builds into it, because two workspaces would
overwrite and clean each other's outputs.  `build`, `check`, `run`, `test`, and `tidy` record their
workspace in `.cabin-workspace` when the directory is missing or holds no subdirectory, only files
such as a `.gitignore`, and every command that writes or removes outputs, `cabin clean` and `cabin
clean --gc` included, refuses a build directory another workspace owns before doing so.  So an
absolute `[paths] build-dir` in the user-level configuration works for one workspace only.  Symlinks
and `..` in the path of either directory make no difference.

You can move a workspace together with a build directory inside it.  A build directory outside still
belongs to the old location.  `cabin clean` keeps the record, so to give a build directory to
another workspace, or to a workspace that moved away from it, remove the directory.

`cabin clean` never removes a regular file directly in the build directory, such as a `.gitignore`.
Every command, `cabin clean` included, refuses a directory that holds subdirectories but no record,
since it may not be a build directory at all.  Cabin releases before 0.18.0 wrote no record.  If it
holds only build outputs, remove it yourself; the next build starts it over.

## Unused build outputs

A build directory keeps the outputs of every profile, `--target` platform, package selection, and
source file it has ever built, so outputs of renamed sources, removed packages, and profiles no
longer used pile up.  Cabin removes those it can tell are unused.  If one is needed again, it is
built again.

**What counts as unused.**  `build`, `check`, `run`, and `test` record, in `<build-dir>/.cabin-gc/`,
the objects, depfiles, static libraries, executables, and `cabin check` stamps their commands are
set to write.  Cabin starts a new record over one that 0.18.0 wrote.  It does not collect outputs
that only the old one listed, but `cabin clean` removes them.

Age is counted in *active days*: days on which one of those commands used the build directory.  A
project left alone for a month ages nothing, and a build that skips a package, profile, or platform
does not make its outputs unused.  An output is unused once no plan has used it for more than
`max-age` active days (default 30).  A program that `cabin run` keeps running for days counts as
used on the day it started.

Names of outputs that differ only in letter case count as one output, used when any of them was,
even where the file system tells them apart.  So do names that differ in Unicode normalization, but
only where the file system takes them for one, and on Unix hard links to one file.  If a recent
output goes through a link below the build directory, Cabin cannot tell which file to protect, and
reports an error before it removes anything.

**When it is removed.**  The first `build`, `check`, `run`, or `test` of an active day removes
unused outputs once it no longer uses its own: after a successful build, or once the program or
tests exit.  It stops removing after about one second and leaves the rest to a later build.  It
skips collection when another Cabin process is using the build directory or its file system has no
file locks.  A problem is a warning, never a build failure.  `[gc] auto = false` turns this off (see
[`config.md`](config.md#gc)).

`cabin clean --gc` collects now, without the time limit, waiting for other Cabin processes to finish
with the build directory.  `--dry-run` lists what it would remove and writes nothing.  On Unix,
the preview reports an error if it cannot tell which hard link a recorded name identifies.
`--max-age <DAYS>` and `--max-size <SIZE>` override the configured policy for one run.

**Size budget.**  With `max-size`, after the age rule, collection removes the least recently used
outputs until the recorded outputs fit, but never one used on the current or previous active day; it
warns when those alone exceed the budget.  Sizes are file lengths, not allocated disk space.

**What is never removed.**  Collection removes only regular files at paths that a build recorded,
even if something else has replaced the file since, never through a symlink or junction below the
build directory, and then the directories it emptied.  The build directory itself may be a link, to
another disk for example; a build directory `cabin clean` refuses for holding the workspace, a
package, or sources is never collected.  It never removes a `build.ninja`, `compile_commands.json`,
Ninja's logs, files other tools write beside outputs (such as the `.pdb` and `.ilk` an MSVC link
writes for a user-supplied `/DEBUG`), outputs from before Cabin recorded usage, or anything outside
the build directory: the source-archive cache, vendored sources, and compiler-cache data are not
build outputs.  `cabin clean` removes everything but the regular files directly in the build
directory, among them the lock file and the [owner record](#build-directory-ownership).

### Concurrent commands

Several Cabin commands can use one build directory at once:

- Builds of different profiles and `--target` platforms run at the same time.  `build`, `check`,
  `run`, `test`, and `tidy` for the same profile and platform take turns.  `run` and `test` let the
  next one go before the program or tests start, so a `cabin` that they run can build the same
  profile.
- Collection and `cabin clean` need the build directory to themselves, until programs and tests
  started by `run` and `test` exit.  A `cabin clean` that such a program runs against its own build
  directory therefore fails, instead of waiting forever (see
  [`CABIN_BUILD_DIRS_IN_USE`](environment-variables.md#variables-cabin-sets-for-cabin-run-and-cabin-test)).

This rests on advisory locks held by the `cabin` process.  They do not cover Ninja, a program or
tests that outlive a killed `cabin`, Cabin releases before 0.18.0, or file systems without file
locks.

## Build configuration fingerprint

The profile's name, its `debug`, `opt-level` and `assertions`, and the resulting flags are part of
the [build configuration fingerprint](toolchains.md#build-configuration-fingerprint).  Conditional
flags count only when they apply.

## `cabin metadata`

`cabin metadata` reports a top-level `profiles` block:

```jsonc
{
  "profiles": {
    "selected": {
      "name": "relwithdebinfo",
      "debug": true,
      "opt_level": "3",
      "assertions": false,
      "source": "custom",
      "inherits_chain": ["release", "relwithdebinfo"]
    },
    "available": ["dev", "release", "relwithdebinfo"],
    "definitions": {
      "relwithdebinfo": { "name": "relwithdebinfo", "inherits": "release", "debug": true }
    }
  }
}
```

`available` and the keys of `definitions` are in alphabetical order, and `inherits_chain` starts at
the built-in profile.  Pass `--profile <name>` to see another profile.
`toolchain.build_flags_per_package` holds the final flags, conditional ones included.

## What profiles do *not* do

- They do not affect dependency resolution: `cabin resolve` and `cabin.lock` are the same for every
  profile, and there are no dependency tables for one profile.
- They do not enable [features](features.md) or optional dependencies.
- They do not select the toolchain.
- `profile` is not a `cfg(...)` key: use `[target.'cfg(...)'.profile.<name>]`.

## Limitations

Conditions are evaluated for the platform the build is for (the build machine, or the
[`--target`](toolchains.md#building-for-another-platform) platform) and its detected compilers.
