# Verified Ninja escaping

Verus proves, for every input, that Ninja's lexer reads back what `escape_path`,
`escape_dyndep_path`, and `escape_value` (`src/escape.rs`) write as the text they were given.
`cargo verify` checks it; `../VERIFICATION.md` says how it runs, what CI gates on it, and what
the proofs rest on beyond this document.

## What is proved

`src/lexer_model.rs` is a `spec`-only model of upstream Ninja's `Lexer::ReadEvalString` and
`EatWhitespace` (`src/lexer.in.cc`, identical in v1.11.1 and v1.13.0) over characters: `read`
returns the units of an evaluated string (`Lit` characters and `Var` references) and the
characters left after it, in path mode or value mode; `eat_whitespace` counts the spaces and
`$`-newlines skipped; `eval` evaluates units in an environment.

A string is *unrepresentable* when it holds `\n`, `\r`, or NUL (`bad`).  Ninja ends a
line at a newline, treats a `\r` not followed by `\n` as an error, and reads NUL as the end of
input.

| Production code | Proved | Stated as |
|---|---|---|
| `escape_path` | It returns `Err` exactly when `has_bad(s)`.  Otherwise it returns `esc_path(s)` (`$ `, `$:`, `$$` for space, `:`, `$`; `${pipe}` for `\|`), and `path_reads_back`: in path mode, followed by any delimiter (space, newline, `:`, `\|`) and anything after it, Ninja's reading of the path ends exactly where the output does (the spaces it then skips come after), it skips none of the output as whitespace before reading, and its units evaluate to `s` in every environment that binds `pipe` to `\|`. | its `ensures`, `lemma_path_theorem` |
| `escape_dyndep_path` | It returns `Err` exactly when `has_bad(s) \|\| has_pipe(s)`.  Otherwise it is `esc_path(s)` with `dyndep_reads_back`: the same (Ninja skips none of it as whitespace before reading), and the units hold no variable reference, so the text is read the same with no `pipe` binding. | its `ensures`, `lemma_dyndep_theorem` |
| `escape_value` | It returns `Err` exactly when `has_bad(s)`.  Otherwise it returns `esc_value(s)` (`$` doubled, a leading space spelled `$ `), and `value_reads_back`: the space-skipping that follows `=` stops at the output, and in front of any text value mode reads the output as exactly `s`, with no variable reference, followed by what that text reads as.  In front of a newline that is the whole value (`lemma_value_line`). | its `ensures`, `lemma_value_theorem` |
| `windows_join` (`src/join.rs`) | It returns `Err` exactly when an argument holds a NUL.  Otherwise it returns `cabin-driver`'s `join_args(true, ..)` line (`rsp_line`): `windows_quote_arg`'s spelling of each argument, one space between them and nothing after the last, and that line splits back into exactly the arguments under the C runtime reader of `argv_model` (`splits_to`). | its `ensures`, `join_args`'s `ensures` |

The `Err` sets are tight, not only sufficient: `lemma_path_unrepresentable`,
`lemma_value_unrepresentable`, and `lemma_dyndep_pipe` (built on `lemma_read_avoids` and
`lemma_eval_avoids`) show that no spelling of a string with such a character reads back as it
in an environment whose variables hold none of those characters, so an `escape_*` that refused
less or accepted more would not verify.  The environment matters: Ninja's own `$in_newline`
evaluates to text with newlines, which the writer uses for the content of a response file and
which no escaping function spells.  The functions have no preconditions.  Verus also proves that the verified code indexes in bounds, does not overflow,
and that its loops terminate.

## What is not proved

- **The empty path.**  Ninja's parser reads an empty path as the end of a list of outputs,
  which happens outside `ReadEvalString`, so the theorem is about non-empty strings read
  before a delimiter.  `path_reads_back` also needs something after the path: end of input is
  NUL, an error.
- **Ninja versions.**  Master's lexer adds `$^`, which needs `ninja_required_version` 1.14 or
  later.  The writer emits 1.10 or 1.11, so it is read as a bad escape, and the model omits it.
- **Everything else in Ninja's parser.**  A command's quoting for a POSIX shell, rule and
  variable names, the order of a rule's variables, and `build` statement structure are not
  proved.
  Two rule command lines, `<cabin> stamp $out -- $checkcmd` and
  `<cabin> recreate $out -- $archivecmd`, put fixed text after the spelled path of `cabin`:
  `value_reads_back` says that the path reads as its text followed by what the fixed text
  reads as, and what the fixed text reads as is not proved.
- **Module collation.**  `collate.rs` orders the sources of a target with
  `cabin_workspace::topo::topological_order`, whose contract (`cabin-workspace/VERIFICATION.md`)
  returns either a cycle of the graph it is given, which the collation reports, or an order
  with every source after the sources it imports a module from, which is the order the
  collation adds up what each compile reads in.  Nothing else in it is verified code: reading
  the scan reports, building that graph, the checks that a module is declared once, visible,
  and compiled as the same standard, the union itself, and the module maps, the table and the
  dyndep file it writes.  Its tests cover those.
- **The model.**  `lexer_model.rs` is a hand transcription of the lexer's states, checked
  against its source and by hand against `ninja` 1.13.2, not extracted from it and not
  re-checked by any test.  A difference in Ninja's re2c output from the model is not
  detected.
- **The argument reader.**  `windows_join` is proved against `argv_model`, a hand transcription
  of the C runtime's argument parsing after `CreateProcess`, checked against Microsoft's
  documentation.  The program name, the first token, is read by other rules; the statement
  applies the argument rules to it too.  `CommandLineToArgvW`, `cmd.exe`, and programs with
  their own parser are outside it, except as far as they follow the same rules.
- **Response files.**  A GNU-form response file is spelled by `cabin-driver`'s `join_args`
  (`cabin-driver/VERIFICATION.md`).  An argument with a newline never reaches one, because
  `escape_value` refuses it and every response-file binding is written through it.  An empty
  argument does, spelled `''`, which LLVM's reader before LLVM 23 reads as no argument; that
  reader has no spelling of one, so this is not fixed.
- **Encodings.**  The model reads characters; Ninja reads bytes.  Every escaped character is
  ASCII and a UTF-8 continuation byte is never ASCII, so each non-ASCII character is a run of
  text bytes.  This is an argument, not a proof.

## What is assumed

`src/trusted.rs` is the crate's `trusted` module, and it may not refer to the rest of the
crate.  It assumes that `NinjaError` is a type the proofs learn nothing about, and that the
four functions that build its values return a `NinjaError`.  The theorems say only that a
function returned `Err`, not which one.

The `std` calls in verified code (`String`, `str`, `char`) use `vstd`'s contracts.
