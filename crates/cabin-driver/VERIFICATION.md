# Verified lowering and output ownership

Verus proves, for every input, three facts about the code in this crate that decides what a
build's Ninja edges declare and which files a build writes, and a fourth about how it quotes
an argument for a Windows command line.  `cargo verify` checks them;
`../VERIFICATION.md` says how it runs, what CI gates on it, and what the proofs rest on beyond
this document.

## What is proved

A *product* is a file an action writes with Cabin's own flags.  `products.rs` holds the one
table of them, as `spec` functions: `edge_outputs` (the outputs of the action's Ninja edge, in
order), `depfile`, and `written_beside` (what the Ninja writer or a dyndep file adds: a
precompiled header's stub and GCC source, a module interface).  `products` is the three in that
order, and `all_products` is every action's, action by action.

An *edge* is what `lower()` returns for an action: a Ninja build statement before it is
written.  `lower.rs` holds one table for each field the Ninja writer reads other than the
command and the description, as `spec` functions of the action: `edge_kind` (the rule),
`edge_inputs` (a source, or the objects and libraries of an archive or a link, in the command's
order, duplicates kept), `edge_implicit_inputs` (a module map, a precompiled header read in its
binary form, the module tables of a collation's dependencies), `edge_stdout` (the report a
scanner prints), `edge_dyndep`, and, of the action and the dialect, `edge_depfile`.
`lowers(dialect, action, edge)` holds when each of those fields of `edge`, and its outputs,
equals its table, and, for an archive, a link or an assemble, when `edge.command` as words is
`command_spec(dialect, action)`.  That is one spec per builder (`gnu_archive_words`,
`msvc_archive_words`, `gnu_link_words`, `msvc_link_words`, `gnu_assemble_words`,
`msvc_assemble_words`), each a list of named segments in command-line order; the six
`lower_*` builders in `lower.rs` ensure `words(command@)` is theirs.  `words`, `texts` and
`wrapped` map a `Vec<String>`, a path list and a prefixed list to words; `grouped` puts the same
words before each item of a list, and `xlinker` is the words that pass one to the linker.

Two paths are compared by `key`: the path's bytes, lowercase when the filesystem ignores letter
case, with every separator replaced by NUL.  `covers(a, b)` holds when key `a` is key `b`, or
`b` continues `a` after a separator: a file at `a` leaves no room for one at `b`.
`conflict(files, fold_case, i, j)` holds when `i` and `j` are different places in `files` and
the key of `files[i]` covers the key of `files[j]`.

| Production code | Proved | Stated as |
|---|---|---|
| `BuildAction::products` | It returns exactly `products(action)`, in order. | its `ensures` |
| `lower()`, through `edge` | Every field of the edge but its description, and but the command of a compile or a collation, is the one its table or `command_spec` gives: nothing is missing, added, or reordered.  So the edge has the action's depfile, except an MSVC compile without Clang's depfile flags (`cl` reports through `/showIncludes`) and an MSVC assemble (`ml64` reports nothing), which have none; and it has a dyndep file exactly when a compile other than a scan belongs to a build of C++ modules. | `lowers` |
| `output_conflict` | It returns a pair exactly when one exists.  `None` means no `i`, `j` satisfy `conflict(all_products(actions), fold_case, i, j)`.  `Some` means its two paths are `files[i]` and `files[j]` for such a pair, and `nested` says whether their keys differ. | its `ensures`, `reports` |
| the six archive, link and assemble builders | The command is the spec, word for word, for every input. | their `ensures` |
| `command_spec` | The first word is the tool. | `lemma_command_tool` |
| | The inputs of an archive and of a link are one run of words, in order, duplicates kept, nothing between; the source of an assemble is a word. | `lemma_command_inputs`, `lemma_assemble_source` |
| | The output is `edge_outputs(action)[0]`, named as the dialect names it: `-o <out>` ends a GNU link and a GNU assemble, the third word of `ar` is the archive (GNU `ar` takes no `-o`), and MSVC has `/OUT:<out>` as an archive's third word, `/Fe<out>` right after a link's inputs and libraries, and `/Fo <out>` before the source that ends an assemble.  Nothing says no other word names an output: a user's link argument can. | `lemma_command_output` |
| | When the edge of an assemble names a depfile, which only a GNU one does, it is the one its command asks the assembler for: `-MD -MF <depfile>` is a run of its words. | `lemma_assemble_depfile` |
| | In a GNU link the `-l` words, in `link_libs` order, follow every input and every user link argument. | `lemma_gnu_link_libs` |
| the three together | When `output_conflict` returns `None` for the planned actions, no output or depfile of any edge lowered from actions with the same products is, or lies beneath, another output or depfile of the same or another edge. | `lemma_edges_write_apart` |

`cabin_build::validate_output_paths` refuses a build `output_conflict` finds a pair in, before
any Ninja file is written, and `cabin_build::gc::plan_products` is `BuildAction::products` for
each action.  So the files `cabin gc` may remove, the files the conflict check compares, and
the outputs Ninja is told about come from one table, and a build that passes the check lowers
to edges no two of which declare one file, and none of which declares a file where another
needs a directory.

The proofs hold for all inputs: they are not bounded and the three functions have no
preconditions.  Both answers of `output_conflict` are characterized, so a checker that always
refused or always accepted would not verify.  Verus also proves that the verified code indexes
in bounds, does not overflow, and that its loops terminate.

### Quoting a Windows argument

`windows_quote_arg(arg, out)` appends `quoted(arg)` to `out` and leaves the rest of `out` as it
was.  `quoted` is in `argv_model.rs`, a spec-only module that `cargo build` erases.  It is `arg`
itself when `arg` is not empty and has no space, tab, or double quote; otherwise it is `arg`
in double quotes, where each run of backslashes before the closing quote is doubled, and each
run before a double quote inside it is doubled and then followed by one more backslash that
escapes the quote.

The same module models how the Microsoft C runtime splits a command line after the program
name: `scan` and `read` follow Microsoft's "Parsing C command-line arguments" and the Universal
CRT's `parse_command_line`.  A run of `n` backslashes before a double quote stands for `n / 2`
backslashes; an even `n` makes the quote a delimiter that toggles quoting, except that inside
quotes a quote followed by a quote is one literal quote; an odd `n` makes it a literal quote;
other backslashes are literal; an argument ends at a space or tab outside quotes, or at the end
of the line.

| Production code | Proved | Stated as |
|---|---|---|
| `windows_quote_arg` | It appends exactly `quoted(arg)`, for every `arg` and `out`, with no precondition.  Whatever follows it, as long as that is nothing or starts with a space or a tab, `read` takes `arg` as one argument, the empty string included, and consumes exactly the characters `quoted(arg)` has; `quoted(arg)` is never empty and never starts with a space or a tab, so an argument does start there. | its `ensures`, `reads_back` |

`lemma_examples` shows the spellings of `a b`, `a"b`, `C:\d e\`, and the empty
string, and the reading of a quoted argument that more text follows, so that a wrong `quoted`
or `read` could not satisfy the general statement unnoticed.

## What is not proved

- **The Ninja writer.**  `cabin-ninja` copies an edge's fields into `build.ninja`, adds what
  is its own (the toolchain stamp every edge depends on, the wrappers around some commands,
  response files), and writes the stub and source of a precompiled header; its tests cover
  that.  It lowers some compiles with `clang_depfile` cleared, which
  `lemma_products_whatever_clang_depfile` shows leaves their products the planned ones, as
  `lemma_edges_write_apart` asks.
- **Commands.**  A compile's command is built by unverified code (`compile_argv_*`,
  `compile_command`) and `edge` only stores it; a collation's is empty, and `cabin-ninja`
  writes its own.  Of the verified commands, nothing is proved
  about what a tool does with its arguments, so that it reads the inputs, writes the outputs
  and the depfile, or prints the report the edge says it does, is the tool's.  The proof stops
  at `LoweredAction::command`.  `cabin-ninja` then joins the words into one command line,
  quoting each for the host, moves a long archive's or link's into a response file, and runs
  some commands through `cabin` itself (to capture a report, rewrite a depfile, stamp or
  recreate an archive); of that, only the quoting of one argument for Windows is proved (above).
- **What a command reads.**  The tables are what an edge declares, not everything its command
  reads.  Headers, a precompiled header's among them, are left to the depfile or
  `/showIncludes`, and nothing here shows that every file a command reads which another edge
  writes is declared.
- **Files outside the table.**  Response files (`<output>+.rsp`, removed by Ninja), files user
  flags add (an MSVC `.pdb`), and the `.exp` beside an import library are not products.
- **The planner.**  The proofs take the actions as given.  They do not show that a plan has
  every action or dependency a build needs.
- **The model against Windows.**  `argv_model.rs` is a hand transcription of the runtime's
  documented rules: the proof shows the function agrees with the rules as written, not that a
  Windows program reads a command line that way.  One test compares with a real reader:
  `a_define_with_spaces_quotes_and_backslashes_reaches_c_and_cxx_compiles_intact`
  (`crates/cabin/tests/cli/c_language.rs`) builds and runs a C and a C++ program whose
  `defines` hold a space, quotes, and backslashes before a quote, which on Windows runners go
  through `windows_quote_arg` to `cl` or `clang-cl`.  A NUL is an ordinary character in the
  model; `cabin-ninja` refuses an argument with one before quoting it.
- **Who reads the line.**  The program name, the first token, is parsed by other rules and is
  outside the statement.  So are `CommandLineToArgvW` and programs with their own parser
  (`cmd.exe`, tools reading a response file), except as far as they follow the same rules.
  Joining the arguments with spaces is `cabin-ninja`'s `windows_join`, which is not verified
  code.
- **What a path names.**  Paths are compared as written.  The planner builds every product
  from one spelling of the build directory and normalized components, and under that
  obligation `covers` is "same file or an ancestor".  A symlink, `.`, `..`, a doubled
  separator, or a filesystem's own Unicode folding or normalization can make two spellings one
  file without the check seeing it.  A NUL in a path counts as a separator.

## What is assumed

`src/trusted.rs` is the crate's `trusted` module, and it may not refer to the rest of the
crate.  It assumes that:

- the foreign types in action fields (camino's paths and four `cabin-core` types) are values
  the proofs learn nothing about except through the functions below, and
  `cabin_core::SourceLanguage` is the enum its source declares;
- `Utf8PathBuf::clone` returns the path it was given;
- `Utf8PathBuf`'s `==`, a path's bytes (lowercased or not), `std::path::is_separator`, and
  `LanguageStandard::language` are functions: one answer for one input.  The proofs never learn
  which answer, and nothing ties `==` to the bytes;
- a path's text, a file name's text, a sysroot's text and whether a sysroot is Apple's
  (`trusted.rs`: `path_text`, `leaf_text`, `sysroot_text`, `sysroot_apple`) are functions of the
  value, and the `String` an `external_body` function returns has that text: one answer for one
  input.  The proofs never learn which text.  So a command names a path as `path_text` spells
  it, which is `Utf8PathBuf::to_string` by `path_string`'s body, the same text the Ninja writer
  escapes for the edge's inputs and outputs; and `leaf_text` is the file name (the
  whole spelling when a path has none) by `leaf_string`'s body.  Neither is tied to the path's bytes, to `==`, or to the other by a
  proof; the unit tests of `lower.rs` pin the spellings;
- `<[u8] as Ord>::cmp` is lexicographic, as `std` documents.

`windows_quote_arg` also uses `vstd`'s contracts for `str::chars`, `String::push`, and
`String::push_str`.

The `std` calls in verified code (`Vec`, slices, `Option`) use `vstd`'s contracts, among them
`slice::sort_by` (a permutation, sorted by the comparator) and `slice::starts_with`.
