# Language standards

Cabin treats C and C++ language standards as **typed build metadata**: you declare them in
`cabin.toml`, and Cabin lowers them to the dialect-correct compiler flag, validates that the
selected toolchain supports them before the build, enforces library interface requirements on
consumers, folds them into the build-configuration fingerprint, and reports them through `cabin
metadata` / `cabin explain build-config`.

This document is the canonical specification.

## Manifest fields

Four kebab-case standard fields plus `gnu-extensions`, accepted at both `[package]` and
`[target.<name>]` level:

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
- `interface-c-standard` / `interface-cxx-standard` - the **interface requirement**: the
  inclusive range of standards consumers of the target's public headers may compile with.  A
  string value (`"c++17"`) declares a **minimum-only** requirement - that standard or anything
  newer.  The table form `{ min = "c++11", max = "c++14" }` declares a **bounded** requirement:
  consumers must sit inside the inclusive range - the way to publish headers that use a
  construct a later standard *removed* (dynamic exception specifications, `register`, ...).
  `min` is required in the table form (omit `max` for minimum-only); an empty range
  (`max` older than `min`) is a manifest error.  Only meaningful on `library` / `shared-library` / `header-only`
  targets; a target-level interface field on an `executable` / `test` / `example` target is a
  manifest error.  Package-level interface fields are defaults consumed only by library-like
  targets (they are allowed, and inert, in packages without any).  The special value `"none"`
  declares that the target's headers are not consumable from that language at all; it is valid
  only on these two fields.
- `gnu-extensions` - whether the target's sources compile in the compiler's GNU dialect: `false`
  (the default), `true`, or `"if-available"`, with no `{ workspace = true }` form; any other
  value is a manifest error.  A target-level value overrides the package-level one.  It affects
  only which compiler flag spelling the standard lowers to (`-std=gnu++20` instead of
  `-std=c++20` on GCC/Clang; see [Flag lowering](#flag-lowering)) and never participates in
  interface compatibility.  The compiler's GNU mode is more than added syntax: system headers
  declare more without `__STRICT_ANSI__`, and GCC's GNU C modes default to `-ffp-contract=fast`
  and `-fexcess-precision=fast` where its ISO C modes default to `off` and `standard`.
  - `true` states that the sources need GNU extensions.  On the MSVC dialect a target that
    compiles sources with it is rejected at planning time - `cl.exe` has no GNU dialect mode -
    never silently ignored.
  - `"if-available"` states that the sources build in the compiler's GNU dialect where it has one,
    and in its own dialect elsewhere - the usual shape of a C library built with CMake's default
    `C_EXTENSIONS ON` and `#ifdef _MSC_VER` branches for MSVC.  It lowers like `true` on
    GCC/Clang and like `false` on the MSVC dialect.

Mental model: `c-standard` / `cxx-standard` set how the target is compiled **and** double as its
interface requirement unless `interface-*` overrides them.  Declare `interface-*` when the
public interface accepts a *different* range than the implementation standard implies - an
older minimum (a library compiled as C++20 whose public headers only use C++17), or a maximum
(headers that stop compiling once a standard removes a feature they use).  The target's own
implementation standard must sit inside its declared interface range: a minimum newer than the
implementation, or a maximum older than it, is rejected as a contradiction (see
[Precedence](#precedence)) - the target's own translation units include its own public
headers.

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

- The `[workspace]` fields take **literal values only** - the same typed value sets (including
  the interface fields' `{ min, max }` table form) as the `[package]` fields, with the same
  errors.  The opt-in marker is not a legal value there.
- A member opts in **per field** with `<field> = { workspace = true }`, at `[package]` level only -
  a marker on a `[target.<name>]` field is rejected.  The workspace root's own `[package]` may opt
  into its own `[workspace]` values.
- The workspace loader resolves the marker at load time, and the inherited value lands in the
  member's **package tier** - the precedence chain below is unchanged, and `[target.<name>]` fields
  still override an inherited value.
- Opting in counts as declaring: the escape-hatch conflict rule fires for an inherited standard
  exactly as for a literal, and interface relevance / enforcement treat inherited values like
  literals.
- The value comes from the
  [package's own workspace](workspaces.md#the-workspace-a-package-inherits-from), also when the
  package is a path dependency of another one.  Opting into a field that this workspace's root does
  not declare, or without a workspace, fails at load with an error naming the package, the field, and
  the manifest path.
- `workspace = false` is rejected: either remove the field or declare a literal standard value.

## Accepted values

Typed value sets of ISO levels; anything else is a manifest parse error listing the valid
identifiers.

- C: `c89`, `c99`, `c11`, `c17`, `c23`.  `c90` is a parse alias of `c89`, normalized immediately.
- C++: `c++98`, `c++11`, `c++14`, `c++17`, `c++20`, `c++23`, `c++26`.  `c++03` is a parse alias of
  `c++98`, normalized immediately.

Ordering is the plain chronological chain per language (in particular `c11 < c17`).  GNU dialect
spellings (`gnu11`, `gnu++20`, …) are not standard values - GNU extensions are the orthogonal
per-target `gnu-extensions` setting - so they are rejected as ordinary unknown values.

Two further shapes get dedicated diagnostics instead of the generic unknown-value error:

- Range-like **strings** (anything containing `>=`, `<=`, `>`, `<`, `,`, or `..`) are rejected
  with an error pointing at the table syntax: a bounded interface requirement is declared as
  `{ min = "...", max = "..." }`, never as a string.  The table form is valid only on the
  interface fields - `c-standard` / `cxx-standard` select the single standard the sources
  compile with, so a range table there is rejected with an error naming the interface fields.
  An empty range (`max` older than `min`) is rejected everywhere it could appear: the manifest
  parser, the canonical package metadata, and the index loaders all validate `min <= max`.
- `"none"` is valid only on `interface-c-standard` / `interface-cxx-standard`; on `c-standard` /
  `cxx-standard` it is rejected with an error naming the interface fields, because compiled sources
  always need a concrete standard.

## Precedence

Per language, per target:

- Effective implementation standard: `[target.<name>].c-standard` - > `[package].c-standard`
  (same chain for `cxx-standard`).
- Effective interface standard (library-like targets): `[target.<name>].interface-c-standard` - >
  `[package].interface-c-standard` - > the target's effective implementation standard (same chain
  for C++).

There is **no built-in default**.  Standards are required where they matter:

- A target that compiles C sources must have an effective `c-standard`; one that compiles C++
  sources must have an effective `cxx-standard`.  A manifest that violates this is rejected at load
  with an error naming the target, the missing field, and the `{ workspace = true }` opt-in.
- A `header-only` target must declare at least one interface standard
  (`interface-c-standard` / `interface-cxx-standard`, at `[target.<name>]` or `[package]` level) so
  consumers know what its headers require; a header-only target without one is rejected at load.
- A library that compiles sources may still omit its interface fields: the interface defaults to
  the (explicitly declared) effective implementation standard.  A declared `"none"` occupies the
  same slot in the chain, so it also suppresses that fallback.

One combination is rejected outright, after workspace markers resolve: for the same language,
the target's effective implementation standard must sit **inside** its effective interface
range.  An interface minimum newer than the implementation standard - or an interface maximum
older than it - is a contradiction: the target's own translation units could not include (or
already exceed) its own public headers' declared range.  The load fails with
`cabin::language::interface_standard_contradiction` naming the target, both values, and the
violated bound.  The check applies per library-like target and only to languages the target
actually compiles (a header-only target has no translation units, so it is exempt).

A workspace-inherited value (see "Workspace defaults" above) occupies the `[package]` slot of the
chain - inheritance adds no new tier, and opting in with `{ workspace = true }` counts as
declaring.

Registry packages keep their own declared standards: unlike the raw `cflags` /
`cxxflags` escape hatches (dropped for registry packages during flag resolution), a typed standard
is a bounded correctness requirement, so a published `c++20` library still compiles as C++20 inside
your build.

## Flag lowering

The standard never appears in `[profile]` flags; the dialect layer spells it:

| Dialect | Spelling |
| --- | --- |
| GCC / Clang | `-std=<value>` (e.g. `-std=c++20`); with `gnu-extensions = true` or `"if-available"`, the GNU spelling of the same ISO level (`-std=gnu++20`, `-std=gnu17`) |
| MSVC (`cl` / `clang-cl`) | `/std:<value>` - only `c11`, `c17`, `c++14`, `c++17`, `c++20` and, on `cl`, `c++23` have stable flags; `gnu-extensions = "if-available"` adds nothing |

The GNU spelling is produced by the dialect layer at lowering time from the target's ISO level and
its effective `gnu-extensions` value - strictly per target, so two targets in one build may differ
in both.  Standards without a stable MSVC flag (C89/C99/C23, C++98/11/26, and C++23 on `clang-cl`) are rejected before
the build on the MSVC dialect, as is any compile of a target with `gnu-extensions = true` (`cl.exe` has no GNU
dialect mode; remove the field, use `"if-available"` if the sources also build without GNU
extensions, or build with GCC/Clang).  A C++ compile on `cl` also passes
`/Zc:__cplusplus`, so `__cplusplus` names the selected standard (see
[Windows / MSVC](toolchains.md#windows--msvc) for the `cl` versions it needs).
`compile_commands.json` records the same
per-file standard the build uses, so
clangd and `cabin tidy` see exactly how each translation unit compiles.  It spells C++23 for `cl` as
`/std:c++23preview`, the older name of the flag, because Clang ignores `/std:c++23` and falls back
to C++14.  Changing a standard changes
the lowered command, so Ninja rebuilds exactly the affected translation units.

## Toolchain validation

Before writing each Ninja file, Cabin checks every standard the planned compiles request against
the detected compiler.  Checking only the highest standard would miss gaps in MSVC support
(`/std:c++20` exists but `/std:c++11` does not).  A sibling target that `cabin run --bin <name>`
never plans cannot gate the toolchain, and the dependency compiles `cabin check` drops do not
gate the check.

Each [build script](build-scripts.md) step checks its plan too, including a library the script
may later [replace](build-scripts.md#supplying-a-library).  Cabin checks build-machine and
target compiles against their respective compilers.  The thresholds gate acceptance of the exact flag spelling:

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

`always` means any recognized version; `n/a` means no stable flag exists and the request is rejected
on that compiler with an actionable error.  A compiler whose version banner cannot be parsed fails
open (`assumed-default`), matching the rest of capability detection.  The planner additionally
records any MSVC-dialect compile whose standard has no stable `/std:` flag, or that uses C++23 with
a compiler that lacks the flag; the build is rejected if that compile survives into the final
graph - so a dependency compile `cabin check` drops never gates the check, while `cabin build` /
`run` / `test` / `tidy` still fail fast on real violations.

## Interface enforcement

A library-like target imposes its effective interface standard on every target whose compiles see
its headers - its direct dependents and, through public edges, their consumers (see
[Edge visibility](manifest.md#edge-visibility)) - per language, checked after planning and before
any Ninja file is written:

- The consumer's effective implementation standard must sit **inside** the dependency's
  interface range: at least its minimum, and - when the dependency declares a `max` - at most
  its maximum.  Below the minimum the remedy is raising the consumer's standard; **above the
  maximum only lowering it (or a newer dependency) can help** - accepted ranges are not open
  above once capped.  The minimum side is a pragmatic compatibility policy, not a proof - it
  assumes headers valid under standard *N* stay valid under newer modes unless the author caps
  them; Cabin does not verify header validity per standard.  `gnu-extensions` never
  participates in this comparison.
- An explicit `"none"` requirement is deliberately **not** enforced by this build-time layer:
  the post-resolution compatibility check owns it (see
  [Post-resolution compatibility errors](#post-resolution-compatibility-errors)), together
  with the per-edge
  `ignore-interface-standard = true` override that can unblock exactly that class.  Range
  violations are enforced at both layers and cannot be overridden.
- A language is relevant to a dependency only if the dependency has sources of that language,
  declares a target-level field for it, or is library-like while its package declares a
  package-level *interface* standard for it.  A package-level *implementation* default alone never
  creates relevance - a pure-C library whose package declares no C++ interface standard imposes
  no C++ requirement on C++ consumers.
- The check applies only to languages the consumer compiles and whose sources see the dependency.

Because an omitted interface standard defaults to the effective implementation standard, a library
declaring `cxx-standard = "c++20"` and nothing else implicitly requires C++20 from consumers;
declare `interface-cxx-standard = "c++17"` to relax that when the public headers permit.

Like the other standards checks, enforcement is scoped to the final planned graph: the planner
records each incompatibility on the consumer's compiles, so a pair whose compiles `cabin check`
drops - a dependency built below another dependency's interface requirement - never gates the
syntax-only check, while `cabin build` / `run` / `test` / `tidy` still fail before anything is
compiled.

## The conflict rule

Declaring a first-class standard alongside a raw standard flag is ambiguous and rejected: if a
planned compile carries both a first-class implementation standard declaration for its language
(package level, or a target-level field on the compiled target) and a `-std=` / `--std=` / `/std:`
token in the manifest-derived `cflags` (C) / `cxxflags` (C++), the build fails with
`cabin::language::standard_flag_conflict`.  The conflict is scoped to the compiles the declaration
covers - an unbuilt sibling target's declaration never gates a command that does not compile it -
and environment `CPPFLAGS` / `CFLAGS` / `CXXFLAGS` and `pkg-config` output are exempt (candidates
are detected before those layers merge).  A workspace-inherited standard counts as a declared
standard for this rule - opting in is declaring.

Because every compiled language must declare a standard, a manifest-level raw standard flag always
sits next to some covering declaration for the compiles it reaches: the raw-flag route through
`cflags` / `cxxflags` is effectively closed for standard selection.  GNU extensions do not need it
(`gnu-extensions = true` is the first-class knob), and the environment variables above remain the
deliberately unvalidated injection point (see [Not supported](#not-supported)).

## Fingerprint

The effective standards (package level plus every target, implementation and interface) are folded
into the [build-configuration fingerprint](toolchains.md#build-configuration-fingerprint) under a
labeled `language-standards` section - values only; provenance labels do not move the fingerprint.
A target's effective `gnu-extensions` contributes a line only when `true` or `"if-available"`, so
the default moves nothing.  The two values contribute the same line, because they lower to the
same command on every dialect where `true` builds; on the MSVC dialect `"if-available"` still moves
the fingerprint away from `false`, which lowers the same, because the fingerprint hashes the
requested tools rather than the compiler detected for them. Enabling
[`import-std`](targets.md#importing-the-standard-library) also adds a line
for that target. The installed library's paths stay out of the fingerprint.

## Metadata

`cabin metadata` reports the effective standards with provenance inside each declaring package's
`configuration` block, and `cabin explain build-config <package> --format json` renders the same
shape, here for a library `codec` with C and C++ sources:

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

Sources are `package` / `target` / `workspace`, plus `compile-standard` for an interface value
defaulted from the effective implementation standard.  A language with no declaration anywhere
reports no entry at all - there is no built-in default - and neither does the C interface that a C++
library leaves undeclared.  A workspace-inherited value reports `"source": "workspace"` - for
implementation standards and for package-level inherited interface standards alike.  `interface_*`
keys appear only on `library` / `shared-library` / `header-only` targets; their `requirement` is the
`{ min, max }` pair (an explicit `"none"` reports as the string `"none"`), with `max` present
exactly when the requirement is bounded.  `gnu_extensions` is the target's
effective value as declared - `true` or `"if-available"` - and is omitted when `false`.
`import_std` appears only on targets that enable it. The block
is deterministic and additive to the stable metadata contract.

`cabin package` / `cabin publish` preserve manifest-declared standard fields in the canonical
per-version metadata, and the index loaders round-trip them opaquely (older index entries without
the field keep loading).  Implementation standards serialize as bare strings; interface fields
serialize as their `{ min, max }` requirement (or `"none"`), `max` present exactly when
declared - the wire carries the declared bounds and nothing else, and every loader validates
`min <= max` on read.  A workspace-inherited value is baked in as a literal, and the archived
`cabin.toml` is normalized: a targeted, format-preserving rewrite replaces the marker-bearing
standard fields with their resolved literals (the dependency-marker rewrite shares the same pass -
see [`package-format.md`](package-format.md)), so packaging an inherited member produces an archive
byte-identical to a literal-declaring twin.  Standalone `cabin package` on a marker-bearing manifest
fails with a clear error directing the user to package from inside the workspace, and registry
manifests that nonetheless carry markers are rejected at load - an external
package's compile standard is never chosen by the consuming workspace.  The registry build
honors the extracted manifest; the resolver reads published interface requirements only to order
candidate versions (see [Version selection](#version-selection)).

## Post-resolution compatibility errors

`cabin build` / `check` / `run` / `test` always run a check over every edge of the resolved target
graph - after resolution, whether fresh or lockfile-seeded - and report every violated dependency
edge as an error, one per violated language.  Each dependency target imposes, per language, the
first matching requirement:

| The target's interface declaration for the language | Requirement on consumers |
| --- | --- |
| `"none"` | no consumer standard is accepted |
| a minimum or `{ min, max }` range | the declared range |
| none, and a header-only target implements the language | its implementation standard or newer |
| none, and a compiled target implements the language | nothing |
| none, and the target implements no C++ (C++ consumers) | nothing |
| none, and the target implements no C (C consumers) | no consumer standard is accepted |

The last row is not reported where it originates at an `executable` / `test` / `example` target,
which exposes no headers; requirements reaching it from the libraries behind it still apply.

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

Any violation fails the command with exit code 1 after all diagnostics have rendered.  Each error
renders the provenance chain with manifest `path:line` references - for example:

```text
`app:app` (c++17, app/cabin.toml:12) -> `foo:bar` requires C++ consumers at `c++20`
or newer via public dependency `baz:baz` (`interface-cxx-standard`, baz/cabin.toml:8)
```

naming the consuming target and its effective standard (with the declaring manifest and line), the
dependency and its effective requirement - marked as inferred for header-only inference, or noting
that consumption was disabled by an interface `"none"` - and the origin declaration, hop by hop
when the requirement arrives over more than one public edge.  Composed requirements intersect
their accepted ranges, so a bounded violation renders the full range (`` requires C++
consumers within `c++11..c++14` ``) and cites the failing bound's own chain: the minimum's for
a too-old consumer, the maximum's for a too-new one.  When two requirements intersect to the
**empty** range, no consumer standard can satisfy the edge, and the error names *both*
clashing origins with their chains:

```text
`app:app` (c++17, app/cabin.toml:12) -> `mid:mid` cannot be consumed from C++: no C++
standard satisfies its combined interface requirements - `modern:modern` requires at
least `c++20` via public dependency `modern:modern` (`interface-cxx-standard`,
modern/cabin.toml:9) while `legacy:legacy` accepts at most `c++14` via public dependency
`legacy:legacy` (`interface-cxx-standard`, legacy/cabin.toml:9)
```

The remedies match the failing direction: raise the consumer's standard below a minimum,
**lower** it above a maximum (raising cannot help against a cap), make the requirements
overlap for an empty intersection; pin an older version of a registry dependency; and, as a
last resort, exempt the edge with `ignore-interface-standard = true` (below).  The exemption
is only offered for the forbidden classes (an interface `"none"`, the strict cross-language
default) - exactly the ones the always-on build-time enforcement deliberately accepts; a range
violation (either bound, including an empty intersection) is independently rejected by that
enforcement, so exempting it here could not unblock the command.  A registry
dependency whose resolved
version came out of an existing `cabin.lock` additionally notes that the lockfile records version
pins only - so the likely cause is a standard declaration that changed in a manifest after the
lockfile was generated - and suggests `cabin update` to re-resolve (see
[`lockfile.md`](lockfile.md)).  The check never influences version selection.  The resolver-level defaults apply (see [Version selection](#version-selection)
below): no implementation-standard fallback for compiled libraries, and `"none"` is unsatisfiable -
so the check can disagree with the build-time enforcement above by design, in both directions.

A single escape hatch exists, deliberately narrow and per-edge:

- **Per-edge override.**  `ignore-interface-standard = true` on a `[dependencies]` /
  `[dev-dependencies]` table entry (see
  [`manifest.md`](manifest.md#ignore-interface-standard)) exempts exactly that edge.  The check
  still evaluates the edge and prints a downgraded note that the edge is unchecked - the override
  suppresses the failure, not the evaluation.  When a registry dependency's own manifest declares
  the override, the note prints only at verbose output (`-v`, `CABIN_TERM_VERBOSE`, or
  `[term] verbose`), for that dependency's maintainers and for debugging; overrides in local packages
  (the root, workspace members, path and `[patch]` packages) always print it.  Errors print at
  every verbosity, including errors inside registry dependencies.  It is deliberately narrow:
  there is no package-wide or global variant.

## Version selection

The resolver consults standard compatibility when it orders candidate versions, controlled by
`[resolver] incompatible-standards` in `.cabin/config.toml` (see
[`config.md`](config.md#resolver)) or the `CABIN_RESOLVER_INCOMPATIBLE_STANDARDS` environment
variable.  The value vocabulary is Cargo's `resolver.incompatible-rust-versions` verbatim:

- `fallback` (the default) prefers versions whose declared interface standards the workspace
  satisfies, deprioritizes versions that declare nothing relevant, and ranks a
  declared-incompatible version last - newest-first within each tier, and never filtered.  When it
  selects an older version of a package than `allow` would for a standard reason, `cabin update` /
  `cabin resolve` name the selected version, the version `allow` selects, and the requirement that
  held it back, or that the newer version declares no standard.  A newer version passed over in a
  package whose selection matches `allow`'s is not reported.
- `allow` makes selection a pure function of semver constraints: standards never move a lockfile,
  and incompatibilities surface only through the post-resolution enforcement above.  This is the
  strict / deterministic mode, not a legacy one.

The workspace consumer standard used for the check is the Cargo-style approximation: per language,
the minimum effective implementation standard declared across workspace member targets.  A
candidate version's requirement is the intersection of every row of its index
[`standards`](package-index.md#standard-metadata) table, so a stricter target the workspace never
links can still hold a version back, and so can a language whose sources would not see the
dependency.  An eligible locked version takes priority over standard preferences.
The chosen versions must also satisfy the rest of the dependency graph.  For example,
another package can require a shared dependency at a version that rules out an otherwise
compatible candidate.  If the resolver selects an incompatible version instead of retaining
a lock, the report names the selected version's unmet requirement.
Preference is an ordering heuristic, never a hard constraint - it never introduces a resolution
failure `allow` would not also produce, and the always-on build-time enforcement (and the
post-resolution check above) remain the correctness authority.
Preference uses the requirement rules of the post-resolution check above, so its defaults
deliberately differ from the build-time enforcement above, which still runs after
resolution: at resolve time a compiled library with no declared interface field
imposes no constraint (no implementation-standard fallback), while an explicit `"none"` makes the
dependency unsatisfiable from that language instead of imposing nothing.

## Publish checks

`cabin publish`, including `--dry-run`, checks the standards of every library-like target before
anything is written, reporting findings by target name, C before C++:

- **Error:** the target's declared interface range excludes its own implementation standard (a
  minimum newer than it, or a maximum older than it).  This repeats the load-time contradiction
  check of [Precedence](#precedence) and also covers a header-only target's target-level
  `c-standard` / `cxx-standard`.  The publish fails before any registry write.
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

- Hard in-resolver standard filtering is permanently out of scope; only the soft preference above
  and the post-resolution checks refuse a resolution.
- `cfg(...)`-conditional or per-profile standards; per-command CLI overrides of the preference
  mode.
- Duplicate build variants (one library compiled once per consumer standard).

## Not supported

The MSVC `/std:c++latest` and `/std:clatest` spellings are intentionally **not** mapped as
first-class standards, and there is no plan to add them.  They float to the compiler's newest
in-progress draft rather than naming a concrete standard, so they cannot participate in Cabin's
typed value set, per-standard toolchain validation, interface enforcement, or the reproducible
build-configuration fingerprint.  If you need them, inject them through the environment
(`CXXFLAGS` / `CFLAGS`), which merges after the manifest layers and is exempt from the conflict
rule; that route is deliberately unvalidated and unpinned.
