# CLI distribution artifacts

Two commands write the files that a distribution package of Cabin usually wants:

- `cabin compgen` - shell completion scripts (bash, zsh, fish, powershell, elvish);
- `cabin mangen` - man pages (`cabin(1)` plus one `cabin-<sub>(1)` per subcommand).

`cabin --list` shows them, but `cabin --help` does not.

## Shell completions

```sh
cabin compgen <shell> [--output-dir <dir>]
cabin compgen --all --output-dir <dir>
```

| Shell | Identifier | Default filename in `--output-dir` |
| --- | --- | --- |
| Bash | `bash` | `cabin.bash` |
| Zsh | `zsh` | `_cabin` |
| Fish | `fish` | `cabin.fish` |
| PowerShell | `powershell` | `cabin.ps1` |
| Elvish | `elvish` | `cabin.elv` |

Behavior:

- Without `--output-dir`, `cabin compgen <shell>` writes the script to stdout.
- With `--output-dir <dir>`, the script is written into the directory using the table above.  The
  directory is created if it does not already exist; existing files are overwritten.
- `cabin compgen --all --output-dir <dir>` writes one file per supported shell into the directory.
  `--all` requires `--output-dir`.

Examples:

```sh
# Bash
cabin compgen bash > cabin.bash

# Zsh - drop into a directory on $fpath, e.g. ~/.zfunc/
cabin compgen zsh > _cabin

# Fish - into the user completions directory
cabin compgen fish > ~/.config/fish/completions/cabin.fish

# PowerShell
cabin compgen powershell > cabin.ps1

# Elvish
cabin compgen elvish > cabin.elv

# Every supported shell, into one folder
cabin compgen --all --output-dir completions
```

## Man pages

```sh
cabin mangen [--output-dir <dir>]
```

Behavior:

- Without `--output-dir`, `cabin mangen` writes the root `cabin(1)` man page (ROFF) to stdout.
- With `--output-dir <dir>`, the directory is created if needed and populated with `cabin.1` (the
  root page) plus `cabin-<sub>.1` for every subcommand but `help`, a nested one such as
  `cabin-explain-package.1` included.  `compgen` and `mangen` have pages too, but `cabin.1` does not
  list them, like `cabin --help`.
- Aliases do not get separate pages.
- Existing files in the output directory are overwritten.

Examples:

```sh
# Root cabin(1) to stdout
cabin mangen > cabin.1

# Full set into ./man
cabin mangen --output-dir man

# Install root + per-subcommand pages into a system man path
cabin mangen --output-dir /usr/local/share/man/man1
```

## Notes for package-manager integrators

- Cabin's release archives do not include the completion scripts or man pages.  Generate them when
  you package Cabin, anew for every release, with the `cabin` that you package.
- The same `cabin` binary always writes the same files.
