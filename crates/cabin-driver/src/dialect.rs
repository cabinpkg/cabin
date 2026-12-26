//! Compiler command-line dialects and their artifact conventions.

#[cfg(verus_only)]
use crate::argv_model::{
    body, is_blank, lemma_quoted_reads_back, lemma_rep_add, lemma_rep_push, plain, quoted, read,
    reads_back, rep, scan, special, splits_to,
};
#[cfg(verus_only)]
use crate::gnu_model::{
    esc, escaped, gnu_line, lemma_line_splits, lemma_spelled_reads_back, separators, spelled,
    spelled_chars, spelling_reads_back, split,
};
use cabin_core::{AssemblySyntax, CompilerKind, TargetPlatform};
use camino::{Utf8Path, Utf8PathBuf};
use vstd::prelude::*;

use crate::BuildAction;

/// A compiler command-line family.  Selected from the detected C++
/// compiler and threaded through planning and Ninja generation so
/// every artifact name and command line speaks one dialect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[verus_verify]
pub enum Dialect {
    /// GCC / Clang.  Object files end in `.o`, static libraries are
    /// `lib<name>.a`, executables have no extension, and header
    /// dependencies are tracked with GCC-style depfiles.
    GnuLike,
    /// Microsoft Visual C++ (`cl.exe` / `lib.exe`).  Object files end
    /// in `.obj`, static libraries are `<name>.lib`, executables end
    /// in `.exe`, and header dependencies are tracked with
    /// `/showIncludes`.
    Msvc,
}

verus! {

impl Dialect {
    /// Pick the dialect a compiler family speaks.  MSVC-dialect
    /// compilers (`cl.exe` and Clang's `clang-cl` driver) drive the
    /// MSVC dialect; every other recognized (or unrecognized)
    /// compiler drives the GCC/Clang dialect.
    #[must_use]
    pub fn from_compiler_kind(kind: CompilerKind) -> (dialect: Self)
        ensures
            dialect == match kind {
                CompilerKind::Msvc | CompilerKind::ClangCl => Dialect::Msvc,
                CompilerKind::Gcc | CompilerKind::Clang | CompilerKind::AppleClang
                    | CompilerKind::Unknown => Dialect::GnuLike,
            },
    {
        if kind.speaks_msvc_dialect() {
            Dialect::Msvc
        } else {
            Dialect::GnuLike
        }
    }

    pub open spec fn accepted_assembly(self, compiler: &Utf8Path) -> Option<AssemblySyntax> {
        if self is GnuLike {
            Some(AssemblySyntax::Gnu)
        } else if crate::trusted::file_stem(compiler) matches Some(stem)
            && (stem == "cl"@ || stem == "CL"@ || stem == "Cl"@ || stem == "cL"@)
        {
            Some(AssemblySyntax::Masm)
        } else {
            None
        }
    }

    /// The dialect to assume for the host when compiler detection has
    /// not run or failed, as in `cabin tidy`: Windows defaults to MSVC,
    /// every other host to GCC/Clang, matching the default toolchain
    /// each host resolves.
    #[must_use]
    pub fn host_default() -> (dialect: Self)
        ensures (dialect is Msvc) == cfg!(windows),
    {
        if cfg!(windows) {
            Dialect::Msvc
        } else {
            Dialect::GnuLike
        }
    }
}

} // verus!

impl Dialect {
    /// Extension (without the leading dot) for compiled object files.
    #[must_use]
    pub fn object_extension(self) -> &'static str {
        match self {
            Dialect::GnuLike => "o",
            Dialect::Msvc => "obj",
        }
    }

    /// File name of the static library built from target `stem`.
    #[must_use]
    pub fn static_library_name(self, stem: &str) -> String {
        match self {
            Dialect::GnuLike => format!("lib{stem}.a"),
            Dialect::Msvc => format!("{stem}.lib"),
        }
    }

    /// File name of the shared library built from target `stem` for
    /// `platform`: the file a program loads at run time.
    #[must_use]
    pub fn shared_library_name(self, stem: &str, platform: &TargetPlatform) -> String {
        match (self, platform.os.as_str()) {
            (Dialect::Msvc, _) => format!("{stem}.dll"),
            (Dialect::GnuLike, "windows") => format!("lib{stem}.dll"),
            (Dialect::GnuLike, "macos" | "ios") => format!("lib{stem}.dylib"),
            (Dialect::GnuLike, _) => format!("lib{stem}.so"),
        }
    }

    /// File name of the plugin built from target `stem` for
    /// `platform`.  It has no `lib` prefix: what loads a plugin names
    /// the file, and an interpreter derives the name from the module's.
    #[must_use]
    pub fn plugin_name(self, stem: &str, platform: &TargetPlatform) -> String {
        if self == Dialect::Msvc || platform.os == "windows" {
            format!("{stem}.dll")
        } else {
            format!("{stem}.so")
        }
    }

    /// File name of the import library a link takes in place of the
    /// Windows shared library built from target `stem`; `None` off
    /// Windows, where a link takes the shared library itself.
    #[must_use]
    pub fn import_library_name(self, stem: &str, platform: &TargetPlatform) -> Option<String> {
        match (self, platform.os.as_str()) {
            (Dialect::Msvc, _) => Some(format!("{stem}.lib")),
            (Dialect::GnuLike, "windows") => Some(format!("lib{stem}.dll.a")),
            (Dialect::GnuLike, _) => None,
        }
    }

    /// File name of the executable built from target `stem` for
    /// `platform`: `<stem>.exe` for Windows, which GCC and Clang
    /// (MinGW) write there too.
    #[must_use]
    pub fn executable_name(self, stem: &str, platform: &TargetPlatform) -> String {
        if self == Dialect::Msvc || platform.os == "windows" {
            format!("{stem}.exe")
        } else {
            stem.to_owned()
        }
    }

    /// The assembly syntax accepted by the detected driver. MSVC installs
    /// `ml64.exe` beside `cl.exe`, but clang-cl does not.
    #[must_use]
    #[verus_spec(syntax => ensures syntax == self.accepted_assembly(compiler))]
    pub fn assembly_syntax(self, compiler: &Utf8Path) -> Option<AssemblySyntax> {
        match self {
            Dialect::GnuLike => Some(AssemblySyntax::Gnu),
            Dialect::Msvc => match compiler.file_stem() {
                Some(s) if s == "cl" || s == "Cl" || s == "cL" || s == "CL" => {
                    Some(AssemblySyntax::Masm)
                }
                _ => None,
            },
        }
    }

    /// The assembler for `syntax` sources, if this driver supports it.
    #[must_use]
    #[verus_spec(tool =>
        ensures
            tool.is_some() == (self.accepted_assembly(compiler) == Some(syntax)),
            tool matches Some(path) ==> path == match syntax {
                AssemblySyntax::Gnu => crate::trusted::owned(compiler),
                AssemblySyntax::Masm => crate::trusted::sibling(compiler, "ml64.exe"@),
            },
    )]
    pub fn assembler(self, syntax: AssemblySyntax, compiler: &Utf8Path) -> Option<Utf8PathBuf> {
        use AssemblySyntax::{Gnu, Masm};
        match (self.assembly_syntax(compiler)?, syntax) {
            (Gnu, Gnu) => Some(compiler.to_path_buf()),
            // shortcut: x64 MSVC only - an arm64 host needs `armasm64`
            // and its own argv once Cabin builds there.
            (Masm, Masm) => Some(crate::trusted::with_file_name(compiler, "ml64.exe")),
            _ => None,
        }
    }

    /// How Ninja should discover what an assembly source includes, or
    /// `None` when the assembler cannot report it (`ml64`).
    #[must_use]
    #[verus_spec(deps =>
        ensures
            deps.is_some() == (self == Dialect::GnuLike),
            deps matches Some(mode) ==> mode is Gcc,
    )]
    pub fn assemble_deps(self) -> Option<NinjaDeps> {
        match self {
            Dialect::GnuLike => Some(NinjaDeps::Gcc),
            Dialect::Msvc => None,
        }
    }

    /// Whether the archiver updates an existing library in place, so the
    /// previous build's archive must be removed first: `ar crs` adds and
    /// replaces members but never drops one, which would keep the object
    /// of a source removed or renamed since; `lib /OUT:` always writes the
    /// library from scratch.
    #[must_use]
    #[verus_spec(updates => ensures updates == (self == Dialect::GnuLike))]
    pub fn archive_updates_in_place(self) -> bool {
        matches!(self, Dialect::GnuLike)
    }

    /// The compile rule's default. An edge can override it for a
    /// clang-cl depfile or a depfile translated by Cabin.
    #[must_use]
    #[verus_spec(deps =>
        ensures match deps {
            NinjaDeps::Gcc => self == Dialect::GnuLike,
            NinjaDeps::Msvc { prefix } => self == Dialect::Msvc
                && prefix@ == "Note: including file:"@,
        },
    )]
    pub fn ninja_deps(self) -> NinjaDeps {
        match self {
            Dialect::GnuLike => NinjaDeps::Gcc,
            // cl.exe prints each included header to stdout prefixed by
            // this string under `/showIncludes`, in the compiler UI
            // language; the Ninja run sets `VSLANG=1033` to get English.
            // On a mismatch Ninja records no header dependencies, so an
            // incremental build misses header edits; a clean build is
            // unaffected.
            Dialect::Msvc => NinjaDeps::Msvc {
                prefix: "Note: including file:",
            },
        }
    }

    /// What a response file this dialect's archiver and linker read
    /// starts with: MSVC tools read one as UTF-8 only after a byte order
    /// mark.
    #[must_use]
    #[verus_spec(header =>
        ensures header@ == if self == Dialect::Msvc { "\u{feff}"@ } else { ""@ },
    )]
    pub fn response_file_header(self) -> &'static str {
        match self {
            Dialect::GnuLike => "",
            Dialect::Msvc => "\u{feff}",
        }
    }

    /// Whether this dialect's archiver and linker need a response file's
    /// inputs on lines of their own: MSVC tools reject a line of 128 KiB
    /// or more (LNK1170), so a library of many objects cannot list them
    /// on one.  GCC, Clang, and `ar` read lines of any length.
    #[must_use]
    #[verus_spec(lines => ensures lines == (self == Dialect::Msvc))]
    pub fn response_file_input_lines(self) -> bool {
        matches!(self, Dialect::Msvc)
    }

    /// `args` spelled for a response file that `action`'s archiver or
    /// linker reads in their place, separated by spaces.  GCC, Clang,
    /// and `ar` split a response file at whitespace and honor quotes and
    /// backslash escapes, so every argument is spelled with each
    /// whitespace, quote, and backslash character backslash-escaped.
    /// MSVC tools split it like a command line, and so does `llvm-ar` 11
    /// or later on a Windows host: it follows the host's rules, where the
    /// Clang driver keeps GNU rules everywhere.  Neither form can carry a
    /// NUL.
    #[must_use]
    #[verus_spec(line =>
        ensures rsp_encodes(windows_rsp(self, *action, windows_host), args@, line@),
    )]
    pub fn response_file_args(
        self,
        action: &BuildAction,
        windows_host: bool,
        args: &[String],
    ) -> String {
        let windows =
            matches!(self, Dialect::Msvc) || self.llvm_ar_windows_quoting(action, windows_host);
        join_args(windows, args)
    }

    /// The option that goes before `@file` when `action`'s tool reads
    /// its arguments from a response file.  An `llvm-ar` given Windows
    /// quoting is told so explicitly: one whose version Cabin could not
    /// read is assumed to be LLVM 11 or later, and an older one, which
    /// knows no `--rsp-quoting`, then fails on the option instead of
    /// splitting the file with GNU rules.
    #[must_use]
    #[verus_spec(option =>
        ensures option == if self == Dialect::GnuLike && windows_rsp(self, *action, windows_host) {
            Some("--rsp-quoting=windows")
        } else {
            None
        },
    )]
    pub fn response_file_option(
        self,
        action: &BuildAction,
        windows_host: bool,
    ) -> Option<&'static str> {
        if self.llvm_ar_windows_quoting(action, windows_host) {
            Some("--rsp-quoting=windows")
        } else {
            None
        }
    }

    #[verus_spec(force =>
        ensures force == (self == Dialect::GnuLike && windows_rsp(self, *action, windows_host)),
    )]
    fn llvm_ar_windows_quoting(self, action: &BuildAction, windows_host: bool) -> bool {
        matches!(self, Dialect::GnuLike)
            && windows_host
            && matches!(action, BuildAction::Archive(archive) if archive.windows_rsp_quoting)
    }
}

/// Ninja's header-dependency discovery mode for a dialect's compile
/// and assemble rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[verus_verify]
pub enum NinjaDeps {
    /// `deps = gcc`, paired with a Makefile `depfile`.
    Gcc,
    /// `deps = msvc`, paired with the `/showIncludes` stdout `prefix`.
    Msvc {
        /// Value for Ninja's `msvc_deps_prefix`.
        prefix: &'static str,
    },
}

verus! {

/// Append one argument to `out`, quoted for a Windows command line.
///
/// An argument is emitted verbatim unless it is empty or contains a
/// space, tab, double-quote, or a character outside ASCII, which can be a
/// space for `cl` - so backslash-laden Windows paths like
/// `/FoC:\build\main.obj` pass through untouched, while
/// `C:\Program Files\…\cl.exe` is wrapped in double quotes.  Inside a
/// quoted argument, a run of N backslashes is doubled to 2N when it
/// precedes the closing quote, and becomes 2N+1 followed by the quote
/// when it precedes an embedded double-quote; elsewhere backslashes are
/// literal.
///
/// Verus proves it appends exactly `quoted(arg)`, and that the C
/// runtime's argument rules (`argv_model`) read that back as `arg`
/// when a space, tab, or the end of the command line follows it.
pub fn windows_quote_arg(arg: &str, out: &mut String)
    ensures
        final(out)@ == old(out)@ + quoted(arg@),
        reads_back(quoted(arg@), arg@),
{
    proof {
        lemma_quoted_reads_back(arg@);
    }
    if is_verbatim(arg) {
        out.push_str(arg);
        return;
    }
    out.push('"');
    proof {
        assert(arg@.skip(0) == arg@);
    }
    let mut backslashes = 0usize;
    for c in iter: arg.chars()
        invariant
            iter.seq() == arg@,
            backslashes <= iter.index(),
            out@ + body(arg@.skip(iter.index() as int), backslashes as nat) == old(out)@ + seq![
                '"',
            ] + body(arg@, 0),
    {
        proof {
            let i = iter.index() as int;
            assert(arg@[i] == c);
            assert(arg@.skip(i + 1) == arg@.skip(i).skip(1));
        }
        match c {
            '\\' => backslashes += 1,
            '"' => {
                // These backslashes precede a quote: escape each, then
                // the quote itself.
                push_backslashes(out, backslashes);
                push_backslashes(out, backslashes);
                proof {
                    lemma_rep_add('\\', backslashes as nat, backslashes as nat);
                    lemma_rep_push('\\', 2 * (backslashes as nat));
                }
                out.push('\\');
                out.push('"');
                backslashes = 0;
            }
            other => {
                push_backslashes(out, backslashes);
                backslashes = 0;
                out.push(other);
            }
        }
    }
    // Trailing backslashes precede the closing quote, so double them.
    push_backslashes(out, backslashes);
    push_backslashes(out, backslashes);
    proof {
        lemma_rep_add('\\', backslashes as nat, backslashes as nat);
        assert(arg@.skip(arg@.len() as int) == Seq::<char>::empty());
        assert(body(Seq::<char>::empty(), backslashes as nat) == rep(
            '\\',
            2 * (backslashes as nat),
        ) + seq!['"']);
    }
    out.push('"');
    assert(old(out)@ + (seq!['"'] + body(arg@, 0)) =~= old(out)@ + seq!['"'] + body(arg@, 0));
}

/// Whether `arg` is emitted as it is: not empty, and all ASCII without a
/// space, tab, or double-quote.
fn is_verbatim(arg: &str) -> (verbatim: bool)
    ensures
        verbatim == (arg@.len() > 0 && plain(arg@)),
{
    for c in iter: arg.chars()
        invariant
            iter.seq() == arg@,
            forall|i: int| 0 <= i < iter.index() ==> !special(#[trigger] arg@[i]),
    {
        if c == ' ' || c == '\t' || c == '"' || c > '\x7f' {
            assert(special(arg@[iter.index() as int]));
            return false;
        }
    }
    !arg.is_empty()
}

/// Append `n` backslashes.
fn push_backslashes(out: &mut String, n: usize)
    ensures
        final(out)@ == old(out)@ + rep('\\', n as nat),
{
    let ghost before = out@;
    for _ in it: 0..n
        invariant
            out@ == before + rep('\\', it.index() as nat),
    {
        proof {
            lemma_rep_push('\\', it.index() as nat);
        }
        out.push('\\');
    }
}

/// Append one argument to `out`, spelled for a GNU-style response file:
/// each whitespace, quote, and backslash character is backslash-escaped,
/// and an empty argument is `''`.
///
/// Verus proves it appends exactly `spelled(arg)`, and that the readers
/// of `gnu_model` give `arg` back when a separator or the end of the
/// input follows it, unless `arg` holds a newline and the reader drops
/// one after a backslash.
fn gnu_quote_arg(arg: &str, out: &mut String)
    ensures
        final(out)@ == old(out)@ + spelled(arg@),
        spelling_reads_back(arg@),
{
    proof {
        lemma_spelled_reads_back(arg@);
    }
    if arg.is_empty() {
        out.push_str("''");
        proof {
            reveal_strlit("''");
            assert(arg@ =~= Seq::<char>::empty());
        }
        return;
    }
    proof {
        assert(arg@.skip(0) == arg@);
    }
    for c in iter: arg.chars()
        invariant
            iter.seq() == arg@,
            out@ + spelled_chars(arg@.skip(iter.index() as int)) == old(out)@ + spelled_chars(
                arg@,
            ),
    {
        proof {
            let i = iter.index() as int;
            assert(arg@[i] == c);
            assert(arg@.skip(i + 1) == arg@.skip(i).skip(1));
            assert(spelled_chars(arg@.skip(i)) == esc(c) + spelled_chars(arg@.skip(i + 1)));
        }
        if is_escaped(c) {
            out.push('\\');
        }
        out.push(c);
    }
    proof {
        assert(arg@.skip(arg@.len() as int) == Seq::<char>::empty());
    };
}

/// Whether the GNU form puts a backslash before `c`.
fn is_escaped(c: char) -> (escape: bool)
    ensures
        escape == escaped(c),
{
    c == ' ' || c == '\t' || c == '\n' || c == '\x0b' || c == '\x0c' || c == '\r' || c == '\''
        || c == '"' || c == '\\'
}

/// The arguments' texts.
pub open spec fn arg_texts(args: Seq<String>) -> Seq<Seq<char>> {
    args.map_values(|a: String| a@)
}

/// How a response file spells `a`: the Windows form for `windows`, the
/// GNU form otherwise.
pub open spec fn rsp_part(windows: bool, a: Seq<char>) -> Seq<char> {
    if windows {
        quoted(a)
    } else {
        spelled(a)
    }
}

/// A response file's contents: the arguments spelled, one space between
/// them and nothing after the last.
pub open spec fn rsp_line(windows: bool, args: Seq<Seq<char>>) -> Seq<char>
    decreases args.len(),
{
    if args.len() == 0 {
        seq![]
    } else if args.len() == 1 {
        rsp_part(windows, args[0])
    } else {
        rsp_part(windows, args[0]) + seq![' '] + rsp_line(windows, args.skip(1))
    }
}

/// What one more argument adds to a response file.
proof fn lemma_rsp_line_push(windows: bool, args: Seq<Seq<char>>, x: Seq<char>)
    ensures
        rsp_line(windows, args.push(x)) == rsp_line(windows, args) + (if args.len() > 0 {
            seq![' ']
        } else {
            seq![]
        }) + rsp_part(windows, x),
    decreases args.len(),
{
    let t = args.push(x);
    if args.len() == 0 {
        assert(t =~= seq![x]);
        assert(t.len() == 1 && t[0] == x);
        assert(rsp_line(windows, t) == rsp_part(windows, x));
        assert(rsp_line(windows, args) == Seq::<char>::empty());
        assert(Seq::<char>::empty() + seq![] + rsp_part(windows, x) =~= rsp_part(windows, x));
    } else if args.len() == 1 {
        assert(t.skip(1) =~= seq![x]);
        assert(t[0] == args[0]);
        assert(rsp_line(windows, t.skip(1)) == rsp_part(windows, x));
        assert(rsp_line(windows, args) == rsp_part(windows, args[0]));
    } else {
        assert(t.skip(1) =~= args.skip(1).push(x));
        lemma_rsp_line_push(windows, args.skip(1), x);
        assert(t[0] == args[0]);
        assert(rsp_part(windows, args[0]) + seq![' '] + (rsp_line(windows, args.skip(1)) + seq![
            ' ',
        ] + rsp_part(windows, x)) =~= (rsp_part(windows, args[0]) + seq![' '] + rsp_line(
            windows,
            args.skip(1),
        )) + seq![' '] + rsp_part(windows, x));
    }
}

/// The reader for the supplied action. GNU linkers keep GNU quoting
/// even when the host launches commands with Windows quoting.
pub open spec fn windows_rsp(dialect: Dialect, action: BuildAction, windows_host: bool) -> bool {
    match dialect {
        Dialect::Msvc => true,
        Dialect::GnuLike => match action {
            BuildAction::Archive(archive) => windows_host && archive.windows_rsp_quoting,
            _ => false,
        },
    }
}

/// Exact spelling and recovery under the corresponding reader model.
pub open spec fn rsp_encodes(windows: bool, args: Seq<String>, out: Seq<char>) -> bool {
    &&& out == rsp_line(windows, arg_texts(args))
    &&& windows ==> splits_to(out, arg_texts(args))
    &&& !windows ==> forall|sep: Set<char>, drop_nl: bool, drop_empty: bool|
        separators(sep) && (drop_nl ==> forall|i: int|
            0 <= i < args.len() ==> !(#[trigger] args[i]@).contains('\n')) && (drop_empty
            ==> forall|i: int| 0 <= i < args.len() ==> (#[trigger] args[i]@).len() > 0)
            ==> split(sep, drop_nl, drop_empty, out) == arg_texts(args)
}

/// `args` spelled for a response file or a Windows command line, in
/// the Windows form or the GNU form, separated by spaces.
///
/// Verus proves it returns `rsp_line`.  The Windows form splits back
/// into `args` under the C runtime's rules (`splits_to`).  The GNU form
/// splits back into `args` under the readers of `gnu_model`, for every
/// set of separators, when the arguments hold no newline if the reader
/// drops a newline after a backslash, and none is empty if the reader
/// drops empty tokens.
pub fn join_args(windows: bool, args: &[String]) -> (out: String)
    ensures
        rsp_encodes(windows, args@, out@),
{
    let mut out = String::new();
    let mut i = 0;
    while i < args.len()
        invariant
            i <= args.len(),
            out@ == rsp_line(windows, arg_texts(args@).take(i as int)),
        decreases args.len() - i,
    {
        let arg = &args[i];
        proof {
            let all = arg_texts(args@);
            assert(all.take(i as int + 1) =~= all.take(i as int).push(args@[i as int]@));
            lemma_rsp_line_push(windows, all.take(i as int), args@[i as int]@);
            assert(all[i as int] == args@[i as int]@);
        }
        if i > 0 {
            out.push(' ');
        }
        if windows {
            windows_quote_arg(arg, &mut out);
        } else {
            gnu_quote_arg(arg, &mut out);
        }
        i += 1;
    }
    proof {
        let all = arg_texts(args@);
        assert(all.take(args.len() as int) =~= all);
        if windows {
            lemma_joined_splits(all);
        } else {
            assert(rsp_line(false, all) == gnu_line(all)) by {
                lemma_rsp_line_is_gnu(all);
            }
            assert forall|sep: Set<char>, drop_nl: bool, drop_empty: bool|
                separators(sep) && (drop_nl ==> forall|i: int|
                    0 <= i < args@.len() ==> !(#[trigger] args@[i]@).contains('\n')) && (
                drop_empty ==> forall|i: int|
                    0 <= i < args@.len() ==> (#[trigger] args@[i]@).len() > 0) implies split(
                sep,
                drop_nl,
                drop_empty,
                out@,
            ) == all by {
                assert forall|j: int| 0 <= j < all.len() implies (!drop_nl || !(
                #[trigger] all[j]).contains('\n')) && (!drop_empty || all[j].len() > 0) by {
                    assert(all[j] == args@[j]@);
                }
                lemma_line_splits(sep, drop_nl, drop_empty, all);
            }
        }
    }
    out
}

/// The command line `windows_quote_arg` builds from `args`, joined by
/// single spaces, splits back into exactly `args`.
proof fn lemma_joined_splits(args: Seq<Seq<char>>)
    ensures
        splits_to(rsp_line(true, args), args),
    decreases args.len(),
{
    if args.len() > 0 {
        let q = quoted(args[0]);
        lemma_quoted_reads_back(args[0]);
        if args.len() == 1 {
            assert(rsp_line(true, args) == q);
            assert(q + Seq::<char>::empty() =~= q);
            assert(read(q + Seq::<char>::empty()) == (args[0], q.len()));
        } else {
            let rest = seq![' '] + rsp_line(true, args.skip(1));
            assert(rsp_line(true, args) =~= q + rest);
            assert(is_blank(rest[0]));
            assert(read(q + rest) == (args[0], q.len()));
            assert((q + rest).skip((q.len() + 1) as int) =~= rsp_line(true, args.skip(1)));
            lemma_joined_splits(args.skip(1));
        }
    }
}

proof fn lemma_rsp_line_is_gnu(args: Seq<Seq<char>>)
    ensures
        rsp_line(false, args) == gnu_line(args),
    decreases args.len(),
{
    if args.len() > 1 {
        lemma_rsp_line_is_gnu(args.skip(1));
    }
}

// Concrete command lines, so that a wrong `rsp_line` or `splits_to`
// cannot hide behind the general statement.

proof fn lemma_rsp_examples()
    ensures
        rsp_line(true, seq![]) == Seq::<char>::empty(),
        rsp_line(true, seq![seq!['a'], seq!['b', ' ', 'c']]) == seq![
            'a', ' ', '"', 'b', ' ', 'c', '"',
        ],
        rsp_line(true, seq![seq![], seq![]]) == seq!['"', '"', ' ', '"', '"'],
        rsp_line(false, seq![seq!['a'], seq![], seq!['b', ' ']]) == seq![
            'a', ' ', '\'', '\'', ' ', 'b', '\\', ' ',
        ],
{
    reveal_with_fuel(rsp_line, 4);
    reveal_with_fuel(body, 8);
    reveal_with_fuel(rep, 4);
    reveal_with_fuel(spelled_chars, 4);
    let a = seq!['a'];
    assert(plain(a)) by {
        assert forall|i: int| 0 <= i < 1 implies !special(#[trigger] a[i]) by {}
    }
}

proof fn lemma_split_example()
    ensures
        splits_to(seq!['a', ' ', '"', 'b', ' ', 'c', '"'], seq![seq!['a'], seq!['b', ' ', 'c']]),
{
    lemma_rsp_examples();
    lemma_joined_splits(seq![seq!['a'], seq!['b', ' ', 'c']]);
}

proof fn lemma_non_splits()
    ensures
        !splits_to(seq!['a', ' ', ' ', 'b'], seq![seq!['a'], seq!['b']]),
        !splits_to(seq!['a', ' '], seq![seq!['a']]),
{
    reveal_with_fuel(splits_to, 4);
    reveal_with_fuel(scan, 12);
}

} // verus!

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ArchiveAction;

    #[test]
    fn an_archiver_with_windows_quoting_reads_a_response_file_like_a_command_line_on_windows() {
        let archive = |windows_rsp_quoting| {
            BuildAction::Archive(ArchiveAction {
                archiver: "llvm-ar".into(),
                windows_rsp_quoting,
                output: "lib.a".into(),
                inputs: vec![],
                description: String::new(),
            })
        };
        let args = ["crs".to_owned(), r"C:\a b\x.o".to_owned()];
        let gnu = r"crs C:\\a\ b\\x.o";
        let windows = r#"crs "C:\a b\x.o""#;
        for (windows_rsp_quoting, windows_host, expected, option) in [
            (true, true, windows, Some("--rsp-quoting=windows")),
            (true, false, gnu, None),
            (false, true, gnu, None),
        ] {
            let context = format!(
                "Windows quoting: {windows_rsp_quoting}, on a Windows host: {windows_host}"
            );
            let archive = archive(windows_rsp_quoting);
            assert_eq!(
                Dialect::GnuLike.response_file_args(&archive, windows_host, &args),
                expected,
                "{context}"
            );
            assert_eq!(
                Dialect::GnuLike.response_file_option(&archive, windows_host),
                option,
                "{context}"
            );
        }
        // `lib.exe` reads its response file like a command line on its own.
        for windows_host in [false, true] {
            assert_eq!(
                Dialect::Msvc.response_file_args(&archive(true), windows_host, &args),
                windows
            );
            assert_eq!(
                Dialect::Msvc.response_file_option(&archive(true), windows_host),
                None
            );
        }
    }

    #[test]
    fn msvc_compiler_selects_msvc_dialect() {
        assert_eq!(
            Dialect::from_compiler_kind(CompilerKind::Msvc),
            Dialect::Msvc
        );
    }

    #[test]
    fn clang_cl_selects_msvc_dialect() {
        // `clang-cl` is Clang under the hood but speaks the MSVC
        // command line, so it must drive the MSVC dialect.
        assert_eq!(
            Dialect::from_compiler_kind(CompilerKind::ClangCl),
            Dialect::Msvc
        );
    }

    #[test]
    fn gcc_clang_unknown_select_gnu_dialect() {
        for kind in [
            CompilerKind::Clang,
            CompilerKind::AppleClang,
            CompilerKind::Gcc,
            CompilerKind::Unknown,
        ] {
            assert_eq!(Dialect::from_compiler_kind(kind), Dialect::GnuLike);
        }
    }

    #[test]
    fn masm_requires_the_cl_driver_beside_the_assembler() {
        for spelling in ["cl", "Cl.exe", "CL.EXE", "cL"] {
            let compiler = Utf8Path::new("bin").join(spelling);
            assert_eq!(
                Dialect::Msvc.assembler(AssemblySyntax::Masm, &compiler),
                Some(Utf8Path::new("bin").join("ml64.exe"))
            );
        }
        for name in ["clang-cl.exe", "cl.wrapper.exe", "clx.exe"] {
            assert_eq!(
                Dialect::Msvc.assembler(AssemblySyntax::Masm, Utf8Path::new(name)),
                None
            );
        }
    }

    #[test]
    fn artifact_names_follow_the_dialect() {
        assert_eq!(Dialect::GnuLike.object_extension(), "o");
        assert_eq!(Dialect::Msvc.object_extension(), "obj");

        assert_eq!(Dialect::GnuLike.static_library_name("greet"), "libgreet.a");
        assert_eq!(Dialect::Msvc.static_library_name("greet"), "greet.lib");

        let linux = TargetPlatform::from_triple("x86_64-unknown-linux-gnu").unwrap();
        let mingw = TargetPlatform::from_triple("x86_64-w64-mingw32").unwrap();
        assert_eq!(Dialect::GnuLike.executable_name("app", &linux), "app");
        assert_eq!(Dialect::GnuLike.executable_name("app", &mingw), "app.exe");
        let msvc = TargetPlatform::from_triple("x86_64-pc-windows-msvc").unwrap();
        assert_eq!(Dialect::Msvc.executable_name("app", &msvc), "app.exe");

        let macos = TargetPlatform::from_triple("aarch64-apple-darwin").unwrap();
        let ios = TargetPlatform::from_triple("arm64-apple-ios17.0-simulator").unwrap();
        for (dialect, platform, shared, import, plugin) in [
            (Dialect::GnuLike, &linux, "libz.so", None, "z.so"),
            (Dialect::GnuLike, &macos, "libz.dylib", None, "z.so"),
            (Dialect::GnuLike, &ios, "libz.dylib", None, "z.so"),
            (
                Dialect::GnuLike,
                &mingw,
                "libz.dll",
                Some("libz.dll.a"),
                "z.dll",
            ),
            (Dialect::Msvc, &msvc, "z.dll", Some("z.lib"), "z.dll"),
        ] {
            assert_eq!(dialect.shared_library_name("z", platform), shared);
            assert_eq!(
                dialect.import_library_name("z", platform).as_deref(),
                import
            );
            assert_eq!(dialect.plugin_name("z", platform), plugin);
        }
    }

    #[test]
    fn ninja_deps_mode_follows_the_dialect() {
        assert_eq!(Dialect::GnuLike.assemble_deps(), Some(NinjaDeps::Gcc));
        assert_eq!(Dialect::Msvc.assemble_deps(), None);
        assert_eq!(Dialect::GnuLike.ninja_deps(), NinjaDeps::Gcc);
        assert_eq!(
            Dialect::Msvc.ninja_deps(),
            NinjaDeps::Msvc {
                prefix: "Note: including file:"
            }
        );
    }

    #[test]
    fn windows_quote_doubles_trailing_backslashes_before_closing_quote() {
        // A trailing backslash inside a quoted arg would escape the
        // closing quote, so a run of N is doubled to 2N.
        let mut out = String::new();
        windows_quote_arg(r"C:\dir with space\", &mut out);
        assert_eq!(out, "\"C:\\dir with space\\\\\"");
    }

    #[test]
    fn windows_quote_wraps_an_argument_with_a_unicode_space() {
        let mut out = String::new();
        windows_quote_arg("/Dx=a\u{3000}/b", &mut out);
        assert_eq!(out, "\"/Dx=a\u{3000}/b\"");
    }

    #[test]
    fn windows_quote_escapes_embedded_quote_and_its_backslashes() {
        // An embedded `"` and the run of N backslashes before it become
        // 2N+1 backslashes and the quote.
        let mut zero = String::new();
        windows_quote_arg(r#"a "b"#, &mut zero); // no backslash before the quote
        assert_eq!(zero, "\"a \\\"b\"");

        let mut one = String::new();
        windows_quote_arg(r#"a\"b"#, &mut one); // one backslash before the quote
        assert_eq!(one, "\"a\\\\\\\"b\"");
    }
}
