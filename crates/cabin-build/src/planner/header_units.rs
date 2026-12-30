//! C++ header imports. The named-module scanner can omit these even
//! when given the PCMs. The declared edges must also precede the scan.

use cabin_core::model::{HeaderRoot, header_path};
use cabin_core::{Checksum, CompilerIdentity, CompilerKind, CxxStandard, LanguageStandard};
use cabin_driver::{
    BuildAction, CompileAction, CompileArguments, CompileMode, HeaderMap, ModuleFormat, path_str,
};
#[cfg(verus_only)]
use cabin_driver::{lower::texts, path_text};
use camino::{Utf8Path, Utf8PathBuf};
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::iter::IteratorSpec;
#[cfg(verus_only)]
use vstd::string::StringSliceAdditionalSpecFns;
#[cfg(verus_only)]
use vstd::utf8::{encode_utf8, encode_utf8_concat};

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

/// Hash the compiler identity and the settings of the importing compile,
/// which its header units take over. The package and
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
    command: &[String],
    template: &CompileAction,
    targets: &[cabin_core::Target],
) -> Utf8PathBuf {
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
    let bytes = serde_json::to_vec(&(compiler.build_identity(), command, candidates))
        .expect("the compiler identity and arguments are JSON values and strings");
    root.join(crate::layout::OBJECT_DIR)
        .join("+header-units")
        .join(Checksum::of_bytes(&bytes).hex())
}

/// The path or paths by which GCC can ask for the unit of a header,
/// which `base` and `name` give as [`source`] does. `plain` are the
/// directories GCC searches that are no system ones, and `dirs` are all it
/// searches, in order. GCC names a header by the directory it found it in,
/// as the command spells that, a `/` even on Windows, and the name. In a
/// system directory, it uses the real path if that is shorter. On Windows
/// it can use the real path for any header, with `/` throughout.
///
/// Verus has no model of the file system. A path missing here fails the
/// compile that imports the header.
/// `gcc_header_units_have_a_row_for_each_path_gcc_may_use` tests the paths,
/// and `system_header_search_uses_the_compiler_and_tracks_its_result` that
/// GCC finds them.
pub(super) fn gcc_names(
    base: Option<&Utf8Path>,
    name: &str,
    plain: &[&Utf8Path],
    dirs: &[Utf8PathBuf],
) -> Vec<Utf8PathBuf> {
    let within = |dir: &Utf8Path, name: &str| {
        Utf8PathBuf::from(format!("{}/{name}", dir.as_str().trim_end_matches('/')))
    };
    let real_path = |file: &Utf8Path| {
        let file = Utf8PathBuf::try_from(cabin_fs::canonicalize(file).ok()?).ok()?;
        Some(if cfg!(windows) {
            file.as_str().replace('\\', "/").into()
        } else {
            file
        })
    };
    let dirs = dirs.iter().map(Utf8PathBuf::as_path);
    let mut names = Vec::new();
    if let Some(base) = base {
        let file = base.join(name);
        names.push(within(base, name));
        if cfg!(windows) {
            names.extend(real_path(&file));
        }
        for dir in plain.iter().copied().chain(dirs) {
            if let Ok(rest) = file.strip_prefix(dir) {
                names.push(within(dir, rest.as_str()));
                if !plain.contains(&dir) {
                    names.extend(real_path(&file));
                }
            }
        }
        names.push(file);
    } else {
        // Only the first file: another one of that name is no header unit.
        let mut files = dirs.map(|dir| within(dir, name));
        if let Some(file) = files.find(|file| file.is_file()) {
            names.extend(real_path(&file));
            names.push(file);
        }
    }
    // Two paths can compare equal and differ in the text GCC reads.
    names.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    names.dedup_by(|a, b| a.as_str() == b.as_str());
    names
}

verus! {

/// GCC reads a map as words of printable ASCII, and splits its option at
/// `?`. Clang and MSVC split theirs at `=`.
pub(super) open spec fn reserved(format: ModuleFormat, c: char) -> bool {
    if format is Gcc {
        c as u32 <= 0x20 || c as u32 >= 0x7f || c == '?'
    } else {
        c == '='
    }
}

/// Whether the compiler reads back the path that Cabin writes.
pub(super) open spec fn readable(format: ModuleFormat, path: Seq<char>) -> bool {
    forall|i: int| 0 <= i < path.len() ==> !reserved(format, #[trigger] path[i])
}

fn unreadable(format: ModuleFormat, path: &str) -> (found: bool)
    ensures found == !readable(format, path@),
{
    for c in chars: path.chars()
        invariant
            chars.seq() == path@,
            forall|i: int| 0 <= i < chars.index() ==> !reserved(format, #[trigger] path@[i]),
    {
        let found = match format {
            ModuleFormat::Gcc => c as u32 <= 0x20 || c as u32 >= 0x7f || c == '?',
            _ => c == '=',
        };
        if found {
            assert(reserved(format, path@[chars.index() as int]));
            return true;
        }
    }
    false
}

/// The map of a compile that writes `output` and reads or writes the units
/// in `rows`. Its file has the name of `output` with 7 digits of `digest`,
/// that of `rows`; more would lengthen the path, which Ninja limits on
/// Windows. [`inputs`] has checked the paths of those units. MSVC takes the
/// map as a response file, whose name it does not split.
pub(super) fn header_map(
    output: &Utf8PathBuf, digest: &Checksum, rows: Vec<(Utf8PathBuf, Utf8PathBuf)>, format: ModuleFormat,
) -> (result: Result<HeaderMap, Utf8PathBuf>)
    ensures
        match result {
            Ok(map) => {
                &&& map.rows == rows
                &&& encode_utf8(path_text(map.file)) == encode_utf8(path_text(*output) + "."@)
                    + encode_utf8(digest.spelling()).skip(7).take(7)
                &&& format is Gcc ==> readable(format, path_text(map.file))
                &&& forall|r: int| 0 <= r < rows@.len()
                    ==> readable(format, path_text(#[trigger] rows@[r].0))
            },
            Err(_) => true,
        },
{
    let digits = crate::layout::digits(digest, 7);
    let file = super::lowering::side_path(&super::lowering::side_path(output, "."), digits);
    proof {
        encode_utf8_concat(path_text(*output) + "."@, digits@);
    }
    if matches!(format, ModuleFormat::Gcc) && unreadable(format, path_str(&file)) {
        return Err(file);
    }
    for row in iter: &rows
        invariant
            forall|r: int| 0 <= r < iter.index()
                ==> readable(format, path_text(#[trigger] rows@[r].0)),
    {
        if unreadable(format, path_str(&row.0)) {
            return Err(row.0.clone());
        }
    }
    Ok(HeaderMap { file, rows })
}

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
                    cxx.kind is AppleClang && version.major >= 21 ||
                    cxx.kind is ClangCl && version.major >= 20 ||
                    cxx.kind is Gcc && version.major >= 15 ||
                    cxx.kind is Msvc && (version.major > 19
                        || version.major == 19 && (version.minor matches Some(m) && m >= 44))
                ) => result == Ok(Some(cxx)),
                _ => result matches Err(reason) && reason@ ==
                    "Use GCC 15 or later, LLVM Clang 18 or later, Apple Clang 21 or later, `clang-cl` 20 or later, or MSVC `cl.exe` 19.44 (Visual Studio 2022 17.14) or later."@,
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
                || (cxx.kind == CompilerKind::ClangCl && v.major >= 20)
                // GCC 14 rejects its own <memory> and <iostream> as units.
                || (cxx.kind == CompilerKind::Gcc && v.major >= 15)
                || (cxx.kind == CompilerKind::Msvc
                    && (v.major > 19 || (v.major == 19 && matches!(v.minor, Some(m) if m >= 44))))
        ) => Ok(Some(cxx)),
        _ => Err("Use GCC 15 or later, LLVM Clang 18 or later, Apple Clang 21 or later, `clang-cl` 20 or later, or MSVC `cl.exe` 19.44 (Visual Studio 2022 17.14) or later."),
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
/// file reads and its cache wrapper. Without that wrapper, `clang-cl` can
/// write a depfile also where an object's compile prints `/showIncludes`.
pub(super) fn configuration(
    consumer: CompileAction, compiler: &CompilerIdentity,
) -> (template: CompileAction)
    ensures
        path_text(template.source).len() == 0,
        path_text(template.object).len() == 0,
        template.description@.len() == 0,
        template.header_units@.len() == 0,
        template == (CompileAction {
            mode: CompileMode::HeaderUnit { system: false, linked: None },
            header_units: template.header_units,
            arguments: CompileArguments {
                enable_cxx_modules: compiler.kind is AppleClang, ..consumer.arguments
            },
            source: template.source, object: template.object, description: template.description,
            depfile: None, compiler_wrapper: None, modules: None, pch: None, header_map: None,
            clang_depfile: consumer.clang_cl,
            ..consumer
        }),
{
    CompileAction {
        source: path_from(String::new()),
        mode: CompileMode::HeaderUnit { system: false, linked: None },
        header_units: Vec::new(),
        header_map: None,
        clang_depfile: consumer.clang_cl,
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

/// A cache keyed on ordinary includes can miss changes to the imported units.
pub(super) fn consume(
    consumer: &mut CompileAction, files: Vec<Utf8PathBuf>, map: Option<Box<HeaderMap>>,
    template: &CompileAction,
)
    ensures
        *final(consumer) == (CompileAction {
            header_units: files,
            header_map: map,
            arguments: CompileArguments {
                enable_cxx_modules: template.arguments.enable_cxx_modules, ..old(consumer).arguments
            },
            compiler_wrapper: None, ..*old(consumer)
        }),
{
    consumer.header_units = files;
    consumer.header_map = map;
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

/// The object that MSVC writes beside `unit`, which holds what the header
/// defines. A target links it once, however many of its sources reach it,
/// and whether or not another target compiles the unit.
pub(super) fn linked(
    unit: &Utf8PathBuf, format: ModuleFormat, objects: &mut Vec<Utf8PathBuf>,
) -> (object: Option<Utf8PathBuf>)
    ensures
        match object {
            Some(file) => {
                &&& format is Msvc
                &&& path_text(file) == path_text(*unit) + ".obj"@
                &&& texts(final(objects)@) == if texts(old(objects)@).contains(path_text(file)) {
                    texts(old(objects)@)
                } else {
                    texts(old(objects)@).push(path_text(file))
                }
            },
            None => !(format is Msvc) && final(objects)@ == old(objects)@,
        },
{
    if !matches!(format, ModuleFormat::Msvc) {
        return None;
    }
    let file = super::lowering::side_path(unit, ".obj");
    for object in iter: &*objects
        invariant
            format is Msvc,
            path_text(file) == path_text(*unit) + ".obj"@,
            objects@ == old(objects)@,
            forall|i: int| 0 <= i < iter.index()
                ==> #[trigger] texts(objects@)[i] != path_text(file),
    {
        if path_str(object) == path_str(&file) {
            assert(texts(objects@)[iter.index()] == path_text(file));
            return Some(file);
        }
    }
    objects.push(file.clone());
    assert(texts(objects@) =~= texts(old(objects)@).push(path_text(file)));
    Some(file)
}

/// Whether `c` compiles the header `source` into `object` with the
/// settings of `template`.
pub(super) open spec fn compiles(
    c: CompileAction, template: CompileAction, source: Utf8PathBuf, object: Utf8PathBuf,
    system: bool, linked: Option<Utf8PathBuf>, imports: Vec<Utf8PathBuf>,
) -> bool {
    &&& c.depfile matches Some(p) && path_text(p) == path_text(object) + ".d"@
    &&& c.arguments.extra_flags@ == if system && linked is Some {
        template.arguments.extra_flags@.push(c.arguments.extra_flags@.last())
    } else {
        template.arguments.extra_flags@
    }
    &&& system && linked is Some ==> c.arguments.extra_flags@.last()@ == "/w"@
    &&& c == (CompileAction {
        mode: CompileMode::HeaderUnit { system: system && linked is None, linked },
        header_units: imports,
        arguments: CompileArguments {
            extra_flags: c.arguments.extra_flags, ..template.arguments
        },
        source, object, depfile: c.depfile, description: c.description, ..template
    })
}

/// A `linked` object comes from MSVC, which takes the file of a `system`
/// header, not its name. The other compilers hide the warnings of such a
/// header, and MSVC those of one that a source includes from an external
/// directory, so hide them here too.
fn unit(
    template: CompileAction, source: Utf8PathBuf, object: Utf8PathBuf, system: bool,
    linked: Option<Utf8PathBuf>, imports: Vec<Utf8PathBuf>,
) -> (action: CompileAction)
    ensures compiles(action, template, source, object, system, linked, imports),
{
    let mut description = "HEADER UNIT ".to_owned();
    description.push_str(path_str(&source));
    let mut arguments = template.arguments;
    if system && linked.is_some() {
        arguments.extra_flags.push("/w".to_owned());
    }
    CompileAction {
        depfile: Some(super::lowering::depfile_path(&object)),
        description,
        mode: CompileMode::HeaderUnit { system: system && linked.is_none(), linked },
        header_units: imports,
        arguments,
        source,
        object,
        ..template
    }
}

/// Only this function adds writers to the per-configuration directory.
pub(super) fn attach(
    actions: &mut Vec<BuildAction>, template: CompileAction, source: Utf8PathBuf,
    object: Utf8PathBuf, system: bool, linked: Option<Utf8PathBuf>, imports: Vec<Utf8PathBuf>,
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
                &&& after.last() matches BuildAction::Compile(c)
                    && compiles(c, template, source, object, system, linked, imports)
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
    let action = unit(template, source, object, system, linked, imports);
    actions.push(BuildAction::Compile(action));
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

/// What [`ModuleFormat::interface_suffix`] returns.
pub(super) open spec fn suffix(format: ModuleFormat) -> Seq<char> {
    match format {
        ModuleFormat::Clang | ModuleFormat::ClangCl => ".pcm"@,
        ModuleFormat::Gcc => ".gcm"@,
        ModuleFormat::Msvc => ".ifc"@,
    }
}

/// The same package-relative spelling names a unit on both sides of
/// an edge. Manifest validation admits only portable relative paths.
pub(super) fn artifact(dir: &Utf8PathBuf, header: &str, format: ModuleFormat) -> (output: Utf8PathBuf)
    ensures path_text(output) == path_text(*dir) + "/"@ + header@ + suffix(format),
{
    let mut path = path_str(dir).to_owned();
    path.push('/');
    proof {
        reveal_strlit("/");
        assert(path@ =~= path_text(*dir) + "/"@);
    }
    path.push_str(header);
    path.push_str(format.interface_suffix());
    path_from(path)
}

pub(super) fn inputs(dir: &Utf8PathBuf, imports: &[String], format: ModuleFormat)
    -> (result: Result<Vec<Utf8PathBuf>, Utf8PathBuf>)
    ensures
        match result {
            Ok(files) => {
                &&& files@.len() == imports@.len()
                &&& forall|i: int| 0 <= i < imports@.len() ==> {
                    &&& #[trigger] path_text(files@[i])
                        == path_text(*dir) + "/"@ + imports@[i]@ + suffix(format)
                    &&& readable(format, path_text(files@[i]))
                }
            },
            Err(path) => !readable(format, path_text(path)) && exists|i: int| #![trigger imports@[i]@]
                0 <= i < imports@.len()
                && path_text(path) == path_text(*dir) + "/"@ + imports@[i]@ + suffix(format),
        },
{
    let mut files: Vec<Utf8PathBuf> = Vec::new();
    for header in row: imports
        invariant
            files@.len() == row.index(),
            forall|i: int| 0 <= i < row.index() ==> {
                &&& #[trigger] path_text(files@[i])
                    == path_text(*dir) + "/"@ + imports@[i]@ + suffix(format)
                &&& readable(format, path_text(files@[i]))
            },
    {
        let path = artifact(dir, header, format);
        if unreadable(format, path_str(&path)) {
            return Err(path);
        }
        files.push(path);
    }
    Ok(files)
}

} // verus!
