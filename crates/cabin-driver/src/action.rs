//! Semantic build-action IR.
//!
//! The planner emits these action specs; the [`crate::lower()`] layer
//! turns them into concrete command argv for a specific
//! [`crate::Dialect`], but for a [`CollateAction`], which the backend
//! runs itself.  They record *intent* (optimization level, debug
//! info, defines, include directories, the source language) and each
//! dialect spells it (`-O2` vs `/O2`, `-o` vs `/Fo`, …).  Raw flags,
//! such as [`CompileArguments::extra_flags`], are already spelled for
//! the build's dialect.

use crate::trusted::path_str;
#[cfg(verus_only)]
use crate::trusted::path_text;
use camino::{Utf8Path, Utf8PathBuf};
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::argv_model::quoted;
use cabin_core::{FpContract, InstructionSet, LanguageStandard, OptLevel, Sysroot};

/// A single semantic build step.
///
/// The concrete command argv is produced later, not stored here.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub enum BuildAction {
    /// Compile (or syntax-check) one C/C++ translation unit.
    Compile(CompileAction),
    /// Assemble one assembly source.
    Assemble(AssembleAction),
    /// Archive object files into a static library.
    Archive(ArchiveAction),
    /// Link object files and libraries into an executable or a
    /// shared library.
    Link(LinkAction),
    /// Work out, from the scans of a target's C++ sources, the order
    /// they compile in and the module files each compile reads.
    Collate(CollateAction),
}

/// What a compile action should produce.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub enum CompileMode {
    /// Normal compile: emit the object file at [`CompileAction::object`].
    Object,
    /// Write one header unit to `object`.
    HeaderUnit {
        /// The source is a name for the compiler to find by angle-bracket
        /// lookup.
        system: bool,
        /// The object file MSVC also writes, which a program that imports
        /// the unit links.
        linked: Option<Utf8PathBuf>,
    },
    /// Syntax/semantic check only (`cabin check`): emit no object.
    SyntaxOnly {
        /// Stamp file written on a successful check, in place of the
        /// object.
        stamp: Utf8PathBuf,
    },
    /// Compile nothing: report the C++ modules the translation unit
    /// declares and imports, in the P1689 format.
    Scan {
        /// The file the report is written to.
        report: Utf8PathBuf,
        /// The program that scans in the compiler's place
        /// (`clang-scan-deps`); `None` when the compiler scans.
        scanner: Option<Utf8PathBuf>,
    },
    /// Precompile a header for the compiles that read it
    /// ([`PchUse::Binary`]).  The source is the header itself for
    /// [`PchFormat::Clang`]; for GCC, a file Cabin writes
    /// ([`PchFormat::source`]) that the header is forced into, since
    /// GCC before 15 warns of a `#pragma once` in its main file; for
    /// [`PchFormat::Msvc`], the [`PrecompiledHeader::stub`], whose
    /// object the target links like any other.
    Precompile(Box<PrecompiledHeader>),
}

/// A header precompiled once for those of a target's compiles that
/// share every flag.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct PrecompiledHeader {
    pub format: PchFormat,
    /// The header, as the target declares it, made absolute.
    pub header: Utf8PathBuf,
    /// What a compile reads: GCC's `.gch`, Clang's or MSVC's `.pch`.
    pub artifact: Utf8PathBuf,
    /// The file Cabin writes ([`PchFormat::stub`]) beside the
    /// artifact: for GCC, the header the compiles include, which GCC
    /// replaces with the `.gch` of its name; for MSVC, the source
    /// the precompile compiles.
    pub stub: Option<Utf8PathBuf>,
}

/// How a compiler family precompiles a header.  None reads another's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[verus_verify]
pub enum PchFormat {
    Gcc,
    Clang,
    Msvc,
}

/// A source that a precompile forces its header into.
#[verus_verify]
const FORCED: &str = "/* Cabin precompiles the header forced into this file. */\n";

impl PchFormat {
    /// The content of [`PrecompiledHeader::stub`].  GCC includes the
    /// header itself when it cannot use the `.gch`, having said why
    /// under `-Winvalid-pch`: this one stops the compile there.
    #[must_use]
    pub const fn stub(self) -> Option<&'static str> {
        match self {
            Self::Gcc => Some(
                "#error \"GCC did not use the precompiled header Cabin built for this compile; the warning above says why\"\n",
            ),
            Self::Clang => None,
            Self::Msvc => Some(FORCED),
        }
    }

    /// The content of the source a precompile compiles, where Cabin
    /// writes it apart from the stub: GCC's.
    #[must_use]
    #[verus_spec(text => ensures text.is_some() == (self == Self::Gcc))]
    pub const fn source(self) -> Option<&'static str> {
        match self {
            Self::Gcc => Some(FORCED),
            Self::Clang | Self::Msvc => None,
        }
    }
}

/// How a compile reads its target's precompiled header.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub enum PchUse {
    /// The precompiled form.
    Binary(Box<PrecompiledHeader>),
    /// The header, included ahead of the source: what a check and a
    /// compilation database see.
    Text(Utf8PathBuf),
}

/// Compile one translation unit.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct CompileAction {
    /// Effective language standard for this translation unit.  Also
    /// determines the source language (`standard.language()`), which
    /// selects the rule / lowered action kind, `/EHsc`,
    /// `/Zc:__cplusplus`, and the `/Tp` / `/Tc` source-language flag
    /// on MSVC.
    pub standard: LanguageStandard,
    /// Whether this translation unit compiles with GNU language
    /// extensions.  Strictly per-target: two compiles in one build
    /// may differ in both level and this flag.  The GNU/Clang
    /// lowering spells the standard `-std=gnu…` instead of
    /// `-std=c…`; the MSVC lowering refuses the flag (`cl.exe` has
    /// no GNU dialect mode), which the planner records as a violation.
    pub gnu_extensions: bool,
    /// Absolute input path or, for a system header unit, the lookup name.
    pub source: Utf8PathBuf,
    /// Object or header unit the normal build produces. Retained even in
    /// [`CompileMode::SyntaxOnly`] so the stamp lives beside it and
    /// the workspace-scope filter in `cabin check` can match on it.
    pub object: Utf8PathBuf,
    /// What this invocation produces.
    pub mode: CompileMode,
    /// Header-dependency tracking file.  `Some` requests dependency
    /// discovery for this compile: the GNU/Clang lowering writes a
    /// Makefile depfile here (`-MD -MF <depfile>`); the MSVC lowering
    /// emits `/showIncludes` instead, unless [`Self::clang_depfile`].
    pub depfile: Option<Utf8PathBuf>,
    /// On the MSVC dialect, whether `clang-cl` writes [`Self::depfile`]
    /// (`/clang:-MD`) in place of `/showIncludes`, whose headers Ninja's
    /// `deps = msvc` drops when their path names `Program Files` or
    /// `Microsoft Visual Studio`, as the Windows SDK's and MSVC's do.
    /// Ignored by the GNU/Clang dialect, which always writes one.
    pub clang_depfile: bool,
    /// Separate response path reserved for a clang-cl module command.
    /// Unlike cl, the scanner writes the depfile even on long commands.
    pub module_response: Option<Utf8PathBuf>,
    /// On the MSVC dialect, whether the compiler is `clang-cl` rather
    /// than `cl`, which spell [`CompileArguments::instruction_sets`]
    /// differently.  Unlike [`Self::clang_depfile`], which the planner
    /// leaves off under a compiler wrapper and in the compilation
    /// database, it holds for every compile `clang-cl` runs.  Ignored by
    /// the GNU/Clang dialect.
    pub clang_cl: bool,
    /// Compiler driver executable.
    pub compiler: Utf8PathBuf,
    /// Platform triple a Clang-family driver builds for, spelled
    /// `--target=<triple>` right after the driver; `None` keeps the
    /// driver's default.  Set only on the GNU/Clang dialect.
    pub target: Option<String>,
    /// Sysroot spelled right after the target; `None` keeps the
    /// driver's default.  Set only on the GNU/Clang dialect.
    pub sysroot: Option<Sysroot>,
    /// Optional compiler wrapper (e.g. `ccache`) prepended to
    /// the *run* command by lowering.  Never affects
    /// `compile_commands.json`, which records the underlying compiler
    /// so IDE tooling sees the real driver.
    pub compiler_wrapper: Option<Utf8PathBuf>,
    /// Semantic compile arguments (optimization, defines, includes).
    pub arguments: CompileArguments,
    /// Set on a C++ compile whose target declares or imports C++
    /// modules.
    pub modules: Option<Box<ModuleCompile>>,
    /// Compiled header units in direct import order, also read by a scan.
    pub header_units: Vec<Utf8PathBuf>,
    /// Set when GCC compiles or reads header units, and when MSVC reads any.
    pub header_map: Option<Box<HeaderMap>>,
    /// Set on a compile its target's precompiled header prefixes.
    pub pch: Option<PchUse>,
    /// The files that the raw flags of [`Self::arguments`] name, for each
    /// name a stamp that says what is there, and stamps of the directories
    /// that the compile searches.  Ninja compiles again when one changes.
    pub flag_files: Vec<Utf8PathBuf>,
    /// Human-readable description for build output (`CXX foo.o`,
    /// `CHECK foo.o`).
    pub description: String,
}

/// Where GCC or MSVC finds the header units of one compile. Clang gets
/// their paths alone, but these look up a unit by the path of its header.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct HeaderMap {
    /// The file with [`Self::text`], which the Ninja writer writes.
    pub file: Utf8PathBuf,
    /// The path of a header and that of its compiled unit. A header
    /// has a row for each path the compiler may know it by.
    pub rows: Vec<(Utf8PathBuf, Utf8PathBuf)>,
}

/// How a compile takes part in a build of C++ modules.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct ModuleCompile {
    /// The compiler family, which decides the flags.
    pub format: ModuleFormat,
    /// The compiled module interface the compile also writes, when
    /// other sources import this one: a module interface unit or a
    /// partition ([`ModuleFormat::interface_path`]).
    pub interface: Option<Utf8PathBuf>,
    /// The file the target's [`CollateAction`] writes for this
    /// compile ([`ModuleFormat::map`]).
    pub map: Utf8PathBuf,
    /// The Ninja dyndep file the same collation writes, which names
    /// the module files this compile reads and writes.
    pub dyndep: Utf8PathBuf,
}

/// How a toolchain builds C++ modules.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct ModuleSupport {
    pub format: ModuleFormat,
    /// [`CompileMode::Scan::scanner`].
    pub scanner: Option<Utf8PathBuf>,
    /// The C++ compiler a scan names to the scanner, when not the one
    /// the compile names.  `clang-scan-deps` finds Clang's resource and
    /// configuration directories from the compiler's path as written,
    /// where Clang finds them from the file it is, so a link such as
    /// Homebrew's `opt/llvm/bin/clang++` leaves the scan without the
    /// headers the compile finds.
    pub scan_compiler: Option<Utf8PathBuf>,
}

/// The interface and module map format a compiler reads. Both LLVM
/// drivers use PCMs, but consume different response file quoting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[verus_verify]
pub enum ModuleFormat {
    Clang,
    ClangCl,
    Gcc,
    Msvc,
}

#[verus_verify]
impl ModuleFormat {
    /// Stable name, for the request a collation reads.
    #[must_use]
    #[verus_spec(name =>
        ensures name@ == match self {
            Self::Clang => "clang"@,
            Self::ClangCl => "clang-cl"@,
            Self::Gcc => "gcc"@,
            Self::Msvc => "msvc"@,
        },
    )]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Clang => "clang",
            Self::ClangCl => "clang-cl",
            Self::Gcc => "gcc",
            Self::Msvc => "msvc",
        }
    }

    /// The inverse of [`Self::as_str`].
    #[must_use]
    #[verus_spec(format =>
        ensures format == if name@ == "clang"@ {
            Some(Self::Clang)
        } else if name@ == "clang-cl"@ {
            Some(Self::ClangCl)
        } else if name@ == "gcc"@ {
            Some(Self::Gcc)
        } else if name@ == "msvc"@ {
            Some(Self::Msvc)
        } else {
            None
        },
    )]
    pub fn from_name(name: &str) -> Option<Self> {
        if name == Self::Clang.as_str() {
            Some(Self::Clang)
        } else if name == Self::ClangCl.as_str() {
            Some(Self::ClangCl)
        } else if name == Self::Gcc.as_str() {
            Some(Self::Gcc)
        } else if name == Self::Msvc.as_str() {
            Some(Self::Msvc)
        } else {
            None
        }
    }

    /// Suffix of the compiled interface, appended to the whole object name.
    #[must_use]
    #[verus_spec(suffix =>
        ensures suffix@ == match self {
            Self::Clang | Self::ClangCl => ".pcm"@,
            Self::Gcc => ".gcm"@,
            Self::Msvc => ".ifc"@,
        },
    )]
    pub const fn interface_suffix(self) -> &'static str {
        match self {
            Self::Clang | Self::ClangCl => ".pcm",
            Self::Gcc => ".gcm",
            Self::Msvc => ".ifc",
        }
    }
}

impl ModuleFormat {
    /// The compiled module interface the compile of an importable
    /// source writes beside `object`.
    #[must_use]
    pub fn interface_path(self, object: &Utf8Path) -> Utf8PathBuf {
        Utf8PathBuf::from(format!("{object}{}", self.interface_suffix()))
    }
}

verus! {

pub open spec fn clang_escape(c: char) -> Seq<char> {
    if c == '\\' || c == '"' { seq!['\\', c] } else { seq![c] }
}

pub open spec fn clang_argument(arg: Seq<char>) -> Seq<char> {
    seq!['"'] + arg.flat_map(|c| clang_escape(c)) + seq!['"', '\n']
}

// clang-cl uses Windows rules even for the module map. A doubled
// backslash in the middle of a path would survive as two separators.
fn clang_map_arg(arg: &str, out: &mut String, cl: bool)
    ensures final(out)@ == old(out)@ + if cl {
        quoted(arg@) + seq!['\n']
    } else {
        clang_argument(arg@)
    },
{
    if cl {
        crate::windows_quote_arg(arg, out);
        out.push('\n');
        return;
    }
    out.push('"');
    for c in chars: arg.chars()
        invariant
            chars.seq() == arg@,
            out@ == old(out)@ + seq!['"']
                + arg@.take(chars.index() as int).flat_map(|ch| clang_escape(ch)),
    {
        proof {
            arg@.lemma_flat_map_take_append(|ch| clang_escape(ch), chars.index() as int);
            assert(c == arg@[chars.index() as int]);
        }
        if c == '\\' || c == '"' {
            out.push('\\');
        }
        out.push(c);
    }
    assert(arg@.take(arg@.len() as int) =~= arg@);
    out.push('"');
    out.push('\n');
}

pub open spec fn map_header(
    format: ModuleFormat, declares: Option<(&str, &str)>, internal: bool,
) -> Seq<char> {
    let header = if format is Msvc { "\u{feff}"@ } else { seq![] };
    header + match declares {
        None => seq![],
        Some((name, path)) => match format {
            ModuleFormat::Clang => clang_argument("-fmodule-output="@ + path@),
            ModuleFormat::ClangCl => quoted("-fmodule-output="@ + path@) + seq!['\n'],
            ModuleFormat::Gcc => name@ + seq![' '] + path@ + seq!['\n'],
            ModuleFormat::Msvc => (if internal { "/internalPartition "@ } else { "/interface "@ })
                + "/ifcOutput "@ + quoted(path@) + seq!['\n'],
        },
    }
}

/// The line of a [`HeaderMap`] for one of its rows.
pub open spec fn header_line(
    dialect: crate::Dialect, row: (Utf8PathBuf, Utf8PathBuf),
) -> Seq<char> {
    let (header, unit) = (path_text(row.0), path_text(row.1));
    match dialect {
        crate::Dialect::GnuLike => header + seq![' '] + unit + seq!['\n'],
        crate::Dialect::Msvc =>
            "/headerUnit "@ + quoted(header + seq!['='] + unit) + seq!['\n'],
    }
}

impl HeaderMap {
    /// What the compiler reads: GCC the format of a named module's map,
    /// and MSVC a response file.
    #[must_use]
    pub fn text(&self, dialect: crate::Dialect) -> (out: String)
        ensures
            out@ == (if dialect is Msvc { "\u{feff}"@ } else { ""@ })
                + self.rows@.flat_map(|row| header_line(dialect, row)),
    {
        let mut out = dialect.response_file_header().to_owned();
        let ghost start = out@;
        assert(out@ =~= start + self.rows@.take(0).flat_map(|row| header_line(dialect, row)));
        for row in rows: &self.rows
            invariant
                out@ == start
                    + self.rows@.take(rows.index()).flat_map(|row| header_line(dialect, row)),
        {
            proof {
                self.rows@.lemma_flat_map_take_append(
                    |row| header_line(dialect, row), rows.index());
            }
            let ghost before = out@;
            let mut line = path_str(&row.0).to_owned();
            match dialect {
                crate::Dialect::GnuLike => {
                    line.push(' ');
                    line.push_str(path_str(&row.1));
                    out.push_str(&line);
                }
                crate::Dialect::Msvc => {
                    line.push('=');
                    line.push_str(path_str(&row.1));
                    assert(line@ =~= path_text(row.0) + seq!['='] + path_text(row.1));
                    out.push_str("/headerUnit ");
                    crate::windows_quote_arg(&line, &mut out);
                }
            }
            out.push('\n');
            assert(out@ =~= before + header_line(dialect, *row));
        }
        assert(self.rows@.take(self.rows@.len() as int) =~= self.rows@);
        out
    }
}

pub open spec fn map_import(format: ModuleFormat, import: (&str, &str)) -> Seq<char> {
    let arg = import.0@ + seq!['='] + import.1@;
    match format {
        ModuleFormat::Clang => clang_argument("-fmodule-file="@ + arg),
        ModuleFormat::ClangCl => quoted("-fmodule-file="@ + arg) + seq!['\n'],
        ModuleFormat::Gcc => import.0@ + seq![' '] + import.1@ + seq!['\n'],
        ModuleFormat::Msvc => "/reference "@ + quoted(arg) + seq!['\n'],
    }
}

impl ModuleFormat {
    /// The module file the source declares, followed by every direct and
    /// transitive import. P1689 marks internal partitions as non-interfaces.
    ///
    /// Verus checks the file contents. The Windows test
    /// `msvc_rescans_imports_and_builds_internal_partitions` checks that
    /// cl reads each line as Windows arguments in a UTF-8 file with a BOM.
    #[must_use]
    pub fn map(
        self,
        declares: Option<(&str, &str)>,
        internal_partition: bool,
        imports: &[(&str, &str)],
    ) -> (out: String)
        ensures
            out@ == map_header(self, declares, internal_partition)
                + imports@.flat_map(|import| map_import(self, import)),
    {
        let mut out = match self {
            Self::Msvc => crate::Dialect::Msvc.response_file_header().to_owned(),
            _ => String::new(),
        };
        if let Some((name, path)) = declares {
            match self {
                Self::Clang | Self::ClangCl => {
                    let mut arg = "-fmodule-output=".to_owned();
                    arg.push_str(path);
                    clang_map_arg(&arg, &mut out, matches!(self, Self::ClangCl));
                }
                Self::Gcc => {
                    out.push_str(name);
                    out.push(' ');
                    out.push_str(path);
                    out.push('\n');
                }
                Self::Msvc => {
                    out.push_str(if internal_partition { "/internalPartition " } else { "/interface " });
                    out.push_str("/ifcOutput ");
                    crate::windows_quote_arg(path, &mut out);
                    out.push('\n');
                }
            }
        }
        assert(out@ =~= map_header(self, declares, internal_partition));
        for import in refs: imports
            invariant
                out@ == map_header(self, declares, internal_partition)
                    + imports@.take(refs.index()).flat_map(|item| map_import(self, item)),
        {
            proof {
                imports@.lemma_flat_map_take_append(|item| map_import(self, item), refs.index());
            }
            let ghost before = out@;
            let mut arg = match self {
                Self::Clang | Self::ClangCl => "-fmodule-file=".to_owned(),
                _ => String::new(),
            };
            arg.push_str(import.0);
            arg.push(if matches!(self, Self::Gcc) { ' ' } else { '=' });
            arg.push_str(import.1);
            match self {
                Self::Clang | Self::ClangCl => {
                    assert(arg@ =~= "-fmodule-file="@ + (import.0@ + seq!['='] + import.1@));
                    clang_map_arg(&arg, &mut out, matches!(self, Self::ClangCl));
                }
                Self::Gcc => {
                    out.push_str(&arg);
                    out.push('\n');
                }
                Self::Msvc => {
                    assert(arg@ =~= import.0@ + seq!['='] + import.1@);
                    out.push_str("/reference ");
                    crate::windows_quote_arg(&arg, &mut out);
                    out.push('\n');
                }
            }
            assert(out@ =~= before + map_import(self, *import));
        }
        assert(imports@.take(imports@.len() as int) =~= imports@);
        out
    }
}

} // verus!

/// Collate the scans of one target's C++ sources
/// ([`CompileMode::Scan`]).
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct CollateAction {
    /// The target (`package:target`) or the toolchain's private `std` provider.
    pub target: String,
    /// The compiler family the sources compile with.
    pub format: ModuleFormat,
    /// The `-std` the sources compile with.  A module and its
    /// importers must agree on it.
    pub standard: String,
    /// The target's scanned sources.
    pub units: Vec<CollateUnit>,
    /// The [`Self::table`] of every target this one depends on that
    /// declares modules, and whether this target may import them: it
    /// sees a dependency's modules as it sees its headers.
    pub dependencies: Vec<(Utf8PathBuf, bool)>,
    /// Output: the Ninja dyndep file of the target's compiles.
    pub dyndep: Utf8PathBuf,
    /// Output: the modules the target declares, for its dependents'
    /// collations.
    pub table: Utf8PathBuf,
    /// Human-readable description (`MODULES app`).
    pub description: String,
}

/// One scanned source of a [`CollateAction`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct CollateUnit {
    /// The source, as diagnostics name it.
    pub source: Utf8PathBuf,
    /// The scan's report.
    pub scan: Utf8PathBuf,
    /// What the source's compile edge writes: the object, or a
    /// check's stamp.
    pub output: Utf8PathBuf,
    /// Output: the compile's [`ModuleCompile::map`].
    pub map: Utf8PathBuf,
    /// The compile's [`ModuleCompile::interface`].
    pub interface: Option<Utf8PathBuf>,
    /// With GCC, the compile's [`HeaderMap::rows`], which belong in its one
    /// map. The scan reports these headers as if they were modules.
    pub headers: Vec<(Utf8PathBuf, Utf8PathBuf)>,
}

/// Semantic arguments for a compile, with no flag spelled out.
///
/// The language standard lives on [`CompileAction::standard`]; each
/// dialect spells it (`-std=c++20` vs `/std:c++20`).  The
/// optimization / debug / assertion intent comes from the resolved
/// profile.
// Independent switches, each one flag in the lowered command.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct CompileArguments {
    /// Optimization level the active profile selected (`-O0` / `/Od`,
    /// …).
    pub opt_level: OptLevel,
    /// Emit debug information (`-g` / `/Z7`).
    pub debug_info: bool,
    /// Define `NDEBUG` (assertions disabled in the active profile).
    pub define_ndebug: bool,
    /// Include search directories.  Spelled `-I <dir>` / `/I <dir>`.
    pub include_dirs: Vec<Utf8PathBuf>,
    /// Include search directories marked as *system* search paths,
    /// so diagnostics inside their headers are suppressed.  Searched
    /// after [`Self::include_dirs`].  The planner puts here the
    /// directories that a registry package passes to what depends on
    /// it, and those a system provider reports as system search paths,
    /// unless [`Self::include_dirs`] already has them.  Spelled
    /// `-isystem <dir>` for GNU/Clang; `/external:W0 /external:I <dir>`
    /// for MSVC (the planner only populates this on MSVC-dialect builds
    /// when the detected compiler supports the `/external:` block).
    pub system_include_dirs: Vec<Utf8PathBuf>,
    /// Preprocessor defines, without any prefix.  Spelled `-D<define>`
    /// / `/D<define>`.
    pub defines: Vec<String>,
    /// Instruction sets this source may use beyond the platform
    /// baseline.  Spelled `-m<name>` each by GCC, Clang and `clang-cl`,
    /// and by `cl.exe` as the highest `/arch:` (`AVX512`, `AVX2` or
    /// `AVX`) the list calls for, or nothing for SSE alone.
    pub instruction_sets: Vec<InstructionSet>,
    /// The target's `fp-contract` setting; `off` compiles without
    /// contracting floating-point operations.  Spelled
    /// `-ffp-contract=off`, and `/clang:-ffp-contract=off` by
    /// `clang-cl`.  `cl.exe` takes no flag: its `/fp:precise` default
    /// contracts nothing from 19.30 on, and validation refuses a version
    /// that it knows to be older.
    pub fp_contract: Option<FpContract>,
    /// Keep floating-point variables in memory (`float-store = true`),
    /// spelled `-ffloat-store`.  The planner sets it only for GCC
    /// when the target `arch` is `x86`, whose x87 registers hold more
    /// precision than a `double`; the MSVC dialect ignores it.
    pub float_store: bool,
    /// Optimize on the assumption that no two pointers of unrelated
    /// types address the same object; `false` is spelled
    /// `-fno-strict-aliasing`.  The MSVC dialect ignores it: `cl.exe`
    /// and `clang-cl` make no such assumption by default.
    pub strict_aliasing: bool,
    /// Wrap signed integers around when they overflow, spelled
    /// `-fwrapv`.  The MSVC dialect ignores it: `clang-cl` does so by
    /// default, and `cl.exe` has no documented flag for it.
    pub wrapv: bool,
    /// Count Objective-C references automatically (`objc-arc = true`),
    /// spelled `-fobjc-arc`.  The planner sets it only for an
    /// Objective-C or Objective-C++ source; the MSVC dialect ignores it.
    pub objc_arc: bool,
    /// Compile position-independent code (`-fPIC`), as an object
    /// linked into a shared library needs.  The planner sets it only
    /// for the GNU/Clang dialect off Windows, where all code is
    /// position-independent.
    pub pic: bool,
    /// Compile against the DLL C runtime (`/MD`) in place of the
    /// static one `cl` defaults to.  MSVC dialect only.
    pub dynamic_runtime: bool,
    /// Make `__cplusplus` name the selected standard (`/Zc:__cplusplus`)
    /// on a C++ compile, where `cl` otherwise defines it as `199711L`
    /// whatever `/std:` selects.  The planner sets it for a `cl` that
    /// knows the switch; `clang-cl` defines the real value without it.
    /// MSVC dialect only.
    pub zc_cplusplus: bool,
    /// Apple Clang needs `-fcxx-modules` to produce and read header units.
    pub enable_cxx_modules: bool,
    /// Compile arguments system providers supply for the dependencies
    /// this source sees, verbatim, behind any the planner puts first.
    /// Spelled ahead of the standard and profile flags, so the compile's
    /// own choices win over a provider's `-std=` or `-O`.
    pub provider_flags: Vec<String>,
    /// Escape-hatch compile flags appended verbatim after the
    /// include block.  The user writes these in the active dialect
    /// (language-neutral first, then language-specific); any the planner
    /// adds follow them.
    pub extra_flags: Vec<String>,
}

/// Assemble one assembly source into an object file: GNU syntax
/// (`.S`) through the GCC/Clang driver, which preprocesses it first,
/// and MASM (`.asm`) through `ml64.exe`.  Of the target's settings only
/// the defines and include dirs apply; the standard, optimization, and
/// escape-hatch flags are C/C++ compiler arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct AssembleAction {
    /// Assembler executable: the lead (C++, else C) compiler driver on the GNU/Clang
    /// dialect, `ml64.exe` on MSVC.
    pub assembler: Utf8PathBuf,
    /// Platform triple a Clang-family driver builds for, spelled
    /// `--target=<triple>` right after the driver; `None` keeps the
    /// driver's default.  Set only on the GNU/Clang dialect.
    pub target: Option<String>,
    /// Sysroot spelled right after the target; `None` keeps the
    /// driver's default.  Set only on the GNU/Clang dialect.
    pub sysroot: Option<Sysroot>,
    /// Absolute path of the assembly source.
    pub source: Utf8PathBuf,
    /// Object file to produce.
    pub object: Utf8PathBuf,
    /// Header-dependency file the GNU/Clang driver's preprocessing
    /// pass writes; the MSVC lowering ignores it.
    pub depfile: Option<Utf8PathBuf>,
    /// Include search directories (`-I` / `/I`).
    pub include_dirs: Vec<Utf8PathBuf>,
    /// Preprocessor defines, without any prefix.
    pub defines: Vec<String>,
    /// Preprocess as for position-independent code (`-fPIC`, which
    /// defines `__PIC__`), like [`CompileArguments::pic`]; what the
    /// source then assembles to is its author's.
    pub pic: bool,
    /// Human-readable description (`AS foo.o`).
    pub description: String,
}

/// Archive object files into a static library.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct ArchiveAction {
    /// Archiver executable (`ar` / `lib`).
    pub archiver: Utf8PathBuf,
    /// Whether the archiver splits a response file like a command line
    /// when it runs on Windows
    /// ([`cabin_core::ArchiverIdentity::windows_rsp_quoting`]).
    pub windows_rsp_quoting: bool,
    /// Static library to produce.
    pub output: Utf8PathBuf,
    /// Object files to archive, in order.
    pub inputs: Vec<Utf8PathBuf>,
    /// Human-readable description (`AR libfoo.a`).
    pub description: String,
}

/// What a link produces.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub enum LinkOutput {
    /// A program.
    Executable,
    /// A shared library that other links take, or a plugin.
    SharedLibrary(SharedLibraryFormat),
}

/// The object-file format a shared library is written in, which
/// decides how its link is spelled and what its dependents link.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub enum SharedLibraryFormat {
    /// Linux and the other ELF platforms.
    Elf,
    /// Apple platforms.
    MachO,
    /// A plugin for Apple platforms: a bundle, which a program loads
    /// and no link takes.
    MachOBundle,
    /// Windows, where dependents link the import library the same
    /// link writes, not the library itself.
    Coff { import_library: Utf8PathBuf },
}

/// Link objects and libraries into an executable or a shared library.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct LinkAction {
    /// Link-driver executable (the C or C++ compiler, chosen per
    /// target by the planner).
    pub linker: Utf8PathBuf,
    /// Whether [`Self::linker`] is `clang-cl`.
    pub clang_cl: bool,
    /// Platform triple a Clang-family driver builds for, spelled
    /// `--target=<triple>` right after the driver; `None` keeps the
    /// driver's default.  Set only on the GNU/Clang dialect.
    pub target: Option<String>,
    /// Sysroot spelled right after the target; `None` keeps the
    /// driver's default.  Set only on the GNU/Clang dialect.
    pub sysroot: Option<Sysroot>,
    /// File to produce.
    pub output: Utf8PathBuf,
    /// What [`Self::output`] is.
    pub produces: LinkOutput,
    /// Directories recorded in [`Self::output`] as its run path: where
    /// it finds the shared libraries it loads.  The planner fills it
    /// only on ELF and Mach-O; Windows has no run path.
    pub rpath: Vec<Utf8PathBuf>,
    /// Directories a GNU linker searches, during the link only, for
    /// the shared libraries [`Self::inputs`] load in turn: it checks
    /// what a program's shared libraries leave undefined, and finds
    /// those not on [`Self::rpath`] nowhere else.  The planner fills
    /// it on ELF, for a link whose run path names no directory of
    /// the build.
    pub rpath_link: Vec<Utf8PathBuf>,
    /// Link inputs (objects, then libraries), in link order.  A shared
    /// library stands here as the file a link takes: itself, or on
    /// Windows its import library.
    pub inputs: Vec<Utf8PathBuf>,
    /// Extra linker flags (`ldflags`), inserted after the inputs.  On
    /// MSVC they follow `/link`, so they are `link.exe` options.
    pub arguments: Vec<String>,
    /// System libraries to link, as bare names (e.g. `pthread`, `m`).
    /// Lowered per-dialect - `-l<name>` for GNU-like, `<name>.lib` for
    /// MSVC - and placed after the archive inputs so a static library's
    /// required system libraries resolve left-to-right on the GNU link
    /// line.  Kept separate from `arguments` (raw `ldflags`) so the
    /// dialect layer owns the spelling.
    pub link_libs: Vec<String>,
    /// Apple frameworks to link, as bare names, lowered to
    /// `-framework <name>` after `link_libs`.  The planner fills it
    /// only for Apple platforms, which MSVC never targets.
    pub frameworks: Vec<String>,
    /// Those the output can run without, lowered to
    /// `-weak_framework <name>`.  None of them is in `frameworks`: the
    /// linker would link it weakly there too.
    pub weak_frameworks: Vec<String>,
    /// A file written anew whenever this link has to run again though
    /// nothing its command names has changed.  The command does not name
    /// it.
    pub rerun_stamp: Option<Utf8PathBuf>,
    /// The files that [`Self::arguments`] names, and for each name a stamp
    /// that says what is there.  Ninja links again when one changes.
    pub flag_files: Vec<Utf8PathBuf>,
    /// Human-readable description (`LINK app`).
    pub description: String,
}
