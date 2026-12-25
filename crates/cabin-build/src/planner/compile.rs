//! The compile or assembly of one source, as verified code (`cargo
//! verify`): which part of the request, the target and its interface
//! each field of the action takes.

#[cfg(verus_only)]
use cabin_core::language_standard::standard_for;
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
use super::{PlanRequest, TargetId, settings};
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
    /// The target's own folders and what its dependencies offer it.
    pub(super) interface: Interface,
}

pub(super) struct Interface {
    pub(super) user: Vec<Utf8PathBuf>,
    pub(super) system: Vec<Utf8PathBuf>,
    pub(super) defines: Vec<String>,
    /// What the system-supplied targets it sees ask of its compiles.
    pub(super) args: Vec<String>,
}

/// What the compiles of one target have in common.
pub(super) struct Common<'a> {
    pub(super) target: &'a Target,
    pub(super) unit: Unit<'a>,
    pub(super) dirs: (&'a Utf8Path, Utf8PathBuf),
    /// The standards of its package, or of the build script it is.
    pub(super) standards: ResolvedLanguageStandards,
    pub(super) include_dirs: Vec<Utf8PathBuf>,
    pub(super) system_include_dirs: Vec<Utf8PathBuf>,
    pub(super) defines: Vec<String>,
    pub(super) provider_flags: Vec<String>,
    pub(super) gnu_extensions: bool,
    pub(super) pic: bool,
    pub(super) dynamic_runtime: bool,
}

/// `common` puts together what the request says of the target `id`, its
/// manifest entry `target`, and `given`. An MSVC toolchain that predates
/// `/external:I` cannot tell system folders. `if-available` asks for GNU
/// extensions where the dialect has them.
pub(super) open spec fn puts_together(
    common: Common, request: &PlanRequest, id: TargetId, target: &Target, given: Given,
) -> bool {
    let (reported, package) = (common.unit.reported, common.unit.flags);
    let of_script = match reported { Some(output) => output.defines.deep_view(), None => Seq::empty() };
    let (macros, folders) = match package {
        Some(flags) => (flags.defines.deep_view(), flags.include_dirs@),
        None => (Seq::empty(), Seq::empty()),
    };
    &&& says(common.unit, request, id)
    &&& common.target == target
    &&& common.dirs == given.dirs
    &&& common.standards == match common.unit.standards {
        Some(standards) => standards,
        None => given.script_standards,
    }
    &&& gathers(
        (common.include_dirs@, common.system_include_dirs@), given.interface.user@, given.interface.system@,
        given.dirs.0, folders, !(request.dialect is Msvc) || request.msvc_external_includes,
    )
    &&& common.defines.deep_view() == over(
        over(target.defines.deep_view() + of_script, macros), given.interface.defines.deep_view(),
    )
    &&& common.provider_flags == given.interface.args
    &&& common.gnu_extensions == match (target.language.gnu_extensions, given.language.gnu_extensions) {
        (Some(value), _) | (None, Some(value)) =>
            value is On || value is IfAvailable && request.dialect is GnuLike,
        (None, None) => false,
    }
    &&& common.pic == given.pic && common.dynamic_runtime == given.dynamic_runtime
}

pub(super) fn common<'a>(
    request: &PlanRequest<'a>, id: &TargetId, target: &'a Target, given: Given<'a>,
) -> (common: Common<'a>)
    ensures puts_together(common, request, *id, target, given),
{
    let unit = unit(request, id);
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
    let interface = given.interface;
    let (include_dirs, system_include_dirs) =
        settings::folders(interface.user, interface.system, given.dirs.0, folders, marks_system);
    Common {
        target,
        dirs: given.dirs,
        standards: match unit.standards {
            Some(standards) => standards,
            None => given.script_standards,
        },
        include_dirs,
        system_include_dirs,
        defines: settings::macros(target.defines.clone(), of_script, macros, &interface.defines),
        provider_flags: interface.args,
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
    &&& compiler_path(source.language, *request.toolchain) == Some(action.compiler)
    &&& action.depfile matches Some(path) && path_text(path) == path_text(source.object) + ".d"@
    &&& action.description@ == (if source.language is C { "CC"@ } else { "CXX"@ }) + " "@
        + path_text(source.object)
    &&& action.header_units@.len() == 0
    &&& action.flag_files@.len() == 0
    &&& arguments.include_dirs@ == common.include_dirs@
    &&& arguments.system_include_dirs@ == common.system_include_dirs@
    &&& arguments.defines.deep_view() == common.defines.deep_view()
    &&& arguments.provider_flags.deep_view() == common.provider_flags.deep_view()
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
            include_dirs: common.include_dirs.clone(),
            system_include_dirs: common.system_include_dirs.clone(),
            defines: common.defines.clone(),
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
            provider_flags: common.provider_flags.clone(),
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

/// `action` assembles `source`. Its flags are the target's folders and
/// macros alone. An assembler cannot tell system folders, so it searches
/// them last.
pub(super) open spec fn assembles(
    action: AssembleAction, request: &PlanRequest, common: Common, source: PreparedAssembly,
    assembler: Utf8PathBuf,
) -> bool {
    &&& action.depfile matches Some(path) && path_text(path) == path_text(source.object) + ".d"@
    &&& action.description@ == "AS"@ + " "@ + path_text(source.object)
    &&& action.include_dirs@ == common.include_dirs@ + common.system_include_dirs@
    &&& action.defines.deep_view() == common.defines.deep_view()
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
    let mut include_dirs = common.include_dirs.clone();
    include_dirs.extend_from_slice(&common.system_include_dirs);
    assert(include_dirs@ =~= common.include_dirs@ + common.system_include_dirs@);
    AssembleAction {
        assembler,
        target: request.clang_target.clone(),
        sysroot: request.sysroot.clone(),
        source: source.abs_source.clone(),
        object: source.object.clone(),
        depfile: Some(depfile_path(&source.object)),
        include_dirs,
        defines: common.defines.clone(),
        pic: common.pic,
        description: described("AS", &source.object),
    }
}

} // verus!
