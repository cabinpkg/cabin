//! That a planned target compiles each of its sources and archives or
//! links the object: the check the planner makes of its own actions
//! before it goes on to the next target, with a Verus proof of what an
//! accepted target has.

use cabin_core::model::Sources;
#[cfg(verus_only)]
use cabin_core::model::{matching_sources, platform_rows};
use cabin_core::{
    AssemblySyntax, ConditionalSources, CxxStandard, InstructionSet, LanguageStandard,
    ResolvedToolchain, SourceLanguage, TargetPlatform, classify_assembly, classify_source,
    is_module_source, is_objective_cxx,
};
#[cfg(verus_only)]
use cabin_core::{
    language_standard::language_of,
    source_language::{c_extension, cxx_extension, extension, module_extension},
};
use cabin_driver::lower::msvc_arch_set;
#[cfg(verus_only)]
use cabin_driver::lower::{edge_inputs, msvc_arch_words};
#[cfg(verus_only)]
use cabin_driver::path_text;
#[cfg(verus_only)]
use cabin_driver::products::{edge_outputs, map_file};
use cabin_driver::{
    BuildAction, CollateUnit, CompileAction, CompileMode, Dialect, ModuleCompile, path_str,
};
use camino::{Utf8Path, Utf8PathBuf};
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::iter::IteratorSpec;

#[cfg(verus_only)]
use super::lowering::compiler_path;
use super::lowering::{compile_dispatch, depfile_path, side_path};
use super::{BuildScriptOutput, PreparedAssembly, PreparedSource};
use crate::{PlannedStandardError, StandardViolation};

verus! {

/// Input to source preparation. The flag distinguishes the script's
/// output directory from the manifest directory even for equal paths.
pub(super) struct TargetSources<'a> {
    declared: Sources<'a>,
    generated: &'a [Utf8PathBuf],
}

pub(super) open spec fn tagged<'a>(
    declared: Seq<&'a Utf8PathBuf>, generated: Seq<Utf8PathBuf>,
) -> Seq<(&'a Utf8PathBuf, bool)> {
    declared.map_values(|path: &Utf8PathBuf| (path, false))
        + generated.as_ref().map_values(|path: &Utf8PathBuf| (path, true))
}

pub(super) fn target_sources<'a>(
    base: &'a [Utf8PathBuf],
    rows: &'a [ConditionalSources],
    platform: &'a TargetPlatform,
    reported: Option<&'a BuildScriptOutput>,
) -> (it: TargetSources<'a>)
    ensures
        platform_rows(rows@) ==> {
            let generated = match reported { Some(r) => r.sources@, None => Seq::empty() };
            &&& it.obeys_prophetic_iter_laws()
            &&& it.decrease() == Some(it.remaining().len())
            &&& it.remaining() == tagged(
                base@.as_ref() + matching_sources(rows@, 0, *platform), generated,
            )
        },
{
    TargetSources {
        declared: Sources::new(base, rows, platform),
        generated: match reported { Some(r) => &r.sources, None => &[] },
    }
}

#[cfg(verus_only)]
impl<'a> TargetSources<'a> {
    spec fn rest(&self) -> Seq<(&'a Utf8PathBuf, bool)> {
        tagged(self.declared.rest(), self.generated@)
    }
}

#[cfg(verus_only)]
impl<'a> vstd::std_specs::iter::IteratorSpecImpl for TargetSources<'a> {
    closed spec fn obeys_prophetic_iter_laws(&self) -> bool {
        IteratorSpec::obeys_prophetic_iter_laws(&self.declared)
    }

    #[verifier::prophetic]
    closed spec fn remaining(&self) -> Seq<Self::Item> {
        self.rest()
    }

    #[verifier::prophetic]
    closed spec fn produces(&self) -> Seq<bool> {
        Seq::new(self.rest().len(), |_: int| true)
    }

    closed spec fn decrease(&self) -> Option<nat> {
        Some(self.rest().len())
    }

    #[verifier::prophetic]
    closed spec fn peek(&self, index: int) -> Option<Self::Item> {
        if 0 <= index < self.rest().len() { Some(self.rest()[index]) } else { None }
    }
}

impl<'a> Iterator for TargetSources<'a> {
    type Item = (&'a Utf8PathBuf, bool);

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(source) = self.declared.next() {
            return Some((source, false));
        }
        let (source, rest) = self.generated.split_first()?;
        self.generated = rest;
        Some((source, true))
    }
}

pub(super) enum SourceKind {
    Compile { language: SourceLanguage, importable: bool },
    Assemble(AssemblySyntax),
}

/// The meaning of a supported suffix on the declaration or report.
pub(super) open spec fn source_kind(path: &Utf8Path) -> Option<SourceKind> {
    if c_extension(extension(path)) {
        Some(SourceKind::Compile { language: SourceLanguage::C, importable: false })
    } else if cxx_extension(extension(path)) {
        Some(SourceKind::Compile {
            language: SourceLanguage::Cxx,
            importable: module_extension(extension(path)),
        })
    } else if extension(path) == Some("S"@) {
        Some(SourceKind::Assemble(AssemblySyntax::Gnu))
    } else if extension(path) == Some("asm"@) {
        Some(SourceKind::Assemble(AssemblySyntax::Masm))
    } else {
        None
    }
}

/// Sharing a compiler driver does not make a precompiled header of C or
/// C++ compatible.
pub(super) open spec fn objective_c_pch_text(path: &Utf8Path) -> Option<Seq<char>> {
    if extension(path) == Some("m"@) {
        Some("an Objective-C source cannot read a header precompiled as C"@)
    } else if extension(path) == Some("mm"@) {
        Some("an Objective-C++ source cannot read a header precompiled as C++"@)
    } else {
        None
    }
}

pub(super) fn objective_c_pch_reason(path: &Utf8Path) -> (reason: Option<&'static str>)
    ensures
        reason.deep_view() == objective_c_pch_text(path),
{
    if matches!(path.extension(), Some(ext) if ext == "m") {
        Some("an Objective-C source cannot read a header precompiled as C")
    } else if is_objective_cxx(path) {
        Some("an Objective-C++ source cannot read a header precompiled as C++")
    } else {
        None
    }
}

pub(super) fn unsupported_objective_c(path: &Utf8Path, dialect: Dialect) -> (refuse: bool)
    ensures
        refuse == ((extension(path) == Some("m"@) || extension(path) == Some("mm"@))
            && dialect is Msvc),
{
    matches!(path.extension(), Some(ext) if ext == "m" || ext == "mm")
        && matches!(dialect, Dialect::Msvc)
}

/// Classify the declared or reported path before resolving its directory.
pub(super) fn classify(path: &Utf8Path) -> (kind: Option<SourceKind>)
    ensures
        kind == source_kind(path),
{
    if let Some(language) = classify_source(path) {
        Some(SourceKind::Compile { language, importable: is_module_source(path) })
    } else {
        Some(SourceKind::Assemble(classify_assembly(path)?))
    }
}

/// Generated files never inherit the settings of a declared source with
/// the same spelling. For `cl`, only the effective `/arch:` flag matters
/// when grouping sources for a precompiled header.
pub(super) fn instruction_sets(
    platform: &TargetPlatform,
    dialect: Dialect,
    clang_cl: &[SourceLanguage],
    language: SourceLanguage,
    generated: bool,
    declared: Option<&Vec<InstructionSet>>,
) -> (sets: Vec<InstructionSet>)
    ensures
        ({
            let x86 = platform.arch@ == "x86"@ || platform.arch@ == "x86_64"@;
            let active = if x86 && !generated && declared is Some {
                declared.unwrap()@
            } else {
                Seq::empty()
            };
            if dialect is GnuLike || clang_cl@.contains(language) {
                sets@ == active
            } else {
                &&& (sets@.len() == 0 || sets@ == seq![InstructionSet::Avx]
                    || sets@ == seq![InstructionSet::Avx2] || sets@ == seq![InstructionSet::Avx512f])
                &&& msvc_arch_words(sets@) == msvc_arch_words(active)
            }
        }),
{
    let Some(sets) = declared else {
        return Vec::new();
    };
    let arch = platform.arch.as_str();
    if generated || (arch != "x86" && arch != "x86_64") {
        return Vec::new();
    }
    if matches!(dialect, Dialect::GnuLike) || clang_cl.contains(&language) {
        sets.clone()
    } else if let Some(arch) = msvc_arch_set(sets) {
        vec![arch]
    } else {
        Vec::new()
    }
}

pub(super) open spec fn is_objective_c(path: &Utf8Path) -> bool {
    extension(path) == Some("m"@) || extension(path) == Some("mm"@)
}

pub(super) fn objective_c(path: &Utf8Path) -> (objective_c: bool)
    ensures objective_c == is_objective_c(path),
{
    matches!(path.extension(), Some(ext) if ext == "m" || ext == "mm")
}

/// `objc-arc` covers the target's Objective-C and Objective-C++ sources.
pub(super) fn objc_arc(declared: bool, path: &Utf8Path) -> (arc: bool)
    ensures arc == (declared && is_objective_c(path)),
{
    declared && objective_c(path)
}

/// `wrapv` covers C and Objective-C sources only: Clang refuses to import
/// a C++ module compiled with the other setting.
pub(super) fn refuses_wrapv(declared: bool, language: SourceLanguage) -> (refused: bool)
    ensures
        refused == (declared && language is Cxx),
{
    declared && matches!(language, SourceLanguage::Cxx)
}

/// `float-store` covers GCC, the one compiler with the flag, on 32-bit
/// x86, where it uses the x87.
pub(super) fn float_store(
    declared: bool,
    platform: &TargetPlatform,
    gcc: &[SourceLanguage],
    language: SourceLanguage,
) -> (store: bool)
    ensures
        store == (declared && platform.arch@ == "x86"@ && gcc@.contains(language)),
{
    declared && platform.arch.as_str() == "x86" && gcc.contains(&language)
}

/// Prefer this source's object for definition conflicts that must
/// survive checking a dependency.
pub(super) fn first_module(sources: &[PreparedSource]) -> (module: Option<&PreparedSource>)
    ensures
        match module {
            None => forall|i: int| 0 <= i < sources@.len() ==> !(#[trigger] sources@[i]).importable,
            Some(source) => exists|i: int| {
                &&& 0 <= i < sources@.len()
                &&& #[trigger] sources@[i] == *source
                &&& source.importable
                &&& forall|j: int| 0 <= j < i ==> !(#[trigger] sources@[j]).importable
            },
        },
{
    sources.iter().find(|source: &&PreparedSource| -> (found: bool)
        ensures found == source.importable,
    {
        source.importable
    })
}

/// Whether a source reads the interface for `reader`: that of its own
/// language if `own` says that there is one (for C, for C++), or else the
/// one that sees every library, `None`.
pub(super) open spec fn reads(source: PreparedSource, reader: Option<SourceLanguage>, own: (bool, bool)) -> bool {
    let has_own = match source.language { SourceLanguage::C => own.0, SourceLanguage::Cxx => own.1 };
    reader == if has_own { Some(source.language) } else { None }
}

/// The object of the compile that a definition conflict in the interface
/// for `reader` is recorded against.  Of the sources that read it, that is
/// a module source, which survives checking a dependency, or else the first
/// one. Assembly reads the interface that sees every library. `None` if
/// nothing reads it.
pub(super) fn conflict_object<'a>(
    sources: &'a [PreparedSource], assembly: &'a [PreparedAssembly], reader: Option<SourceLanguage>, own: (bool, bool),
) -> (object: Option<&'a Utf8PathBuf>)
    ensures
        (forall|i: int| 0 <= i < sources@.len() ==> !reads(#[trigger] sources@[i], reader, own)) ==> object
            == if reader is None && assembly@.len() > 0 { Some(&assembly@[0].object) } else { None },
        (exists|i: int| 0 <= i < sources@.len() && reads(#[trigger] sources@[i], reader, own)) ==> exists|i: int| {
            &&& 0 <= i < sources@.len()
            &&& reads(#[trigger] sources@[i], reader, own)
            &&& object == Some(&sources@[i].object)
            &&& forall|j: int| 0 <= j < (if sources@[i].importable { i } else { sources@.len() as int })
                ==> !(reads(#[trigger] sources@[j], reader, own) && sources@[j].importable)
            &&& !sources@[i].importable ==> forall|j: int| 0 <= j < i ==> !reads(#[trigger] sources@[j], reader, own)
        },
{
    let mut first: Option<&PreparedSource> = None;
    for source in it: sources
        invariant
            forall|j: int| 0 <= j < it.index() ==> !(reads(#[trigger] sources@[j], reader, own)
                && sources@[j].importable),
            match first {
                None => forall|j: int| 0 <= j < it.index() ==> !reads(#[trigger] sources@[j], reader, own),
                Some(source) => exists|i: int| {
                    &&& 0 <= i < it.index()
                    &&& #[trigger] sources@[i] == *source
                    &&& reads(*source, reader, own) && !source.importable
                    &&& forall|j: int| 0 <= j < i ==> !reads(#[trigger] sources@[j], reader, own)
                },
            },
    {
        assert(sources@[it.index() as int] == *source);
        let reads = match (reader, source.language) {
            (None, SourceLanguage::C) => !own.0,
            (None, SourceLanguage::Cxx) => !own.1,
            (Some(SourceLanguage::C), SourceLanguage::C) => own.0,
            (Some(SourceLanguage::Cxx), SourceLanguage::Cxx) => own.1,
            _ => false,
        };
        if reads && source.importable {
            return Some(&source.object);
        }
        if reads && first.is_none() {
            first = Some(source);
        }
    }
    match (first, reader, assembly.first()) {
        (Some(source), ..) => Some(&source.object),
        (None, None, Some(source)) => Some(&source.object),
        _ => None,
    }
}

/// None refuses a module source below C++20. A target's own
/// interfaces and those of its dependencies trigger C++ scans, but no
/// compiler imports a C++ module into Objective-C++.
pub(super) fn needs_scan(
    standard: LanguageStandard,
    source: &PreparedSource,
    module: Option<&PreparedSource>,
    dependencies: &[(Utf8PathBuf, bool)],
) -> (scan: Option<bool>)
    ensures
        scan == match standard {
            LanguageStandard::Cxx(level) if level is Cxx20 || level is Cxx23 || level is Cxx26 =>
                Some(!source.objective_cxx && (module is Some || dependencies@.len() > 0)),
            _ => if source.importable { None } else { Some(false) },
        },
{
    match standard {
        LanguageStandard::Cxx(level) if level >= CxxStandard::Cxx20 =>
            Some(!source.objective_cxx && (module.is_some() || !dependencies.is_empty())),
        _ if source.importable => None,
        _ => Some(false),
    }
}

/// Where the planner says a source's object is made and taken in.
#[derive(Clone, Copy)]
pub enum Place {
    /// Nowhere yet.
    Missing,
    /// The toolchain cannot assemble the source. The indexed violation
    /// keeps the graph from passing [`crate::validate_planned_standards`].
    Unassembled { violation: usize },
    /// Made by `actions[action]`, the `input`th input of the target's
    /// archive or link.
    At { action: usize, input: usize },
}

/// The current target's actions, including its final archive or link
/// once emitted. An out-of-range start cannot witness any placement.
pub(super) fn target_actions(actions: &[BuildAction], first: usize) -> (target: &[BuildAction])
    ensures
        first <= actions.len() ==> target@ == actions@.subrange(first as int, actions.len() as int),
        first > actions.len() ==> target.len() == 0,
{
    actions.get(first..).unwrap_or(&[])
}

/// Append the assembler and the input it contributes to the target.
/// Later sources can add more actions and objects before the final
/// archive or link takes those objects as its initial inputs.
pub(super) fn place_assembly(
    actions: &mut Vec<BuildAction>,
    first: usize,
    objects: &mut Vec<Utf8PathBuf>,
    assembly: cabin_driver::AssembleAction,
) -> (place: Place)
    ensures
        final(actions)@ == old(actions)@.push(BuildAction::Assemble(assembly)),
        final(objects)@ == old(objects)@.push(assembly.object),
        first <= old(actions)@.len() ==> {
            &&& place == Place::At {
                action: (old(actions)@.len() - first) as usize,
                input: old(objects).len(),
            }
            &&& forall|target: Seq<BuildAction>|
                final(actions)@.skip(first as int).is_prefix_of(target)
                && ends_target(target.last())
                && final(objects)@.is_prefix_of(edge_inputs(target.last()))
                ==> #[trigger] placed(assembly.source, place, target)
        },
{
    let action = target_actions(actions, first).len();
    let input = objects.len();
    objects.push(assembly.object.clone());
    actions.push(BuildAction::Assemble(assembly));
    let place = Place::At { action, input };
    proof {
        if first <= old(actions)@.len() {
            let prefix = actions@.skip(first as int);
            assert(prefix[action as int] == BuildAction::Assemble(assembly));
            assert forall|target: Seq<BuildAction>|
                prefix.is_prefix_of(target)
                && ends_target(target.last())
                && objects@.is_prefix_of(edge_inputs(target.last()))
                implies #[trigger] placed(assembly.source, place, target) by {
                assert(target[action as int] == prefix[action as int]);
                assert(edge_inputs(target.last())[input as int] == objects@[input as int]);
            }
        }
    }
    place
}

/// A scan keeps every compile argument. Vector clones preserve entries
/// and their order, but can have different capacities.
pub(super) open spec fn same_arguments(
    a: cabin_driver::CompileArguments,
    b: cabin_driver::CompileArguments,
) -> bool {
    &&& a.include_dirs@ == b.include_dirs@
    &&& a.system_include_dirs@ == b.system_include_dirs@
    &&& a.defines@ == b.defines@
    &&& a.instruction_sets@ == b.instruction_sets@
    &&& a.provider_flags@ == b.provider_flags@
    &&& a.extra_flags@ == b.extra_flags@
    &&& (cabin_driver::CompileArguments {
        include_dirs: b.include_dirs,
        system_include_dirs: b.system_include_dirs,
        defines: b.defines,
        instruction_sets: b.instruction_sets,
        provider_flags: b.provider_flags,
        extra_flags: b.extra_flags,
        ..a
    }) == b
}

/// Scanned compiles drop the wrapper even when the project requested one.
pub(super) fn clang_depfile(compile: &CompileAction) -> (writes: bool)
    ensures writes == (compile.clang_cl && compile.compiler_wrapper is None),
{
    compile.clang_cl && compile.compiler_wrapper.is_none()
}

pub(super) open spec fn reserved(
    action: CompileAction, output: Utf8PathBuf,
) -> bool {
    match action.module_response {
        Some(path) => action.clang_cl && path_text(path) == path_text(output) + ".rsp"@,
        None => !action.clang_cl,
    }
}

/// Whether `copy` is a copy of `compile`.  Lists of a copy hold the same
/// items, but are not the same lists to the prover.
pub(super) open spec fn copied(copy: CompileAction, compile: CompileAction) -> bool {
    &&& same_arguments(copy.arguments, compile.arguments)
    &&& copy.header_units@ == compile.header_units@
    &&& copy.flag_files@ == compile.flag_files@
    &&& map_file(copy.header_map) == map_file(compile.header_map)
    &&& copy == (CompileAction {
        header_units: copy.header_units,
        flag_files: copy.flag_files,
        header_map: copy.header_map,
        arguments: copy.arguments,
        ..compile
    })
}

/// Whether `scan` writes to `report` what `compile` imports and exports.
pub(super) open spec fn scans(
    scan: CompileAction, compile: CompileAction, depfile: Utf8PathBuf, report: Utf8PathBuf,
    support: cabin_driver::ModuleSupport,
) -> bool {
    &&& reserved(scan, report)
    &&& scan.description@ == "SCAN "@ + path_text(compile.object)
    &&& same_arguments(scan.arguments, compile.arguments)
    &&& scan.header_units@ == compile.header_units@
    &&& scan.flag_files@ == compile.flag_files@
    &&& map_file(scan.header_map) == map_file(compile.header_map)
    &&& scan == (CompileAction {
        header_units: scan.header_units,
        flag_files: scan.flag_files,
        header_map: scan.header_map,
        arguments: scan.arguments,
        clang_depfile: compile.clang_cl,
        module_response: scan.module_response,
        depfile: Some(depfile),
        mode: CompileMode::Scan { report, scanner: support.scanner },
        description: scan.description,
        compiler: match support.scan_compiler {
            Some(path) => path,
            None => compile.compiler,
        },
        ..compile
    })
}

/// The scan reports on this compile, and the collator writes its map
/// and names the same object and optional interface in the dyndep file.
pub(super) open spec fn scanned(
    original: CompileAction, earlier: Seq<CollateUnit>,
    compile: CompileAction, units: Seq<CollateUnit>, scan: CompileAction,
    modules: ModuleCompile, depfile: Utf8PathBuf, report: Utf8PathBuf,
    support: cabin_driver::ModuleSupport,
) -> bool {
    &&& reserved(compile, original.object)
    &&& compile == (CompileAction {
        module_response: compile.module_response,
        modules: Some(Box::new(modules)),
        compiler_wrapper: None,
        ..original
    })
    &&& units == earlier.push(CollateUnit {
        source: compile.source,
        scan: report,
        output: compile.object,
        map: modules.map,
        interface: modules.interface,
        headers: units.last().headers,
    })
    &&& units.last().headers@ == match compile.header_map {
        Some(map) if modules.format is Gcc => map.rows@,
        _ => seq![],
    }
    &&& scans(scan, compile, depfile, report, support)
}

/// GCC's `-fmodule-mapper=` reserves `?` and Clang's unnamed
/// `-fmodule-file=` reserves `=`.
pub(super) fn contains(text: &str, needle: char) -> (found: bool)
    ensures
        found == text@.contains(needle),
{
    for ch in iter: text.chars()
        invariant
            iter.seq() == text@,
            forall|i: int| 0 <= i < iter.index() ==> text@[i] != needle,
    {
        if ch == needle {
            assert(text@[iter.index() as int] == needle);
            return true;
        }
    }
    false
}

/// GCC splits the option that names a map at `?`. From the map it reads
/// back only ASCII paths, the ones of compiled interfaces.
pub(super) open spec fn gcc_refuses(object: Seq<char>, importable: bool) -> bool {
    object.contains('?') || importable && !vstd::utf8::is_ascii_chars(object)
}

/// All per-source side files belong to the same object. The whole
/// target shares the dyndep file supplied by the caller.
pub(super) fn prepare_scan(
    compile: &mut CompileAction,
    units: &mut Vec<CollateUnit>,
    support: &cabin_driver::ModuleSupport,
    importable: bool,
    dyndep: Utf8PathBuf,
) -> (result: Result<CompileAction, Utf8PathBuf>)
    ensures
        result.is_err() == (support.format is Gcc
            && gcc_refuses(path_text(old(compile).object), importable)),
        ({
            let object = path_text(old(compile).object);
            match result {
                Err(path) => {
                    &&& path_text(path) == object + ".modmap"@
                    &&& *final(compile) == *old(compile)
                    &&& *final(units) == *old(units)
                },
                Ok(scan) => {
                    let modules = *final(compile).modules.unwrap();
                    let report = final(units)@.last().scan;
                    let depfile = scan.depfile.unwrap();
                    &&& scanned(*old(compile), old(units)@, *final(compile), final(units)@,
                        scan, modules, depfile, report, *support)
                    &&& modules.format == support.format
                    &&& modules.dyndep == dyndep
                    &&& path_text(modules.map) == object + ".modmap"@
                    &&& path_text(report) == object + ".ddi"@
                    &&& path_text(depfile) == path_text(report) + ".d"@
                    &&& match modules.interface {
                        None => !importable,
                        Some(path) => importable && path_text(path) == object + match support.format {
                            cabin_driver::ModuleFormat::Clang | cabin_driver::ModuleFormat::ClangCl =>
                                ".pcm"@,
                            cabin_driver::ModuleFormat::Gcc => ".gcm"@,
                            cabin_driver::ModuleFormat::Msvc => ".ifc"@,
                        },
                    }
                },
            }
        }),
{
    let map = side_path(&compile.object, ".modmap");
    let object = path_str(&compile.object);
    if matches!(support.format, cabin_driver::ModuleFormat::Gcc)
        && (contains(object, '?') || importable && !object.is_ascii()) {
        return Err(map);
    }
    let interface = if importable {
        Some(side_path(&compile.object, support.format.interface_suffix()))
    } else {
        None
    };
    let modules = ModuleCompile { format: support.format, interface, map, dyndep };
    let report = side_path(&compile.object, ".ddi");
    Ok(module_scan(compile, units, modules, depfile_path(&report), report, support))
}

fn copy_rows(rows: &Vec<(Utf8PathBuf, Utf8PathBuf)>) -> (copy: Vec<(Utf8PathBuf, Utf8PathBuf)>)
    ensures copy@ == rows@,
{
    let mut copy: Vec<(Utf8PathBuf, Utf8PathBuf)> = Vec::with_capacity(rows.len());
    for row in iter: rows
        invariant copy@ == rows@.take(iter.index() as int),
    {
        copy.push((row.0.clone(), row.1.clone()));
        assert(copy@ =~= rows@.take(iter.index() + 1));
    }
    assert(rows@.take(rows@.len() as int) =~= rows@);
    copy
}

fn copy_compile(compile: &CompileAction) -> (copy: CompileAction)
    ensures copied(copy, *compile),
{
    compile.clone()
}

fn scan_action(
    compile: &CompileAction, depfile: Utf8PathBuf, report: Utf8PathBuf,
    support: &cabin_driver::ModuleSupport,
) -> (scan: CompileAction)
    ensures scans(scan, *compile, depfile, report, *support),
{
    let mut description = "SCAN ".to_owned();
    description.push_str(path_str(&compile.object));
    CompileAction {
        // clang-scan-deps does not print /showIncludes.
        clang_depfile: compile.clang_cl,
        module_response: if compile.clang_cl { Some(side_path(&report, ".rsp")) } else { None },
        depfile: Some(depfile),
        mode: CompileMode::Scan { report, scanner: support.scanner.clone() },
        description,
        compiler: match &support.scan_compiler {
            Some(path) => path.clone(),
            None => compile.compiler.clone(),
        },
        ..copy_compile(compile)
    }
}

pub(super) fn module_scan(
    compile: &mut CompileAction,
    units: &mut Vec<CollateUnit>,
    modules: ModuleCompile,
    depfile: Utf8PathBuf,
    report: Utf8PathBuf,
    support: &cabin_driver::ModuleSupport,
) -> (scan: CompileAction)
    ensures
        scanned(*old(compile), old(units)@, *final(compile), final(units)@,
            scan, modules, depfile, report, *support),
{
    let headers = match &compile.header_map {
        Some(map) if matches!(modules.format, cabin_driver::ModuleFormat::Gcc) => {
            copy_rows(&map.rows)
        }
        _ => Vec::new(),
    };
    units.push(CollateUnit {
        headers,
        source: compile.source.clone(),
        scan: report.clone(),
        output: compile.object.clone(),
        map: modules.map.clone(),
        interface: modules.interface.clone(),
    });
    compile.modules = Some(Box::new(modules));
    compile.module_response = if compile.clang_cl {
        Some(side_path(&compile.object, ".rsp"))
    } else {
        None
    };
    // A compiler cache keyed on flags and headers can miss a changed module interface.
    compile.compiler_wrapper = None;
    scan_action(compile, depfile, report, support)
}

/// Appends a compile and gives its [`Place`] in the target whose first
/// action is `first`.  An object compile contributes one input to the
/// final archive or link; its optional module scan adds an action but no
/// second input.
pub(super) fn append_compile(
    actions: &mut Vec<BuildAction>,
    first: usize,
    objects: &mut Vec<Utf8PathBuf>,
    compile: CompileAction,
    scan: Option<CompileAction>,
) -> (place: Place)
    ensures
        final(objects)@ == old(objects)@.push(compile.object),
        ({
            let next = old(actions)@.push(BuildAction::Compile(compile));
            final(actions)@ == match scan {
                Some(s) => next.push(BuildAction::Compile(s)),
                None => next,
            }
        }),
        first <= old(actions)@.len() ==> {
            &&& place == Place::At {
                action: (old(actions)@.len() - first) as usize,
                input: old(objects).len(),
            }
            &&& compile.mode is Object ==> forall|target: Seq<BuildAction>|
                final(actions)@.skip(first as int).is_prefix_of(target)
                && ends_target(target.last())
                && final(objects)@.is_prefix_of(edge_inputs(target.last()))
                ==> #[trigger] placed(compile.source, place, target)
        },
{
    let place = Place::At {
        action: target_actions(actions, first).len(),
        input: objects.len(),
    };
    objects.push(compile.object.clone());
    actions.push(BuildAction::Compile(compile));
    if let Some(scan) = scan {
        actions.push(BuildAction::Compile(scan));
    }
    proof {
        assert forall|target: Seq<BuildAction>|
            compile.mode is Object && first <= old(actions)@.len()
            && actions@.skip(first as int).is_prefix_of(target)
            && ends_target(target.last())
            && objects@.is_prefix_of(edge_inputs(target.last()))
            implies #[trigger] placed(compile.source, place, target) by {
            let action = old(actions)@.len() - first;
            assert(target[action] == actions@.skip(first as int)[action]);
            assert(edge_inputs(target.last())[old(objects)@.len() as int] == objects@[old(objects)@.len() as int]);
        }
    }
    place
}

/// The final consumer preserves each target slice and takes its
/// objects first, as required by `place_assembly` and `append_compile`.
pub(super) open spec fn consumes(
    before: Seq<BuildAction>, objects: Seq<Utf8PathBuf>, actions: Seq<BuildAction>,
) -> bool {
    &&& actions.len() == before.len() + 1
    &&& ends_target(actions.last())
    &&& objects.is_prefix_of(edge_inputs(actions.last()))
    &&& forall|first: int| 0 <= first <= before.len() ==>
        before.skip(first).is_prefix_of(#[trigger] actions.skip(first))
}

pub(super) fn finish_archive(actions: &mut Vec<BuildAction>, archive: cabin_driver::ArchiveAction)
    ensures
        final(actions)@ == old(actions)@.push(BuildAction::Archive(archive)),
        consumes(old(actions)@, archive.inputs@, final(actions)@),
{
    actions.push(BuildAction::Archive(archive));
}

pub(super) fn finish_link(
    actions: &mut Vec<BuildAction>, mut link: cabin_driver::LinkAction, mut libraries: Vec<Utf8PathBuf>,
)
    ensures
        final(actions)@.last() matches BuildAction::Link(done) && {
            &&& final(actions)@ == old(actions)@.push(BuildAction::Link(done))
            &&& done.inputs@ == link.inputs@ + libraries@
            &&& done == cabin_driver::LinkAction { inputs: done.inputs, ..link }
        },
        consumes(old(actions)@, link.inputs@, final(actions)@),
{
    link.inputs.append(&mut libraries);
    actions.push(BuildAction::Link(link));
}

/// Whether `action` makes the object of a source: a compile in object
/// mode, or an assemble.
pub open spec fn makes_object(action: BuildAction) -> bool {
    match action {
        BuildAction::Compile(compile) => compile.mode is Object,
        BuildAction::Assemble(_) => true,
        _ => false,
    }
}

/// Whether `action` is what ends a target: its archive or its link.
pub open spec fn ends_target(action: BuildAction) -> bool {
    action is Archive || action is Link
}

/// Whether the edge of `actions[action]` makes an object of `source`
/// that the edge of the last action, the target's archive or link,
/// has for its `input`th input.
pub open spec fn placed_at(
    source: Utf8PathBuf,
    actions: Seq<BuildAction>,
    action: int,
    input: int,
) -> bool {
    &&& 0 <= action < actions.len()
    &&& makes_object(actions[action])
    &&& path_text(edge_inputs(actions[action])[0]) == path_text(source)
    &&& ends_target(actions.last())
    &&& 0 <= input < edge_inputs(actions.last()).len()
    &&& path_text(edge_inputs(actions.last())[input]) == path_text(
        edge_outputs(actions[action])[0],
    )
}

/// Whether `place` is where the object of `source` is made and taken
/// in.
pub open spec fn placed(source: Utf8PathBuf, place: Place, actions: Seq<BuildAction>) -> bool {
    place matches Place::At { action, input } && placed_at(
        source,
        actions,
        action as int,
        input as int,
    )
}

/// Whether one of `actions` makes an object of `source` that the last
/// of them, the target's archive or link, takes in.
pub open spec fn planned(source: Utf8PathBuf, actions: Seq<BuildAction>) -> bool {
    exists|action: int, input: int| #[trigger] placed_at(source, actions, action, input)
}

/// The inputs of an archive or a link.
fn inputs(action: &BuildAction) -> (taken_in: Option<&[Utf8PathBuf]>)
    ensures
        match taken_in {
            Some(taken_in) => ends_target(*action) && taken_in@ == edge_inputs(*action),
            None => !ends_target(*action),
        },
{
    match action {
        BuildAction::Archive(archive) => Some(archive.inputs.as_slice()),
        BuildAction::Link(link) => Some(link.inputs.as_slice()),
        _ => None,
    }
}

/// A declared or reported spelling and the path in its source directory.
/// The caller supplies the pair directly from the request, independently
/// of the actions and the intermediate lists of prepared sources.
pub(super) type Source<'a> = (&'a Utf8Path, Utf8PathBuf);

pub(super) open spec fn serves(
    kind: SourceKind,
    action: BuildAction,
    tools: ResolvedToolchain,
    assembler: Option<AssemblySyntax>,
) -> bool {
    match (kind, action) {
        (SourceKind::Compile { language, importable }, BuildAction::Compile(c)) => {
            &&& language_of(c.standard) == language
            &&& compiler_path(language, tools) matches Some(path)
                && path_text(c.compiler) == path_text(path)
            &&& language is C ==> c.modules is None
            &&& importable == (c.modules matches Some(m) && m.interface is Some)
        },
        (SourceKind::Assemble(syntax), BuildAction::Assemble(_)) => assembler == Some(syntax),
        _ => false,
    }
}

/// An object may be absent only for an assembly syntax unsupported
/// by this toolchain, with a refusal for this source. A compile must
/// use its language's resolved compiler and produce an interface
/// exactly for module sources.
pub(super) open spec fn accounted(
    sources: Seq<Source>,
    places: Seq<Place>,
    actions: Seq<BuildAction>,
    violations: Seq<StandardViolation>,
    tools: ResolvedToolchain,
    assembler: Option<AssemblySyntax>,
    i: int,
) -> bool {
    &&& i < places.len()
    &&& source_kind(sources[i].0) matches Some(kind)
        && match places[i] {
            Place::Unassembled { violation } => {
                &&& kind matches SourceKind::Assemble(s) && assembler != Some(s)
                &&& violation < violations.len()
                &&& violations[violation as int].error matches
                    PlannedStandardError::AssemblyNeedsToolchain { path, .. }
                    && path_text(path) == path_text(sources[i].1)
            },
            Place::At { action, input } => placed(sources[i].1, places[i], actions)
                && serves(kind, actions[action as int], tools, assembler),
            Place::Missing => false,
        }
}

fn supported(syntax: AssemblySyntax, assembler: Option<AssemblySyntax>) -> (ok: bool)
    ensures
        ok == (assembler == Some(syntax)),
{
    matches!((syntax, assembler),
        (AssemblySyntax::Gnu, Some(AssemblySyntax::Gnu)) |
        (AssemblySyntax::Masm, Some(AssemblySyntax::Masm)))
}

pub(super) open spec fn placement_result(
    sources: Seq<Source>,
    places: Seq<Place>,
    actions: Seq<BuildAction>,
    violations: Seq<StandardViolation>,
    tools: ResolvedToolchain,
    assembler: Option<AssemblySyntax>,
    first: Option<usize>,
) -> bool {
    match first {
        None => sources.len() <= places.len() && forall|i: int|
            #![trigger places[i]]
            #![trigger accounted(sources, places, actions, violations, tools, assembler, i)]
            0 <= i < sources.len() ==> {
                &&& accounted(sources, places, actions, violations, tools, assembler, i)
                &&& (places[i] is Unassembled && violations.len() > 0)
                    || planned(sources[i].1, actions)
            },
        Some(first) => {
            &&& first < sources.len()
            &&& !accounted(sources, places, actions, violations, tools, assembler, first as int)
            &&& forall|i: int| 0 <= i < first ==>
                #[trigger] accounted(sources, places, actions, violations, tools, assembler, i)
        },
    }
}

pub(super) open spec fn from_dir(item: Source, dir: &Utf8Path, path: &Utf8PathBuf) -> bool {
    &&& item.0 == crate::trusted::borrowed(path)
    &&& path_text(item.1) == crate::trusted::joined_text(dir, *path)
}

/// Each occurrence, in order, including paths in both directories.
pub(super) open spec fn requested(
    sources: Seq<Source>,
    declared: Seq<&Utf8PathBuf>,
    reported: Option<&BuildScriptOutput>,
    dirs: (&Utf8Path, &Utf8Path),
) -> bool {
    let generated = match reported { Some(report) => report.sources@, None => Seq::empty() };
    &&& sources.len() == declared.len() + generated.len()
    &&& forall|i: int| 0 <= i < declared.len() ==>
        from_dir(#[trigger] sources[i], dirs.0, declared[i])
    &&& forall|i: int| 0 <= i < generated.len() ==>
        from_dir(#[trigger] sources[declared.len() + i], dirs.1, &generated[i])
}

fn map_sources<I: Iterator, T, F: FnMut(I::Item) -> T>(iter: I, f: F) -> (values: Vec<T>)
    requires forall|x: I::Item| #[trigger] f.requires((x,)),
    ensures
        iter.obeys_prophetic_iter_laws() ==> {
            &&& values@.len() == iter.remaining().len()
            &&& forall|i: int| 0 <= i < values@.len() ==>
                f.ensures((iter.remaining()[i],), #[trigger] values@[i])
        },
{
    iter.map(f).collect()
}

/// Paths required by one target, independent of the objects the planner
/// prepared. Script entries count even when their spelling repeats a
/// declaration: their directory is the script's output directory.
pub open spec fn requested_paths(
    declared: (Seq<Utf8PathBuf>, Seq<ConditionalSources>, TargetPlatform),
    reported: Option<&BuildScriptOutput>,
    dirs: (&Utf8Path, &Utf8Path),
) -> Seq<Seq<char>> {
    let manifest = declared.0.as_ref() + matching_sources(declared.1, 0, declared.2);
    let generated = match reported { Some(report) => report.sources@, None => Seq::empty() };
    manifest.map_values(|path: &Utf8PathBuf| crate::trusted::joined_text(dirs.0, *path))
        + generated.map_values(|path: Utf8PathBuf| crate::trusted::joined_text(dirs.1, path))
}

pub open spec fn planned_path(path: Seq<char>, actions: Seq<BuildAction>) -> bool {
    exists|source: Utf8PathBuf| path_text(source) == path && #[trigger] planned(source, actions)
}

/// Every occurrence has a compile or assembly and a consuming archive
/// or link within the same target. This does not require distinct objects.
pub open spec fn planned_paths(paths: Seq<Seq<char>>, actions: Seq<BuildAction>) -> bool {
    forall|i: int| 0 <= i < paths.len() ==> planned_path(#[trigger] paths[i], actions)
}

/// Check the manifest's unconditional and matching conditional sources,
/// then the script's report, against this target's actions. The manifest
/// parser restricts source conditions to platform predicates.
pub(super) fn check_manifest_sources<'a>(
    declared: (&'a [Utf8PathBuf], &'a [ConditionalSources], &'a TargetPlatform),
    reported: Option<&'a BuildScriptOutput>,
    dirs: (&Utf8Path, &Utf8Path),
    places: &[Place],
    graph: (&[BuildAction], &[StandardViolation]),
    tools: &ResolvedToolchain,
    assembler: Option<AssemblySyntax>,
) -> (first: Option<usize>)
    ensures
        platform_rows(declared.1@) && first is None && graph.1@.len() == 0 ==>
            planned_paths(
                requested_paths((declared.0@, declared.1@, *declared.2), reported, dirs), graph.0@,
            ),
        platform_rows(declared.1@) ==> exists|sources: Seq<Source>| {
            &&& #[trigger] requested(
                sources, declared.0@.as_ref() + matching_sources(declared.1@, 0, *declared.2),
                reported, dirs,
            )
            &&& placement_result(sources, places@, graph.0@, graph.1@, *tools, assembler, first)
        },
{
    let paths = Sources::new(declared.0, declared.1, declared.2);
    let first = check_sources(paths, reported, dirs, places, graph, tools, assembler);
    proof {
        if platform_rows(declared.1@) && first is None && graph.1@.len() == 0 {
            let manifest = declared.0@.as_ref() + matching_sources(declared.1@, 0, *declared.2);
            let sources = choose|sources: Seq<Source>|
                #[trigger] requested(sources, manifest, reported, dirs)
                    && placement_result(sources, places@, graph.0@, graph.1@, *tools, assembler, first);
            let needed = requested_paths((declared.0@, declared.1@, *declared.2), reported, dirs);
            assert forall|i: int| 0 <= i < needed.len() implies
                planned_path(#[trigger] needed[i], graph.0@) by {
                if i < manifest.len() {
                    assert(from_dir(sources[i], dirs.0, manifest[i]));
                } else if let Some(report) = reported {
                    let j = i - manifest.len();
                    assert(from_dir(sources[manifest.len() + j], dirs.1, &report.sources@[j]));
                }
                assert(path_text(sources[i].1) == needed[i]);
                assert(accounted(sources, places@, graph.0@, graph.1@, *tools, assembler, i));
                assert(planned(sources[i].1, graph.0@));
            }
        }
    }
    first
}

/// Check a fresh enumeration, independent of the prepared objects.
/// The manifest iterator obeys the iterator laws for platform-only rows.
pub(super) fn check_sources<'a, I: Iterator<Item = &'a Utf8PathBuf>>(
    declared: I,
    reported: Option<&'a BuildScriptOutput>,
    dirs: (&Utf8Path, &Utf8Path),
    places: &[Place],
    graph: (&[BuildAction], &[StandardViolation]),
    tools: &ResolvedToolchain,
    assembler: Option<AssemblySyntax>,
) -> (first: Option<usize>)
    ensures
        declared.obeys_prophetic_iter_laws() ==> exists|sources: Seq<Source>| {
            &&& #[trigger] requested(sources, declared.remaining(), reported, dirs)
            &&& placement_result(sources, places@, graph.0@, graph.1@, *tools, assembler, first)
        },
{
    let mut sources = map_sources(declared, |path: &'a Utf8PathBuf| -> (item: Source<'a>)
        ensures from_dir(item, dirs.0, path),
    {
        (path.as_path(), crate::trusted::join(dirs.0, path))
    });
    if let Some(report) = reported {
        let ghost base = sources@;
        for path in iter: &report.sources
            invariant
                sources@.len() == base.len() + iter.index(),
                forall|i: int| 0 <= i < base.len() ==> #[trigger] sources@[i] == base[i],
                forall|i: int| 0 <= i < iter.index() ==> from_dir(
                    #[trigger] sources@[base.len() + i], dirs.1, &report.sources@[i],
                ),
        {
            sources.push((path.as_path(), crate::trusted::join(dirs.1, path)));
        }
    }
    let first = first_unplaced(&sources, places, graph.0, graph.1, tools, assembler);
    proof {
        if declared.obeys_prophetic_iter_laws() {
            assert(requested(sources@, declared.remaining(), reported, dirs));
        }
    }
    first
}

/// The first unplaced source, if any. An unknown suffix never counts
/// as a toolchain exception.
pub(super) fn first_unplaced(
    sources: &[Source],
    places: &[Place],
    actions: &[BuildAction],
    violations: &[StandardViolation],
    tools: &ResolvedToolchain,
    assembler: Option<AssemblySyntax>,
) -> (first: Option<usize>)
    ensures
        placement_result(sources@, places@, actions@, violations@, *tools, assembler, first),
{
    let mut i = 0;
    while i < sources.len()
        invariant
            i <= sources.len(),
            i <= places.len(),
            forall|j: int| 0 <= j < i ==>
                #[trigger] accounted(sources@, places@, actions@, violations@, *tools, assembler, j),
        decreases sources.len() - i,
    {
        if i >= places.len() {
            return Some(i);
        }
        let Some(kind) = classify(sources[i].0) else {
            return Some(i);
        };
        let source = &sources[i].1;
        let right = match places[i] {
            Place::Missing => false,
            Place::Unassembled { violation } => match kind {
                SourceKind::Assemble(syntax) => !supported(syntax, assembler)
                    && violation < violations.len()
                    && matches!(&violations[violation].error,
                        PlannedStandardError::AssemblyNeedsToolchain { path, .. }
                            if path_str(path) == path_str(source)),
                SourceKind::Compile { .. } => false,
            },
            Place::At { action, input } => action < actions.len() && match inputs(
                &actions[actions.len() - 1],
            ) {
                Some(taken_in) => input < taken_in.len() && match (kind, &actions[action]) {
                    (SourceKind::Compile { language, importable }, BuildAction::Compile(c)) =>
                        matches!(c.mode, CompileMode::Object)
                        && matches!(compile_dispatch(language, tools),
                            Ok(dispatch) if path_str(dispatch.driver) == path_str(&c.compiler))
                        && matches!((language, c.standard.language()),
                            (SourceLanguage::C, SourceLanguage::C) |
                            (SourceLanguage::Cxx, SourceLanguage::Cxx))
                        && (matches!(language, SourceLanguage::Cxx) || c.modules.is_none())
                        && importable == matches!(&c.modules, Some(m) if m.interface.is_some())
                        && path_str(&c.source) == path_str(source)
                        && path_str(&taken_in[input]) == path_str(&c.object),
                    (SourceKind::Assemble(syntax), BuildAction::Assemble(a)) =>
                        supported(syntax, assembler)
                        && path_str(&a.source) == path_str(source)
                        && path_str(&taken_in[input]) == path_str(&a.object),
                    _ => false,
                },
                None => false,
            },
        };
        if !right {
            return Some(i);
        }
        proof {
            assert(actions@.len() > 0 ==> actions@.last() == actions@[actions@.len() - 1]);
        }
        i += 1;
    }
    proof {
        assert forall|i: int| 0 <= i < sources@.len() implies
            (#[trigger] places@[i] is Unassembled && violations@.len() > 0)
                || planned(sources@[i].1, actions@) by {
            assert(accounted(sources@, places@, actions@, violations@, *tools, assembler, i));
            if let Place::At { action, input } = places@[i] {
                assert(placed_at(sources@[i].1, actions@, action as int, input as int));
            }
        }
    }
    None
}

} // verus!

#[cfg(test)]
mod tests {
    use cabin_driver::{ArchiveAction, AssembleAction};

    use super::*;

    #[test]
    fn clang_cl_keeps_the_declared_order_while_cl_takes_the_highest_arch() {
        use InstructionSet::{Avx, Avx2, Avx512f, Avx512vl, Fma, Sse41};
        use SourceLanguage::{C, Cxx};

        let platform = TargetPlatform::from_triple("x86_64-pc-windows-msvc").unwrap();
        let declared = vec![Avx2, Sse41, Avx, Sse41];
        let sets = |language, generated| {
            instruction_sets(
                &platform,
                Dialect::Msvc,
                &[C],
                language,
                generated,
                Some(&declared),
            )
        };
        assert_eq!(sets(C, false), declared);
        assert_eq!(sets(Cxx, false), [Avx2]);
        assert_eq!(
            instruction_sets(
                &platform,
                Dialect::Msvc,
                &[],
                Cxx,
                false,
                Some(&vec![Fma, Avx512vl, Avx2]),
            ),
            [Avx512f]
        );
        assert!(sets(C, true).is_empty());
        assert!(sets(Cxx, true).is_empty());
    }

    fn assemble(source: &str, object: &str) -> BuildAction {
        BuildAction::Assemble(AssembleAction {
            assembler: "as".into(),
            target: None,
            sysroot: None,
            source: source.into(),
            object: object.into(),
            depfile: None,
            include_dirs: Vec::new(),
            defines: Vec::new(),
            pic: false,
            description: String::new(),
        })
    }

    fn archive(inputs: &[&str]) -> BuildAction {
        BuildAction::Archive(ArchiveAction {
            archiver: "ar".into(),
            windows_rsp_quoting: false,
            output: "lib.a".into(),
            inputs: inputs.iter().map(Utf8PathBuf::from).collect(),
            description: String::new(),
        })
    }

    #[test]
    fn a_c_source_cannot_be_assembled_or_skipped() {
        let tools = super::super::tests::toolchain_with_cc();
        let sources = [(Utf8Path::new("a.c"), "src/a.c".into())];
        let actions = [assemble("src/a.c", "a.o"), archive(&["a.o"])];
        let placed = [Place::At {
            action: 0,
            input: 0,
        }];
        assert_eq!(
            first_unplaced(
                &sources,
                &placed,
                &actions,
                &[],
                &tools,
                Some(AssemblySyntax::Gnu)
            ),
            Some(0)
        );
        assert_eq!(
            first_unplaced(
                &sources,
                &[Place::Unassembled { violation: 0 }],
                &actions,
                &[],
                &tools,
                None
            ),
            Some(0)
        );
    }

    #[test]
    fn skipping_assembly_needs_a_refusal_for_that_source() {
        let tools = super::super::tests::toolchain_with_cc();
        let sources = [
            (Utf8Path::new("a.S"), "src/a.S".into()),
            (Utf8Path::new("b.S"), "src/b.S".into()),
        ];
        let places = [0, 1].map(|violation| Place::Unassembled { violation });
        let mut violations = ["a", "b"].map(|name| StandardViolation {
            object: format!("{name}.o").into(),
            error: PlannedStandardError::AssemblyNeedsToolchain {
                target: "lib".into(),
                path: format!("src/{name}.S").into(),
                syntax: "GNU",
                needs: "a GCC or Clang toolchain",
            },
        });
        let check = |errors: &[StandardViolation], assembler| {
            first_unplaced(&sources, &places, &[], errors, &tools, assembler)
        };
        assert_eq!(check(&violations, None), None);
        assert_eq!(check(&violations, Some(AssemblySyntax::Gnu)), Some(0));
        assert_eq!(check(&violations[..1], None), Some(1));
        violations.swap(0, 1);
        assert_eq!(check(&violations, None), Some(0));
    }

    #[test]
    fn a_source_is_placed_only_where_its_object_is_made_and_taken_in() {
        let tools = super::super::tests::toolchain_with_cc();
        let sources = [
            (Utf8Path::new("a.S"), "a.S".into()),
            (Utf8Path::new("b.S"), "b.S".into()),
        ];
        let gnu = Some(AssemblySyntax::Gnu);
        let actions = [
            assemble("a.S", "a.o"),
            assemble("b.S", "b.o"),
            archive(&["a.o", "b.o"]),
        ];
        let at = |action, input| Place::At { action, input };
        let unplaced =
            |places: [Place; 2]| first_unplaced(&sources, &places, &actions, &[], &tools, gnu);

        assert_eq!(unplaced([at(0, 0), at(1, 1)]), None);
        assert_eq!(
            unplaced([at(0, 0), Place::Unassembled { violation: 0 }]),
            Some(1)
        );
        assert_eq!(
            first_unplaced(&sources, &[at(0, 0), at(1, 1)], &actions, &[], &tools, None),
            Some(0)
        );
        assert_eq!(unplaced([at(0, 0), Place::Missing]), Some(1));
        // Another source's action, and another object's input.
        assert_eq!(unplaced([at(1, 1), at(1, 1)]), Some(0));
        assert_eq!(unplaced([at(0, 0), at(1, 0)]), Some(1));
        assert_eq!(
            first_unplaced(&sources, &[at(0, 0)], &actions, &[], &tools, gnu),
            Some(1)
        );
        // The last action is no archive and no link.
        assert_eq!(
            first_unplaced(&sources, &[at(0, 0)], &actions[..2], &[], &tools, gnu),
            Some(0)
        );
        // An object under another spelling is another file to Ninja.
        let respelled = [assemble("a.S", "obj/a.o"), archive(&["obj/./a.o"])];
        assert_eq!(
            first_unplaced(&sources[..1], &[at(0, 0)], &respelled, &[], &tools, gnu),
            Some(0)
        );
    }
}
