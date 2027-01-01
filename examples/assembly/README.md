# assembly

Demonstrates assembly sources in a C target.  `src/main.c` calls `cabin_answer`, which is written
in assembly: GNU assembly (`src/answer.S`) on Linux and macOS, assembled by the GCC/Clang driver,
and MASM (`src/answer.asm`) on Windows, assembled by MSVC's x64 `ml64.exe`.  A
`[target.'cfg(...)'.sources]` table selects the file for the platform being built for, so a build
for Windows needs MSVC's `cl.exe`.  The target's `ANSWER_VALUE` define reaches both assemblers.

## Build and run

```sh
cd examples/assembly
cabin run
```

Expected output:

```
Assembled answer: 42
```
