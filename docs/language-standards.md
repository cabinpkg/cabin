# Language standards

Each package declares the C and C++ standards of its sources in `cabin.toml`.  Cabin passes the
matching compiler flag, checks before the build that the compiler supports it, and checks that
whoever includes a library's headers compiles with a standard that the library accepts.

## Manifest fields

Four standard fields and `gnu-extensions`, each for `[package]` or `[target.<name>]`:

```toml
[package]
name = "foo"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"
interface-cxx-standard = "c++17"  # optional package-wide default

[target.core]
type = "library"
sources = ["src/core.cc"]
include-dirs = ["include"]
cxx-standard = "c++20"            # implementation standard override
interface-cxx-standard = "c++17"  # consumers only need C++17
gnu-extensions = true             # GNU-extension dialect for this target
```

- `c-standard` / `cxx-standard` - the **implementation standard**: how this package's (or target's)
  sources are compiled.  `.c` and `.m` sources use the effective C standard; `.cc` / `.cpp` /
  `.cxx` / `.c++` / `.C` and `.mm` sources use the effective C++ standard.  A mixed-language target
  compiles each source with its language's standard.
- `interface-c-standard` / `interface-cxx-standard` - the **interface requirement**: the inclusive
  range of standards consumers of the target's public headers may compile with.  A string
  (`"c++17"`) means that standard or anything newer.  The table `{ min = "c++11", max = "c++14" }`
  also sets a maximum, for headers that use something a later standard *removed* (dynamic exception
  specifications, `register`, ...).  `min` is required in the table form (omit `max` for
  minimum-only); an empty range (`max` older than `min`) is a manifest error.  Only meaningful on
  `library` / `shared-library` / `header-only` targets; a target-level interface field on an
  `executable`, `plugin`, `test` or `example` target is a manifest error.  At package level the
  fields are defaults for the library targets, and do nothing in a package without any.  The value
  `"none"`, for these two fields only, says that sources in that language cannot include the headers
  at all.
- `gnu-extensions` - whether the target's sources compile in the compiler's GNU dialect: `false`
  (the default), `true`, or `"if-available"`, with no `{ workspace = true }` form; any other value
  is a manifest error.  A target-level value overrides the package-level one.  It changes only the
  [flag](#flag-lowering) (`-std=gnu++20` instead of `-std=c++20` on GCC and Clang), not what the
  headers require of consumers.  A target that imports a [C++ module](targets.md#c-modules) must use
  the same standard and dialect as the module's target.  The compiler's GNU mode is more than added
  syntax: system headers declare more without `__STRICT_ANSI__`, and GCC's GNU C modes default to
  `-ffp-contract=fast` and `-fexcess-precision=fast` where its ISO C modes default to `off` and
  `standard`.
  - `true` states that the sources need GNU extensions.  With `cl` and `clang-cl`, building a target
    that compiles sources is then an error.
  - `"if-available"` states that the sources build in the GNU dialect of GCC and Clang, and in the
    compiler's own dialect elsewhere - as many C libraries do that CMake builds with its default
    `C_EXTENSIONS ON`.  It acts like `true` with GCC and Clang and like `false` with `cl` and
    `clang-cl`.  Cabin 0.18.0 refuses this value.

`c-standard` and `cxx-standard` say how the target is compiled **and**, without an `interface-*`
field, what its consumers need.  Declare `interface-*` when the public headers accept a different
range: an older minimum (a library compiled as C++20 whose headers need only C++17), or a maximum.
The target's own standard must lie inside that range (see [Precedence](#precedence)), because its
sources include its headers.

### Workspace defaults

A workspace root's `[workspace]` table accepts the same four fields as shared defaults; member
packages opt in per field:

```toml
[workspace]
members = ["packages/*"]
cxx-standard = "c++20"
```

```toml
# member cabin.toml
[package]
name = "core"
version = "0.1.0"
cxx-standard = { workspace = true }   # inherits c++20
```

- The `[workspace]` fields take the same values as the `[package]` ones, but not `{ workspace = true
  }`.
- A member opts in **per field** with `<field> = { workspace = true }`, at `[package]` level only -
  a marker on a `[target.<name>]` field is rejected.  The workspace root's own `[package]` may opt
  into its own `[workspace]` values.
- An inherited value counts as if the member's `[package]` declared it, in every rule below, so
  `[target.<name>]` fields still override it.
- The value comes from the
  [package's own workspace](workspaces.md#the-workspace-a-package-inherits-from), also when the
  package is a path dependency of another one.  Opting into a field that this workspace's root does
  not declare, or without a workspace, fails at load with an error naming the package, the field, the
  manifest path, and the workspace root if there is one.
- `workspace = false` is rejected: either remove the field or declare a literal standard value.

## Accepted values

Anything else is an error.

- C: `c89`, `c99`, `c11`, `c17`, `c23`.  `c90` means `c89`.
- C++: `c++98`, `c++11`, `c++14`, `c++17`, `c++20`, `c++23`, `c++26`.  `c++03` means `c++98`.

Standards are ordered by date in each language (so `c11 < c17`).  GNU spellings (`gnu11`, `gnu++20`,
...) are not values: use `gnu-extensions`.

Write a range only as `{ min = "...", max = "..." }`, and only on the interface fields.  Strings
such as `">=c++17"`, and a range on `c-standard` or `cxx-standard`, are errors that say so, as is a
`max` older than `min`.  `"none"` too is valid only on the interface fields.

## Precedence

Per language, per target:

- Effective implementation standard: `[target.<name>].c-standard`, then `[package].c-standard` (the
  same for `cxx-standard`).
- Effective interface standard (library-like targets): `[target.<name>].interface-c-standard`, then
  `[package].interface-c-standard`, then the target's effective implementation standard (the same
  for C++).

There is **no built-in default**:

- A target that compiles C sources must have an effective `c-standard`; one that compiles C++
  sources must have an effective `cxx-standard`.  Without one the manifest is refused, with an error
  that names the target and the missing field.
- A `header-only` target must declare at least one interface standard (`interface-c-standard` /
  `interface-cxx-standard`, at `[target.<name>]` or `[package]` level) so consumers know what its
  headers require.
- A library that compiles sources may still omit its interface fields: the interface defaults to its
  implementation standard.  A declared `"none"` prevents that.

A library target's implementation standard must lie **inside** its interface range for the same
language, because its own sources include its public headers.  Otherwise loading fails with
`cabin::language::interface_standard_contradiction`, which names the target, both values and the
violated bound.  The rule covers only languages that the target compiles, so not a header-only
target.

Packages from a registry keep their own standards, whatever your package declares: a published C++20
library compiles as C++20 in your build.  (Their raw `cflags` and `cxxflags` are dropped.)

## Flag lowering

Cabin passes the standard in the form that the compiler takes:

| Compiler | Flag |
| --- | --- |
| GCC / Clang | `-std=<value>` (e.g. `-std=c++20`); with `gnu-extensions = true` or `"if-available"`, the GNU spelling of the same ISO level (`-std=gnu++20`, `-std=gnu17`) |
| MSVC (`cl` / `clang-cl`) | `/std:<value>` - only `c11`, `c17`, `c++14`, `c++17`, `c++20` and, on `cl`, `c++23` have stable flags; `gnu-extensions = "if-available"` adds nothing |

Two targets in one build can differ in both the standard and `gnu-extensions`.  With `cl` and
`clang-cl`, a standard without a stable flag (C89, C99, C23, C++98, C++11, C++26, and C++23 on
`clang-cl`) is an error before the build.  So is a target with `gnu-extensions = true` that compiles
sources: remove the field, use `"if-available"` if the sources also build without GNU extensions, or
build with GCC or Clang.  A C++ compile with `cl` also passes `/Zc:__cplusplus`, so `__cplusplus`
names the selected standard (see [Windows / MSVC](toolchains.md#windows--msvc) for the `cl` versions
it needs).

`compile_commands.json` holds the standard of each file as built, for clangd and `cabin tidy`.  It
spells C++23 for `cl` as `/std:c++23preview`, the older name of the flag, because Clang ignores
`/std:c++23` and falls back to C++14.  After you change a standard, only the affected files compile
again.

## Toolchain validation

Before it builds, Cabin checks every standard that the build needs against the compiler's version.
Targets that the command does not build do not count, nor do the dependencies that `cabin check`
does not compile.  A library that a [build script](build-scripts.md) may later
[replace](build-scripts.md#supplying-a-library) does count.  Compiles for the build machine are
checked against its compiler.  The oldest version accepted for each flag:

| C standard | GCC | Clang | Apple Clang | `clang-cl` | MSVC `cl` |
| --- | --- | --- | --- | --- | --- |
| `c89` / `c99` | always | always | always | n/a | n/a |
| `c11` | always | always | always | 13 | 19.28 |
| `c17` | 8 | 6 | 10 | 13 | 19.28 |
| `c23` | 14 | 18 | 17 | n/a | n/a |

| C++ standard | GCC | Clang | Apple Clang | `clang-cl` | MSVC `cl` |
| --- | --- | --- | --- | --- | --- |
| `c++98` / `c++11` | always | always | always | n/a | n/a |
| `c++14` | 5 | always | always | always | 19.10 |
| `c++17` | 5 | always | always | always | 19.11 |
| `c++20` | 10 | 10 | 12 | 13 | 19.29 |
| `c++23` | 11 | 17 | 16 | n/a | 19.52 |
| `c++26` | 14 | 17 | 16 | n/a | n/a |

`always` means any recognized version, and `n/a` that the compiler has no stable flag, which is an
error.  When Cabin cannot tell the version of a compiler, it assumes that the compiler supports the
standard.

## Interface enforcement

A library target imposes its effective interface standard on every target whose sources see its
headers: its direct dependents and, through public edges, their consumers (see [Edge
visibility](manifest.md#edge-visibility)).  Cabin checks each language before the build:

- The consumer's implementation standard must lie **inside** the library's range.  Below the
  minimum, raise the consumer's standard.  **Above the maximum, only a lower standard or a version
  of the library that accepts yours can help.** Cabin does not verify that the headers compile under
  each standard in the range: it assumes that headers valid under one standard stay valid under
  newer ones unless the author sets a maximum.
- Another check reports an explicit `"none"` (see [Post-resolution compatibility
  errors](#post-resolution-compatibility-errors)), and `ignore-interface-standard = true` on the
  dependency can allow it.  Nothing can override a range.
- A library imposes a requirement for a language only if it has sources in it, declares a field for
  it at target level, or its package declares an *interface* standard for it.  An *implementation*
  standard at package level alone imposes nothing: a pure C library whose package declares no C++
  interface standard does not restrict C++ consumers.
- The check applies only to languages the consumer compiles and whose sources see the dependency.

Because an omitted interface standard defaults to the effective implementation standard, a library
declaring `cxx-standard = "c++20"` and nothing else implicitly requires C++20 from consumers;
declare `interface-cxx-standard = "c++17"` to relax that when the public headers permit.

Between two dependencies, `cabin check` reports what the [post-resolution
check](#post-resolution-compatibility-errors) finds.  A requirement that a compiled library takes
from its implementation standard it reports only for the [dependency sources that it
compiles](check.md#what-gets-checked), such as module interfaces.  Every other command that plans a
build, such as `cabin build` or `cabin tidy`, always reports that one too, before it compiles the
target.

## The conflict rule

A `-std=`, `--std=` or `/std:` flag in the manifest's `cflags` (C) or `cxxflags` (C++) fails the
build with `cabin::language::standard_flag_conflict` when it reaches a compile whose standard the
manifest declares.  As every compiled language must declare one, select standards only with the
fields above, and GNU extensions with `gnu-extensions = true`.  Flags from the environment
(`CPPFLAGS`, `CFLAGS`, `CXXFLAGS`) and from `pkg-config` are exempt and not checked (see [Not
supported](#not-supported)).

## Fingerprint

The effective standards of the package and of every target, `gnu-extensions` and
[`import-std`](targets.md#importing-the-standard-library) are part of the [build-configuration
fingerprint](toolchains.md#build-configuration-fingerprint).  Where a value came from is not, and
neither are the paths of the installed standard library.  `gnu-extensions = "if-available"` counts
like `true`, even with `cl` and `clang-cl`.

## Metadata

`cabin metadata` reports the effective standards, and where each comes from, in the `configuration`
block of each package that declares features or a language setting other than `import-std = false`,
and `cabin explain build-config <package> --format json` prints the same.  Neither shows the
standards of a package from a registry, unless a [`[patch]`](patch-overrides.md) supplies it from a
local directory.  For a library `codec` with C and C++ sources:

```json
"language": {
  "c":   { "standard": "c11",   "source": "package" },
  "cxx": { "standard": "c++17", "source": "package" },
  "targets": {
    "codec": {
      "c":   { "standard": "c11",   "source": "package" },
      "cxx": { "standard": "c++20", "source": "target" },
      "interface_c":   { "requirement": { "min": "c11" },                    "source": "compile-standard" },
      "interface_cxx": { "requirement": { "min": "c++11", "max": "c++20" }, "source": "target" },
      "gnu_extensions": true
    }
  }
}
```

- `source` is `package`, `target`, `workspace` (an inherited value), or `compile-standard`: an
  interface value taken from the implementation standard.
- A language that nothing declares has no entry, and neither does the C interface that a C++ library
  leaves undeclared.
- `interface_*` keys appear only on `library`, `shared-library` and `header-only` targets.
  `requirement` holds `min`, and `max` when there is one, or is the string `"none"`.
- `gnu_extensions` is `true` or `"if-available"`, and absent when `false`.  `import_std` appears
  only on targets that enable it.

`cabin package` and `cabin publish` write two things to the package metadata: what `[package]`
declares, as `language`, and what each library requires of its consumers, as `standards`.  The
requirement there is the one of [the check after resolution](#post-resolution-compatibility-errors):
for a language that a compiled library implements without declaring an interface standard for it,
there is none, although the [build](#interface-enforcement) requires the implementation standard.
Each of the two is absent when it would be empty.  An implementation standard is a string there,
such as `"c++20"`.  An interface requirement is an object with `min`, and `max` when there is one,
or the string `"none"`.  The resolver reads [`standards`](package-index.md#standard-metadata) from
the registry's index.  In the archive, the inherited value replaces the `{ workspace = true }`
marker, with `c90` written as `c89` and `c++03` as `c++98` (see
[`package-format.md`](package-format.md)).  Package such a member as part of its workspace, from
inside it or with `--manifest-path`: without the workspace, the marker is an error.

## Post-resolution compatibility errors

After resolution, a command that builds or checks, such as `cabin build` or `cabin check`, examines
every edge between the targets it uses, and reports each violation as an error, per language.
`cabin tidy` does not.  A target imposes on its consumers, for each language, the first requirement
that matches:

| The target's interface declaration for the language | Requirement on consumers |
| --- | --- |
| `"none"` | no consumer standard is accepted |
| a minimum or `{ min, max }` range | the declared range |
| none, and a header-only target implements the language | its implementation standard or newer |
| none, and a compiled target implements the language | nothing |
| none, and the target implements no C++ (C++ consumers) | nothing |
| none, and the target implements no C (C consumers) | no consumer standard is accepted |

The last row does not apply to an `executable`, `plugin`, `test` or `example` target itself, which
has no headers for others.  The requirements of the libraries that an `executable`, `test` or
`example` depends on through public edges still do.

The interface declaration follows [Precedence](#precedence) without its fallback to the
implementation standard.  A compiled target implements a language when it has sources of that
language; a header-only target, only when it sets that language's `c-standard` / `cxx-standard` at
target level.  A target's effective requirement intersects its own requirement with the effective
requirements of the targets it depends on over public edges; private edges do not propagate.  Each
edge is checked for every language the consuming target compiles, at that target's effective
implementation standard, so a header-only consumer's own edges are never checked.

A target that compiles both C and C++ can use a library whose own requirement accepts no consumer
standard in one of the two.  Only its sources in the other language see that library's headers, and
the edge is checked for that language alone (see [Edge visibility](manifest.md#edge-visibility)).
A target that compiles only the language left out gets the error, and so does one whose dependency
offers its headers to a language but re-exports a library that does not.  Declare `"none"` on such a
dependency if its public headers are for the other language only.  The languages a target compiles
are those of the sources its manifest lists, on every platform: a source listed only for another
platform counts, and one that a build script generates does not.

The command reports all violations and then exits with status 1.  Each error names the manifest
lines behind it, for example:

```text
`app:app` (c++17, app/cabin.toml:12) -> `foo:bar` requires C++ consumers at `c++20`
or newer via public dependency `baz:baz` (`interface-cxx-standard`, baz/cabin.toml:8)
```

It names the consumer and its standard, the dependency and its requirement, and where the
requirement comes from, edge by edge when it arrives through several public ones.  It says when the
requirement was inferred for a header-only target, or comes from a `"none"`.  For a range, it prints
the whole range (`` requires C++ consumers within `c++11..c++14` ``) and the source of the bound
that failed.  When two requirements have no standard in common, it names both:

```text
`app:app` (c++17, app/cabin.toml:12) -> `mid:mid` cannot be consumed from C++: no C++
standard satisfies its combined interface requirements - `modern:modern` requires at
least `c++20` via public dependency `modern:modern` (`interface-cxx-standard`,
modern/cabin.toml:9) while `legacy:legacy` accepts at most `c++14` via public dependency
`legacy:legacy` (`interface-cxx-standard`, legacy/cabin.toml:9)
```

To fix an error:

- below a minimum, raise the consumer's standard; above a maximum, **lower** it;
- when two requirements have no standard in common, change one of them so that they overlap;
- use an older version of a registry dependency;
- as a last resort, and only for `"none"` or the last row of the table, exempt the edge with
  `ignore-interface-standard = true` (below).  It does not help against a range, which the
  [build](#interface-enforcement) enforces too for every language that the consumer compiles on the
  platform.  `cabin check` can pass, when it does not compile that consumer.

If `cabin.lock` chose the version of the dependency, the error also mentions the pin.  A standard
declaration may have changed since Cabin wrote the lockfile, so the note suggests `cabin update` for
[dependencies it selects](lockfile.md#cabin-update).

This check and [the one before the build](#interface-enforcement) can disagree, in both directions:
only this one reports `"none"`, and only the other one takes the implementation standard of a
compiled library as its requirement.

`ignore-interface-standard = true` on a table entry in `[dependencies]` or `[dev-dependencies]` (see
[`manifest.md`](manifest.md#ignore-interface-standard)) exempts that edge alone.  There is no
setting for a whole package or build.  Cabin still checks the edge and prints a note instead of the
error.  When the override is in a registry package's own manifest, the note appears only with
verbose output (`-v`, `CABIN_TERM_VERBOSE`, or `[term] verbose`).

## Version selection

When the resolver orders the versions of a dependency, it can prefer those whose standards fit the
workspace.  `[resolver] incompatible-standards` in `.cabin/config.toml` (see
[`config.md`](config.md#resolver)) or the `CABIN_RESOLVER_INCOMPATIBLE_STANDARDS` environment
variable says whether it does.  The value names follow Cargo's
`resolver.incompatible-rust-versions`:

- `fallback` (the default) prefers versions whose declared interface standards the workspace
  satisfies, deprioritizes versions that declare nothing relevant, and ranks a
  declared-incompatible version last - newest-first within each tier, and never filtered.  When it
  selects an older version of a package than `allow` would for a standard reason, `cabin update` /
  `cabin resolve` name the selected version, the version `allow` selects, and the requirement that
  held it back, or that the newer version declares no standard.  When `allow` would select the
  same version, they do not name a newer one that was passed over.
- `allow` selects by version requirements alone, so standards never change `cabin.lock`.  The checks
  above then report each library of an incompatible version that the build uses and that does not
  fit.

The standard of the workspace is, for each language, the oldest implementation standard among the
targets of the selected packages and the libraries and plugins of the packages they reach by path,
even through an optional dependency that no feature enables, or one for another platform:

- A target that a flag such as `--bin` leaves out counts too.
- A header-only target never counts, since it compiles nothing.
- Tests and examples count only in a command that uses dev dependencies, such as `cabin test`.
- A target counts only if its `required-features` are enabled.  A feature that only a build
  dependency enables does not count as enabled.

A candidate version's requirement is the intersection of every row of its index
[`standards`](package-index.md#standard-metadata) table, so a stricter target the workspace never
links can still hold a version back, and so can a language whose sources would not see the
dependency.  The preference uses the requirements of the [post-resolution
check](#post-resolution-compatibility-errors), so a compiled library without an interface field
restricts nothing for the languages it has sources in.  Neither `"none"` nor, for C, a library that
implements no C and declares no `interface-c-standard` fits a workspace that compiles that language.

The preference only orders versions: it rules none out, and the checks above still run.

- An eligible locked version takes priority over standard preferences.
- The chosen versions must also satisfy the rest of the dependency graph.  For example, another
  package can require a shared dependency at a version that rules out an otherwise compatible
  candidate.  If the resolver selects an incompatible version instead of retaining a lock, the
  report names the selected version's unmet requirement.
- The preference can still make a command fail where `allow` succeeds, when the older version has a
  problem that the newer one does not have: for example, it [claims a native
  library](manifest.md#links) that another package claims too.

## Publish checks

`cabin publish`, including `--dry-run`, checks the standards of every library-like target of a
package before it writes that package, reporting findings by target name, C before C++:

- **Error:** the target's declared interface range excludes its own implementation standard (a
  minimum newer than it, or a maximum older than it).  This also covers a header-only target's own
  `c-standard` / `cxx-standard`, which [loading](#precedence) does not check.  The package is not
  published.  With `--registry-dir`, the packages before it in the same command can already be.  A
  dry-run without `--registry-dir` can have written their files to its output directory.
- **Warning:** a header-only target sets a language's implementation standard at target level
  but declares no interface standard for it at either level, so the published requirement is
  that standard or newer, inferred rather than declared.
- **Warning:** a patch release narrows a target's declared interface requirement: some consumer
  standard the patched version accepted is no longer accepted (a raised minimum, a new or lowered
  maximum, a shifted range, or `"none"`).  The patched version is the newest published
  non-pre-release version below the new one with the same `major.minor`; an `x.y.0` release, a
  pre-release, a target absent from the patched version, and a patched version published without
  a `standards` table are not compared.  Only each target's own declaration is compared, so a
  stricter requirement that arrives through a public dependency is not reported.

Warnings print to stderr (with `--format json`, in the output's `warnings` array) and the publish
proceeds.  The patch-release check reads the registry's
published versions, so it runs with `--registry-dir` and against a remote registry; a dry-run
without `--registry-dir` skips it and says so.

## Deferred

Cabin has none of these:

- a resolver mode that rules versions out by their standards, which is not planned either;
- standards that depend on `cfg(...)` or the profile, and a command-line option for the preference
  mode;
- several builds of one library, one for each consumer standard.

## Not supported

Cabin has no value for MSVC's `/std:c++latest` and `/std:clatest`, and none is planned.  They mean
the newest draft that the compiler knows rather than one standard, so Cabin could neither check them
nor build reproducibly with them.  If you need one, pass it in `CXXFLAGS` or `CFLAGS`, which Cabin
does not check.
