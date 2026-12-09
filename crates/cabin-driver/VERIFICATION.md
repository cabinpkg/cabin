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
equals its table, and `edge.command` as words is `command_spec(dialect, action)`: one spec per
builder (`gnu_archive_words`, `msvc_archive_words`, `gnu_link_words`, `msvc_link_words`,
`gnu_assemble_words`, `msvc_assemble_words`, `compile_command_words`), each a list of named
segments in command-line order, and the empty command of a collation.  A compile's is
`compile_argv_words` behind `compile_front_words` (its scanner or its wrapper), and the argv is
`gnu_compile_words` or `msvc_compile_words`, which are built from `gnu_compile_head_words`,
`gnu_compile_dep_words`, `gnu_compile_include_words`, `pch_option_words`,
`gnu_compile_module_words`, `gnu_compile_mode_words` and their MSVC counterparts.  The six
`lower_*` builders and `compile_argv`, with the helpers each is built from, ensure
`words(command@)` is theirs.  `words`, `texts` and `wrapped` map a `Vec<String>`, a path list
and a prefixed list to words; `grouped` puts the same words before each item of a list, and
`xlinker` is the words that pass one to the linker.

Two paths are compared by `key`: the UTF-8 bytes of `path_text`, the text every command names
the path with (that text in lowercase when the filesystem ignores letter case), with every
separator replaced by NUL.  `covers(a, b)` holds when key `a` is key `b`, or
`b` continues `a` after a separator: a file at `a` leaves no room for one at `b`.
`conflict(files, fold_case, i, j)` holds when `i` and `j` are different places in `files` and
the key of `files[i]` covers the key of `files[j]`.

| Production code | Proved | Stated as |
|---|---|---|
| `BuildAction::products` | It returns exactly `products(action)`, in order. | its `ensures` |
| `lower()`, through `edge` | Every field of the edge but its description is the one its table or `command_spec` gives: nothing is missing, added, or reordered.  So the edge has the action's depfile, except an MSVC compile without Clang's depfile flags (`cl` reports through `/showIncludes`) and an MSVC assemble (`ml64` reports nothing), which have none; and it has a dyndep file exactly when a compile other than a scan belongs to a build of C++ modules. | `lowers` |
| `output_conflict` | It returns a pair exactly when one exists.  `None` means no `i`, `j` satisfy `conflict(all_products(actions), fold_case, i, j)`.  `Some` means its two paths are `files[i]` and `files[j]` for such a pair, and `nested` says whether their keys differ. | its `ensures`, `reports` |
| the six archive, link and assemble builders, and `compile_argv` | The command is the spec, word for word, for every input (a compile's for every compile `compile_lowerable` accepts). | their `ensures` |
| `command_spec` | The first word of an archive's, a link's and an assemble's command is the tool. | `lemma_command_tool` |
| | The inputs of an archive and of a link are one run of words, in order, duplicates kept, nothing between; the source of an assemble is a word. | `lemma_command_inputs`, `lemma_assemble_source` |
| | The output is `edge_outputs(action)[0]`, named as the dialect names it: `-o <out>` ends a GNU link and a GNU assemble, the third word of `ar` is the archive (GNU `ar` takes no `-o`), and MSVC has `/OUT:<out>` as an archive's third word, `/Fe<out>` right after a link's inputs and libraries, and `/Fo <out>` before the source that ends an assemble.  Nothing says no other word names an output: a user's link argument can. | `lemma_command_output` |
| | When the edge of an assemble names a depfile, which only a GNU one does, it is the one its command asks the assembler for: `-MD -MF <depfile>` is a run of its words. | `lemma_assemble_depfile` |
| | In a GNU link the `-l` words, in `link_libs` order, follow every input and every user link argument. | `lemma_gnu_link_libs` |
| | A compile's edge reads the depfile its command writes: on GNU/Clang `-MD -MF <depfile>` is a run of the command's words, and on MSVC `/clang:-MF<depfile>` is one when the edge has a depfile (`cl`'s `/showIncludes` is not a file).  The converse is false of the whole command, because `provider_flags` and `extra_flags` may spell `-MD`; it holds of the part Cabin builds. | `lemma_gnu_compile_depfile`, `lemma_msvc_compile_depfile` |
| | When a syntax check has a depfile (and on MSVC `clang_depfile`), the depfile's target is its stamp, the edge's only output: `-MT <stamp>`, or `/clang:-MT<stamp>`.  Its command ends in `<source> -fsyntax-only`, or `<source> /Zs`. | `lemma_gnu_syntax_only_stamp`, `lemma_msvc_syntax_only_stamp`, `lemma_syntax_only_output` |
| | An object or a precompiled header is the first output of its edge and ends the command: `-o <object>` on GNU/Clang, the one word `/Fo<object>` on MSVC.  GCC's scan names its report, the first output of its edge, as `-fdeps-file=<report>`. | `lemma_compile_output` |
| | The source is a word of the command, or on MSVC the one word `/Tp<source>` or `/Tc<source>`. | `lemma_compile_source` |
| | The module map and the binary precompiled header a command names are implicit inputs of its edge (Clang's `@<map>` and `-include-pch`, GCC's `-fmodule-mapper=`, MSVC's `/Fp`); GCC's command names the stub, `-include <stub>`, and the edge lists the artifact, which only the planner makes the `.gch` beside the stub. | `lemma_compile_inputs` |
| | Defines, `-I` dirs and `-isystem` dirs are one run of words in the action's order, duplicates kept, every `-I` before every `-isystem` (MSVC: `/I` before `/external:I`); the provider flags come right before the standard, and `extra_flags` right after the precompiled header's flags. | `lemma_gnu_compile_order`, `lemma_msvc_compile_order`, `lemma_msvc_compile_standard`, `lemma_msvc_compile_tail` |
| the three together | When `output_conflict` returns `None` for the planned actions, no output or depfile of any edge lowered from actions with the same products is, or lies beneath, another output or depfile of the same or another edge. | `lemma_edges_write_apart` |

`cabin_build::validate_output_paths` refuses a build `output_conflict` finds a pair in, before
any Ninja file is written, and `cabin_build::gc::plan_products` is `BuildAction::products` for
each action.  So the files `cabin gc` may remove, the files the conflict check compares, and
the outputs Ninja is told about come from one table, and a build that passes the check lowers
to edges no two of which declare one file, and none of which declares a file where another
needs a directory.

The proofs hold for all inputs: they are not bounded.  Lowering a compile requires
`compile_lowerable(dialect, compile)`, which is left to the callers of `lower()` and
`compile_argv` (see below), and nothing else has a precondition.  Both answers of
`output_conflict` are characterized, so a checker that always refused or always accepted would
not verify.  Verus also proves that the verified code indexes in bounds, does not overflow, and
that its loops terminate.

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

### The GNU response-file spelling

`src/gnu_model.rs` is a `spec`-only model of how libiberty's `buildargv` (`argv.c`, read by GCC
and binutils) and LLVM's `TokenizeGNUCommandLine` (`CommandLine.cpp`, read by Clang, `lld`, and
`llvm-ar`) split a response file: outside quotes a separator ends an argument, a backslash makes
the next character literal, `'` and `"` open a quote that the same character closes; a
backslash at the end stands for itself.  The separator set is a parameter, and two flags
select the differences the spelling can reach:

- `drop_nl`: libiberty since GCC 15 drops a newline that follows a backslash (seen with GCC
  16.2.0); older libiberty and LLVM keep it (seen with clang 23.1.5).
- `drop_empty`: LLVM before 23 (llvm/llvm-project#187566) yields no argument for an empty token
  like `''`; libiberty and LLVM 23 or later keep it as an empty argument (GCC 16.2.0 reports
  the empty file name it then gets).

| Production code | Proved | Stated as |
|---|---|---|
| `gnu_quote_arg` | It appends exactly `spelled(arg)`: `''` for the empty string, otherwise each character of the argument, with a backslash before a space, tab, newline, `\x0b`, `\x0c`, `\r`, `'`, `"`, and `\`.  Followed by nothing or by a separator, `read` takes the argument whole and consumes exactly the spelling, for every separator set that holds a space, only characters the spelling escapes, and none of `'`, `"`, `\`; and for a libiberty-style reader when the argument holds no newline. | its `ensures`, `spelling_reads_back` |
| `join_args` (the body of `response_file_args`, and of `cabin-ninja`'s `windows_join`) | Under the Windows rules it is `windows_quote_arg`'s spelling of each argument; under the GNU rules, `gnu_quote_arg`'s, with one space between and nothing after the last (`rsp_line`).  The Windows line splits back into exactly the arguments under the C runtime reader (`splits_to`).  The GNU line splits back into exactly the arguments, for every such separator set, when no argument holds a newline if the reader drops a newline after a backslash, and no argument is empty if the reader drops empty tokens. | its `ensures`, `lemma_joined_splits`, `lemma_line_splits` |

`lemma_examples` and `lemma_rsp_examples` show the spellings of the empty string, `a b`, quotes,
a backslash, a newline and a vertical tab, and concrete lines; `lemma_split_example` and
`lemma_non_splits` show lines that do and do not split.  `lemma_libiberty_drops_newline` shows
that a reader with `drop_nl` drops the newline of `\` followed by a newline, so an argument with
a newline would not read back as itself under it, while it does under one that keeps it.
`lemma_llvm_drops_empty` shows that a reader that drops empty tokens yields no argument for
`''`, where one that keeps them yields the empty argument.

## What is not proved

- **What the callers of `lower()` and `compile_argv` owe.**  `compile_lowerable`: a GCC
  precompiled header read in its binary form has its stub, and on the MSVC dialect a compile
  is not a scan, does not ask for GNU extensions, and has a standard with a `/std:` flag.  The
  planner builds its actions that way and `cabin_build::validate_planned_standards` refuses the
  standards and the GNU extensions; neither is verified code, so this is checked by their
  tests, not proved.  A compile outside it panics in `lower()`, except that one asking for GNU
  extensions on MSVC panics only in a debug build and is otherwise lowered without them.
- **The Ninja writer.**  `cabin-ninja` copies an edge's fields into `build.ninja`, adds what
  is its own (the toolchain stamp every edge depends on, the wrappers around some commands,
  response files), and writes the stub and source of a precompiled header; its tests cover
  that.  It lowers some compiles with `clang_depfile` cleared, which
  `lemma_products_whatever_clang_depfile` shows leaves their products the planned ones, as
  `lemma_edges_write_apart` asks.
- **Commands.**  Every command is proved to be its spec, and the lemmas tie the words that
  name a file to the edge's fields.  A lemma that finds words in a command says they are there,
  adjacent and in that order, not that they are the only such words: `provider_flags`,
  `extra_flags` or a link argument can spell them again.  A collation's command is empty and
  `cabin-ninja` writes its own.  Nothing is proved about what a tool does with its arguments,
  so that it reads the inputs, writes the outputs and the depfile, or prints the report the
  edge says it does, is the tool's.
  The texts a command spells (a standard's flag, an optimization level's, an instruction set's,
  the null device, and whether two paths are equal as `==` compares them) are uninterpreted `trusted.rs` functions
  that the unit tests of `lower.rs` pin.  `compile_commands.json` records `compile_argv`, which
  is proved the argv, not that an IDE reads it as the build does.  The proof stops at
  `LoweredAction::command`.  `cabin-ninja` then joins the words into one command line, quoting
  each for the host, moves a long archive's or link's into a response file, and runs some
  commands through `cabin` itself (to capture a report, rewrite a depfile, stamp or recreate an
  archive); of that, the Windows command line and the spelling of a response file's arguments
  are proved (above, and `cabin-ninja/VERIFICATION.md`).
- **What a command reads.**  The source, the module map and the binary precompiled header a
  command names are inputs of its edge, which `lemma_compile_source` and `lemma_compile_inputs`
  prove.  A textual precompiled header (`-include <header>`) is not: like any header it
  reaches Ninja only as the compiler reports it.  A file a user's flag names is an input only
  if the compiler reports it, which it need not (Clang leaves a response file out of its
  depfile).  A correct rebuild also rests on what no proof here covers: headers and imported
  modules reach Ninja only through the depfile, `/showIncludes` or the dyndep file, as the
  tool reports them; tools are functions of the files
  they read and their command line; a change of tool is seen through the toolchain stamp every
  edge depends on; and Ninja reruns an edge by its own rule (modification times, the command
  hash in `.ninja_log`, `.ninja_deps`), with nothing else writing in the build directory during
  a build.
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
  `cabin-ninja`'s `windows_join` refuses a NUL and calls `join_args`, so it carries the same
  statement (`cabin-ninja/VERIFICATION.md`).
- **The GNU models.**  `gnu_model.rs` is a hand transcription of `buildargv` and
  `TokenizeGNUCommandLine`, checked against the text of `argv.c` and `CommandLine.cpp`, not
  extracted from them and not re-checked by any test.  It models no double-quoted span with a
  backslash inside (the two tools differ there); the spelling never opens one, since it quotes
  only as `''`.  A backslash that ends the input is a literal character in LLVM and dropped in
  libiberty; the model has LLVM's rule, and the spelling never ends in a lone backslash.  A
  separator that is a quote or a backslash is excluded, because neither tool lets one separate.
- **What the tools do.**  The theorem says a reader following the model splits the line into the
  arguments.  That GCC, Clang, `lld`, `ar`, or the Windows tools pass the response file to that
  reader, and what they then do with the arguments, is not proved.  Both GNU readers go on to
  read an argument that begins with `@` as another response file, as they do on a command line;
  the spelling leaves `@` as it is.
- **Newlines.**  An argument with a newline is spelled `\` plus a newline, which libiberty
  since GCC 15 drops, so the proved statement for that reader excludes newlines.  Such an
  argument never reaches a response file: the Ninja writer refuses a value with a newline
  (`escape_value` in `cabin-ninja`'s `escape.rs`, which also refuses `\r` and NUL), and every
  response-file binding (`rspfile_content`, `rsp_head`, `rsp_tail`) is written through it by
  `write_var`.  The one other `rspfile_content`, the module collation request, is JSON and does
  not use this spelling.
- **Empty arguments.**  An empty argument is spelled `''`, which a tool built on LLVM before 23
  reads as no argument, so it does not receive it.  That reader has no spelling of an empty
  argument, so this is not fixed, and the proved statement for such a reader excludes empty
  arguments.  Clang ignores an empty argument wherever it comes from (clang 23.1.5 accepts
  `clang -fsyntax-only x.c ''`).
- **The choice of rules.**  `response_file_args` itself is not verified code: the decision
  between the Windows and the GNU form (`llvm_ar_windows_quoting`) is a boolean the proof takes
  as given, and `response_file_bindings`, which splits the head, the inputs and the tail of a
  command, is not verified.  POSIX shell quoting stays `shlex`'s and is not proved.
- **What a path names.**  Paths are compared as written.  The planner builds every product
  from one spelling of the build directory and normalized components, and under that
  obligation `covers` is "same file or an ancestor".  A symlink, `.`, `..`, a doubled
  separator, or a filesystem's own Unicode folding or normalization can make two spellings one
  file without the check seeing it.  A NUL in a path counts as a separator.

## What is assumed

`src/trusted.rs` is the crate's `trusted` module, and it may not refer to the rest of the
crate.  It assumes that:

- the foreign types in action fields (camino's paths and three `cabin-core` types) are values
  the proofs learn nothing about except through the functions below, and
  `cabin_core::SourceLanguage` and `cabin_core::OptLevel` are the enums their sources declare;
- `Utf8PathBuf::clone` returns the path it was given;
- `Utf8PathBuf`'s `==`, `str::to_lowercase`, `std::path::is_separator`, and
  `LanguageStandard::language` are functions: one answer for one input.  The proofs never learn
  which answer, and nothing ties `==` to a path's text.  `lowercase_bytes` returns the UTF-8
  bytes of the lowercase text;
- the flag texts a compile spells (`gnu_std_text`, `msvc_std_text`, `opt_flag_text`,
  `isa_flag_text`, `null_device_text`) are functions of their arguments (the null device's is
  fixed by the target Cabin is built for), each `external_body` function returning the text of
  its `spec`; the unit tests of `lower.rs` pin the spellings.  `msvc_has_std` stands for
  `LanguageStandard::msvc_spelling` returning a flag, which is when `msvc_std_string` returns
  one; no verified code decides it;
- a path's text, a file name's text, a sysroot's text and whether a sysroot is Apple's
  (`trusted.rs`: `path_text`, `leaf_text`, `sysroot_text`, `sysroot_apple`) are functions of the
  value, and what an `external_body` function returns has that text: one answer for one input.
  The proofs never learn which text.  So a command names a path as `path_text` spells it, which
  is `Utf8PathBuf::as_str` by `path_str`'s body, the same text the Ninja writer escapes for the
  edge's inputs and outputs, and the text whose bytes `key` compares; and `leaf_text` is the
  file name (the whole spelling when a path has none) by `leaf_string`'s body.  `leaf_text` is
  not tied to `path_text`, and neither is tied to `==`, by a proof; the unit tests of `lower.rs`
  pin the spellings;
- `<[u8] as Ord>::cmp` is lexicographic, as `std` documents.

`windows_quote_arg` also uses `vstd`'s contracts for `str::chars`, `String::push`, and
`String::push_str`.

The `std` calls in verified code (`Vec`, slices, `Option`, `str`) use `vstd`'s contracts, among
them `slice::sort_by` (a permutation, sorted by the comparator), `slice::starts_with`, and
`str::as_bytes` (the text's UTF-8 encoding, `vstd`'s `encode_utf8`).
