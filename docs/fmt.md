# Formatting C/C++ sources (`cabin fmt`)

`cabin fmt` runs `clang-format` on the C and C++ sources and headers of the selected packages.  It
rewrites the files in place, or with `--check` only reports whether they are formatted.

## Usage

```text
cabin fmt [--check] [--exclude <PATH>]... [--no-ignore-vcs] [SELECTION]
```

`cabin fmt --help` lists every flag with its short description.

### Write mode (default)

```text
cabin fmt
```

This runs `clang-format -i --style=file` on every file it finds, and reports how many there were:

```text
   Formatted 17 files
```

### Check mode

```text
cabin fmt --check
```

This runs `clang-format --dry-run -Werror --style=file`.  It changes no file, and exits with a
non-zero status if any file would be reformatted, so CI can use it:

```text
src/main.cc:5:1: error: code should be clang-formatted [-Wclang-format-violations]
   Failed `cabin fmt --check`: at least one of 17 files would be reformatted (re-run without --check to apply)
```

`clang-format`'s per-file errors and Cabin's own summary go to stderr.  When `clang-format` fails
without reporting a formatting violation, for example on an unreadable file or an invalid
`.clang-format`, the command reports an error with `clang-format`'s output instead.

### Excluding paths

```text
cabin fmt --exclude src/generated.cc --exclude vendored/
```

`--exclude` may be repeated.  Each argument is a file or directory path resolved against the current
working directory; a directory entry skips every descendant.  A path that does not exist is an error.

### Including VCS-ignored files

By default `cabin fmt` honors `.gitignore`, `.ignore`, parent-directory ignore files, and global git
excludes.  Outside a Git or Jujutsu repository, as in an unpacked archive, only `.ignore` files
count.  Pass `--no-ignore-vcs` to format the files that those rules hide:

```text
cabin fmt --no-ignore-vcs
```

Cabin still skips hidden files and the directories that [What gets formatted](#what-gets-formatted)
lists.  `clang-format` 18 or later itself skips the files that a
[`.clang-format-ignore`](https://clang.llvm.org/docs/ClangFormat.html#clang-format-ignore) names,
with or without this flag; `cabin fmt --check` then reports them as up to date.  For an older one,
use `--exclude`.

### Workspace selection

`cabin fmt` honors Cabin's standard workspace selection flags:

| Flag | Behavior |
|---|---|
| `--workspace` | Format every workspace member |
| `--package <name>`, `-p <name>` | Format the named workspace package; repeat for multiple |
| `--default-members` | Format `[workspace.default-members]` |

Without any of these flags, `cabin fmt` formats what `cabin build` builds: the
[workspace defaults](workspaces.md#default-behavior-with-no-flags).

## What gets formatted

Cabin formats files with these extensions:

- C sources: `.c`
- C++ sources: `.cc`, `.cpp`, `.cxx`, `.c++`, `.C`
- C++ module sources: `.cppm`, `.ccm`, `.cxxm`, `.c++m`, `.ixx`
- C/C++ headers: `.h`, `.hh`, `.hpp`, `.hxx`

It skips:

- VCS-ignored files (unless `--no-ignore-vcs` is in effect);
- Cabin's build directory (the path resolved by `--build-dir` / `CABIN_BUILD_DIR` / `[paths]
  build-dir`);
- Directories named `build`, `target`, `dist`, `out`, `.cabin`, `node_modules`, `.venv`, or
  `__pycache__`, and the VCS metadata directories (`.git`, `.hg`, `.svn`, `.jj`, `.pijul`), at any
  depth inside the package.  The name alone decides, so sources kept in a directory with one of
  these names are not formatted;
- Other hidden files and directories inside the package (a name starting with a dot, or on Windows
  the hidden attribute), unless an ignore file brings one back with a `!` pattern and
  `--no-ignore-vcs` is not in effect;
- The directories of workspace members that are *not* selected.

If `cabin fmt` or `cabin tidy` cannot read a directory while looking for sources, it stops with
`cabin::source_discovery::error`.  Check the permissions on the reported path.  To skip the
directory, pass `--exclude <path>`.

## Style discovery

`clang-format` uses the nearest `.clang-format` (or `_clang-format`) file in the directory of the
source or above it.  Commit one to your repository for a project-wide style; Cabin does **not**
write one for you.  Without one, `clang-format` uses its built-in LLVM style.

## Choosing the formatter executable

Cabin runs the `clang-format` on `PATH`.  Set [`CABIN_FMT`](environment-variables.md) to use another
one:

```text
CABIN_FMT=/opt/llvm/bin/clang-format cabin fmt --check
```

`CABIN_FMT` is a path, or a command name to look up on `PATH`.  A wrapper script must pass on
`clang-format`'s exit status and stderr.  If there is no such program, Cabin says so:

```text
error: clang-format was not found on PATH.
  install `clang-format` (LLVM toolchain) and re-run, or set
  `CABIN_FMT=/path/to/clang-format` to a specific binary
```

## Verbosity

`cabin fmt` accepts Cabin's usual [verbosity flags](environment-variables.md):

- `-q` / `--quiet` suppresses normal status output.  Errors are still reported.
- `-v` / `--verbose` also names the selected packages and the number of files.
- `-vv` (or `-v -v`) also prints the `clang-format` command line and the list of files.
