//! C++ header imports. The named-module scanner can omit these even
//! when given the PCMs. The declared edges must also precede the scan.

use cabin_core::model::{HeaderRoot, header_path};
use cabin_core::{CompilerIdentity, CompilerKind, CxxStandard, LanguageStandard};
use cabin_driver::{
    BuildAction, CompileAction, CompileArguments, CompileMode, Dialect, compile_argv, path_str,
};
#[cfg(verus_only)]
use cabin_driver::{lower::texts, path_text};
use camino::{Utf8Path, Utf8PathBuf};
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::iter::IteratorSpec;
#[cfg(verus_only)]
use vstd::string::StringSliceAdditionalSpecFns;

use crate::trusted::path_from;

/// Walk only the imports of the active source. Inactive conditional
/// sources may declare headers that are unavailable on this platform.
///
/// Header names compare and hash by value, as the walk asks.
///
/// Verus has no model of `BTreeMap` lookups. That each header listed here
/// gets a writer is tested by
/// `targets_sharing_a_header_unit_must_agree_on_its_nested_imports`.
pub(super) fn reachable<'a>(
    source: &Utf8Path,
    imports: &'a [String],
    rows: &'a std::collections::BTreeMap<String, Vec<String>>,
) -> Result<Vec<&'a str>, crate::BuildError> {
    super::lowering::try_reverse_postorder(imports.iter().map(String::as_str).collect(), |header| {
        rows.get(header)
            .into_iter()
            .flatten()
            .map(String::as_str)
            .collect()
    })
    .map_err(|cycle| crate::BuildError::HeaderUnitCycle {
        source_path: source.to_owned(),
        cycle: cycle.into_iter().map(str::to_owned).collect(),
    })
}

/// Hash the compiler identity and its actual arguments. The package and
/// build context own the parent directory, and each header names its file.
///
/// Verus cannot check the file search, the JSON text or the digest. The
/// caller relies on different settings getting different directories.
/// `header_units_follow_source_flags_and_build_context_without_a_scanner`
/// tests the settings, and
/// `system_header_search_uses_the_compiler_and_tracks_its_result` the search.
pub(super) fn directory(
    root: &Utf8Path,
    compiler: &CompilerIdentity,
    template: &CompileAction,
    targets: &[cabin_core::Target],
) -> Utf8PathBuf {
    let argv = compile_argv(Dialect::GnuLike, template)
        .expect("a GNU-style compile without a PCH has an argument list");
    // The depfile names the previous winner. A new file earlier in
    // the search can shadow it without changing any tracked file.
    // Use the package's names so targets sharing a PCM agree on its key.
    let names: std::collections::BTreeSet<_> = targets
        .iter()
        .flat_map(|target| target.header_units.values().flatten())
        .filter_map(|header| search_name(header))
        .collect();
    let candidates: Vec<_> = template
        .arguments
        .include_dirs
        .iter()
        .chain(&template.arguments.system_include_dirs)
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .filter(|path| path.is_file())
        .collect();
    let bytes = serde_json::to_vec(&(compiler.build_identity(), argv, candidates))
        .expect("the compiler identity and arguments are JSON values and strings");
    root.join(crate::layout::OBJECT_DIR)
        .join("+header-units")
        .join(cabin_core::Checksum::of_bytes(&bytes).hex())
}

verus! {

/// Only the compiler-resolved names depend on the include search.
fn search_name(header: &str) -> (result: Option<&str>)
    ensures
        match header.spec_bytes().index_of_first(b'/') {
            Some(i) if header.spec_bytes().take(i) == "@system".spec_bytes() =>
                result matches Some(name) && name.spec_bytes() == header.spec_bytes().skip(i + 1),
            _ => result is None,
        },
{
    proof {
        reveal_strlit("@out");
        reveal_strlit("@system");
        vstd::string::is_ascii_spec_bytes("@out");
        vstd::string::is_ascii_spec_bytes("@system");
        assert("@out".spec_bytes().len() != "@system".spec_bytes().len());
    }
    match header_path(header) {
        (HeaderRoot::System, name) => Some(name),
        _ => None,
    }
}

/// A check drops the implementations of the packages it did not select.
/// No module interface imports a header unit, so nothing it keeps needs one.
pub(super) fn skipped(checking: Option<&[usize]>, package: usize, headers: &[String]) -> (skip: bool)
    ensures
        skip == (headers@.len() > 0
            && (checking matches Some(packages) && !packages@.contains(package))),
{
    !headers.is_empty() && matches!(checking, Some(packages) if !packages.contains(&package))
}

/// A header-only import needs neither a named interface nor a scanner.
/// Apple and upstream Clang have independent version numbers.
pub(super) fn request<'a>(
    standard: LanguageStandard, compiler: Option<&'a CompilerIdentity>, headers: &[String],
) -> (result: Result<Option<&'a CompilerIdentity>, &'static str>)
    ensures
        if headers@.len() == 0 || standard is C {
            result == Ok(None)
        } else if standard matches LanguageStandard::Cxx(level)
            && (level is Cxx20 || level is Cxx23 || level is Cxx26) {
            match compiler {
                Some(cxx) if cxx.version matches Some(version) && (
                    cxx.kind is Clang && version.major >= 18 ||
                    cxx.kind is AppleClang && version.major >= 21
                ) => result == Ok(Some(cxx)),
                _ => result matches Err(reason) && reason@ ==
                    "Use LLVM Clang 18 or later, or Apple Clang 21 or later."@,
            }
        } else {
            result matches Err(reason) && reason@ == "Set `cxx-standard` to `c++20` or later."@
        },
{
    let LanguageStandard::Cxx(level) = standard else {
        return Ok(None);
    };
    if headers.is_empty() {
        return Ok(None);
    }
    if level < CxxStandard::Cxx20 {
        return Err("Set `cxx-standard` to `c++20` or later.");
    }
    match compiler {
        Some(cxx) if matches!(&cxx.version, Some(v) if
            (cxx.kind == CompilerKind::Clang && v.major >= 18)
                || (cxx.kind == CompilerKind::AppleClang && v.major >= 21)
        ) => Ok(Some(cxx)),
        _ => Err("Use LLVM Clang 18 or later, or Apple Clang 21 or later."),
    }
}

/// A generated source with the same relative name as a declared source
/// belongs to another root. It does not inherit the declaration.
pub(super) fn direct(generated: bool, row: Option<&Vec<String>>) -> (headers: &[String])
    ensures
        headers@ == match row {
            Some(imports) if !generated => imports@,
            _ => seq![],
        },
{
    match row {
        Some(imports) if !generated => imports.as_slice(),
        _ => &[],
    }
}

/// A unit is compiled independently of any named modules the importing
/// file reads and its cache wrapper.
pub(super) fn configuration(
    consumer: CompileAction, compiler: &CompilerIdentity,
) -> (template: CompileAction)
    ensures
        path_text(template.source).len() == 0,
        path_text(template.object).len() == 0,
        template.description@.len() == 0,
        template.header_units@.len() == 0,
        template == (CompileAction {
            mode: CompileMode::HeaderUnit { system: false },
            header_units: template.header_units,
            arguments: CompileArguments {
                enable_cxx_modules: compiler.kind is AppleClang, ..consumer.arguments
            },
            source: template.source, object: template.object, description: template.description,
            depfile: None, compiler_wrapper: None, modules: None, pch: None,
            ..consumer
        }),
{
    CompileAction {
        source: path_from(String::new()),
        mode: CompileMode::HeaderUnit { system: false },
        header_units: Vec::new(),
        arguments: CompileArguments {
            enable_cxx_modules: compiler.kind == CompilerKind::AppleClang,
            ..consumer.arguments
        },
        object: path_from(String::new()),
        description: String::new(),
        depfile: None,
        compiler_wrapper: None,
        modules: None,
        pch: None,
        ..consumer
    }
}

/// A cache keyed on ordinary includes can miss changes to the imported PCMs.
pub(super) fn consume(
    consumer: &mut CompileAction, files: Vec<Utf8PathBuf>, template: &CompileAction,
)
    ensures
        *final(consumer) == (CompileAction {
            header_units: files,
            arguments: CompileArguments {
                enable_cxx_modules: template.arguments.enable_cxx_modules, ..old(consumer).arguments
            },
            compiler_wrapper: None, ..*old(consumer)
        }),
{
    consumer.header_units = files;
    consumer.arguments.enable_cxx_modules = template.arguments.enable_cxx_modules;
    consumer.compiler_wrapper = None;
}

/// Two targets sharing a compiled header must declare the same nested imports.
fn same_imports(a: &[Utf8PathBuf], b: &[Utf8PathBuf]) -> (same: bool)
    ensures same == (texts(a@) == texts(b@)),
{
    if a.len() != b.len() {
        return false;
    }
    for i in 0..a.len()
        invariant
            a@.len() == b@.len(),
            forall|j: int| 0 <= j < i ==> #[trigger] path_text(a@[j]) == path_text(b@[j]),
    {
        if path_str(&a[i]) != path_str(&b[i]) {
            assert(texts(a@)[i as int] != texts(b@)[i as int]);
            return false;
        }
    }
    assert(texts(a@) =~= texts(b@));
    true
}

pub(super) open spec fn writes(action: BuildAction, object: Utf8PathBuf) -> bool {
    action matches BuildAction::Compile(c) && c.mode is HeaderUnit
        && path_text(c.object) == path_text(object)
}

/// Only this function adds writers to the per-configuration directory.
/// A shared writer never contributes another object to a link.
pub(super) fn attach(
    actions: &mut Vec<BuildAction>, template: CompileAction, source: Utf8PathBuf,
    object: Utf8PathBuf, system: bool, imports: Vec<Utf8PathBuf>,
) -> (result: Result<(), Utf8PathBuf>)
    ensures
        ({
            let before = old(actions)@;
            let after = final(actions)@;
            if exists|i: int| 0 <= i < before.len() && writes(#[trigger] before[i], object) {
                &&& after == before
                &&& result matches Err(path) ==> path == source
                &&& exists|i: int| 0 <= i < before.len() && writes(#[trigger] before[i], object)
                    && (before[i] matches BuildAction::Compile(c)
                        && (result is Ok) == (texts(c.header_units@) == texts(imports@)))
            } else {
                &&& result is Ok
                &&& after == before.push(after.last())
                &&& after.last() matches BuildAction::Compile(c) && {
                    &&& c.depfile matches Some(p) && path_text(p) == path_text(object) + ".d"@
                    &&& c == (CompileAction {
                        mode: CompileMode::HeaderUnit { system }, header_units: imports,
                        source, object, depfile: c.depfile, description: c.description, ..template
                    })
                }
            }
        }),
{
    for action in iter: &*actions
        invariant
            actions@ == old(actions)@,
            forall|j: int| 0 <= j < iter.index() ==> !writes(#[trigger] actions@[j], object),
    {
        let BuildAction::Compile(prior) = action else { continue };
        if matches!(prior.mode, CompileMode::HeaderUnit { .. })
            && path_str(&prior.object) == path_str(&object) {
            assert(writes(actions@[iter.index()], object));
            if !same_imports(&prior.header_units, &imports) {
                return Err(source);
            }
            return Ok(());
        }
    }
    let mut description = "HEADER UNIT ".to_owned();
    description.push_str(path_str(&source));
    actions.push(BuildAction::Compile(CompileAction {
        depfile: Some(super::lowering::depfile_path(&object)),
        description,
        mode: CompileMode::HeaderUnit { system },
        header_units: imports,
        source,
        object,
        ..template
    }));
    Ok(())
}

/// The compiler resolves a system name and records the file in the depfile.
pub(super) fn source<'a>(
    package: &'a Utf8Path, out: &'a Utf8Path, header: &'a str,
) -> (file: (Option<&'a Utf8Path>, &'a str))
    ensures
        match header.spec_bytes().index_of_first(b'/') {
            Some(i) if header.spec_bytes().take(i) == "@out".spec_bytes() =>
                file.0 == Some(out) && file.1.spec_bytes() == header.spec_bytes().skip(i + 1),
            Some(i) if header.spec_bytes().take(i) == "@system".spec_bytes() =>
                file.0 is None && file.1.spec_bytes() == header.spec_bytes().skip(i + 1),
            _ => file == (Some(package), header),
        },
{
    match header_path(header) {
        (HeaderRoot::Package, path) => (Some(package), path),
        (HeaderRoot::Generated, path) => (Some(out), path),
        (HeaderRoot::System, name) => (None, name),
    }
}

/// The same package-relative spelling names a unit on both sides of
/// an edge. Manifest validation admits only portable relative paths.
pub(super) fn artifact(dir: &Utf8PathBuf, header: &str) -> (output: Utf8PathBuf)
    ensures path_text(output) == path_text(*dir) + "/"@ + header@ + ".pcm"@,
{
    let mut path = path_str(dir).to_owned();
    path.push('/');
    proof {
        reveal_strlit("/");
        assert(path@ =~= path_text(*dir) + "/"@);
    }
    path.push_str(header);
    path.push_str(".pcm");
    path_from(path)
}

pub(super) fn inputs(dir: &Utf8PathBuf, imports: &[String])
    -> (result: Result<Vec<Utf8PathBuf>, Utf8PathBuf>)
    ensures
        match result {
            Ok(files) => {
                &&& files@.len() == imports@.len()
                &&& forall|i: int| 0 <= i < imports@.len() ==> {
                    &&& #[trigger] path_text(files@[i]) == path_text(*dir) + "/"@ + imports@[i]@ + ".pcm"@
                    &&& !path_text(files@[i]).contains('=')
                }
            },
            Err(path) => path_text(path).contains('=') && exists|i: int| #![trigger imports@[i]@]
                0 <= i < imports@.len()
                && path_text(path) == path_text(*dir) + "/"@ + imports@[i]@ + ".pcm"@,
        },
{
    let mut files: Vec<Utf8PathBuf> = Vec::new();
    for header in row: imports
        invariant
            files@.len() == row.index(),
            forall|i: int| 0 <= i < row.index() ==> {
                &&& #[trigger] path_text(files@[i]) == path_text(*dir) + "/"@ + imports@[i]@ + ".pcm"@
                &&& !path_text(files@[i]).contains('=')
            },
    {
        let path = artifact(dir, header);
        if super::sources::contains(path_str(&path), '=') {
            return Err(path);
        }
        files.push(path);
    }
    Ok(files)
}

} // verus!
