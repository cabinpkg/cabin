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
use cabin_core::{CStandard, CxxStandard};
use cabin_core::{LanguageStandard, OptLevel, SourceLanguage, Sysroot};

use crate::action::{
    ArchiveAction, AssembleAction, BuildAction, CollateAction, CompileAction, CompileMode,
    LinkAction, LinkOutput, ModuleFormat, PchFormat, PchUse, SharedLibraryFormat,
};
use crate::dialect::Dialect;
use crate::products::owned;
#[cfg(verus_only)]
use crate::{action::CollateUnit, products::edge_outputs, trusted::language_of};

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
    let command = match (action, dialect) {
        (BuildAction::Compile(compile), _) => compile_command(dialect, compile),
        (BuildAction::Assemble(assemble), Dialect::GnuLike) => lower_assemble_gnu(assemble),
        (BuildAction::Assemble(assemble), Dialect::Msvc) => lower_assemble_msvc(assemble),
        (BuildAction::Archive(archive), Dialect::GnuLike) => lower_archive_gnu(archive),
        (BuildAction::Archive(archive), Dialect::Msvc) => lower_archive_msvc(archive),
        (BuildAction::Link(link), Dialect::GnuLike) => lower_link_gnu(link),
        (BuildAction::Link(link), Dialect::Msvc) => lower_link_msvc(link),
        // The backend runs a collation itself.
        (BuildAction::Collate(_), _) => Vec::new(),
    };
    edge(dialect, action, command)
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
        BuildAction::Compile(compile) => seq![compile.source],
        BuildAction::Assemble(assemble) => seq![assemble.source],
        BuildAction::Archive(archive) => archive.inputs@,
        BuildAction::Link(link) => link.inputs@,
        BuildAction::Collate(collate) => unit_scans(collate.units@),
    }
}

/// The implicit inputs of `action`'s edge: the module map of a compile
/// that is no scan, the precompiled header a compile reads in its
/// binary form, and the module tables of a collation's dependencies.
/// No header is among them, not even a precompiled header's: the
/// headers a command reads are left to the depfile or `/showIncludes`.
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
            map + header
        },
        BuildAction::Collate(collate) => tables(collate.dependencies@),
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

/// What Verus proves of the edge [`lower()`] returns for `action` in
/// `dialect`, whatever the command: every other field the Ninja writer
/// reads is the one the tables above give.
pub open spec fn lowers(dialect: Dialect, action: BuildAction, edge: LoweredAction) -> bool {
    &&& edge.kind == edge_kind(action)
    &&& edge.inputs@ == edge_inputs(action)
    &&& edge.implicit_inputs@ == edge_implicit_inputs(action)
    &&& edge.outputs@ == edge_outputs(action)
    &&& edge.stdout == edge_stdout(action)
    &&& edge.dyndep == edge_dyndep(action)
    &&& edge.depfile == edge_depfile(dialect, action)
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

/// The edge that runs `command` for `action`: all of [`lower()`] but
/// the command line, which no proof reads.
#[verus_spec(edge => ensures lowers(dialect, *action, edge))]
fn edge(dialect: Dialect, action: &BuildAction, command: Vec<String>) -> LoweredAction {
    let outputs = owned(action.outputs().as_slice());
    match action {
        BuildAction::Compile(compile) => lower_compile(dialect, compile, outputs, command),
        BuildAction::Assemble(assemble) => lower_assemble(dialect, assemble, outputs, command),
        BuildAction::Archive(archive) => lower_archive(archive, outputs, command),
        BuildAction::Link(link) => lower_link(link, outputs, command),
        BuildAction::Collate(collate) => lower_collate(collate, outputs, command),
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

/// The command a compile runs: its argv, handed to its scanner or
/// behind its compiler wrapper.
fn compile_command(dialect: Dialect, compile: &CompileAction) -> Vec<String> {
    let mut command = compile_argv(dialect, compile);
    match (&compile.mode, &compile.compiler_wrapper) {
        // The scanner takes the compile's command line.
        (CompileMode::Scan { scanner, .. }, _) => {
            if let Some(scanner) = scanner {
                let scan = [scanner.as_str(), "-format=p1689", "--"].map(str::to_owned);
                command.splice(0..0, scan);
            }
        }
        (_, Some(wrapper)) => command.insert(0, wrapper.to_string()),
        (_, None) => {}
    }
    command
}

#[verus_spec(edge =>
    requires outputs@ == edge_outputs(BuildAction::Compile(*compile)),
    ensures lowers(dialect, BuildAction::Compile(*compile), edge),
)]
fn lower_compile(
    dialect: Dialect,
    compile: &CompileAction,
    outputs: Vec<Utf8PathBuf>,
    command: Vec<String>,
) -> LoweredAction {
    let language = compile.standard.language();
    let kind = match (&compile.mode, language) {
        (CompileMode::Object | CompileMode::Precompile(_), SourceLanguage::C) => {
            LoweredActionKind::CompileC
        }
        (CompileMode::Object | CompileMode::Precompile(_), SourceLanguage::Cxx) => {
            LoweredActionKind::CompileCpp
        }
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
        // A scan reads no module file: it is what finds them.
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
    proof! {
        assert(implicit_inputs@ =~= edge_implicit_inputs(BuildAction::Compile(*compile)));
    }
    let inputs = vec![compile.source.clone()];
    proof! { assert(inputs@ =~= seq![compile.source]); }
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

fn lower_collate(collate: &CollateAction, outputs: Vec<Utf8PathBuf>, command: Vec<String>) -> (edge:
    LoweredAction)
    requires
        outputs@ == edge_outputs(BuildAction::Collate(*collate)),
    ensures
        forall|dialect: Dialect| lowers(dialect, BuildAction::Collate(*collate), edge),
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
    LoweredAction {
        kind: LoweredActionKind::CollateModules,
        inputs,
        implicit_inputs,
        outputs,
        stdout: None,
        dyndep: None,
        depfile: None,
        command,
        description: collate.description.clone(),
    }
}

} // verus!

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
const NULL_DEVICE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

#[allow(clippy::too_many_lines)] // the command line, in order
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
        // is `<source stem>.o`, which this edge does not produce.  A
        // scan's is its report.
        if let CompileMode::SyntaxOnly { stamp: output }
        | CompileMode::Scan { report: output, .. } = &compile.mode
        {
            out.push("-MT".to_owned());
            out.push(output.to_string());
        }
        if let CompileMode::Precompile(_) = &compile.mode {
            out.push("-MT".to_owned());
            out.push(compile.object.to_string());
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
    out.extend(
        compile
            .pch
            .iter()
            .flat_map(|pch| pch_flags(Dialect::GnuLike, pch)),
    );
    out.extend(args.extra_flags.iter().cloned());
    let scan = matches!(compile.mode, CompileMode::Scan { .. });
    let format = compile.modules.as_ref().map(|modules| modules.format);
    // Before the source, whose language `-x` sets.
    match &compile.modules {
        Some(modules) if modules.format == ModuleFormat::Clang => {
            if modules.interface.is_some() {
                out.extend(["-x", "c++-module"].map(str::to_owned));
            }
            if !scan {
                out.push(format!("@{}", modules.map));
            }
        }
        Some(modules) => {
            // GCC takes a module extension for a file to link.
            out.extend(["-fmodules-ts", "-x", "c++"].map(str::to_owned));
            if !scan {
                out.push(format!("-fmodule-mapper={}", modules.map));
                // Without it the depfile gains module rules, which
                // Ninja cannot read.  It needs `-MD`, and writes a
                // report of its own, which nothing reads.  GCC 14
                // derives a missing `-fdeps-target` from `-o` split at
                // its spaces.
                if compile.depfile.is_some() {
                    out.push("-fdeps-format=p1689r5".to_owned());
                    out.push(format!("-fdeps-file={NULL_DEVICE}"));
                    out.push(format!("-fdeps-target={}", compile.object));
                }
            }
        }
        None => {}
    }
    match &compile.mode {
        // GCC reports while it preprocesses, and what it preprocessed
        // is of no use.
        CompileMode::Scan { report, .. } if format == Some(ModuleFormat::Gcc) => {
            out.push("-E".to_owned());
            out.push(compile.source.to_string());
            out.push(format!("-fdeps-file={report}"));
            out.push(format!("-fdeps-target={}", compile.object));
            out.push("-fdeps-format=p1689r5".to_owned());
            out.push("-o".to_owned());
            out.push(NULL_DEVICE.to_owned());
        }
        // `clang-scan-deps` reads the compile it reports on.
        CompileMode::Object | CompileMode::Scan { .. } => {
            out.push("-c".to_owned());
            out.push(compile.source.to_string());
            out.push("-o".to_owned());
            out.push(compile.object.to_string());
        }
        CompileMode::SyntaxOnly { .. } => {
            out.push(compile.source.to_string());
            out.push("-fsyntax-only".to_owned());
        }
        CompileMode::Precompile(pch) => {
            if compile.source != pch.header {
                out.push("-include".to_owned());
                out.push(pch.header.to_string());
            }
            let kind = match compile.standard.language() {
                SourceLanguage::C => "c-header",
                SourceLanguage::Cxx => "c++-header",
            };
            out.extend(["-x", kind].map(str::to_owned));
            out.push(compile.source.to_string());
            out.push("-o".to_owned());
            out.push(compile.object.to_string());
        }
    }
    out
}

/// What makes a compile read `pch`, ahead of the flags a user adds,
/// one of which could be a forced include of its own: GCC uses a
/// `.gch` only for the first.
fn pch_flags(dialect: Dialect, pch: &PchUse) -> Vec<String> {
    match (pch, dialect) {
        (PchUse::Text(header), Dialect::GnuLike) => vec!["-include".to_owned(), header.to_string()],
        (PchUse::Text(header), Dialect::Msvc) => vec![format!("/FI{header}")],
        (PchUse::Binary(pch), _) => match (pch.format, &pch.stub) {
            (PchFormat::Gcc, Some(stub)) => {
                vec![
                    "-Winvalid-pch".to_owned(),
                    // So a compiler cache that preprocesses first reads
                    // the `.gch` there too, not the stub.
                    "-fpch-preprocess".to_owned(),
                    "-include".to_owned(),
                    stub.to_string(),
                ]
            }
            (PchFormat::Clang, _) => vec!["-include-pch".to_owned(), pch.artifact.to_string()],
            (PchFormat::Msvc, _) => vec![
                format!("/Yu{}", pch.header),
                format!("/FI{}", pch.header),
                format!("/Fp{}", pch.artifact),
            ],
            (PchFormat::Gcc, None) => unreachable!("the planner gives GCC's header a stub"),
        },
    }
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
        let flags: &[&str] = match format {
            SharedLibraryFormat::MachO => &["-dynamiclib"],
            // What a plugin leaves undefined the program that loads it
            // defines, which `-shared` takes for granted.
            SharedLibraryFormat::MachOBundle => &["-bundle", "-undefined", "dynamic_lookup"],
            SharedLibraryFormat::Elf | SharedLibraryFormat::Coff { .. } => &["-shared"],
        };
        command.extend(flags.iter().map(|&flag| flag.to_owned()));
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
            SharedLibraryFormat::MachOBundle => {}
            SharedLibraryFormat::Coff { import_library } => {
                command.extend(xlinker(["--out-implib", import_library.as_str()]));
            }
        }
    }
    for dir in &link.rpath {
        command.extend(xlinker(["-rpath", dir.as_str()]));
    }
    for dir in &link.rpath_link {
        command.extend(xlinker(["-rpath-link", dir.as_str()]));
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
    out.extend(
        compile
            .pch
            .iter()
            .flat_map(|pch| pch_flags(Dialect::Msvc, pch)),
    );
    if let CompileMode::Precompile(pch) = &compile.mode {
        out.push(format!("/Yc{}", pch.header));
        out.push(format!("/FI{}", pch.header));
        out.push(format!("/Fp{}", pch.artifact));
    }
    out.extend(args.extra_flags.iter().cloned());
    let source = format!(
        "{}{}",
        msvc_source_flag(compile.standard.language()),
        compile.source.as_str()
    );
    match &compile.mode {
        CompileMode::Object | CompileMode::Precompile(_) => {
            out.push("/c".to_owned());
            out.push(source);
            out.push(format!("/Fo{}", compile.object));
        }
        CompileMode::SyntaxOnly { .. } => {
            out.push(source);
            out.push("/Zs".to_owned());
        }
        CompileMode::Scan { .. } => {
            unreachable!("the planner scans for C++ modules only with GCC and Clang")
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
// Assemble / archive / link edges.
// ---------------------------------------------------------------

#[verus_spec(edge =>
    requires outputs@ == edge_outputs(BuildAction::Assemble(*assemble)),
    ensures lowers(dialect, BuildAction::Assemble(*assemble), edge),
)]
fn lower_assemble(
    dialect: Dialect,
    assemble: &AssembleAction,
    outputs: Vec<Utf8PathBuf>,
    command: Vec<String>,
) -> LoweredAction {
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
    ensures forall|dialect: Dialect| lowers(dialect, BuildAction::Archive(*archive), edge),
)]
fn lower_archive(
    archive: &ArchiveAction,
    outputs: Vec<Utf8PathBuf>,
    command: Vec<String>,
) -> LoweredAction {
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
    ensures forall|dialect: Dialect| lowers(dialect, BuildAction::Link(*link), edge),
)]
fn lower_link(link: &LinkAction, outputs: Vec<Utf8PathBuf>, command: Vec<String>) -> LoweredAction {
    LoweredAction {
        kind: LoweredActionKind::LinkExecutable,
        inputs: link.inputs.clone(),
        outputs,
        implicit_inputs: Vec::new(),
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
            modules: None,
            pch: None,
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
                "-fdeps-format=p1689r5",
                &format!("-fdeps-file={NULL_DEVICE}"),
                "-fdeps-target=/abs/build/main.o",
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
            tail_from(&gcc.command, "-Wall")[..9],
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
            ]
        );
    }

    /// A module map names the interface a compile writes and those it
    /// reads in the form its compiler reads: quoted arguments for
    /// Clang, and a line per module for GCC.
    #[test]
    fn a_module_map_is_spelled_for_its_compiler() {
        let own = Utf8Path::new("/b d/greet.pcm");
        let part = Utf8Path::new(r#"/b/a"\part.pcm"#);
        let declares = Some(("greet", own));
        let imports = [("greet:part", part)];
        assert_eq!(
            ModuleFormat::Clang.map(declares, &imports),
            "\"-fmodule-output=/b d/greet.pcm\"\n\"-fmodule-file=greet:part=/b/a\\\"\\\\part.pcm\"\n"
        );
        assert_eq!(
            ModuleFormat::Gcc.map(declares, &imports),
            "greet /b d/greet.pcm\ngreet:part /b/a\"\\part.pcm\n"
        );
        assert_eq!(ModuleFormat::Clang.map(None, &[]), "");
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
            rpath_link: Vec::new(),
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
    #[allow(clippy::too_many_lines)] // one command line per format
    fn shared_library_links_lower_per_format() {
        let link = |output: &str, produces: LinkOutput, rpath: &[&str]| {
            BuildAction::Link(LinkAction {
                linker: Utf8PathBuf::from("cc"),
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
            rpath_link: Vec::new(),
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
            modules: None,
            pch: None,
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
        let tail = &lowered.command[lowered.command.len() - 10..];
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
                PchUse::Binary(Box::new(precompiled(
                    PchFormat::Clang,
                    None,
                    "/abs/build/pch.pch",
                ))),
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
        let lowered = lower(Dialect::Msvc, &BuildAction::Compile(generate));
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
                "/c",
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
                "/c",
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
            rpath_link: Vec::new(),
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
            rpath_link: Vec::new(),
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
            rpath_link: Vec::new(),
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
            rpath_link: Vec::new(),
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
