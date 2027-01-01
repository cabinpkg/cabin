//! A build graph and its plain actions, for the tests of what reads one.

use std::collections::{BTreeMap, BTreeSet};

use cabin_core::{OptLevel, SourceLanguage};
use cabin_driver::{
    ArchiveAction, BuildAction, CompileAction, CompileArguments, CompileMode, Dialect, LinkAction,
};
use camino::Utf8PathBuf;

use crate::graph::BuildGraph;

pub(crate) fn compile(language: SourceLanguage, object: &str) -> BuildAction {
    let depfile = format!("{object}.d");
    let standard = match language {
        SourceLanguage::C => cabin_core::LanguageStandard::C(cabin_core::CStandard::C11),
        SourceLanguage::Cxx => cabin_core::LanguageStandard::Cxx(cabin_core::CxxStandard::Cxx17),
    };
    BuildAction::Compile(CompileAction {
        standard,
        gnu_extensions: false,
        source: Utf8PathBuf::from("/src/a.cc"),
        object: Utf8PathBuf::from(object),
        mode: CompileMode::Object,
        depfile: Some(Utf8PathBuf::from(depfile)),
        clang_depfile: false,
        module_response: None,
        clang_cl: false,
        compiler: Utf8PathBuf::from("/usr/bin/c++"),
        target: None,
        sysroot: None,
        compiler_wrapper: None,
        arguments: CompileArguments {
            opt_level: OptLevel::O0,
            debug_info: false,
            define_ndebug: false,
            include_dirs: vec![],
            system_include_dirs: vec![],
            defines: vec![],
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
            extra_flags: vec![],
        },
        modules: None,
        header_units: Vec::new(),
        header_map: None,
        pch: None,
        flag_files: Vec::new(),
        description: format!("CXX {object}"),
    })
}

pub(crate) fn archive(object_input: &str, lib: &str) -> BuildAction {
    BuildAction::Archive(ArchiveAction {
        archiver: Utf8PathBuf::from("/usr/bin/ar"),
        windows_rsp_quoting: false,
        output: Utf8PathBuf::from(lib),
        inputs: vec![Utf8PathBuf::from(object_input)],
        description: format!("AR {lib}"),
    })
}

pub(crate) fn link(object_input: &str, exe: &str) -> BuildAction {
    BuildAction::Link(LinkAction {
        linker: Utf8PathBuf::from("/usr/bin/c++"),
        clang_cl: false,
        target: None,
        sysroot: None,
        output: Utf8PathBuf::from(exe),
        produces: cabin_driver::LinkOutput::Executable,
        rpath: Vec::new(),
        rpath_link: Vec::new(),
        inputs: vec![Utf8PathBuf::from(object_input)],
        arguments: vec![],
        link_libs: vec![],
        frameworks: vec![],
        weak_frameworks: vec![],
        rerun_stamp: None,
        flag_files: Vec::new(),
        description: format!("LINK {exe}"),
    })
}

/// A graph of `actions` for a GNU-like compiler, and nothing else.
pub(crate) fn graph(actions: Vec<BuildAction>) -> BuildGraph {
    BuildGraph {
        actions,
        dialect: Dialect::GnuLike,
        default_outputs: Vec::new(),
        target_outputs: BTreeMap::new(),
        shared_libraries: BTreeMap::new(),
        exports: BTreeMap::new(),
        plugins: BTreeMap::new(),
        compile_commands: Vec::new(),
        standard_violations: Vec::new(),
        standard_compat_violations: Vec::new(),
        pch_notes: Vec::new(),
        flag_stamps: BTreeMap::new(),
        planned_packages: BTreeSet::new(),
        build_context_packages: BTreeSet::new(),
    }
}
