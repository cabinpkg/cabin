//! Lower the semantic [`BuildAction`] IR into concrete command argv
//! for a [`Dialect`].
//!
//! This is the single point where compile/assemble/archive/link intent becomes
//! a real command line. [`lower()`] dispatches on the dialect; the
//! GNU/Clang and MSVC spellings live side by side below.  The planner,
//! the IR, and the Ninja writer never spell a flag themselves - they
//! call [`lower()`] (or [`compile_argv`] for the compilation database).

#[cfg(test)]
use camino::Utf8Path;
use camino::Utf8PathBuf;
use vstd::prelude::*;

#[cfg(test)]
use cabin_core::CStandard;
use cabin_core::{
    CompilerKind, CxxStandard, FpContract, InstructionSet, LanguageStandard, OptLevel,
    SourceLanguage, Sysroot,
};

use crate::action::{
    ArchiveAction, AssembleAction, BuildAction, CollateAction, CompileAction, CompileMode,
    LinkAction, LinkOutput, ModuleFormat, PchFormat, PchUse, SharedLibraryFormat,
};
use crate::dialect::Dialect;
use crate::products::owned;
use crate::trusted::{leaf_string, path_str};
#[cfg(verus_only)]
use crate::{
    action::{CollateUnit, CompileArguments},
    dialect::{rsp_encodes, windows_rsp},
    products::{edge_outputs, map_file},
    trusted::{leaf_text, path_text, same_path},
};
#[cfg(verus_only)]
use cabin_core::language_standard::{
    iso_std_text, language_of, lemma_iso_prefix, msvc_has_std, msvc_std_text,
};
#[cfg(verus_only)]
use cabin_core::profile::opt_level_spellings;
#[cfg(verus_only)]
use vstd::string::StringSliceAdditionalSpecFns;
#[verus_verify]
const NULL_DEVICE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// A fully-lowered action: the backend artifact the Ninja writer
/// renders.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct LoweredAction {
    /// Categorization the backend switches on to pick a rule.
    pub kind: LoweredActionKind,
    /// Inputs that participate in the command.
    pub inputs: Vec<Utf8PathBuf>,
    /// Files the action reads beside its inputs, which rerun it when
    /// they change.
    pub implicit_inputs: Vec<Utf8PathBuf>,
    /// Files this action produces.
    pub outputs: Vec<Utf8PathBuf>,
    /// The one of [`Self::outputs`] that holds what the command prints
    /// to its standard output.
    pub stdout: Option<Utf8PathBuf>,
    /// The Ninja dyndep file that names the module files the action
    /// reads and writes, which exist only once its target is collated.
    pub dyndep: Option<Utf8PathBuf>,
    /// Optional Makefile-style depfile path.  The GNU/Clang dialect
    /// and a `clang-cl` compile with [`CompileAction::clang_depfile`]
    /// populate this; the MSVC dialect otherwise tracks dependencies
    /// through Ninja's `deps = msvc` and leaves it `None`.
    pub depfile: Option<Utf8PathBuf>,
    /// Argv-style command, ready to be shell-quoted by the backend.
    /// Empty for [`LoweredActionKind::CollateModules`], which the
    /// backend runs itself.
    pub command: Vec<String>,
    /// Short, human-readable description for build output.
    pub description: String,
}

/// Categorization of a lowered action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[verus_verify]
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
    /// Report the modules a C++ translation unit declares and imports.
    ScanCpp,
    /// Collate a target's scans into its compiles' module files.
    CollateModules,
}

/// Why a compile has no command line in a dialect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[verus_verify]
pub enum Unlowerable {
    /// GCC reads a precompiled header through a stub, and the compile
    /// names none.
    GccPchWithoutStub,
    /// The driver cannot lower this module configuration.
    ModuleDialect,
    /// The standard has no stable `/std:` flag.
    MsvcStandard,
    /// `cl` has no GNU dialect mode.
    MsvcGnuExtensions,
}

impl std::fmt::Display for Unlowerable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::GccPchWithoutStub => {
                "GCC reads a precompiled header through a stub, and the compile names none"
            }
            Self::ModuleDialect => "the driver does not support this module configuration",
            Self::MsvcStandard => "the standard has no stable `/std:` flag",
            Self::MsvcGnuExtensions => "the MSVC dialect has no GNU extensions mode",
        })
    }
}

impl std::error::Error for Unlowerable {}

/// Lower one semantic [`BuildAction`] for `dialect`.
///
/// # Errors
/// [`Unlowerable`] when the action is a compile `dialect` has no
/// command line for.  `cabin_build::validate_planned_standards`
/// reports the two a manifest can ask for with their targets, so it
/// runs first.
#[verus_spec(lowered =>
    ensures
        match lowered {
            Ok(edge) => lowerable(dialect, *action) && lowers_with_description(dialect, *action, edge),
            Err(reason) => {
                &&& !lowerable(dialect, *action)
                &&& *action matches BuildAction::Compile(compile) && refuses(reason, dialect, compile)
            },
        },
)]
pub fn lower(dialect: Dialect, action: &BuildAction) -> Result<LoweredAction, Unlowerable> {
    let refusal = match action {
        BuildAction::Compile(compile) => compile_refusal(dialect, compile),
        _ => None,
    };
    match refusal {
        Some(reason) => Err(reason),
        None => Ok(edge(dialect, action)),
    }
}

verus! {

/// The rule `action`'s edge runs under.
pub open spec fn edge_kind(action: BuildAction) -> LoweredActionKind {
    match action {
        BuildAction::Compile(compile) => match (compile.mode, language_of(compile.standard)) {
            (CompileMode::Scan { .. }, _) => LoweredActionKind::ScanCpp,
            (CompileMode::SyntaxOnly { .. }, SourceLanguage::C) => LoweredActionKind::SyntaxCheckC,
            (CompileMode::SyntaxOnly { .. }, SourceLanguage::Cxx) => LoweredActionKind::SyntaxCheckCpp,
            (_, SourceLanguage::C) => LoweredActionKind::CompileC,
            (_, SourceLanguage::Cxx) => LoweredActionKind::CompileCpp,
        },
        BuildAction::Assemble(_) => LoweredActionKind::Assemble,
        BuildAction::Archive(_) => LoweredActionKind::ArchiveStaticLibrary,
        BuildAction::Link(_) => LoweredActionKind::LinkExecutable,
        BuildAction::Collate(_) => LoweredActionKind::CollateModules,
    }
}

/// The scan of each of `units`.
pub open spec fn unit_scans(units: Seq<CollateUnit>) -> Seq<Utf8PathBuf> {
    units.map_values(|unit: CollateUnit| unit.scan)
}

/// The module table of each of a collation's `dependencies`.
pub open spec fn tables(dependencies: Seq<(Utf8PathBuf, bool)>) -> Seq<Utf8PathBuf> {
    dependencies.map_values(|dependency: (Utf8PathBuf, bool)| dependency.0)
}

/// The inputs of `action`'s edge, in the command's order: a source,
/// the objects and libraries of an archive or a link, the scans of a
/// collation.
pub open spec fn edge_inputs(action: BuildAction) -> Seq<Utf8PathBuf> {
    match action {
        BuildAction::Compile(compile) => if compile.mode matches CompileMode::HeaderUnit { system: true, .. } {
            seq![]
        } else {
            seq![compile.source]
        },
        BuildAction::Assemble(assemble) => seq![assemble.source],
        BuildAction::Archive(archive) => archive.inputs@,
        BuildAction::Link(link) => link.inputs@,
        BuildAction::Collate(collate) => unit_scans(collate.units@),
    }
}

/// The implicit inputs of `action`'s edge: the module map of a compile
/// that is no scan, the precompiled header a compile reads in its
/// binary form, the files that its flags name, the header map and the
/// compiled header units in import order, the module tables of a
/// collation's dependencies, and the stamp of a link that has one with
/// the files that its flags name. The original headers a command reads
/// are left to the depfile or `/showIncludes`.
pub open spec fn edge_implicit_inputs(action: BuildAction) -> Seq<Utf8PathBuf> {
    match action {
        BuildAction::Compile(compile) => {
            let map = match (compile.mode, compile.modules) {
                (CompileMode::Scan { .. }, _) | (_, None) => seq![],
                (_, Some(modules)) => seq![modules.map],
            };
            let header = match compile.pch {
                Some(PchUse::Binary(pch)) => seq![pch.artifact],
                _ => seq![],
            };
            map + header + compile.flag_files@ + map_file(compile.header_map)
                + compile.header_units@
        },
        BuildAction::Collate(collate) => tables(collate.dependencies@),
        BuildAction::Link(link) => {
            let stamp = match link.rerun_stamp {
                Some(stamp) => seq![stamp],
                None => seq![],
            };
            stamp + link.flag_files@
        },
        _ => seq![],
    }
}

/// The output that holds what `action`'s command prints: the report of
/// a scan a scanner makes.
pub open spec fn edge_stdout(action: BuildAction) -> Option<Utf8PathBuf> {
    match action {
        BuildAction::Compile(compile) => match compile.mode {
            CompileMode::Scan { report, scanner: Some(_) } => Some(report),
            _ => None,
        },
        _ => None,
    }
}

/// The dyndep file that tells Ninja which module files `action` reads
/// and writes: that of a compile, other than a scan, in a build of
/// C++ modules.
pub open spec fn edge_dyndep(action: BuildAction) -> Option<Utf8PathBuf> {
    match action {
        BuildAction::Compile(compile) => match (compile.mode, compile.modules) {
            (CompileMode::Scan { .. }, _) | (_, None) => None,
            (_, Some(modules)) => Some(modules.dyndep),
        },
        _ => None,
    }
}

/// The depfile Ninja reads for `action`: the one the action asks for,
/// unless the tool reports what it reads another way (`cl` through
/// `/showIncludes`) or not at all (`ml64`).
pub open spec fn edge_depfile(dialect: Dialect, action: BuildAction) -> Option<Utf8PathBuf> {
    match action {
        BuildAction::Compile(compile) => if dialect == Dialect::Msvc && !compile.clang_depfile {
            None
        } else {
            compile.depfile
        },
        BuildAction::Assemble(assemble) => if dialect == Dialect::GnuLike {
            assemble.depfile
        } else {
            None
        },
        _ => None,
    }
}

/// The build effects of lowering. Output separation and input
/// placement use these independently of the progress text.
pub open spec fn lowers(dialect: Dialect, action: BuildAction, edge: LoweredAction) -> bool {
    &&& edge.kind == edge_kind(action)
    &&& edge.inputs@ == edge_inputs(action)
    &&& edge.implicit_inputs@ == edge_implicit_inputs(action)
    &&& edge.outputs@ == edge_outputs(action)
    &&& edge.stdout == edge_stdout(action)
    &&& edge.dyndep == edge_dyndep(action)
    &&& edge.depfile == edge_depfile(dialect, action)
    &&& words(edge.command@) == command_spec(dialect, action)
}

/// [`lower()`] also preserves the planner's progress text, including
/// for scans and checks that share the compile action.
pub open spec fn lowers_with_description(
    dialect: Dialect, action: BuildAction, edge: LoweredAction,
) -> bool {
    &&& lowers(dialect, action, edge)
    &&& edge.description@ == match action {
        BuildAction::Compile(compile) => compile.description@,
        BuildAction::Assemble(assemble) => assemble.description@,
        BuildAction::Archive(archive) => archive.description@,
        BuildAction::Link(link) => link.description@,
        BuildAction::Collate(collate) => collate.description@,
    }
}

/// The file an edge's standard output is captured to is one of its
/// outputs, and a depfile on an edge is among its action's products.
pub proof fn lemma_edge_writes_products(dialect: Dialect, action: BuildAction)
    ensures
        edge_stdout(action) matches Some(file) ==> edge_outputs(action).contains(file),
        edge_depfile(dialect, action) is Some ==> edge_depfile(dialect, action)
            == crate::products::depfile(action),
{
    if let Some(file) = edge_stdout(action) {
        assert(edge_outputs(action)[0] == file);
    }
}

} // verus!

/// The edge that runs `action`.
#[verus_spec(edge =>
    requires lowerable(dialect, *action),
    ensures lowers_with_description(dialect, *action, edge),
)]
fn edge(dialect: Dialect, action: &BuildAction) -> LoweredAction {
    let outputs = owned(action.outputs().as_slice());
    match action {
        BuildAction::Compile(compile) => lower_compile(dialect, compile, outputs),
        BuildAction::Assemble(assemble) => lower_assemble(dialect, assemble, outputs),
        BuildAction::Archive(archive) => lower_archive(dialect, archive, outputs),
        BuildAction::Link(link) => lower_link(dialect, link, outputs),
        BuildAction::Collate(collate) => lower_collate(collate, outputs),
    }
}

#[verus_spec(edge =>
    requires
        outputs@ == edge_outputs(BuildAction::Compile(*compile)),
        compile_lowerable(dialect, *compile),
    ensures lowers_with_description(dialect, BuildAction::Compile(*compile), edge),
)]
fn lower_compile(
    dialect: Dialect,
    compile: &CompileAction,
    outputs: Vec<Utf8PathBuf>,
) -> LoweredAction {
    let command = compile_command(dialect, compile);
    let language = compile.standard.language();
    let kind = match (&compile.mode, language) {
        (
            CompileMode::Object | CompileMode::Precompile(_) | CompileMode::HeaderUnit { .. },
            SourceLanguage::C,
        ) => LoweredActionKind::CompileC,
        (
            CompileMode::Object | CompileMode::Precompile(_) | CompileMode::HeaderUnit { .. },
            SourceLanguage::Cxx,
        ) => LoweredActionKind::CompileCpp,
        (CompileMode::SyntaxOnly { .. }, SourceLanguage::C) => LoweredActionKind::SyntaxCheckC,
        (CompileMode::SyntaxOnly { .. }, SourceLanguage::Cxx) => LoweredActionKind::SyntaxCheckCpp,
        (CompileMode::Scan { .. }, _) => LoweredActionKind::ScanCpp,
    };
    let depfile = match dialect {
        // `cl` reports what it includes through `/showIncludes`.
        Dialect::Msvc if !compile.clang_depfile => None,
        Dialect::GnuLike | Dialect::Msvc => compile.depfile.clone(),
    };
    let mut implicit_inputs = Vec::new();
    let mut stdout = None;
    let mut dyndep = None;
    match &compile.mode {
        // The scan finds named imports. It can already read header units.
        CompileMode::Scan { report, scanner } => {
            // `clang-scan-deps` prints its report.
            if scanner.is_some() {
                stdout = Some(report.clone());
            }
        }
        _ => {
            if let Some(modules) = &compile.modules {
                implicit_inputs.push(modules.map.clone());
                dyndep = Some(modules.dyndep.clone());
            }
        }
    }
    if let Some(PchUse::Binary(pch)) = &compile.pch {
        implicit_inputs.push(pch.artifact.clone());
    }
    let mut files = compile.flag_files.clone();
    implicit_inputs.append(&mut files);
    if let Some(map) = &compile.header_map {
        implicit_inputs.push(map.file.clone());
    }
    let mut units = compile.header_units.clone();
    implicit_inputs.append(&mut units);
    // The compiler resolves a system name in its include search and writes
    // the file it found to the depfile.
    let inputs = match compile.mode {
        CompileMode::HeaderUnit { system: true, .. } => Vec::new(),
        _ => vec![compile.source.clone()],
    };
    proof! {
        assert(implicit_inputs@ =~= edge_implicit_inputs(BuildAction::Compile(*compile)));
        assert(inputs@ =~= edge_inputs(BuildAction::Compile(*compile)));
    }
    LoweredAction {
        kind,
        inputs,
        implicit_inputs,
        outputs,
        stdout,
        dyndep,
        depfile,
        command,
        description: compile.description.clone(),
    }
}

verus! {

fn lower_collate(collate: &CollateAction, outputs: Vec<Utf8PathBuf>) -> (edge: LoweredAction)
    requires
        outputs@ == edge_outputs(BuildAction::Collate(*collate)),
    ensures
        forall|dialect: Dialect| lowers_with_description(dialect, BuildAction::Collate(*collate), edge),
{
    let mut inputs = Vec::new();
    for unit in iter: &collate.units
        invariant
            inputs@.len() == iter.index(),
            forall|i: int| 0 <= i < iter.index() ==> #[trigger] inputs@[i] == collate.units@[i].scan,
    {
        inputs.push(unit.scan.clone());
    }
    assert(inputs@ =~= unit_scans(collate.units@));
    let mut implicit_inputs = Vec::new();
    for dependency in iter: &collate.dependencies
        invariant
            implicit_inputs@.len() == iter.index(),
            forall|i: int| 0 <= i < iter.index() ==> #[trigger] implicit_inputs@[i]
                == collate.dependencies@[i].0,
    {
        implicit_inputs.push(dependency.0.clone());
    }
    assert(implicit_inputs@ =~= tables(collate.dependencies@));
    let command = Vec::new();
    assert(words(command@) =~= seq![]);
    LoweredAction {
        kind: LoweredActionKind::CollateModules,
        inputs,
        implicit_inputs,
        outputs,
        stdout: None,
        dyndep: None,
        depfile: None,
        // The backend runs a collation itself.
        command,
        description: collate.description.clone(),
    }
}

} // verus!

// ---------------------------------------------------------------
// The argv of an archive, a link and an assemble.
// ---------------------------------------------------------------

verus! {

/// The text of each of `command`'s words.
pub open spec fn words(command: Seq<String>) -> Seq<Seq<char>> {
    command.map_values(|word: String| word@)
}

/// The text of each of `paths`.
pub open spec fn texts(paths: Seq<Utf8PathBuf>) -> Seq<Seq<char>> {
    paths.map_values(|path: Utf8PathBuf| path_text(path))
}

/// Each of `items`, with `prefix` before it and `suffix` after it.
pub open spec fn wrapped(prefix: Seq<char>, items: Seq<Seq<char>>, suffix: Seq<char>) -> Seq<
    Seq<char>,
> {
    items.map_values(|item: Seq<char>| prefix + item + suffix)
}

/// Each of `items`, with the words of `head` before it.
pub open spec fn grouped(head: Seq<Seq<char>>, items: Seq<Seq<char>>) -> Seq<Seq<char>>
    decreases items.len(),
{
    if items.len() == 0 {
        seq![]
    } else {
        grouped(head, items.drop_last()) + head + seq![items.last()]
    }
}

/// The words that hand `name` to the linker through the GCC/Clang
/// driver, one `-Xlinker` each, before the value.
pub open spec fn xlinker(name: Seq<char>) -> Seq<Seq<char>> {
    seq!["-Xlinker"@, name, "-Xlinker"@]
}

/// `--target=<triple>` and the sysroot, right after the driver.
pub open spec fn target_words(target: Option<String>, sysroot: Option<Sysroot>) -> Seq<Seq<char>> {
    let triple = match target {
        Some(triple) => seq!["--target="@ + triple@],
        None => seq![],
    };
    let root = match sysroot {
        Some(sysroot) => if sysroot.apple {
            seq!["-isysroot"@, path_text(sysroot.path)]
        } else {
            seq!["--sysroot="@ + path_text(sysroot.path)]
        },
        None => seq![],
    };
    triple + root
}

/// GNU `ar crs <lib> <obj>...`.
pub open spec fn gnu_archive_words(archive: ArchiveAction) -> Seq<Seq<char>> {
    seq![path_text(archive.archiver), "crs"@, path_text(archive.output)] + texts(archive.inputs@)
}

/// `lib /nologo /OUT:<lib> <obj>...`.
pub open spec fn msvc_archive_words(archive: ArchiveAction) -> Seq<Seq<char>> {
    seq![path_text(archive.archiver), "/nologo"@, "/OUT:"@ + path_text(archive.output)] + texts(
        archive.inputs@,
    )
}

/// What `-shared` or its equivalent adds to a GNU link.
pub open spec fn gnu_shared_words(produces: LinkOutput) -> Seq<Seq<char>> {
    match produces {
        LinkOutput::Executable => seq![],
        LinkOutput::SharedLibrary(format) => match format {
            SharedLibraryFormat::MachO => seq!["-dynamiclib"@],
            SharedLibraryFormat::MachOBundle => seq!["-bundle"@, "-undefined"@, "dynamic_lookup"@],
            SharedLibraryFormat::Elf | SharedLibraryFormat::Coff { .. } => seq!["-shared"@],
        },
    }
}

/// What a link says to name a shared library: for ELF and Mach-O the
/// name the library records for itself, `leaf_text` of the output,
/// and for COFF the import library to write.  That `leaf_text` is
/// the file name and not the build-tree path (or the whole spelling
/// of a path with no file name) is `leaf_string`'s body, which Verus
/// does not read.
pub open spec fn gnu_name_words(link: LinkAction) -> Seq<Seq<char>> {
    match link.produces {
        LinkOutput::Executable => seq![],
        LinkOutput::SharedLibrary(format) => match format {
            SharedLibraryFormat::Elf => xlinker("-soname"@) + seq![leaf_text(link.output)],
            SharedLibraryFormat::MachO => seq!["-install_name"@, "@rpath/"@ + leaf_text(link.output)],
            SharedLibraryFormat::MachOBundle => seq![],
            SharedLibraryFormat::Coff { import_library } => xlinker("--out-implib"@) + seq![
                path_text(import_library),
            ],
        },
    }
}

/// What a GNU link says before its inputs: the driver, its target,
/// and the kind of output.
pub open spec fn gnu_link_head_words(link: LinkAction) -> Seq<Seq<char>> {
    seq![path_text(link.linker)] + target_words(link.target, link.sysroot) + gnu_shared_words(
        link.produces,
    )
}

/// The input, argument and library words of a GNU link, in the
/// order of the command line.
pub open spec fn gnu_link_middle(link: LinkAction) -> Seq<Seq<char>> {
    texts(link.inputs@) + words(link.arguments@) + wrapped("-l"@, words(link.link_libs@), ""@)
}

/// What a GNU link says after its libraries: frameworks, the name a
/// shared library records, run paths, and the output.
pub open spec fn gnu_link_tail_words(link: LinkAction) -> Seq<Seq<char>> {
    grouped(seq!["-framework"@], words(link.frameworks@)) + grouped(
        xlinker("-weak_framework"@),
        words(link.weak_frameworks@),
    ) + gnu_name_words(link) + grouped(xlinker("-rpath"@), texts(link.rpath@)) + grouped(
        xlinker("-rpath-link"@),
        texts(link.rpath_link@),
    ) + seq![
        "-o"@,
        path_text(link.output),
    ]
}

/// `<driver> [-shared] <inputs...> <ldflags...> -l<lib>... -framework <name>...
/// -Xlinker -weak_framework -Xlinker <name>... -o <output>`.
pub open spec fn gnu_link_words(link: LinkAction) -> Seq<Seq<char>> {
    gnu_link_head_words(link) + gnu_link_middle(link) + gnu_link_tail_words(link)
}

/// What a MSVC link says of the kind of output, after `/link`.
pub open spec fn msvc_kind_words(produces: LinkOutput) -> Seq<Seq<char>> {
    match produces {
        LinkOutput::Executable => seq!["/SUBSYSTEM:CONSOLE"@],
        LinkOutput::SharedLibrary(format) => match format {
            SharedLibraryFormat::Coff { import_library } => seq![
                "/DLL"@,
                "/IMPLIB:"@ + path_text(import_library),
            ],
            _ => seq!["/DLL"@],
        },
    }
}

/// `<driver> /nologo <inputs...> <lib>.lib... /Fe<exe> /link <kind> <ldflags...>`.
pub open spec fn msvc_link_words(link: LinkAction) -> Seq<Seq<char>> {
    seq![path_text(link.linker), "/nologo"@] + texts(link.inputs@) + wrapped(
        ""@,
        words(link.link_libs@),
        ".lib"@,
    ) + seq!["/Fe"@ + path_text(link.output), "/link"@] + msvc_kind_words(link.produces) + words(
        link.arguments@,
    )
}

/// The `-MD -MF <depfile>` of a GNU assemble.
pub open spec fn gnu_depfile_words(depfile: Option<Utf8PathBuf>) -> Seq<Seq<char>> {
    match depfile {
        Some(depfile) => seq!["-MD"@, "-MF"@, path_text(depfile)],
        None => seq![],
    }
}

/// What a GNU assemble says after its depfile: defines, include
/// directories, `-fPIC`, and the source and object.
pub open spec fn gnu_assemble_rest(assemble: AssembleAction) -> Seq<Seq<char>> {
    wrapped("-D"@, words(assemble.defines@), ""@) + grouped(
        seq!["-I"@],
        texts(assemble.include_dirs@),
    ) + (if assemble.pic {
        seq!["-fPIC"@]
    } else {
        seq![]
    }) + seq!["-c"@, path_text(assemble.source), "-o"@, path_text(assemble.object)]
}

/// `<assembler> <target> -MD -MF <depfile> -D<define>... -I <dir>... -fPIC -c <src> -o <obj>`.
pub open spec fn gnu_assemble_words(assemble: AssembleAction) -> Seq<Seq<char>> {
    seq![path_text(assemble.assembler)] + target_words(
        assemble.target,
        assemble.sysroot,
    ) + gnu_depfile_words(assemble.depfile) + gnu_assemble_rest(assemble)
}

/// `<assembler> /nologo /c /D<define>... /I <dir>... /Fo <obj> <src>`.
pub open spec fn msvc_assemble_words(assemble: AssembleAction) -> Seq<Seq<char>> {
    seq![path_text(assemble.assembler), "/nologo"@, "/c"@] + wrapped(
        "/D"@,
        words(assemble.defines@),
        ""@,
    ) + grouped(seq!["/I"@], texts(assemble.include_dirs@)) + seq![
        "/Fo"@,
        path_text(assemble.object),
        path_text(assemble.source),
    ]
}

/// `flag`, when `on`.
pub open spec fn flag_if(on: bool, flag: Seq<char>) -> Seq<Seq<char>> {
    if on {
        seq![flag]
    } else {
        seq![]
    }
}

pub open spec fn isa_flag_text(isa: InstructionSet) -> Seq<char> {
    "-m"@ + cabin_core::model::instruction_set_name(isa)
}

/// The `-m<name>` word of each of `sets`.
pub open spec fn isa_words(sets: Seq<InstructionSet>) -> Seq<Seq<char>> {
    sets.map_values(|isa: InstructionSet| isa_flag_text(isa))
}

/// The set naming the `/arch:` that `cl` takes for `set`, if any:
/// AVX-512's parts share one, and F16C and FMA, which extend AVX and
/// have none of their own, take AVX's.
pub open spec fn msvc_arch(set: InstructionSet) -> Option<InstructionSet> {
    match set {
        InstructionSet::Sse2 | InstructionSet::Sse3 | InstructionSet::Ssse3
        | InstructionSet::Sse41 | InstructionSet::Sse42 => None,
        InstructionSet::Avx | InstructionSet::F16c | InstructionSet::Fma => Some(
            InstructionSet::Avx,
        ),
        InstructionSet::Avx2 => Some(InstructionSet::Avx2),
        InstructionSet::Avx512f | InstructionSet::Avx512cd | InstructionSet::Avx512bw
        | InstructionSet::Avx512dq | InstructionSet::Avx512vl => Some(InstructionSet::Avx512f),
    }
}

/// Whether one of `sets` takes the `/arch:` that `arch` names.
pub open spec fn takes_msvc_arch(sets: Seq<InstructionSet>, arch: InstructionSet) -> bool {
    exists|i: int| 0 <= i < sets.len() && msvc_arch(#[trigger] sets[i]) == Some(arch)
}

/// The set naming the one `/arch:` that `cl` takes for `sets`, the
/// highest: AVX-512 over AVX2 over AVX, and none for SSE alone.
pub open spec fn highest_msvc_arch(sets: Seq<InstructionSet>) -> Option<InstructionSet> {
    if takes_msvc_arch(sets, InstructionSet::Avx512f) {
        Some(InstructionSet::Avx512f)
    } else if takes_msvc_arch(sets, InstructionSet::Avx2) {
        Some(InstructionSet::Avx2)
    } else if takes_msvc_arch(sets, InstructionSet::Avx) {
        Some(InstructionSet::Avx)
    } else {
        None
    }
}

/// The one `/arch:` word `cl` takes for `sets`.
pub open spec fn msvc_arch_words(sets: Seq<InstructionSet>) -> Seq<Seq<char>> {
    match highest_msvc_arch(sets) {
        Some(InstructionSet::Avx512f) => seq!["/arch:AVX512"@],
        Some(InstructionSet::Avx2) => seq!["/arch:AVX2"@],
        Some(_) => seq!["/arch:AVX"@],
        None => seq![],
    }
}

/// The instruction-set words of an MSVC compile: `clang-cl` takes the
/// GNU dialect's, `cl` its `/arch:`.
pub open spec fn msvc_isa_words(compile: CompileAction) -> Seq<Seq<char>> {
    let sets = compile.arguments.instruction_sets@;
    if compile.clang_cl {
        isa_words(sets)
    } else {
        msvc_arch_words(sets)
    }
}

/// Whether `pch` is one the planner lowers: GCC's has a stub.
pub open spec fn pch_lowerable(pch: PchUse) -> bool {
    match pch {
        PchUse::Binary(binary) => !(binary.format is Gcc && binary.stub is None),
        PchUse::Text(_) => true,
    }
}

/// GCC reads header units through a map and Clang without one, also as
/// clang-cl. cl does through a map too, writes an object beside each unit,
/// and takes the path of its header. Only cl scans and reads IFCs, and it
/// runs its own scanner.
pub open spec fn module_dialect(dialect: Dialect, compile: CompileAction) -> bool {
    &&& (compile.mode is HeaderUnit || compile.header_units@.len() > 0 || compile.header_map is Some
        || compile.arguments.enable_cxx_modules) ==> {
            &&& compile.standard matches LanguageStandard::Cxx(level)
                && (level is Cxx20 || level is Cxx23 || level is Cxx26)
            &&& match dialect {
                Dialect::GnuLike => {
                    &&& compile.modules matches Some(m) ==> if compile.header_map is Some {
                        m.format is Gcc
                    } else {
                        m.format is Clang
                    }
                    &&& compile.mode matches CompileMode::HeaderUnit { linked, .. } ==> linked is None
                },
                Dialect::Msvc => {
                    &&& !compile.arguments.enable_cxx_modules
                    &&& if compile.clang_cl {
                        compile.header_map is None
                    } else {
                        compile.header_units@.len() > 0 ==> compile.header_map is Some
                    }
                    &&& compile.mode matches CompileMode::HeaderUnit { system, linked }
                        ==> if compile.clang_cl {
                            // Only the depfile names the header of a system unit.
                            linked is None && (system ==> compile.clang_depfile && compile.depfile is Some)
                        } else {
                            !system && linked is Some
                        }
                },
            }
            &&& compile.mode is HeaderUnit ==> compile.modules is None && compile.pch is None
            &&& !(compile.mode is Precompile)
        }
    &&& match compile.modules {
        None => !(dialect is Msvc && compile.mode is Scan),
        Some(m) => match dialect {
            Dialect::GnuLike => m.format is Gcc || m.format is Clang,
            Dialect::Msvc => {
                &&& if compile.clang_cl { m.format is ClangCl }
                    else { m.format is Msvc && !compile.clang_depfile }
                &&& compile.standard matches LanguageStandard::Cxx(level)
                    && (level is Cxx20 || level is Cxx23 || level is Cxx26)
                &&& compile.mode matches CompileMode::Scan { scanner, .. } ==> {
                    &&& (scanner is Some) == compile.clang_cl
                    &&& compile.clang_cl ==> compile.clang_depfile && compile.depfile is Some
                }
            },
        },
    }
}

/// The compiles `dialect` has a command line for.
pub open spec fn compile_lowerable(dialect: Dialect, compile: CompileAction) -> bool {
    &&& compile.pch matches Some(pch) ==> pch_lowerable(pch)
    &&& module_dialect(dialect, compile)
    &&& dialect is Msvc ==> msvc_has_std(compile.standard) && !compile.gnu_extensions
}

/// Whether `reason` is true of `compile` in `dialect`.
pub open spec fn refuses(reason: Unlowerable, dialect: Dialect, compile: CompileAction) -> bool {
    match reason {
        Unlowerable::GccPchWithoutStub => compile.pch matches Some(pch) && !pch_lowerable(pch),
        Unlowerable::ModuleDialect => !module_dialect(dialect, compile),
        Unlowerable::MsvcStandard => dialect is Msvc && !msvc_has_std(compile.standard),
        Unlowerable::MsvcGnuExtensions => dialect is Msvc && compile.gnu_extensions,
    }
}

/// What a compile reads of `pch`, ahead of the flags a user adds.
pub open spec fn pch_words(dialect: Dialect, pch: PchUse) -> Seq<Seq<char>> {
    match pch {
        PchUse::Text(header) => match dialect {
            Dialect::GnuLike => seq!["-include"@, path_text(header)],
            Dialect::Msvc => seq!["/FI"@ + path_text(header)],
        },
        PchUse::Binary(binary) => match binary.format {
            PchFormat::Gcc => match binary.stub {
                Some(stub) => seq![
                    "-Winvalid-pch"@,
                    "-fpch-preprocess"@,
                    "-include"@,
                    path_text(stub),
                ],
                None => seq![],
            },
            PchFormat::Clang => seq!["-include-pch"@, path_text(binary.artifact)],
            PchFormat::Msvc => seq![
                "/Yu"@ + path_text(binary.header),
                "/FI"@ + path_text(binary.header),
                "/Fp"@ + path_text(binary.artifact),
            ],
        },
    }
}

/// What a compile reads of its precompiled header, if it has one.
pub open spec fn pch_option_words(dialect: Dialect, pch: Option<PchUse>) -> Seq<Seq<char>> {
    match pch {
        Some(pch) => pch_words(dialect, pch),
        None => seq![],
    }
}

/// GNU extensions replace only the leading `c` of the ISO level.
pub open spec fn gnu_std_text(standard: LanguageStandard, gnu_extensions: bool) -> Seq<char> {
    if gnu_extensions {
        "-std=gnu"@ + iso_std_text(standard).drop_first()
    } else {
        "-std="@ + iso_std_text(standard)
    }
}

/// A GNU compile's driver, target and sysroot, provider flags,
/// standard, optimization level and profile flags.
pub open spec fn gnu_compile_head_words(compile: CompileAction) -> Seq<Seq<char>> {
    let args = compile.arguments;
    seq![path_text(compile.compiler)] + target_words(compile.target, compile.sysroot) + words(
        args.provider_flags@,
    ) + seq![
        gnu_std_text(compile.standard, compile.gnu_extensions),
        opt_level_spellings(args.opt_level).1,
    ] + flag_if(args.debug_info, "-g"@) + flag_if(args.pic, "-fPIC"@) + flag_if(
        args.define_ndebug,
        "-DNDEBUG"@,
    )
}

/// A GNU compile's `-MD -MF <depfile>` and the `-MT` its mode needs:
/// the stamp of a syntax check, the report of a scan, the object of a
/// precompile.
pub open spec fn gnu_compile_dep_words(compile: CompileAction) -> Seq<Seq<char>> {
    match compile.depfile {
        None => seq![],
        Some(depfile) => gnu_depfile_words(compile.depfile) + match compile.mode {
            CompileMode::SyntaxOnly { stamp } => seq!["-MT"@, path_text(stamp)],
            CompileMode::Scan { report, .. } => seq!["-MT"@, path_text(report)],
            CompileMode::Precompile(_) => seq!["-MT"@, path_text(compile.object)],
            CompileMode::Object | CompileMode::HeaderUnit { .. } => seq![],
        },
    }
}

/// Whether the compile's target sets `fp-contract = "off"`.
pub open spec fn fp_contract_off(args: CompileArguments) -> bool {
    args.fp_contract matches Some(FpContract::Off)
}

/// A GNU compile's defines, include directories, system include
/// directories, instruction sets, floating-point settings, aliasing
/// rule, signed overflow and Objective-C reference counting.
pub open spec fn gnu_compile_include_words(compile: CompileAction) -> Seq<Seq<char>> {
    let args = compile.arguments;
    wrapped("-D"@, words(args.defines@), ""@) + grouped(seq!["-I"@], texts(args.include_dirs@))
        + grouped(seq!["-isystem"@], texts(args.system_include_dirs@)) + isa_words(
        args.instruction_sets@,
    ) + flag_if(fp_contract_off(args), "-ffp-contract=off"@) + flag_if(
        args.float_store,
        "-ffloat-store"@,
    ) + flag_if(!args.strict_aliasing, "-fno-strict-aliasing"@) + flag_if(
        args.wrapv,
        "-fwrapv"@,
    ) + flag_if(args.objc_arc, "-fobjc-arc"@)
}

/// The compiler runs on the host, even for a cross build.
pub open spec fn null_device_text() -> Seq<char> {
    if cfg!(windows) { "NUL"@ } else { "/dev/null"@ }
}

/// What a GNU compile says of its modules, ahead of the source.
pub open spec fn gnu_compile_module_words(compile: CompileAction) -> Seq<Seq<char>> {
    gnu_named_module_words(compile) + flag_if(compile.arguments.enable_cxx_modules, "-fcxx-modules"@)
        + header_unit_words(compile)
}

pub open spec fn mapper_char(windows: bool, c: char) -> char {
    if windows && c == '\\' { '/' } else { c }
}

/// How the command of a mapper program names a file. GCC 16 reads a
/// backslash there as an escape, earlier versions do not.
pub open spec fn mapper_text(windows: bool, file: Utf8PathBuf) -> Seq<char> {
    path_text(file).map_values(|c: char| mapper_char(windows, c))
}

/// How a GNU compile finds its header units. GCC reads a single map, so
/// a compile that reads named modules finds them in the collated one.
/// Its scan runs before that exists and needs the units, whose macros can
/// decide what it imports. GCC stops at a module that is not in a map it
/// reads itself, but with `-f` its own mapper program accepts any.
pub open spec fn header_unit_words(compile: CompileAction) -> Seq<Seq<char>> {
    match compile.header_map {
        None => wrapped("-fmodule-file="@, texts(compile.header_units@), ""@),
        Some(map) => {
            if compile.modules is None {
                seq!["-fmodules-ts"@, "-Mno-modules"@, "-fmodule-mapper="@ + path_text(map.file)]
            } else if compile.mode is Scan {
                seq!["-fmodule-mapper=|@g++-mapper-server -f - "@ + mapper_text(cfg!(windows), map.file)]
            } else {
                seq![]
            }
        },
    }
}

/// What a GNU compile says of its named modules.
pub open spec fn gnu_named_module_words(compile: CompileAction) -> Seq<Seq<char>> {
    let scan = compile.mode is Scan;
    match compile.modules {
        None => seq![],
        Some(modules) => match modules.format {
            ModuleFormat::ClangCl | ModuleFormat::Msvc => seq![],
            ModuleFormat::Clang => (if modules.interface is Some {
                seq!["-x"@, "c++-module"@]
            } else {
                seq![]
            }) + (if scan {
                seq![]
            } else {
                seq!["@"@ + path_text(modules.map)]
            }),
            ModuleFormat::Gcc => seq!["-fmodules-ts"@, "-x"@, "c++"@] + (if scan {
                seq![]
            } else {
                seq!["-fmodule-mapper="@ + path_text(modules.map), "-Mno-modules"@]
            }),
        },
    }
}

/// How GCC and Clang are told that the input is a header, or the name of a
/// system one, to compile into a unit.
pub open spec fn header_unit_kind_words(system: bool) -> Seq<Seq<char>> {
    seq![
        "-x"@,
        if system { "c++-system-header"@ } else { "c++-header"@ },
        if system { "-fmodule-header=system"@ } else { "-fmodule-header"@ },
    ]
}

/// The source and what the mode does with it, at the end of a GNU
/// compile.
pub open spec fn gnu_compile_mode_words(compile: CompileAction) -> Seq<Seq<char>> {
    let compiled = seq!["-c"@, path_text(compile.source), "-o"@, path_text(compile.object)];
    match compile.mode {
        CompileMode::Scan { report, .. } => if compile.modules matches Some(modules)
            && modules.format is Gcc {
            seq![
                "-E"@,
                path_text(compile.source),
                "-fdeps-file="@ + path_text(report),
                "-fdeps-target="@ + path_text(compile.object),
                "-fdeps-format=p1689r5"@,
                "-o"@,
                null_device_text(),
            ]
        } else {
            compiled
        },
        CompileMode::Object => compiled,
        CompileMode::HeaderUnit { system, .. } => flag_if(compile.header_map is Some, "-c"@)
            + header_unit_kind_words(system) + seq![
            path_text(compile.source),
            "-o"@,
            path_text(compile.object),
        ],
        CompileMode::SyntaxOnly { .. } => seq![path_text(compile.source), "-fsyntax-only"@],
        CompileMode::Precompile(pch) => (if same_path(compile.source, pch.header) {
            seq![]
        } else {
            seq!["-include"@, path_text(pch.header)]
        }) + seq![
            "-x"@,
            match language_of(compile.standard) {
                SourceLanguage::C => "c-header"@,
                SourceLanguage::Cxx => "c++-header"@,
            },
        ] + (if pch.format is Gcc {
            seq!["-c"@]
        } else {
            seq![]
        }) + seq![path_text(compile.source), "-o"@, path_text(compile.object)],
    }
}

/// The words of a GNU/Clang compile.
pub open spec fn gnu_compile_words(compile: CompileAction) -> Seq<Seq<char>> {
    gnu_compile_head_words(compile) + gnu_compile_dep_words(compile) + gnu_compile_include_words(
        compile,
    ) + pch_option_words(Dialect::GnuLike, compile.pch) + words(compile.arguments.extra_flags@)
        + gnu_compile_module_words(compile) + gnu_compile_mode_words(compile)
}

/// The `cl` word that forces the language of the source.
pub open spec fn msvc_source_text(language: SourceLanguage) -> Seq<char> {
    match language {
        SourceLanguage::C => "/Tc"@,
        SourceLanguage::Cxx => "/Tp"@,
    }
}

/// The `cl` flag of an optimization level.
pub open spec fn msvc_opt_text(opt: OptLevel) -> Seq<char> {
    match opt {
        OptLevel::O0 => "/Od"@,
        OptLevel::O1 | OptLevel::S | OptLevel::Z => "/O1"@,
        OptLevel::O2 | OptLevel::O3 => "/O2"@,
    }
}

/// Keep the response files of the modules and header units beside the
/// compiler so a long command can put the remaining arguments in another.
/// A scan reads the units, whose macros can decide what it imports.
pub open spec fn msvc_driver_words(compile: CompileAction) -> Seq<Seq<char>> {
    seq![path_text(compile.compiler)] + match compile.modules {
        Some(m) if !(compile.mode is Scan) => seq!["@"@ + path_text(m.map)],
        _ => seq![],
    } + match compile.header_map {
        Some(map) => seq!["@"@ + path_text(map.file)],
        None => seq![],
    }
}

/// An MSVC compile's driver, standard, optimization level and profile flags.
pub open spec fn msvc_compile_head_words(compile: CompileAction) -> Seq<Seq<char>> {
    let args = compile.arguments;
    msvc_driver_words(compile) + seq!["/nologo"@, "/utf-8"@, "/bigobj"@] + words(
        args.provider_flags@,
    ) + seq![msvc_std_text(compile.standard)] + flag_if(
        language_of(compile.standard) is Cxx,
        "/EHsc"@,
    ) + flag_if(language_of(compile.standard) is Cxx && args.zc_cplusplus, "/Zc:__cplusplus"@)
        + seq![msvc_opt_text(args.opt_level)] + flag_if(args.debug_info, "/Z7"@) + flag_if(
        args.define_ndebug,
        "/DNDEBUG"@,
    ) + flag_if(args.dynamic_runtime, "/MD"@)
}

/// How an MSVC compile has its includes reported: `clang-cl` writes
/// the depfile, `cl` prints `/showIncludes`.
pub open spec fn msvc_compile_dep_words(compile: CompileAction) -> Seq<Seq<char>> {
    match compile.depfile {
        None => seq![],
        Some(depfile) => if compile.clang_depfile {
            seq!["/clang:-MD"@, "/clang:-MF"@ + path_text(depfile)] + match compile.mode {
                CompileMode::SyntaxOnly { stamp } => seq!["/clang:-MT"@ + path_text(stamp)],
                CompileMode::Scan { report, .. } => seq!["/clang:-MQ"@ + path_text(report)],
                _ => seq![],
            }
        } else {
            seq!["/showIncludes"@]
        },
    }
}

/// An MSVC compile's defines, include directories, system include
/// directories, instruction sets and floating-point contraction.
pub open spec fn msvc_compile_include_words(compile: CompileAction) -> Seq<Seq<char>> {
    let args = compile.arguments;
    wrapped("/D"@, words(args.defines@), ""@) + grouped(seq!["/I"@], texts(args.include_dirs@))
        + flag_if(args.system_include_dirs@.len() > 0, "/external:W0"@) + grouped(
        seq!["/external:I"@],
        texts(args.system_include_dirs@),
    ) + msvc_isa_words(compile) + flag_if(
        compile.clang_cl && fp_contract_off(args),
        "/clang:-ffp-contract=off"@,
    )
}

/// What an MSVC precompile says of the header it writes.
pub open spec fn msvc_precompile_words(compile: CompileAction) -> Seq<Seq<char>> {
    match compile.mode {
        CompileMode::Precompile(pch) => seq![
            "/Yc"@ + path_text(pch.header),
            "/FI"@ + path_text(pch.header),
            "/Fp"@ + path_text(pch.artifact),
        ],
        _ => seq![],
    }
}

/// The source and what the mode does with it, at the end of an MSVC
/// compile.
pub open spec fn msvc_compile_mode_words(compile: CompileAction) -> Seq<Seq<char>> {
    let source = msvc_source_text(language_of(compile.standard)) + path_text(compile.source);
    match compile.mode {
        CompileMode::Scan { report, .. } if !compile.clang_cl => seq![
            "/TP"@, path_text(compile.source), "/Fo"@ + path_text(compile.object),
            "/scanDependencies"@, path_text(report),
        ],
        CompileMode::Object | CompileMode::Precompile(_) | CompileMode::Scan { .. } => seq!["-c"@] + (if
            compile.modules matches Some(m) && m.interface is Some {
            seq![if compile.clang_cl { "-xc++-module"@ } else { "/TP"@ }, path_text(compile.source)]
        } else {
            seq![source]
        }) + seq!["/Fo"@ + path_text(compile.object)],
        CompileMode::HeaderUnit { system, .. } if compile.clang_cl => header_unit_kind_words(system)
            + seq![path_text(compile.source), "/clang:-o"@ + path_text(compile.object)],
        CompileMode::HeaderUnit { linked, .. } => seq![
            "/exportHeader"@, path_text(compile.source),
            "/ifcOutput"@, path_text(compile.object), "/c"@,
        ] + match linked {
            Some(object) => seq!["/Fo"@ + path_text(object)],
            None => seq![],
        },
        CompileMode::SyntaxOnly { .. } => seq![source, "/Zs"@],
    }
}

/// The header units that `clang-cl` reads. `cl` finds them in the map that
/// [`msvc_driver_words`] names.
pub open spec fn clang_cl_unit_words(compile: CompileAction) -> Seq<Seq<char>> {
    if compile.clang_cl {
        wrapped("-fmodule-file="@, texts(compile.header_units@), ""@)
    } else {
        seq![]
    }
}

/// The words of an MSVC compile.
pub open spec fn msvc_compile_words(compile: CompileAction) -> Seq<Seq<char>> {
    msvc_compile_head_words(compile) + msvc_compile_dep_words(compile) + msvc_compile_include_words(
        compile,
    ) + pch_option_words(Dialect::Msvc, compile.pch) + msvc_precompile_words(compile) + words(
        compile.arguments.extra_flags@,
    ) + clang_cl_unit_words(compile) + msvc_compile_mode_words(compile)
}

/// The words of a compile's compiler command line, without a scanner
/// or a compiler wrapper in front.
pub open spec fn compile_argv_words(dialect: Dialect, compile: CompileAction) -> Seq<Seq<char>> {
    match dialect {
        Dialect::GnuLike => gnu_compile_words(compile),
        Dialect::Msvc => msvc_compile_words(compile),
    }
}

/// What goes in front of a compile's argv: its scanner, or its
/// compiler wrapper.  A scan takes no wrapper.
pub open spec fn compile_front_words(compile: CompileAction) -> Seq<Seq<char>> {
    match compile.mode {
        CompileMode::Scan { scanner, .. } => match scanner {
            Some(scanner) => seq![path_text(scanner), "-format=p1689"@, "--"@],
            None => seq![],
        },
        _ => match compile.compiler_wrapper {
            Some(wrapper) => seq![path_text(wrapper)],
            None => seq![],
        },
    }
}

/// The words of a compile's command.
pub open spec fn compile_command_words(dialect: Dialect, compile: CompileAction) -> Seq<Seq<char>> {
    compile_front_words(compile) + compile_argv_words(dialect, compile)
}

/// The tool `action`'s command runs, when it is one tool: the
/// archiver, the linker or the assembler.
pub open spec fn command_tool(action: BuildAction) -> Option<Utf8PathBuf> {
    match action {
        BuildAction::Archive(archive) => Some(archive.archiver),
        BuildAction::Link(link) => Some(link.linker),
        BuildAction::Assemble(assemble) => Some(assemble.assembler),
        _ => None,
    }
}

/// The words that must remain on the command line when the remaining
/// arguments go in a response file. An empty prefix keeps the command inline.
pub open spec fn response_prefix(
    dialect: Dialect, action: BuildAction, windows_host: bool,
) -> Seq<Seq<char>> {
    match action {
        BuildAction::Archive(a) => seq![path_text(a.archiver)],
        BuildAction::Link(l) => seq![path_text(l.linker)],
        BuildAction::Compile(c) if windows_host && dialect is Msvc
            && c.clang_cl && c.module_response is Some && c.compiler_wrapper is None =>
            compile_front_words(c) + msvc_driver_words(c),
        BuildAction::Compile(c) if windows_host && dialect is Msvc
            && !c.clang_cl && !c.clang_depfile && compile_front_words(c).len() == 0 =>
            msvc_driver_words(c),
        _ => seq![],
    }
}

/// The words of the command of `action` in `dialect`.  A collation
/// has none: `cabin-ninja` writes its own.
pub open spec fn command_spec(dialect: Dialect, action: BuildAction) -> Seq<Seq<char>> {
    match action {
        BuildAction::Archive(archive) => match dialect {
            Dialect::GnuLike => gnu_archive_words(archive),
            Dialect::Msvc => msvc_archive_words(archive),
        },
        BuildAction::Link(link) => match dialect {
            Dialect::GnuLike => gnu_link_words(link),
            Dialect::Msvc => msvc_link_words(link),
        },
        BuildAction::Assemble(assemble) => match dialect {
            Dialect::GnuLike => gnu_assemble_words(assemble),
            Dialect::Msvc => msvc_assemble_words(assemble),
        },
        BuildAction::Compile(compile) => compile_command_words(dialect, compile),
        BuildAction::Collate(_) => seq![],
    }
}

/// The actions `lower()` has an edge for: every one but a compile
/// without a command line.
pub open spec fn lowerable(dialect: Dialect, action: BuildAction) -> bool {
    action matches BuildAction::Compile(compile) ==> compile_lowerable(dialect, compile)
}

// What the specs say.

/// A run in the middle of a sequence is found where its prefix ends.
proof fn lemma_run(pre: Seq<Seq<char>>, run: Seq<Seq<char>>, post: Seq<Seq<char>>)
    ensures
        (pre + run + post).subrange(pre.len() as int, (pre.len() + run.len()) as int) =~= run,
{
}

/// `run` occurs in `w` as consecutive words.
pub open spec fn has_run(w: Seq<Seq<char>>, run: Seq<Seq<char>>) -> bool {
    exists|k: int| 0 <= k && k + run.len() <= w.len() && #[trigger] w.subrange(k, k + run.len() as int) == run
}

/// The first word of an archive's, a link's and an assemble's command
/// is the archiver, the linker and the assembler.
pub proof fn lemma_command_tool(dialect: Dialect, action: BuildAction)
    requires
        command_tool(action) is Some,
    ensures
        command_spec(dialect, action).len() > 0,
        command_spec(dialect, action)[0] == path_text(command_tool(action).unwrap()),
{
}

proof fn lemma_msvc_head_first(compile: CompileAction)
    ensures
        msvc_compile_head_words(compile).is_prefix_of(msvc_compile_words(compile)),
{
    hide(msvc_compile_head_words);
    hide(msvc_compile_dep_words);
    hide(msvc_compile_include_words);
    hide(pch_option_words);
    hide(msvc_precompile_words);
    hide(msvc_compile_mode_words);
}

proof fn lemma_msvc_driver_first(compile: CompileAction)
    ensures
        msvc_driver_words(compile).is_prefix_of(msvc_compile_words(compile)),
{
    hide(msvc_driver_words);
    hide(msvc_compile_words);
    lemma_msvc_head_first(compile);
    assert(msvc_driver_words(compile).is_prefix_of(msvc_compile_head_words(compile)));
}

/// The words a response file leaves out are the first of the command.
proof fn lemma_response_prefix(dialect: Dialect, action: BuildAction, windows_host: bool)
    ensures
        response_prefix(dialect, action, windows_host).is_prefix_of(command_spec(dialect, action)),
{
    hide(gnu_compile_words);
    hide(msvc_compile_words);
    hide(msvc_driver_words);
    hide(compile_front_words);
    match action {
        BuildAction::Archive(_) | BuildAction::Link(_) => lemma_command_tool(dialect, action),
        BuildAction::Compile(c) => {
            lemma_msvc_driver_first(c);
            if compile_front_words(c).len() == 0 {
                assert(compile_front_words(c) + msvc_compile_words(c) =~= msvc_compile_words(c));
            }
        },
        _ => {},
    }
}

proof fn lemma_gnu_link_inputs(link: LinkAction)
    ensures
        has_run(gnu_link_words(link), texts(link.inputs@)),
{
    let pre = gnu_link_head_words(link);
    let post = words(link.arguments@) + wrapped("-l"@, words(link.link_libs@), ""@)
        + gnu_link_tail_words(link);
    lemma_run(pre, texts(link.inputs@), post);
    assert(gnu_link_words(link) =~= pre + texts(link.inputs@) + post);
}

proof fn lemma_msvc_link_inputs(link: LinkAction)
    ensures
        has_run(msvc_link_words(link), texts(link.inputs@)),
{
    let pre = seq![path_text(link.linker), "/nologo"@];
    let post = wrapped(""@, words(link.link_libs@), ".lib"@) + seq![
        "/Fe"@ + path_text(link.output),
        "/link"@,
    ] + msvc_kind_words(link.produces) + words(link.arguments@);
    lemma_run(pre, texts(link.inputs@), post);
    assert(msvc_link_words(link) =~= pre + texts(link.inputs@) + post);
}

/// The inputs of an archive and of a link are one run of the command's
/// words, in order, duplicates kept, with nothing between them.
pub proof fn lemma_command_inputs(dialect: Dialect, action: BuildAction)
    requires
        action is Archive || action is Link,
    ensures
        has_run(command_spec(dialect, action), texts(edge_inputs(action))),
{
    match action {
        BuildAction::Archive(archive) => {
            let pre = match dialect {
                Dialect::GnuLike => seq![path_text(archive.archiver), "crs"@, path_text(archive.output)],
                Dialect::Msvc => seq![
                    path_text(archive.archiver),
                    "/nologo"@,
                    "/OUT:"@ + path_text(archive.output),
                ],
            };
            lemma_run(pre, texts(archive.inputs@), seq![]);
        },
        BuildAction::Link(link) => match dialect {
            Dialect::GnuLike => lemma_gnu_link_inputs(link),
            Dialect::Msvc => lemma_msvc_link_inputs(link),
        },
        _ => {},
    }
}

/// The source of an assemble is a word of its command.
pub proof fn lemma_assemble_source(dialect: Dialect, assemble: AssembleAction)
    ensures
        command_spec(dialect, BuildAction::Assemble(assemble)).contains(
            path_text(assemble.source),
        ),
{
    let w = command_spec(dialect, BuildAction::Assemble(assemble));
    match dialect {
        Dialect::GnuLike => assert(w[w.len() - 3] == path_text(assemble.source)),
        Dialect::Msvc => assert(w[w.len() - 1] == path_text(assemble.source)),
    }
}

/// What `lemma_command_output` says of the command's words.
pub open spec fn output_named(dialect: Dialect, action: BuildAction) -> bool {
    let w = command_spec(dialect, action);
    let output = path_text(edge_outputs(action)[0]);
    match (dialect, action) {
        (Dialect::GnuLike, BuildAction::Archive(_)) => w.len() > 2 && w[2] == output,
        (Dialect::GnuLike, _) => w.len() >= 2 && w[w.len() - 2] == "-o"@ && w[w.len() - 1]
            == output,
        (Dialect::Msvc, BuildAction::Archive(_)) => w.len() > 2 && w[2] == "/OUT:"@ + output,
        (Dialect::Msvc, BuildAction::Link(link)) => {
            let at = 2 + link.inputs@.len() + link.link_libs@.len();
            w.len() > at && w[at as int] == "/Fe"@ + output
        },
        (Dialect::Msvc, _) => w.len() >= 3 && w[w.len() - 3] == "/Fo"@ && w[w.len() - 2]
            == output,
    }
}

/// The output is named as the dialect names it, and it is the first
/// output of the action's edge.  GNU `ar` takes the archive as its
/// third word; the GNU link and assemble end in `-o <output>`; MSVC
/// names the archive `/OUT:<output>`, the link `/Fe<output>` right
/// after its inputs and libraries, and the assemble `/Fo <output>`
/// before its source, the last word.
pub proof fn lemma_command_output(dialect: Dialect, action: BuildAction)
    requires
        command_tool(action) is Some,
    ensures
        output_named(dialect, action),
{
    match (dialect, action) {
        (Dialect::Msvc, BuildAction::Link(link)) => {
            let pre = seq![path_text(link.linker), "/nologo"@] + texts(link.inputs@) + wrapped(
                ""@,
                words(link.link_libs@),
                ".lib"@,
            );
            let w = msvc_link_words(link);
        },
        (Dialect::Msvc, BuildAction::Assemble(assemble)) => {
            let tail = seq!["/Fo"@, path_text(assemble.object), path_text(assemble.source)];
            let w = msvc_assemble_words(assemble);
        },
        (Dialect::GnuLike, BuildAction::Archive(archive)) => {
            let head = seq![path_text(archive.archiver), "crs"@, path_text(archive.output)];
        },
        (Dialect::Msvc, BuildAction::Archive(archive)) => {
            let head = seq![
                path_text(archive.archiver),
                "/nologo"@,
                "/OUT:"@ + path_text(archive.output),
            ];
        },
        (Dialect::GnuLike, BuildAction::Link(link)) => {
            let tail = seq!["-o"@, path_text(link.output)];
            let w = gnu_link_words(link);
        },
        (Dialect::GnuLike, BuildAction::Assemble(assemble)) => {
            let tail = seq!["-o"@, path_text(assemble.object)];
            let w = gnu_assemble_words(assemble);
        },
        _ => {},
    }
}

/// The depfile Ninja reads for an assemble is the one its command
/// asks the assembler to write, `-MD -MF <depfile>`.  (For an
/// assemble whose edge has none the command has no such part:
/// `gnu_depfile_words` of `None` is empty, and the MSVC words do not
/// read the field.  A flag of the action may still spell `-MF`.)
pub proof fn lemma_assemble_depfile(dialect: Dialect, assemble: AssembleAction)
    ensures
        edge_depfile(dialect, BuildAction::Assemble(assemble)) matches Some(depfile) ==> has_run(
            command_spec(dialect, BuildAction::Assemble(assemble)),
            seq!["-MD"@, "-MF"@, path_text(depfile)],
        ),
{
    if dialect == Dialect::GnuLike && assemble.depfile is Some {
        let pre = seq![path_text(assemble.assembler)] + target_words(
            assemble.target,
            assemble.sysroot,
        );
        lemma_run(pre, gnu_depfile_words(assemble.depfile), gnu_assemble_rest(assemble));
    }
}

/// In a GNU link, the libraries follow every input and every user
/// link argument, in `link_libs` order, as `-l<lib>` words.
pub proof fn lemma_gnu_link_libs(link: LinkAction)
    ensures
        has_run(
            gnu_link_words(link),
            texts(link.inputs@) + words(link.arguments@) + wrapped("-l"@, words(link.link_libs@), ""@),
        ),
{
    lemma_run(gnu_link_head_words(link), gnu_link_middle(link), gnu_link_tail_words(link));
}

pub open spec fn scan_report(mode: CompileMode) -> Utf8PathBuf {
    match mode {
        CompileMode::Scan { report, .. } => report,
        _ => arbitrary(),
    }
}

pub open spec fn syntax_stamp(mode: CompileMode) -> Utf8PathBuf {
    match mode {
        CompileMode::SyntaxOnly { stamp } => stamp,
        _ => arbitrary(),
    }
}

pub open spec fn gcc_modules(compile: CompileAction) -> bool {
    compile.modules matches Some(modules) && modules.format is Gcc
}

/// A run of the words of a compile's argv is a run of the words of
/// its command, whatever the scanner or the wrapper puts in front.
proof fn lemma_command_has_run(dialect: Dialect, compile: CompileAction, run: Seq<Seq<char>>)
    requires
        has_run(compile_argv_words(dialect, compile), run),
    ensures
        has_run(compile_command_words(dialect, compile), run),
{
    let argv = compile_argv_words(dialect, compile);
    let k = choose|k: int|
        0 <= k && k + run.len() <= argv.len() && #[trigger] argv.subrange(k, k + run.len() as int)
            == run;
    let front = compile_front_words(compile);
    let w = compile_command_words(dialect, compile);
    assert(w =~= front + argv);
    assert(w.subrange(front.len() + k, front.len() + k + run.len() as int) =~= run);
}

/// A run of the words of a compile's argv is a run of the words of
/// its command, whatever the scanner or the wrapper puts in front.
proof fn lemma_command_run(
    dialect: Dialect,
    compile: CompileAction,
    pre: Seq<Seq<char>>,
    run: Seq<Seq<char>>,
    post: Seq<Seq<char>>,
)
    requires
        compile_argv_words(dialect, compile) =~= pre + run + post,
    ensures
        has_run(compile_command_words(dialect, compile), run),
{
    let front = compile_front_words(compile);
    let w = compile_command_words(dialect, compile);
    assert(w =~= front + (pre + run + post));
    lemma_run(front + pre, run, post);
    assert(w =~= (front + pre) + run + post);
    let k = (front + pre).len() as int;
    assert(w.subrange(k, k + run.len()) == run);
}

/// The depfile of a GNU/Clang compile is the one the edge reads, and
/// the command asks the compiler to write it: `-MD -MF <depfile>`.
/// The converse is false of the whole command: a provider flag or an
/// `extra_flags` entry may spell `-MD`.  Of the part that Cabin
/// builds it holds: with no depfile `gnu_compile_dep_words` is empty.
#[verifier::spinoff_prover]
pub proof fn lemma_gnu_compile_depfile(compile: CompileAction)
    ensures
        edge_depfile(Dialect::GnuLike, BuildAction::Compile(compile)) == compile.depfile,
        compile.depfile matches Some(depfile) ==> has_run(
            compile_command_words(Dialect::GnuLike, compile),
            seq!["-MD"@, "-MF"@, path_text(depfile)],
        ),
        compile.depfile is None ==> gnu_compile_dep_words(compile) =~= seq![],
{
    hide(gnu_compile_head_words);
    hide(gnu_compile_include_words);
    hide(pch_option_words);
    hide(gnu_compile_module_words);
    hide(gnu_compile_mode_words);
    if let Some(depfile) = compile.depfile {
        let run = seq!["-MD"@, "-MF"@, path_text(depfile)];
        let pre = gnu_compile_head_words(compile);
        let post = (gnu_compile_dep_words(compile).skip(3)) + gnu_compile_include_words(compile)
            + pch_option_words(Dialect::GnuLike, compile.pch)
            + words(compile.arguments.extra_flags@) + gnu_compile_module_words(compile)
            + gnu_compile_mode_words(compile);
        lemma_command_run(Dialect::GnuLike, compile, pre, run, post);
    }
}

/// On the MSVC dialect `clang-cl` writes the depfile the edge reads:
/// `/clang:-MF<depfile>`.  `cl` has none, and prints `/showIncludes`
/// instead, so the edge has no depfile.
pub proof fn lemma_msvc_compile_depfile(compile: CompileAction)
    ensures
        compile.clang_depfile ==> edge_depfile(Dialect::Msvc, BuildAction::Compile(compile))
            == compile.depfile,
        !compile.clang_depfile ==> edge_depfile(Dialect::Msvc, BuildAction::Compile(compile))
            is None,
        compile.clang_depfile ==> (compile.depfile matches Some(depfile) ==> has_run(
            compile_command_words(Dialect::Msvc, compile),
            seq!["/clang:-MD"@, "/clang:-MF"@ + path_text(depfile)],
        )),
        compile.clang_depfile && compile.depfile is Some && compile.mode is Scan ==> has_run(
            compile_command_words(Dialect::Msvc, compile),
            seq!["/clang:-MQ"@ + path_text(scan_report(compile.mode))],
        ),
        !compile.clang_depfile && compile.depfile is Some ==> has_run(
            compile_command_words(Dialect::Msvc, compile),
            seq!["/showIncludes"@],
        ),
{
    hide(msvc_compile_head_words);
    hide(msvc_compile_include_words);
    hide(pch_option_words);
    hide(msvc_precompile_words);
    hide(msvc_compile_mode_words);
    if let Some(depfile) = compile.depfile {
        let pre = msvc_compile_head_words(compile);
        let rest = msvc_compile_include_words(compile) + pch_option_words(
            Dialect::Msvc,
            compile.pch,
        ) + msvc_precompile_words(compile) + words(compile.arguments.extra_flags@)
            + clang_cl_unit_words(compile) + msvc_compile_mode_words(compile);
        let run = if compile.clang_depfile {
            seq!["/clang:-MD"@, "/clang:-MF"@ + path_text(depfile)]
        } else {
            seq!["/showIncludes"@]
        };
        let mt = msvc_compile_dep_words(compile).skip(run.len() as int);
        assert(msvc_compile_dep_words(compile) =~= run + mt);
        assert(compile_argv_words(Dialect::Msvc, compile) =~= pre + run + (mt + rest));
        lemma_command_run(Dialect::Msvc, compile, pre, run, mt + rest);
        if compile.clang_depfile && compile.mode is Scan {
            assert(mt =~= seq!["/clang:-MQ"@ + path_text(scan_report(compile.mode))]);
            lemma_command_run(Dialect::Msvc, compile, pre + run, mt, rest);
        }
    }
}

/// An object, precompiled header or header unit other than cl's is the
/// first output of the edge and its name ends the command: `-o <object>` on
/// GNU/Clang, the one word `/Fo<object>` on MSVC, or `/clang:-o<object>` for
/// clang-cl's unit. GCC and cl name the scan report on the command line.
/// Clang's scanner writes it to stdout.
pub proof fn lemma_compile_output(dialect: Dialect, compile: CompileAction)
    requires
        compile_lowerable(dialect, compile),
    ensures
        (compile.mode is Object || compile.mode is Precompile
            || (compile.mode is HeaderUnit && (dialect is GnuLike || compile.clang_cl))) ==> {
            &&& edge_outputs(BuildAction::Compile(compile))[0] == compile.object
            &&& match dialect {
                Dialect::GnuLike => has_suffix(
                    compile_command_words(dialect, compile),
                    seq!["-o"@, path_text(compile.object)],
                ),
                Dialect::Msvc => has_suffix(
                    compile_command_words(dialect, compile),
                    seq![(if compile.mode is HeaderUnit { "/clang:-o"@ } else { "/Fo"@ })
                        + path_text(compile.object)],
                ),
            }
        },
        (dialect is Msvc && compile.mode is Scan) ==> {
            &&& edge_outputs(BuildAction::Compile(compile))[0] == scan_report(compile.mode)
            &&& if compile.clang_cl {
                &&& edge_stdout(BuildAction::Compile(compile)) == Some(scan_report(compile.mode))
                &&& has_suffix(compile_command_words(dialect, compile),
                    seq!["/Fo"@ + path_text(compile.object)])
            } else {
                has_suffix(compile_command_words(dialect, compile),
                    seq!["/scanDependencies"@, path_text(scan_report(compile.mode))])
            }
        },
        (dialect is GnuLike && compile.mode is Scan && gcc_modules(compile)) ==> {
            &&& edge_outputs(BuildAction::Compile(compile))[0] == scan_report(compile.mode)
            &&& has_run(
                compile_command_words(dialect, compile),
                seq!["-fdeps-file="@ + path_text(scan_report(compile.mode))],
            )
        },
{
    hide(gnu_compile_head_words);
    hide(msvc_compile_head_words);
    hide(gnu_compile_dep_words);
    hide(gnu_compile_include_words);
    hide(gnu_compile_module_words);
    hide(msvc_compile_dep_words);
    hide(msvc_compile_include_words);
    hide(msvc_precompile_words);
    hide(pch_option_words);
    hide(compile_front_words);
    let before = match dialect {
        Dialect::GnuLike => gnu_compile_head_words(compile) + gnu_compile_dep_words(compile)
            + gnu_compile_include_words(compile) + pch_option_words(dialect, compile.pch)
            + words(compile.arguments.extra_flags@) + gnu_compile_module_words(compile),
        Dialect::Msvc => msvc_compile_head_words(compile) + msvc_compile_dep_words(compile)
            + msvc_compile_include_words(compile) + pch_option_words(dialect, compile.pch)
            + msvc_precompile_words(compile) + words(compile.arguments.extra_flags@)
            + clang_cl_unit_words(compile),
    };
    let mode = match dialect {
        Dialect::GnuLike => gnu_compile_mode_words(compile),
        Dialect::Msvc => msvc_compile_mode_words(compile),
    };
    match compile.mode {
        CompileMode::Object | CompileMode::Precompile(_) | CompileMode::HeaderUnit { .. } => match dialect {
            Dialect::GnuLike => {
                let n = mode.len();
                let run = seq!["-o"@, path_text(compile.object)];
                lemma_command_suffix(dialect, compile, before + mode.take(n - 2), run);
            },
            Dialect::Msvc => if !(compile.mode is HeaderUnit) || compile.clang_cl {
                let run = seq![(if compile.mode is HeaderUnit { "/clang:-o"@ } else { "/Fo"@ })
                    + path_text(compile.object)];
                lemma_command_suffix(dialect, compile, before + mode.take(mode.len() - 1), run);
            },
        },
        CompileMode::Scan { report, .. } => if dialect is Msvc && compile.clang_cl {
            let run = seq!["/Fo"@ + path_text(compile.object)];
            lemma_command_suffix(dialect, compile, before + mode.take(mode.len() - 1), run);
        } else if dialect is Msvc {
            let run = seq!["/scanDependencies"@, path_text(report)];
            lemma_command_suffix(dialect, compile, before + mode.take(3), run);
        } else if gcc_modules(compile) {
            let run = seq!["-fdeps-file="@ + path_text(report)];
            lemma_command_run(dialect, compile, before + mode.take(2), run, mode.skip(3));
        },
        CompileMode::SyntaxOnly { .. } => {},
    }
}

/// cl writes a header unit and the object beside it, the two outputs of
/// the edge, and the end of the command names both after the header.
pub proof fn lemma_msvc_header_unit(compile: CompileAction)
    requires
        compile_lowerable(Dialect::Msvc, compile),
        compile.mode is HeaderUnit,
        !compile.clang_cl,
    ensures
        compile.mode matches CompileMode::HeaderUnit { linked: Some(linked), .. } && {
            &&& edge_outputs(BuildAction::Compile(compile)) == seq![compile.object, linked]
            &&& has_suffix(compile_command_words(Dialect::Msvc, compile), seq![
                "/exportHeader"@, path_text(compile.source),
                "/ifcOutput"@, path_text(compile.object), "/c"@, "/Fo"@ + path_text(linked),
            ])
        },
{
    let argv = msvc_compile_words(compile);
    let mode = msvc_compile_mode_words(compile);
    let pre = argv.take(argv.len() - mode.len());
    assert(argv =~= pre + mode);
    lemma_command_suffix(Dialect::Msvc, compile, pre, mode);
    if let CompileMode::HeaderUnit { linked: Some(linked), .. } = compile.mode {
        assert(edge_outputs(BuildAction::Compile(compile)) =~= seq![compile.object, linked]);
        assert(mode =~= seq![
            "/exportHeader"@, path_text(compile.source),
            "/ifcOutput"@, path_text(compile.object), "/c"@, "/Fo"@ + path_text(linked),
        ]);
    }
}

/// `tail` ends `w`.
pub open spec fn has_suffix(w: Seq<Seq<char>>, tail: Seq<Seq<char>>) -> bool {
    w.len() >= tail.len() && w.skip(w.len() - tail.len()) == tail
}

/// What ends a compile's argv ends its command.
proof fn lemma_command_suffix(
    dialect: Dialect,
    compile: CompileAction,
    pre: Seq<Seq<char>>,
    tail: Seq<Seq<char>>,
)
    requires
        compile_argv_words(dialect, compile) =~= pre + tail,
    ensures
        has_suffix(compile_command_words(dialect, compile), tail),
{
    let front = compile_front_words(compile);
    let w = compile_command_words(dialect, compile);
    assert(w =~= (front + pre) + tail);
    assert(w.skip((front + pre).len() as int) =~= tail);
}

/// A word of a run of `w` is a word of `w`.
proof fn lemma_run_contains(w: Seq<Seq<char>>, run: Seq<Seq<char>>, word: Seq<char>)
    requires
        has_run(w, run),
        run.contains(word),
    ensures
        w.contains(word),
{
    let k = choose|k: int|
        0 <= k && k + run.len() <= w.len() && #[trigger] w.subrange(k, k + run.len() as int) == run;
    let i = choose|i: int| 0 <= i < run.len() && #[trigger] run[i] == word;
    assert(w.subrange(k, k + run.len() as int)[i] == w[k + i]);
}

/// A syntax check's command ends in `<source> -fsyntax-only` on
/// GNU/Clang and in `<source> /Zs` on MSVC, and the stamp is the
/// edge's only output.
pub proof fn lemma_syntax_only_output(dialect: Dialect, compile: CompileAction)
    requires
        compile_lowerable(dialect, compile),
        compile.mode is SyntaxOnly,
    ensures
        edge_outputs(BuildAction::Compile(compile)) == seq![syntax_stamp(compile.mode)],
        dialect is GnuLike ==> has_suffix(
            compile_command_words(dialect, compile),
            seq![path_text(compile.source), "-fsyntax-only"@],
        ),
        dialect is Msvc ==> has_suffix(
            compile_command_words(dialect, compile),
            seq![
                msvc_source_text(language_of(compile.standard)) + path_text(compile.source),
                "/Zs"@,
            ],
        ),
{
    match dialect {
        Dialect::GnuLike => {
            let tail = gnu_compile_mode_words(compile);
            let pre = gnu_compile_words(compile).take(gnu_compile_words(compile).len() - 2);
            lemma_command_suffix(dialect, compile, pre, tail);
        },
        Dialect::Msvc => {
            let tail = msvc_compile_mode_words(compile);
            let pre = msvc_compile_words(compile).take(msvc_compile_words(compile).len() - 2);
            lemma_command_suffix(dialect, compile, pre, tail);
        },
    }
}

/// The depfile target of a syntax check is its stamp: `-MT <stamp>`
/// on GNU/Clang.
pub proof fn lemma_gnu_syntax_only_stamp(compile: CompileAction)
    requires
        compile.mode is SyntaxOnly,
        compile.depfile is Some,
    ensures
        has_run(
            compile_command_words(Dialect::GnuLike, compile),
            seq!["-MT"@, path_text(syntax_stamp(compile.mode))],
        ),
{
    // Only the dependency block matters.
    hide(gnu_compile_head_words);
    hide(gnu_compile_include_words);
    hide(pch_option_words);
    hide(gnu_compile_module_words);
    hide(gnu_compile_mode_words);
    let dep = gnu_compile_dep_words(compile);
    let run = seq!["-MT"@, path_text(syntax_stamp(compile.mode))];
    let pre = gnu_compile_head_words(compile) + gnu_depfile_words(compile.depfile);
    let post = gnu_compile_include_words(compile) + pch_option_words(
        Dialect::GnuLike,
        compile.pch,
    ) + words(compile.arguments.extra_flags@) + gnu_compile_module_words(compile)
        + gnu_compile_mode_words(compile);
    assert(dep =~= gnu_depfile_words(compile.depfile) + run);
    assert(gnu_compile_words(compile) =~= pre + run + post);
    lemma_command_run(Dialect::GnuLike, compile, pre, run, post);
}

/// The same for `clang-cl`: `/clang:-MT<stamp>`.
pub proof fn lemma_msvc_syntax_only_stamp(compile: CompileAction)
    requires
        compile.mode is SyntaxOnly,
        compile.depfile is Some,
        compile.clang_depfile,
    ensures
        has_run(
            compile_command_words(Dialect::Msvc, compile),
            seq!["/clang:-MT"@ + path_text(syntax_stamp(compile.mode))],
        ),
{
    let dep = msvc_compile_dep_words(compile);
    let run = seq!["/clang:-MT"@ + path_text(syntax_stamp(compile.mode))];
    let first = seq!["/clang:-MD"@, "/clang:-MF"@ + path_text(compile.depfile.unwrap())];
    let pre = msvc_compile_head_words(compile) + first;
    let post = msvc_compile_include_words(compile) + pch_option_words(Dialect::Msvc, compile.pch)
        + msvc_precompile_words(compile) + words(compile.arguments.extra_flags@)
        + clang_cl_unit_words(compile) + msvc_compile_mode_words(compile);
    assert(dep =~= first + run);
    assert(msvc_compile_words(compile) =~= pre + run + post);
    lemma_command_run(Dialect::Msvc, compile, pre, run, post);
}

/// The source is a word of the command, or the `/Tp<source>` or
/// `/Tc<source>` word on the MSVC dialect.
#[verifier::spinoff_prover]
pub proof fn lemma_compile_source(dialect: Dialect, compile: CompileAction)
    requires
        compile_lowerable(dialect, compile),
    ensures
        edge_inputs(BuildAction::Compile(compile)) == match compile.mode {
            CompileMode::HeaderUnit { system: true, .. } => seq![],
            _ => seq![compile.source],
        },
        match dialect {
            Dialect::GnuLike => compile_command_words(dialect, compile).contains(
                path_text(compile.source),
            ),
            Dialect::Msvc => if compile.mode is HeaderUnit && compile.clang_cl {
                compile_command_words(dialect, compile).contains(path_text(compile.source))
            } else if compile.mode is HeaderUnit {
                has_run(compile_command_words(dialect, compile),
                    seq!["/exportHeader"@, path_text(compile.source)])
            } else if (compile.mode is Scan && !compile.clang_cl) || (!(compile.mode is SyntaxOnly)
                && (compile.modules matches Some(m) && m.interface is Some)) {
                has_run(compile_command_words(dialect, compile),
                    seq![if compile.clang_cl { "-xc++-module"@ } else { "/TP"@ }, path_text(compile.source)])
            } else {
                compile_command_words(dialect, compile).contains(
                    msvc_source_text(language_of(compile.standard)) + path_text(compile.source),
                )
            },
        },
{
    hide(isa_words);
    hide(msvc_isa_words);
    hide(gnu_compile_head_words);
    hide(gnu_compile_include_words);
    hide(gnu_compile_dep_words);
    hide(msvc_compile_dep_words);
    hide(gnu_compile_module_words);
    hide(msvc_compile_head_words);
    hide(msvc_compile_include_words);
    hide(pch_option_words);
    hide(msvc_precompile_words);
    hide(gnu_compile_module_words);
    hide(gnu_compile_include_words);
    hide(gnu_compile_dep_words);
    hide(msvc_compile_dep_words);
    hide(compile_front_words);
    match dialect {
        Dialect::GnuLike => {
            let mode = gnu_compile_mode_words(compile);
            let argv = gnu_compile_words(compile);
            let pre = argv.take(argv.len() - mode.len());
            assert(gnu_compile_words(compile) =~= pre + mode + seq![]);
            lemma_command_run(dialect, compile, pre, mode, seq![]);
            let i: int = match compile.mode {
                CompileMode::SyntaxOnly { .. } => 0,
                CompileMode::HeaderUnit { .. } => if compile.header_map is Some { 4 } else { 3 },
                CompileMode::Precompile(pch) => (if same_path(compile.source, pch.header) {
                    2int
                } else {
                    4
                }) + (if pch.format is Gcc {
                    1int
                } else {
                    0
                }),
                _ => 1,
            };
            assert(mode[i] == path_text(compile.source));
            lemma_run_contains(
                compile_command_words(dialect, compile),
                mode,
                path_text(compile.source),
            );
        },
        Dialect::Msvc => {
            let mode = msvc_compile_mode_words(compile);
            let command = compile_command_words(dialect, compile);
            let start = command.len() - mode.len();
            assert(command.skip(start) =~= mode);
            if compile.mode is HeaderUnit && compile.clang_cl {
                assert(mode[3] == path_text(compile.source));
                assert(command[start + 3] == mode[3]);
            } else if compile.mode is HeaderUnit {
                let run = seq!["/exportHeader"@, path_text(compile.source)];
                assert(mode.subrange(0, 2) =~= run);
                assert(command.subrange(start, start + 2) =~= run);
            } else if (compile.mode is Scan && !compile.clang_cl) || (!(compile.mode is SyntaxOnly)
                && (compile.modules matches Some(m) && m.interface is Some)) {
                let i: int = if compile.mode is Scan && !compile.clang_cl { 0 } else { 1 };
                let run = seq![if compile.clang_cl { "-xc++-module"@ } else { "/TP"@ }, path_text(compile.source)];
                assert(mode.subrange(i, i + 2) =~= run);
                assert(command.subrange(start + i, start + i + 2) =~= run);
            } else {
                let word = msvc_source_text(language_of(compile.standard)) + path_text(compile.source);
                let i: int = if compile.mode is SyntaxOnly { 0 } else { 1 };
                assert(mode[i] == word);
                assert(command[start + i] == word);
            }
        },
    }
}

/// Direct header imports are the last implicit inputs of the edge,
/// including on a scan. Clang's options name them in the same order,
/// GCC's and MSVC's the map that does.
#[verifier::spinoff_prover]
pub proof fn lemma_header_units(dialect: Dialect, compile: CompileAction)
    requires
        compile_lowerable(dialect, compile),
        compile.header_units@.len() > 0 || compile.mode is HeaderUnit,
    ensures
        ({
            let inputs = edge_implicit_inputs(BuildAction::Compile(compile));
            let units = compile.header_units@;
            &&& inputs.len() >= units.len()
            &&& inputs.skip(inputs.len() - units.len()) == units
        }),
        match dialect {
            Dialect::GnuLike => has_run(
                compile_command_words(dialect, compile),
                flag_if(compile.arguments.enable_cxx_modules, "-fcxx-modules"@)
                    + header_unit_words(compile),
            ),
            Dialect::Msvc => match compile.header_map {
                Some(map) => {
                    &&& edge_implicit_inputs(BuildAction::Compile(compile)).contains(map.file)
                    &&& compile_command_words(dialect, compile).contains("@"@ + path_text(map.file))
                },
                None => {
                    &&& compile.clang_cl || compile.header_units@.len() == 0
                    &&& has_run(compile_command_words(dialect, compile), clang_cl_unit_words(compile))
                },
            },
        },
{
    hide(gnu_compile_head_words);
    hide(gnu_compile_include_words);
    hide(gnu_compile_mode_words);
    hide(gnu_compile_dep_words);
    hide(pch_option_words);
    hide(gnu_named_module_words);
    hide(wrapped);
    hide(flag_if);
    let inputs = edge_implicit_inputs(BuildAction::Compile(compile));
    assert(inputs.skip(inputs.len() - compile.header_units@.len()) =~= compile.header_units@);
    if dialect is Msvc {
        if let Some(map) = compile.header_map {
            assert(inputs[inputs.len() - compile.header_units@.len() - 1] == map.file);
            lemma_msvc_driver_first(compile);
            let driver = msvc_driver_words(compile);
            let front = compile_front_words(compile);
            let i = driver.len() - 1;
            assert(driver[i] == "@"@ + path_text(map.file));
            assert(msvc_compile_words(compile)[i] == driver[i]);
            assert(compile_command_words(dialect, compile)[front.len() + i] == driver[i]);
        } else {
            lemma_clang_cl_units(compile);
        }
        return;
    }
    let run = flag_if(compile.arguments.enable_cxx_modules, "-fcxx-modules"@)
        + header_unit_words(compile);
    let pre = gnu_compile_head_words(compile) + gnu_compile_dep_words(compile)
        + gnu_compile_include_words(compile) + pch_option_words(dialect, compile.pch)
        + words(compile.arguments.extra_flags@) + gnu_named_module_words(compile);
    lemma_command_run(dialect, compile, pre, run, gnu_compile_mode_words(compile));
}

/// The module map and the binary precompiled header the command
/// names are implicit inputs of its edge: Clang and MSVC's `@<map>`,
/// GCC's `-fmodule-mapper=<map>`, Clang's `-include-pch <artifact>`
/// and MSVC's `/Fp<artifact>`.  GCC's command names the stub,
/// `-include <stub>`, and the edge lists the artifact; that the
/// artifact is the `.gch` beside the stub is the planner's.
pub proof fn lemma_compile_inputs(dialect: Dialect, compile: CompileAction)
    requires
        compile_lowerable(dialect, compile),
    ensures
        !(compile.mode is Scan) ==> (compile.modules matches Some(modules)
            ==> {
            &&& edge_implicit_inputs(BuildAction::Compile(compile)).contains(modules.map)
            &&& has_run(
                compile_command_words(dialect, compile),
                match modules.format {
                    ModuleFormat::Clang | ModuleFormat::ClangCl | ModuleFormat::Msvc =>
                        seq!["@"@ + path_text(modules.map)],
                    ModuleFormat::Gcc => seq!["-fmodule-mapper="@ + path_text(modules.map)],
                },
            )
        }),
        compile.pch matches Some(PchUse::Binary(binary)) ==> {
            &&& edge_implicit_inputs(BuildAction::Compile(compile)).contains(binary.artifact)
            &&& match (dialect, binary.format) {
                (Dialect::GnuLike, PchFormat::Clang) => has_run(
                    compile_command_words(dialect, compile),
                    seq!["-include-pch"@, path_text(binary.artifact)],
                ),
                (Dialect::Msvc, PchFormat::Msvc) => has_run(
                    compile_command_words(dialect, compile),
                    seq!["/Fp"@ + path_text(binary.artifact)],
                ),
                (Dialect::GnuLike, PchFormat::Gcc) => binary.stub matches Some(stub) ==> has_run(
                    compile_command_words(dialect, compile),
                    seq!["-include"@, path_text(stub)],
                ),
                _ => true,
            }
        },
{
    // Each run is found in its own part, so the other parts stay closed.
    hide(compile_command_words);
    hide(gnu_compile_head_words);
    hide(gnu_compile_dep_words);
    hide(gnu_compile_include_words);
    hide(gnu_compile_module_words);
    hide(gnu_compile_mode_words);
    hide(msvc_compile_head_words);
    hide(msvc_compile_dep_words);
    hide(msvc_compile_include_words);
    hide(msvc_precompile_words);
    hide(msvc_compile_mode_words);
    hide(pch_option_words);
    let imp = edge_implicit_inputs(BuildAction::Compile(compile));
    let pch = pch_option_words(dialect, compile.pch);
    let extra = words(compile.arguments.extra_flags@);
    let module = gnu_compile_module_words(compile);
    if let Some(modules) = compile.modules {
        if dialect is Msvc && !(compile.mode is Scan) {
            let run = seq!["@"@ + path_text(modules.map)];
            assert(has_run(msvc_compile_words(compile), run)) by {
                reveal(msvc_compile_head_words);
                lemma_run_at(msvc_compile_words(compile), 1, run);
            }
            lemma_command_has_run(dialect, compile, run);
            assert(imp[0] == modules.map);
        } else if !(compile.mode is Scan) {
            let run = match modules.format {
                ModuleFormat::Clang | ModuleFormat::ClangCl | ModuleFormat::Msvc =>
                    seq!["@"@ + path_text(modules.map)],
                ModuleFormat::Gcc => seq!["-fmodule-mapper="@ + path_text(modules.map)],
            };
            assert(has_run(module, run)) by {
                reveal(gnu_compile_module_words);
                let at = match modules.format {
                    ModuleFormat::Clang => (if modules.interface is Some { 2int } else { 0 }),
                    ModuleFormat::Gcc => 3int,
                    ModuleFormat::ClangCl | ModuleFormat::Msvc => 0int,
                };
                lemma_run_at(module, at, run);
            }
            lemma_part_run(
                gnu_compile_head_words(compile),
                gnu_compile_dep_words(compile),
                gnu_compile_include_words(compile),
                pch,
                extra,
                module,
                gnu_compile_mode_words(compile),
                run,
            );
            lemma_command_has_run(dialect, compile, run);
            assert(imp[0] == modules.map);
        }
    }
    if let Some(PchUse::Binary(binary)) = compile.pch {
        let n: int = if compile.mode is Scan || compile.modules is None { 0 } else { 1 };
        assert(imp[n] == binary.artifact);
        match (dialect, binary.format) {
            (Dialect::GnuLike, PchFormat::Clang) => {
                let run = seq!["-include-pch"@, path_text(binary.artifact)];
                assert(has_run(pch, run)) by {
                    reveal(pch_option_words);
                    lemma_run_at(pch, 0, run);
                }
                lemma_part_run(
                    gnu_compile_head_words(compile),
                    gnu_compile_dep_words(compile),
                    gnu_compile_include_words(compile),
                    pch,
                    extra,
                    module,
                    gnu_compile_mode_words(compile),
                    run,
                );
                lemma_command_has_run(dialect, compile, run);
            },
            (Dialect::GnuLike, PchFormat::Gcc) => {
                if let Some(stub) = binary.stub {
                    let run = seq!["-include"@, path_text(stub)];
                    assert(has_run(pch, run)) by {
                        reveal(pch_option_words);
                        lemma_run_at(pch, 2, run);
                    }
                    lemma_part_run(
                        gnu_compile_head_words(compile),
                        gnu_compile_dep_words(compile),
                        gnu_compile_include_words(compile),
                        pch,
                        extra,
                        module,
                        gnu_compile_mode_words(compile),
                        run,
                    );
                    lemma_command_has_run(dialect, compile, run);
                }
            },
            (Dialect::Msvc, PchFormat::Msvc) => {
                let run = seq!["/Fp"@ + path_text(binary.artifact)];
                assert(has_run(pch, run)) by {
                    reveal(pch_option_words);
                    lemma_run_at(pch, 2, run);
                }
                lemma_part_run(
                    msvc_compile_head_words(compile),
                    msvc_compile_dep_words(compile),
                    msvc_compile_include_words(compile),
                    pch,
                    msvc_precompile_words(compile),
                    extra,
                    clang_cl_unit_words(compile) + msvc_compile_mode_words(compile),
                    run,
                );
                assert(msvc_compile_words(compile) =~= msvc_compile_head_words(compile)
                    + msvc_compile_dep_words(compile) + msvc_compile_include_words(compile) + pch
                    + msvc_precompile_words(compile) + extra + (clang_cl_unit_words(compile)
                    + msvc_compile_mode_words(compile)));
                lemma_command_has_run(dialect, compile, run);
            },
            _ => {},
        }
    }
}

/// The defines, the `-I` dirs and the `-isystem` dirs of a GNU/Clang
/// compile are one run of the command's words, in the action's order,
/// duplicates kept: every define, then every `-I`, then every
/// `-isystem`, so every `-I` comes before every `-isystem`.  The
/// provider flags precede the standard flag and the profile's optimization
/// flag. The `extra_flags` follow the precompiled header's flags, ahead of
/// the modules and the source, and can override the optimization level.
#[verifier::spinoff_prover]
pub proof fn lemma_gnu_compile_order(compile: CompileAction)
    ensures
        {
            let command = compile_command_words(Dialect::GnuLike, compile);
            let i = compile_front_words(compile).len() as int + 1
                + target_words(compile.target, compile.sysroot).len()
                + compile.arguments.provider_flags@.len();
            &&& i + 1 < command.len()
            &&& command[i] == gnu_std_text(compile.standard, compile.gnu_extensions)
            &&& command[i + 1] == opt_level_spellings(compile.arguments.opt_level).1
        },
        has_run(
            compile_command_words(Dialect::GnuLike, compile),
            wrapped("-D"@, words(compile.arguments.defines@), ""@) + grouped(
                seq!["-I"@],
                texts(compile.arguments.include_dirs@),
            ) + grouped(seq!["-isystem"@], texts(compile.arguments.system_include_dirs@)),
        ),
        has_run(
            compile_command_words(Dialect::GnuLike, compile),
            words(compile.arguments.provider_flags@) + seq![
                gnu_std_text(compile.standard, compile.gnu_extensions),
            ],
        ),
        has_run(
            compile_command_words(Dialect::GnuLike, compile),
            pch_option_words(Dialect::GnuLike, compile.pch) + words(compile.arguments.extra_flags@)
                + gnu_compile_module_words(compile) + gnu_compile_mode_words(compile),
        ),
{
    hide(isa_words);
    let args = compile.arguments;
    let head = gnu_compile_head_words(compile);
    let dep = gnu_compile_dep_words(compile);
    let include = gnu_compile_include_words(compile);
    let pch = pch_option_words(Dialect::GnuLike, compile.pch);
    let extra = words(args.extra_flags@);
    let module = gnu_compile_module_words(compile);
    let mode = gnu_compile_mode_words(compile);
    // The defines and the directories begin the include words.
    let dirs = wrapped("-D"@, words(args.defines@), ""@) + grouped(
        seq!["-I"@],
        texts(args.include_dirs@),
    ) + grouped(seq!["-isystem"@], texts(args.system_include_dirs@));
    assert(has_run(include, dirs)) by {
        reveal(gnu_compile_include_words);
        lemma_run_at(include, 0, dirs);
    }
    lemma_part_run(head, dep, include, pch, extra, module, mode, dirs);
    lemma_command_has_run(Dialect::GnuLike, compile, dirs);
    // The provider flags and the standard are in the head.
    let run = words(args.provider_flags@) + seq![
        gnu_std_text(compile.standard, compile.gnu_extensions),
    ];
    assert(has_run(head, run)) by {
        reveal(gnu_compile_head_words);
        let pre = seq![path_text(compile.compiler)] + target_words(
            compile.target,
            compile.sysroot,
        );
        lemma_run_at(head, pre.len() as int, run);
    }
    lemma_part_run(head, dep, include, pch, extra, module, mode, run);
    lemma_command_has_run(Dialect::GnuLike, compile, run);
    // The rest ends the argv.
    let tail = pch + extra + module + mode;
    lemma_command_run(Dialect::GnuLike, compile, head + dep + include, tail, seq![]);
}

/// `-ffp-contract=off`, `-ffloat-store`, `-fno-strict-aliasing`,
/// `-fwrapv` and `-fobjc-arc` follow the instruction sets in this order,
/// at the end of the include words, ahead of the precompiled header and
/// the flags a user adds, which win where they disagree.
pub proof fn lemma_gnu_compile_fp_contract(compile: CompileAction)
    ensures
        has_run(
            compile_command_words(Dialect::GnuLike, compile),
            isa_words(compile.arguments.instruction_sets@) + flag_if(
                fp_contract_off(compile.arguments),
                "-ffp-contract=off"@,
            ) + flag_if(compile.arguments.float_store, "-ffloat-store"@) + flag_if(
                !compile.arguments.strict_aliasing,
                "-fno-strict-aliasing"@,
            ) + flag_if(compile.arguments.wrapv, "-fwrapv"@) + flag_if(
                compile.arguments.objc_arc,
                "-fobjc-arc"@,
            ) + pch_option_words(
                Dialect::GnuLike,
                compile.pch,
            ) + words(compile.arguments.extra_flags@),
        ),
{
    hide(gnu_compile_head_words);
    hide(gnu_compile_dep_words);
    hide(pch_option_words);
    hide(gnu_compile_module_words);
    hide(gnu_compile_mode_words);
    let args = compile.arguments;
    let dirs = wrapped("-D"@, words(args.defines@), ""@) + grouped(
        seq!["-I"@],
        texts(args.include_dirs@),
    ) + grouped(seq!["-isystem"@], texts(args.system_include_dirs@));
    let pre = gnu_compile_head_words(compile) + gnu_compile_dep_words(compile) + dirs;
    let run = isa_words(args.instruction_sets@) + flag_if(fp_contract_off(args), "-ffp-contract=off"@)
        + flag_if(args.float_store, "-ffloat-store"@) + flag_if(
        !args.strict_aliasing,
        "-fno-strict-aliasing"@,
    ) + flag_if(args.wrapv, "-fwrapv"@) + flag_if(
        args.objc_arc,
        "-fobjc-arc"@,
    ) + pch_option_words(
        Dialect::GnuLike,
        compile.pch,
    ) + words(args.extra_flags@);
    let post = gnu_compile_module_words(compile) + gnu_compile_mode_words(compile);
    lemma_command_run(Dialect::GnuLike, compile, pre, run, post);
}

/// The same on the MSVC dialect: defines, `/I` dirs, `/external:I`
/// dirs in the action's order, every `/I` before every
/// `/external:I`.
pub proof fn lemma_msvc_compile_order(compile: CompileAction)
    ensures
        has_run(
            compile_command_words(Dialect::Msvc, compile),
            wrapped("/D"@, words(compile.arguments.defines@), ""@) + grouped(
                seq!["/I"@],
                texts(compile.arguments.include_dirs@),
            ) + flag_if(compile.arguments.system_include_dirs@.len() > 0, "/external:W0"@)
                + grouped(seq!["/external:I"@], texts(compile.arguments.system_include_dirs@)),
        ),
{
    hide(msvc_compile_head_words);
    hide(msvc_compile_dep_words);
    hide(pch_option_words);
    hide(msvc_precompile_words);
    hide(msvc_compile_mode_words);
    let args = compile.arguments;
    let dirs = wrapped("/D"@, words(args.defines@), ""@) + grouped(
        seq!["/I"@],
        texts(args.include_dirs@),
    ) + flag_if(args.system_include_dirs@.len() > 0, "/external:W0"@) + grouped(
        seq!["/external:I"@],
        texts(args.system_include_dirs@),
    );
    let pre = msvc_compile_head_words(compile) + msvc_compile_dep_words(compile);
    let post = msvc_isa_words(compile) + flag_if(
        compile.clang_cl && fp_contract_off(args),
        "/clang:-ffp-contract=off"@,
    ) + pch_option_words(Dialect::Msvc, compile.pch) + msvc_precompile_words(compile) + words(
        args.extra_flags@,
    ) + clang_cl_unit_words(compile) + msvc_compile_mode_words(compile);
    lemma_command_run(Dialect::Msvc, compile, pre, dirs, post);
}

/// The same on the MSVC dialect: `/clang:-ffp-contract=off`, which
/// only `clang-cl` gets, ahead of the precompiled header and the flags
/// a user adds.
pub proof fn lemma_msvc_compile_fp_contract(compile: CompileAction)
    ensures
        has_run(
            compile_command_words(Dialect::Msvc, compile),
            msvc_isa_words(compile) + flag_if(
                compile.clang_cl && fp_contract_off(compile.arguments),
                "/clang:-ffp-contract=off"@,
            ) + pch_option_words(Dialect::Msvc, compile.pch) + msvc_precompile_words(compile)
                + words(compile.arguments.extra_flags@),
        ),
{
    hide(msvc_compile_head_words);
    hide(msvc_compile_dep_words);
    hide(pch_option_words);
    hide(msvc_precompile_words);
    hide(msvc_compile_mode_words);
    let args = compile.arguments;
    let dirs = wrapped("/D"@, words(args.defines@), ""@) + grouped(
        seq!["/I"@],
        texts(args.include_dirs@),
    ) + flag_if(args.system_include_dirs@.len() > 0, "/external:W0"@) + grouped(
        seq!["/external:I"@],
        texts(args.system_include_dirs@),
    );
    let pre = msvc_compile_head_words(compile) + msvc_compile_dep_words(compile) + dirs;
    let run = msvc_isa_words(compile) + flag_if(
        compile.clang_cl && fp_contract_off(args),
        "/clang:-ffp-contract=off"@,
    ) + pch_option_words(Dialect::Msvc, compile.pch) + msvc_precompile_words(compile) + words(
        args.extra_flags@,
    );
    let post = clang_cl_unit_words(compile) + msvc_compile_mode_words(compile);
    lemma_command_run(Dialect::Msvc, compile, pre, run, post);
}

/// `run` is found in `w` at `k`.
proof fn lemma_run_at(w: Seq<Seq<char>>, k: int, run: Seq<Seq<char>>)
    requires
        0 <= k,
        k + run.len() <= w.len(),
        w.subrange(k, k + run.len() as int) =~= run,
    ensures
        has_run(w, run),
{
}

/// A run of either of two rows is a run of one after the other.
proof fn lemma_run_join(x: Seq<Seq<char>>, y: Seq<Seq<char>>, run: Seq<Seq<char>>)
    ensures
        has_run(x, run) || has_run(y, run) ==> has_run(x + y, run),
{
    if has_run(x, run) {
        lemma_run_right(x, y, run);
    } else if has_run(y, run) {
        let k = choose|k: int|
            0 <= k && k + run.len() <= y.len() && #[trigger] y.subrange(k, k + run.len() as int)
                == run;
        assert((x + y).subrange(x.len() + k, x.len() + k + run.len() as int) =~= y.subrange(
            k,
            k + run.len() as int,
        ));
    }
}

/// A run of one of seven rows is a run of the seven in a row, the
/// parts a compile's argv has.
proof fn lemma_part_run(
    a: Seq<Seq<char>>,
    b: Seq<Seq<char>>,
    c: Seq<Seq<char>>,
    d: Seq<Seq<char>>,
    e: Seq<Seq<char>>,
    f: Seq<Seq<char>>,
    g: Seq<Seq<char>>,
    run: Seq<Seq<char>>,
)
    requires
        has_run(a, run) || has_run(b, run) || has_run(c, run) || has_run(d, run) || has_run(e, run)
            || has_run(f, run) || has_run(g, run),
    ensures
        has_run(a + b + c + d + e + f + g, run),
{
    lemma_run_join(a, b, run);
    lemma_run_join(a + b, c, run);
    lemma_run_join(a + b + c, d, run);
    lemma_run_join(a + b + c + d, e, run);
    lemma_run_join(a + b + c + d + e, f, run);
    lemma_run_join(a + b + c + d + e + f, g, run);
}

/// A run of `w` is a run of `w` followed by more words.
proof fn lemma_run_right(w: Seq<Seq<char>>, x: Seq<Seq<char>>, run: Seq<Seq<char>>)
    requires
        has_run(w, run),
    ensures
        has_run(w + x, run),
{
    let k = choose|k: int|
        0 <= k && k + run.len() <= w.len() && #[trigger] w.subrange(k, k + run.len() as int) == run;
    assert((w + x).subrange(k, k + run.len() as int) =~= w.subrange(k, k + run.len() as int));
}

/// The provider flags come right before `/std:`.
pub proof fn lemma_msvc_compile_standard(compile: CompileAction)
    ensures
        has_run(
            compile_command_words(Dialect::Msvc, compile),
            words(compile.arguments.provider_flags@) + seq![msvc_std_text(compile.standard)],
        ),
{
    let args = compile.arguments;
    let provider = words(args.provider_flags@);
    let std = seq![msvc_std_text(compile.standard)];
    let run = provider + std;
    let a = msvc_driver_words(compile) + seq!["/nologo"@, "/utf-8"@, "/bigobj"@];
    let p = a + provider + std;
    assert(p.subrange(a.len() as int, a.len() + run.len() as int) =~= run);
    let h1 = p + flag_if(language_of(compile.standard) is Cxx, "/EHsc"@);
    lemma_run_right(p, flag_if(language_of(compile.standard) is Cxx, "/EHsc"@), run);
    let zc = flag_if(language_of(compile.standard) is Cxx && args.zc_cplusplus, "/Zc:__cplusplus"@);
    lemma_run_right(h1, zc, run);
    let h2 = h1 + zc + seq![msvc_opt_text(args.opt_level)];
    lemma_run_right(h1 + zc, seq![msvc_opt_text(args.opt_level)], run);
    let h3 = h2 + flag_if(args.debug_info, "/Z7"@);
    lemma_run_right(h2, flag_if(args.debug_info, "/Z7"@), run);
    let h4 = h3 + flag_if(args.define_ndebug, "/DNDEBUG"@);
    lemma_run_right(h3, flag_if(args.define_ndebug, "/DNDEBUG"@), run);
    let head = h4 + flag_if(args.dynamic_runtime, "/MD"@);
    lemma_run_right(h4, flag_if(args.dynamic_runtime, "/MD"@), run);
    assert(head =~= msvc_compile_head_words(compile));
    let r1 = head + msvc_compile_dep_words(compile);
    lemma_run_right(head, msvc_compile_dep_words(compile), run);
    let r2 = r1 + msvc_compile_include_words(compile);
    lemma_run_right(r1, msvc_compile_include_words(compile), run);
    let r3 = r2 + pch_option_words(Dialect::Msvc, compile.pch);
    lemma_run_right(r2, pch_option_words(Dialect::Msvc, compile.pch), run);
    let r4 = r3 + msvc_precompile_words(compile);
    lemma_run_right(r3, msvc_precompile_words(compile), run);
    let r5 = r4 + words(args.extra_flags@);
    lemma_run_right(r4, words(args.extra_flags@), run);
    lemma_run_right(r5, clang_cl_unit_words(compile), run);
    let r6 = r5 + clang_cl_unit_words(compile);
    lemma_run_right(r6, msvc_compile_mode_words(compile), run);
    lemma_command_has_run(Dialect::Msvc, compile, run);
}

/// The command names each header unit that clang-cl reads.
proof fn lemma_clang_cl_units(compile: CompileAction)
    ensures
        has_run(compile_command_words(Dialect::Msvc, compile), clang_cl_unit_words(compile)),
{
    hide(msvc_compile_head_words);
    hide(msvc_compile_dep_words);
    hide(msvc_compile_include_words);
    hide(msvc_precompile_words);
    hide(msvc_compile_mode_words);
    let pre = msvc_compile_head_words(compile) + msvc_compile_dep_words(compile)
        + msvc_compile_include_words(compile) + pch_option_words(Dialect::Msvc, compile.pch)
        + msvc_precompile_words(compile) + words(compile.arguments.extra_flags@);
    let units = clang_cl_unit_words(compile);
    lemma_command_run(Dialect::Msvc, compile, pre, units, msvc_compile_mode_words(compile));
}

/// The precompiled header's flags, then the `-Yc` of a precompile,
/// then `extra_flags`, then clang-cl's header units, then the source.
pub proof fn lemma_msvc_compile_tail(compile: CompileAction)
    ensures
        has_run(
            compile_command_words(Dialect::Msvc, compile),
            pch_option_words(Dialect::Msvc, compile.pch) + msvc_precompile_words(compile) + words(
                compile.arguments.extra_flags@,
            ) + clang_cl_unit_words(compile) + msvc_compile_mode_words(compile),
        ),
{
    let tail = pch_option_words(Dialect::Msvc, compile.pch) + msvc_precompile_words(compile)
        + words(compile.arguments.extra_flags@) + clang_cl_unit_words(compile)
        + msvc_compile_mode_words(compile);
    let pre = msvc_compile_head_words(compile) + msvc_compile_dep_words(compile)
        + msvc_compile_include_words(compile);
    lemma_command_run(Dialect::Msvc, compile, pre, tail, seq![]);
}

// Words.

/// The text `path` is written with, as a command-line word.
fn path_string(path: &Utf8PathBuf) -> (text: String)
    ensures
        text@ == path_text(*path),
{
    path_str(path).to_owned()
}

fn mapper_string(windows: bool, file: &Utf8PathBuf) -> (text: String)
    ensures
        text@ == mapper_text(windows, *file),
{
    let mut text = String::new();
    for c in chars: path_str(file).chars()
        invariant
            chars.seq() == path_text(*file),
            text@ =~= mapper_text(windows, *file).take(chars.index() as int),
    {
        text.push(if windows && c == '\\' { '/' } else { c });
    }
    text
}

fn push_word(command: &mut Vec<String>, word: String)
    ensures
        words(final(command)@) =~= words(old(command)@).push(word@),
{
    command.push(word);
}

fn insert_word(command: &mut Vec<String>, at: usize, word: String)
    requires
        at <= words(old(command)@).len(),
    ensures
        words(final(command)@) =~= words(old(command)@).insert(at as int, word@),
{
    command.insert(at, word);
}

fn push_all(command: &mut Vec<String>, items: Vec<String>)
    ensures
        words(final(command)@) =~= words(old(command)@) + words(items@),
{
    let mut items = items;
    command.append(&mut items);
}

/// `prefix`, `text` and `suffix` as one word.
fn joined(prefix: &str, text: &str, suffix: &str) -> (word: String)
    ensures
        word@ == prefix@ + text@ + suffix@,
{
    let mut word = prefix.to_owned();
    word.push_str(text);
    word.push_str(suffix);
    word
}

/// `prefix` and `text` as one word.
fn prefixed(prefix: &str, text: &str) -> (word: String)
    ensures
        word@ == prefix@ + text@,
{
    let mut word = prefix.to_owned();
    word.push_str(text);
    word
}

/// The text of each of `paths`.
fn path_words(paths: &[Utf8PathBuf]) -> (items: Vec<String>)
    ensures
        words(items@) == texts(paths@),
{
    let mut items = Vec::new();
    let mut done = 0;
    while done < paths.len()
        invariant
            done <= paths.len(),
            words(items@) == texts(paths@.take(done as int)),
        decreases paths.len() - done,
    {
        let ghost before = items@;
        items.push(path_string(&paths[done]));
        done += 1;
        assert(paths@.take(done as int) =~= paths@.take(done - 1).push(paths@[done - 1]));
        assert(words(items@) =~= words(before).push(items@.last()@));
        assert(texts(paths@.take(done as int)) =~= texts(paths@.take(done - 1)).push(
            path_text(paths@[done - 1]),
        ));
    }
    assert(paths@.take(done as int) =~= paths@);
    items
}

/// Each of `items`, between `prefix` and `suffix`.
fn wrap_each(items: &[String], prefix: &str, suffix: &str) -> (wrapped_items: Vec<String>)
    ensures
        words(wrapped_items@) == wrapped(prefix@, words(items@), suffix@),
{
    let mut out = Vec::new();
    let mut done = 0;
    while done < items.len()
        invariant
            done <= items.len(),
            words(out@) == wrapped(prefix@, words(items@.take(done as int)), suffix@),
        decreases items.len() - done,
    {
        let ghost before = out@;
        out.push(joined(prefix, items[done].as_str(), suffix));
        done += 1;
        assert(items@.take(done as int) =~= items@.take(done - 1).push(items@[done - 1]));
        assert(words(out@) =~= words(before).push(out@.last()@));
        assert(words(items@.take(done as int)) =~= words(items@.take(done - 1)).push(
            items@[done - 1]@,
        ));
        assert(wrapped(prefix@, words(items@.take(done as int)), suffix@) =~= wrapped(
            prefix@,
            words(items@.take(done - 1)),
            suffix@,
        ).push(prefix@ + items@[done - 1]@ + suffix@));
    }
    assert(items@.take(done as int) =~= items@);
    out
}

/// Appends each of `items` after `head`.
fn push_grouped(command: &mut Vec<String>, head: &str, items: &[String])
    ensures
        words(final(command)@) == words(old(command)@) + grouped(seq![head@], words(items@)),
{
    let mut done = 0;
    while done < items.len()
        invariant
            done <= items.len(),
            words(command@) == words(old(command)@) + grouped(
                seq![head@],
                words(items@.take(done as int)),
            ),
        decreases items.len() - done,
    {
        push_word(command, head.to_owned());
        push_word(command, items[done].clone());
        done += 1;
        assert(items@.take(done as int) =~= items@.take(done - 1).push(items@[done - 1]));
        assert(words(items@.take(done as int)).drop_last() =~= words(items@.take(done - 1)));
        assert(words(command@) =~= words(old(command)@) + grouped(
            seq![head@],
            words(items@.take(done as int)),
        ));
    }
    assert(items@.take(done as int) =~= items@);
}

pub(crate) fn gnu_system_includes(command: &mut Vec<String>, dirs: &[Utf8PathBuf])
    ensures
        words(final(command)@) == words(old(command)@) + grouped(seq!["-isystem"@], texts(dirs@)),
{
    push_grouped(command, "-isystem", &path_words(dirs));
}

/// Appends `-Xlinker <name> -Xlinker <value>`.  `-Xlinker` hands a
/// word to the linker whole; `-Wl,` would split it at a comma.
fn push_xlinker(command: &mut Vec<String>, name: &str, value: String)
    ensures
        words(final(command)@) =~= words(old(command)@) + xlinker(name@) + seq![value@],
{
    push_word(command, "-Xlinker".to_owned());
    push_word(command, name.to_owned());
    push_word(command, "-Xlinker".to_owned());
    push_word(command, value);
}

/// Appends each of `items` after `-Xlinker <name> -Xlinker`.
fn push_xlinker_each(command: &mut Vec<String>, name: &str, items: &[String])
    ensures
        words(final(command)@) == words(old(command)@) + grouped(xlinker(name@), words(items@)),
{
    let mut done = 0;
    while done < items.len()
        invariant
            done <= items.len(),
            words(command@) == words(old(command)@) + grouped(
                xlinker(name@),
                words(items@.take(done as int)),
            ),
        decreases items.len() - done,
    {
        push_xlinker(command, name, items[done].clone());
        done += 1;
        assert(items@.take(done as int) =~= items@.take(done - 1).push(items@[done - 1]));
        assert(words(items@.take(done as int)).drop_last() =~= words(items@.take(done - 1)));
        assert(words(command@) =~= words(old(command)@) + grouped(
            xlinker(name@),
            words(items@.take(done as int)),
        ));
    }
    assert(items@.take(done as int) =~= items@);
}

// The GNU builders.

/// `--target=<triple>` and the sysroot, right after the driver.
#[allow(clippy::ref_option)] // the contract is about the action's own fields
fn gnu_target_args(target: &Option<String>, sysroot: &Option<Sysroot>) -> (args: Vec<String>)
    ensures
        words(args@) =~= target_words(*target, *sysroot),
{
    let mut args = Vec::new();
    if let Some(triple) = target {
        push_word(&mut args, prefixed("--target=", triple.as_str()));
    }
    match sysroot {
        Some(sysroot) if sysroot.apple => {
            push_word(&mut args, "-isysroot".to_owned());
            push_word(&mut args, path_string(&sysroot.path));
        }
        Some(sysroot) => {
            push_word(&mut args, prefixed("--sysroot=", path_str(&sysroot.path)));
        }
        None => {}
    }
    args
}

fn lower_assemble_gnu(assemble: &AssembleAction) -> (command: Vec<String>)
    ensures
        words(command@) =~= gnu_assemble_words(*assemble),
{
    // The driver preprocesses a `.S` input by its extension before
    // assembling it, so defines and include dirs apply as for C.
    let mut command = Vec::new();
    push_word(&mut command, path_string(&assemble.assembler));
    push_all(&mut command, gnu_target_args(&assemble.target, &assemble.sysroot));
    if let Some(depfile) = &assemble.depfile {
        push_word(&mut command, "-MD".to_owned());
        push_word(&mut command, "-MF".to_owned());
        push_word(&mut command, path_string(depfile));
    }
    push_all(&mut command, gnu_assemble_tail(assemble));
    command
}

fn gnu_assemble_tail(assemble: &AssembleAction) -> (command: Vec<String>)
    ensures
        words(command@) =~= gnu_assemble_rest(*assemble),
{
    let mut command = wrap_each(&assemble.defines, "-D", "");
    push_grouped(&mut command, "-I", &path_words(&assemble.include_dirs));
    if assemble.pic {
        push_word(&mut command, "-fPIC".to_owned());
    }
    push_word(&mut command, "-c".to_owned());
    push_word(&mut command, path_string(&assemble.source));
    push_word(&mut command, "-o".to_owned());
    push_word(&mut command, path_string(&assemble.object));
    command
}

fn lower_archive_gnu(archive: &ArchiveAction) -> (command: Vec<String>)
    ensures
        words(command@) =~= gnu_archive_words(*archive),
{
    // GNU `ar` archives with the `crs` mode flags (create, replace,
    // write index): `ar crs <lib> <obj>...`.
    let mut command = Vec::new();
    push_word(&mut command, path_string(&archive.archiver));
    push_word(&mut command, "crs".to_owned());
    push_word(&mut command, path_string(&archive.output));
    push_all(&mut command, path_words(&archive.inputs));
    command
}

/// What a link adds to the driver's command line before its inputs.
fn gnu_link_head(link: &LinkAction) -> (command: Vec<String>)
    ensures
        words(command@) =~= gnu_link_head_words(*link),
{
    let mut command = Vec::new();
    push_word(&mut command, path_string(&link.linker));
    push_all(&mut command, gnu_target_args(&link.target, &link.sysroot));
    if let LinkOutput::SharedLibrary(format) = &link.produces {
        match format {
            SharedLibraryFormat::MachO => push_word(&mut command, "-dynamiclib".to_owned()),
            // What a plugin leaves undefined the program that loads it
            // defines, which `-shared` takes for granted.
            SharedLibraryFormat::MachOBundle => {
                push_word(&mut command, "-bundle".to_owned());
                push_word(&mut command, "-undefined".to_owned());
                push_word(&mut command, "dynamic_lookup".to_owned());
            }
            SharedLibraryFormat::Elf | SharedLibraryFormat::Coff { .. } => {
                push_word(&mut command, "-shared".to_owned());
            }
        }
    }
    command
}

/// The name a shared library records for itself.
fn gnu_link_name(link: &LinkAction) -> (command: Vec<String>)
    ensures
        words(command@) =~= gnu_name_words(*link),
{
    let mut command = Vec::new();
    if let LinkOutput::SharedLibrary(format) = &link.produces {
        // The name a dependent records for the library and loads it
        // by: the bare file name, found through the dependent's run
        // path, never the build-tree path the link was given.
        match format {
            SharedLibraryFormat::Elf => {
                push_xlinker(&mut command, "-soname", leaf_string(&link.output));
            }
            SharedLibraryFormat::MachO => {
                push_word(&mut command, "-install_name".to_owned());
                push_word(&mut command, prefixed("@rpath/", leaf_string(&link.output).as_str()));
            }
            SharedLibraryFormat::MachOBundle => {}
            SharedLibraryFormat::Coff { import_library } => {
                push_xlinker(&mut command, "--out-implib", path_string(import_library));
            }
        }
    }
    command
}

fn lower_link_gnu(link: &LinkAction) -> (command: Vec<String>)
    ensures
        words(command@) =~= gnu_link_words(*link),
{
    // System libraries follow the archives so a static library's
    // dependencies resolve left-to-right under GNU `ld`.
    let mut command = gnu_link_head(link);
    push_all(&mut command, path_words(&link.inputs));
    push_all(&mut command, link.arguments.clone());
    push_all(&mut command, wrap_each(&link.link_libs, "-l", ""));
    push_grouped(&mut command, "-framework", &link.frameworks);
    // GCC's own option for this is newer than 14.2.
    push_xlinker_each(&mut command, "-weak_framework", &link.weak_frameworks);
    push_all(&mut command, gnu_link_name(link));
    push_xlinker_each(&mut command, "-rpath", &path_words(&link.rpath));
    push_xlinker_each(&mut command, "-rpath-link", &path_words(&link.rpath_link));
    push_word(&mut command, "-o".to_owned());
    push_word(&mut command, path_string(&link.output));
    command
}

// The MSVC builders.

fn lower_archive_msvc(archive: &ArchiveAction) -> (command: Vec<String>)
    ensures
        words(command@) =~= msvc_archive_words(*archive),
{
    let mut command = Vec::new();
    push_word(&mut command, path_string(&archive.archiver));
    push_word(&mut command, "/nologo".to_owned());
    push_word(&mut command, prefixed("/OUT:", path_string(&archive.output).as_str()));
    push_all(&mut command, path_words(&archive.inputs));
    command
}

/// What follows `/link` in a MSVC link, before the user's arguments.
fn msvc_link_kind(produces: &LinkOutput) -> (command: Vec<String>)
    ensures
        words(command@) =~= msvc_kind_words(*produces),
{
    let mut command = Vec::new();
    match produces {
        LinkOutput::Executable => push_word(&mut command, "/SUBSYSTEM:CONSOLE".to_owned()),
        LinkOutput::SharedLibrary(format) => {
            push_word(&mut command, "/DLL".to_owned());
            if let SharedLibraryFormat::Coff { import_library } = format {
                push_word(&mut command, prefixed("/IMPLIB:", path_string(import_library).as_str()));
            }
        }
    }
    command
}

fn lower_link_msvc(link: &LinkAction) -> (command: Vec<String>)
    ensures
        words(command@) =~= msvc_link_words(*link),
{
    // cl.exe consumes object and `.lib` inputs positionally and
    // forwards `/link` options to the linker, so system libraries are
    // spelled `<name>.lib` and passed as positional inputs after the
    // archives.  link.exe infers the subsystem before it searches
    // archives, so when only an archive member defines `main`
    // (Boost.Test's) and nothing else pulls that member in, the link
    // fails with LNK1561 unless the subsystem is named.  CMake and Meson
    // name it for every console executable too; a later `/SUBSYSTEM` in
    // ldflags still wins.
    let mut command = Vec::new();
    push_word(&mut command, path_string(&link.linker));
    push_word(&mut command, "/nologo".to_owned());
    push_all(&mut command, path_words(&link.inputs));
    push_all(&mut command, wrap_each(&link.link_libs, "", ".lib"));
    push_word(&mut command, prefixed("/Fe", path_string(&link.output).as_str()));
    push_word(&mut command, "/link".to_owned());
    push_all(&mut command, msvc_link_kind(&link.produces));
    push_all(&mut command, link.arguments.clone());
    command
}

fn lower_assemble_msvc(assemble: &AssembleAction) -> (command: Vec<String>)
    ensures
        words(command@) =~= msvc_assemble_words(*assemble),
{
    let mut command = Vec::new();
    push_word(&mut command, path_string(&assemble.assembler));
    push_word(&mut command, "/nologo".to_owned());
    push_word(&mut command, "/c".to_owned());
    push_all(&mut command, wrap_each(&assemble.defines, "/D", ""));
    push_grouped(&mut command, "/I", &path_words(&assemble.include_dirs));
    push_word(&mut command, "/Fo".to_owned());
    push_word(&mut command, path_string(&assemble.object));
    push_word(&mut command, path_string(&assemble.source));
    command
}

// The compile builders.

/// The `-m<name>` flag of each of `sets`.
fn isa_flags(sets: &[InstructionSet]) -> (items: Vec<String>)
    ensures
        words(items@) == isa_words(sets@),
{
    let mut items = Vec::new();
    let mut done = 0;
    while done < sets.len()
        invariant
            done <= sets.len(),
            words(items@) == isa_words(sets@.take(done as int)),
        decreases sets.len() - done,
    {
        let ghost before = items@;
        items.push(prefixed("-m", sets[done].as_str()));
        done += 1;
        assert(sets@.take(done as int) =~= sets@.take(done - 1).push(sets@[done - 1]));
        assert(words(items@) =~= words(before).push(items@.last()@));
        assert(isa_words(sets@.take(done as int)) =~= isa_words(sets@.take(done - 1)).push(
            isa_flag_text(sets@[done - 1]),
        ));
    }
    assert(sets@.take(done as int) =~= sets@);
    items
}

/// The set naming the one `/arch:` that `cl` takes for `sets`.
pub fn msvc_arch_set(sets: &[InstructionSet]) -> (arch: Option<InstructionSet>)
    ensures
        arch == highest_msvc_arch(sets@),
{
    let mut avx = false;
    let mut avx2 = false;
    let mut avx512 = false;
    let mut done = 0;
    while done < sets.len()
        invariant
            done <= sets.len(),
            avx == takes_msvc_arch(sets@.take(done as int), InstructionSet::Avx),
            avx2 == takes_msvc_arch(sets@.take(done as int), InstructionSet::Avx2),
            avx512 == takes_msvc_arch(sets@.take(done as int), InstructionSet::Avx512f),
        decreases sets.len() - done,
    {
        let ghost before = sets@.take(done as int);
        let set = sets[done];
        match set {
            InstructionSet::Sse2
            | InstructionSet::Sse3
            | InstructionSet::Ssse3
            | InstructionSet::Sse41
            | InstructionSet::Sse42 => {}
            InstructionSet::Avx | InstructionSet::F16c | InstructionSet::Fma => avx = true,
            InstructionSet::Avx2 => avx2 = true,
            InstructionSet::Avx512f
            | InstructionSet::Avx512cd
            | InstructionSet::Avx512bw
            | InstructionSet::Avx512dq
            | InstructionSet::Avx512vl => avx512 = true,
        }
        let ghost after = sets@.take(done + 1);
        assert(after =~= before.push(set));
        assert forall|arch: InstructionSet| #[trigger]
            takes_msvc_arch(after, arch) == (takes_msvc_arch(before, arch) || msvc_arch(set)
                == Some(arch)) by {
            assert(after[before.len() as int] == set);
            assert(forall|i: int| 0 <= i < before.len() ==> after[i] == before[i]);
        }
        done += 1;
    }
    assert(sets@.take(done as int) =~= sets@);
    if avx512 {
        Some(InstructionSet::Avx512f)
    } else if avx2 {
        Some(InstructionSet::Avx2)
    } else if avx {
        Some(InstructionSet::Avx)
    } else {
        None
    }
}

/// The `/arch:` flag `cl` takes for `sets`.
fn msvc_arch_flags(sets: &[InstructionSet]) -> (items: Vec<String>)
    ensures
        words(items@) == msvc_arch_words(sets@),
{
    let mut items = Vec::new();
    match msvc_arch_set(sets) {
        Some(InstructionSet::Avx512f) => items.push("/arch:AVX512".to_owned()),
        Some(InstructionSet::Avx2) => items.push("/arch:AVX2".to_owned()),
        Some(_) => items.push("/arch:AVX".to_owned()),
        None => {}
    }
    assert(words(items@) =~= msvc_arch_words(sets@));
    items
}

/// What makes a compile read `pch`, ahead of the flags a user adds,
/// one of which could be a forced include of its own: GCC uses a
/// `.gch` only for the first.
fn pch_flags(dialect: Dialect, pch: &PchUse) -> (flags: Vec<String>)
    requires
        pch_lowerable(*pch),
    ensures
        words(flags@) =~= pch_words(dialect, *pch),
{
    let mut flags = Vec::new();
    match pch {
        PchUse::Text(header) => match dialect {
            Dialect::GnuLike => {
                push_word(&mut flags, "-include".to_owned());
                push_word(&mut flags, path_string(header));
            }
            Dialect::Msvc => push_word(&mut flags, prefixed("/FI", path_string(header).as_str())),
        },
        PchUse::Binary(pch) => match pch.format {
            PchFormat::Gcc => match &pch.stub {
                Some(stub) => {
                    push_word(&mut flags, "-Winvalid-pch".to_owned());
                    // So a compiler cache that preprocesses first reads
                    // the `.gch` there too, not the stub.
                    push_word(&mut flags, "-fpch-preprocess".to_owned());
                    push_word(&mut flags, "-include".to_owned());
                    push_word(&mut flags, path_string(stub));
                }
                None => unreachable!("the planner gives GCC's header a stub"),
            },
            PchFormat::Clang => {
                push_word(&mut flags, "-include-pch".to_owned());
                push_word(&mut flags, path_string(&pch.artifact));
            }
            PchFormat::Msvc => {
                push_word(&mut flags, prefixed("/Yu", path_string(&pch.header).as_str()));
                push_word(&mut flags, prefixed("/FI", path_string(&pch.header).as_str()));
                push_word(&mut flags, prefixed("/Fp", path_string(&pch.artifact).as_str()));
            }
        },
    }
    flags
}

/// What a compile reads of its precompiled header, if it has one.
fn pch_option_flags(dialect: Dialect, compile: &CompileAction) -> (flags: Vec<String>)
    requires
        compile.pch matches Some(pch) ==> pch_lowerable(pch),
    ensures
        words(flags@) =~= pch_option_words(dialect, compile.pch),
{
    match &compile.pch {
        Some(pch) => pch_flags(dialect, pch),
        None => Vec::new(),
    }
}

fn gnu_std_string(standard: LanguageStandard, gnu_extensions: bool) -> (word: String)
    ensures
        word@ == gnu_std_text(standard, gnu_extensions),
{
    if gnu_extensions {
        prefixed("-std=gnu", iso_suffix(standard))
    } else {
        prefixed("-std=", standard.as_str())
    }
}

/// The language mode recorded by a module collation, including the
/// dialect even when the ISO and GNU modes report the same __cplusplus.
pub fn module_standard(standard: LanguageStandard, gnu_extensions: bool) -> (mode: String)
    ensures
        "-std="@ + mode@ == gnu_std_text(standard, gnu_extensions),
{
    if gnu_extensions {
        let mode = prefixed("gnu", iso_suffix(standard));
        proof {
            reveal_strlit("-std=");
            reveal_strlit("gnu");
            reveal_strlit("-std=gnu");
            assert("-std="@ + "gnu"@ =~= "-std=gnu"@);
        }
        assert("-std="@ + mode@ =~= gnu_std_text(standard, gnu_extensions));
        mode
    } else {
        standard.as_str().to_owned()
    }
}

fn iso_suffix(standard: LanguageStandard) -> (suffix: &'static str)
    ensures suffix@ == iso_std_text(standard).drop_first(),
{
    let iso = standard.as_str();
    proof {
        lemma_iso_prefix(standard);
        vstd::utf8::encode_utf8_first_scalar(iso@);
        vstd::utf8::encode_utf8_valid_utf8(iso@);
        assert(vstd::utf8::encode_scalar('c' as u32).len() == 1);
        reveal_with_fuel(vstd::utf8::is_char_boundary, 2);
        vstd::utf8::encode_utf8_valid_utf8(iso@.drop_first());
        assert(vstd::utf8::pop_first_scalar(iso.spec_bytes())
            =~= vstd::utf8::encode_utf8(iso@.drop_first()));
    }
    let suffix = iso.split_at(1).1;
    proof {
        assert(suffix.spec_bytes() =~= vstd::utf8::encode_utf8(iso@.drop_first()));
        vstd::utf8::encode_utf8_decode_utf8(iso@.drop_first());
        vstd::utf8::encode_utf8_decode_utf8(suffix@);
    }
    suffix
}

/// GNU/Clang compile argv: driver, target and sysroot, provider flags,
/// standard, profile (`-O<n>` / `-g` / `-DNDEBUG`).
fn gnu_compile_head(compile: &CompileAction) -> (command: Vec<String>)
    ensures
        words(command@) =~= gnu_compile_head_words(*compile),
{
    let args = &compile.arguments;
    let mut command = Vec::new();
    push_word(&mut command, path_string(&compile.compiler));
    push_all(&mut command, gnu_target_args(&compile.target, &compile.sysroot));
    push_all(&mut command, args.provider_flags.clone());
    push_word(&mut command, gnu_std_string(compile.standard, compile.gnu_extensions));
    push_word(&mut command, args.opt_level.as_flag().to_owned());
    if args.debug_info {
        push_word(&mut command, "-g".to_owned());
    }
    if args.pic {
        push_word(&mut command, "-fPIC".to_owned());
    }
    if args.define_ndebug {
        push_word(&mut command, "-DNDEBUG".to_owned());
    }
    command
}

/// The `-MD -MF <depfile>` (plus `-MT`) dependency block of a GNU compile.
fn gnu_compile_deps(compile: &CompileAction) -> (command: Vec<String>)
    ensures
        words(command@) =~= gnu_compile_dep_words(*compile),
{
    let mut command = Vec::new();
    if let Some(depfile) = &compile.depfile {
        // `-MD`, not `-MMD`: `-MMD` omits headers found through
        // system include dirs, so an edit under an `-isystem` path
        // (an extracted registry package, a pkg-config dir) would
        // stop invalidating rebuilds.
        push_word(&mut command, "-MD".to_owned());
        push_word(&mut command, "-MF".to_owned());
        push_word(&mut command, path_string(depfile));
        match &compile.mode {
            // In syntax-only mode `-MT` names the stamp, the edge's
            // output, as the depfile's target; the driver's default target
            // is `<source stem>.o`, which this edge does not produce.  A
            // scan's is its report.
            CompileMode::SyntaxOnly { stamp: output }
            | CompileMode::Scan { report: output, .. } => {
                push_word(&mut command, "-MT".to_owned());
                push_word(&mut command, path_string(output));
            }
            CompileMode::Precompile(_) => {
                push_word(&mut command, "-MT".to_owned());
                push_word(&mut command, path_string(&compile.object));
            }
            CompileMode::Object | CompileMode::HeaderUnit { .. } => {}
        }
    }
    command
}

/// Defines, includes, system includes, instruction sets, floating-point
/// settings, aliasing rule, signed overflow and Objective-C reference
/// counting of a GNU compile.
fn gnu_compile_includes(compile: &CompileAction) -> (command: Vec<String>)
    ensures
        words(command@) =~= gnu_compile_include_words(*compile),
{
    let args = &compile.arguments;
    let mut command = Vec::new();
    push_all(&mut command, wrap_each(&args.defines, "-D", ""));
    push_grouped(&mut command, "-I", &path_words(&args.include_dirs));
    // System include dirs come after the user dirs: `-isystem`
    // paths are searched after every `-I` path, so spelling them
    // last keeps argv order aligned with the actual search order.
    gnu_system_includes(&mut command, &args.system_include_dirs);
    push_all(&mut command, isa_flags(&args.instruction_sets));
    if matches!(args.fp_contract, Some(FpContract::Off)) {
        push_word(&mut command, "-ffp-contract=off".to_owned());
    }
    if args.float_store {
        push_word(&mut command, "-ffloat-store".to_owned());
    }
    if !args.strict_aliasing {
        push_word(&mut command, "-fno-strict-aliasing".to_owned());
    }
    if args.wrapv {
        push_word(&mut command, "-fwrapv".to_owned());
    }
    if args.objc_arc {
        push_word(&mut command, "-fobjc-arc".to_owned());
    }
    command
}

/// What a GNU compile says of its modules, before the source, whose
/// language `-x` sets.
fn gnu_compile_modules(compile: &CompileAction) -> (command: Vec<String>)
    ensures
        words(command@) =~= gnu_compile_module_words(*compile),
{
    let scan = matches!(&compile.mode, CompileMode::Scan { .. });
    let mut command = Vec::new();
    if let Some(modules) = &compile.modules {
        match modules.format {
            ModuleFormat::ClangCl | ModuleFormat::Msvc => {}
            ModuleFormat::Clang => {
                if modules.interface.is_some() {
                    push_word(&mut command, "-x".to_owned());
                    push_word(&mut command, "c++-module".to_owned());
                }
                if !scan {
                    push_word(&mut command, prefixed("@", path_string(&modules.map).as_str()));
                }
            }
            ModuleFormat::Gcc => {
                // GCC takes a module extension for a file to link.
                push_word(&mut command, "-fmodules-ts".to_owned());
                push_word(&mut command, "-x".to_owned());
                push_word(&mut command, "c++".to_owned());
                if !scan {
                    push_word(
                        &mut command,
                        prefixed("-fmodule-mapper=", path_string(&modules.map).as_str()),
                    );
                    // Keeps rules Ninja cannot read out of the depfile. The
                    // dyndep file has the imports.
                    push_word(&mut command, "-Mno-modules".to_owned());
                }
            }
        }
    }
    if compile.arguments.enable_cxx_modules {
        push_word(&mut command, "-fcxx-modules".to_owned());
    }
    match &compile.header_map {
        None => push_all(
            &mut command,
            wrap_each(&path_words(&compile.header_units), "-fmodule-file=", ""),
        ),
        Some(map) => {
            let file = path_string(&map.file);
            if compile.modules.is_none() {
                push_word(&mut command, "-fmodules-ts".to_owned());
                // Keeps rules Ninja cannot read out of the depfile.
                push_word(&mut command, "-Mno-modules".to_owned());
                push_word(&mut command, prefixed("-fmodule-mapper=", file.as_str()));
            } else if scan {
                let file = mapper_string(cfg!(windows), &map.file);
                push_word(
                    &mut command,
                    prefixed("-fmodule-mapper=|@g++-mapper-server -f - ", file.as_str()),
                );
            }
        }
    }
    command
}

fn header_unit_kind(system: bool) -> (command: Vec<String>)
    ensures
        words(command@) =~= header_unit_kind_words(system),
{
    let (kind, flag) = if system {
        ("c++-system-header", "-fmodule-header=system")
    } else {
        ("c++-header", "-fmodule-header")
    };
    let mut command = Vec::new();
    push_word(&mut command, "-x".to_owned());
    push_word(&mut command, kind.to_owned());
    push_word(&mut command, flag.to_owned());
    command
}

/// The source and what the mode does with it, at the end of a GNU compile.
fn gnu_compile_mode(compile: &CompileAction) -> (command: Vec<String>)
    ensures
        words(command@) =~= gnu_compile_mode_words(*compile),
{
    let gcc_modules = match &compile.modules {
        Some(modules) => match modules.format {
            ModuleFormat::Gcc => true,
            ModuleFormat::Clang | ModuleFormat::ClangCl | ModuleFormat::Msvc => false,
        },
        None => false,
    };
    let mut command = Vec::new();
    match &compile.mode {
        // GCC reports while it preprocesses, and what it preprocessed
        // is of no use.
        CompileMode::Scan { report, .. } if gcc_modules => {
            push_word(&mut command, "-E".to_owned());
            push_word(&mut command, path_string(&compile.source));
            push_word(&mut command, prefixed("-fdeps-file=", path_string(report).as_str()));
            push_word(
                &mut command,
                prefixed("-fdeps-target=", path_string(&compile.object).as_str()),
            );
            push_word(&mut command, "-fdeps-format=p1689r5".to_owned());
            push_word(&mut command, "-o".to_owned());
            push_word(&mut command, NULL_DEVICE.to_owned());
        }
        // `clang-scan-deps` reads the compile it reports on.
        CompileMode::Object | CompileMode::Scan { .. } => {
            push_word(&mut command, "-c".to_owned());
            push_word(&mut command, path_string(&compile.source));
            push_word(&mut command, "-o".to_owned());
            push_word(&mut command, path_string(&compile.object));
        }
        CompileMode::SyntaxOnly { .. } => {
            push_word(&mut command, path_string(&compile.source));
            push_word(&mut command, "-fsyntax-only".to_owned());
        }
        CompileMode::HeaderUnit { system, .. } => {
            // With `-w`, GCC links what it wrote unless told not to.
            // Clang warns that it does not use the option here.
            if compile.header_map.is_some() {
                push_word(&mut command, "-c".to_owned());
            }
            push_all(&mut command, header_unit_kind(*system));
            push_word(&mut command, path_string(&compile.source));
            push_word(&mut command, "-o".to_owned());
            push_word(&mut command, path_string(&compile.object));
        }
        CompileMode::Precompile(pch) => {
            if compile.source != pch.header {
                push_word(&mut command, "-include".to_owned());
                push_word(&mut command, path_string(&pch.header));
            }
            let kind = match compile.standard.language() {
                SourceLanguage::C => "c-header",
                SourceLanguage::Cxx => "c++-header",
            };
            push_word(&mut command, "-x".to_owned());
            push_word(&mut command, kind.to_owned());
            // With `-w` and no `-c`, GCC goes on to link the header. Clang
            // does not, and `-c` would let sccache restore a stale file.
            if matches!(pch.format, PchFormat::Gcc) {
                push_word(&mut command, "-c".to_owned());
            }
            push_word(&mut command, path_string(&compile.source));
            push_word(&mut command, "-o".to_owned());
            push_word(&mut command, path_string(&compile.object));
        }
    }
    command
}

pub open spec fn probe_words(dialect: Dialect, compile: CompileAction) -> Seq<Seq<char>> {
    let settings = match dialect {
        Dialect::GnuLike => gnu_compile_head_words(compile) + gnu_compile_include_words(compile),
        Dialect::Msvc => msvc_compile_head_words(compile) + msvc_compile_include_words(compile),
    };
    settings + words(compile.arguments.extra_flags@)
}

/// Driver and compile settings for a toolchain probe, before applying
/// any source, output, dependency, PCH or module options. `None` if the
/// dialect has no flag for the compile's standard.
pub fn probe_argv(dialect: Dialect, compile: &CompileAction) -> (result: Option<Vec<String>>)
    ensures
        result is Some <==> (dialect is Msvc ==> msvc_has_std(compile.standard)),
        result matches Some(command) ==> words(command@) =~= probe_words(dialect, *compile),
{
    let mut command;
    match dialect {
        Dialect::GnuLike => {
            command = gnu_compile_head(compile);
            push_all(&mut command, gnu_compile_includes(compile));
        }
        Dialect::Msvc => {
            compile.standard.msvc_spelling()?;
            command = msvc_compile_head(compile);
            push_all(&mut command, msvc_compile_includes(compile));
        }
    }
    push_all(&mut command, compile.arguments.extra_flags.clone());
    Some(command)
}

/// Whether a compiler of `kind` lists its options for `-###`.  `cl` does
/// not know it.
pub open spec fn lists_options(kind: CompilerKind, standard: LanguageStandard) -> bool {
    match kind {
        CompilerKind::Gcc | CompilerKind::Clang | CompilerKind::AppleClang => true,
        CompilerKind::ClangCl => msvc_has_std(standard),
        CompilerKind::Msvc | CompilerKind::Unknown => false,
    }
}

/// The end of [`option_query_words`].  Clang deletes the file that `-MJ` or
/// `--serialize-diagnostics` names even for `-###`, so they come again
/// here, where they win.  `clang-cl` calls the second unknown, but writes
/// its file.  Repeating it there can be an error under `/WX`, even with
/// `-Wno-unknown-argument`.  `clang-cl` then lists nothing and Cabin misses
/// a flag, so that file is not protected.
pub open spec fn query_end_words(kind: CompilerKind) -> Seq<Seq<char>> {
    seq!["-x"@, "c"@, "-fsyntax-only"@, "-"@] + match kind {
        CompilerKind::Clang | CompilerKind::AppleClang => seq![
            "-MJ"@,
            null_device_text(),
            "--serialize-diagnostics"@,
            null_device_text(),
        ],
        CompilerKind::ClangCl => seq!["/clang:-MJ"@ + null_device_text()],
        _ => seq![],
    }
}

fn query_end(kind: CompilerKind) -> (end: Vec<String>)
    ensures
        words(end@) =~= query_end_words(kind),
{
    let mut end = Vec::new();
    push_word(&mut end, "-x".to_owned());
    push_word(&mut end, "c".to_owned());
    push_word(&mut end, "-fsyntax-only".to_owned());
    push_word(&mut end, "-".to_owned());
    match kind {
        CompilerKind::Clang | CompilerKind::AppleClang => {
            push_word(&mut end, "-MJ".to_owned());
            push_word(&mut end, NULL_DEVICE.to_owned());
            push_word(&mut end, "--serialize-diagnostics".to_owned());
            push_word(&mut end, NULL_DEVICE.to_owned());
        }
        CompilerKind::ClangCl => push_word(&mut end, prefixed("/clang:-MJ", NULL_DEVICE)),
        _ => {}
    }
    end
}

/// [`option_query`]'s command.  `-###` keeps the driver from compiling and
/// comes first, as an option that lacks its argument would take it.  Clang
/// refuses some flags for an object that it takes for a syntax check, and
/// then lists nothing.
pub open spec fn option_query_words(kind: CompilerKind, compile: CompileAction) -> Seq<Seq<char>> {
    let head = if kind is ClangCl {
        msvc_compile_head_words(compile)
    } else {
        gnu_compile_head_words(compile)
    };
    head.insert(1, "-###"@) + words(compile.arguments.extra_flags@) + query_end_words(kind)
}

proof fn lemma_gnu_head_names_the_driver(compile: CompileAction)
    ensures
        gnu_compile_head_words(compile).len() > 0,
{
    hide(target_words);
    hide(words);
    hide(flag_if);
}

proof fn lemma_msvc_head_names_the_driver(compile: CompileAction)
    ensures
        msvc_compile_head_words(compile).len() > 0,
{
    hide(words);
    hide(flag_if);
}

/// The command with which a compiler of `kind` lists the options of
/// `compile`, those from its response files included.  Defines and include
/// directories are left out, so sources that differ in them share it.
pub fn option_query(kind: CompilerKind, compile: &CompileAction) -> (query: Option<Vec<String>>)
    ensures
        query is Some <==> lists_options(kind, compile.standard),
        query matches Some(command) ==> words(command@) =~= option_query_words(kind, *compile),
{
    hide(gnu_compile_head_words);
    hide(msvc_compile_head_words);
    hide(query_end_words);
    let mut command = match kind {
        CompilerKind::Gcc | CompilerKind::Clang | CompilerKind::AppleClang => {
            gnu_compile_head(compile)
        }
        CompilerKind::ClangCl => {
            compile.standard.msvc_spelling()?;
            msvc_compile_head(compile)
        }
        CompilerKind::Msvc | CompilerKind::Unknown => return None,
    };
    proof {
        lemma_gnu_head_names_the_driver(*compile);
        lemma_msvc_head_names_the_driver(*compile);
    }
    insert_word(&mut command, 1, "-###".to_owned());
    push_all(&mut command, compile.arguments.extra_flags.clone());
    push_all(&mut command, query_end(kind));
    Some(command)
}

/// GNU/Clang compile argv: driver, target and sysroot, provider flags,
/// standard, profile, the dependency block, defines, includes, system
/// includes, instruction sets, precompiled header, escape-hatch flags,
/// modules, and the mode-specific tail.
fn compile_argv_gnu(compile: &CompileAction) -> (command: Vec<String>)
    requires
        compile_lowerable(Dialect::GnuLike, *compile),
    ensures
        words(command@) =~= gnu_compile_words(*compile),
{
    let mut command = gnu_compile_head(compile);
    push_all(&mut command, gnu_compile_deps(compile));
    push_all(&mut command, gnu_compile_includes(compile));
    push_all(&mut command, pch_option_flags(Dialect::GnuLike, compile));
    push_all(&mut command, compile.arguments.extra_flags.clone());
    push_all(&mut command, gnu_compile_modules(compile));
    push_all(&mut command, gnu_compile_mode(compile));
    command
}

/// The `cl.exe` flag that forces the source's language, prepended to the
/// file name (`/Tp<file>` for C++, `/Tc<file>` for C).
///
/// `cl` infers language from extension and only defaults `.cpp` / `.cxx`
/// to C++; Cabin also classifies `.cc`, `.c++`, and `.C` as C++ (and
/// `.c` as C).  Forcing the language makes every supported extension
/// compile as the language Cabin classified it.
fn msvc_source_flag(language: SourceLanguage) -> (flag: String)
    ensures
        flag@ == msvc_source_text(language),
{
    match language {
        SourceLanguage::C => "/Tc".to_owned(),
        SourceLanguage::Cxx => "/Tp".to_owned(),
    }
}

fn msvc_opt_flag(opt: OptLevel) -> (flag: String)
    ensures
        flag@ == msvc_opt_text(opt),
{
    match opt {
        OptLevel::O0 => "/Od".to_owned(),
        OptLevel::O1 | OptLevel::S | OptLevel::Z => "/O1".to_owned(),
        // cl.exe has no `/O3`; `/O2` is its maximum speed setting.
        OptLevel::O2 | OptLevel::O3 => "/O2".to_owned(),
    }
}

fn msvc_driver(compile: &CompileAction) -> (command: Vec<String>)
    ensures
        words(command@) =~= msvc_driver_words(*compile),
{
    let mut command = Vec::new();
    push_word(&mut command, path_string(&compile.compiler));
    match &compile.modules {
        Some(m) if !matches!(compile.mode, CompileMode::Scan { .. }) => {
            push_word(&mut command, prefixed("@", path_str(&m.map)));
        }
        _ => {}
    }
    if let Some(map) = &compile.header_map {
        push_word(&mut command, prefixed("@", path_str(&map.file)));
    }
    command
}

/// Keep the scanner, driver and `@map` together. cl accepts multiple response
/// files on its command line, but cannot expand one inside another.
/// Callers put only the command tail after this prefix in the file.
#[must_use]
pub fn response_file_prefix(
    dialect: Dialect, action: &BuildAction, windows_host: bool,
) -> (prefix: Vec<String>)
    ensures
        words(prefix@) == response_prefix(dialect, *action, windows_host),
        prefix@.len() <= command_spec(dialect, *action).len(),
        command_spec(dialect, *action).take(prefix@.len() as int) == words(prefix@),
{
    // The compile prefix is independent of GNU flags and the MSVC command tail.
    hide(gnu_compile_words);
    hide(msvc_driver_words);
    hide(msvc_compile_dep_words);
    hide(msvc_compile_include_words);
    hide(pch_option_words);
    hide(msvc_precompile_words);
    hide(msvc_compile_mode_words);
    hide(command_spec);
    let prefix = match action {
        BuildAction::Archive(a) => vec![path_string(&a.archiver)],
        BuildAction::Link(l) => vec![path_string(&l.linker)],
        BuildAction::Compile(c) if windows_host && matches!(dialect, Dialect::Msvc)
            && c.clang_cl && c.module_response.is_some() && c.compiler_wrapper.is_none() => {
            let mut command = compile_front(c);
            push_all(&mut command, msvc_driver(c));
            command
        }
        BuildAction::Compile(c) if windows_host && matches!(dialect, Dialect::Msvc)
            && !c.clang_cl && !c.clang_depfile => match &c.mode {
                CompileMode::Scan { scanner: Some(_), .. } => Vec::new(),
                CompileMode::Scan { .. } => msvc_driver(c),
                _ if c.compiler_wrapper.is_none() => msvc_driver(c),
                _ => Vec::new(),
            },
        _ => Vec::new(),
    };
    proof {
        lemma_response_prefix(dialect, *action, windows_host);
        assert(words(prefix@) =~= response_prefix(dialect, *action, windows_host));
    }
    prefix
}

/// The option by which `cl` writes the files `action` reads to `list`.
/// The command of `clang-cl` names a depfile for them already.
pub open spec fn list_option(action: BuildAction, list: Seq<char>) -> Seq<Seq<char>> {
    match action {
        BuildAction::Compile(c) if c.clang_cl => seq![],
        _ => seq!["/sourceDependencies"@, list],
    }
}

/// The command that runs `scan`, a module scan planned for `cl` or
/// `clang-cl`, again and has it write the files it reads: `cl` as JSON to
/// `list`, `clang-cl` as the depfile that the scan names, which `list`
/// must be then. The arguments can be longer than Windows allows, so they
/// come second, as the contents for the file `response`. Another action
/// can have an empty [`response_file_prefix`], and then the command names
/// no program.
///
/// # Errors
/// As for [`lower()`].
pub fn rescan_command(
    dialect: Dialect, scan: &BuildAction, list: &str, response: &str,
) -> (result: Result<(Vec<String>, String), Unlowerable>)
    ensures
        match result {
            Ok((command, contents)) => {
                let prefix = response_prefix(dialect, *scan, true);
                &&& lowerable(dialect, *scan)
                &&& words(command@) =~= prefix.push("@"@ + response@)
                &&& exists|args: Seq<String>, body: Seq<char>| {
                    &&& words(args) =~= command_spec(dialect, *scan).skip(prefix.len() as int)
                        + list_option(*scan, list@)
                    &&& #[trigger] rsp_encodes(windows_rsp(dialect, *scan, true), args, body)
                    &&& contents@ == (if dialect is Msvc { "\u{feff}"@ } else { ""@ }) + body
                }
            },
            Err(_) => !lowerable(dialect, *scan),
        },
{
    let mut all = lower(dialect, scan)?.command;
    if !matches!(scan, BuildAction::Compile(c) if c.clang_cl) {
        push_word(&mut all, "/sourceDependencies".to_owned());
        push_word(&mut all, list.to_owned());
    }
    // Both compilers read a response file on any host.
    let mut command = response_file_prefix(dialect, scan, true);
    let args = &all[command.len()..];
    let body = dialect.response_file_args(scan, true, args);
    proof {
        let n = command@.len() as int;
        assert(words(args@) =~= words(all@).skip(n));
        assert(words(all@) =~= command_spec(dialect, *scan) + list_option(*scan, list@));
        assert(rsp_encodes(windows_rsp(dialect, *scan, true), args@, body@));
    }
    let contents = prefixed(dialect.response_file_header(), body.as_str());
    push_word(&mut command, prefixed("@", response));
    Ok((command, contents))
}

/// What an MSVC compile says before its dependency block: the driver,
/// `/nologo`, `/utf-8`, `/bigobj`, provider flags, standard, and profile.
fn msvc_compile_head(compile: &CompileAction) -> (command: Vec<String>)
    requires
        msvc_has_std(compile.standard),
    ensures
        words(command@) =~= msvc_compile_head_words(*compile),
{
    hide(msvc_driver_words);
    let args = &compile.arguments;
    let mut command = msvc_driver(compile);
    push_word(&mut command, "/nologo".to_owned());
    // GCC and Clang interpret source files as UTF-8 by default, while
    // `cl` falls back to the machine's active code page unless told
    // otherwise.  Pinning `/utf-8` makes the dialects agree on what a
    // source file means, and lets UTF-8-requiring headers (e.g.
    // {fmt}'s `static_assert` on the literal encoding) compile out of
    // the box.  Every `cl` new enough to pass Cabin's `/std:`
    // validation (19.10+) understands the flag, as does `clang-cl`.
    push_word(&mut command, "/utf-8".to_owned());
    // Without `/bigobj`, `cl` fails a translation unit that needs
    // more than 65,279 sections (C1128), which template-heavy headers
    // reach.  `clang-cl` accepts the flag and ignores it: LLVM picks
    // the object format from the section count.
    push_word(&mut command, "/bigobj".to_owned());
    push_all(&mut command, args.provider_flags.clone());
    match compile.standard.msvc_spelling() {
        Some(standard) => push_word(&mut command, standard.to_owned()),
        None => unreachable!("the standard has a `/std:` flag"),
    }
    match compile.standard.language() {
        SourceLanguage::Cxx => push_word(&mut command, "/EHsc".to_owned()),
        SourceLanguage::C => {}
    }
    // Without it `cl` defines `__cplusplus` as `199711L` whatever
    // `/std:` selects, so a header that tests it takes its C++98
    // branch on `cl` alone.
    match compile.standard.language() {
        SourceLanguage::Cxx => if args.zc_cplusplus {
            push_word(&mut command, "/Zc:__cplusplus".to_owned());
        },
        SourceLanguage::C => {}
    }
    push_word(&mut command, msvc_opt_flag(args.opt_level));
    if args.debug_info {
        push_word(&mut command, "/Z7".to_owned());
    }
    if args.define_ndebug {
        push_word(&mut command, "/DNDEBUG".to_owned());
    }
    if args.dynamic_runtime {
        push_word(&mut command, "/MD".to_owned());
    }
    command
}

/// How an MSVC compile has its includes reported.
fn msvc_compile_deps(compile: &CompileAction) -> (command: Vec<String>)
    ensures
        words(command@) =~= msvc_compile_dep_words(*compile),
{
    // `/showIncludes` drives Ninja's `deps = msvc`.  Emitted whenever
    // the planner asked for dependency tracking, matching the GNU
    // dialect's `-MD -MF` condition, unless `clang-cl` writes the
    // depfile itself, with the GNU dialect's `-MT` for a check.
    let mut command = Vec::new();
    if let Some(depfile) = &compile.depfile {
        if compile.clang_depfile {
            push_word(&mut command, "/clang:-MD".to_owned());
            push_word(&mut command, prefixed("/clang:-MF", path_string(depfile).as_str()));
            match &compile.mode {
                CompileMode::SyntaxOnly { stamp } =>
                    push_word(&mut command, prefixed("/clang:-MT", path_str(stamp))),
                CompileMode::Scan { report, .. } =>
                    push_word(&mut command, prefixed("/clang:-MQ", path_str(report))),
                _ => {}
            }
        } else {
            push_word(&mut command, "/showIncludes".to_owned());
        }
    }
    command
}

/// Defines, includes, system includes, instruction sets and
/// floating-point contraction of an MSVC compile.
fn msvc_compile_includes(compile: &CompileAction) -> (command: Vec<String>)
    ensures
        words(command@) =~= msvc_compile_include_words(*compile),
{
    let args = &compile.arguments;
    let mut command = Vec::new();
    push_all(&mut command, wrap_each(&args.defines, "/D", ""));
    push_grouped(&mut command, "/I", &path_words(&args.include_dirs));
    // `/external:I` marks the directory as external; `/external:W0`
    // (emitted once, ahead of the block) silences warnings inside
    // those headers, matching the GNU dialect's `-isystem`
    // semantics.  The planner only populates the system bucket when
    // the detected `cl` / `clang-cl` understands `/external:`.
    if !args.system_include_dirs.is_empty() {
        push_word(&mut command, "/external:W0".to_owned());
    }
    push_grouped(&mut command, "/external:I", &path_words(&args.system_include_dirs));
    if compile.clang_cl {
        push_all(&mut command, isa_flags(&args.instruction_sets));
    } else {
        push_all(&mut command, msvc_arch_flags(&args.instruction_sets));
    }
    // `/fp:` has no switch for it, so `clang-cl` takes Clang's; `cl.exe`
    // from 19.30 contracts nothing by default.
    if compile.clang_cl && matches!(args.fp_contract, Some(FpContract::Off)) {
        push_word(&mut command, "/clang:-ffp-contract=off".to_owned());
    }
    command
}

/// The source and what the mode does with it, at the end of an MSVC compile.
fn msvc_compile_mode(compile: &CompileAction) -> (command: Vec<String>)
    ensures
        words(command@) =~= msvc_compile_mode_words(*compile),
{
    let source = prefixed(
        msvc_source_flag(compile.standard.language()).as_str(),
        path_string(&compile.source).as_str(),
    );
    let mut command = Vec::new();
    match &compile.mode {
        CompileMode::Scan { report, .. } if !compile.clang_cl => {
            push_word(&mut command, "/TP".to_owned());
            push_word(&mut command, path_string(&compile.source));
            push_word(&mut command, prefixed("/Fo", path_str(&compile.object)));
            push_word(&mut command, "/scanDependencies".to_owned());
            push_word(&mut command, path_string(report));
        }
        CompileMode::Object | CompileMode::Precompile(_) | CompileMode::Scan { .. } => {
            // clang-tidy drops `-c` from the compile database. It keeps
            // `/c`, which `/WX` makes an error because nothing uses it.
            push_word(&mut command, "-c".to_owned());
            if matches!(&compile.modules, Some(m) if m.interface.is_some()) {
                let language = if compile.clang_cl { "-xc++-module" } else { "/TP" };
                push_word(&mut command, language.to_owned());
                push_word(&mut command, path_string(&compile.source));
            } else {
                push_word(&mut command, source);
            }
            push_word(&mut command, prefixed("/Fo", path_string(&compile.object).as_str()));
        }
        CompileMode::HeaderUnit { system, .. } if compile.clang_cl => {
            push_all(&mut command, header_unit_kind(*system));
            push_word(&mut command, path_string(&compile.source));
            push_word(&mut command, prefixed("/clang:-o", path_str(&compile.object)));
        }
        CompileMode::HeaderUnit { linked, .. } => {
            push_word(&mut command, "/exportHeader".to_owned());
            push_word(&mut command, path_string(&compile.source));
            push_word(&mut command, "/ifcOutput".to_owned());
            push_word(&mut command, path_string(&compile.object));
            push_word(&mut command, "/c".to_owned());
            if let Some(object) = linked {
                push_word(&mut command, prefixed("/Fo", path_str(object)));
            }
        }
        CompileMode::SyntaxOnly { .. } => {
            push_word(&mut command, source);
            push_word(&mut command, "/Zs".to_owned());
        }
    }
    command
}

/// MSVC `cl.exe` compile argv: the GNU layout with `cl` spellings,
/// plus `/nologo`, `/utf-8`, `/bigobj`, and `/EHsc` and
/// [`crate::CompileArguments::zc_cplusplus`] (C++ only).  `/Z7` embeds
/// debug info in each object, so parallel compiles never contend on a
/// shared PDB. clang-cl needs `-xc++-module` to also write a PCM for
/// interface sources such as .ixx.
fn compile_argv_msvc(compile: &CompileAction) -> (command: Vec<String>)
    requires
        compile_lowerable(Dialect::Msvc, *compile),
    ensures
        words(command@) =~= msvc_compile_words(*compile),
{
    let mut command = msvc_compile_head(compile);
    push_all(&mut command, msvc_compile_deps(compile));
    push_all(&mut command, msvc_compile_includes(compile));
    push_all(&mut command, pch_option_flags(Dialect::Msvc, compile));
    if let CompileMode::Precompile(pch) = &compile.mode {
        push_word(&mut command, prefixed("/Yc", path_string(&pch.header).as_str()));
        push_word(&mut command, prefixed("/FI", path_string(&pch.header).as_str()));
        push_word(&mut command, prefixed("/Fp", path_string(&pch.artifact).as_str()));
    }
    push_all(&mut command, compile.arguments.extra_flags.clone());
    if compile.clang_cl {
        push_all(
            &mut command,
            wrap_each(&path_words(&compile.header_units), "-fmodule-file=", ""),
        );
    }
    push_all(&mut command, msvc_compile_mode(compile));
    command
}

/// Why `compile` has no command line in `dialect`, if it has none.
fn compile_refusal(dialect: Dialect, compile: &CompileAction) -> (refusal: Option<Unlowerable>)
    ensures
        match refusal {
            Some(reason) => refuses(reason, dialect, *compile),
            None => compile_lowerable(dialect, *compile),
        },
{
    if let Some(PchUse::Binary(pch)) = &compile.pch {
        match pch.format {
            PchFormat::Gcc => if pch.stub.is_none() {
                return Some(Unlowerable::GccPchWithoutStub);
            },
            PchFormat::Clang | PchFormat::Msvc => {},
        }
    }
    if matches!(dialect, Dialect::GnuLike)
        && matches!(&compile.modules, Some(m) if
            matches!(m.format, ModuleFormat::ClangCl | ModuleFormat::Msvc)) {
        return Some(Unlowerable::ModuleDialect);
    }
    if (matches!(compile.mode, CompileMode::HeaderUnit { .. })
            || !compile.header_units.is_empty() || compile.header_map.is_some()
            || compile.arguments.enable_cxx_modules)
        && (!matches!(compile.standard, LanguageStandard::Cxx(level) if level >= CxxStandard::Cxx20)
            || match dialect {
                Dialect::GnuLike => matches!(&compile.modules, Some(m) if if compile.header_map.is_some() {
                    !matches!(m.format, ModuleFormat::Gcc)
                } else {
                    !matches!(m.format, ModuleFormat::Clang)
                }) || matches!(compile.mode, CompileMode::HeaderUnit { linked: Some(_), .. }),
                Dialect::Msvc => compile.arguments.enable_cxx_modules || if compile.clang_cl {
                    compile.header_map.is_some()
                        || matches!(compile.mode, CompileMode::HeaderUnit { linked: Some(_), .. })
                        || (matches!(compile.mode, CompileMode::HeaderUnit { system: true, .. })
                            && (!compile.clang_depfile || compile.depfile.is_none()))
                } else {
                    (!compile.header_units.is_empty() && compile.header_map.is_none())
                        || matches!(compile.mode, CompileMode::HeaderUnit { system: true, .. }
                            | CompileMode::HeaderUnit { linked: None, .. })
                },
            }
            || (matches!(compile.mode, CompileMode::HeaderUnit { .. })
                && (compile.modules.is_some() || compile.pch.is_some()))
            || matches!(compile.mode, CompileMode::Precompile(_))) {
        return Some(Unlowerable::ModuleDialect);
    }
    if matches!(dialect, Dialect::Msvc) {
        if let Some(m) = &compile.modules {
            let supported = if compile.clang_cl {
                matches!(m.format, ModuleFormat::ClangCl)
            } else {
                matches!(m.format, ModuleFormat::Msvc) && !compile.clang_depfile
            };
            if !supported || !matches!(compile.standard,
                LanguageStandard::Cxx(level) if level >= CxxStandard::Cxx20) {
                return Some(Unlowerable::ModuleDialect);
            }
        }
        if matches!(&compile.mode, CompileMode::Scan { scanner, .. }
            if compile.modules.is_none() || scanner.is_some() != compile.clang_cl
                || (compile.clang_cl && (!compile.clang_depfile || compile.depfile.is_none()))) {
            return Some(Unlowerable::ModuleDialect);
        }
        if compile.standard.msvc_spelling().is_none() {
            return Some(Unlowerable::MsvcStandard);
        }
        if compile.gnu_extensions {
            return Some(Unlowerable::MsvcGnuExtensions);
        }
    }
    None
}

/// Build the unwrapped compiler argv for a compile action in
/// `dialect` - the form recorded in `compile_commands.json` (no
/// compiler wrapper). [`lower()`] prepends the wrapper on top of
/// this for the run command.
///
/// # Errors
/// [`Unlowerable`] when `dialect` has no command line for `compile`.
pub fn compile_argv(dialect: Dialect, compile: &CompileAction) -> (argv: Result<
    Vec<String>,
    Unlowerable,
>)
    ensures
        match argv {
            Ok(argv) => compile_lowerable(dialect, *compile) && words(argv@)
                =~= compile_argv_words(dialect, *compile),
            Err(reason) => !compile_lowerable(dialect, *compile) && refuses(
                reason,
                dialect,
                *compile,
            ),
        },
{
    match compile_refusal(dialect, compile) {
        Some(reason) => Err(reason),
        None => Ok(lowerable_compile_argv(dialect, compile)),
    }
}

/// The argv of a compile that has one.
fn lowerable_compile_argv(dialect: Dialect, compile: &CompileAction) -> (argv: Vec<String>)
    requires
        compile_lowerable(dialect, *compile),
    ensures
        words(argv@) =~= compile_argv_words(dialect, *compile),
{
    match dialect {
        Dialect::GnuLike => compile_argv_gnu(compile),
        Dialect::Msvc => compile_argv_msvc(compile),
    }
}

fn compile_front(compile: &CompileAction) -> (command: Vec<String>)
    ensures words(command@) =~= compile_front_words(*compile),
{
    let mut command = Vec::new();
    match &compile.mode {
        // The scanner takes the compile's command line.
        CompileMode::Scan { scanner, .. } => {
            if let Some(scanner) = scanner {
                push_word(&mut command, path_string(scanner));
                push_word(&mut command, "-format=p1689".to_owned());
                push_word(&mut command, "--".to_owned());
            }
        }
        _ => {
            if let Some(wrapper) = &compile.compiler_wrapper {
                push_word(&mut command, path_string(wrapper));
            }
        }
    }
    command
}

/// The command a compile runs: its argv, handed to its scanner or
/// behind its compiler wrapper.
fn compile_command(dialect: Dialect, compile: &CompileAction) -> (command: Vec<String>)
    requires
        compile_lowerable(dialect, *compile),
    ensures
        words(command@) =~= compile_command_words(dialect, *compile),
{
    let mut command = compile_front(compile);
    push_all(&mut command, lowerable_compile_argv(dialect, compile));
    command
}

} // verus!

// ---------------------------------------------------------------
// Assemble / archive / link edges.
// ---------------------------------------------------------------

#[verus_spec(edge =>
    requires outputs@ == edge_outputs(BuildAction::Assemble(*assemble)),
    ensures lowers_with_description(dialect, BuildAction::Assemble(*assemble), edge),
)]
fn lower_assemble(
    dialect: Dialect,
    assemble: &AssembleAction,
    outputs: Vec<Utf8PathBuf>,
) -> LoweredAction {
    let command = match dialect {
        Dialect::GnuLike => lower_assemble_gnu(assemble),
        Dialect::Msvc => lower_assemble_msvc(assemble),
    };
    // `ml64` reports no included files; docs/targets.md notes that an
    // edited MASM `INCLUDE` file does not re-assemble.
    let depfile = match dialect.assemble_deps() {
        Some(_) => assemble.depfile.clone(),
        None => None,
    };
    let inputs = vec![assemble.source.clone()];
    proof! { assert(inputs@ =~= seq![assemble.source]); }
    LoweredAction {
        kind: LoweredActionKind::Assemble,
        inputs,
        outputs,
        implicit_inputs: Vec::new(),
        stdout: None,
        dyndep: None,
        depfile,
        command,
        description: assemble.description.clone(),
    }
}

#[verus_spec(edge =>
    requires outputs@ == edge_outputs(BuildAction::Archive(*archive)),
    ensures lowers_with_description(dialect, BuildAction::Archive(*archive), edge),
)]
fn lower_archive(
    dialect: Dialect,
    archive: &ArchiveAction,
    outputs: Vec<Utf8PathBuf>,
) -> LoweredAction {
    let command = match dialect {
        Dialect::GnuLike => lower_archive_gnu(archive),
        Dialect::Msvc => lower_archive_msvc(archive),
    };
    LoweredAction {
        kind: LoweredActionKind::ArchiveStaticLibrary,
        inputs: archive.inputs.clone(),
        outputs,
        implicit_inputs: Vec::new(),
        stdout: None,
        dyndep: None,
        depfile: None,
        command,
        description: archive.description.clone(),
    }
}

#[verus_spec(edge =>
    requires outputs@ == edge_outputs(BuildAction::Link(*link)),
    ensures lowers_with_description(dialect, BuildAction::Link(*link), edge),
)]
fn lower_link(dialect: Dialect, link: &LinkAction, outputs: Vec<Utf8PathBuf>) -> LoweredAction {
    let command = match dialect {
        Dialect::GnuLike => lower_link_gnu(link),
        Dialect::Msvc => lower_link_msvc(link),
    };
    let mut implicit_inputs = Vec::new();
    if let Some(stamp) = &link.rerun_stamp {
        implicit_inputs.push(stamp.clone());
    }
    let mut files = link.flag_files.clone();
    implicit_inputs.append(&mut files);
    proof! {
        assert(implicit_inputs@ =~= edge_implicit_inputs(BuildAction::Link(*link)));
    }
    LoweredAction {
        kind: LoweredActionKind::LinkExecutable,
        inputs: link.inputs.clone(),
        outputs,
        implicit_inputs,
        stdout: None,
        dyndep: None,
        depfile: None,
        command,
        description: link.description.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::{CompileArguments, PrecompiledHeader};

    /// The edge of an action that has one.
    fn lower(dialect: Dialect, action: &BuildAction) -> LoweredAction {
        super::lower(dialect, action).unwrap()
    }

    /// The argv of a compile that has one.
    fn compile_argv(dialect: Dialect, compile: &CompileAction) -> Vec<String> {
        super::compile_argv(dialect, compile).unwrap()
    }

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
            module_response: None,
            clang_cl: false,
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
                fp_contract: None,
                float_store: false,
                strict_aliasing: true,
                wrapv: false,
                objc_arc: false,
                pic: false,
                dynamic_runtime: false,
                zc_cplusplus: false,
                enable_cxx_modules: false,
                provider_flags: vec![],
                extra_flags: strs(&["-Wall"]),
            },
            modules: None,
            header_units: Vec::new(),
            header_map: None,
            pch: None,
            flag_files: Vec::new(),
            description: "CXX /abs/build/main.o".to_owned(),
        }
    }

    fn module_compile(format: ModuleFormat, importable: bool, mode: CompileMode) -> CompileAction {
        let mut compile = cxx_compile(mode);
        compile.source = Utf8PathBuf::from("/abs/src/greet.cppm");
        compile.modules = Some(Box::new(crate::ModuleCompile {
            format,
            interface: importable.then(|| Utf8PathBuf::from("/abs/build/main.o.pcm")),
            map: Utf8PathBuf::from("/abs/build/main.o.modmap"),
            dyndep: Utf8PathBuf::from("/abs/build/app+modules.dd"),
        }));
        compile
    }

    /// The tail of `command` from its first `from`.
    fn tail_from<'a>(command: &'a [String], from: &str) -> Vec<&'a str> {
        let start = command.iter().position(|arg| arg == from).unwrap();
        command[start..].iter().map(String::as_str).collect()
    }

    #[test]
    fn header_units_are_inputs_even_to_a_named_scan() {
        let mut scan = module_compile(
            ModuleFormat::Clang,
            true,
            CompileMode::Scan {
                report: "answer.ddi".into(),
                scanner: Some("clang-scan-deps".into()),
            },
        );
        scan.header_units = vec!["one.pcm".into(), "two files.pcm".into()];
        assert_eq!(
            super::compile_argv(Dialect::GnuLike, &scan),
            Err(Unlowerable::ModuleDialect)
        );
        scan.standard = LanguageStandard::Cxx(CxxStandard::Cxx20);
        let edge = lower(Dialect::GnuLike, &BuildAction::Compile(scan));
        assert_eq!(edge.implicit_inputs, ["one.pcm", "two files.pcm"]);
        assert!(
            edge.command
                .windows(2)
                .any(|words| words == ["-fmodule-file=one.pcm", "-fmodule-file=two files.pcm"])
        );
    }

    /// GCC reads one map: a named-module compile gets the rows in the
    /// collated one, and only its scan needs them before that exists.
    #[test]
    fn gcc_finds_header_units_in_one_map() {
        let scan = CompileMode::Scan {
            report: "main.o.ddi".into(),
            scanner: None,
        };
        let plain = cxx_compile(CompileMode::Object);
        let named = module_compile(ModuleFormat::Gcc, false, CompileMode::Object);
        let scanned = module_compile(ModuleFormat::Gcc, false, scan);
        for (mut compile, mapper, written) in [
            (plain, r"-fmodule-mapper=obj\main.o.headers", true),
            (named, "-fmodule-mapper=/abs/build/main.o.modmap", true),
            (
                scanned,
                if cfg!(windows) {
                    "-fmodule-mapper=|@g++-mapper-server -f - obj/main.o.headers"
                } else {
                    r"-fmodule-mapper=|@g++-mapper-server -f - obj\main.o.headers"
                },
                false,
            ),
        ] {
            compile.standard = LanguageStandard::Cxx(CxxStandard::Cxx20);
            compile.header_units = vec!["a.gcm".into()];
            compile.header_map = Some(Box::new(crate::HeaderMap {
                file: r"obj\main.o.headers".into(),
                rows: vec![("/abs/a.hpp".into(), "a.gcm".into())],
            }));
            let action = BuildAction::Compile(compile);
            let edge = lower(Dialect::GnuLike, &action);
            let maps = |arg: &&String| arg.starts_with("-fmodule-mapper=");
            assert_eq!(
                edge.command.iter().filter(maps).collect::<Vec<_>>(),
                [mapper]
            );
            assert!(
                edge.implicit_inputs
                    .ends_with(&[r"obj\main.o.headers".into(), "a.gcm".into()])
            );
            let files = action.products();
            assert_eq!(files.contains(&&r"obj\main.o.headers".into()), written);
        }
    }

    #[test]
    fn a_system_header_unit_uses_compiler_lookup_and_only_outputs_a_pcm() {
        let mut unit = cxx_compile(CompileMode::HeaderUnit {
            system: true,
            linked: None,
        });
        unit.standard = LanguageStandard::Cxx(CxxStandard::Cxx20);
        unit.source = "vector".into();
        unit.object = "vector.pcm".into();
        unit.depfile = Some("vector.pcm.d".into());
        unit.arguments.enable_cxx_modules = true;
        assert_eq!(
            super::compile_argv(Dialect::Msvc, &unit),
            Err(Unlowerable::ModuleDialect)
        );
        let edge = lower(Dialect::GnuLike, &BuildAction::Compile(unit));
        assert!(edge.inputs.is_empty());
        assert_eq!(edge.outputs, ["vector.pcm"]);
        assert_eq!(edge.depfile.as_deref(), Some(Utf8Path::new("vector.pcm.d")));
        assert_eq!(
            tail_from(&edge.command, "-fcxx-modules"),
            [
                "-fcxx-modules",
                "-x",
                "c++-system-header",
                "-fmodule-header=system",
                "vector",
                "-o",
                "vector.pcm",
            ]
        );
    }

    fn msvc_cxx20(mode: CompileMode) -> CompileAction {
        CompileAction {
            standard: LanguageStandard::Cxx(CxxStandard::Cxx20),
            depfile: None,
            ..msvc_cxx_compile(mode)
        }
    }

    #[test]
    fn cl_writes_an_object_beside_a_header_unit() {
        let unit = CompileAction {
            source: "C:/src/a b.hpp".into(),
            object: "C:/build/a b.hpp.ifc".into(),
            ..msvc_cxx20(CompileMode::HeaderUnit {
                system: false,
                linked: Some("C:/build/a b.hpp.ifc.obj".into()),
            })
        };
        let edge = lower(Dialect::Msvc, &BuildAction::Compile(unit.clone()));
        assert_eq!(edge.inputs, ["C:/src/a b.hpp"]);
        assert_eq!(
            edge.outputs,
            ["C:/build/a b.hpp.ifc", "C:/build/a b.hpp.ifc.obj"]
        );
        assert_eq!(
            tail_from(&edge.command, "/exportHeader"),
            [
                "/exportHeader",
                "C:/src/a b.hpp",
                "/ifcOutput",
                "C:/build/a b.hpp.ifc",
                "/c",
                "/FoC:/build/a b.hpp.ifc.obj",
            ]
        );

        for refused in [
            CompileAction {
                clang_cl: true,
                ..unit.clone()
            },
            CompileAction {
                mode: CompileMode::HeaderUnit {
                    system: false,
                    linked: None,
                },
                ..unit.clone()
            },
            CompileAction {
                mode: CompileMode::HeaderUnit {
                    system: true,
                    linked: Some("a.obj".into()),
                },
                ..unit
            },
        ] {
            assert_eq!(
                super::compile_argv(Dialect::Msvc, &refused),
                Err(Unlowerable::ModuleDialect)
            );
        }
    }

    #[test]
    fn clang_cl_names_header_units_itself() {
        let unit = |system, source: &str| CompileAction {
            clang_cl: true,
            clang_depfile: true,
            depfile: Some("C:/build/a.pcm.d".into()),
            source: source.into(),
            object: "C:/build/a.pcm".into(),
            header_units: vec!["C:/build/b.pcm".into()],
            ..msvc_cxx20(CompileMode::HeaderUnit {
                system,
                linked: None,
            })
        };
        let edge = lower(
            Dialect::Msvc,
            &BuildAction::Compile(unit(false, "C:/src/a.hpp")),
        );
        assert_eq!(edge.inputs, ["C:/src/a.hpp"]);
        assert_eq!(edge.outputs, ["C:/build/a.pcm"]);
        assert_eq!(edge.implicit_inputs, ["C:/build/b.pcm"]);
        assert_eq!(edge.depfile.as_deref(), Some("C:/build/a.pcm.d".into()));
        assert_eq!(
            tail_from(&edge.command, "-fmodule-file=C:/build/b.pcm"),
            [
                "-fmodule-file=C:/build/b.pcm",
                "-x",
                "c++-header",
                "-fmodule-header",
                "C:/src/a.hpp",
                "/clang:-oC:/build/a.pcm",
            ]
        );
        let untracked = CompileAction {
            clang_depfile: false,
            ..unit(true, "vector")
        };
        assert_eq!(
            super::compile_argv(Dialect::Msvc, &untracked),
            Err(Unlowerable::ModuleDialect)
        );
        let edge = lower(Dialect::Msvc, &BuildAction::Compile(unit(true, "vector")));
        assert!(edge.inputs.is_empty());
        assert_eq!(
            tail_from(&edge.command, "-x"),
            [
                "-x",
                "c++-system-header",
                "-fmodule-header=system",
                "vector",
                "/clang:-oC:/build/a.pcm",
            ]
        );
    }

    #[test]
    fn cl_reads_header_units_through_a_response_file() {
        let map = |rows: &[(&str, &str)]| {
            Some(Box::new(crate::HeaderMap {
                file: "C:/build/main.obj.headers".into(),
                rows: rows
                    .iter()
                    .map(|&(header, unit)| (header.into(), unit.into()))
                    .collect(),
            }))
        };
        let mut named = msvc_cxx20(CompileMode::Object);
        named.modules = Some(Box::new(crate::ModuleCompile {
            format: ModuleFormat::Msvc,
            interface: None,
            map: "C:/build/main.obj.modmap".into(),
            dyndep: "C:/build/app+modules.dd".into(),
        }));
        let scan = CompileAction {
            mode: CompileMode::Scan {
                report: "C:/build/main.obj.ddi".into(),
                scanner: None,
            },
            ..named.clone()
        };
        let headers = "@C:/build/main.obj.headers";
        let modules = "@C:/build/main.obj.modmap";
        for (mut compile, files) in [
            (msvc_cxx20(CompileMode::Object), &[headers][..]),
            (named, &[modules, headers]),
            (scan, &[headers]),
        ] {
            compile.header_units = vec!["C:/build/a b.hpp.ifc".into()];
            assert_eq!(
                super::compile_argv(Dialect::Msvc, &compile),
                Err(Unlowerable::ModuleDialect)
            );
            compile.header_map = map(&[("C:/src/a b.hpp", "C:/build/a b.hpp.ifc")]);
            let action = BuildAction::Compile(compile);
            let edge = lower(Dialect::Msvc, &action);
            assert_eq!(edge.command[1..=files.len()], *files);
            assert!(!edge.command[files.len() + 1].starts_with('@'));
            assert_eq!(
                super::response_file_prefix(Dialect::Msvc, &action, true),
                edge.command[..=files.len()]
            );
            assert!(edge.implicit_inputs.ends_with(&[
                "C:/build/main.obj.headers".into(),
                "C:/build/a b.hpp.ifc".into()
            ]));
        }
        assert_eq!(
            map(&[("C:/src/a b.hpp", "C:/a.ifc"), ("C:/b.hpp", "C:/b.ifc")])
                .unwrap()
                .text(Dialect::Msvc),
            "\u{feff}/headerUnit \"C:/src/a b.hpp=C:/a.ifc\"\n/headerUnit C:/b.hpp=C:/b.ifc\n"
        );
    }

    /// A compile in a build of C++ modules reads the map its target's
    /// collation writes, which Ninja must have before it and whose
    /// change reruns it, and learns from the dyndep file which
    /// compiled interfaces it reads and writes.
    #[test]
    fn a_module_compile_reads_its_map_with_each_compilers_flags() {
        let clang = BuildAction::Compile(module_compile(
            ModuleFormat::Clang,
            true,
            CompileMode::Object,
        ));
        let lowered = lower(Dialect::GnuLike, &clang);
        assert_eq!(
            tail_from(&lowered.command, "-Wall"),
            [
                "-Wall",
                "-x",
                "c++-module",
                "@/abs/build/main.o.modmap",
                "-c",
                "/abs/src/greet.cppm",
                "-o",
                "/abs/build/main.o"
            ]
        );
        assert_eq!(lowered.implicit_inputs, ["/abs/build/main.o.modmap"]);
        assert_eq!(
            lowered.dyndep.as_deref(),
            Some(Utf8Path::new("/abs/build/app+modules.dd"))
        );
        assert_eq!(lowered.stdout, None);

        // A source no other imports is an ordinary C++ source to Clang.
        let importer = module_compile(ModuleFormat::Clang, false, CompileMode::Object);
        let command = compile_argv(Dialect::GnuLike, &importer);
        assert!(!command.contains(&"c++-module".to_owned()), "{command:?}");

        let gcc = module_compile(ModuleFormat::Gcc, true, CompileMode::Object);
        assert_eq!(
            tail_from(&compile_argv(Dialect::GnuLike, &gcc), "-Wall"),
            [
                "-Wall",
                "-fmodules-ts",
                "-x",
                "c++",
                "-fmodule-mapper=/abs/build/main.o.modmap",
                "-Mno-modules",
                "-c",
                "/abs/src/greet.cppm",
                "-o",
                "/abs/build/main.o"
            ]
        );
    }

    /// A scan is the compile's own command line, so that it finds what
    /// the compile will, handed to the compiler's scanner; it reads no
    /// module map, which does not exist yet, and never goes through a
    /// compiler wrapper.
    #[test]
    fn a_scan_hands_the_compile_to_each_compilers_scanner() {
        let report = Utf8PathBuf::from("/abs/build/main.o.ddi");
        let scan = |format, scanner: Option<&str>| {
            let mut compile = module_compile(
                format,
                true,
                CompileMode::Scan {
                    report: report.clone(),
                    scanner: scanner.map(Utf8PathBuf::from),
                },
            );
            compile.depfile = Some(Utf8PathBuf::from("/abs/build/main.o.ddi.d"));
            compile.compiler_wrapper = Some(Utf8PathBuf::from("/usr/bin/ccache"));
            lower(Dialect::GnuLike, &BuildAction::Compile(compile))
        };

        let clang = scan(ModuleFormat::Clang, Some("/usr/bin/clang-scan-deps"));
        assert_eq!(clang.kind, LoweredActionKind::ScanCpp);
        assert_eq!(clang.outputs, std::slice::from_ref(&report));
        assert_eq!(clang.stdout.as_ref(), Some(&report));
        assert_eq!(clang.dyndep, None);
        assert!(clang.implicit_inputs.is_empty());
        assert_eq!(
            clang.command[..4],
            [
                "/usr/bin/clang-scan-deps",
                "-format=p1689",
                "--",
                "/usr/bin/g++"
            ]
        );
        let depfile = [
            "-MD",
            "-MF",
            "/abs/build/main.o.ddi.d",
            "-MT",
            "/abs/build/main.o.ddi",
        ];
        assert_eq!(tail_from(&clang.command, "-MD")[..5], depfile);
        assert_eq!(
            tail_from(&clang.command, "-Wall"),
            [
                "-Wall",
                "-x",
                "c++-module",
                "-c",
                "/abs/src/greet.cppm",
                "-o",
                "/abs/build/main.o"
            ]
        );

        let gcc = scan(ModuleFormat::Gcc, None);
        assert_eq!(gcc.stdout, None);
        assert_eq!(gcc.command[0], "/usr/bin/g++");
        assert_eq!(tail_from(&gcc.command, "-MD")[..5], depfile);
        assert_eq!(
            tail_from(&gcc.command, "-Wall"),
            [
                "-Wall",
                "-fmodules-ts",
                "-x",
                "c++",
                "-E",
                "/abs/src/greet.cppm",
                "-fdeps-file=/abs/build/main.o.ddi",
                "-fdeps-target=/abs/build/main.o",
                "-fdeps-format=p1689r5",
                "-o",
                if cfg!(windows) { "NUL" } else { "/dev/null" }
            ]
        );
    }

    /// A module map names the interface a compile writes and those it
    /// reads in the form its compiler reads: quoted arguments for
    /// Clang, and a line per module for GCC.
    #[test]
    fn a_module_map_is_spelled_for_its_compiler() {
        let own = "/b d/greet.pcm";
        let part = r#"/b/a"\part.pcm"#;
        let declares = Some(("greet", own));
        let imports = [("greet:part", part)];
        assert_eq!(
            ModuleFormat::Clang.map(declares, false, &imports),
            "\"-fmodule-output=/b d/greet.pcm\"\n\"-fmodule-file=greet:part=/b/a\\\"\\\\part.pcm\"\n"
        );
        assert_eq!(
            ModuleFormat::Gcc.map(declares, false, &imports),
            "greet /b d/greet.pcm\ngreet:part /b/a\"\\part.pcm\n"
        );
        assert_eq!(ModuleFormat::Clang.map(None, false, &[]), "");
        let map = ModuleFormat::ClangCl.map(
            Some(("greet", r"C:\my build\greet.pcm")),
            false,
            &[("greet:part", r"C:\my build\part.pcm")],
        );
        assert_eq!(
            map,
            r#""-fmodule-output=C:\my build\greet.pcm"
"-fmodule-file=greet:part=C:\my build\part.pcm"
"#
        );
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

    /// GCC, Clang and `clang-cl` take each instruction set; the GNU
    /// dialect ignores [`CompileAction::clang_cl`].
    #[test]
    fn instruction_sets_lower_to_feature_flags() {
        let mut compile = cxx_compile(CompileMode::Object);
        compile.arguments.instruction_sets = vec![
            cabin_core::InstructionSet::Sse41,
            cabin_core::InstructionSet::Avx2,
        ];
        for (dialect, clang_cl) in [
            (Dialect::GnuLike, false),
            (Dialect::GnuLike, true),
            (Dialect::Msvc, true),
        ] {
            compile.clang_cl = clang_cl;
            let argv = compile_argv(dialect, &compile);
            let at = argv.iter().position(|arg| arg == "-msse4.1").unwrap();
            assert_eq!(argv[at + 1..at + 3], ["-mavx2", "-Wall"], "{dialect:?}");
            assert!(!argv.iter().any(|arg| arg.starts_with("/arch:")));
        }
    }

    /// `cl` takes one `/arch:` for the highest of AVX-512, AVX2 and AVX,
    /// where the other compilers take `-m<name>`, and nothing for SSE alone.
    #[test]
    fn cl_lowers_the_highest_avx_to_one_arch_flag() {
        use cabin_core::InstructionSet::{
            Avx, Avx2, Avx512bw, Avx512cd, Avx512dq, Avx512f, Avx512vl, F16c, Fma, Sse2, Sse41,
            Sse42,
        };
        for (sets, arch) in [
            (vec![Avx2], Some("/arch:AVX2")),
            (vec![Avx], Some("/arch:AVX")),
            (vec![Avx, Avx2], Some("/arch:AVX2")),
            (vec![Avx2, Avx], Some("/arch:AVX2")),
            (vec![Sse41, Avx], Some("/arch:AVX")),
            (vec![F16c], Some("/arch:AVX")),
            (vec![Fma, Sse42], Some("/arch:AVX")),
            (vec![Fma, Avx2, F16c], Some("/arch:AVX2")),
            (vec![Avx512f], Some("/arch:AVX512")),
            (vec![Avx2, Avx512bw, Avx], Some("/arch:AVX512")),
            (vec![Avx512cd], Some("/arch:AVX512")),
            (vec![Avx512dq], Some("/arch:AVX512")),
            (vec![Avx512vl], Some("/arch:AVX512")),
            (vec![Sse42], None),
            (vec![Sse2, Sse41, Sse42], None),
            (vec![], None),
        ] {
            for mode in [
                CompileMode::Object,
                CompileMode::SyntaxOnly {
                    stamp: Utf8PathBuf::from("C:/build/main.obj.check"),
                },
            ] {
                let mut compile = msvc_cxx_compile(mode);
                compile.arguments.instruction_sets = sets.clone();
                let argv = compile_argv(Dialect::Msvc, &compile);
                let isa: Vec<_> = argv
                    .iter()
                    .filter(|arg| arg.starts_with("/arch:") || arg.starts_with("-m"))
                    .collect();
                assert_eq!(isa, arch.as_slice(), "{sets:?}");
                // Where the GNU dialect's `-m<name>` words go: after the
                // include block, before the user's flags.
                if let Some(arch) = arch {
                    let at = argv.iter().position(|arg| arg == arch).unwrap();
                    assert_eq!(argv[at - 1..at + 2], ["C:/dep/include", arch, "/W4"]);
                }
            }
        }
    }

    #[test]
    fn fp_contract_off_lowers_after_the_instruction_sets() {
        let mut compile = cxx_compile(CompileMode::Object);
        compile.arguments.instruction_sets = vec![cabin_core::InstructionSet::Avx2];
        // `cl.exe` gets no flag.
        compile.arguments.fp_contract = Some(FpContract::Off);
        let argv = compile_argv(Dialect::Msvc, &compile);
        let at = argv.iter().position(|arg| arg == "/arch:AVX2").unwrap();
        assert_eq!(argv[at + 1], "-Wall", "{argv:?}");
        compile.clang_cl = true;
        for (dialect, flag) in [
            (Dialect::GnuLike, "-ffp-contract=off"),
            (Dialect::Msvc, "/clang:-ffp-contract=off"),
        ] {
            compile.arguments.fp_contract = None;
            let argv = compile_argv(dialect, &compile);
            assert!(
                !argv.iter().any(|arg| arg.contains("fp-contract")),
                "{argv:?}"
            );
            compile.arguments.fp_contract = Some(FpContract::Off);
            let argv = compile_argv(dialect, &compile);
            let at = argv.iter().position(|arg| arg == "-mavx2").unwrap();
            // Before the escape-hatch flags.
            assert_eq!(argv[at + 1..at + 3], [flag, "-Wall"], "{dialect:?}");
        }
    }

    /// `-ffloat-store`, `-fno-strict-aliasing`, `-fwrapv` and
    /// `-fobjc-arc` follow `-ffp-contract=off`, ahead of the user's flags,
    /// in a build and a check alike; the MSVC dialect spells none of them.
    #[test]
    fn typed_settings_lower_after_fp_contract() {
        for mode in [
            CompileMode::Object,
            CompileMode::SyntaxOnly {
                stamp: Utf8PathBuf::from("/abs/build/main.o.check"),
            },
        ] {
            let mut compile = cxx_compile(mode);
            compile.arguments.instruction_sets = vec![cabin_core::InstructionSet::Avx2];
            compile.arguments.float_store = true;
            let argv = compile_argv(Dialect::GnuLike, &compile);
            let at = argv.iter().position(|arg| arg == "-mavx2").unwrap();
            assert_eq!(argv[at + 1..at + 3], ["-ffloat-store", "-Wall"]);
            compile.arguments.fp_contract = Some(FpContract::Off);
            let argv = compile_argv(Dialect::GnuLike, &compile);
            assert_eq!(
                argv[at + 1..at + 4],
                ["-ffp-contract=off", "-ffloat-store", "-Wall"]
            );
            compile.arguments.strict_aliasing = false;
            compile.arguments.wrapv = true;
            compile.arguments.objc_arc = true;
            let argv = compile_argv(Dialect::GnuLike, &compile);
            assert_eq!(
                argv[at + 2..at + 7],
                [
                    "-ffloat-store",
                    "-fno-strict-aliasing",
                    "-fwrapv",
                    "-fobjc-arc",
                    "-Wall"
                ]
            );
            compile.clang_cl = true;
            let argv = compile_argv(Dialect::Msvc, &compile);
            assert!(
                !argv
                    .iter()
                    .any(|arg| ["float-store", "aliasing", "wrapv", "objc-arc"]
                        .iter()
                        .any(|word| arg.contains(word))),
                "{argv:?}"
            );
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
        let mut c = compile.clone();
        c.standard = LanguageStandard::C(CStandard::C11);
        c.source.set_extension("c");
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
            clang_cl: false,
            target,
            sysroot: sysroot.clone(),
            output: Utf8PathBuf::from("/abs/build/app"),
            produces: LinkOutput::Executable,
            rpath: Vec::new(),
            rpath_link: Vec::new(),
            inputs: vec![],
            arguments: vec![],
            link_libs: vec![],
            frameworks: vec![],
            weak_frameworks: vec![],
            rerun_stamp: None,
            flag_files: Vec::new(),
            description: String::new(),
        });
        for action in [
            BuildAction::Compile(c),
            BuildAction::Compile(compile),
            assemble,
            link,
        ] {
            let command = lower(Dialect::GnuLike, &action).command;
            assert_eq!(command[1], "--target=x86_64-apple-macos13", "{command:?}");
            assert_eq!(command[2..2 + spelled.len()], *spelled, "{command:?}");
        }
    }

    /// A shared library's link says what its platform records in the
    /// file and what dependents link; any link records its run path.
    #[test]
    #[allow(clippy::too_many_lines)] // one command line per format
    fn shared_library_links_lower_per_format() {
        let link = |output: &str, produces: LinkOutput, rpath: &[&str]| {
            BuildAction::Link(LinkAction {
                linker: Utf8PathBuf::from("cc"),
                clang_cl: false,
                target: None,
                sysroot: None,
                output: Utf8PathBuf::from(output),
                produces,
                rpath: rpath.iter().map(Utf8PathBuf::from).collect(),
                rpath_link: Vec::new(),
                inputs: vec![Utf8PathBuf::from("/b/a.o")],
                arguments: vec![],
                link_libs: vec![],
                frameworks: vec![],
                weak_frameworks: vec![],
                rerun_stamp: None,
                flag_files: Vec::new(),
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
        let bundle = link("/b/foo.so", shared(SharedLibraryFormat::MachOBundle), &[]);
        assert_eq!(
            lower(Dialect::GnuLike, &bundle).command,
            strs(&[
                "cc",
                "-bundle",
                "-undefined",
                "dynamic_lookup",
                "/b/a.o",
                "-o",
                "/b/foo.so",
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
    }

    /// A program records its run path, and its link may look further.
    #[test]
    fn a_link_searches_more_than_the_run_path_it_records() {
        let program = BuildAction::Link(LinkAction {
            linker: Utf8PathBuf::from("cc"),
            clang_cl: false,
            target: None,
            sysroot: None,
            output: Utf8PathBuf::from("/b/app"),
            produces: LinkOutput::Executable,
            rpath: vec![Utf8PathBuf::from("/b/dep")],
            rpath_link: vec![Utf8PathBuf::from("/b/far")],
            inputs: vec![Utf8PathBuf::from("/b/a.o")],
            arguments: vec![],
            link_libs: vec![],
            frameworks: vec![],
            weak_frameworks: vec![],
            rerun_stamp: None,
            flag_files: Vec::new(),
            description: String::new(),
        });
        assert_eq!(
            lower(Dialect::GnuLike, &program).command.join(" "),
            "cc /b/a.o -Xlinker -rpath -Xlinker /b/dep -Xlinker -rpath-link -Xlinker /b/far -o /b/app"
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
    fn driver_flags_use_the_expected_compiler_spellings() {
        use cabin_core::InstructionSet as Isa;
        let c = LanguageStandard::C;
        let cxx = LanguageStandard::Cxx;
        for (standard, iso, gnu, msvc) in [
            (c(CStandard::C89), "c89", "gnu89", None),
            (c(CStandard::C99), "c99", "gnu99", None),
            (c(CStandard::C11), "c11", "gnu11", Some("c11")),
            (c(CStandard::C17), "c17", "gnu17", Some("c17")),
            (c(CStandard::C23), "c23", "gnu23", None),
            (cxx(CxxStandard::Cxx98), "c++98", "gnu++98", None),
            (cxx(CxxStandard::Cxx11), "c++11", "gnu++11", None),
            (cxx(CxxStandard::Cxx14), "c++14", "gnu++14", Some("c++14")),
            (cxx(CxxStandard::Cxx17), "c++17", "gnu++17", Some("c++17")),
            (cxx(CxxStandard::Cxx20), "c++20", "gnu++20", Some("c++20")),
            (cxx(CxxStandard::Cxx23), "c++23", "gnu++23", Some("c++23")),
            (cxx(CxxStandard::Cxx26), "c++26", "gnu++26", None),
        ] {
            let mut compile = cxx_compile(CompileMode::Object);
            compile.standard = standard;
            let argv = super::compile_argv(Dialect::Msvc, &compile);
            match msvc {
                Some(flag) => assert_eq!(argv.unwrap()[4], format!("/std:{flag}")),
                None => assert_eq!(argv, Err(Unlowerable::MsvcStandard)),
            }
            for (extensions, flag) in [(false, iso), (true, gnu)] {
                compile.gnu_extensions = extensions;
                let argv = super::compile_argv(Dialect::GnuLike, &compile).unwrap();
                assert_eq!(argv[1], format!("-std={flag}"));
            }
        }
        for (opt, flag) in [
            (OptLevel::O0, "-O0"),
            (OptLevel::O1, "-O1"),
            (OptLevel::O2, "-O2"),
            (OptLevel::O3, "-O3"),
            (OptLevel::S, "-Os"),
            (OptLevel::Z, "-Oz"),
        ] {
            for (standard, std_flag) in [
                (c(CStandard::C11), "-std=c11"),
                (cxx(CxxStandard::Cxx17), "-std=c++17"),
            ] {
                let mut compile = cxx_compile(CompileMode::Object);
                compile.standard = standard;
                compile.arguments.opt_level = opt;
                compile.arguments.provider_flags = strs(&["-pthread"]);
                let argv = compile_argv(Dialect::GnuLike, &compile);
                assert_eq!(argv[1..4], ["-pthread", std_flag, flag]);
            }
        }
        for (isa, flag) in [
            (Isa::Sse2, "-msse2"),
            (Isa::Sse3, "-msse3"),
            (Isa::Ssse3, "-mssse3"),
            (Isa::Sse41, "-msse4.1"),
            (Isa::Sse42, "-msse4.2"),
            (Isa::Avx, "-mavx"),
            (Isa::F16c, "-mf16c"),
            (Isa::Fma, "-mfma"),
            (Isa::Avx2, "-mavx2"),
            (Isa::Avx512f, "-mavx512f"),
            (Isa::Avx512cd, "-mavx512cd"),
            (Isa::Avx512bw, "-mavx512bw"),
            (Isa::Avx512dq, "-mavx512dq"),
            (Isa::Avx512vl, "-mavx512vl"),
        ] {
            assert_eq!(isa_flags(&[isa]), [flag]);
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
            clang_cl: false,
            target: None,
            sysroot: None,
            output: Utf8PathBuf::from("/abs/build/app"),
            produces: LinkOutput::Executable,
            rpath: Vec::new(),
            rpath_link: Vec::new(),
            inputs: vec![
                Utf8PathBuf::from("/abs/build/main.o"),
                Utf8PathBuf::from("/abs/build/libfoo.a"),
            ],
            arguments: strs(&["-Wl,--as-needed"]),
            link_libs: vec![],
            frameworks: vec![],
            weak_frameworks: vec![],
            rerun_stamp: None,
            flag_files: Vec::new(),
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
            module_response: None,
            clang_cl: false,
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
                fp_contract: None,
                float_store: false,
                strict_aliasing: true,
                wrapv: false,
                objc_arc: false,
                pic: false,
                dynamic_runtime: false,
                zc_cplusplus: true,
                enable_cxx_modules: false,
                provider_flags: vec![],
                extra_flags: strs(&["/W4"]),
            },
            modules: None,
            header_units: Vec::new(),
            header_map: None,
            pch: None,
            flag_files: Vec::new(),
            description: "CXX C:/build/main.obj".to_owned(),
        }
    }

    #[test]
    fn cl_scans_with_the_compile_flags_but_only_the_compile_reads_the_map() {
        let mut unit = msvc_cxx_compile(CompileMode::Object);
        unit.standard = LanguageStandard::Cxx(CxxStandard::Cxx20);
        unit.source = "C:/src/my lib.cppm".into();
        unit.modules = Some(Box::new(crate::ModuleCompile {
            format: ModuleFormat::Msvc,
            interface: Some("C:/build/main.obj.ifc".into()),
            map: "C:/build/main.obj.modmap".into(),
            dyndep: "C:/build/app+modules.dd".into(),
        }));
        let compile = BuildAction::Compile(unit.clone());
        let edge = lower(Dialect::Msvc, &compile);
        assert_eq!(
            super::response_file_prefix(Dialect::Msvc, &compile, true),
            edge.command[..2]
        );
        assert!(super::response_file_prefix(Dialect::Msvc, &compile, false).is_empty());
        assert_eq!(edge.command[1], "@C:/build/main.obj.modmap");
        assert_eq!(edge.implicit_inputs, ["C:/build/main.obj.modmap"]);
        assert_eq!(
            tail_from(&edge.command, "-c"),
            ["-c", "/TP", "C:/src/my lib.cppm", "/FoC:/build/main.obj"]
        );
        assert_eq!(
            compile.products_for(Dialect::Msvc, false)[1].as_str(),
            "C:/build/main.obj.ifc"
        );

        unit.mode = CompileMode::Scan {
            report: "C:/build/main.obj.ddi".into(),
            scanner: None,
        };
        let action = BuildAction::Compile(unit.clone());
        let scan = lower(Dialect::Msvc, &action);
        assert_eq!(
            super::response_file_prefix(Dialect::Msvc, &action, true),
            ["cl.exe"]
        );
        assert!(scan.command.contains(&"/showIncludes".to_owned()));
        assert_eq!(
            scan.command[1..scan.command.len() - 5],
            edge.command[2..edge.command.len() - 4]
        );
        assert_eq!(
            tail_from(&scan.command, "/TP"),
            [
                "/TP",
                "C:/src/my lib.cppm",
                "/FoC:/build/main.obj",
                "/scanDependencies",
                "C:/build/main.obj.ddi"
            ]
        );
        assert_eq!(scan.outputs, ["C:/build/main.obj.ddi"]);
        assert!(scan.depfile.is_none() && scan.stdout.is_none() && scan.implicit_inputs.is_empty());
        unit.standard = LanguageStandard::Cxx(CxxStandard::Cxx17);
        assert_eq!(
            super::compile_argv(Dialect::Msvc, &unit),
            Err(Unlowerable::ModuleDialect)
        );
        unit.standard = LanguageStandard::Cxx(CxxStandard::Cxx20);
        unit.clang_cl = true;
        assert_eq!(
            super::compile_argv(Dialect::Msvc, &unit),
            Err(Unlowerable::ModuleDialect)
        );
    }

    #[test]
    fn ordinary_windows_compiles_use_response_files_only_for_direct_cl() {
        let prefix = |c| super::response_file_prefix(Dialect::Msvc, &BuildAction::Compile(c), true);
        let mut c = msvc_cxx_compile(CompileMode::Object);
        c.standard = LanguageStandard::C(CStandard::C17);
        assert_eq!(prefix(c.clone()), ["cl.exe"]);
        c.compiler_wrapper = Some("sccache.exe".into());
        assert!(prefix(c).is_empty());

        let mut cpp = msvc_cxx_compile(CompileMode::Object);
        assert_eq!(prefix(cpp.clone()), ["cl.exe"]);
        cpp.clang_cl = true;
        cpp.compiler = "clang-cl.exe".into();
        assert!(prefix(cpp).is_empty());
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
                "/Zc:__cplusplus",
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
                "-c",
                "/TpC:/src/main.cc",
                "/FoC:/build/main.obj",
            ])
        );
    }

    fn precompiled(format: PchFormat, stub: Option<&str>, artifact: &str) -> PrecompiledHeader {
        PrecompiledHeader {
            format,
            header: Utf8PathBuf::from("/abs/src/pch.h"),
            artifact: Utf8PathBuf::from(artifact),
            stub: stub.map(Utf8PathBuf::from),
        }
    }

    #[test]
    fn gnu_precompiled_headers_lower_to_each_compilers_flags() {
        let gch = precompiled(
            PchFormat::Gcc,
            Some("/abs/build/pch.h"),
            "/abs/build/pch.h.gch",
        );
        let mut generate = cxx_compile(CompileMode::Precompile(Box::new(gch.clone())));
        generate.source = "/abs/build/pch-source.h".into();
        generate.object = gch.artifact.clone();
        let lowered = lower(Dialect::GnuLike, &BuildAction::Compile(generate));
        assert_eq!(lowered.outputs, vec![gch.artifact.clone()]);
        let tail = &lowered.command[lowered.command.len() - 11..];
        assert_eq!(
            tail,
            strs(&[
                "-isystem",
                "/abs/dep/include",
                "-Wall",
                "-include",
                "/abs/src/pch.h",
                "-x",
                "c++-header",
                "-c",
                "/abs/build/pch-source.h",
                "-o",
                "/abs/build/pch.h.gch"
            ])
        );
        assert!(
            lowered
                .command
                .windows(2)
                .any(|w| w == ["-MT", "/abs/build/pch.h.gch"])
        );

        let clang = precompiled(PchFormat::Clang, None, "/abs/build/pch.pch");
        let mut generate = cxx_compile(CompileMode::Precompile(Box::new(clang.clone())));
        generate.source = clang.header.clone();
        generate.object = clang.artifact.clone();
        let lowered = lower(Dialect::GnuLike, &BuildAction::Compile(generate));
        assert!(!lowered.command.contains(&"-c".to_owned()));

        let consumers = [
            (
                PchUse::Binary(Box::new(gch.clone())),
                strs(&[
                    "-Winvalid-pch",
                    "-fpch-preprocess",
                    "-include",
                    "/abs/build/pch.h",
                ]),
                vec![gch.artifact.clone()],
            ),
            (
                PchUse::Binary(Box::new(clang)),
                strs(&["-include-pch", "/abs/build/pch.pch"]),
                vec![Utf8PathBuf::from("/abs/build/pch.pch")],
            ),
            (
                PchUse::Text(gch.header.clone()),
                strs(&["-include", "/abs/src/pch.h"]),
                vec![],
            ),
        ];
        for (pch, flags, implicit_inputs) in consumers {
            let mut compile = cxx_compile(CompileMode::Object);
            compile.pch = Some(pch);
            let lowered = lower(Dialect::GnuLike, &BuildAction::Compile(compile));
            // Ahead of the user's flags, which may force an include of their own.
            let wall = lowered.command.iter().position(|a| a == "-Wall").unwrap();
            assert_eq!(lowered.command[wall - flags.len()..wall], flags[..]);
            assert_eq!(lowered.implicit_inputs, implicit_inputs);
        }
    }

    #[test]
    fn msvc_precompiled_headers_lower_to_create_and_use_flags() {
        let pch = precompiled(
            PchFormat::Msvc,
            Some("C:/build/pch.cpp"),
            "C:/build/pch.pch",
        );
        let mut generate = msvc_cxx_compile(CompileMode::Precompile(Box::new(pch.clone())));
        generate.source = Utf8PathBuf::from("C:/build/pch.cpp");
        generate.object = Utf8PathBuf::from("C:/build/pch.obj");
        let action = BuildAction::Compile(generate);
        assert_eq!(
            super::response_file_prefix(Dialect::Msvc, &action, true),
            ["cl.exe"]
        );
        let lowered = lower(Dialect::Msvc, &action);
        assert_eq!(
            lowered.outputs,
            vec![Utf8PathBuf::from("C:/build/pch.obj"), pch.artifact.clone()]
        );
        let tail = &lowered.command[lowered.command.len() - 7..];
        assert_eq!(
            tail,
            strs(&[
                "/Yc/abs/src/pch.h",
                "/FI/abs/src/pch.h",
                "/FpC:/build/pch.pch",
                "/W4",
                "-c",
                "/TpC:/build/pch.cpp",
                "/FoC:/build/pch.obj"
            ])
        );

        let mut consume = msvc_cxx_compile(CompileMode::Object);
        consume.pch = Some(PchUse::Binary(Box::new(pch.clone())));
        let lowered = lower(Dialect::Msvc, &BuildAction::Compile(consume));
        let tail = &lowered.command[lowered.command.len() - 7..];
        assert_eq!(
            tail,
            strs(&[
                "/Yu/abs/src/pch.h",
                "/FI/abs/src/pch.h",
                "/FpC:/build/pch.pch",
                "/W4",
                "-c",
                "/TpC:/src/main.cc",
                "/FoC:/build/main.obj",
            ]),
            "{:?}",
            lowered.command
        );
        assert_eq!(lowered.implicit_inputs, vec![pch.artifact.clone()]);

        let mut check = msvc_cxx_compile(CompileMode::Object);
        check.pch = Some(PchUse::Text(pch.header.clone()));
        let lowered = lower(Dialect::Msvc, &BuildAction::Compile(check));
        assert!(lowered.command.contains(&"/FI/abs/src/pch.h".to_owned()));
        assert!(
            !lowered
                .command
                .iter()
                .any(|a| a.starts_with("/Y") || a.starts_with("/Fp"))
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
        compile.arguments.zc_cplusplus = false;
        compile.clang_cl = true;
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
        clang_cl.clang_cl = true;
        clang_cl.arguments.zc_cplusplus = false;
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

    /// Every C++ compile of a `cl` that knows `/Zc:__cplusplus` takes it
    /// once: an object, a precompile, a precompiled header's user, and
    /// a check.  A C compile, a compile without the switch (`clang-cl`,
    /// an older `cl`) and the GNU dialect never take it.
    #[test]
    fn zc_cplusplus_is_on_every_cl_cxx_compile_once() {
        let count = |dialect, compile: &CompileAction| {
            compile_argv(dialect, compile)
                .iter()
                .filter(|a| *a == "/Zc:__cplusplus")
                .count()
        };
        let pch = precompiled(
            PchFormat::Msvc,
            Some("C:/build/pch.cpp"),
            "C:/build/pch.pch",
        );
        let mut consume = msvc_cxx_compile(CompileMode::Object);
        consume.pch = Some(PchUse::Binary(Box::new(pch.clone())));
        let check = msvc_cxx_compile(CompileMode::SyntaxOnly {
            stamp: Utf8PathBuf::from("C:/build/main.obj.check"),
        });
        for compile in [
            msvc_cxx_compile(CompileMode::Object),
            msvc_cxx_compile(CompileMode::Precompile(Box::new(pch))),
            consume,
            check,
        ] {
            assert_eq!(count(Dialect::Msvc, &compile), 1, "{compile:?}");
        }
        assert_eq!(
            count(Dialect::GnuLike, &msvc_cxx_compile(CompileMode::Object)),
            0
        );
        let mut c = msvc_cxx_compile(CompileMode::Object);
        c.standard = LanguageStandard::C(CStandard::C11);
        let mut without = msvc_cxx_compile(CompileMode::Object);
        without.arguments.zc_cplusplus = false;
        for compile in [c, without] {
            assert_eq!(count(Dialect::Msvc, &compile), 0, "{compile:?}");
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
            clang_cl: false,
            target: None,
            sysroot: None,
            output: Utf8PathBuf::from("C:/build/app.exe"),
            produces: LinkOutput::Executable,
            rpath: Vec::new(),
            rpath_link: Vec::new(),
            inputs: vec![
                Utf8PathBuf::from("C:/build/main.obj"),
                Utf8PathBuf::from("C:/build/foo.lib"),
            ],
            arguments: strs(&["/DEBUG"]),
            link_libs: vec![],
            frameworks: vec![],
            weak_frameworks: vec![],
            rerun_stamp: None,
            flag_files: Vec::new(),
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
            clang_cl: false,
            target: None,
            sysroot: None,
            output: Utf8PathBuf::from("C:/build/app.exe"),
            produces: LinkOutput::Executable,
            rpath: Vec::new(),
            rpath_link: Vec::new(),
            inputs: vec![Utf8PathBuf::from("C:/build/main.obj")],
            arguments: vec![],
            link_libs: vec![],
            frameworks: vec![],
            weak_frameworks: vec![],
            rerun_stamp: None,
            flag_files: Vec::new(),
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
            clang_cl: false,
            target: None,
            sysroot: None,
            output: Utf8PathBuf::from("/abs/build/app"),
            produces: LinkOutput::Executable,
            rpath: Vec::new(),
            rpath_link: Vec::new(),
            inputs: vec![
                Utf8PathBuf::from("/abs/build/main.o"),
                Utf8PathBuf::from("/abs/build/libsqlite3.a"),
            ],
            arguments: vec![],
            link_libs: strs(&["pthread", "m"]),
            frameworks: strs(&["CoreFoundation"]),
            weak_frameworks: strs(&["CoreHaptics"]),
            rerun_stamp: None,
            flag_files: Vec::new(),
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
                "-Xlinker",
                "-weak_framework",
                "-Xlinker",
                "CoreHaptics",
                "-o",
                "/abs/build/app",
            ])
        );
    }

    #[test]
    fn msvc_link_lowers_link_libs_as_dot_lib_inputs() {
        let action = BuildAction::Link(LinkAction {
            linker: Utf8PathBuf::from("cl.exe"),
            clang_cl: false,
            target: None,
            sysroot: None,
            output: Utf8PathBuf::from("C:/build/app.exe"),
            produces: LinkOutput::Executable,
            rpath: Vec::new(),
            rpath_link: Vec::new(),
            inputs: vec![Utf8PathBuf::from("C:/build/main.obj")],
            arguments: vec![],
            link_libs: strs(&["user32"]),
            frameworks: vec![],
            weak_frameworks: vec![],
            rerun_stamp: None,
            flag_files: Vec::new(),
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

    #[test]
    fn a_compile_the_dialect_cannot_spell_is_refused_with_its_reason() {
        let mut no_stub = cxx_compile(CompileMode::Object);
        no_stub.pch = Some(PchUse::Binary(Box::new(precompiled(
            PchFormat::Gcc,
            None,
            "/abs/build/pch.h.gch",
        ))));
        let scan = msvc_cxx_compile(CompileMode::Scan {
            report: Utf8PathBuf::from("C:/build/main.obj.ddi"),
            scanner: None,
        });
        let mut standard = msvc_cxx_compile(CompileMode::Object);
        standard.standard = LanguageStandard::Cxx(CxxStandard::Cxx11);
        let mut gnu = msvc_cxx_compile(CompileMode::Object);
        gnu.gnu_extensions = true;
        for (dialect, compile, reason) in [
            (Dialect::GnuLike, no_stub, Unlowerable::GccPchWithoutStub),
            (Dialect::Msvc, scan, Unlowerable::ModuleDialect),
            (Dialect::Msvc, standard, Unlowerable::MsvcStandard),
            (Dialect::Msvc, gnu, Unlowerable::MsvcGnuExtensions),
        ] {
            assert_eq!(super::compile_argv(dialect, &compile), Err(reason));
            assert_eq!(
                super::lower(dialect, &BuildAction::Compile(compile)),
                Err(reason)
            );
        }
    }
}
