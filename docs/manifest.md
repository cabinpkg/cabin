# `cabin.toml` Reference

This document describes the `cabin.toml` schema currently understood by the manifest parser, the
workspace loader, the build planner, the resolver, and the artifact layer.

Registry packages declared with versioned dependencies must, after fetch and extraction, contain a
valid `cabin.toml` at the archive root.  Cabin rejects an extracted package whose
`[package].name` or `[package].version` disagrees with the resolved entry.  See
[`artifacts.md`](artifacts.md) for the source-archive contract.

## Top-level structure

A manifest may contain these top-level sections:

- at most one `[package]` table
- zero or more `[target.<name>]` tables
- zero or more `[target.'cfg(...)'.<kind>]` conditional dependency or toolchain tables
- zero or more `[target.'cfg(...)'.profile]` general conditional flag layers
- zero or more `[target.'cfg(...)'.profile.<name>]` named conditional flag overlays
- zero or more `[target.'cfg(...)'.sources]` platform-conditional target sources (see
  [Targets](targets.md#platform-conditional-sources))
- zero or more `[target.'cfg(...)'.interface-defines]` platform-conditional interface defines (see
  [Targets](targets.md#platform-conditional-interface-defines))
- zero or one `[dependencies]` table
- zero or one `[dev-dependencies]` table
- zero or one `[build-dependencies]` table (see
  [Dependency kinds](dependency-kinds.md#build-dependencies))
- at most one `[workspace]` table
- at most one `[features]` table
- at most one `[profile]` table plus `[profile.<name>]` tables
- at most one `[build]` table to set [`compiler-wrapper`](compiler-cache.md#configuration)
  in a standalone package or workspace root
- at most one `[toolchain]` table
- at most one `[patch]` table
- at most one `[standard-header-shadowing]` table

A manifest must contain at least one of `[package]` and `[workspace]`.  Package-specific tables such
as targets, dependencies, features, conditional dependency, source, interface-define, and profile
flag tables, and the flag fields of the bare `[profile]` table require `[package]`; without it they
are rejected.
Workspace policy tables such as `[workspace]`, `[profile.<name>]`, `[build]`, `[toolchain]`,
`[patch]` and `[standard-header-shadowing]` may appear on a workspace root without `[package]`.

Naming convention: manifest field names and value strings are kebab-case (`include-dirs`,
`header-only`, `opt-level`, `dev-dependencies`).  The single exception is the `cfg(...)` predicate
keys `cc_version` and `cxx_version`, which follow the cfg grammar's snake_case convention.

```toml
[package]
name = "my-project"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
greet = { path = "../greet" }
fmt = ">=10.0.0 <11.0.0"

[target.my-app]
type = "executable"
sources = ["src/main.cc"]
deps = ["greet", "fmt"]
```

## `[package]`

| Field | Type | Required | Description |
| --- | --- | --- | --- |
| `name` | string | yes | Package name: a bare `<name>` or a scoped `<scope>/<name>` with exactly one `/`.  `<name>` matches `[a-z0-9][a-z0-9_-]*`: lowercase ASCII letters, digits, `_`, and `-`, starting with a letter or digit.  A scope has 1 to 39 lowercase ASCII letters, digits, or hyphens.  Hyphens may appear only between the first and last characters.  The hosted registry has separate [rules for claiming a scope](remote-registry.md#scopes).  Uppercase and `.` are rejected, and names are compared exactly, never case-folded.  Each part names a build directory, so neither may be a Windows device name (`con`, `prn`, `aux`, `nul`, `com1` to `com9`, or `lpt1` to `lpt9`); the registry refuses the same names.  Registry packages are always scoped; bare names are local-only and rejected by `cabin publish`. |
| `version` | string | yes | Valid [SemVer](https://semver.org/) string. |
| `description` | string | no | [One line of plain text](#catalog-fields) describing what the package does, up to 512 UTF-8 bytes. |
| `repository` | string | no | [HTTPS link](#catalog-fields) to the source repository. |
| `homepage` | string | no | [HTTPS link](#catalog-fields) to the project home page. |
| `documentation` | string | no | [HTTPS link](#catalog-fields) to the package documentation. |
| `readme` | string | no | [Path in the package](#catalog-fields) to the README file. |
| `keywords` | array of strings | no | Up to five [search terms](#catalog-fields). |
| `license` | string | no | [SPDX license expression](#license) describing the package's licensing, such as `"MIT OR Apache-2.0"`.  Omitted means unspecified.  A package that is published must declare it; see [`license`](#license). |
| `license-file` | string | no | [Path in the package](#catalog-fields) to a file supplementing the [license expression](#license). |
| `c-standard` | string | no | Package-wide C implementation standard (`c89`, `c99`, `c11`, `c17`, `c23`; `c90` is an alias of `c89`).  There is no built-in default: every target that compiles C sources needs an effective value from this field or its own `[target.<name>]` override.  See [Language standards](language-standards.md). |
| `cxx-standard` | string | no | Package-wide C++ implementation standard (`c++98` … `c++26`; `c++03` is an alias of `c++98`).  There is no built-in default: every target that compiles C++ sources needs an effective value from this field or its own `[target.<name>]` override. |
| `interface-c-standard` | string or `{ min, max }` table | no | Package-wide default C interface requirement for `library` / `shared-library` / `header-only` targets: a string minimum (`"c11"`), a bounded inclusive range (`{ min = "c99", max = "c17" }`, `max` optional), or `"none"` (headers not consumable from C). |
| `interface-cxx-standard` | string or `{ min, max }` table | no | Package-wide default C++ interface requirement for `library` / `shared-library` / `header-only` targets; same forms as the C field. |
| `gnu-extensions` | boolean or `"if-available"` | no | Package-wide default for the per-target GNU-extensions dialect knob (default `false`): `true` requires the compiler's GNU dialect, `"if-available"` uses it where the compiler has one.  See [Language standards](language-standards.md). |
| `include` | array of strings | no | The files and directories, relative to the package root, that `cabin package` archives besides the root `cabin.toml` and the root [build script](build-scripts.md).  An omitted or empty list uses the default selection, which can refuse ignored untracked files.  For a package that declares [`[package.upstream]`](#packageupstream) the list selects from the tree rebuilt from the upstream archive instead.  Of the package directory itself only the manifest, the declared patches and the build script are archived.  Each entry is a literal forward-slash path (no `.` or `..` component, no trailing `/`, and no `*` or `?`).  List the `patches` directory too when the package declares patches.  See [Package format](package-format.md#include--exclude-policy). |

Inside a workspace, each of the four standard fields also accepts the `{ workspace = true }` opt-in
form, inheriting the literal declared on the workspace root's `[workspace]` table - see
[Language standards](language-standards.md).  `gnu-extensions` has no marker form.  `version`,
`license` and the [catalog fields](#catalog-fields) that name no file accept the same form and take
their value from the root's `[workspace.package]` table - see
[Workspace package fields](workspaces.md#workspace-package-fields).

Source-language *classification* stays per-file (target kinds, `.c` vs `.cc` extensions - see
[Targets](targets.md)); the standard each language compiles with is governed by the fields above and
their per-target overrides ([Language standards](language-standards.md)).

### Catalog fields

Use a short description and a repository link to help people identify your package.  Add a home
page or documentation link when you have a separate destination for it.  For example, a C library
could declare the following fields.

```toml
[package]
name = "demo/text"
version = "1.0.0"
description = "Decode UTF-8 text in C."
repository = "https://example.org/code/text"
documentation = "https://example.org/docs/text/"
keywords = ["unicode", "text"]
readme = "README.md"
license = "MIT AND LicenseRef-Extra"
license-file = "LICENSES/extra.txt"
include = ["src", "include", "README.md", "LICENSES", "NOTICE"]
```

- A description must contain non-whitespace text.  Leave out control characters, bidirectional
  controls and line or paragraph separators.
- Give absolute HTTPS URLs with a host, without credentials or whitespace.  Cabin checks URL
  syntax and stores the normalized spelling in metadata, up to 2048 bytes per link.  Use only
  public links.  Never include tokens or private query parameters.
- Each keyword must start with an ASCII letter or digit and may contain up to 20 ASCII letters,
  digits, `-`, `_` or `+`, including the first character.  Order is preserved.
- `readme` and `license-file` name individual files relative to the directory containing this
  package's `cabin.toml`.  Use the exact case and portable forward-slash paths of [archive
  entries](package-format.md#include--exclude-policy).  Paths may span up to 256 UTF-8 bytes
  with at most 255 per component.  Absolute paths, backslashes, empty components, `.` and `..`
  are invalid.  Cabin neither discovers these files nor inherits them from a workspace.
  Packaging fails if a declared file is missing from the ZIP.  In a source package, use
  `include` to select the file or a containing directory if you restrict the file list.
  Select every other required notice separately.  The ZIP of a [recipe](#packageupstream)
  holds only `cabin.toml`, its build script and its patches, so a recipe cannot name a file
  from its upstream archive.

[`cabin metadata`](metadata-tree-explain.md) reports the declarations for local packages.
[Canonical package metadata](package-format.md#canonical-metadata) and the hosted
[catalog](remote-registry.md#the-catalog) use the same keys per version, with paths only for
file references.  Absent values and empty keyword lists are omitted.  These fields do not
affect version selection or compiler flags.  Editing `cabin.toml` changes the archive checksum
and [packaging revision](lockfile.md#packaging-revisions).

Cabin 0.18 rejects these seven keys, so a package that declares one needs a newer Cabin to build it.  Existing manifests need no changes.

### `license`

An optional
[SPDX license expression](https://spdx.github.io/spdx-spec/v3.0.1/annexes/spdx-license-expressions/)
describing the licensing of the package's contents.

```toml
[package]
name = "acme/coro"
version = "1.0.0"
license = "Apache-2.0 AND (GPL-3.0-or-later WITH GCC-exception-3.1)"
```

| Form | Meaning |
| --- | --- |
| `MIT` | One license from the [SPDX License List](https://spdx.org/licenses/).  Identifiers are matched case-sensitively. |
| `Apache-2.0+` | That version of the license or any later one.  GNU licenses have dedicated identifiers for this (`GPL-3.0-only`, `GPL-3.0-or-later`); prefer them to the deprecated `GPL-3.0+` spelling, which is still accepted. |
| `MIT OR Apache-2.0` | Either license, at the recipient's choice. |
| `MIT AND BSD-3-Clause` | Both licenses apply. |
| `GPL-3.0-or-later WITH GCC-exception-3.1` | A license modified by an exception from the [SPDX exceptions list](https://spdx.org/licenses/exceptions-index.html). |
| `LicenseRef-<id>`, `AdditionRef-<id>` | A license, or an exception after `WITH`, that is on neither SPDX list.  `<id>` consists of ASCII letters, digits, `-`, and `.`; either form may carry a `DocumentRef-<id>:` prefix. |

`WITH` binds tighter than `AND`, which binds tighter than `OR`; parentheses group explicitly.

Cabin validates the expression whenever it loads the manifest, against the SPDX lists bundled with
that Cabin release.  A malformed expression, or an identifier that is on neither list, fails the
load with a diagnostic that names the offending term.  Terms are separated by plain spaces; tabs,
line breaks, and other whitespace are rejected.  Identifiers the SPDX list has deprecated (such as
`GPL-2.0`) are still accepted, so a deprecation never invalidates a published package; prefer the
current identifiers.  An identifier added to the SPDX lists after a Cabin release is unknown to that
release, which rejects a manifest declaring it, a dependency's included, until Cabin is upgraded.
Cabin keeps the expression exactly as written and never normalizes it.

A package that is only built locally may omit the field.  A published package must declare it:
`cabin publish`, including `--dry-run`, refuses a manifest without one before any registry work,
and the hosted registry refuses an upload without one.  Index readers refuse a version entry
without one.

The field is a declaration, and Cabin treats it as metadata only:

- An omitted `license` means *unspecified*.  It does not mean the package is in the public domain
  or free of license terms, and Cabin never infers a value from source files or dependencies.
- The expression describes the licensing of what the package ships.  Cabin checks its syntax and
  identifiers, not its accuracy.  It never accepts, rejects, or prefers a package because of its
  license, and it does not evaluate license compatibility across a dependency graph.
- The declaration is its publisher's best effort, and nobody certifies it.  It does not guarantee
  that the expression is complete, that the package's terms suit a downstream product, or that the
  package may be redistributed; whoever uses or redistributes a package assesses its terms for
  themselves.
- Declaring a license does not satisfy the license's conditions.  License texts, copyright notices,
  and attribution files must still be distributed as their licenses require; the field does not
  replace them.

Tools can read the declaration without unpacking a source archive:

- `cabin metadata` reports it as `license` on each package in `packages` (the workspace's members
  and local-path dependencies).
- `cabin package` and `cabin publish --dry-run` write it to the canonical metadata document
  ([`package-format.md`](package-format.md#canonical-metadata)).
- A registry's package index carries it on each version entry, as `versions.<version>.license` in
  the package's index document ([`package-index.md`](package-index.md#package-file-shape)).  This
  is how to read the license of a registry dependency, on a file registry and on the hosted
  registry alike.

`cabin metadata` and `cabin package` omit the key for a package that declares no license.

Use [`license-file`](#catalog-fields) to point to additional terms, for example the text
for a `LicenseRef-` identifier.  Publication, including `cabin publish --dry-run`, still
requires the SPDX expression.  A single file reference says nothing about the completeness
of the package's license texts and notices.

### `[package.upstream]`

An optional machine-verifiable claim that the package's source tree came from a pinned upstream
archive.  The URL must be credential-free HTTPS and the archive format is declared explicitly,
never inferred from the URL.  Every [foundation port](foundation-ports.md) declares one, and
`cabin publish` accepts the table from a package of the `cabin-ports` scope alone.

```toml
[package.upstream]
url = "https://example.com/library-1.2.3.tar.gz"
checksum = "sha256:1f9d0a4b2c8e63b7f0d5a9c8e7b6a5d4c3b2a1f0e9d8c7b6a5f4e3d2c1b0a9f8"
format = "tar.gz"
strip-prefix = "library-1.2.3"
patches = ["patches/0001-fix-msvc-build.patch"]
empty-files = ["cabin/library_export.h"]

[[package.upstream.copy]]
from = "scripts/config.h.prebuilt"
to = "config.h"
```

The assembly pipeline is fixed and normative: extract the archive, strip the declared prefix,
apply the copy steps in declaration order (filling the templates of those with a `fill` table),
create the declared empty files, then apply the patches in declaration order.  Every step is a declarative, deterministic transformation - never
a script or build hook.

| Field | Type | Required | Description |
| --- | --- | --- | --- |
| `url` | string | yes | HTTPS URL of the pinned upstream archive, at most 2048 bytes.  Other schemes and URLs embedding credentials are rejected. |
| `checksum` | string | yes | Algorithm-prefixed checksum of the archive bytes.  The value is self-describing: exactly `sha256:` followed by 64 lowercase hexadecimal characters (sha256 is the only supported algorithm today). |
| `format` | string | yes | Archive container format: `"tar.gz"` or `"zip"`. |
| `strip-prefix` | string | no | Single directory component stripped from every archive entry as it is extracted; omit it when the archive root is the source root.  Must be a portable component the extractor could accept (no `/` or `\`, at most 254 bytes so a child entry fits the 256-byte path cap, none of the Windows-hostile shapes). |
| `patches` | array of strings | no | Unified-diff patch files applied to the assembled tree after every copy step, in declaration order.  Each entry is a plain portable forward-slash relative path naming a file *inside this package* (the patch ships in the published archive; `cabin package` refuses to stage a declaration whose file is absent).  At most 16 entries and at most 1 MiB per file; an entry must not duplicate, case- or normalization-collide with, or nest with a copy path, another patch, or the root `cabin.toml`.  A patch names each file at most once, each patched file is capped at 16 MiB, and the whole list may carry at most 1024 file entries and read or rewrite at most 128 MiB of the tree in total.  Application is byte-exact - fixed `-p1` strip, no fuzz, no offset search, no newline normalization, text diffs only (binary hunks are rejected) - and paths inside diff headers must resolve safely within the assembled tree.  A patch file must contain nothing but the diff itself (git's per-file preamble lines are accepted in their exact shape; commit-message text or any other surrounding content is rejected - use `git diff` output, not `git format-patch`): a patch file is placed in the rebuilt tree as it is, so its bytes must never be able to double as compilable source.  Note the key must appear before any `[[package.upstream.copy]]` table. |
| `empty-files` | array of strings | no | Files created with zero bytes in the assembled tree after every copy step, before the patches, with their parent directories: for a header the upstream sources include unconditionally, such as a build-system-generated `config.h` or export header, whose every value the manifest already supplies through `defines` or `interface-defines`.  Each entry is a plain portable forward-slash relative path; at most 16 entries; an entry must not duplicate, case- or normalization-collide with, or nest with another entry, a copy path, a patch, or the root `cabin.toml`.  Once the copy steps ran, each must be a path the tree holds under no spelling, below no regular file, and below no directory the tree spells differently (`gen/config.h` where the tree holds `Gen/`): an empty file never replaces or empties a file of the tree.  A patch may then edit it.  Note the key must appear before any `[[package.upstream.copy]]` table. |
| `[[package.upstream.copy]]` | array of tables | no | Declarative file placements applied to the extracted upstream tree, in declaration order: copy `from` to `to`.  Both are plain forward-slash relative paths with portable components (no absolute paths, no `.` / `..` components, no `\`), `from` and `to` must differ (including under case folding), steps' paths must not case-collide or nest one under another, at most 16 steps are accepted, and `strip-prefix` plus `/` plus `from` must fit the 256-byte archive entry-path cap.  Paths are matched against the tree by their exact spelling on every host: `from` names a file of the extracted tree, and `to` replaces a file of that spelling or is a path the tree holds under no spelling.  Static file-to-file copies only - never a build script or codegen hook.  A step with a `fill` table writes `from` to `to` as a [filled template](#filling-a-template). |

#### Filling a template

A copy step may carry a `fill` table.  `from` is then read as a template, as CMake's
`configure_file` reads one, and the filled result is written to `to`; `from` stays in the tree:

```toml
[[package.upstream.copy]]
from = "config.h.in"
to = "config.h"
fill = { VERSION = "1.2.3", HAVE_UNISTD_H = true, HAVE_WINDOWS_H = false }
```

Keys are C identifiers (`[A-Za-z_][A-Za-z0-9_]*`) of at most 64 bytes, values are booleans or
strings of at most 128 bytes without NUL, and a step takes 1 to 64 keys.  `cabin publish` also
holds the package's whole metadata document, these tables included, to
[256 KiB](remote-registry.md#publish).  The template has three
forms, filled to CMake's output bytes:

| Template | Value | Result |
| --- | --- | --- |
| `#cmakedefine NAME rest` | `true` or a string | `#define NAME rest`, its placeholders filled |
| `#cmakedefine NAME rest` | `false` | `/* #undef NAME */` in place of the whole line |
| `#cmakedefine01 NAME` | `true` / `false` | `#define NAME 1` / `#define NAME 0` |
| `@NAME@` or `${NAME}` elsewhere | a string | the string, verbatim and not scanned again |

As in CMake, a directive is found anywhere on its line and keeps the blanks after its `#`
(`#  cmakedefine` becomes `#  define`), and a `#cmakedefine` set to `false` drops the
placeholders on its line: they need no key, and a key that only they use is unused.  Unlike
CMake, every other byte is copied as it is, line terminators (`\n` or `\r\n`) and a missing final
newline included, and a string never counts as false: a boolean turns a definition on or off.

The table and the template must agree.  A placeholder that names no key (`@lib.so@` too, whose
name no key can spell), a key that nothing uses, and a value of the wrong type (a boolean at
`@NAME@`, a string at `#cmakedefine01`) each fail the rebuild with an error that names it, so a
placeholder an upstream release adds, or a key it stops using, cannot slip through.  Text that
forms none of the three - an e-mail address, Doxygen's `@brief`, `$ENV{X}`, a nested `${A${B}}` -
is copied as it is.  A template and its filled result are each capped at 16 MiB.

Not supported, so still a patch: Meson's `#mesondefine`, autoheader `#undef` templates, CMake's
`@ONLY` and its truthiness of strings, default values, values that depend on the platform or the
compiler, generator expressions, and filling a file in place.

A package that declares the table is packaged as a [recipe](artifacts.md#recipes): its archive
holds the manifest, the declared patches and the root build script, and fetching it downloads the
pinned archive and rebuilds the source tree from it.  The declaration rides through the package's
canonical metadata and registry index entries
([`package-format.md`](package-format.md)), and the hosted registry's external verifier downloads
the pinned archive and rebuilds the tree the same way
([`remote-registry.md`](remote-registry.md#the-verifiers-checks)).  The hosted registry admits
the table only from the `cabin-ports` scope, and fetching refuses a source archive whose manifest
declares it, such as a revision an earlier Cabin published with its whole source tree.  The pinned
archive must be at most 256 MiB: the verification pipeline downloads it under that cap, and a
larger archive cannot be verified - its revisions stay pending until the fourteen-day limit of the
[verification lifecycle](remote-registry.md#verification-lifecycle) rejects them.

## `[target.<name>]`

The table key (`<name>`) is the target name.  Target names must be non-empty, must not contain
whitespace, must consist only of ASCII letters, digits, `_`, `-`, and `.`, must not start with `.`
or `-`, must not be `.` or `..`, and must be unique within the manifest.  This grammar is separate
from, and looser than, the package-name grammar.  A target name also names the target's output files
and object directory, so on every platform it must not:

- end with `.`, which Windows drops, so `tool.` would write `tool`'s files;
- have a Windows device name before its first `.` - `CON`, `PRN`, `AUX`, `NUL`, `COM1` to `COM9`, or
  `LPT1` to `LPT9`, in any letter case (`nul`, `Con.txt`); `COM0` and `LPT0` are not device names;
- differ from another target name in the manifest only in letter case: a case-insensitive filesystem
  (the Windows and macOS default) would give `Tool` and `tool` the same files.

Mixed-case names and internal dots are fine (`MyTool`, `tool.v2`).  Before writing any output, a
build also refuses two outputs that would land on one path, or one output's file where another needs
a directory: an executable named `libfoo.a` beside a library `foo` (GCC/Clang names the archive
`libfoo.a`), an executable named `obj` (the object directory), or one source listed twice.  Paths
one letter case apart count as one where the build directory's filesystem ignores letter case, as
Windows' and macOS's do by default, and stay apart where it does not, as on Linux or a
case-sensitive macOS volume, so C `foo.c` and C++ `foo.C` both build there.  Cabin tells by looking
up an entry of the profile's output directory under its name with letter case swapped, or, before
that directory exists, an entry of its nearest existing parent, whose setting a new directory
inherits (Linux casefold and Windows per-directory case sensitivity included); the build directory
holds Cabin's lock file by then.  A directory holding nothing to look up, a failed lookup, or an
entry whose swapped name is a second entry counts as ignoring letter case.  The answer covers the
whole output tree: a directory in it given another setting by hand, or a symlink in it to another
volume, is not looked up on its own.

| Field | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `type` | string | yes | - | Target kind.  One of `library`, `shared-library`, `plugin`, `header-only`, `executable`, `test`, `example`.  Each kind describes artifact role only; a target may freely mix `.c` and C++ sources.  See [Targets](targets.md). |
| `sources` | array of strings | no | `[]` | Source files, relative to the manifest directory (no `..`). |
| `include-dirs` | array of strings | no | `[]` | Additional include directories, relative to the manifest directory (no `..`, no absolute paths, no control characters).  A dependency's entries reach its consumers' compile lines, so they may never point outside the declaring package. |
| `defines` | array of strings | no | `[]` | Preprocessor definitions for this target's own compiles, e.g. `"FOO=1"`, without control characters; never reach consumers.  Rejected on `header-only`, which compiles nothing. |
| `interface-defines` | array of strings | no | `[]` | Preprocessor definitions for consumers' compiles, not this target's own: `NAME` or `NAME=value`, `NAME` a C identifier, no control characters, each `NAME` once per list; `library` / `shared-library` / `header-only` only.  List a macro in both fields when the target's own sources need it too.  See [Edge visibility](#edge-visibility); per-platform entries go in [`[target.'cfg(...)'.interface-defines]`](targets.md#platform-conditional-interface-defines). |
| `deps` | array of strings or tables | no | `[]` | Target dependencies.  A string entry declares a private edge; the table form adds per-edge visibility: `{ name = "foo", public = true }`.  See [Target dependencies](#target-dependencies). |
| `required-features` | array of strings | no | `[]` | Package features (declared in this package's `[features]` table) that must all be enabled for this target to be built or used.  Unknown names are rejected at manifest load.  See [Feature-gated targets](features.md#feature-gated-targets). |
| `c-standard` | string | no | package value | Per-target C implementation standard override.  See [Language standards](language-standards.md). |
| `cxx-standard` | string | no | package value | Per-target C++ implementation standard override. |
| `interface-c-standard` | string or `{ min, max }` table | no | effective `c-standard` | C interface requirement: a string minimum, a bounded `{ min, max }` range, or `"none"`; `library` / `shared-library` / `header-only` only.  A `header-only` target must have at least one interface standard (either language, target or package level). |
| `interface-cxx-standard` | string or `{ min, max }` table | no | effective `cxx-standard` | C++ interface requirement; same forms as the C field; `library` / `shared-library` / `header-only` only. |
| `gnu-extensions` | boolean or `"if-available"` | no | package value, else `false` | Per-target GNU-extensions dialect override. |
| `links` | string | no | - | Native-library identity this target claims, e.g. `"z"` for a target embodying zlib; `library` / `shared-library` only.  See [`links`](#links). |
| `instruction-sets` | table | no | `{}` | x86 instruction sets one of this target's C or C++ sources may use beyond the platform baseline, keyed by its path: `{ "src/sum_avx2.c" = ["avx2"] }`.  See [Per-source instruction sets](targets.md#per-source-instruction-sets). |
| `fp-contract` | string | no | the compiler's | `"off"`, the only value: this target's own C and C++ compiles are told not to contract floating-point operations (no FMA from `a * b + c`); never reaches consumers.  Rejected on `header-only`, which compiles nothing.  See [Floating-point contraction](targets.md#floating-point-contraction). |
| `float-store` | boolean | no | `false` | `true` has GCC, when the target `arch` is `x86`, keep this target's own floating-point variables in memory (`-ffloat-store`), free of x87 excess precision; other compilers and architectures get no flag.  Never reaches consumers.  `true` is rejected on `header-only`, which compiles nothing.  See [Excess precision](targets.md#excess-precision). |
| `strict-aliasing` | boolean | no | `true` | `false` compiles this target's own C, C++, Objective-C and Objective-C++ sources without the assumption that pointers of unrelated types never address the same object (`-fno-strict-aliasing` with GCC and Clang).  Never reaches consumers.  `false` is rejected on `header-only`, which compiles nothing.  See [Strict aliasing](targets.md#strict-aliasing). |
| `wrapv` | boolean | no | `false` | `true` makes signed integers wrap around when they overflow in this target's own C and Objective-C sources (`-fwrapv` with GCC and Clang).  Never reaches consumers.  `true` is rejected on a target that compiles C++ or Objective-C++ sources and on `header-only`, which compiles nothing.  See [Signed overflow](targets.md#signed-overflow). |
| `objc-arc` | boolean | no | `false` | `true` compiles this target's own Objective-C and Objective-C++ sources with automatic reference counting (`-fobjc-arc`), which GCC does not support.  Never reaches consumers.  `true` is rejected on `header-only`, which compiles nothing.  See [C/C++ source languages](targets.md#cc-source-languages). |
| `header-units` | table | no | `{}` | The [C++ header units](targets.md#header-units) a source or another header imports. |
| `c-pch` | string | no | none | A header inside the package that this target's C sources compile after, precompiled; no control characters in its path.  Not on a `header-only` target.  See [Precompiled headers](targets.md#precompiled-headers). |
| `cxx-pch` | string | no | none | The same for this target's C++ sources. |
| `pch-exclude` | array of strings | no | `[]` | Sources, as `sources` or a conditional list names them, that compile without the precompiled header. |
| `import-std` | boolean | no | `false` | Build the [standard library modules](targets.md#importing-the-standard-library) `std` and `std.compat` for this target's C++20 or later sources, even when the only source is `main.cc`. A `header-only` target cannot enable it. |

`include-dirs` of a `library`, `shared-library` or `header-only` target apply to its own compiles and, with its
`interface-defines`, to every target that depends on it - transitively only along public edges
([Edge visibility](#edge-visibility)).

### `links`

`links = "<identity>"` declares that the target embodies the named native library.  The claim is an
explicit opt-in and is never derived from the target name: target names are artifact stems, while a
`links` value names the native identity, and the two can legitimately differ (a target `ssl` may
link `"openssl"`).  Identities are non-empty, case-sensitive strings of ASCII letters, digits, `.`,
`_`, `+`, and `-`.

Cabin checks the program and its [build tools](dependency-kinds.md#build-dependencies) separately.
Two distinct packages in the same context cannot claim the same identity.  Even private dependencies
can cause duplicate symbols at link time.  The diagnostic names the shared identity and the
claimants in that check (package, version, target).  Keep one claimant per context.  If the
dependencies are optional, enable only one at a time.

Platform conditions do not separate claimants within a context, because resolution covers every
platform.  A target whose `required-features` are disabled still claims its identity.  A package
reachable only through disabled optional dependencies makes no claims.

Cabin checks locally loaded packages with each context's own feature selection.  For example, a
feature requested directly on a local `[patch]` fork by a build tool can stay in the build context.

The version resolver combines the feature requests it receives from both contexts.  A request
through a registry package can therefore affect a fork and its path dependencies too.  When the
resolver enables an optional normal dependency, its claims count in each context where the
resolver reaches the parent package.  Build dependencies belong to the build context.  The
building commands check the final loaded graph again.

`links` is uniqueness enforcement only.  There is no metadata passing between packages and no
build-hook integration, and only `library` and `shared-library` targets may claim (header-only targets emit no linkable
artifact, so two wrappers of one library must not conflict).

## `[dependencies]`

```toml
[dependencies]
# Local path dependency
greet = { path = "../greet" }

# Versioned dependency, string form
fmt = ">=10.0.0 <11.0.0"

# Scoped registry dependency: `/` is not a bare-key character,
# so the key must be quoted
"fmtlib/fmt" = ">=10.0.0 <11.0.0"

# Versioned dependency, table form
spdlog = { version = "^1.13.0" }

# Foundation port - an ordinary scoped registry package
"cabin-ports/zlib" = "=1.4.0"
```

Each entry declares a package-level dependency.  The dependency value is either:

- a **string** - interpreted as a SemVer requirement;
- a **table** - must specify exactly one source: `path`, `version`, or `workspace = true`.  The
  source may be combined with `features`, `default-features`, `optional`,
  `ignore-interface-standard`, or, on build dependencies, `targets` (see
  [Dependency kinds](dependency-kinds.md#build-dependencies)), subject to per-source rules below.  Unknown keys are rejected by
  the manifest parser.

[Foundation ports](foundation-ports.md) have no dependency form of their own: they are published
registry packages, named like any other (`"cabin-ports/zlib" = "=1.4.0"`).

The dependency *key* (`greet`, `fmt`, `spdlog` above) must equal the depended-on package's
`[package].name` (path deps) or the registry package name (version deps), and follows the
package-name grammar. Path dependencies can use bare names. For publication, use a scoped
`<scope>/<name>` key for every registry dependency in `[dependencies]`, `[dev-dependencies]`
and `[build-dependencies]`. Both `cabin publish` (including `--dry-run`) and the hosted
registry reject bare keys in all three tables.

### `ignore-interface-standard`

`ignore-interface-standard = true` exempts exactly this dependency edge from the
post-resolution standard-compatibility check (see
[`language-standards.md`](language-standards.md#post-resolution-compatibility-errors)).
The check still evaluates the edge and prints a downgraded note that the edge is unchecked, so the
override cannot silently rot.  An override declared in a registry dependency's own manifest
belongs to that dependency's maintainers, so its note prints only at verbose output (`-v`,
`CABIN_TERM_VERBOSE`, or `[term] verbose`); an override in the root package, a workspace member,
or a path or `[patch]` package always prints it.  The exemption covers this check only: the always-on build-time
interface enforcement is unaffected, so it can unblock the interface-`"none"` and cross-language
violation classes but not interface-range violations - below the declared minimum or above the
declared maximum - which that enforcement independently rejects.  The field is deliberately per-edge: there is no package-wide or global variant.  It is accepted on every package-sourced
form (path, version, workspace) in `[dependencies]` and `[dev-dependencies]`.

### Version requirement syntax

Cabin uses the [`semver` crate](https://crates.io/crates/semver) for parsing, with one extra
convenience: comparators may be separated by whitespace as well as by commas.  Recognized forms:

- exact / compatible: `=1.2.3`, `1.2.3` (treated as `^1.2.3` per cargo's convention)
- comparisons: `>1.2.3`, `>=1.2.3`, `<1.2.3`, `<=1.2.3`
- combined: `>=1.2.3 <2.0.0` or `>=1.2.3, <2.0.0`
- caret: `^1.2.3`, `^0.2.3`, `^0.0.3`
- tilde: `~1.2.3` (releases from `1.2.3` to below `1.3.0`), `~1.2`, `~1`
- wildcard: `*`, `1.*`, `1.2.*`
- pre-release: a tag on any full version, such as `>=1.0.0-rc.1`; see
  [Pre-release versions](lockfile.md#pre-release-versions)

A partial version alone is a caret requirement too: `1.2` is `^1.2`, any release from `1.2.0` to below
`2.0.0`.  After `=` or a comparison it stands for every `1.2.x`: `=1.2` is `1.2.*`, and among releases
`>1.2` starts at `1.3.0`, and `<=1.2` ends before it.  Build metadata is accepted only on a full version,
and ignored: `=1.2.3+build` is `=1.2.3`.  npm-style `||` is an error.

## `[features]`

Public, additive, named-boolean capabilities.  The reserved `default` key holds the list of features
Cabin enables when `--no-default-features` is not passed.

```toml
[features]
default = ["simd"]
simd = []
ssl = []
full = ["simd", "ssl"]
```

Rules:

- feature names must be non-empty ASCII letters / digits / `_` / `-`; `/`, `.`, `:`, and whitespace
  are rejected;
- a feature value is a list of feature names (possibly empty); every referenced name must be a
  declared feature in the same package;
- cycles are rejected;
- declaring a normal feature called `default` is rejected.

Feature entries may also use `dep:foo` to enable an optional package dependency, or
`dependency/feature` to request a feature on a dependency package.  See [`features.md`](features.md)
for the full resolver semantics.

## `[workspace]`

```toml
[workspace]
members = ["packages/*", "tools/hello"]
```

A `cabin.toml` with a `[workspace]` table is a workspace root.  Member patterns may be:

- exact relative paths (`tools/hello`); the directory must contain a `cabin.toml`;
- globs (`packages/*`); every matching directory that contains a `cabin.toml` becomes a member.  See
  [Workspaces](workspaces.md#rules) for the syntax.

The workspace table accepts these additional fields, all optional:

- `exclude` - paths or globs removed from the member set even when matched by
  `members`;
- `default-members` - paths or globs for the subset of members commands operate on when no
  package-selection flags are passed at the workspace root;
- `[workspace.dependencies]` - shared version requirements, local paths, and features that a member's
  `[dependencies]`, `[dev-dependencies]`, and `[build-dependencies]` entries reference with `dep = {
  workspace = true }`;
- `[workspace.package]` - [package fields](workspaces.md#workspace-package-fields) such as `version`
  and `license` that member packages opt into per field with `version = { workspace = true }`;
- `c-standard` - shared C implementation-standard default (literal value only) that member packages
  opt into per field with `c-standard = { workspace = true }`;
- `cxx-standard` - shared C++ implementation-standard default (same opt-in form);
- `interface-c-standard` - shared C interface-requirement default (same opt-in form);
- `interface-cxx-standard` - shared C++ interface-requirement default (same opt-in form).  See
  [Language standards](language-standards.md).

See [`workspaces.md`](workspaces.md) for member expansion, selection flags, and inheritance
semantics.

## `[standard-header-shadowing]`

```toml
[standard-header-shadowing]
allow = ["acme/polyfill"]
```

A build refuses a registry package with a file directly in one of its `include-dirs`, or in an
include directory its [build script](build-scripts.md) reports, that a C or C++ standard library
header include would open - its name matches the header's ignoring letter
case, or the host file system resolves the header's name to it - because every compile that
depends on the package would open that file instead of the standard header.  Implementation-internal
headers (`__config`, `bits/*`, `sys/cdefs.h`, ...) are not checked: this guards against accidental
collisions such as an upstream `VERSION` file, not against a malicious dependency (see
[Standard header shadowing](toolchains.md#standard-header-shadowing)).  `allow` lists the registry
packages exempt from that refusal, for a package meant to provide standard headers, such as a
polyfill.  The table is read only from the workspace root manifest and ignored in member,
path-dependency, and registry manifests, so a dependency cannot exempt itself.

## Target dependencies

Inside a target's `deps` array, each entry is a reference string or a table wrapping one:

- `"name"` - a same-package target.  When no local target matches and `name` is a declared package
  dependency, the entry resolves to *that dependency's sole `library`, `shared-library` or `header-only` target*,
  whatever it is named - `"zlib"` links `zlib:z` when `z` is the only library target `zlib`
  declares, and a scoped `"fmtlib/fmt"` resolves the same way.  Non-library targets (such as
  executables) are never candidates.  Of several library or header-only targets, the bare name means
  the only one without [`required-features`](features.md#feature-gated-targets), whichever features
  are enabled.  When several, or none, of them are without it, the bare name is ambiguous - a hard
  error listing the qualified candidates - and a dependency that declares no library has nothing a
  bare name could link; both cases require the explicit `package:target` spelling.  A package can
  therefore change what its bare name means, or make it ambiguous, by adding or removing a library
  or by changing which of its libraries have `required-features`.  Adding a library that has them
  is safe while exactly one library is without them.
- `"package:target"` - qualified reference.  The `package` part must be either the current package
  or a declared package dependency; the `target` part must exist in that package.  This is the
  only spelling for a non-library dependency target and for a library the bare name does not mean.
- `{ name = "<reference>", public = <bool> }` - table form.  `name` takes either reference
  spelling above; `public` (default `false`) declares the edge's visibility.  A string entry is
  exactly equivalent to `{ name = "<reference>", public = false }`.

An entry that names an `optional = true` dependency does not enable it; see
[Targets that use an optional dependency](features.md#targets-that-use-an-optional-dependency).

### Edge visibility

Every dependency edge is **private** unless the entry declares `public = true`:

```toml
[target.net]
type = "library"
sources = ["src/net.cc"]
deps = [
    "util",                            # private edge
    { name = "fmt", public = true },   # public edge, bare dependency package
    { name = "foo:opt", public = true } # public edge, qualified reference
]
```

Rule of thumb: **an edge is public iff the target's public headers include headers of that
dependency.**  If only the target's `.c` / `.cc` files include the dependency's headers, the edge
is private.  Visibility applies to the resolved edge - the bare-name shorthand resolves first, so
`{ name = "fmt", public = true }` declares a public edge to the library target of the `fmt` package
that the bare name means.

Visibility decides which compiles see a dependency's consumer interface - its `include-dirs`,
`interface-defines`, and interface standards ([Language standards](language-standards.md)):

- a **private** edge applies it to the depending target's own compiles only;
- a **public** edge applies it there too and re-exports it to that target's consumers, and theirs,
  as long as the chain of edges stays public.

In a target with both C and C++ sources, a library that is not for one of the languages (its
interface standard for it is `"none"`, or it is a C++ library that declares no C interface) is
visible to the sources in the other language only
([details](language-standards.md#post-resolution-compatibility-errors)).  This lets C++ sources use a
C++ library while a C or Objective-C source beside them compiles without its `include-dirs` and
`interface-defines`. [Assembly sources](targets.md#assembly-sources) see every dependency, as does
every source over an edge with [`ignore-interface-standard`](#ignore-interface-standard).

So with `app -> net -> util` above, `app` compiles against `net`'s interface but not `util`'s,
while `fmt`'s reaches `app` through the public edge.  Linking ignores visibility: every library in
the dependency closure joins the final link of each executable that depends on it, private edges
included, in dependency order (dependents first).  A
[shared library](targets.md#what-gets-linked) is one exception: what depends on one does not link
the shared library's private dependencies again.  A [plugin](targets.md#plugins) is the other: no
link takes it, nor a library reached only through it.

Two dependencies whose `interface-defines` reach one compile with different values for the same
macro fail the build, naming both dependency paths; agreeing values (`FOO` and `FOO=1`) count once.
Cabin does not compare the macros among
[the flags pkg-config answers](system-dependencies.md#what-cabin-asks-pkg-config).  A target's own
`defines` and its package's `[profile]` `defines` override an incoming interface definition of the
same macro.

A consumer that includes a header reachable only through another target's private edge (as
`app` reaches `util` above) misses it - or, worse, silently finds a system copy of it while
linking the dependency's archive.  The fix depends on who
includes the header:
when the consumer's own sources do, it declares that dependency itself; when a library's public
headers do, the library marks its edge public.  A registry library needs a corrected release (or
packaging revision) for the latter.  No linter flags under-declaration yet.

Declaring a package under `[dependencies]` only makes it *available*; nothing links until a target
names one of its targets in `deps`.  [Features](features.md) never add `deps` entries either - a
consumer that wants a [feature-gated target](features.md#feature-gated-targets) both enables the
feature and lists the target explicitly.

Versioned dependencies resolve through the configured local or sparse HTTP index and are
materialized through the artifact cache when a buildable graph needs them.  Resolved versioned
dependencies are recorded in `cabin.lock` next to the manifest - see
[`docs/lockfile.md`](lockfile.md).

## Validation

The parser and downstream tools reject manifests when:

- `cabin.toml` is larger than 1 MiB (1048576 bytes), either as written or as `cabin package`
  rewrites it for the archive (`cabin::manifest::too_large`)
- the `[target.'cfg(...)']` tables repeat more than 1048576 bytes of condition text, counting each
  table's condition (as Cabin prints it) once for every dependency, `sources` or
  `interface-defines` target, profile, and `toolchain` table under it
  (`cabin::manifest::conditions_too_large`)
- the manifest contains neither `[package]` nor `[workspace]`
- `[package].name` / `[package].version` is missing or invalid
- a package name or dependency key is outside the package-name grammar (the diagnostic suggests the
  lowercase spelling when that alone would make it valid)
- a name is empty or contains whitespace
- a target's `type` is unknown
- the same target name appears twice
- a `links` value is empty or contains a character outside ASCII letters, digits, `.`, `_`, `+`,
  and `-`
- a `links` key appears on a target other than `library` or `shared-library`
- two targets of one package claim the same `links` value
- `[package].license` is not a valid SPDX license expression (see [`license`](#license))
- the same dependency key appears twice in one dependency kind, counting that kind's
  `[target.'cfg(...)']` tables
- a dependency entry has neither `path`, `version`, nor `workspace`
- a dependency entry combines mutually exclusive source forms
- a dependency entry sets `system`, which Cabin
  [no longer reads](system-dependencies.md#the-removed-system-key)
- a versioned dependency requirement is not parseable
- a referenced local manifest does not exist
- a dependency key does not match the referenced package's name
- two loaded packages share a `[package].name`
- the package or target dependency graph contains a cycle
- a `[package.upstream]` table has a non-HTTPS or credential-bearing `url`, a `checksum` that is
  not `sha256:` followed by 64 lowercase hexadecimal characters, a `format` other than `"tar.gz"`
  / `"zip"`, a `strip-prefix`
  that is not a single relative path component, more than 16 copy steps, or a copy step whose
  `from` / `to` is not a plain portable forward-slash relative path or names the same file twice
- a copy step's `fill` table is empty or has more than 64 keys, a key that is not a C identifier
  of at most 64 bytes, or a value that is not a boolean or a string of at most 128 bytes without
  NUL
- a `[package.upstream]` `patches` list has more than 16 entries, an entry that is not a plain
  portable forward-slash relative path, or an entry that duplicates, case-collides with, or nests
  with a copy path, another patch, or the root `cabin.toml`
- a `[package.upstream]` `empty-files` list has more than 16 entries, an entry that is not a
  plain portable forward-slash relative path, or an entry that duplicates, case-collides with, or
  nests with another entry, a copy path, a patch, or the root `cabin.toml`

## Example - direct version dependency

```toml
[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"
```

Resolving versioned dependencies uses `--index-path` / `--index-url`, the `[registry]` config
setting, or - when none of those apply - Cabin's default hosted registry
([`remote-registry.md`](remote-registry.md#the-default-registry)).

## Example - local path dependency

```toml
# app/cabin.toml
[package]
name = "app"
version = "0.1.0"

[dependencies]
greet = { path = "../greet" }
```

`cabin build` works; no resolver involvement is needed.

`cabin add --path <dir>` writes such an entry.  It reads `<dir>` from the current directory, like any
other path argument, and stores it relative to the manifest it edits: at the root of a workspace that
holds both packages, `cabin add -p app --path greet` writes the line shown here.

## Example - mixed

```toml
[package]
name = "app"
version = "0.1.0"

[dependencies]
greet = { path = "../greet" }
fmt = ">=10.0.0 <11.0.0"
```

`cabin metadata` reports both.  `cabin resolve --index-path index` resolves `fmt`; `cabin build
--index-path index` fetches and builds the resolved dependency when its archive metadata is present.

## Example - workspace

```toml
# Workspace root cabin.toml
[workspace]
members = ["packages/*"]
```

```toml
# packages/app/cabin.toml
[package]
name = "app"
version = "0.1.0"

[dependencies]
greet = { path = "../greet" }
```
