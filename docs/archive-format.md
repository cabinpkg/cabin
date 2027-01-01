# Strict Zip Archive Profile

Cabin's package archives are zip files in one strict profile.  This page is its normative
specification: what an archive producer must write, what a verifying registry checks, and what
each rejection reason means.  `cabin package` writes archives in this profile
([Package archive and canonical metadata](package-format.md)).  A verifying registry, the hosted
one included, rejects an archive that breaks a rule of the profile rather than tolerating it,
at upload or later with one of the [reason codes](#reason-codes)
([When the rules are checked](#when-the-rules-are-checked)); only the reproducibility pins under
[Determinism](#determinism) are the producer's alone.  Cabin's extractor is more lenient and applies its own checks
([Server checks versus client extraction](remote-registry.md#server-checks-versus-client-extraction)).

The format is zip, not tar.gz, because a zip's central directory lets a reader find one file and
read only its bytes.  A registry stores each archive exactly as published, and a source viewer
can show one file with ranged reads instead of downloading and unpacking the whole archive.  The
index entry declares the archive's `source.format` as `"zip"`
([Local JSON package index](package-index.md)).

The profile is narrow so that a checker never has to guess how a reader will interpret the
container.  The end-of-central-directory record (EOCD) sits at a fixed offset, the records tile
the file contiguously, and every construction a hostile archive could use to show different
readers different contents - data descriptors, extra fields, zip64, comments, a local header that
disagrees with its central header - is banned.  A registry can therefore refuse a non-zip upload
by reading a few fixed offsets, and a verifier that parses the container by hand finds exactly
the entries any other conforming zip reader finds.

## Container

The file is exactly three regions, in order and adjacent:

```
[local file records] [central directory] [EOCD (22 bytes)]
```

- The file begins with the local file header signature `PK\x03\x04` (its first entry's local
  header) and is at least 22 bytes.
- The EOCD signature `PK\x05\x06` sits at exactly `len - 22`: the EOCD comment
  length is `0`, so the record is the file's last 22 bytes and is found by a
  fixed-offset read, never a backward scan.
- The EOCD's disk-number and starting-disk fields are `0` (single disk), its
  "entries on this disk" count equals its "total entries" count, and every
  central-directory record's starting-disk field is `0`.
- No zip64: no count, size, or offset field in the EOCD or a central-directory record may hold
  the `0xFFFF` / `0xFFFFFFFF` zip64 sentinel - `unsupported_zip_feature (zip64)`.  A zip64 EOCD
  record or locator breaks the layout, and the four bytes at `len - 42`, where some readers look
  for a locator whatever the EOCD says, must not be its signature `PK\x06\x07` even as part of the
  last central-directory record - `archive_invalid`.
- `cd_offset + cd_size + 22 == len` (the central directory abuts the EOCD, and
  the local records abut the central directory - see [Layout](#layout)).

A violation of the other container rules is `archive_invalid`.

## Entry names

Entry names are the archive's only path surface. A name is UTF-8 bytes with
`/` separators, stored verbatim (raw bytes) in the local and central headers.
Names are compared as **code points**, except by the `case_conflict` rule under
[Collisions](#collisions), which ignores letter case and Unicode normalization
form.

A name is rejected when it:

- is absolute: it begins with `/`, or with a drive letter and `:` (`C:`) -
  `absolute_path`;
- contains a `..` component - `path_traversal`;
- is empty, is not valid UTF-8, contains a `\`, or has an empty or `.`
  component - `invalid_path`;
- ends in `/` (a directory marker; this profile carries files only) -
  `invalid_path`;
- exceeds the path-length limit (see [Size limits](#size-limits)) - `path_too_long`.

The remaining name rules are the **portability set**: names that one platform's filesystem
would alias to a different file, route to a device, or refuse to create, and names a tool
treats as its own.  `cabin package`
refuses to pack such a name (a `.git` or `git~1` entry it leaves out instead), a verifier rejects
it, and Cabin's extractor refuses to extract it, all under the same rules.  A name is `invalid_path` when any component:

- contains a `:` (drive or NTFS alternate-data-stream separator);
- contains a control character (`U+0000`-`U+001F`, NUL included, or `U+007F`)
  or one of the Win32-forbidden characters `< > " | ? *`;
- ends in a `.` or a space, or begins with a space (Windows silently strips
  trailing dots and spaces);
- is a reserved Windows device name - `CON`, `PRN`, `AUX`, `NUL`, `COM1`-`COM9`,
  `LPT1`-`LPT9`, the superscript forms `COM¹`-`COM³` and `LPT¹`-`LPT³`, and the
  console names `CONIN$` and `CONOUT$` - matched case-insensitively against the
  text before the first `.`, less trailing spaces, so with or without an extension;
- contains a code point that HFS+ ignores when it compares names (`U+200C`-`U+200F`,
  `U+202A`-`U+202E`, `U+206A`-`U+206F`, `U+FEFF`);
- is `.git`, or its short name `git~1`, in any ASCII letter case (`.gitignore`, `.github`,
  and `.gitmodules` are allowed);
- has a last extension that, spaces and non-ASCII characters aside, starts with `gch` in any ASCII letter case, the name
  of a precompiled header (`a.h.gch`, and `a.h.gchx` or `a.h.g ch` through their short name;
  `a.gch.h` is allowed);
- has the form of a generated 8.3 short name, which FAT and NTFS volumes may give a file as a
  second name: at most eight characters before the first `.`, ending in `~` and digits, then
  optionally a `.` and at most three more characters (`cabin~1.tom`).

`\` is rejected in the first list rather than here because it also changes traversal
semantics.

### Collisions

- Two entries with byte-identical names - `duplicate_path`.
- Two names that are equal after canonical decomposition (NFD), **case folding** -
  Unicode default lowercasing, uppercasing and lowercasing again (the
  locale-independent full mappings the Unicode Character Database defines via
  `toLowercase` and `toUppercase`; not any single language's casing, and not
  `toCasefold`), which also equates `ſ` with `s`, `ß` with `ss`, `ς` with `σ`
  and dotless `ı` with `i` - and NFC normalization - `case_conflict`.
  The rule is lexical: it refuses the names a
  case-insensitive or normalization-insensitive filesystem commonly gives one
  file, and is not a model of any one filesystem's aliasing.
- A regular file used as another entry's parent directory (`src` alongside
  `src/main.cc`): no extractor can materialize both. Exact-name form -
  `path_conflict`; case-folded form (`a` vs `A/b`) - `case_conflict`.

## Entry types

The profile carries **regular files only**; directories are implied by the
paths of the files under them and are never stored as entries.

The file type is the `S_IFMT` field of the Unix mode in the external attributes, read whatever
the version-made-by system byte says, so the result does not depend on the producer's platform:

- any present non-regular type (`S_IFLNK`, `S_IFDIR`, `S_IFCHR`, ...) -
  `forbidden_entry_type`;
- the DOS directory attribute (`0x10`) set - `forbidden_entry_type`;
- a name ending in `/` - `invalid_path` (a directory marker, caught as a name
  rule above).

An absent or zero mode is a regular file. Permission bits are ignored: an
extractor does not honor stored modes (see [Determinism](#determinism)).

## Encoding

- **Methods**: each entry is stored (`0`) or deflated (`8`); no other
  compression method - `unsupported_zip_feature`.
- **General-purpose flags**: every GP bit is `0` except bit 11 (UTF-8/EFS),
  which MUST be set **iff** the name contains non-ASCII bytes and MUST be clear
  otherwise. A non-ASCII name with bit 11 clear would be CP437-decoded by
  common readers, so the bit is required for such names and forbidden for
  ASCII ones. Any other GP bit set - `unsupported_zip_feature`.
- **No data descriptors**: GP bit 3 is `0`, so each entry's compressed size,
  uncompressed size, and CRC-32 live in its local header, not in a trailing
  descriptor - `unsupported_zip_feature` on bit 3.
- **No extra fields**: the extra-field length is `0` in both the local and the
  central header. This structurally forecloses the zip64 extra field (`0x0001`)
  and the Info-ZIP Unicode Path extra field (`0x7075`), which carries a second name a reader may
  prefer over the header's - `unsupported_zip_feature`.
- **No comments**: no per-entry comment (central comment length `0`) -
  `unsupported_zip_feature`.  An EOCD comment moves the EOCD off its fixed offset, so it is
  `archive_invalid` (see [Container](#container)).
- **Local and central headers agree**: each local header repeats its central-directory record's
  raw name bytes, method, general-purpose flags, CRC-32, compressed size, and uncompressed size
  exactly - `header_mismatch`.
- **Decompression integrity**: a stored entry has `csize == usize`; a deflated
  entry must decompress to a clean stream end that consumes exactly its `csize`
  compressed bytes and yields exactly its `usize` uncompressed bytes (an early
  stream end, truncation, or trailing garbage inside the compressed span is
  `header_mismatch`), and its declared CRC-32 must equal the CRC of the bytes
  produced.

## Layout

The three regions tile the file with no gaps, overlaps, or unlisted bytes.
With no extra fields and no data descriptors, each local record occupies
exactly `30 + name_len + csize` bytes (a 30-byte local file header, the name,
the compressed data). Checkable form:

- the EOCD is at `len - 22` with comment length `0`;
- `cd_offset + cd_size + 22 == len`;
- walking the local records in **central-directory order**, the first starts at
  offset `0`, each `next == this + 30 + name_len + csize`, and the last ends at
  `cd_offset`.

Anything else - a record the central directory does not list, a gap or overlap
between records, bytes prepended before the first record or appended after the
EOCD - fails the tiling and is `archive_invalid`.

An archive has at least one entry, because a publishable package's root `cabin.toml` is
required.  A zero-entry container, a bare EOCD, does not begin with `PK\x03\x04`, so the hosted
registry refuses it at upload; a verifier that inspects one reports `manifest_missing`.

## Determinism

Every rule above changes what an extractor writes or how the container parses, and a verifier
enforces all of them.  The bytes those rules leave open are cosmetic, and only the producer pins
them: the same version of Cabin, built with the same compression library, packs the same files into
the same archive, byte for byte, on any platform.  Another version or library can compress
differently, which gives the archive another checksum.  `cabin package`:

- sets every entry's last-modified time to `1980-01-01 00:00:00` in both DOS date and time fields;
- writes the entries sorted by name, in byte order;
- writes fixed version-made-by and version-needed fields, with the Unix system code in
  version-made-by, so an archive built on Windows is byte-identical to one built on Unix;
- gives every entry the regular-file permission bits `0644` in its external attributes;
- deflates the entries at compression level 6.

A verifier does not check these.  Identical bytes already hash to the same checksum, which is how a
registry recognizes the same archive published again, and checking cosmetic bytes would let a change
of zip or deflate implementation invalidate otherwise valid archives.  Differing from these pins
is never itself a reason for rejection, but an archive from another producer can then have
different bytes, and so a different checksum and [packaging revision](package-index.md#packaging-revisions),
from what `cabin package` writes for the same source.  Of the external attributes, a verifier
reads only the Unix file type and the DOS directory bit ([Entry types](#entry-types)); the rest,
permission bits included, are cosmetic.

## Size limits

A verifier bounds decompression with four limits.  What each limit bounds is fixed; its value is
the registry's configuration, and these are the defaults:

| Limit | Default |
| --- | --- |
| decompressed bytes allowed per byte of archive (the ratio) | `10` |
| decompressed bytes for the whole archive (the absolute cap) | `256 MiB` |
| entries, and separately the directories their names make | `10000` |
| bytes in one entry's name | `256` |

The whole archive may decompress to at most
`min(max(ratio x archive size, floor), absolute cap)`, where the floor is `4 MiB` plus `2048` bytes
per permitted entry (about 23.5 MiB with the default entry limit).  Legitimate sources can
compress far past the ratio - at compression level 6, 1 MiB of a repeated generated-table line
shrinks to about 2.5 KiB, a ratio near 400 - so the ratio only applies above the floor.  Zip
headers are stored uncompressed: they count toward the archive size, never toward the
decompressed total.

The decompressed total is checked twice against the same budget, and crossing it either time is
`decompressed_too_large`:

- the sum of the entries' declared uncompressed sizes, before anything is inflated;
- the bytes actually produced, metered while inflating, so an archive that understates its sizes
  is stopped once its output crosses the budget.

More entries than the limit, or names that make more directories than that, is `too_many_entries`, and a longer name is `path_too_long`.  A
declared uncompressed size or CRC-32 that disagrees with the decompressed bytes is
`header_mismatch`.

Cabin's extractor applies its own fixed limits whatever a registry configured
([Server checks versus client extraction](remote-registry.md#server-checks-versus-client-extraction)).
A registry may also limit an upload's size.  The hosted registry answers `413` for an archive over
its per-archive limit, and for a publish request body longer than any that holds an archive within
that limit ([Publish](remote-registry.md#publish), [Status codes](remote-registry.md#status-codes)).

## When the rules are checked

- At upload, the hosted registry checks only the archive's outer shape, by reading fixed offsets:
  the archive in the publish request must begin with `PK\x03\x04`, be at least 22 bytes, and end in a single-disk EOCD with a
  zero comment length whose central directory ends where the EOCD begins.  Anything else is
  refused with `400` (`archive is not a zip container`) and never stored.
- Every other rule except the [Determinism](#determinism) pins is checked by the verifier after
  upload, while the revision is pending.  A
  violation rejects the revision with a [reason code](#reason-codes)
  ([Verification lifecycle](remote-registry.md#verification-lifecycle)).  Once the container
  passes, the verifier also checks the archive against the package's manifest and stored
  metadata, which can add the consistency and upstream codes (`manifest_invalid`,
  `name_mismatch`, `checksum_mismatch`, ...) listed in
  [The verifier's checks](remote-registry.md#the-verifiers-checks).
- `cabin package` refuses a package whose files would break a name or collision rule, or exceed
  10000 entries, 10000 directories, or 256-byte names (the verifier's default limits).  It does not check the
  decompression budget, so a pathological source tree can still produce an archive a verifier
  rejects for size.
- Cabin's extractor checks every archive it extracts with its own rules, whatever a registry
  verified ([Extraction safety contract](package-format.md#extraction-safety-contract)).

## Reason codes

A rejection records one of the codes below, in the reason format
[The verifier's checks](remote-registry.md#the-verifiers-checks) defines; the code-formatted
words in parentheses in a row are the fixed details that can follow its code.  For a portability-set violation the
detail names the rule in the same words `cabin package` uses when it refuses to pack the name.

The container profile defines these codes:

| Code | Cause |
| --- | --- |
| `archive_invalid` | not a well-formed container: bad EOCD, non-contiguous layout, or bytes outside the tiled regions; or, for a recipe, Cabin's extractor refusing the archive when the verifier unpacks it |
| `unsupported_zip_feature` | a banned feature, named by the detail: a method other than store/deflate (`method`), a set GP bit other than 11, or bit 11 not set exactly on non-ASCII names (`gp flag`), a data descriptor (`data descriptor`), a nonzero extra field (`extra field`), a comment (`comment`), or zip64 (`zip64`) |
| `header_mismatch` | a local header disagrees with its central header (`local header`), a stored entry's `csize != usize` (`size`), a deflated entry does not cleanly consume its compressed span or yield its declared size (`deflate`), or the CRC-32 disagrees with the decompressed bytes (`crc`) |
| `decompressed_too_large` | the decompression budget was crossed |
| `too_many_entries` | the entry limit was crossed, by the entries or by their directories |
| `path_too_long` | the name-length limit was crossed |
| `forbidden_entry_type` | a non-regular entry type (symlink, directory attribute, device, ...) |
| `absolute_path` | an absolute entry name |
| `path_traversal` | a `..` component |
| `invalid_path` | a name that is empty, non-UTF-8, `\`-bearing, has an empty or `.` component, is a directory marker, or violates the portability set (`colon`, `control character`, `windows-forbidden character`, `trailing dot`, `trailing space`, `leading space`, `windows device name`, `ignorable code point`, `git directory name`, `precompiled header name`, `windows short name`) |
| `duplicate_path` | the same name (raw bytes) twice |
| `case_conflict` | two names equal after canonical decomposition, case folding and NFC normalization, including the file-as-parent-directory form |
| `path_conflict` | a regular file used as another entry's parent directory (exact-name form) |
| `manifest_missing` | no `cabin.toml` at the archive root |
