//! Decisions made on planned and collated values, before copying files.

#[cfg(verus_only)]
use cabin_build::CompileMode;
use cabin_build::{BuildAction, CompileAction, CompileArguments, ModuleExport};
#[cfg(verus_only)]
use cabin_core::language_standard::cxx_place;
use cabin_core::{CxxStandard, LanguageStandard};
use cabin_ninja::CollatedModule;
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::string::StringSliceAdditionalSpecFns;

use super::Interface;
use crate::metadata::Library;

verus! {

#[derive(Clone, Copy)]
pub(super) enum Field {
    Mapping,
    Directory,
    Definition,
}

/// Only a module mapping uses `=` and `,` as separators. An include
/// directory enters the metadata, but its headers' filenames do not.
pub(super) open spec fn held(c: char, field: Field) -> bool {
    &&& 32 <= (c as int) < 127
    &&& c != '$' && c != ';' && c != '\\' && c != '#' && c != '[' && c != ']'
    &&& match field {
        Field::Definition => c != '/',
        Field::Mapping => c != '=' && c != ',' && c != '"',
        Field::Directory => c != '"',
    }
}

pub(super) open spec fn valid(value: Seq<char>, field: Field) -> bool {
    value.len() > 0 && forall|i: int| 0 <= i < value.len() ==> held(#[trigger] value[i], field)
}

pub(super) fn representable(text: &str, field: Field) -> (ok: bool)
    ensures ok == valid(text@, field),
{
    for c in chars: text.chars()
        invariant
            chars.seq() == text@,
            forall|i: int| 0 <= i < chars.index() ==> held(#[trigger] text@[i], field),
    {
        if !c.is_ascii() || c.is_ascii_control() || c == '$' || c == ';' || c == '\\'
            || c == '#' || c == '[' || c == ']'
            || match field {
                Field::Definition => c == '/',
                Field::Mapping => c == '=' || c == ',' || c == '"',
                Field::Directory => c == '"',
            }
        {
            assert(text@[chars.index()] == c);
            return false;
        }
    }
    !text.is_empty()
}

pub(super) open spec fn preferred<T>(entries: Seq<(usize, T)>, at: int, outer: bool) -> bool {
    &&& 0 <= at < entries.len()
    &&& forall|j: int| 0 <= j < entries.len() ==> {
        &&& if outer { entries[at].0 <= #[trigger] entries[j].0 }
            else { entries[at].0 >= entries[j].0 }
        &&& at < j ==> entries[at].0 != entries[j].0
    }
}

pub(super) open spec fn chosen<T>(entries: Seq<(usize, T)>, outer: bool, value: T) -> bool {
    exists|i: int| preferred(entries, i, outer) && #[trigger] entries[i].1 == value
}

/// The filesystem supplies successful prefix matches with component
/// counts. A package or build root takes priority over any SDK. Choose
/// the innermost local root, with the provider last to break ties. In
/// an external SDK keep nested include directories under one outer root.
pub(super) fn root<'a, T>(local: &'a [(usize, T)], sdk: &'a [(usize, T)]) -> (best: Option<&'a T>)
    ensures match best {
        None => local.len() == 0 && sdk.len() == 0,
        Some(value) => if local.len() == 0 { chosen(sdk@, true, *value) }
            else { chosen(local@, false, *value) },
    },
{
    let outer = local.is_empty();
    let entries = if outer { sdk } else { local };
    if entries.is_empty() {
        return None;
    }
    let mut at = 0;
    for i in 1..entries.len()
        invariant
            i <= entries.len(),
            preferred(entries@.take(i as int), at as int, outer),
    {
        let n = entries[i].0;
        let depth = entries[at].0;
        let better = if outer { n <= depth } else { n >= depth };
        if better {
            at = i;
        }
        assert(preferred(entries@.take(i + 1), at as int, outer));
    }
    assert(entries@.take(entries.len() as int) =~= entries@);
    assert(chosen(entries@, outer, entries@[at as int].1));
    Some(&entries[at].1)
}

const MODULE_ROOT: &str = "lib/cabin/modules/";

/// Omit headers from `install --list` in both the ordinary include
/// tree and the source layout used for BMI builds.
#[must_use]
pub fn listed(path: &str, interface: bool) -> (show: bool)
    ensures show == (!"include/".spec_bytes().is_prefix_of(path.spec_bytes())
        && (interface || !"lib/cabin/modules/".spec_bytes().is_prefix_of(path.spec_bytes()))),
{
    !path.as_bytes().starts_with("include/".as_bytes())
        && (interface || !path.as_bytes().starts_with(MODULE_ROOT.as_bytes()))
}

/// Provider layouts belong to their targets. Direct includes share
/// one layout. A plus sign cannot start a package name.
/// `safe` is the path library's check on the unnormalized relative path.
pub(super) fn destination(owner: Option<&str>, kind: &str, relative: &str, safe: bool, module: bool)
    -> (out: Option<String>)
    ensures
        out.is_some() == (safe && relative@.len() > 0
            && (module ==> valid(relative@, Field::Mapping))),
        out matches Some(to) ==> {
            let group = match owner { Some(name) => name@, None => "+include"@ };
            to@ == (("lib/cabin/modules/"@ + group).push('/') + kind@).push('/') + relative@
        },
{
    if !safe || relative.is_empty() || (module && !representable(relative, Field::Mapping)) {
        return None;
    }
    let mut to = MODULE_ROOT.to_owned();
    to.push_str(match owner { Some(name) => name, None => "+include" });
    to.push('/');
    to.push_str(kind);
    to.push('/');
    to.push_str(relative);
    Some(to)
}

pub(super) open spec fn allowed(c: CompileAction) -> Option<(CxxStandard, (&'static str, u8))> {
    match (c.modules, c.standard) {
        (Some(m), LanguageStandard::Cxx(s)) if !c.clang_cl && c.pch.is_none()
            && c.arguments.instruction_sets@.len() == 0
            && cabin_build::layout::only_empty_header(c.arguments.provider_flags@)
            && c.arguments.extra_flags@.len() == 0 => {
                if m.format is Gcc { Some((s, ("GNU", 14u8))) }
                else if m.format is Clang { Some((s, ("Clang", 16u8))) }
                else { None }
            },
        _ => None,
    }
}

/// Only structured compile requirements have a relocatable representation.
fn settings(c: &CompileAction)
    -> (result: Option<(CxxStandard, (&'static str, u8))>)
    ensures result == allowed(*c),
{
    match (&c.modules, c.standard) {
        (Some(m), LanguageStandard::Cxx(s)) if !c.clang_cl && c.pch.is_none()
            && c.arguments.instruction_sets.is_empty()
            && cabin_build::layout::names_only_empty_header(&c.arguments.provider_flags)
            && c.arguments.extra_flags.is_empty() => {
                if matches!(m.format, cabin_build::ModuleFormat::Gcc) {
                    Some((s, ("GNU", 14)))
                } else if matches!(m.format, cabin_build::ModuleFormat::Clang) {
                    Some((s, ("Clang", 16)))
                } else {
                    None
                }
            },
        _ => None,
    }
}

pub(crate) fn configuration(modules: &[Interface]) -> (result: Option<&[Interface]>)
    ensures result == if modules.len() == 0 { None } else { Some(modules) },
{
    if modules.is_empty() {
        None
    } else {
        Some(modules)
    }
}

/// A consumer's explicit NOCONFIG mapping applies to the whole package.
pub(crate) fn initial_properties(modular: bool)
    -> (out: (&'static str, Vec<(&'static str, String)>))
    ensures if modular {
        &&& out.0 == "IMPORTED_LOCATION_NOCONFIG"
        &&& out.1.len() == 1
        &&& out.1@[0].0 == "IMPORTED_CONFIGURATIONS"
        &&& out.1@[0].1@ == "NOCONFIG"@
    } else { out.0 == "IMPORTED_LOCATION" && out.1.len() == 0 },
{
    let mut out = Vec::new();
    if modular {
        out.push(("IMPORTED_CONFIGURATIONS", "NOCONFIG".to_owned()));
        ("IMPORTED_LOCATION_NOCONFIG", out)
    } else {
        ("IMPORTED_LOCATION", out)
    }
}

pub(crate) const CONSUMER: &str = r#""$<$<OR:$<STREQUAL:$<TARGET_PROPERTY:NAME>,"#;
pub(crate) const LABELED: &str = ">,$<NOT:$<STREQUAL:$<TARGET_PROPERTY:PROJECT_LABEL>,";
pub(crate) const STORED: &str = ">>>:$<TARGET_PROPERTY:";

/// `CMake` compiles imported BMIs on a synthetic target which also consumes
/// the imported one and copies its `PROJECT_LABEL`, but not its name. The
/// caller labels a module target with its own name. Keep outgoing includes
/// and definitions out of that build alone: another library's interface
/// needs them, and a query without a consumer reads the target itself.
/// Keep their values out of the generator expression itself.
pub(crate) fn consumer_properties(
    target: &str, property: &'static str, storage: &'static str, values: String,
    modules: Option<&[Interface]>,
) -> (out: Vec<(&'static str, String)>)
    ensures
        if modules.is_some() {
            &&& out.len() == 2
            &&& out@[0] == (storage, values)
            &&& out@[1].0 == property
            &&& out@[1].1@ ==
                (CONSUMER@ + target@ + LABELED@ + target@ + STORED@ + target@).push(',') + storage@ + r#">>""#@
        } else {
            out@ == seq![(property, values)]
        },
{
    let mut out = Vec::new();
    let value = if modules.is_some() {
        out.push((storage, values));
        let mut expression = CONSUMER.to_owned();
        expression.push_str(target);
        expression.push_str(LABELED);
        expression.push_str(target);
        expression.push_str(STORED);
        expression.push_str(target);
        expression.push(',');
        expression.push_str(storage);
        expression.push_str(r#">>""#);
        expression
    } else {
        values
    };
    out.push((property, value));
    out
}

/// One plan selects one C++ compiler for all its libraries. Apply the
/// consumer's module tool requirements only if it exports an interface.
pub(crate) fn compiler(libraries: &[Library<'_>]) -> (result: Option<(&'static str, u8)>)
    ensures match result {
        None => forall|i: int| 0 <= i < libraries.len() ==>
            (#[trigger] libraries@[i].modules@).len() == 0,
        Some(tool) => exists|i: int| 0 <= i < libraries.len()
            && (#[trigger] libraries@[i].modules@).len() > 0
            && libraries@[i].modules@[0].compiler == tool,
    },
{
    for library in rows: libraries
        invariant forall|i: int| 0 <= i < rows.index() ==>
            (#[trigger] libraries@[i].modules@).len() == 0,
    {
        if let Some(modules) = configuration(&library.modules) {
            assert(libraries@[rows.index() as int].modules@ == library.modules@);
            return Some(modules[0].compiler);
        }
    }
    None
}

/// Mixing flattened and preserved directories can shadow relative
/// includes and make one header appear as two different files.
pub(crate) fn flat_headers(libraries: &[Library<'_>], present: bool) -> (flat: bool)
    ensures flat == (present && forall|i: int| 0 <= i < libraries.len() ==>
        (#[trigger] libraries@[i].modules@).len() == 0),
{
    present && compiler(libraries).is_none()
}

/// Source options follow the consumer configuration's flags. Undo its
/// implicit `-DNDEBUG`, then reproduce the driver's definitions in order.
pub(super) fn options(args: &CompileArguments) -> (out: Vec<String>)
    ensures
        out.len() == args.defines.len() + (if args.define_ndebug { 2int } else { 1int }),
        out@[0]@ == "-UNDEBUG"@,
        args.define_ndebug ==> out@[1]@ == "-DNDEBUG"@,
        forall|i: int| 0 <= i < args.defines.len() ==>
            "-D"@ + (#[trigger] args.defines@[i]@) ==
                out@[if args.define_ndebug { i + 2 } else { i + 1 }]@,
{
    let mut out = Vec::new();
    out.push("-UNDEBUG".to_owned());
    if args.define_ndebug {
        out.push("-DNDEBUG".to_owned());
    }
    for value in defs: &args.defines
        invariant
            out.len() == defs.index() + (if args.define_ndebug { 2int } else { 1int }),
            out@[0]@ == "-UNDEBUG"@,
            args.define_ndebug ==> out@[1]@ == "-DNDEBUG"@,
            forall|i: int| 0 <= i < defs.index() ==>
                "-D"@ + (#[trigger] args.defines@[i]@) ==
                    out@[if args.define_ndebug { i + 2 } else { i + 1 }]@,
    {
        let mut option = "-D".to_owned();
        option.push_str(value.as_str());
        out.push(option);
    }
    out
}

pub(super) open spec fn object_like(bytes: Seq<u8>) -> bool {
    !exists|i: int| 0 <= i < bytes.len()
        && #[trigger] bytes[i] == b'('
        && forall|j: int| 0 <= j < i ==> #[trigger] bytes[j] != b'='
}

/// `CMake` drops function-style macros from `COMPILE_DEFINITIONS`.
pub(super) fn object_macro(define: &str) -> (ok: bool)
    ensures ok == object_like(define.spec_bytes()),
{
    let name = cabin_core::macro_name(define);
    let n = name.len();
    let bytes = define.as_bytes();
    if n < bytes.len() && bytes[n] == b'(' {
        assert(forall|j: int| 0 <= j < n ==> name.spec_bytes()[j] == #[trigger] bytes@[j]);
        return false;
    }
    proof {
        assert forall|i: int| 0 <= i < bytes.len() && #[trigger] bytes@[i] == b'(' implies
            exists|j: int| 0 <= j < i && #[trigger] bytes@[j] == b'=' by {
            if i < n {
                assert(name.spec_bytes()[i] == bytes@[i]);
            } else {
                assert(bytes@[n as int] == b'=');
            }
        }
    }
    true
}

pub(super) open spec fn valid_define(define: String) -> bool {
    &&& valid(define@, Field::Definition)
    &&& object_like(vstd::utf8::encode_utf8(define@))
}

fn can_define(defines: &[String]) -> (ok: bool)
    ensures ok == forall|i: int| 0 <= i < defines.len() ==> valid_define(#[trigger] defines@[i]),
{
    for define in defs: defines
        invariant forall|i: int| 0 <= i < defs.index() ==> valid_define(#[trigger] defines@[i]),
    {
        let text = define.as_str();
        if !representable(text, Field::Definition) || !object_macro(text) {
            assert(!valid_define(defines@[defs.index() as int]));
            return false;
        }
    }
    true
}

/// The consumer must meet every visible interface's language requirement.
pub(crate) open spec fn highest(
    min: Option<CxxStandard>, modules: Seq<Interface>, count: int, out: Option<CxxStandard>,
) -> bool {
    match out {
        Some(s) => {
            &&& min == out || exists|i: int| 0 <= i < count && #[trigger] modules[i].standard == s
            &&& min matches Some(m) ==> cxx_place(m) <= cxx_place(s)
            &&& forall|i: int| 0 <= i < count ==>
                cxx_place(#[trigger] modules[i].standard) <= cxx_place(s)
        },
        None => min.is_none() && count == 0,
    }
}

pub(crate) fn standard(min: Option<CxxStandard>, modules: &[Interface]) -> (out: Option<CxxStandard>)
    ensures highest(min, modules@, modules.len() as int, out),
{
    let mut out = min;
    for m in rows: modules
        invariant highest(min, modules@, rows.index() as int, out),
    {
        assert(modules@[rows.index() as int].standard == m.standard);
        if match out { Some(s) => s < m.standard, None => true } {
            out = Some(m.standard);
        }
    }
    out
}

pub(super) struct Candidate<'a> {
    pub provider: &'a ModuleExport,
    pub module: CollatedModule,
    pub scan: &'a CompileAction,
}

pub(super) fn candidate<'a>(
    provider: &'a ModuleExport, module: CollatedModule, actions: &'a [BuildAction],
) -> (result: Result<(Candidate<'a>, &'a camino::Utf8PathBuf), String>)
    ensures match result {
        Ok((entry, report)) => {
            &&& entry.provider == provider && entry.module == module
            &&& actions@.contains(BuildAction::Compile(*entry.scan))
            &&& provider.provides(*entry.scan, module.interface@)
            &&& entry.scan.mode matches CompileMode::Scan { report: path, .. } && path == *report
        },
        Err(name) => name@ == module.name@ && forall|i: int| 0 <= i < actions.len() ==>
            !(#[trigger] actions@[i] matches BuildAction::Compile(c)
                && provider.provides(c, module.interface@)),
    },
{
    match provider.scan(actions, module.interface.as_str()) {
        Some((scan, report)) => Ok((Candidate { provider, module, scan }, report)),
        None => Err(module.name),
    }
}

/// The caller reads the report returned alongside this candidate.
/// Omit internal partitions before checking the import closure so a
/// public interface cannot depend on one.
pub(super) fn include<'a>(
    out: &mut Vec<Candidate<'a>>, entry: Candidate<'a>, interface: Option<bool>,
) -> (result: Result<(), String>)
    ensures
        final(out)@ == if interface == Some(true) { old(out)@.push(entry) } else { old(out)@ },
        match result {
            Ok(()) => interface.is_some(),
            Err(name) => interface.is_none() && name@ == entry.module.name@,
        },
{
    match interface {
        Some(true) => out.push(entry),
        Some(false) => {},
        None => return Err(entry.module.name),
    }
    Ok(())
}

pub(super) open spec fn provided(modules: Seq<Candidate>, name: Seq<char>, bmi: Option<Seq<char>>) -> bool {
    exists|i: int| 0 <= i < modules.len()
        && #[trigger] modules[i].module.name@ == name
        && (bmi matches Some(path) ==> modules[i].module.interface@ == path)
}

/// The name alone detects a duplicate. An import also has to resolve
/// to the very same compiled interface that the producer read.
fn supplies(modules: &[Candidate<'_>], name: &str, bmi: Option<&str>) -> (found: bool)
    ensures found == provided(modules@, name@, match bmi { Some(path) => Some(path@), None => None }),
{
    for m in rows: modules
        invariant forall|i: int| 0 <= i < rows.index() && #[trigger] modules@[i].module.name@ == name@
            ==> (bmi matches Some(path) && modules@[i].module.interface@ != path@),
    {
        if m.module.name.as_str() == name && match bmi {
            Some(path) => m.module.interface.as_str() == path,
            None => true,
        } {
            assert(modules@[rows.index() as int] == *m);
            return true;
        }
    }
    false
}

pub(super) open spec fn satisfied(modules: Seq<Candidate>, import: (String, String)) -> bool {
    provided(modules, import.0@, Some(import.1@))
}

pub(super) open spec fn resolved(modules: Seq<Candidate>, count: int) -> bool {
    forall|i: int, j: int| 0 <= i < count && 0 <= j < modules[i].module.imports.len() ==>
        satisfied(modules, #[trigger] modules[i].module.imports@[j])
}

/// Each collated import must have a source in this target's public file set.
fn missing<'a>(modules: &'a [Candidate<'_>]) -> (missing: Option<(&'a str, &'a str)>)
    ensures match missing {
        None => resolved(modules@, modules.len() as int),
        Some((user, name)) => exists|i: int, j: int| 0 <= i < modules.len()
            && 0 <= j < modules@[i].module.imports.len() && modules@[i].module.name@ == user@
            && (#[trigger] modules@[i].module.imports@[j]).0@ == name@
            && !satisfied(modules@, modules@[i].module.imports@[j]),
    },
{
    for m in rows: modules
        invariant resolved(modules@, rows.index() as int),
    {
        for import in deps: &m.module.imports
            invariant
                0 <= rows.index() < modules.len(),
                modules@[rows.index() as int] == *m,
                forall|j: int| 0 <= j < deps.index() ==>
                    satisfied(modules@, #[trigger] m.module.imports@[j]),
        {
            let (name, bmi) = import;
            if !supplies(modules, name.as_str(), Some(bmi.as_str())) {
                assert(modules@[rows.index() as int].module.imports@[deps.index() as int] == *import);
                assert(!satisfied(modules@, *import));
                return Some((m.module.name.as_str(), name.as_str()));
            }
        }
    }
    None
}

pub(super) struct Binding<'a> {
    pub entry: &'a Candidate<'a>,
    pub standard: CxxStandard,
    pub compiler: (&'static str, u8),
}

pub(super) open spec fn unique_name(modules: Seq<Candidate>, i: int) -> bool {
    let name = modules[i].module.name;
    &&& valid(name@, Field::Mapping)
    &&& !provided(modules.take(i), name@, None)
}

pub(super) open spec fn bound(modules: Seq<Candidate>, i: int, b: Binding) -> bool {
    &&& *b.entry == modules[i]
    &&& unique_name(modules, i)
    &&& allowed(*b.entry.scan) == Some((b.standard, b.compiler))
    &&& forall|j: int| 0 <= j < b.entry.scan.arguments.defines.len() ==>
        valid_define(#[trigger] b.entry.scan.arguments.defines@[j])
}

const BAD_DEFINITION: &str = "use relocatable object-like compile definitions for CMake";

pub(super) open spec fn eligible(modules: Seq<Candidate>, i: int) -> bool {
    let scan = modules[i].scan;
    &&& unique_name(modules, i)
    &&& allowed(*scan).is_some()
    &&& forall|j: int| 0 <= j < scan.arguments.defines.len() ==>
        valid_define(#[trigger] scan.arguments.defines@[j])
}

/// Keep each public declaration paired with its original scan, reject
/// duplicate names and resolve imports by name and compiled identity.
pub(super) fn select<'a>(
    target: &'a str, defines: &[String], modules: &'a [Candidate<'a>],
)
    -> (result: Result<Vec<Binding<'a>>, (&'a str, String)>)
    ensures
        (modules.len() == 0 || forall|i: int| 0 <= i < defines.len() ==> valid_define(#[trigger] defines@[i]))
            && (forall|i: int| 0 <= i < modules.len() ==> #[trigger] eligible(modules@, i))
            && resolved(modules@, modules.len() as int) ==> result.is_ok(),
        match result {
            Ok(bindings) => {
                &&& modules.len() == 0 || forall|i: int| 0 <= i < defines.len() ==>
                    valid_define(#[trigger] defines@[i])
                &&& bindings.len() == modules.len()
                &&& forall|i: int| 0 <= i < bindings.len() ==>
                    bound(modules@, i, #[trigger] bindings@[i])
                &&& resolved(modules@, modules.len() as int)
            },
            Err((user, _)) => user == target || exists|i: int| 0 <= i < modules.len()
                && #[trigger] modules@[i].module.name@ == user@,
        },
{
    if !modules.is_empty() && !can_define(defines) {
        return Err((target, BAD_DEFINITION.to_owned()));
    }
    let mut bindings = Vec::new();
    for entry in rows: modules
        invariant
            bindings.len() == rows.index(),
            forall|i: int| 0 <= i < bindings.len() ==>
                bound(modules@, i, #[trigger] bindings@[i]),
    {
        let name = entry.module.name.as_str();
        let ghost i = rows.index() as int;
        assert(modules@[i] == *entry);
        assert((forall|k: int| 0 <= k < modules.len() ==> #[trigger] eligible(modules@, k))
            ==> eligible(modules@, i));
        if !representable(name, Field::Mapping) {
            return Err((name, "CMake cannot map this module name".to_owned()));
        }
        let previous = modules.split_at(bindings.len()).0;
        if supplies(previous, name, None) {
            return Err((name, "two public interfaces declare this module".to_owned()));
        }
        let scan = entry.scan;
        let Some((standard, compiler)) = settings(scan) else {
            return Err((name, "use GCC or LLVM Clang without a precompiled header, instruction sets or \
                extra compiler flags (including CPPFLAGS and CXXFLAGS)".to_owned()));
        };
        if !can_define(&scan.arguments.defines) {
            return Err((name, BAD_DEFINITION.to_owned()));
        }
        let binding = Binding { entry, standard, compiler };
        assert(previous@ =~= modules@.take(i));
        assert(bound(modules@, i, binding));
        bindings.push(binding);
    }
    if let Some((user, name)) = missing(modules) {
        let mut reason = "import `".to_owned();
        reason.push_str(name);
        reason.push_str("` has no public interface to rebuild. Make its dependency public or move the import to an implementation unit");
        return Err((user, reason));
    }
    Ok(bindings)
}

pub(super) enum Input {
    Source,
    Header,
    Private,
    System,
}

pub(super) struct LocalRoots {
    pub package: bool,
    pub generated: bool,
    pub include: bool,
}

/// For an enumerated header the caller compares its path with each
/// public directory and each search directory of the selected scan.
pub(super) fn exposed(public: &[bool], searched: &[bool]) -> (yes: bool)
    ensures yes == (public@.contains(true) && searched@.contains(true)),
{
    public.contains(&true) && searched.contains(&true)
}

/// Each successful path-prefix match must give the same relative
/// search directory after stripping the header's suffix.
pub(super) fn include_base(slot: &mut Option<String>, base: Option<String>) -> (ok: bool)
    ensures
        ok == (base matches Some(value) && valid(value@, Field::Directory)
            && (old(slot).is_none() || old(slot).unwrap()@ == value@)),
        *final(slot) == if ok && old(slot).is_none() { base } else { *old(slot) },
{
    let Some(value) = base else {
        return false;
    };
    if !representable(value.as_str(), Field::Directory) {
        return false;
    }
    if let Some(current) = slot {
        return current.as_str() == value.as_str();
    }
    *slot = Some(value);
    true
}

/// Path equality, containment (both reported and canonical paths) and
/// lookup in the enumerated header set are filesystem observations.
/// `exposed` requires a match in both sets of include directories.
pub(super) fn classify(
    source: bool, exposed: bool, local: &LocalRoots,
) -> (input: Input)
    ensures input == if source { Input::Source }
        else if exposed { Input::Header }
        else if local.package || local.generated || local.include { Input::Private }
        else { Input::System },
{
    if source {
        return Input::Source;
    }
    if exposed {
        Input::Header
    } else if local.package || local.generated || local.include {
        Input::Private
    } else {
        Input::System
    }
}

pub(super) enum Missing {
    Source,
    Private(usize),
}

/// A valid report must witness the planned source and every project
/// prerequisite must be available. Diagnose the first private input.
pub(super) fn check_inputs(inputs: &[Input]) -> (result: Result<(), Missing>)
    ensures
        result.is_ok() == (inputs@.contains(Input::Source) && !inputs@.contains(Input::Private)),
        match result {
            Err(Missing::Private(i)) => i < inputs.len() && inputs@[i as int] is Private
                && forall|j: int| 0 <= j < i ==> !(#[trigger] inputs@[j] is Private),
            Err(Missing::Source) => !inputs@.contains(Input::Source) && !inputs@.contains(Input::Private),
            _ => true,
        },
{
    let mut source = false;
    let mut i = 0;
    while i < inputs.len()
        invariant
            i <= inputs.len(),
            source == (exists|j: int| 0 <= j < i && #[trigger] inputs@[j] == Input::Source),
            forall|j: int| 0 <= j < i ==> !(#[trigger] inputs@[j] is Private),
        decreases inputs.len() - i,
    {
        match inputs[i] {
            Input::Private => return Err(Missing::Private(i)),
            Input::Source => source = true,
            Input::Header | Input::System => (),
        }
        i += 1;
    }
    if source { Ok(()) } else { Err(Missing::Source) }
}

/// Keep the search order from the scan, irrespective of the order
/// in which the compiler listed headers in the depfile.
pub(super) fn include_order(entries: Vec<Option<String>>) -> (out: Vec<String>)
    ensures out@ == entries@.filter_map(|row: Option<String>| row),
{
    let ghost all = entries@;
    let mut out = Vec::new();
    for row in rows: entries
        invariant rows.seq() == all, out@ == all.take(rows.index()).filter_map(|r: Option<String>| r),
    {
        let ghost before = out@;
        if let Some(base) = row {
            out.push(base);
            assert(out@ =~= before + seq![base]);
        }
        proof {
            let i = rows.index() as int;
            let prefix = all.take(i + 1);
            assert(prefix.drop_last() =~= all.take(i));
            assert(prefix.last() == row);
            assert(out@ == prefix.filter_map(|r: Option<String>| r));
        };
    }
    assert(all.take(all.len() as int) =~= all);
    out
}

} // verus!
