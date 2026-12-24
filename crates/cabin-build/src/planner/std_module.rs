//! One private provider of `std` and `std.compat` per compatible compiler
//! invocation.

use super::lowering::side_path;
use super::sources::prepare_scan;
use crate::{PlannedStandardError, StandardViolation};
use cabin_core::{CxxStandard, LanguageStandard, TargetKind};
#[cfg(verus_only)]
use cabin_driver::lower::words;
use cabin_driver::{
    ArchiveAction, BuildAction, CollateAction, CompileAction, ModuleFormat, ModuleSupport, path_str,
};
#[cfg(verus_only)]
use cabin_driver::{CollateUnit, path_text};
use camino::Utf8PathBuf;
use vstd::prelude::*;

verus! {

/// Only a target's first C++ source, Objective-C++ aside, requests the
/// provider. Its sources differ at most in settings that the provider
/// leaves out.
pub(super) fn request(
    enabled: bool, standard: LanguageStandard, provided: bool,
) -> (answer: Result<bool, &'static str>)
    ensures
        answer is Ok <==> !enabled || standard is C || (standard matches LanguageStandard::Cxx(level)
            && (level is Cxx20 || level is Cxx23 || level is Cxx26)),
        answer matches Ok(needed) ==> needed == (enabled && standard is Cxx && !provided),
{
    if !enabled || matches!(standard, LanguageStandard::C(_)) {
        return Ok(false);
    }
    if !matches!(standard, LanguageStandard::Cxx(level) if level >= CxxStandard::Cxx20) {
        return Err("`import-std` needs C++20 or later");
    }
    Ok(!provided)
}

/// Conflicting macros concern the source itself. The provider takes
/// only reserved ones.
pub(super) open spec fn inherited(v: StandardViolation, object: Utf8PathBuf) -> bool {
    !(v.error is ConflictingInterfaceDefines) && path_text(v.object) == path_text(object)
}

/// The provider inherits this C++ compile's language mode and flags.
/// `cabin check` keeps the provider even when it drops the source.
pub(super) fn validate(
    violations: &[StandardViolation], object: &Utf8PathBuf,
) -> (result: Result<(), PlannedStandardError>)
    ensures
        result is Ok <==> forall|i: int| 0 <= i < violations@.len() ==>
            !inherited(#[trigger] violations@[i], *object),
        result matches Err(e) ==> exists|i: int| 0 <= i < violations@.len()
            && inherited(#[trigger] violations@[i], *object) && e == violations@[i].error
            && forall|j: int| 0 <= j < i ==> !inherited(#[trigger] violations@[j], *object),
{
    for violation in iter: violations
        invariant
            forall|i: int| 0 <= i < iter.index() ==> !inherited(#[trigger] violations@[i], *object),
    {
        if !matches!(violation.error, PlannedStandardError::ConflictingInterfaceDefines { .. })
            && path_str(&violation.object) == path_str(object) {
            return Err(violation.error.clone());
        }
    }
    Ok(())
}

pub(super) open spec fn has_table(actions: Seq<BuildAction>, table: Seq<char>) -> bool {
    exists|i: int| 0 <= i < actions.len() && (#[trigger] actions[i] matches
        BuildAction::Collate(c) && path_text(c.table) == table)
}

pub(super) open spec fn interface_at(path: Utf8PathBuf, object: Utf8PathBuf, support: ModuleSupport) -> bool {
    &&& support.format is Clang || support.format is ClangCl ==> path_text(path) == path_text(object) + ".pcm"@
    &&& support.format is Gcc ==> path_text(path) == path_text(object) + ".gcm"@
    &&& support.format is Msvc ==> path_text(path) == path_text(object) + ".ifc"@
}

/// The exact scan and compile of one module, which adds the last of `units`.
pub(super) open spec fn written_by(
    scan: BuildAction, provider: BuildAction, compile: CompileAction, earlier: Seq<CollateUnit>,
    units: Seq<CollateUnit>, dyndep: Utf8PathBuf, support: ModuleSupport,
) -> bool {
    match (scan, provider) {
        (BuildAction::Compile(scan), BuildAction::Compile(provider)) => {
            let modules = *provider.modules.unwrap();
            let report = units.last().scan;
            &&& super::sources::scanned(compile, earlier, provider, units,
                scan, modules, scan.depfile.unwrap(), report, support)
            &&& modules.interface matches Some(p) && interface_at(p, compile.object, support)
            &&& path_text(modules.map) == path_text(compile.object) + ".modmap"@
            &&& path_text(report) == path_text(compile.object) + ".ddi"@
            &&& path_text(scan.depfile.unwrap()) == path_text(report) + ".d"@
            &&& modules.dyndep == dyndep && modules.format == support.format
        },
        _ => false,
    }
}

/// The full result of a first attachment. One collation has both modules,
/// so `std.compat` finds the `std` that it exports.
pub(super) open spec fn built_at(
    actions: Seq<BuildAction>, i: int, std: CompileAction, compat: CompileAction,
    support: ModuleSupport, standard: String,
) -> bool {
    &&& 4 <= i < actions.len()
    &&& actions[i] matches BuildAction::Collate(c) && {
        &&& c.units@.len() == 2
        &&& written_by(actions[i - 4], actions[i - 3], std, seq![], c.units@.take(1), c.dyndep, support)
        &&& written_by(actions[i - 2], actions[i - 1], compat, c.units@.take(1), c.units@, c.dyndep, support)
        &&& path_text(c.dyndep) == path_text(std.object) + ".modules.dd"@
        &&& c.format == support.format
        &&& path_text(c.table) == path_text(std.object) + ".modules.json"@
        &&& c.standard == standard && c.target@ == "std"@ && c.dependencies@.len() == 0
    }
}

fn written(actions: &[BuildAction], table: &Utf8PathBuf) -> (found: bool)
    ensures found == has_table(actions@, path_text(*table)),
{
    actions.iter().any(|action: &BuildAction| -> (same: bool)
        ensures same == (action matches BuildAction::Collate(c) && path_text(c.table) == path_text(*table)),
    { matches!(action, BuildAction::Collate(c) if path_str(&c.table) == path_str(table)) })
}

/// Build the provider unless an earlier target of this plan already does.
/// The directory of its objects is the digest of the whole provider command,
/// the module sources and the toolchain, so equal objects have equal compiles.
/// Fails with the module map's path if GCC cannot read that path.
pub(super) fn attach(
    actions: &mut Vec<BuildAction>, dependencies: &mut Vec<(Utf8PathBuf, bool)>,
    support: &ModuleSupport, std: CompileAction, compat: CompileAction, standard: String,
) -> (result: Result<(), Utf8PathBuf>)
    ensures
        ({
            let table = path_text(std.object) + ".modules.json"@;
            let before = old(actions)@;
            let after = final(actions)@;
            &&& result is Err <==> support.format is Gcc && !has_table(before, table)
                && (super::sources::gcc_refuses(path_text(std.object), true)
                    || super::sources::gcc_refuses(path_text(compat.object), true))
            &&& match result {
                Err(_) => after == before && *final(dependencies) == *old(dependencies),
                Ok(()) => {
                    let dep = final(dependencies)@.last();
                    &&& final(dependencies)@ == old(dependencies)@.push(dep)
                    &&& dep.1 && path_text(dep.0) == table
                    &&& if has_table(before, table) {
                        after == before
                    } else {
                        &&& after.len() == before.len() + 5
                        &&& after.take(before.len() as int) == before
                        &&& built_at(after, after.len() - 1, std, compat, *support, standard)
                        &&& has_table(after, table)
                    }
                },
            }
        }),
{
    let table = side_path(&std.object, ".modules.json");
    if !written(actions, &table) {
        let ghost (first, second, level) = (std, compat, standard);
        let (mut std, mut compat) = (std, compat);
        let mut units = Vec::new();
        let dyndep = side_path(&std.object, ".modules.dd");
        let std_scan = prepare_scan(&mut std, &mut units, support, true, dyndep.clone())?;
        let ghost earlier = units@;
        let compat_scan = prepare_scan(&mut compat, &mut units, support, true, dyndep.clone())?;
        assert(units@.take(1) =~= earlier);
        actions.push(BuildAction::Compile(std_scan));
        actions.push(BuildAction::Compile(std));
        actions.push(BuildAction::Compile(compat_scan));
        actions.push(BuildAction::Compile(compat));
        actions.push(BuildAction::Collate(CollateAction {
            target: "std".to_owned(),
            format: support.format,
            standard,
            units,
            dependencies: Vec::new(),
            dyndep,
            table: table.clone(),
            description: "MODULES std".to_owned(),
        }));
        assert(built_at(actions@, actions@.len() - 1, first, second, *support, level));
    }
    dependencies.push((table, true));
    Ok(())
}

/// The objects of `std` and `std.compat`, which a link takes together. The
/// path of the first one identifies the provider.
#[derive(Debug, PartialEq)]
pub(super) struct Objects {
    pub(super) std: Utf8PathBuf,
    pub(super) compat: Utf8PathBuf,
}

fn copy(objects: &Objects) -> (copy: Objects)
    ensures copy == *objects,
{
    Objects { std: objects.std.clone(), compat: objects.compat.clone() }
}

pub(super) struct Request {
    pub(super) object: Objects,
    pub(super) loose: bool,
}

pub(super) enum Provider {
    Archive { library: Utf8PathBuf, request: Request },
    Shared { table: Utf8PathBuf, standard: String, object: Objects },
}

pub(super) open spec fn archived(library: Utf8PathBuf) -> spec_fn(Request) -> Provider {
    |request: Request| Provider::Archive { library, request }
}

/// An archive passes all its requests to its final link, including a
/// runtime needed by its own imports from a shared library.
pub(super) fn archive(providers: &mut Vec<Provider>, library: &Utf8PathBuf, requests: Vec<Request>)
    ensures
        final(providers)@ == old(providers)@ + requests@.map_values(archived(*library)),
{
    let ghost all = requests@;
    for request in iter: requests
        invariant
            iter.seq() == all,
            providers@ == old(providers)@ + all.take(iter.index()).map_values(archived(*library)),
    {
        proof {
            assert(request == all[iter.index()]);
            all.lemma_map_take_succ(archived(*library), iter.index());
        }
        providers.push(Provider::Archive { library: library.clone(), request });
    }
    assert(all.take(all.len() as int) =~= all);
}

/// A shared library already linked the object. Only a potential importer
/// of its module needs its interface and runtime.
pub(super) fn shared(
    providers: &mut Vec<Provider>, kind: TargetKind, declares: bool,
    action: Option<&BuildAction>, object: Option<Objects>,
)
    ensures
        final(providers)@ == match (action, object) {
            (Some(BuildAction::Collate(c)), Some(path)) if kind is SharedLibrary && declares =>
                old(providers)@.push(Provider::Shared { table: c.table, standard: c.standard, object: path }),
            _ => old(providers)@,
        },
{
    if let (TargetKind::SharedLibrary, true, Some(BuildAction::Collate(c)), Some(object))
        = (kind, declares, action, object) {
        providers.push(Provider::Shared {
            table: c.table.clone(), standard: c.standard.clone(), object,
        });
    }
}

pub(super) open spec fn linked(libs: Seq<Utf8PathBuf>, action: Option<&BuildAction>) -> spec_fn(Provider) -> Option<Request> {
    |entry: Provider| match entry {
        Provider::Archive { library, request } =>
            if exists|i: int| 0 <= i < libs.len() && path_text(#[trigger] libs[i]) == path_text(library)
            { Some(request) } else { None },
        Provider::Shared { table, standard, object } =>
            if action matches Some(BuildAction::Collate(c)) && c.units@.len() > 0
                && c.standard@ == standard@ && exists|i: int| 0 <= i < c.dependencies@.len()
                    && (#[trigger] c.dependencies@[i]).1 && path_text(c.dependencies@[i].0) == path_text(table)
            { Some(Request { object, loose: false }) } else { None },
    }
}

pub(super) open spec fn direct(own: Option<Objects>) -> Seq<Request> {
    match own {
        Some(object) => seq![Request { object, loose: true }],
        None => seq![],
    }
}

/// Pass the same archive closure as the link or export. For the target's
/// own sources pass the action at the point reserved for its collation.
/// The scan establishes actual imports later, during the Ninja build.
pub(super) fn requests(
    own: Option<Objects>, libs: &[Utf8PathBuf], providers: &[Provider], action: Option<&BuildAction>,
) -> (needed: Vec<Request>)
    ensures
        needed@ == direct(own) + providers@.filter_map(linked(libs@, action)),
{
    let mut needed = Vec::new();
    if let Some(object) = own {
        needed.push(Request { object, loose: true });
    }
    for entry in iter: providers
        invariant
            needed@ =~= direct(own) + providers@.take(iter.index()).filter_map(linked(libs@, action)),
    {
        proof { providers@.lemma_filter_map_take_succ(linked(libs@, action), iter.index()); }
        match entry {
            Provider::Archive { library, request } => {
                if listed(libs, library) {
                    needed.push(Request { object: copy(&request.object), loose: request.loose });
                }
            },
            Provider::Shared { table, standard, object } => {
                let Some(BuildAction::Collate(c)) = action else { continue };
                if !c.units.is_empty() && c.standard == *standard &&
                    c.dependencies.iter().any(|dep: &(Utf8PathBuf, bool)| -> (takes: bool)
                        ensures takes == (dep.1 && path_text(dep.0) == path_text(*table)),
                    {
                        dep.1 && path_str(&dep.0) == path_str(table)
                    }) {
                    needed.push(Request { object: copy(object), loose: false });
                }
            },
        }
    }
    assert(providers@.take(providers@.len() as int) =~= providers@);
    needed
}

pub(super) open spec fn agree(requests: Seq<Request>) -> bool {
    forall|i: int| 0 <= i < requests.len() ==>
        path_text((#[trigger] requests[i]).object.std) == path_text(requests[0].object.std)
}

pub(super) open spec fn member(paths: Seq<Utf8PathBuf>, path: Utf8PathBuf) -> bool {
    exists|i: int| 0 <= i < paths.len() && path_text(#[trigger] paths[i]) == path_text(path)
}

fn listed(paths: &[Utf8PathBuf], path: &Utf8PathBuf) -> (found: bool)
    ensures found == member(paths@, *path),
{
    paths.iter().any(|p: &Utf8PathBuf| -> (same: bool)
        ensures same == (path_text(*p) == path_text(*path)),
    { path_str(p) == path_str(path) })
}

pub(super) open spec fn behind<'a>(
    libs: Seq<Utf8PathBuf>,
) -> spec_fn((Utf8PathBuf, Vec<String>)) -> Option<&'a Vec<String>> {
    |entry: (Utf8PathBuf, Vec<String>)| if member(libs, entry.0) { Some(&entry.1) } else { None }
}

/// The C++ commands behind the static libraries that a link takes. They
/// must select the same runtime as the link's own. A shared library has
/// its own link.
pub(super) fn library_commands<'a>(
    commands: &'a [(Utf8PathBuf, Vec<String>)], libs: &[Utf8PathBuf],
) -> (taken: Vec<&'a Vec<String>>)
    ensures
        taken@ == commands@.filter_map(behind(libs@)),
{
    let mut taken = Vec::new();
    for entry in iter: commands
        invariant
            taken@ =~= commands@.take(iter.index()).filter_map(behind(libs@)),
    {
        proof { commands@.lemma_filter_map_take_succ(behind(libs@), iter.index()); }
        if listed(libs, &entry.0) {
            taken.push(&entry.1);
        }
    }
    assert(commands@.take(commands@.len() as int) =~= commands@);
    taken
}

pub(super) open spec fn loose(requests: Seq<Request>) -> bool {
    exists|i: int| 0 <= i < requests.len() && (#[trigger] requests[i]).loose
}

/// The objects to add to an installed link in their own companion archive,
/// or to a direct link as loose inputs. Shared-only requests have none.
pub(super) fn companion(
    requests: &[Request], compatible_runtime: bool,
) -> (result: Result<Option<Objects>, &'static str>)
    ensures
        result is Ok <==> agree(requests@) && (requests@.len() == 0 || compatible_runtime),
        result matches Ok(chosen) ==> chosen == if loose(requests@) {
            Some(requests@[0].object)
        } else { None },
{
    let Some(first) = requests.first() else { return Ok(None) };
    if requests.iter().any(|entry: &Request| -> (other: bool)
        ensures other == (path_text(entry.object.std) != path_text(first.object.std)),
    {
        path_str(&entry.object.std) != path_str(&first.object.std)
    }) {
        return Err("one link cannot combine incompatible `std` modules. Use the same C++ mode, macros that \
            start with `_` and compiler flags other than warnings. CPPFLAGS and CXXFLAGS only affect primary packages. \
            Put shared flags in the root [profile.<name>]");
    }
    if !compatible_runtime {
        return Err("all C++ objects linked with `std` must use the headers of its standard library. \
            CXXFLAGS only affects primary packages. Put flags that select the library (-stdlib=libc++ with \
            Clang) in the root [profile.<name>]");
    }
    if requests.iter().any(|entry: &Request| -> (add: bool)
        ensures add == entry.loose,
    { entry.loose }) {
        return Ok(Some(copy(&first.object)));
    }
    Ok(None)
}

/// Pass the runtime probe result for all C++ inputs of this link.
/// No provider objects are in the caller's ordinary inputs or archives.
/// Even a shared-only request selects a runtime and propagates the identity.
pub(super) fn link(
    objects: &mut Vec<Utf8PathBuf>, requests: &[Request], format: Option<ModuleFormat>,
    arguments: &mut Vec<String>, compatible_runtime: bool,
) -> (result: Result<Option<Objects>, &'static str>)
    ensures
        result is Ok <==> agree(requests@) && (requests@.len() == 0 ||
            (compatible_runtime && (format matches Some(f)
                && !cabin_driver::std_module::conflict(f, old(arguments)@)))),
        result matches Ok(chosen) ==> chosen == if requests@.len() == 0 { None }
            else { Some(requests@[0].object) },
        final(objects)@ == if result is Ok && loose(requests@) {
            old(objects)@.push(requests@[0].object.std).push(requests@[0].object.compat)
        } else { old(objects)@ },
        words(final(arguments)@) =~= if result is Ok && requests@.len() != 0 {
            cabin_driver::std_module::runtime_words(format->Some_0, old(arguments)@)
        } else { words(old(arguments)@) },
{
    let Some(first) = requests.first() else { return Ok(None) };
    let object = companion(requests, compatible_runtime)?;
    let Some(format) = format else { return Err("missing C++ standard module support") };
    cabin_driver::std_module::link_library(format, arguments)?;
    if let Some(object) = object {
        objects.push(object.std);
        objects.push(object.compat);
    }
    Ok(Some(copy(&first.object)))
}

pub(super) open spec fn holds_std(action: BuildAction, object: Objects) -> bool {
    action matches BuildAction::Archive(a) && a.inputs@.len() == 2
        && path_text(a.inputs@[0]) == path_text(object.std)
}

/// Put the provider last in an installed link, in its own archive.
/// Embedding it in each library would duplicate the module initializer
/// under whole-archive linking. Only this function archives std objects.
pub(super) fn install_archive(
    actions: &mut Vec<BuildAction>, object: Objects, output: Utf8PathBuf,
    archiver: Utf8PathBuf, windows_rsp_quoting: bool,
) -> (file: Utf8PathBuf)
    ensures
        if exists|i: int| 0 <= i < old(actions)@.len()
            && holds_std(#[trigger] old(actions)@[i], object) {
            &&& final(actions)@ == old(actions)@
            &&& exists|i: int| 0 <= i < old(actions)@.len()
                && holds_std(#[trigger] old(actions)@[i], object)
                && (old(actions)@[i] matches BuildAction::Archive(a) && a.output == file)
        } else {
            &&& file == output
            &&& final(actions)@ == old(actions)@.push(final(actions)@.last())
            &&& final(actions)@.last() matches BuildAction::Archive(a)
                && a.inputs@ == seq![object.std, object.compat] && a.output == file
                && a.archiver == archiver && a.windows_rsp_quoting == windows_rsp_quoting
        },
{
    for action in iter: actions.iter()
        invariant
            actions@ == old(actions)@,
            forall|i: int| 0 <= i < iter.index() ==> !holds_std(#[trigger] actions@[i], object),
    {
        let BuildAction::Archive(a) = action else { continue };
        if a.inputs.len() == 2 && path_str(&a.inputs[0]) == path_str(&object.std) {
            return a.output.clone();
        }
    }
    let mut description = "AR ".to_owned();
    description.push_str(path_str(&output));
    super::sources::finish_archive(actions, ArchiveAction {
        archiver, windows_rsp_quoting, output: output.clone(), inputs: vec![object.std, object.compat], description,
    });
    output
}

} // verus!

#[cfg(test)]
mod tests {
    use super::*;
    use cabin_core::CStandard;

    #[test]
    fn only_the_first_cxx_source_of_an_opted_in_target_requests_the_module() {
        let c = LanguageStandard::C(CStandard::C17);
        let cpp = LanguageStandard::Cxx(CxxStandard::Cxx23);
        assert_eq!(request(true, c, false), Ok(false));
        assert_eq!(request(false, cpp, false), Ok(false));
        assert_eq!(request(true, cpp, false), Ok(true));
        assert_eq!(request(true, cpp, true), Ok(false));
        let old = LanguageStandard::Cxx(CxxStandard::Cxx17);
        assert!(request(true, old, false).is_err());
        assert_eq!(request(false, old, false), Ok(false));
    }

    fn provider(dir: &str) -> Objects {
        let object = |module: &str| Utf8PathBuf::from(format!("{dir}/{module}.o"));
        Objects {
            std: object("std"),
            compat: object("std.compat"),
        }
    }

    #[test]
    fn a_link_takes_one_provider_for_all_users_or_fails_on_incompatible_requests() {
        let mut inputs = vec![Utf8PathBuf::from("main.o")];
        // A static library imports a shared module. Its consumer still needs
        // the same runtime, even if the consumer itself scans no sources.
        let mut providers = vec![];
        let lib = Utf8PathBuf::from("consumer.a");
        archive(
            &mut providers,
            &lib,
            vec![Request {
                object: provider("a"),
                loose: false,
            }],
        );
        let libs = [lib];
        let needed = |own| requests(own, &libs, &providers, None);
        let mut flags = Vec::new();
        let clang = Some(ModuleFormat::Clang);
        assert!(link(&mut inputs, &needed(None), clang, &mut flags, false).is_err());
        assert_eq!(companion(&needed(None), true), Ok(None));
        assert_eq!(
            link(&mut inputs, &needed(None), clang, &mut flags, true),
            Ok(Some(provider("a")))
        );
        assert_eq!(flags, ["-stdlib=libc++"]);
        assert!(
            link(
                &mut inputs,
                &needed(Some(provider("b"))),
                clang,
                &mut flags,
                true
            )
            .is_err()
        );
        assert_eq!(
            link(
                &mut inputs,
                &needed(Some(provider("a"))),
                clang,
                &mut flags,
                true
            ),
            Ok(Some(provider("a")))
        );
        assert_eq!(inputs, ["main.o", "a/std.o", "a/std.compat.o"]);
    }

    #[test]
    fn linked_archives_share_one_installed_provider() {
        let first = Utf8PathBuf::from("one.a");
        let other = Utf8PathBuf::from("two.a");
        let mut libraries = vec![];
        for (lib, object) in [(&first, provider("a")), (&other, provider("b"))] {
            let needed = requests(Some(object), &[], &libraries, None);
            archive(&mut libraries, lib, needed);
        }
        let needed = requests(None, &[first], &libraries, None);
        assert_eq!(companion(&needed, true), Ok(Some(provider("a"))));
        assert!(companion(&needed, false).is_err());
        assert!(requests(None, &[], &libraries, None).is_empty());

        let mut actions = vec![];
        let mut install = |name: &str| {
            install_archive(&mut actions, provider("a"), name.into(), "ar".into(), false)
        };
        assert_eq!(install("libone+std.a"), "libone+std.a");
        assert_eq!(install("libtwo+std.a"), "libone+std.a");
        assert_eq!(actions.len(), 1);
    }
}
