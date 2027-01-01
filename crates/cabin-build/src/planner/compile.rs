//! The compile or assembly of one source, as verified code (`cargo
//! verify`): which part of the request, the target and its interface
//! each field of the action takes.

#[cfg(verus_only)]
use cabin_core::language_standard::standard_for;
use cabin_core::standard_compatibility::sees;
use cabin_core::{
    GnuExtensions, LanguageStandard, LanguageStandardSettings, ResolvedLanguageStandards,
    SourceLanguage, Target, effective_c, effective_cxx, effective_gnu_extensions,
};
#[cfg(verus_only)]
use cabin_driver::path_text;
use cabin_driver::{
    AssembleAction, CompileAction, CompileArguments, CompileMode, Dialect, path_str,
};
use camino::{Utf8Path, Utf8PathBuf};
use vstd::prelude::*;

#[cfg(verus_only)]
use super::lowering::compiler_path;
use super::lowering::{CompileDispatchError, compile_dispatch, depfile_path};
#[cfg(verus_only)]
use super::settings::{gathers, over, package_flags};
#[cfg(verus_only)]
use super::sources::is_objective_c;
use super::sources::{float_store, objc_arc};
#[cfg(verus_only)]
use super::unit::says;
use super::unit::{Unit, unit};
use super::{PlanRequest, TargetDepEdge, TargetId, settings};
use super::{PreparedAssembly, PreparedSource};
#[cfg(verus_only)]
use crate::trusted::borrowed;

verus! {

/// What the plan has to find out about a target that the request does not
/// hold under its id.
pub(super) struct Given<'a> {
    /// The language settings of its package.
    pub(super) language: &'a LanguageStandardSettings,
    /// The directories of its package's manifest and of what the package's
    /// build script generated.
    pub(super) dirs: (&'a Utf8Path, Utf8PathBuf),
    /// The standards of a build script. Its package sets none for it.
    pub(super) script_standards: ResolvedLanguageStandards,
    /// Whether a shared library or a plugin links its objects.
    pub(super) pic: bool,
    pub(super) dynamic_runtime: bool,
    pub(super) interfaces: ByReader<Interface>,
}

/// What sources receive of the dependencies they see, after the folders of
/// their own target.  Lists are in the order the dependencies are visited.
pub(super) struct Interface {
    /// The target's own include dirs plus those contributed by
    /// local dependency targets - code the user owns.
    pub(super) user: Vec<Utf8PathBuf>,
    /// Include dirs contributed by third-party dependency targets:
    /// extracted registry packages.  Their headers are upstream code
    /// the user cannot fix, so compiles mark them as system search
    /// paths.
    pub(super) system: Vec<Utf8PathBuf>,
    /// The dependencies' `interface-defines`.
    pub(super) defines: Vec<String>,
    /// The system-supplied targets' compile arguments.
    pub(super) args: Vec<String>,
    /// The library-like dependency targets.
    pub(super) visible: Vec<TargetId>,
}

/// What a target has for its sources, which can differ by language: an edge
/// can leave one out ([`cabin_core::standard_compatibility::left_out`]).
/// Which languages have their own ([`has_own_interface`]) and which part a
/// source reads ([`part`]) is proven. That an interface holds what its
/// readers see, and which one the planner asks about modules and standards,
/// is not, since Verus has no model of the package graph:
/// `a_library_is_seen_by_the_language_it_is_offered_to`,
/// `an_unchecked_edge_leaves_no_language_out`,
/// `a_library_not_offered_to_cxx_offers_no_module` and
/// `a_language_does_not_reach_past_a_library_it_does_not_see` test it.
pub(super) struct ByReader<T> {
    /// For assembly, and for a language without its own.
    pub(super) all: T,
    pub(super) c: Option<T>,
    pub(super) cxx: Option<T>,
}

/// What `parts` has for a source in `language`, `None` for assembly.
pub(super) open spec fn part_for<T>(parts: ByReader<T>, language: Option<SourceLanguage>) -> T {
    match (language, parts.c, parts.cxx) {
        (Some(SourceLanguage::C), Some(c), _) => c,
        (Some(SourceLanguage::Cxx), _, Some(cxx)) => cxx,
        _ => parts.all,
    }
}

pub(super) fn part<T>(parts: &ByReader<T>, language: Option<SourceLanguage>) -> (part: &T)
    ensures *part == part_for(*parts, language),
{
    match (language, &parts.c, &parts.cxx) {
        (Some(SourceLanguage::C), Some(c), _) => c,
        (Some(SourceLanguage::Cxx), _, Some(cxx)) => cxx,
        _ => &parts.all,
    }
}

/// Whether the sources of `language` need an interface of their own: an
/// edge of their target leaves them out.
pub(super) fn has_own_interface(edges: &[TargetDepEdge], language: SourceLanguage) -> (own: bool)
    ensures own == exists|i: int| 0 <= i < edges@.len() && (#[trigger] edges@[i]).left_out == Some(language),
{
    for edge in it: edges
        invariant forall|i: int| 0 <= i < it.index() ==> (#[trigger] edges@[i]).left_out != Some(language),
    {
        assert(edges@[it.index() as int] == *edge);
        if !sees(Some(language), edge.left_out) {
            return true;
        }
    }
    false
}

/// What sources that see one interface share.
pub(super) struct Shared {
    pub(super) include_dirs: Vec<Utf8PathBuf>,
    pub(super) system_include_dirs: Vec<Utf8PathBuf>,
    pub(super) defines: Vec<String>,
    pub(super) provider_flags: Vec<String>,
}

/// What the compiles of one target have in common.
pub(super) struct Common<'a> {
    pub(super) target: &'a Target,
    pub(super) unit: Unit<'a>,
    pub(super) dirs: (&'a Utf8Path, Utf8PathBuf),
    /// The standards of its package, or of the build script it is.
    pub(super) standards: ResolvedLanguageStandards,
    pub(super) shared: ByReader<Shared>,
    pub(super) gnu_extensions: bool,
    pub(super) pic: bool,
    pub(super) dynamic_runtime: bool,
}

/// `shared` adds to `interface` the folders of the target's package, whose
/// manifest is in `root`, and the macros of the target, of its build script
/// and of its package. An MSVC toolchain that predates `/external:I` cannot
/// tell system folders.
pub(super) open spec fn shares(
    shared: Shared, interface: Interface, request: &PlanRequest, unit: Unit, target: &Target, root: &Utf8Path,
) -> bool {
    let of_script = match unit.reported { Some(output) => output.defines.deep_view(), None => Seq::empty() };
    let (macros, folders) = match unit.flags {
        Some(flags) => (flags.defines.deep_view(), flags.include_dirs@),
        None => (Seq::empty(), Seq::empty()),
    };
    &&& gathers(
        (shared.include_dirs@, shared.system_include_dirs@), interface.user@, interface.system@, root, folders,
        !(request.dialect is Msvc) || request.msvc_external_includes,
    )
    &&& shared.defines.deep_view() == over(
        over(target.defines.deep_view() + of_script, macros), interface.defines.deep_view(),
    )
    &&& shared.provider_flags == interface.args
}

fn shared(
    interface: Interface, request: &PlanRequest<'_>, unit: &Unit<'_>, target: &Target, root: &Utf8Path,
) -> (shared: Shared)
    ensures shares(shared, interface, request, *unit, target, root),
{
    let none: &[String] = &[];
    let of_script = match unit.reported { Some(output) => output.defines.as_slice(), None => none };
    let (macros, folders): (&[String], &[Utf8PathBuf]) = match unit.flags {
        Some(flags) => (&flags.defines, &flags.include_dirs),
        None => (none, &[]),
    };
    assert(none.deep_view() =~= Seq::empty());
    assert(unit.flags is None ==> folders@ =~= Seq::empty());
    assert(target.defines.deep_view() + none.deep_view() =~= target.defines.deep_view());
    let marks_system = !matches!(request.dialect, Dialect::Msvc) || request.msvc_external_includes;
    let (include_dirs, system_include_dirs) =
        settings::folders(interface.user, interface.system, root, folders, marks_system);
    Shared {
        include_dirs,
        system_include_dirs,
        defines: settings::macros(target.defines.clone(), of_script, macros, &interface.defines),
        provider_flags: interface.args,
    }
}

/// `common` puts together what the request says of the target `id`, its
/// manifest entry `target`, and `given`. `if-available` asks for GNU
/// extensions where the dialect has them.
pub(super) open spec fn puts_together(
    common: Common, request: &PlanRequest, id: TargetId, target: &Target, given: Given,
) -> bool {
    &&& says(common.unit, request, id)
    &&& common.target == target
    &&& common.dirs == given.dirs
    &&& common.standards == match common.unit.standards {
        Some(standards) => standards,
        None => given.script_standards,
    }
    &&& forall|language: Option<SourceLanguage>| shares(
        #[trigger] part_for(common.shared, language), part_for(given.interfaces, language), request, common.unit,
        target, given.dirs.0,
    )
    &&& common.gnu_extensions == match (target.language.gnu_extensions, given.language.gnu_extensions) {
        (Some(value), _) | (None, Some(value)) =>
            value is On || value is IfAvailable && request.dialect is GnuLike,
        (None, None) => false,
    }
    &&& common.pic == given.pic && common.dynamic_runtime == given.dynamic_runtime
}

#[allow(clippy::manual_map, reason = "the proof does not see through a closure")]
pub(super) fn common<'a>(
    request: &PlanRequest<'a>, id: &TargetId, target: &'a Target, given: Given<'a>,
) -> (common: Common<'a>)
    ensures puts_together(common, request, *id, target, given),
{
    let unit = unit(request, id);
    let root = given.dirs.0;
    let interfaces = given.interfaces;
    Common {
        target,
        dirs: given.dirs,
        standards: match unit.standards {
            Some(standards) => standards,
            None => given.script_standards,
        },
        shared: ByReader {
            all: shared(interfaces.all, request, &unit, target, root),
            c: match interfaces.c { Some(c) => Some(shared(c, request, &unit, target, root)), None => None },
            cxx: match interfaces.cxx { Some(cxx) => Some(shared(cxx, request, &unit, target, root)), None => None },
        },
        // `true` stays requested on the MSVC dialect, where the planner
        // refuses it.
        gnu_extensions: match effective_gnu_extensions(given.language, target) {
            GnuExtensions::Off => false,
            GnuExtensions::On => true,
            GnuExtensions::IfAvailable => matches!(request.dialect, Dialect::GnuLike),
        },
        pic: given.pic,
        dynamic_runtime: given.dynamic_runtime,
        unit,
    }
}

pub(super) enum Refusal {
    Compiler(CompileDispatchError),
    /// Neither the target nor its package sets one for the language.
    Standard,
}

/// `action` compiles `source`. The planner adds modules, header
/// units, a precompiled header and the empty `-imacros` of a compile
/// without one, and the files its flags name. It says whether Clang writes
/// the depfile, and can drop the compiler wrapper.
pub(super) open spec fn compiles(
    action: CompileAction, request: &PlanRequest, common: Common, source: PreparedSource,
    standard: LanguageStandard,
) -> bool {
    let (arguments, target) = (action.arguments, common.target);
    let shared = part_for(common.shared, Some(source.language));
    &&& compiler_path(source.language, *request.toolchain) == Some(action.compiler)
    &&& action.depfile matches Some(path) && path_text(path) == path_text(source.object) + ".d"@
    &&& action.description@ == (if source.language is C { "CC"@ } else { "CXX"@ }) + " "@
        + path_text(source.object)
    &&& action.header_units@.len() == 0
    &&& action.flag_files@.len() == 0
    &&& arguments.include_dirs@ == shared.include_dirs@
    &&& arguments.system_include_dirs@ == shared.system_include_dirs@
    &&& arguments.defines.deep_view() == shared.defines.deep_view()
    &&& arguments.provider_flags.deep_view() == shared.provider_flags.deep_view()
    &&& arguments.instruction_sets@ == source.instruction_sets@
    &&& arguments.extra_flags.deep_view() == package_flags(common.unit.flags, source.language)
    &&& action == (CompileAction {
        standard,
        gnu_extensions: common.gnu_extensions,
        source: source.abs_source,
        object: source.object,
        mode: CompileMode::Object,
        depfile: action.depfile,
        clang_depfile: false,
        module_response: None,
        clang_cl: request.clang_cl@.contains(source.language),
        compiler: action.compiler,
        target: request.clang_target,
        sysroot: request.sysroot,
        compiler_wrapper: match request.compiler_wrapper {
            Some(wrapper) => Some(wrapper.path),
            None => None,
        },
        arguments: CompileArguments {
            opt_level: request.profile.opt_level,
            debug_info: request.profile.debug,
            define_ndebug: !request.profile.assertions,
            include_dirs: arguments.include_dirs,
            system_include_dirs: arguments.system_include_dirs,
            defines: arguments.defines,
            instruction_sets: arguments.instruction_sets,
            fp_contract: target.fp_contract,
            float_store: target.float_store && request.platform.arch@ == "x86"@
                && request.gcc@.contains(source.language),
            strict_aliasing: target.strict_aliasing,
            wrapv: target.wrapv,
            objc_arc: target.objc_arc && is_objective_c(borrowed(&source.abs_source)),
            pic: common.pic,
            dynamic_runtime: common.dynamic_runtime,
            zc_cplusplus: request.zc_cplusplus,
            enable_cxx_modules: false,
            provider_flags: arguments.provider_flags,
            extra_flags: arguments.extra_flags,
        },
        modules: None,
        header_units: action.header_units,
        header_map: None,
        pch: None,
        flag_files: action.flag_files,
        description: action.description,
    })
}

/// What Ninja shows while it makes `file`.
pub(super) fn described(tag: &str, file: &Utf8PathBuf) -> (description: String)
    ensures description@ == tag@ + " "@ + path_text(*file),
{
    let mut description = tag.to_owned();
    description.push(' ');
    description.push_str(path_str(file));
    proof {
        reveal_strlit(" ");
        assert(description@ =~= tag@ + " "@ + path_text(*file));
    }
    description
}

/// The compile of `source`, or what it lacks: first a compiler, then a
/// standard.
#[allow(clippy::manual_map, reason = "the proof does not see through a closure")]
pub(super) fn compile_action(
    request: &PlanRequest<'_>, common: &Common<'_>, source: &PreparedSource,
) -> (result: Result<CompileAction, Refusal>)
    ensures
        ({
            let standard = standard_for(common.standards, *common.target, source.language);
            match result {
                Ok(action) => standard matches Some(standard)
                    && compiles(action, request, *common, *source, standard),
                Err(Refusal::Compiler(missing)) => {
                    &&& compiler_path(source.language, *request.toolchain) is None
                    &&& missing is MissingCCompiler <==> source.language is C
                },
                Err(Refusal::Standard) => standard is None
                    && compiler_path(source.language, *request.toolchain) is Some,
            }
        }),
{
    let target = common.target;
    let shared = part(&common.shared, Some(source.language));
    let dispatch = match compile_dispatch(source.language, request.toolchain) {
        Ok(dispatch) => dispatch,
        Err(error) => return Err(Refusal::Compiler(error)),
    };
    let standard = match source.language {
        SourceLanguage::C => match effective_c(&common.standards, target) {
            Some(resolved) => LanguageStandard::C(resolved.standard),
            None => return Err(Refusal::Standard),
        },
        SourceLanguage::Cxx => match effective_cxx(&common.standards, target) {
            Some(resolved) => LanguageStandard::Cxx(resolved.standard),
            None => return Err(Refusal::Standard),
        },
    };
    let description = described(dispatch.description_tag, &source.object);
    let compiler_wrapper = match request.compiler_wrapper {
        Some(wrapper) => Some(wrapper.path.clone()),
        None => None,
    };
    let action = CompileAction {
        standard,
        gnu_extensions: common.gnu_extensions,
        source: source.abs_source.clone(),
        object: source.object.clone(),
        mode: CompileMode::Object,
        depfile: Some(depfile_path(&source.object)),
        clang_depfile: false,
        module_response: None,
        clang_cl: request.clang_cl.contains(&source.language),
        compiler: dispatch.driver.clone(),
        target: request.clang_target.clone(),
        sysroot: request.sysroot.clone(),
        compiler_wrapper,
        arguments: CompileArguments {
            opt_level: request.profile.opt_level,
            debug_info: request.profile.debug,
            define_ndebug: !request.profile.assertions,
            include_dirs: shared.include_dirs.clone(),
            system_include_dirs: shared.system_include_dirs.clone(),
            defines: shared.defines.clone(),
            instruction_sets: source.instruction_sets.clone(),
            fp_contract: target.fp_contract,
            float_store: float_store(
                target.float_store, &request.platform, &request.gcc, source.language,
            ),
            strict_aliasing: target.strict_aliasing,
            wrapv: target.wrapv,
            objc_arc: objc_arc(target.objc_arc, source.abs_source.as_path()),
            pic: common.pic,
            dynamic_runtime: common.dynamic_runtime,
            zc_cplusplus: request.zc_cplusplus,
            enable_cxx_modules: false,
            provider_flags: shared.provider_flags.clone(),
            extra_flags: settings::extra_flags(common.unit.flags, source.language),
        },
        modules: None,
        header_units: Vec::new(),
        header_map: None,
        pch: None,
        flag_files: Vec::new(),
        description,
    };
    Ok(action)
}

/// `action` assembles `source`. Of the flags that the target resolves to,
/// it gets the folders and the macros alone. [`AssembleAction`] has one
/// list of folders, so the system ones come last in it.
pub(super) open spec fn assembles(
    action: AssembleAction, request: &PlanRequest, common: Common, source: PreparedAssembly,
    assembler: Utf8PathBuf,
) -> bool {
    let shared = part_for(common.shared, None);
    &&& action.depfile matches Some(path) && path_text(path) == path_text(source.object) + ".d"@
    &&& action.description@ == "AS"@ + " "@ + path_text(source.object)
    &&& action.include_dirs@ == shared.include_dirs@ + shared.system_include_dirs@
    &&& action.defines.deep_view() == shared.defines.deep_view()
    &&& action == (AssembleAction {
        assembler,
        target: request.clang_target,
        sysroot: request.sysroot,
        source: source.abs_source,
        object: source.object,
        depfile: action.depfile,
        include_dirs: action.include_dirs,
        defines: action.defines,
        pic: common.pic,
        description: action.description,
    })
}

pub(super) fn assemble_action(
    request: &PlanRequest<'_>, common: &Common<'_>, source: &PreparedAssembly, assembler: Utf8PathBuf,
) -> (action: AssembleAction)
    ensures assembles(action, request, *common, *source, assembler),
{
    let shared = part(&common.shared, None);
    let mut include_dirs = shared.include_dirs.clone();
    include_dirs.extend_from_slice(&shared.system_include_dirs);
    assert(include_dirs@ =~= shared.include_dirs@ + shared.system_include_dirs@);
    AssembleAction {
        assembler,
        target: request.clang_target.clone(),
        sysroot: request.sysroot.clone(),
        source: source.abs_source.clone(),
        object: source.object.clone(),
        depfile: Some(depfile_path(&source.object)),
        include_dirs,
        defines: shared.defines.clone(),
        pic: common.pic,
        description: described("AS", &source.object),
    }
}

} // verus!
