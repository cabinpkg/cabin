//! Lower the semantic [`BuildAction`] IR into concrete command argv
//! for a [`Dialect`].
//!
//! This is the single point where compile/assemble/archive/link intent becomes
//! a real command line. [`lower()`] dispatches on the dialect; the
//! GNU/Clang and MSVC spellings live side by side below.  The planner,
//! the IR, and the Ninja writer never spell a flag themselves - they
//! call [`lower()`] (or [`compile_argv`] for the compilation database).

use camino::Utf8PathBuf;

#[cfg(test)]
use cabin_core::{CStandard, CxxStandard};
use cabin_core::{LanguageStandard, OptLevel, SourceLanguage, Sysroot};

use crate::action::{
    ArchiveAction, AssembleAction, BuildAction, CompileAction, CompileMode, LinkAction, LinkOutput,
    SharedLibraryFormat,
};
use crate::dialect::Dialect;

/// A fully-lowered action: the backend artifact the Ninja writer
/// renders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoweredAction {
    /// Categorization the backend switches on to pick a rule.
    pub kind: LoweredActionKind,
    /// Inputs that participate in the command.
    pub inputs: Vec<Utf8PathBuf>,
    /// Files this action produces.
    pub outputs: Vec<Utf8PathBuf>,
    /// Optional Makefile-style depfile path.  The GNU/Clang dialect
    /// and a `clang-cl` compile with [`CompileAction::clang_depfile`]
    /// populate this; the MSVC dialect otherwise tracks dependencies
    /// through Ninja's `deps = msvc` and leaves it `None`.
    pub depfile: Option<Utf8PathBuf>,
    /// Argv-style command, ready to be shell-quoted by the backend.
    pub command: Vec<String>,
    /// Short, human-readable description for build output.
    pub description: String,
}

/// Categorization of a lowered action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoweredActionKind {
    /// Compile a single C translation unit (`.c`) to an object file.
    CompileC,
    /// Compile a single C++ translation unit to an object file.
    CompileCpp,
    /// Parse + semantic-check a C translation unit.  Produces no
    /// object file; a stamp output records success.
    SyntaxCheckC,
    /// Parse + semantic-check a C++ translation unit.  Produces no
    /// object file; a stamp output records success.
    SyntaxCheckCpp,
    /// Assemble a single assembly source to an object file.
    Assemble,
    /// Archive a set of object files into a static library.
    ArchiveStaticLibrary,
    /// Link object files plus libraries into an executable or a
    /// shared library.
    LinkExecutable,
}

/// Lower one semantic [`BuildAction`] for `dialect`.
///
/// Returns no error: every path in the semantic IR is already
/// [`camino::Utf8Path`], so embedding it in a command line cannot
/// fail.
///
/// # Panics
/// On [`Dialect::Msvc`], panics if a compile's standard has no stable
/// `/std:` spelling.  The planner keeps such compiles in the graph;
/// callers must reject them first with
/// `cabin_build::validate_planned_standards`.  Debug builds also panic
/// on an MSVC compile with `gnu_extensions` set.
#[must_use]
#[tracing::instrument(level = "trace", skip_all)]
pub fn lower(dialect: Dialect, action: &BuildAction) -> LoweredAction {
    match action {
        BuildAction::Compile(compile) => lower_compile(dialect, compile),
        BuildAction::Assemble(assemble) => lower_assemble(dialect, assemble),
        BuildAction::Archive(archive) => lower_archive(dialect, archive),
        BuildAction::Link(link) => lower_link(dialect, link),
    }
}

/// Build the unwrapped compiler argv for a compile action in
/// `dialect` - the form recorded in `compile_commands.json` (no
/// compiler wrapper). [`lower()`] prepends the wrapper on top of
/// this for the run command.
#[must_use]
pub fn compile_argv(dialect: Dialect, compile: &CompileAction) -> Vec<String> {
    match dialect {
        Dialect::GnuLike => compile_argv_gnu(compile),
        Dialect::Msvc => compile_argv_msvc(compile),
    }
}

fn lower_compile(dialect: Dialect, compile: &CompileAction) -> LoweredAction {
    let mut command = compile_argv(dialect, compile);
    if let Some(wrapper) = &compile.compiler_wrapper {
        command.insert(0, wrapper.to_string());
    }
    let (kind, outputs) = match &compile.mode {
        CompileMode::Object => {
            let kind = match compile.standard.language() {
                SourceLanguage::C => LoweredActionKind::CompileC,
                SourceLanguage::Cxx => LoweredActionKind::CompileCpp,
            };
            (kind, vec![compile.object.clone()])
        }
        CompileMode::SyntaxOnly { stamp } => {
            let kind = match compile.standard.language() {
                SourceLanguage::C => LoweredActionKind::SyntaxCheckC,
                SourceLanguage::Cxx => LoweredActionKind::SyntaxCheckCpp,
            };
            (kind, vec![stamp.clone()])
        }
    };
    let depfile = match dialect {
        Dialect::GnuLike => compile.depfile.clone(),
        Dialect::Msvc => compile.depfile.clone().filter(|_| compile.clang_depfile),
    };
    LoweredAction {
        kind,
        inputs: vec![compile.source.clone()],
        outputs,
        depfile,
        command,
        description: compile.description.clone(),
    }
}

// ---------------------------------------------------------------
// GNU / Clang dialect.
// ---------------------------------------------------------------

fn gnu_std_flag(standard: LanguageStandard, gnu_extensions: bool) -> String {
    if gnu_extensions {
        // The GNU spelling of every ISO level swaps the leading `c`
        // for `gnu`: `c++20` → `gnu++20`, `c17` → `gnu17`.  The data
        // model carries ISO levels only; this spelling exists at
        // lowering time alone.
        format!("-std=gnu{}", &standard.as_str()[1..])
    } else {
        format!("-std={standard}")
    }
}

/// GNU/Clang compile argv: driver, target and sysroot, provider flags,
/// standard, profile (`-O<n>` / `-g` / `-DNDEBUG`), the `-MD -MF <depfile>`
/// (plus `-MT <stamp>` in syntax-only mode) dependency block, defines,
/// includes, system includes, instruction sets, escape-hatch flags,
/// and the mode-specific tail.
fn compile_argv_gnu(compile: &CompileAction) -> Vec<String> {
    let args = &compile.arguments;
    let mut out: Vec<String> = Vec::new();
    out.push(compile.compiler.to_string());
    out.extend(gnu_target_args(
        compile.target.as_deref(),
        compile.sysroot.as_ref(),
    ));
    out.extend(args.provider_flags.iter().cloned());
    out.push(gnu_std_flag(compile.standard, compile.gnu_extensions));
    out.push(args.opt_level.as_flag().to_owned());
    if args.debug_info {
        out.push("-g".to_owned());
    }
    if args.pic {
        out.push("-fPIC".to_owned());
    }
    if args.define_ndebug {
        out.push("-DNDEBUG".to_owned());
    }
    if let Some(depfile) = &compile.depfile {
        // `-MD`, not `-MMD`: `-MMD` omits headers found through
        // system include dirs, so an edit under an `-isystem` path
        // (an extracted registry package, a pkg-config dir) would
        // stop invalidating rebuilds.
        out.push("-MD".to_owned());
        out.push("-MF".to_owned());
        out.push(depfile.to_string());
        // In syntax-only mode `-MT` names the stamp, the edge's
        // output, as the depfile's target; the driver's default target
        // is `<source stem>.o`, which this edge does not produce.
        if let CompileMode::SyntaxOnly { stamp } = &compile.mode {
            out.push("-MT".to_owned());
            out.push(stamp.to_string());
        }
    }
    for define in &args.defines {
        out.push(format!("-D{define}"));
    }
    for include in &args.include_dirs {
        out.push("-I".to_owned());
        out.push(include.to_string());
    }
    // System include dirs come after the user dirs: `-isystem`
    // paths are searched after every `-I` path, so spelling them
    // last keeps argv order aligned with the actual search order.
    for include in &args.system_include_dirs {
        out.push("-isystem".to_owned());
        out.push(include.to_string());
    }
    out.extend(
        args.instruction_sets
            .iter()
            .map(|isa| format!("-m{}", isa.as_str())),
    );
    out.extend(args.extra_flags.iter().cloned());
    match &compile.mode {
        CompileMode::Object => {
            out.push("-c".to_owned());
            out.push(compile.source.to_string());
            out.push("-o".to_owned());
            out.push(compile.object.to_string());
        }
        CompileMode::SyntaxOnly { .. } => {
            out.push(compile.source.to_string());
            out.push("-fsyntax-only".to_owned());
        }
    }
    out
}

/// `--target=<triple>` and the sysroot, right after the driver.
fn gnu_target_args(target: Option<&str>, sysroot: Option<&Sysroot>) -> Vec<String> {
    let mut args: Vec<String> = target
        .map(|t| format!("--target={t}"))
        .into_iter()
        .collect();
    match sysroot {
        Some(sysroot) if sysroot.apple => {
            args.extend(["-isysroot".to_owned(), sysroot.path.to_string()]);
        }
        Some(sysroot) => args.push(format!("--sysroot={}", sysroot.path)),
        None => {}
    }
    args
}

fn lower_assemble_gnu(assemble: &AssembleAction) -> Vec<String> {
    // The driver preprocesses a `.S` input by its extension before
    // assembling it, so defines and include dirs apply as for C.
    let mut command = vec![assemble.assembler.to_string()];
    command.extend(gnu_target_args(
        assemble.target.as_deref(),
        assemble.sysroot.as_ref(),
    ));
    if let Some(depfile) = &assemble.depfile {
        command.push("-MD".to_owned());
        command.push("-MF".to_owned());
        command.push(depfile.to_string());
    }
    for define in &assemble.defines {
        command.push(format!("-D{define}"));
    }
    for include in &assemble.include_dirs {
        command.push("-I".to_owned());
        command.push(include.to_string());
    }
    if assemble.pic {
        command.push("-fPIC".to_owned());
    }
    command.push("-c".to_owned());
    command.push(assemble.source.to_string());
    command.push("-o".to_owned());
    command.push(assemble.object.to_string());
    command
}

fn lower_archive_gnu(archive: &ArchiveAction) -> Vec<String> {
    // GNU `ar` archives with the `crs` mode flags (create, replace,
    // write index): `ar crs <lib> <obj>...`.
    let mut command = vec![
        archive.archiver.to_string(),
        "crs".to_owned(),
        archive.output.to_string(),
    ];
    for input in &archive.inputs {
        command.push(input.to_string());
    }
    command
}

fn lower_link_gnu(link: &LinkAction) -> Vec<String> {
    // `<driver> [-shared] <inputs...> <ldflags...> -l<lib>... -framework <name>... -o <output>`.
    // System libraries follow the archives so a static library's
    // dependencies resolve left-to-right under GNU `ld`.
    let mut command = vec![link.linker.to_string()];
    command.extend(gnu_target_args(
        link.target.as_deref(),
        link.sysroot.as_ref(),
    ));
    if let LinkOutput::SharedLibrary(format) = &link.produces {
        let flag = match format {
            SharedLibraryFormat::MachO => "-dynamiclib",
            SharedLibraryFormat::Elf | SharedLibraryFormat::Coff { .. } => "-shared",
        };
        command.push(flag.to_owned());
    }
    for input in &link.inputs {
        command.push(input.to_string());
    }
    command.extend(link.arguments.iter().cloned());
    for lib in &link.link_libs {
        command.push(format!("-l{lib}"));
    }
    for framework in &link.frameworks {
        command.push("-framework".to_owned());
        command.push(framework.clone());
    }
    // `-Xlinker` hands a path to the linker whole; `-Wl,` would split
    // it at a comma.
    if let LinkOutput::SharedLibrary(format) = &link.produces {
        // The name a dependent records for the library and loads it
        // by: the bare file name, found through the dependent's run
        // path, never the build-tree path the link was given.
        let name = link.output.file_name().unwrap_or(link.output.as_str());
        match format {
            SharedLibraryFormat::Elf => command.extend(xlinker(["-soname", name])),
            SharedLibraryFormat::MachO => {
                command.push("-install_name".to_owned());
                command.push(format!("@rpath/{name}"));
            }
            SharedLibraryFormat::Coff { import_library } => {
                command.extend(xlinker(["--out-implib", import_library.as_str()]));
            }
        }
    }
    for dir in &link.rpath {
        command.extend(xlinker(["-rpath", dir.as_str()]));
    }
    command.push("-o".to_owned());
    command.push(link.output.to_string());
    command
}

/// `args` handed to the linker through the GCC/Clang driver, one
/// `-Xlinker` each.
fn xlinker<const N: usize>(args: [&str; N]) -> impl Iterator<Item = String> {
    args.into_iter()
        .flat_map(|arg| ["-Xlinker".to_owned(), arg.to_owned()])
}

// ---------------------------------------------------------------
// MSVC (`cl.exe` / `lib.exe`) dialect.
// ---------------------------------------------------------------

fn msvc_std_flag(standard: LanguageStandard) -> &'static str {
    standard.msvc_spelling().unwrap_or_else(|| {
        unreachable!(
            "the planner validates MSVC-dialect standards before lowering; `{standard}` has no stable /std: flag"
        )
    })
}

/// The `cl.exe` flag that forces the source's language, prepended to the
/// file name (`/Tp<file>` for C++, `/Tc<file>` for C).
///
/// `cl` infers language from extension and only defaults `.cpp` / `.cxx`
/// to C++; Cabin also classifies `.cc`, `.c++`, and `.C` as C++ (and
/// `.c` as C).  Forcing the language makes every supported extension
/// compile as the language Cabin classified it.
fn msvc_source_flag(language: SourceLanguage) -> &'static str {
    match language {
        SourceLanguage::C => "/Tc",
        SourceLanguage::Cxx => "/Tp",
    }
}

fn msvc_opt_flag(opt: OptLevel) -> &'static str {
    match opt {
        OptLevel::O0 => "/Od",
        OptLevel::O1 | OptLevel::S | OptLevel::Z => "/O1",
        // cl.exe has no `/O3`; `/O2` is its maximum speed setting.
        OptLevel::O2 | OptLevel::O3 => "/O2",
    }
}

/// MSVC `cl.exe` compile argv: the GNU layout with `cl` spellings,
/// plus `/nologo`, `/utf-8`, `/bigobj`, and `/EHsc` (C++ only).  `/Z7` embeds
/// debug info in each object, so parallel compiles never contend on a
/// shared PDB.  The mode-specific tail is `/c /Tp<src> /Fo<obj>` or
/// `/Tp<src> /Zs`, with `/Tc` for C.
fn compile_argv_msvc(compile: &CompileAction) -> Vec<String> {
    debug_assert!(
        !compile.gnu_extensions,
        "the planner rejects `gnu-extensions` on the MSVC dialect before lowering"
    );
    let args = &compile.arguments;
    let mut out: Vec<String> = vec![compile.compiler.to_string(), "/nologo".to_owned()];
    // GCC and Clang interpret source files as UTF-8 by default, while
    // `cl` falls back to the machine's active code page unless told
    // otherwise.  Pinning `/utf-8` makes the dialects agree on what a
    // source file means, and lets UTF-8-requiring headers (e.g.
    // {fmt}'s `static_assert` on the literal encoding) compile out of
    // the box.  Every `cl` new enough to pass Cabin's `/std:`
    // validation (19.10+) understands the flag, as does `clang-cl`.
    out.push("/utf-8".to_owned());
    // Without `/bigobj`, `cl` fails a translation unit that needs
    // more than 65,279 sections (C1128), which template-heavy headers
    // reach.  `clang-cl` accepts the flag and ignores it: LLVM picks
    // the object format from the section count.
    out.push("/bigobj".to_owned());
    out.extend(args.provider_flags.iter().cloned());
    out.push(msvc_std_flag(compile.standard).to_owned());
    if compile.standard.language() == SourceLanguage::Cxx {
        out.push("/EHsc".to_owned());
    }
    out.push(msvc_opt_flag(args.opt_level).to_owned());
    if args.debug_info {
        out.push("/Z7".to_owned());
    }
    if args.define_ndebug {
        out.push("/DNDEBUG".to_owned());
    }
    if args.dynamic_runtime {
        out.push("/MD".to_owned());
    }
    // `/showIncludes` drives Ninja's `deps = msvc`.  Emitted whenever
    // the planner asked for dependency tracking, matching the GNU
    // dialect's `-MD -MF` condition, unless `clang-cl` writes the
    // depfile itself, with the GNU dialect's `-MT` for a check.
    if let Some(depfile) = &compile.depfile {
        if compile.clang_depfile {
            out.push("/clang:-MD".to_owned());
            out.push(format!("/clang:-MF{depfile}"));
            if let CompileMode::SyntaxOnly { stamp } = &compile.mode {
                out.push(format!("/clang:-MT{stamp}"));
            }
        } else {
            out.push("/showIncludes".to_owned());
        }
    }
    for define in &args.defines {
        out.push(format!("/D{define}"));
    }
    for include in &args.include_dirs {
        out.push("/I".to_owned());
        out.push(include.to_string());
    }
    // `/external:I` marks the directory as external; `/external:W0`
    // (emitted once, ahead of the block) silences warnings inside
    // those headers, matching the GNU dialect's `-isystem`
    // semantics.  The planner only populates the system bucket when
    // the detected `cl` / `clang-cl` understands `/external:`.
    if !args.system_include_dirs.is_empty() {
        out.push("/external:W0".to_owned());
    }
    for include in &args.system_include_dirs {
        out.push("/external:I".to_owned());
        out.push(include.to_string());
    }
    out.extend(
        args.instruction_sets
            .iter()
            .map(|isa| format!("-m{}", isa.as_str())),
    );
    out.extend(args.extra_flags.iter().cloned());
    let source = format!(
        "{}{}",
        msvc_source_flag(compile.standard.language()),
        compile.source.as_str()
    );
    match &compile.mode {
        CompileMode::Object => {
            out.push("/c".to_owned());
            out.push(source);
            out.push(format!("/Fo{}", compile.object));
        }
        CompileMode::SyntaxOnly { .. } => {
            out.push(source);
            out.push("/Zs".to_owned());
        }
    }
    out
}

fn lower_archive_msvc(archive: &ArchiveAction) -> Vec<String> {
    let mut command = vec![
        archive.archiver.to_string(),
        "/nologo".to_owned(),
        format!("/OUT:{}", archive.output),
    ];
    for input in &archive.inputs {
        command.push(input.to_string());
    }
    command
}

fn lower_link_msvc(link: &LinkAction) -> Vec<String> {
    // `<driver> /nologo <inputs...> <lib>.lib... /Fe<exe> /link /SUBSYSTEM:CONSOLE <ldflags...>`.
    // cl.exe consumes object and `.lib` inputs positionally and
    // forwards `/link` options to the linker, so system libraries are
    // spelled `<name>.lib` and passed as positional inputs after the
    // archives.  link.exe infers the subsystem before it searches
    // archives, so when only an archive member defines `main`
    // (Boost.Test's) and nothing else pulls that member in, the link
    // fails with LNK1561 unless the subsystem is named.  CMake and Meson
    // name it for every console executable too; a later `/SUBSYSTEM` in
    // ldflags still wins.
    let mut command = vec![link.linker.to_string(), "/nologo".to_owned()];
    for input in &link.inputs {
        command.push(input.to_string());
    }
    for lib in &link.link_libs {
        command.push(format!("{lib}.lib"));
    }
    command.push(format!("/Fe{}", link.output));
    command.push("/link".to_owned());
    match &link.produces {
        LinkOutput::Executable => command.push("/SUBSYSTEM:CONSOLE".to_owned()),
        LinkOutput::SharedLibrary(format) => {
            command.push("/DLL".to_owned());
            if let SharedLibraryFormat::Coff { import_library } = format {
                command.push(format!("/IMPLIB:{import_library}"));
            }
        }
    }
    command.extend(link.arguments.iter().cloned());
    command
}

fn lower_assemble_msvc(assemble: &AssembleAction) -> Vec<String> {
    let mut command = vec![
        assemble.assembler.to_string(),
        "/nologo".to_owned(),
        "/c".to_owned(),
    ];
    for define in &assemble.defines {
        command.push(format!("/D{define}"));
    }
    for include in &assemble.include_dirs {
        command.push("/I".to_owned());
        command.push(include.to_string());
    }
    command.push("/Fo".to_owned());
    command.push(assemble.object.to_string());
    command.push(assemble.source.to_string());
    command
}

// ---------------------------------------------------------------
// Assemble / archive / link dispatch.
// ---------------------------------------------------------------

fn lower_assemble(dialect: Dialect, assemble: &AssembleAction) -> LoweredAction {
    let command = match dialect {
        Dialect::GnuLike => lower_assemble_gnu(assemble),
        Dialect::Msvc => lower_assemble_msvc(assemble),
    };
    // `ml64` reports no included files; docs/targets.md notes that an
    // edited MASM `INCLUDE` file does not re-assemble.
    let depfile = dialect
        .assemble_deps()
        .and_then(|_| assemble.depfile.clone());
    LoweredAction {
        kind: LoweredActionKind::Assemble,
        inputs: vec![assemble.source.clone()],
        outputs: vec![assemble.object.clone()],
        depfile,
        command,
        description: assemble.description.clone(),
    }
}

fn lower_archive(dialect: Dialect, archive: &ArchiveAction) -> LoweredAction {
    let command = match dialect {
        Dialect::GnuLike => lower_archive_gnu(archive),
        Dialect::Msvc => lower_archive_msvc(archive),
    };
    LoweredAction {
        kind: LoweredActionKind::ArchiveStaticLibrary,
        inputs: archive.inputs.clone(),
        outputs: vec![archive.output.clone()],
        depfile: None,
        command,
        description: archive.description.clone(),
    }
}

fn lower_link(dialect: Dialect, link: &LinkAction) -> LoweredAction {
    let command = match dialect {
        Dialect::GnuLike => lower_link_gnu(link),
        Dialect::Msvc => lower_link_msvc(link),
    };
    LoweredAction {
        kind: LoweredActionKind::LinkExecutable,
        inputs: link.inputs.clone(),
        outputs: std::iter::once(&link.output)
            .chain(link.import_library())
            .cloned()
            .collect(),
        depfile: None,
        command,
        description: link.description.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::CompileArguments;

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|&s| s.to_string()).collect()
    }

    fn cxx_compile(mode: CompileMode) -> CompileAction {
        CompileAction {
            standard: LanguageStandard::Cxx(CxxStandard::Cxx17),
            gnu_extensions: false,
            source: Utf8PathBuf::from("/abs/src/main.cc"),
            object: Utf8PathBuf::from("/abs/build/main.o"),
            mode,
            depfile: Some(Utf8PathBuf::from("/abs/build/main.o.d")),
            clang_depfile: false,
            compiler: Utf8PathBuf::from("/usr/bin/g++"),
            target: None,
            sysroot: None,
            compiler_wrapper: None,
            arguments: CompileArguments {
                opt_level: OptLevel::O0,
                debug_info: false,
                define_ndebug: false,
                include_dirs: vec![Utf8PathBuf::from("/abs/include")],
                system_include_dirs: vec![Utf8PathBuf::from("/abs/dep/include")],
                defines: strs(&["FOO=1"]),
                instruction_sets: vec![],
                pic: false,
                dynamic_runtime: false,
                provider_flags: vec![],
                extra_flags: strs(&["-Wall"]),
            },
            description: "CXX /abs/build/main.o".to_owned(),
        }
    }

    #[test]
    fn assemble_lowers_per_dialect() {
        let assemble = |assembler: &str| {
            BuildAction::Assemble(AssembleAction {
                assembler: Utf8PathBuf::from(assembler),
                target: None,
                sysroot: None,
                source: Utf8PathBuf::from("/abs/src/jump.S"),
                object: Utf8PathBuf::from("/abs/build/jump.o"),
                depfile: Some(Utf8PathBuf::from("/abs/build/jump.o.d")),
                include_dirs: vec![Utf8PathBuf::from("/abs/include")],
                defines: strs(&["FOO=1"]),
                pic: false,
                description: "AS /abs/build/jump.o".to_owned(),
            })
        };
        let gnu = lower(Dialect::GnuLike, &assemble("/usr/bin/g++"));
        assert_eq!(gnu.kind, LoweredActionKind::Assemble);
        assert_eq!(gnu.depfile, Some(Utf8PathBuf::from("/abs/build/jump.o.d")));
        assert_eq!(
            gnu.command,
            strs(&[
                "/usr/bin/g++",
                "-MD",
                "-MF",
                "/abs/build/jump.o.d",
                "-DFOO=1",
                "-I",
                "/abs/include",
                "-c",
                "/abs/src/jump.S",
                "-o",
                "/abs/build/jump.o",
            ])
        );
        let msvc = lower(Dialect::Msvc, &assemble("C:/vs/ml64.exe"));
        assert_eq!(msvc.depfile, None);
        assert_eq!(
            msvc.command,
            strs(&[
                "C:/vs/ml64.exe",
                "/nologo",
                "/c",
                "/DFOO=1",
                "/I",
                "/abs/include",
                "/Fo",
                "/abs/build/jump.o",
                "/abs/src/jump.S",
            ])
        );
    }

    #[test]
    fn instruction_sets_lower_to_feature_flags() {
        let mut compile = cxx_compile(CompileMode::Object);
        compile.arguments.instruction_sets = vec![
            cabin_core::InstructionSet::Sse41,
            cabin_core::InstructionSet::Avx2,
        ];
        for dialect in [Dialect::GnuLike, Dialect::Msvc] {
            let argv = compile_argv(dialect, &compile);
            let at = argv.iter().position(|arg| arg == "-msse4.1").unwrap();
            assert_eq!(argv[at + 1..at + 3], ["-mavx2", "-Wall"], "{dialect:?}");
        }
    }

    #[test]
    fn gnu_commands_pass_the_target_and_sysroot_right_after_the_driver() {
        for (sysroot, spelled) in [
            (
                Sysroot {
                    path: Utf8PathBuf::from("/sdks/My SDK.sdk"),
                    apple: true,
                },
                &["-isysroot", "/sdks/My SDK.sdk"][..],
            ),
            (
                Sysroot {
                    path: Utf8PathBuf::from("/usr/aarch64-linux-gnu"),
                    apple: false,
                },
                &["--sysroot=/usr/aarch64-linux-gnu"][..],
            ),
        ] {
            gnu_commands_pass(&sysroot, spelled);
        }
    }

    fn gnu_commands_pass(sysroot: &Sysroot, spelled: &[&str]) {
        let target = Some("x86_64-apple-macos13".to_owned());
        let sysroot = Some(sysroot.clone());
        let mut compile = cxx_compile(CompileMode::Object);
        compile.target.clone_from(&target);
        compile.sysroot.clone_from(&sysroot);
        let assemble = BuildAction::Assemble(AssembleAction {
            assembler: Utf8PathBuf::from("/usr/bin/clang"),
            target: target.clone(),
            sysroot: sysroot.clone(),
            source: Utf8PathBuf::from("/abs/src/jump.S"),
            object: Utf8PathBuf::from("/abs/build/jump.o"),
            depfile: None,
            include_dirs: vec![],
            defines: vec![],
            pic: false,
            description: String::new(),
        });
        let link = BuildAction::Link(LinkAction {
            linker: Utf8PathBuf::from("/usr/bin/clang++"),
            target,
            sysroot: sysroot.clone(),
            output: Utf8PathBuf::from("/abs/build/app"),
            produces: LinkOutput::Executable,
            rpath: Vec::new(),
            inputs: vec![],
            arguments: vec![],
            link_libs: vec![],
            frameworks: vec![],
            description: String::new(),
        });
        for action in [BuildAction::Compile(compile), assemble, link] {
            let command = lower(Dialect::GnuLike, &action).command;
            assert_eq!(command[1], "--target=x86_64-apple-macos13", "{command:?}");
            assert_eq!(command[2..2 + spelled.len()], *spelled, "{command:?}");
        }
    }

    /// A shared library's link says what its platform records in the
    /// file and what dependents link; any link records its run path.
    #[test]
    fn shared_library_links_lower_per_format() {
        let link = |output: &str, produces: LinkOutput, rpath: &[&str]| {
            BuildAction::Link(LinkAction {
                linker: Utf8PathBuf::from("cc"),
                target: None,
                sysroot: None,
                output: Utf8PathBuf::from(output),
                produces,
                rpath: rpath.iter().map(Utf8PathBuf::from).collect(),
                inputs: vec![Utf8PathBuf::from("/b/a.o")],
                arguments: vec![],
                link_libs: vec![],
                frameworks: vec![],
                description: String::new(),
            })
        };
        let shared = LinkOutput::SharedLibrary;
        let coff = |import_library: &str| SharedLibraryFormat::Coff {
            import_library: Utf8PathBuf::from(import_library),
        };

        let elf = link(
            "/b/libfoo.so",
            shared(SharedLibraryFormat::Elf),
            &["/b/dep"],
        );
        assert_eq!(
            lower(Dialect::GnuLike, &elf).command,
            strs(&[
                "cc",
                "-shared",
                "/b/a.o",
                "-Xlinker",
                "-soname",
                "-Xlinker",
                "libfoo.so",
                "-Xlinker",
                "-rpath",
                "-Xlinker",
                "/b/dep",
                "-o",
                "/b/libfoo.so",
            ])
        );
        let macho = link("/b/libfoo.dylib", shared(SharedLibraryFormat::MachO), &[]);
        assert_eq!(
            lower(Dialect::GnuLike, &macho).command,
            strs(&[
                "cc",
                "-dynamiclib",
                "/b/a.o",
                "-install_name",
                "@rpath/libfoo.dylib",
                "-o",
                "/b/libfoo.dylib",
            ])
        );
        let mingw = lower(
            Dialect::GnuLike,
            &link("/b/libfoo.dll", shared(coff("/b/libfoo.dll.a")), &[]),
        );
        assert_eq!(
            mingw.command,
            strs(&[
                "cc",
                "-shared",
                "/b/a.o",
                "-Xlinker",
                "--out-implib",
                "-Xlinker",
                "/b/libfoo.dll.a",
                "-o",
                "/b/libfoo.dll",
            ])
        );
        assert_eq!(mingw.outputs, ["/b/libfoo.dll", "/b/libfoo.dll.a"]);
        let msvc = lower(
            Dialect::Msvc,
            &link("/b/foo.dll", shared(coff("/b/foo.lib")), &[]),
        );
        assert_eq!(
            msvc.command,
            strs(&[
                "cc",
                "/nologo",
                "/b/a.o",
                "/Fe/b/foo.dll",
                "/link",
                "/DLL",
                "/IMPLIB:/b/foo.lib"
            ])
        );
        assert_eq!(msvc.outputs, ["/b/foo.dll", "/b/foo.lib"]);

        let program = link("/b/app", LinkOutput::Executable, &["/b/dep"]);
        assert_eq!(
            lower(Dialect::GnuLike, &program).command,
            strs(&[
                "cc", "/b/a.o", "-Xlinker", "-rpath", "-Xlinker", "/b/dep", "-o", "/b/app"
            ])
        );
    }

    #[test]
    fn position_independence_and_the_dll_runtime_lower_to_their_flags() {
        let mut compile = cxx_compile(CompileMode::Object);
        let argv = |compile: &CompileAction, dialect| compile_argv(dialect, compile);
        assert!(!argv(&compile, Dialect::GnuLike).contains(&"-fPIC".to_owned()));
        assert!(!argv(&compile, Dialect::Msvc).contains(&"/MD".to_owned()));
        compile.arguments.pic = true;
        compile.arguments.dynamic_runtime = true;
        assert!(argv(&compile, Dialect::GnuLike).contains(&"-fPIC".to_owned()));
        assert!(argv(&compile, Dialect::Msvc).contains(&"/MD".to_owned()));
    }

    #[test]
    fn gnu_object_mode_lowers_to_historic_compile_argv() {
        let lowered = lower(
            Dialect::GnuLike,
            &BuildAction::Compile(cxx_compile(CompileMode::Object)),
        );
        assert_eq!(lowered.kind, LoweredActionKind::CompileCpp);
        assert_eq!(
            lowered.outputs,
            vec![Utf8PathBuf::from("/abs/build/main.o")]
        );
        assert_eq!(lowered.inputs, vec![Utf8PathBuf::from("/abs/src/main.cc")]);
        assert_eq!(
            lowered.depfile,
            Some(Utf8PathBuf::from("/abs/build/main.o.d"))
        );
        assert_eq!(
            lowered.command,
            strs(&[
                "/usr/bin/g++",
                "-std=c++17",
                "-O0",
                "-MD",
                "-MF",
                "/abs/build/main.o.d",
                "-DFOO=1",
                "-I",
                "/abs/include",
                "-isystem",
                "/abs/dep/include",
                "-Wall",
                "-c",
                "/abs/src/main.cc",
                "-o",
                "/abs/build/main.o",
            ])
        );
    }

    #[test]
    fn gnu_dialect_spells_declared_standards() {
        let mut compile = cxx_compile(CompileMode::Object);
        compile.standard = LanguageStandard::Cxx(CxxStandard::Cxx20);
        let lowered = lower(Dialect::GnuLike, &BuildAction::Compile(compile));
        assert_eq!(lowered.command[1], "-std=c++20");

        let mut compile = cxx_compile(CompileMode::Object);
        compile.standard = LanguageStandard::C(CStandard::C99);
        let lowered = lower(Dialect::GnuLike, &BuildAction::Compile(compile));
        assert_eq!(lowered.kind, LoweredActionKind::CompileC);
        assert_eq!(lowered.command[1], "-std=c99");
    }

    #[test]
    fn gnu_dialect_spells_gnu_extensions_from_the_iso_level() {
        let mut compile = cxx_compile(CompileMode::Object);
        compile.standard = LanguageStandard::Cxx(CxxStandard::Cxx20);
        compile.gnu_extensions = true;
        let lowered = lower(Dialect::GnuLike, &BuildAction::Compile(compile));
        assert_eq!(lowered.command[1], "-std=gnu++20");

        let mut compile = cxx_compile(CompileMode::Object);
        compile.standard = LanguageStandard::C(CStandard::C17);
        compile.gnu_extensions = true;
        let lowered = lower(Dialect::GnuLike, &BuildAction::Compile(compile));
        assert_eq!(lowered.kind, LoweredActionKind::CompileC);
        assert_eq!(lowered.command[1], "-std=gnu17");

        for (standard, flag) in [
            (LanguageStandard::C(CStandard::C89), "-std=gnu89"),
            (LanguageStandard::C(CStandard::C23), "-std=gnu23"),
            (LanguageStandard::Cxx(CxxStandard::Cxx98), "-std=gnu++98"),
            (LanguageStandard::Cxx(CxxStandard::Cxx26), "-std=gnu++26"),
        ] {
            let mut compile = cxx_compile(CompileMode::Object);
            compile.standard = standard;
            compile.gnu_extensions = true;
            let lowered = lower(Dialect::GnuLike, &BuildAction::Compile(compile));
            assert_eq!(lowered.command[1], flag);
        }
    }

    #[test]
    fn gnu_extensions_is_strictly_per_compile() {
        let mut with_extensions = cxx_compile(CompileMode::Object);
        with_extensions.standard = LanguageStandard::Cxx(CxxStandard::Cxx20);
        with_extensions.gnu_extensions = true;
        let mut without = cxx_compile(CompileMode::Object);
        without.standard = LanguageStandard::Cxx(CxxStandard::Cxx17);
        let lowered_with = lower(Dialect::GnuLike, &BuildAction::Compile(with_extensions));
        let lowered_without = lower(Dialect::GnuLike, &BuildAction::Compile(without));
        assert_eq!(lowered_with.command[1], "-std=gnu++20");
        assert_eq!(lowered_without.command[1], "-std=c++17");
    }

    #[test]
    fn msvc_dialect_spells_declared_standards() {
        let mut compile = cxx_compile(CompileMode::Object);
        compile.standard = LanguageStandard::Cxx(CxxStandard::Cxx20);
        let lowered = lower(Dialect::Msvc, &BuildAction::Compile(compile));
        // `/std:` sits after `cl` `/nologo` `/utf-8` `/bigobj`.
        assert_eq!(lowered.command[4], "/std:c++20");

        let mut compile = cxx_compile(CompileMode::Object);
        compile.standard = LanguageStandard::C(CStandard::C17);
        let lowered = lower(Dialect::Msvc, &BuildAction::Compile(compile));
        assert_eq!(lowered.kind, LoweredActionKind::CompileC);
        assert_eq!(lowered.command[4], "/std:c17");
        assert!(!lowered.command.iter().any(|a| a == "/EHsc"));
        assert!(lowered.command.iter().any(|a| a.starts_with("/Tc")));
    }

    #[test]
    fn gnu_debug_and_ndebug_flags_follow_std_and_opt() {
        let mut c = cxx_compile(CompileMode::Object);
        c.arguments.opt_level = OptLevel::O3;
        c.arguments.debug_info = true;
        c.arguments.define_ndebug = true;
        let lowered = lower(Dialect::GnuLike, &BuildAction::Compile(c));
        assert_eq!(
            &lowered.command[1..5],
            &strs(&["-std=c++17", "-O3", "-g", "-DNDEBUG"])[..]
        );
    }

    #[test]
    fn gnu_syntax_only_mode_lowers_to_historic_check_argv() {
        let stamp = Utf8PathBuf::from("/abs/build/main.o.check");
        let lowered = lower(
            Dialect::GnuLike,
            &BuildAction::Compile(cxx_compile(CompileMode::SyntaxOnly {
                stamp: stamp.clone(),
            })),
        );
        assert_eq!(lowered.kind, LoweredActionKind::SyntaxCheckCpp);
        assert_eq!(lowered.outputs, vec![stamp]);
        assert_eq!(
            lowered.command,
            strs(&[
                "/usr/bin/g++",
                "-std=c++17",
                "-O0",
                "-MD",
                "-MF",
                "/abs/build/main.o.d",
                "-MT",
                "/abs/build/main.o.check",
                "-DFOO=1",
                "-I",
                "/abs/include",
                "-isystem",
                "/abs/dep/include",
                "-Wall",
                "/abs/src/main.cc",
                "-fsyntax-only",
            ])
        );
    }

    #[test]
    fn c_compile_lowers_to_c_kinds_and_c_standard() {
        let mut c = cxx_compile(CompileMode::Object);
        c.standard = LanguageStandard::C(CStandard::C11);
        let lowered = lower(Dialect::GnuLike, &BuildAction::Compile(c.clone()));
        assert_eq!(lowered.kind, LoweredActionKind::CompileC);
        assert_eq!(lowered.command[1], "-std=c11");
        c.mode = CompileMode::SyntaxOnly {
            stamp: Utf8PathBuf::from("/abs/build/main.o.check"),
        };
        assert_eq!(
            lower(Dialect::GnuLike, &BuildAction::Compile(c)).kind,
            LoweredActionKind::SyntaxCheckC
        );
    }

    #[test]
    fn compiler_wrapper_prefixes_only_the_run_command() {
        let mut c = cxx_compile(CompileMode::Object);
        c.compiler_wrapper = Some(Utf8PathBuf::from("/usr/local/bin/ccache"));
        let lowered = lower(Dialect::GnuLike, &BuildAction::Compile(c.clone()));
        assert_eq!(lowered.command[0], "/usr/local/bin/ccache");
        assert_eq!(lowered.command[1], "/usr/bin/g++");
        let unwrapped = compile_argv(Dialect::GnuLike, &c);
        assert_eq!(unwrapped[0], "/usr/bin/g++");
        assert!(!unwrapped.iter().any(|a| a == "/usr/local/bin/ccache"));
    }

    #[test]
    fn gnu_archive_lowers_to_ar_crs_command() {
        let action = BuildAction::Archive(ArchiveAction {
            archiver: Utf8PathBuf::from("/usr/bin/ar"),
            windows_rsp_quoting: false,
            output: Utf8PathBuf::from("/abs/build/libfoo.a"),
            inputs: vec![
                Utf8PathBuf::from("/abs/build/a.o"),
                Utf8PathBuf::from("/abs/build/b.o"),
            ],
            description: "AR /abs/build/libfoo.a".to_owned(),
        });
        let lowered = lower(Dialect::GnuLike, &action);
        assert_eq!(lowered.kind, LoweredActionKind::ArchiveStaticLibrary);
        assert_eq!(
            lowered.command,
            strs(&[
                "/usr/bin/ar",
                "crs",
                "/abs/build/libfoo.a",
                "/abs/build/a.o",
                "/abs/build/b.o",
            ])
        );
    }

    #[test]
    fn gnu_link_lowers_to_driver_inputs_ldflags_output() {
        let action = BuildAction::Link(LinkAction {
            linker: Utf8PathBuf::from("/usr/bin/g++"),
            target: None,
            sysroot: None,
            output: Utf8PathBuf::from("/abs/build/app"),
            produces: LinkOutput::Executable,
            rpath: Vec::new(),
            inputs: vec![
                Utf8PathBuf::from("/abs/build/main.o"),
                Utf8PathBuf::from("/abs/build/libfoo.a"),
            ],
            arguments: strs(&["-Wl,--as-needed"]),
            link_libs: vec![],
            frameworks: vec![],
            description: "LINK /abs/build/app".to_owned(),
        });
        let lowered = lower(Dialect::GnuLike, &action);
        assert_eq!(lowered.kind, LoweredActionKind::LinkExecutable);
        assert_eq!(
            lowered.command,
            strs(&[
                "/usr/bin/g++",
                "/abs/build/main.o",
                "/abs/build/libfoo.a",
                "-Wl,--as-needed",
                "-o",
                "/abs/build/app",
            ])
        );
    }

    // -----------------------------------------------------------
    // MSVC dialect.
    // -----------------------------------------------------------

    /// The MSVC analogue of [`cxx_compile`], with MSVC-spelled
    /// escape-hatch flags and `cl` paths.
    fn msvc_cxx_compile(mode: CompileMode) -> CompileAction {
        CompileAction {
            standard: LanguageStandard::Cxx(CxxStandard::Cxx17),
            gnu_extensions: false,
            source: Utf8PathBuf::from("C:/src/main.cc"),
            object: Utf8PathBuf::from("C:/build/main.obj"),
            mode,
            depfile: Some(Utf8PathBuf::from("C:/build/main.obj.d")),
            clang_depfile: false,
            compiler: Utf8PathBuf::from("cl.exe"),
            target: None,
            sysroot: None,
            compiler_wrapper: None,
            arguments: CompileArguments {
                opt_level: OptLevel::O2,
                debug_info: true,
                define_ndebug: true,
                include_dirs: vec![Utf8PathBuf::from("C:/include")],
                system_include_dirs: vec![Utf8PathBuf::from("C:/dep/include")],
                defines: strs(&["FOO=1"]),
                instruction_sets: vec![],
                pic: false,
                dynamic_runtime: false,
                provider_flags: vec![],
                extra_flags: strs(&["/W4"]),
            },
            description: "CXX C:/build/main.obj".to_owned(),
        }
    }

    #[test]
    fn msvc_object_mode_lowers_to_cl_argv_without_depfile() {
        let lowered = lower(
            Dialect::Msvc,
            &BuildAction::Compile(msvc_cxx_compile(CompileMode::Object)),
        );
        assert_eq!(lowered.kind, LoweredActionKind::CompileCpp);
        assert_eq!(lowered.depfile, None);
        assert_eq!(
            lowered.command,
            strs(&[
                "cl.exe",
                "/nologo",
                "/utf-8",
                "/bigobj",
                "/std:c++17",
                "/EHsc",
                "/O2",
                "/Z7",
                "/DNDEBUG",
                "/showIncludes",
                "/DFOO=1",
                "/I",
                "C:/include",
                "/external:W0",
                "/external:I",
                "C:/dep/include",
                "/W4",
                "/c",
                "/TpC:/src/main.cc",
                "/FoC:/build/main.obj",
            ])
        );
    }

    #[test]
    fn provider_flags_precede_the_standard_and_profile_flags() {
        let mut gnu = cxx_compile(CompileMode::Object);
        gnu.arguments.provider_flags = strs(&["-std=c++11", "-O3"]);
        assert_eq!(
            compile_argv(Dialect::GnuLike, &gnu)[..5],
            strs(&["/usr/bin/g++", "-std=c++11", "-O3", "-std=c++17", "-O0"])
        );

        let mut msvc = msvc_cxx_compile(CompileMode::Object);
        msvc.arguments.provider_flags = strs(&["/std:c++14"]);
        assert_eq!(
            compile_argv(Dialect::Msvc, &msvc)[..6],
            strs(&[
                "cl.exe",
                "/nologo",
                "/utf-8",
                "/bigobj",
                "/std:c++14",
                "/std:c++17"
            ])
        );
    }

    #[test]
    fn system_include_markers_are_omitted_when_no_system_dirs_exist() {
        let mut gnu = cxx_compile(CompileMode::Object);
        gnu.arguments.system_include_dirs = Vec::new();
        let gnu_argv = compile_argv(Dialect::GnuLike, &gnu);
        assert!(!gnu_argv.iter().any(|a| a == "-isystem"));

        let mut msvc = msvc_cxx_compile(CompileMode::Object);
        msvc.arguments.system_include_dirs = Vec::new();
        let msvc_argv = compile_argv(Dialect::Msvc, &msvc);
        assert!(!msvc_argv.iter().any(|a| a.starts_with("/external:")));
    }

    #[test]
    fn msvc_syntax_only_uses_zs_and_no_output() {
        let stamp = Utf8PathBuf::from("C:/build/main.obj.check");
        let lowered = lower(
            Dialect::Msvc,
            &BuildAction::Compile(msvc_cxx_compile(CompileMode::SyntaxOnly {
                stamp: stamp.clone(),
            })),
        );
        assert_eq!(lowered.kind, LoweredActionKind::SyntaxCheckCpp);
        assert_eq!(lowered.outputs, vec![stamp]);
        let tail = &lowered.command[lowered.command.len() - 2..];
        assert_eq!(tail, &strs(&["/TpC:/src/main.cc", "/Zs"])[..]);
        assert!(!lowered.command.iter().any(|a| a.starts_with("/Fo")));
    }

    #[test]
    fn clang_cl_writes_its_own_depfile_in_place_of_show_includes() {
        let mut compile = msvc_cxx_compile(CompileMode::Object);
        compile.clang_depfile = true;
        let lowered = lower(Dialect::Msvc, &BuildAction::Compile(compile.clone()));
        assert_eq!(lowered.depfile, compile.depfile);
        assert!(!lowered.command.iter().any(|a| a == "/showIncludes"));
        let depfile = &lowered.command[9..11];
        assert_eq!(
            depfile,
            &strs(&["/clang:-MD", "/clang:-MFC:/build/main.obj.d"])[..]
        );

        // A check's depfile names the stamp it writes, as on the GNU
        // dialect.
        compile.mode = CompileMode::SyntaxOnly {
            stamp: Utf8PathBuf::from("C:/build/main.obj.check"),
        };
        let lowered = lower(Dialect::Msvc, &BuildAction::Compile(compile));
        assert!(
            lowered
                .command
                .iter()
                .any(|a| a == "/clang:-MTC:/build/main.obj.check")
        );
    }

    #[test]
    fn msvc_c_compile_uses_c_standard_and_no_ehsc() {
        let mut c = msvc_cxx_compile(CompileMode::Object);
        c.standard = LanguageStandard::C(CStandard::C11);
        let lowered = lower(Dialect::Msvc, &BuildAction::Compile(c));
        assert_eq!(lowered.kind, LoweredActionKind::CompileC);
        assert!(lowered.command.iter().any(|a| a == "/std:c11"));
        assert!(!lowered.command.iter().any(|a| a == "/EHsc"));
        // The UTF-8 charset pin is language-independent.
        assert!(lowered.command.iter().any(|a| a == "/utf-8"));
    }

    /// Beyond the C++ object compile whose argv is pinned above, a C
    /// compile, a `clang-cl` compile, and a check take `/bigobj` once
    /// on the MSVC dialect and never on the GNU one.  The exact-argv
    /// tests pin its absence from the assemble, archive, and link
    /// commands.
    #[test]
    fn bigobj_is_on_every_msvc_dialect_compile_once() {
        let mut c = msvc_cxx_compile(CompileMode::Object);
        c.standard = LanguageStandard::C(CStandard::C11);
        let mut clang_cl = msvc_cxx_compile(CompileMode::Object);
        clang_cl.clang_depfile = true;
        let check = msvc_cxx_compile(CompileMode::SyntaxOnly {
            stamp: Utf8PathBuf::from("C:/build/main.obj.check"),
        });
        for compile in [c, clang_cl, check] {
            let count = |dialect| {
                compile_argv(dialect, &compile)
                    .iter()
                    .filter(|a| *a == "/bigobj")
                    .count()
            };
            assert_eq!(count(Dialect::Msvc), 1, "{compile:?}");
            assert_eq!(count(Dialect::GnuLike), 0, "{compile:?}");
        }
    }

    #[test]
    fn msvc_forces_source_language_per_classification() {
        let cxx = lower(
            Dialect::Msvc,
            &BuildAction::Compile(msvc_cxx_compile(CompileMode::Object)),
        );
        assert!(cxx.command.iter().any(|a| a == "/TpC:/src/main.cc"));
        assert!(!cxx.command.iter().any(|a| a == "C:/src/main.cc"));

        let mut c_action = msvc_cxx_compile(CompileMode::Object);
        c_action.standard = LanguageStandard::C(CStandard::C11);
        let c = lower(Dialect::Msvc, &BuildAction::Compile(c_action));
        assert!(c.command.iter().any(|a| a == "/TcC:/src/main.cc"));
        assert!(!c.command.iter().any(|a| a == "/TpC:/src/main.cc"));
    }

    #[test]
    fn msvc_debug_off_omits_z7_and_opt_maps_o3_to_o2() {
        let mut c = msvc_cxx_compile(CompileMode::Object);
        c.arguments.debug_info = false;
        c.arguments.define_ndebug = false;
        c.arguments.opt_level = OptLevel::O3;
        let lowered = lower(Dialect::Msvc, &BuildAction::Compile(c));
        assert!(!lowered.command.iter().any(|a| a == "/Z7"));
        assert!(!lowered.command.iter().any(|a| a == "/DNDEBUG"));
        assert!(lowered.command.iter().any(|a| a == "/O2"));
    }

    #[test]
    fn msvc_archive_lowers_to_lib_out_command() {
        let action = BuildAction::Archive(ArchiveAction {
            archiver: Utf8PathBuf::from("lib.exe"),
            windows_rsp_quoting: true,
            output: Utf8PathBuf::from("C:/build/foo.lib"),
            inputs: vec![
                Utf8PathBuf::from("C:/build/a.obj"),
                Utf8PathBuf::from("C:/build/b.obj"),
            ],
            description: "AR C:/build/foo.lib".to_owned(),
        });
        let lowered = lower(Dialect::Msvc, &action);
        assert_eq!(
            lowered.command,
            strs(&[
                "lib.exe",
                "/nologo",
                "/OUT:C:/build/foo.lib",
                "C:/build/a.obj",
                "C:/build/b.obj",
            ])
        );
    }

    #[test]
    fn msvc_link_lowers_to_cl_fe_with_link_options() {
        let action = BuildAction::Link(LinkAction {
            linker: Utf8PathBuf::from("cl.exe"),
            target: None,
            sysroot: None,
            output: Utf8PathBuf::from("C:/build/app.exe"),
            produces: LinkOutput::Executable,
            rpath: Vec::new(),
            inputs: vec![
                Utf8PathBuf::from("C:/build/main.obj"),
                Utf8PathBuf::from("C:/build/foo.lib"),
            ],
            arguments: strs(&["/DEBUG"]),
            link_libs: vec![],
            frameworks: vec![],
            description: "LINK C:/build/app.exe".to_owned(),
        });
        let lowered = lower(Dialect::Msvc, &action);
        assert_eq!(
            lowered.command,
            strs(&[
                "cl.exe",
                "/nologo",
                "C:/build/main.obj",
                "C:/build/foo.lib",
                "/FeC:/build/app.exe",
                "/link",
                "/SUBSYSTEM:CONSOLE",
                "/DEBUG",
            ])
        );
    }

    #[test]
    fn msvc_link_names_the_console_subsystem_without_ldflags() {
        let action = BuildAction::Link(LinkAction {
            linker: Utf8PathBuf::from("cl.exe"),
            target: None,
            sysroot: None,
            output: Utf8PathBuf::from("C:/build/app.exe"),
            produces: LinkOutput::Executable,
            rpath: Vec::new(),
            inputs: vec![Utf8PathBuf::from("C:/build/main.obj")],
            arguments: vec![],
            link_libs: vec![],
            frameworks: vec![],
            description: "LINK C:/build/app.exe".to_owned(),
        });
        let lowered = lower(Dialect::Msvc, &action);
        assert_eq!(
            lowered.command,
            strs(&[
                "cl.exe",
                "/nologo",
                "C:/build/main.obj",
                "/FeC:/build/app.exe",
                "/link",
                "/SUBSYSTEM:CONSOLE",
            ])
        );
    }

    #[test]
    fn gnu_link_lowers_link_libs_after_archives() {
        let action = BuildAction::Link(LinkAction {
            linker: Utf8PathBuf::from("/usr/bin/cc"),
            target: None,
            sysroot: None,
            output: Utf8PathBuf::from("/abs/build/app"),
            produces: LinkOutput::Executable,
            rpath: Vec::new(),
            inputs: vec![
                Utf8PathBuf::from("/abs/build/main.o"),
                Utf8PathBuf::from("/abs/build/libsqlite3.a"),
            ],
            arguments: vec![],
            link_libs: strs(&["pthread", "m"]),
            frameworks: strs(&["CoreFoundation"]),
            description: "LINK /abs/build/app".to_owned(),
        });
        let lowered = lower(Dialect::GnuLike, &action);
        assert_eq!(
            lowered.command,
            strs(&[
                "/usr/bin/cc",
                "/abs/build/main.o",
                "/abs/build/libsqlite3.a",
                "-lpthread",
                "-lm",
                "-framework",
                "CoreFoundation",
                "-o",
                "/abs/build/app",
            ])
        );
    }

    #[test]
    fn msvc_link_lowers_link_libs_as_dot_lib_inputs() {
        let action = BuildAction::Link(LinkAction {
            linker: Utf8PathBuf::from("cl.exe"),
            target: None,
            sysroot: None,
            output: Utf8PathBuf::from("C:/build/app.exe"),
            produces: LinkOutput::Executable,
            rpath: Vec::new(),
            inputs: vec![Utf8PathBuf::from("C:/build/main.obj")],
            arguments: vec![],
            link_libs: strs(&["user32"]),
            frameworks: vec![],
            description: "LINK C:/build/app.exe".to_owned(),
        });
        let lowered = lower(Dialect::Msvc, &action);
        assert_eq!(
            lowered.command,
            strs(&[
                "cl.exe",
                "/nologo",
                "C:/build/main.obj",
                "user32.lib",
                "/FeC:/build/app.exe",
                "/link",
                "/SUBSYSTEM:CONSOLE",
            ])
        );
    }
}
