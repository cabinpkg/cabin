//! The archive or the link that ends a target, as verified code (`cargo
//! verify`): what it takes from the request, from the target and from the
//! walk over the target's dependencies.

use cabin_core::{ResolvedToolchain, SourceLanguage, TargetKind, link_driver_language};
#[cfg(verus_only)]
use cabin_driver::path_text;
use cabin_driver::{ArchiveAction, LinkAction, LinkOutput, SharedLibraryFormat, path_str};
use camino::{Utf8Path, Utf8PathBuf};
use vstd::prelude::*;

use super::PlanRequest;
use super::compile::described;
use super::lowering::SystemNames;
#[cfg(verus_only)]
use super::lowering::compiler_path;
#[cfg(verus_only)]
use super::sources::is_objective_c;
use super::sources::{contains, objective_c};
use crate::trusted::path_from;

verus! {

pub(super) open spec fn archives(
    action: ArchiveAction, request: &PlanRequest, library: Utf8PathBuf, objects: Vec<Utf8PathBuf>,
) -> bool {
    &&& action.description@ == "AR"@ + " "@ + path_text(library)
    &&& action == (ArchiveAction {
        archiver: request.toolchain.ar.path,
        windows_rsp_quoting: request.archiver_windows_rsp_quoting,
        output: library,
        inputs: objects,
        description: action.description,
    })
}

pub(super) fn archive_action(
    request: &PlanRequest<'_>, library: Utf8PathBuf, objects: Vec<Utf8PathBuf>,
) -> (action: ArchiveAction)
    ensures archives(action, request, library, objects),
{
    ArchiveAction {
        archiver: request.toolchain.ar.path.clone(),
        windows_rsp_quoting: request.archiver_windows_rsp_quoting,
        description: described("AR", &library),
        output: library,
        inputs: objects,
    }
}

pub(super) open spec fn is_apple(os: Seq<char>) -> bool {
    os == "macos"@ || os == "ios"@
}

pub(super) fn apple(os: &str) -> (apple: bool)
    ensures apple == is_apple(os@),
{
    os == "macos" || os == "ios"
}

/// What a link passes, given the sources of the archives it takes, to load
/// each of their objects that defines an Objective-C class or category.
/// Without it Apple's linker takes from an archive only what defines a
/// symbol that the link needs, and no symbol stands for a category.
pub(super) fn objective_c_argument(os: &str, archived: &[&Utf8Path]) -> (argument: Option<
    &'static str,
>)
    ensures
        argument is Some == (is_apple(os@)
            && exists|i: int| 0 <= i < archived@.len() && is_objective_c(#[trigger] archived@[i])),
        argument matches Some(argument) ==> argument@ == "-Wl,-ObjC"@,
{
    if !apple(os) {
        return None;
    }
    for source in seen: archived
        invariant
            is_apple(os@),
            forall|i: int| 0 <= i < seen.index() ==> !is_objective_c(#[trigger] archived@[i]),
    {
        assert(archived@[seen.index() as int] == *source);
        if objective_c(source) {
            return Some("-Wl,-ObjC");
        }
    }
    None
}

/// The language whose compiler drives a link that takes objects of
/// `languages`: C for C alone, which keeps the C++ runtime out, else that of
/// the lead compiler.
pub(super) open spec fn linker_language(
    languages: Seq<SourceLanguage>, tools: ResolvedToolchain,
) -> SourceLanguage {
    let c_alone = languages.len() > 0
        && forall|i: int| 0 <= i < languages.len() ==> #[trigger] languages[i] is C;
    if c_alone || tools.cxx is None {
        SourceLanguage::C
    } else {
        SourceLanguage::Cxx
    }
}

pub(super) open spec fn linker_path(
    languages: Seq<SourceLanguage>, tools: ResolvedToolchain,
) -> Option<Utf8PathBuf> {
    compiler_path(linker_language(languages, tools), tools)
}

fn linker(languages: &[SourceLanguage], tools: &ResolvedToolchain) -> (found: Option<(
    SourceLanguage,
    Utf8PathBuf,
)>)
    ensures
        match found {
            Some((language, path)) => language == linker_language(languages@, *tools)
                && linker_path(languages@, *tools) == Some(path),
            None => linker_path(languages@, *tools) is None,
        },
{
    match (link_driver_language(languages), &tools.cxx, &tools.cc) {
        (SourceLanguage::Cxx, Some(cxx), _) => Some((SourceLanguage::Cxx, cxx.path.clone())),
        (_, _, Some(cc)) => Some((SourceLanguage::C, cc.path.clone())),
        _ => None,
    }
}

/// The kind of file a link writes. Only Windows has import libraries.
pub(super) open spec fn produces(
    kind: TargetKind, os: Seq<char>, import_library: Option<Utf8PathBuf>,
) -> LinkOutput {
    if !(kind is SharedLibrary || kind is Plugin) {
        LinkOutput::Executable
    } else {
        LinkOutput::SharedLibrary(
            match import_library {
                Some(import_library) => SharedLibraryFormat::Coff { import_library },
                None if is_apple(os) && kind is Plugin => SharedLibraryFormat::MachOBundle,
                None if is_apple(os) => SharedLibraryFormat::MachO,
                None => SharedLibraryFormat::Elf,
            },
        )
    }
}

/// Whether a run path can hold `dir`. An ELF loader, and a linker that
/// reads the same list, splits it at each `:` and expands `$ORIGIN`,
/// `$LIB` and `$PLATFORM` in it.
pub(super) open spec fn listable(dir: Seq<char>, os: Seq<char>) -> bool {
    is_apple(os) || !(dir.contains(':') || dir.contains('$'))
}

/// Where the loader finds `lib` from an installed file: beside a shared
/// library, and from `bin` for anything else.
pub(super) open spec fn installed_lib(kind: TargetKind, os: Seq<char>) -> Seq<char> {
    (if is_apple(os) { "@loader_path"@ } else { "$ORIGIN"@ })
        + if kind is SharedLibrary { ""@ } else { "/../lib"@ }
}

/// Where the file and its link find the shared libraries in `dirs`.
/// Windows has no run path. An exported file names its installation, and
/// its link still finds in the build what the file finds there.
pub(super) open spec fn finds(
    rpath: Seq<Utf8PathBuf>, rpath_link: Seq<Utf8PathBuf>, dirs: Seq<Utf8PathBuf>,
    kind: TargetKind, os: Seq<char>, export: bool,
) -> bool {
    if os == "windows"@ || dirs.len() == 0 {
        rpath.len() == 0 && rpath_link.len() == 0
    } else if export {
        &&& rpath.len() == 1 && path_text(rpath[0]) == installed_lib(kind, os)
        &&& if is_apple(os) { rpath_link.len() == 0 } else { rpath_link == dirs }
    } else {
        rpath == dirs && rpath_link.len() == 0
    }
}

/// `dir` is the first of `dirs` that no run path can hold.
pub(super) open spec fn first_unlistable(dir: Utf8PathBuf, dirs: Seq<Utf8PathBuf>, os: Seq<char>) -> bool {
    exists|i: int| {
        &&& 0 <= i < dirs.len() && #[trigger] dirs[i] == dir && !listable(path_text(dir), os)
        &&& forall|j: int| 0 <= j < i ==> listable(path_text(#[trigger] dirs[j]), os)
    }
}

/// The run path and the directories of the link alone, or the first
/// directory that no run path can hold.
fn run_paths(
    dirs: Vec<Utf8PathBuf>, kind: TargetKind, os: &str, export: bool,
) -> (result: Result<(Vec<Utf8PathBuf>, Vec<Utf8PathBuf>), Utf8PathBuf>)
    ensures
        match result {
            Ok((rpath, rpath_link)) => finds(rpath@, rpath_link@, dirs@, kind, os@, export)
                && (os@ == "windows"@ || forall|i: int| 0 <= i < dirs@.len()
                    ==> listable(path_text(#[trigger] dirs@[i]), os@)),
            Err(dir) => os@ != "windows"@ && first_unlistable(dir, dirs@, os@),
        },
{
    if os == "windows" || dirs.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let apple = apple(os);
    if !apple {
        let all: &[Utf8PathBuf] = &dirs;
        for dir in seen: all
            invariant
                all@ == dirs@,
                os@ != "windows"@,
                !is_apple(os@),
                forall|i: int| 0 <= i < seen.index() ==> listable(path_text(#[trigger] dirs@[i]), os@),
        {
            assert(dirs@[seen.index() as int] == *dir);
            let text = path_str(dir);
            if contains(text, ':') || contains(text, '$') {
                return Err(dir.clone());
            }
        }
    }
    if !export {
        return Ok((dirs, Vec::new()));
    }
    let mut lib = (if apple { "@loader_path" } else { "$ORIGIN" }).to_owned();
    if !kind.produces_shared_library() {
        lib.push_str("/../lib");
    }
    proof {
        reveal_strlit("");
        assert(lib@ =~= installed_lib(kind, os@));
    }
    let mut rpath = Vec::new();
    rpath.push(path_from(lib));
    Ok((rpath, if apple { Vec::new() } else { dirs }))
}

/// What the plan found for one link.
pub(super) struct Parts {
    pub(super) output: Utf8PathBuf,
    /// Where the link of a library writes one, on a platform that has them.
    pub(super) import_library: Option<Utf8PathBuf>,
    pub(super) objects: Vec<Utf8PathBuf>,
    /// The directory of each shared library the file loads.
    pub(super) loaded_from: Vec<Utf8PathBuf>,
    pub(super) arguments: Vec<String>,
    /// What the system supplies.
    pub(super) system: SystemNames,
    pub(super) rerun_stamp: Option<Utf8PathBuf>,
}

pub(super) enum Unlinkable {
    RunPath(Utf8PathBuf),
    /// The toolchain has no compiler to drive it.
    Driver,
}

/// `action` links `parts` into a target of `kind`. Its libraries come
/// later, after the objects, and so do the files its arguments name.
pub(super) open spec fn links(
    action: LinkAction, request: &PlanRequest, kind: TargetKind, languages: Seq<SourceLanguage>,
    parts: Parts,
) -> bool {
    let os = request.platform.os@;
    &&& linker_path(languages, *request.toolchain) == Some(action.linker)
    &&& finds(action.rpath@, action.rpath_link@, parts.loaded_from@, kind, os, request.export)
    &&& action.flag_files@.len() == 0
    &&& action.description@ == "LINK"@ + " "@ + path_text(parts.output)
    &&& action == (LinkAction {
        linker: action.linker,
        clang_cl: request.clang_cl@.contains(linker_language(languages, *request.toolchain)),
        target: request.clang_target,
        sysroot: request.sysroot,
        output: parts.output,
        produces: produces(kind, os, parts.import_library),
        rpath: action.rpath,
        rpath_link: action.rpath_link,
        inputs: parts.objects,
        arguments: parts.arguments,
        link_libs: parts.system.link_libs,
        frameworks: parts.system.frameworks,
        weak_frameworks: parts.system.weak_frameworks,
        rerun_stamp: parts.rerun_stamp,
        flag_files: action.flag_files,
        description: action.description,
    })
}

pub(super) fn link_action(
    request: &PlanRequest<'_>, kind: TargetKind, languages: &[SourceLanguage], parts: Parts,
) -> (result: Result<LinkAction, Unlinkable>)
    ensures
        match result {
            Ok(action) => links(action, request, kind, languages@, parts)
                && (request.platform.os@ == "windows"@ || forall|i: int|
                    0 <= i < parts.loaded_from@.len() ==> listable(
                        path_text(#[trigger] parts.loaded_from@[i]), request.platform.os@,
                    )),
            Err(Unlinkable::RunPath(dir)) => request.platform.os@ != "windows"@
                && first_unlistable(dir, parts.loaded_from@, request.platform.os@)
                && linker_path(languages@, *request.toolchain) is Some,
            Err(Unlinkable::Driver) => linker_path(languages@, *request.toolchain) is None,
        },
{
    let os = request.platform.os.as_str();
    let Some((language, linker)) = linker(languages, request.toolchain) else {
        return Err(Unlinkable::Driver);
    };
    let (rpath, rpath_link) = match run_paths(parts.loaded_from, kind, os, request.export) {
        Ok(paths) => paths,
        Err(dir) => return Err(Unlinkable::RunPath(dir)),
    };
    let apple = apple(os);
    let produces = if kind.is_loaded() {
        LinkOutput::SharedLibrary(
            match parts.import_library {
                Some(import_library) => SharedLibraryFormat::Coff { import_library },
                None if apple && matches!(kind, TargetKind::Plugin) => SharedLibraryFormat::MachOBundle,
                None if apple => SharedLibraryFormat::MachO,
                None => SharedLibraryFormat::Elf,
            },
        )
    } else {
        LinkOutput::Executable
    };
    Ok(LinkAction {
        linker,
        clang_cl: request.clang_cl.contains(&language),
        target: request.clang_target.clone(),
        sysroot: request.sysroot.clone(),
        description: described("LINK", &parts.output),
        output: parts.output,
        produces,
        rpath,
        rpath_link,
        inputs: parts.objects,
        arguments: parts.arguments,
        link_libs: parts.system.link_libs,
        frameworks: parts.system.frameworks,
        weak_frameworks: parts.system.weak_frameworks,
        rerun_stamp: parts.rerun_stamp,
        flag_files: Vec::new(),
    })
}

/// The file a dependent's link takes for the target: on Windows its import
/// library. No link takes a plugin, whose own file stands for it.
pub(super) fn linked_as(action: &LinkAction, kind: TargetKind) -> (file: Utf8PathBuf)
    ensures
        file == match action.produces {
            LinkOutput::SharedLibrary(SharedLibraryFormat::Coff { import_library })
                if !(kind is Plugin) => import_library,
            _ => action.output,
        },
{
    match &action.produces {
        LinkOutput::SharedLibrary(SharedLibraryFormat::Coff { import_library })
            if !matches!(kind, TargetKind::Plugin) => import_library.clone(),
        _ => action.output.clone(),
    }
}

} // verus!
