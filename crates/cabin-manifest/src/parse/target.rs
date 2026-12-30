use crate::error::ManifestError;
use crate::raw::{RawDependency, RawStandardField, RawTarget};
use cabin_core::table::{Table, optional_table};
use cabin_core::{
    Condition, ConditionalInterfaceDefines, ConditionalSources, FpContract, Target, TargetKind,
    TargetName,
};
#[cfg(verus_only)]
use cabin_core::{
    TargetPlatform,
    condition::{applies, lemma_same_platform, platform_only, same_condition},
    model::{matching_sources, platform_rows},
};
use camino::Utf8PathBuf;
use serde::Deserialize;
use std::collections::BTreeMap;
use vstd::hash_map::StringHashMap;
use vstd::prelude::*;

#[allow(clippy::too_many_lines)] // one independent check per target field
pub(super) fn target_from_raw(name: String, raw: RawTarget) -> Result<Target, ManifestError> {
    let RawTarget {
        kind,
        sources,
        include_dirs,
        defines,
        interface_defines,
        deps,
        required_features,
        c_standard,
        cxx_standard,
        interface_c_standard,
        interface_cxx_standard,
        gnu_extensions,
        links,
        instruction_sets,
        fp_contract,
        float_store,
        strict_aliasing,
        wrapv,
        objc_arc,
        header_units,
        c_pch,
        cxx_pch,
        pch_exclude,
        import_std,
    } = raw;
    let pch = cabin_core::PrecompiledHeaders {
        c: c_pch,
        cxx: cxx_pch,
        exclude: pch_exclude,
    };

    let target_name = TargetName::new(name.clone())?;
    let kind = parse_target_kind(&name, &kind)?;

    if !valid_std_request(kind, import_std) {
        return Err(ManifestError::HeaderOnlyImportsStd { target: name });
    }
    if kind.is_header_only() && !sources.is_empty() {
        return Err(ManifestError::HeaderOnlyDeclaresSources { target: name });
    }
    if kind.is_header_only() && !defines.is_empty() {
        return Err(ManifestError::HeaderOnlyDeclaresDefines { target: name });
    }
    if kind.is_header_only() && !pch.is_empty() {
        return Err(ManifestError::HeaderOnlyDeclaresPch { target: name });
    }
    let strict_aliasing = strict_aliasing.unwrap_or(true);
    if !takes_compile_settings(
        kind,
        fp_contract,
        float_store,
        strict_aliasing,
        wrapv,
        objc_arc,
    ) {
        return Err(if fp_contract.is_some() {
            ManifestError::HeaderOnlyDeclaresFpContract { target: name }
        } else if float_store {
            ManifestError::HeaderOnlyDeclaresFloatStore { target: name }
        } else if !strict_aliasing {
            ManifestError::HeaderOnlyDeclaresStrictAliasing { target: name }
        } else if wrapv {
            ManifestError::HeaderOnlyDeclaresWrapv { target: name }
        } else {
            ManifestError::HeaderOnlyDeclaresObjcArc { target: name }
        });
    }
    check_interface_defines(&name, &interface_defines)?;
    for source in &sources {
        super::profile::local_path(source.as_str())?;
    }

    // `{ workspace = true }` is a `[package]`-level opt-in; a
    // target-level marker has no workspace tier to inherit from.
    // `{ workspace = false }` flows into the shared field
    // validation, which reports it as explicitly disabled.
    for (raw_field, field) in [
        (&c_standard, "c-standard"),
        (&cxx_standard, "cxx-standard"),
        (&interface_c_standard, "interface-c-standard"),
        (&interface_cxx_standard, "interface-cxx-standard"),
    ] {
        if matches!(raw_field, Some(RawStandardField::Marker(m)) if m.workspace) {
            return Err(ManifestError::WorkspaceStandardOnTarget {
                target: name.clone(),
                field,
            });
        }
    }

    let mut language = crate::parse::language_settings_from_raw(
        c_standard.as_ref(),
        cxx_standard.as_ref(),
        interface_c_standard.as_ref(),
        interface_cxx_standard.as_ref(),
        gnu_extensions,
    )?;
    language.import_std = import_std;
    // Interface fields describe what consumers of a library's
    // public headers need; an executable-like target or a plugin has
    // no consumers, so a declared interface field there is a mistake.
    if !kind.is_library_like() {
        let offending = if language.interface_c_standard.is_some() {
            Some("interface-c-standard")
        } else if language.interface_cxx_standard.is_some() {
            Some("interface-cxx-standard")
        } else if !interface_defines.is_empty() {
            Some("interface-defines")
        } else if kind == TargetKind::Plugin && deps.iter().any(|dep| dep.public) {
            // What names a plugin only has it built.
            Some("public")
        } else {
            None
        };
        if let Some(field) = offending {
            return Err(ManifestError::InterfaceFieldOnNonLibrary {
                target: name,
                kind: kind.as_str().to_owned(),
                field,
            });
        }
    }

    Ok(Target {
        name: target_name,
        kind,
        sources,
        include_dirs,
        defines,
        deps,
        required_features,
        language,
        links,
        interface_defines,
        conditional_sources: Vec::new(),
        conditional_interface_defines: Vec::new(),
        instruction_sets,
        fp_contract,
        float_store,
        strict_aliasing,
        wrapv,
        objc_arc,
        header_units,
        pch,
    })
}

/// Interface definitions reach consumers' compiles, registry
/// packages' included, so they get a strict grammar, and one list
/// defines each macro once.
fn check_interface_defines(target: &str, list: &[String]) -> Result<(), ManifestError> {
    let mut defined = std::collections::HashSet::new();
    if let Some(value) = list.iter().find(|value| {
        !cabin_core::is_valid_interface_define(value)
            || !defined.insert(value.split_once('=').map_or(value.as_str(), |(n, _)| n))
    }) {
        return Err(ManifestError::InvalidInterfaceDefine {
            target: target.to_owned(),
            value: value.clone(),
        });
    }
    Ok(())
}

verus! {

/// A `header-only` target compiles nothing these settings could reach.
#[allow(clippy::fn_params_excessive_bools)]
fn takes_compile_settings(
    kind: TargetKind,
    fp_contract: Option<FpContract>,
    float_store: bool,
    strict_aliasing: bool,
    wrapv: bool,
    objc_arc: bool,
) -> (taken: bool)
    ensures
        taken == (fp_contract is Some || float_store || !strict_aliasing || wrapv || objc_arc
            ==> !(kind is HeaderOnly)),
{
    !kind.is_header_only()
        || (fp_contract.is_none() && !float_store && strict_aliasing && !wrapv && !objc_arc)
}

fn valid_std_request(kind: TargetKind, enabled: bool) -> (valid: bool)
    ensures valid == (!enabled || !(kind is HeaderOnly)),
{
    !enabled || !kind.is_header_only()
}

proof fn lemma_append(
    rows: Seq<ConditionalSources>, start: int, row: ConditionalSources, p: TargetPlatform,
)
    requires
        0 <= start <= rows.len(),
        platform_rows(rows),
        platform_only(row.condition),
    ensures
        matching_sources(rows.push(row), start, p) == matching_sources(rows, start, p)
            + if applies(row.condition, p) { row.sources@.as_ref() } else { seq![] },
    decreases rows.len() - start,
{
    reveal_with_fuel(matching_sources, 2);
    if start < rows.len() {
        lemma_append(rows, start + 1, row, p);
    }
}

/// Each target sharing the condition takes its own source list. Appending
/// one row leaves all earlier platform selections in manifest order.
fn attach_sources(
    rows: &mut Vec<ConditionalSources>,
    kind: TargetKind,
    condition: &Condition,
    sources: &mut Vec<Utf8PathBuf>,
) -> (added: bool)
    ensures
        added == !(kind is HeaderOnly),
        !added ==> *final(rows) == *old(rows) && *final(sources) == *old(sources),
        added ==> {
            let row = final(rows)@.last();
            &&& final(sources)@.len() == 0
            &&& final(rows)@.len() == old(rows)@.len() + 1
            &&& final(rows)@.drop_last() == old(rows)@
            &&& same_condition(*condition, row.condition)
            &&& row.sources == *old(sources)
            &&& platform_rows(old(rows)@) && platform_only(*condition) ==> {
                &&& platform_rows(final(rows)@)
                &&& forall|p: TargetPlatform| #[trigger] matching_sources(final(rows)@, 0, p)
                    == matching_sources(old(rows)@, 0, p)
                        + if applies(*condition, p) { old(sources)@.as_ref() } else { seq![] }
            }
        },
{
    if kind.is_header_only() {
        return false;
    }
    let mut paths = Vec::new();
    std::mem::swap(sources, &mut paths);
    rows.push(ConditionalSources {
        condition: condition.clone(),
        sources: paths,
    });
    proof {
        let row = rows@.last();
        if platform_rows(old(rows)@) && platform_only(*condition) {
            lemma_same_platform(*condition, row.condition, arbitrary());
            assert forall|p: TargetPlatform| #[trigger] matching_sources(rows@, 0, p)
                == matching_sources(old(rows)@, 0, p)
                    + if applies(*condition, p) { old(sources)@.as_ref() } else { seq![] } by {
                lemma_same_platform(*condition, row.condition, p);
                lemma_append(old(rows)@, 0, row, p);
            }
        }
    }
    true
}

#[verifier::prophetic]
spec fn name_matches<T, N: Fn(&T) -> &TargetName>(
    project: N, target: &T, name: &str, matches: bool,
) -> bool {
    exists|key: &TargetName| #[trigger] project.ensures((target,), key)
        && matches == (key.spelling() == name@)
}

/// Whether a name `project` gives `target` is (`matches`) or is not
/// spelled `spelling`.
#[verifier::prophetic]
spec fn spells<T, N: Fn(&T) -> &TargetName>(
    project: N, target: &T, spelling: Seq<char>, matches: bool,
) -> bool {
    exists|key: &TargetName| #[trigger] project.ensures((target,), key)
        && matches == (key.spelling() == spelling)
}

/// `index` has the position of the first target spelled `spelling`,
/// or no entry when no target is.
#[verifier::prophetic]
spec fn indexed<T, N: Fn(&T) -> &TargetName>(
    index: Map<Seq<char>, usize>, project: N, targets: Seq<T>, spelling: Seq<char>,
) -> bool {
    if index.contains_key(spelling) {
        &&& index[spelling] < targets.len()
        &&& spells(project, &targets[index[spelling] as int], spelling, true)
        &&& forall|j: int| 0 <= j < index[spelling] ==>
            #[trigger] spells(project, &targets[j], spelling, false)
    } else {
        forall|j: int| 0 <= j < targets.len() ==>
            #[trigger] spells(project, &targets[j], spelling, false)
    }
}

#[verifier::prophetic]
spec fn indexes<T, N: Fn(&T) -> &TargetName>(
    index: StringHashMap<usize>, project: N, targets: Seq<T>,
) -> bool {
    &&& index.well_formed()
    &&& forall|spelling: Seq<char>| #[trigger] indexed(index@, project, targets, spelling)
}

/// One index over the targets serves every lookup by name.
#[verifier::loop_isolation(false)]
fn index_targets<T, N: Fn(&T) -> &TargetName>(
    targets: &[T], project: N,
) -> (index: StringHashMap<usize>)
    requires forall|t: &T| #[trigger] project.requires((t,)),
    ensures indexes(index, project, targets@),
{
    let mut index = StringHashMap::<usize>::new();
    let ghost mut spellings = Seq::<Seq<char>>::empty();
    for (i, target) in iter: targets.iter().enumerate()
        invariant
            index.well_formed(),
            spellings.len() == iter.index(),
            forall|j: int| 0 <= j < iter.index() ==>
                spells(project, &targets@[j], #[trigger] spellings[j], true),
            forall|j: int| 0 <= j < iter.index() ==> index@.contains_key(#[trigger] spellings[j]),
            forall|s: Seq<char>| #[trigger] index@.contains_key(s) ==> {
                &&& index@[s] < iter.index()
                &&& spellings[index@[s] as int] == s
                &&& forall|j: int| 0 <= j < index@[s] ==> #[trigger] spellings[j] != s
            },
    {
        let key = project(target);
        if index.get(key.as_str()).is_none() {
            index.insert(key.as_str().to_owned(), i);
        }
        proof {
            assert(spells(project, &targets@[i as int], key.spelling(), true));
            spellings = spellings.push(key.spelling());
        };
    }
    proof {
        assert forall|s: Seq<char>| #[trigger] indexed(index@, project, targets@, s) by {
            if index@.contains_key(s) {
                let i = index@[s] as int;
                assert(spells(project, &targets@[i], spellings[i], true));
                assert forall|j: int| 0 <= j < i implies
                    #[trigger] spells(project, &targets@[j], s, false) by {
                    assert(spells(project, &targets@[j], spellings[j], true));
                }
            } else {
                assert forall|j: int| 0 <= j < targets@.len() implies
                    #[trigger] spells(project, &targets@[j], s, false) by {
                    assert(index@.contains_key(spellings[j]));
                    assert(spells(project, &targets@[j], spellings[j], true));
                }
            }
        }
    }
    index
}

/// Look `name` up in the index of these targets. Only the first exact
/// match can receive the table's changes.
// `project` only appears in the contract.
#[allow(unused_variables)]
fn find_target<'a, T, N: Fn(&T) -> &TargetName>(
    targets: &'a mut [T], index: &StringHashMap<usize>, name: &str, project: N,
) -> (found: Option<&'a mut T>)
    requires
        forall|t: &T| #[trigger] project.requires((t,)),
        indexes(*index, project, old(targets)@),
    ensures
        match found {
            Some(target) => exists|i: int| {
                &&& 0 <= i < old(targets)@.len()
                &&& #[trigger] name_matches(project, &old(targets)@[i], name, true)
                &&& forall|j: int| 0 <= j < i ==>
                    #[trigger] name_matches(project, &old(targets)@[j], name, false)
                &&& *target == old(targets)@[i]
                &&& final(targets)@ == old(targets)@.update(i, *final(target))
            },
            None => {
                &&& final(targets)@ == old(targets)@
                &&& forall|i: int| 0 <= i < old(targets)@.len() ==>
                    #[trigger] name_matches(project, &old(targets)@[i], name, false)
            },
        },
{
    assert(indexed(index@, project, old(targets)@, name@));
    if let Some(&i) = index.get(name) {
        proof {
            assert(spells(project, &old(targets)@[i as int], name@, true));
            assert(name_matches(project, &old(targets)@[i as int], name, true));
            assert forall|j: int| 0 <= j < i implies
                #[trigger] name_matches(project, &old(targets)@[j], name, false) by {
                assert(spells(project, &old(targets)@[j], name@, false));
            }
        }
        Some(&mut targets[i])
    } else {
        proof {
            assert forall|j: int| 0 <= j < old(targets)@.len() implies
                #[trigger] name_matches(project, &old(targets)@[j], name, false) by {
                assert(spells(project, &old(targets)@[j], name@, false));
            }
        }
        None
    }
}

} // verus!

/// Fold each `[target.'cfg(...)'.sources]` and
/// `[target.'cfg(...)'.interface-defines]` table onto the targets it
/// names, in manifest order.
pub(super) fn attach_conditional_lists(
    targets: &mut [Target],
    conditional_targets: &mut [RawConditionalTarget],
) -> Result<(), ManifestError> {
    // `find_target` requires this index to match `targets`, and Verus
    // does not check this caller: the loop must not rename, reorder or
    // replace a target.
    let index = index_targets(targets, target_name);
    for cond_target in conditional_targets {
        let condition = &cond_target.condition;
        for (name, sources) in &mut cond_target.sources {
            let target = named_target(targets, &index, condition, "sources", name)?;
            if !attach_sources(
                &mut target.conditional_sources,
                target.kind,
                condition,
                sources,
            ) {
                return Err(ManifestError::HeaderOnlyDeclaresSources {
                    target: name.clone(),
                });
            }
        }
        for (name, defines) in &cond_target.interface_defines {
            let target = named_target(targets, &index, condition, "interface-defines", name)?;
            if !target.kind.is_library_like() {
                return Err(ManifestError::InterfaceFieldOnNonLibrary {
                    target: name.clone(),
                    kind: target.kind.as_str().to_owned(),
                    field: "interface-defines",
                });
            }
            check_interface_defines(name, defines)?;
            target
                .conditional_interface_defines
                .push(ConditionalInterfaceDefines {
                    condition: condition.clone(),
                    defines: defines.clone(),
                });
        }
    }
    Ok(())
}

fn target_name(target: &Target) -> &TargetName {
    &target.name
}

fn named_target<'a>(
    targets: &'a mut [Target],
    index: &StringHashMap<usize>,
    condition: &Condition,
    table: &'static str,
    name: &str,
) -> Result<&'a mut Target, ManifestError> {
    find_target(targets, index, name, target_name).ok_or_else(|| {
        ManifestError::ConditionalSourcesUnknownTarget {
            condition: condition.to_string(),
            table,
            target: name.to_owned(),
        }
    })
}

/// Parsed contents of one `[target.'cfg(...)']` entry, captured
/// up-front so its dependency, toolchain, profile, source, and
/// interface-define tables can be folded into the package model and root settings
/// alongside their unconditional counterparts.
/// Condition checking needs only the presence of dependencies,
/// independently of how their values are parsed.
#[verus_verify]
pub(super) struct RawConditionalTarget<D = RawDependency> {
    pub(super) condition: Condition,
    pub(super) deps: BTreeMap<String, D>,
    pub(super) dev_deps: BTreeMap<String, D>,
    pub(super) build_deps: BTreeMap<String, D>,
    pub(super) toolchain: Option<crate::raw::RawToolchain>,
    pub(super) profile: Option<crate::raw::RawProfileFlags>,
    pub(super) named_profiles: Vec<(cabin_core::ProfileName, crate::raw::RawProfileFlags)>,
    /// Target name -> sources added on matching hosts.
    pub(super) sources: BTreeMap<String, Vec<Utf8PathBuf>>,
    /// Target name -> interface definitions added on matching platforms.
    pub(super) interface_defines: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConditionalTargetTable {
    #[serde(default)]
    dependencies: BTreeMap<String, RawDependency>,
    #[serde(default, rename = "dev-dependencies")]
    dev_dependencies: BTreeMap<String, RawDependency>,
    #[serde(default, rename = "build-dependencies")]
    build_dependencies: BTreeMap<String, RawDependency>,
    #[serde(default, deserialize_with = "optional_table")]
    toolchain: Option<crate::raw::RawToolchain>,
    #[serde(default)]
    profile: Option<toml::Table>,
    #[serde(default)]
    sources: BTreeMap<String, Vec<Utf8PathBuf>>,
    #[serde(default, rename = "interface-defines")]
    interface_defines: BTreeMap<String, Vec<String>>,
}

/// Whether a `[target.<NAME>]` entry name should be interpreted
/// as a `cfg(...)` expression.  Cabin's existing buildable-target
/// names cannot contain whitespace or parentheses, so the rule
/// is unambiguous: any name that lexically starts with `cfg(`
/// and ends with `)` is treated as a cfg expression.
pub(super) fn is_cfg_expression(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.starts_with("cfg(") && trimmed.ends_with(')')
}

pub(super) fn parse_conditional_target_entry(
    raw_target_name: &str,
    raw_value: toml::Value,
) -> Result<RawConditionalTarget, ManifestError> {
    let condition = Condition::parse_cfg(raw_target_name).map_err(|source| {
        ManifestError::InvalidTargetCfg {
            raw: raw_target_name.to_owned(),
            source,
        }
    })?;
    let Table::<RawConditionalTargetTable>(typed) =
        raw_value.try_into().map_err(|err: toml::de::Error| {
            ManifestError::InvalidConditionalTargetTable {
                raw: raw_target_name.to_owned(),
                source: Box::new(err.into()),
            }
        })?;
    for source in typed.sources.values().flatten() {
        super::profile::local_path(source.as_str())?;
    }
    let (profile, named_profiles) = parse_conditional_profile(raw_target_name, typed.profile)?;
    Ok(RawConditionalTarget {
        condition,
        deps: typed.dependencies,
        dev_deps: typed.dev_dependencies,
        build_deps: typed.build_dependencies,
        toolchain: typed.toolchain,
        profile,
        named_profiles,
        sources: typed.sources,
        interface_defines: typed.interface_defines,
    })
}

type ParsedConditionalProfile = (
    Option<crate::raw::RawProfileFlags>,
    Vec<(cabin_core::ProfileName, crate::raw::RawProfileFlags)>,
);

fn parse_conditional_profile(
    raw_target_name: &str,
    raw: Option<toml::Table>,
) -> Result<ParsedConditionalProfile, ManifestError> {
    let Some(raw) = raw else {
        return Ok((None, Vec::new()));
    };
    let mut general = toml::Table::new();
    let mut named = Vec::new();
    for (key, value) in raw {
        if let toml::Value::Table(fields) = &value {
            let profile =
                cabin_core::ProfileName::new(key).map_err(ManifestError::InvalidProfileName)?;
            validate_named_overlay_fields(raw_target_name, &profile, fields)?;
            let flags = value.try_into().map_err(|source| {
                ManifestError::InvalidConditionalTargetTable {
                    raw: raw_target_name.to_owned(),
                    source: Box::new(source.into()),
                }
            })?;
            named.push((profile, flags));
        } else {
            general.insert(key, value);
        }
    }
    let general = if general.is_empty() {
        None
    } else {
        Some(toml::Value::Table(general).try_into().map_err(|source| {
            ManifestError::InvalidConditionalTargetTable {
                raw: raw_target_name.to_owned(),
                source: Box::new(source.into()),
            }
        })?)
    };
    Ok((general, named))
}

/// The keys that `[target.'cfg(...)'.profile.<name>]` may hold.
///
/// Verus has no model of the parsed table.  Of its keys,
/// `target_named_profile_overlay_accepts_all_array_fields` covers those that
/// pass, `target_named_profile_overlay_rejects_definition_and_unknown_fields`
/// the others.
fn validate_named_overlay_fields(
    raw_target_name: &str,
    profile: &cabin_core::ProfileName,
    fields: &toml::Table,
) -> Result<(), ManifestError> {
    let table = named_overlay_table(raw_target_name, profile);
    for field in fields.keys() {
        match field.as_str() {
            "defines" | "include-dirs" | "cflags" | "cxxflags" | "ldflags" | "link-libs"
            | "frameworks" | "weak-frameworks" => {}
            "inherits" => {
                return Err(ManifestError::NamedTargetProfileInherits {
                    table,
                    profile: profile.as_str().to_owned(),
                });
            }
            "debug" | "opt-level" | "assertions" | "toolchain" => {
                return Err(ManifestError::NamedTargetProfileField {
                    table,
                    field: field.clone(),
                });
            }
            _ => {
                return Err(ManifestError::UnknownNamedTargetProfileField {
                    table,
                    field: field.clone(),
                });
            }
        }
    }
    Ok(())
}

fn named_overlay_table(raw_target_name: &str, profile: &cabin_core::ProfileName) -> String {
    let profile = if profile.as_str().contains('.') {
        format!("'{}'", profile.as_str())
    } else {
        profile.as_str().to_owned()
    };
    format!("`[target.'{raw_target_name}'.profile.{profile}]`")
}

pub(super) fn parse_target_table(
    raw: BTreeMap<String, toml::Value>,
) -> Result<BTreeMap<String, RawTarget>, ManifestError> {
    let mut out = BTreeMap::new();
    for (name, value) in raw {
        let Table::<RawTarget>(typed) = value.try_into().map_err(ManifestError::from)?;
        out.insert(name, typed);
    }
    Ok(out)
}

pub(super) fn parse_target_kind(
    target_name: &str,
    value: &str,
) -> Result<TargetKind, ManifestError> {
    match value {
        "library" => Ok(TargetKind::Library),
        "shared-library" => Ok(TargetKind::SharedLibrary),
        "plugin" => Ok(TargetKind::Plugin),
        "header-only" => Ok(TargetKind::HeaderOnly),
        "executable" => Ok(TargetKind::Executable),
        "test" => Ok(TargetKind::Test),
        "example" => Ok(TargetKind::Example),
        other => Err(ManifestError::UnknownTargetType {
            target: target_name.to_owned(),
            value: other.to_owned(),
        }),
    }
}
