//! The compile or assembly of one source, as verified code (`cargo
//! verify`): which part of the request, the target and its interface
//! each field of the action takes.

#[cfg(verus_only)]
use cabin_core::language_standard::standard_for;
use cabin_core::{
    LanguageStandard, ResolvedLanguageStandards, ResolvedProfileFlags, SourceLanguage, Target,
    effective_c, effective_cxx,
};
#[cfg(verus_only)]
use cabin_driver::path_text;
use cabin_driver::{AssembleAction, CompileAction, CompileArguments, CompileMode, path_str};
use camino::Utf8PathBuf;
use vstd::prelude::*;

use super::PlanRequest;
#[cfg(verus_only)]
use super::lowering::compiler_path;
use super::lowering::{CompileDispatchError, compile_dispatch, depfile_path};
use super::settings::extra_flags;
#[cfg(verus_only)]
use super::settings::package_flags;
#[cfg(verus_only)]
use super::sources::is_objective_c;
use super::sources::{float_store, objc_arc};
use super::{PreparedAssembly, PreparedSource};
#[cfg(verus_only)]
use crate::trusted::borrowed;

verus! {

/// What the compiles of one target have in common beyond its manifest
/// entry.
pub(super) struct Common<'a> {
    /// The flags of its package, or of the build script it is.
    pub(super) package: Option<&'a ResolvedProfileFlags>,
    /// The standards of its package, or of the build script it is.
    pub(super) standards: ResolvedLanguageStandards,
    pub(super) include_dirs: &'a Vec<Utf8PathBuf>,
    pub(super) system_include_dirs: &'a Vec<Utf8PathBuf>,
    pub(super) defines: &'a Vec<String>,
    /// What the system-supplied targets it sees ask of its compiles.
    pub(super) provider_flags: &'a Vec<String>,
    pub(super) gnu_extensions: bool,
    /// Whether a shared library or a plugin links its objects.
    pub(super) pic: bool,
    pub(super) dynamic_runtime: bool,
}

pub(super) enum Refusal {
    Compiler(CompileDispatchError),
    /// Neither the target nor its package sets one for the language.
    Standard,
}

/// `action` compiles `source` of `target`. The planner adds modules, header
/// units, a precompiled header and the empty `-imacros` of a compile
/// without one, and the files its flags name. It says whether Clang writes
/// the depfile, and can drop the compiler wrapper.
pub(super) open spec fn compiles(
    action: CompileAction, request: &PlanRequest, target: &Target, common: &Common,
    source: &PreparedSource, standard: LanguageStandard,
) -> bool {
    let arguments = action.arguments;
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
    &&& arguments.extra_flags.deep_view() == package_flags(common.package, source.language)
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
    request: &PlanRequest<'_>, target: &Target, common: &Common<'_>, source: &PreparedSource,
) -> (result: Result<CompileAction, Refusal>)
    ensures
        ({
            let standard = standard_for(common.standards, *target, source.language);
            match result {
                Ok(action) => standard matches Some(standard)
                    && compiles(action, request, target, common, source, standard),
                Err(Refusal::Compiler(missing)) => {
                    &&& compiler_path(source.language, *request.toolchain) is None
                    &&& missing is MissingCCompiler <==> source.language is C
                },
                Err(Refusal::Standard) => standard is None
                    && compiler_path(source.language, *request.toolchain) is Some,
            }
        }),
{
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
            extra_flags: extra_flags(common.package, source.language),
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
    action: AssembleAction, request: &PlanRequest, common: &Common, source: &PreparedAssembly,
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
    ensures assembles(action, request, common, source, assembler),
{
    let mut include_dirs = common.include_dirs.clone();
    include_dirs.extend_from_slice(common.system_include_dirs);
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
