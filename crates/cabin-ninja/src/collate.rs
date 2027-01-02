//! Collation of one target's C++ module scans.
//!
//! No compile of a C++ source that imports a module can start before
//! the compile of the module's own source has written its compiled
//! interface, and which source declares which module is known only
//! once the compiler has scanned them.  Ninja therefore runs, per
//! target, the scans, then [`collate_modules`], which reads their
//! reports (the P1689 format GCC, Clang, and MSVC share) and writes:
//!
//! - a dyndep file, which tells Ninja the compiled interface each
//!   compile writes and those it reads, and so the build order;
//! - a module map per compile ([`ModuleFormat::map`]), which tells the
//!   compiler where those files are; and
//! - a table of the modules the target declares, which the collations
//!   of the targets depending on it read the same way.
//!
//! A source imports the modules of its own target and of the targets
//! its target sees the headers of: its direct dependencies and what
//! they re-export through `public` edges.  With `import-std` it can
//! also import the standard library modules.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use vstd::prelude::*;

use cabin_driver::{CollateAction, ModuleFormat};

use crate::NinjaError;
#[cfg(verus_only)]
use crate::dyndep::strings;
use crate::dyndep::{self, Row};
use crate::reads::{Declared, Failure, Import, ReadMaps, lookup, resolve};
#[cfg(verus_only)]
use crate::reads::{lemma_text_order, named_value, resolved, tables_sound};
use crate::writer::Changed;
#[cfg(verus_only)]
use vstd::{
    laws_cmp::obeys_cmp,
    std_specs::{btree::btree_map_inv, cmp::OrdSpec, iter::IteratorSpec},
};

#[derive(Debug, thiserror::Error)]
pub enum CollateError {
    #[error("failed to read {path}", path = path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("{path} is not what Cabin or the compiler's module scanner writes", path = path.display())]
    Parse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },

    #[error(transparent)]
    Write(#[from] NinjaError),

    #[error(
        "`{source_file}` declares no module, which its extension says it does; name a source no other source imports `.cc`, `.cpp`, or `.cxx`"
    )]
    NoModuleDeclared { source_file: String },

    #[error(
        "`{source_file}` declares the module `{module}`, which only a source named `.cppm`, `.ccm`, `.cxxm`, `.c++m`, or `.ixx` may"
    )]
    ModuleInPlainSource { source_file: String, module: String },

    #[error("the module `{module}` is declared twice: by `{first}` and by `{second}`")]
    DeclaredTwice {
        module: String,
        first: String,
        second: String,
    },

    #[error(
        "`{source_file}` imports the module `{module}`, which neither `{target}` nor a target it depends on declares{}",
        import_hint(.module)
    )]
    NotDeclared {
        source_file: String,
        module: String,
        target: String,
    },

    #[error(
        "`{source_file}` imports the module `{module}` of `{provider}`, which `{target}` reaches only through another target's private dependency or a library that C++ cannot use; name `{provider}` in the `deps` of `{target}`"
    )]
    NotVisible {
        source_file: String,
        module: String,
        provider: String,
        target: String,
    },

    #[error(
        "`{source_file}` compiles as {ours} and imports the module `{module}`, which `{provider}` compiles as {theirs}; a module and what imports it must compile as one C++ standard"
    )]
    StandardMismatch {
        source_file: String,
        ours: String,
        module: String,
        provider: String,
        theirs: String,
    },

    #[error("the modules of `{target}` import each other in a cycle: {cycle}")]
    Cycle { target: String, cycle: String },

    #[error(
        "the installed standard module source `{source_file}` declares `{module}`, expected `{expected}`"
    )]
    WrongStd {
        source_file: String,
        module: String,
        expected: &'static str,
    },

    #[error(
        "`{target}` imports incompatible `std` modules, directly or through a named module. Use the same compiler flags for their providers"
    )]
    IncompatibleStd { target: String },
}

/// What a collation is asked: a [`CollateAction`], as the build file
/// hands it over.
#[derive(Serialize, Deserialize)]
#[serde(remote = "Request")]
#[verus_verify]
struct Request {
    target: String,
    #[serde(with = "module_format")]
    format: ModuleFormat,
    standard: String,
    units: Vec<Unit>,
    dependencies: Vec<Dependency>,
    dyndep: String,
    table: String,
}

cabin_core::impl_serde!(Serialize, Deserialize for Request);

mod module_format {
    use cabin_driver::ModuleFormat;
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    // Serde passes the field by reference.
    #[allow(clippy::trivially_copy_pass_by_ref)]
    pub(super) fn serialize<S: Serializer>(format: &ModuleFormat, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(format.as_str())
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<ModuleFormat, D::Error> {
        let name = String::deserialize(d)?;
        ModuleFormat::from_name(&name).ok_or_else(|| D::Error::custom("unknown module format"))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Unit")]
#[verus_verify]
struct Unit {
    source: String,
    scan: String,
    output: String,
    map: String,
    interface: Option<String>,
    /// The header units the source imports, by the path GCC gives them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    headers: Vec<(String, String)>,
}

cabin_core::impl_serde!(Serialize, Deserialize for Unit);

#[derive(Serialize, Deserialize)]
#[serde(remote = "Dependency")]
#[verus_verify]
struct Dependency {
    table: String,
    visible: bool,
}

cabin_core::impl_serde!(Serialize, Deserialize for Dependency);

/// The modules one target declares.
#[derive(Serialize, Deserialize)]
#[serde(remote = "Table")]
#[verus_verify]
struct Table {
    target: String,
    standard: String,
    modules: BTreeMap<String, Module>,
}

cabin_core::impl_serde!(Serialize, Deserialize for Table);

#[derive(Serialize, Deserialize)]
#[serde(remote = "Module")]
#[verus_verify]
struct Module {
    /// The compiled module interface.
    interface: String,
    /// The compiled interface of every module a compile importing
    /// this one reads with it, by module name.
    imports: BTreeMap<String, String>,
}

cabin_core::impl_serde!(Serialize, Deserialize for Module);

/// One declared name and the compiled interfaces needed to import it.
#[verus_verify]
pub struct CollatedModule {
    pub name: String,
    pub interface: String,
    pub imports: Vec<(String, String)>,
}

verus! {

impl Table {
    fn declares_for(&self, target: &str) -> (ok: bool)
        ensures ok == (self.target@ == target@ && !self.modules@.is_empty()),
    {
        self.target.as_str() == target && !self.modules.is_empty()
    }
}

} // verus!

/// Read an executed collation, returning `None` if the table does
/// not declare modules for the target that the plan names.
///
/// # Errors
/// If the table is missing, unreadable or malformed.
pub fn read_modules(
    path: &camino::Utf8Path,
    target: &str,
) -> Result<Option<impl Iterator<Item = CollatedModule>>, CollateError> {
    let table: Table = read(path.as_str())?;
    Ok(table.declares_for(target).then(|| {
        table
            .modules
            .into_iter()
            .map(|(name, module)| CollatedModule {
                name,
                interface: module.interface,
                imports: module.imports.into_iter().collect(),
            })
    }))
}

impl CollatedModule {
    /// Check the declaration of this module in its planned scan report.
    /// An internal partition contributes no interface source to an export.
    ///
    /// # Errors
    /// When the report is missing, unreadable or malformed.
    pub fn is_interface(&self, report: &camino::Utf8Path) -> Result<Option<bool>, CollateError> {
        let scan: Scan = read(report.as_str())?;
        Ok(scan.is_interface(&self.name))
    }
}

/// The parts of a P1689 report a collation reads.
#[derive(Deserialize)]
#[serde(remote = "Scan")]
#[verus_verify]
struct Scan {
    #[serde(default)]
    rules: Vec<Rule>,
}

cabin_core::impl_serde!(Deserialize for Scan);

#[derive(Deserialize)]
#[serde(remote = "Rule")]
#[verus_verify]
struct Rule {
    #[serde(default)]
    provides: Vec<Named>,
    #[serde(default)]
    requires: Vec<Named>,
}

cabin_core::impl_serde!(Deserialize for Rule);

#[derive(Deserialize)]
#[serde(remote = "Named")]
#[verus_verify]
struct Named {
    #[serde(rename = "logical-name")]
    name: String,
    #[serde(rename = "is-interface")]
    is_interface: Option<bool>,
    #[serde(rename = "lookup-method", default)]
    lookup: Lookup,
}

cabin_core::impl_serde!(Deserialize for Named);

/// How a source names what it imports. cl reports a header unit by the
/// kind of its include search.
#[derive(Default, Deserialize)]
#[serde(remote = "Lookup", rename_all = "kebab-case")]
#[verus_verify]
enum Lookup {
    #[default]
    ByName,
    IncludeAngle,
    IncludeQuote,
}

cabin_core::impl_serde!(Deserialize for Lookup);

/// The request [`collate_modules`] reads for `action`, on one line.
pub(crate) fn request(action: &CollateAction) -> String {
    let request = Request {
        target: action.target.clone(),
        format: action.format,
        standard: action.standard.clone(),
        units: action
            .units
            .iter()
            .map(|unit| Unit {
                source: unit.source.to_string(),
                scan: unit.scan.to_string(),
                output: unit.output.to_string(),
                map: unit.map.to_string(),
                interface: unit.interface.as_ref().map(ToString::to_string),
                headers: unit
                    .headers
                    .iter()
                    .map(|(header, file)| (header.to_string(), file.to_string()))
                    .collect(),
            })
            .collect(),
        dependencies: action
            .dependencies
            .iter()
            .map(|(table, visible)| Dependency {
                table: table.to_string(),
                visible: *visible,
            })
            .collect(),
        dyndep: action.dyndep.to_string(),
        table: action.table.to_string(),
    };
    serde_json::to_string(&request).expect("strings serialize")
}

fn read<T: for<'de> Deserialize<'de>>(path: &str) -> Result<T, CollateError> {
    let path = Path::new(path);
    let content = std::fs::read(path).map_err(|source| CollateError::Read {
        path: path.to_owned(),
        source,
    })?;
    serde_json::from_slice(&content).map_err(|source| CollateError::Parse {
        path: path.to_owned(),
        source,
    })
}

/// One of the target's sources, as its scan reports it.
#[verus_verify]
struct Scanned<'a> {
    unit: &'a Unit,
    /// The module it declares, and the compiled interface of it.
    declares: Option<(String, &'a str)>,
    internal_partition: bool,
    imports: Vec<String>,
}

verus! {

/// The first declaration is complete for a scan of one translation unit
/// reporting at most one provided module.
spec fn declarations(rules: Seq<Rule>) -> Seq<Named> {
    rules.flat_map(|r: Rule| r.provides@)
}

spec fn required(rules: Seq<Rule>) -> Seq<Named> {
    rules.flat_map(|r: Rule| r.requires@)
}

spec fn import_names(imports: Seq<Named>) -> Seq<Seq<char>> {
    imports.map_values(|n: Named| n.name@)
}

/// GCC reports an imported header unit as a module named by its path.
spec fn is_header(unit: &Unit, import: Named) -> bool {
    !(import.lookup is ByName)
        || exists|i: int| 0 <= i < unit.headers@.len() && #[trigger] unit.headers@[i].0@ == import.name@
}

impl Unit {
    fn has_header(&self, import: &Named) -> (found: bool)
        ensures found == is_header(self, *import),
    {
        if !matches!(import.lookup, Lookup::ByName) {
            return true;
        }
        for row in rows: &self.headers
            invariant
                import.lookup is ByName,
                forall|i: int| 0 <= i < rows.index() ==> #[trigger] self.headers@[i].0@ != import.name@,
        {
            if row.0.as_str() == import.name.as_str() {
                assert(self.headers@[rows.index()].0@ == import.name@);
                return true;
            }
        }
        false
    }
}

enum DeclarationError {
    Missing,
    Unexpected(String),
}

impl Scan {
    spec fn interprets(&self, unit: &Unit, result: Result<Scanned, DeclarationError>) -> bool {
        let names = declarations(self.rules@);
        match result {
            Ok(source) => {
                &&& source.unit == unit
                &&& source.internal_partition == (names.len() > 0 && names[0].is_interface == Some(false))
                &&& source.imports@.map_values(|s: String| s@)
                    == import_names(required(self.rules@).filter(|import| !is_header(unit, import)))
                &&& match (source.declares, unit.interface) {
                    (None, None) => names.len() == 0,
                    (Some((name, path)), Some(output)) =>
                        names.len() > 0 && name@ == names[0].name@ && path@ == output@,
                    _ => false,
                }
            },
            Err(DeclarationError::Missing) => names.len() == 0 && unit.interface is Some,
            Err(DeclarationError::Unexpected(module)) =>
                names.len() > 0 && unit.interface is None && module@ == names[0].name@,
        }
    }

    fn declaration(&self) -> (provided: Option<&Named>)
        ensures match provided {
            Some(module) => declarations(self.rules@).len() > 0 && *module == declarations(self.rules@)[0],
            None => declarations(self.rules@).len() == 0,
        },
    {
        let mut provided: Option<&Named> = None;
        for rule in rules: &self.rules
            invariant ({
                let names = declarations(self.rules@.take(rules.index()));
                match provided {
                    Some(module) => names.len() > 0 && *module == names[0],
                    None => names.len() == 0,
                }
            }),
        {
            proof {
                self.rules@.lemma_flat_map_take_append(|r: Rule| r.provides@, rules.index());
            }
            if provided.is_none() {
                provided = rule.provides.first();
            }
        }
        assert(self.rules@.take(self.rules@.len() as int) =~= self.rules@);
        provided
    }

    /// P1689 defaults an absent is-interface field to true.
    fn is_interface(&self, name: &str) -> (result: Option<bool>)
        ensures ({
            let names = declarations(self.rules@);
            if names.len() > 0 && names[0].name@ == name@ {
                result == Some(names[0].is_interface != Some(false))
            } else {
                result.is_none()
            }
        }),
    {
        match self.declaration() {
            Some(module) if module.name.as_str() == name => Some(!matches!(module.is_interface, Some(false))),
            _ => None,
        }
    }

    fn source<'a>(&self, unit: &'a Unit) -> (result: Result<Scanned<'a>, DeclarationError>)
        ensures self.interprets(unit, result),
    {
        let mut imports: Vec<String> = Vec::new();
        let ghost named = |import: Named| !is_header(unit, import);
        proof { reveal(Seq::<_>::filter); }
        for rule in rules: &self.rules
            invariant
                named == |import: Named| !is_header(unit, import),
                imports@.map_values(|s: String| s@)
                    == import_names(required(self.rules@.take(rules.index())).filter(named)),
        {
            let ghost i = rules.index();
            proof {
                self.rules@.lemma_flat_map_take_append(|r: Rule| r.requires@, i);
            }
            let ghost prior = required(self.rules@.take(i));
            for import in row: &rule.requires
                invariant
                    named == |import: Named| !is_header(unit, import),
                    imports@.map_values(|s: String| s@)
                        == import_names((prior + rule.requires@.take(row.index())).filter(named)),
            {
                let ghost before = imports@.map_values(|s: String| s@);
                if !unit.has_header(import) {
                    imports.push(import.name.clone());
                    assert(imports@.map_values(|s: String| s@) =~= before.push(import.name@));
                }
                proof {
                    let j = row.index();
                    assert(*import == rule.requires@[j]);
                    let earlier = prior + rule.requires@.take(j);
                    let now = prior + rule.requires@.take(j + 1);
                    assert(now =~= earlier.push(*import));
                    assert(now.drop_last() =~= earlier);
                    reveal(Seq::<_>::filter);
                    assert(import_names(earlier.filter(named).push(*import))
                        =~= import_names(earlier.filter(named)).push(import.name@));
                };
            }
            assert(rule.requires@.take(rule.requires@.len() as int) =~= rule.requires@);
        }
        assert(self.rules@.take(self.rules@.len() as int) =~= self.rules@);
        let provided = self.declaration();
        let declares = match (provided, &unit.interface) {
            (None, Some(_)) => return Err(DeclarationError::Missing),
            (Some(module), None) => return Err(DeclarationError::Unexpected(module.name.clone())),
            (Some(module), Some(interface)) => Some((module.name.clone(), interface.as_str())),
            (None, None) => None,
        };
        let internal_partition = matches!(provided, Some(m) if matches!(m.is_interface, Some(false)));
        Ok(Scanned { unit, declares, internal_partition, imports })
    }
}


struct Local<'a> {
    scanned: Vec<Scanned<'a>>,
    own: BTreeMap<String, usize>,
}

enum ScanFailure<'a, E> {
    Reported(E),
    Declaration(&'a Unit, DeclarationError),
    Duplicate(String, usize, &'a Unit),
}

spec fn local_sound(own: &BTreeMap<String, usize>, scanned: Seq<Scanned>) -> bool {
    &&& btree_map_inv(own)
    &&& forall|key: String| #[trigger] own@.contains_key(key) ==> {
        let d = own@[key];
        &&& d < scanned.len()
        &&& scanned[d as int].declares matches Some((name, _)) && name@ == key@
    }
}

/// Every declaration points back to its source. Along with local_sound,
/// this rules out both duplicate declarations and missing entries.
spec fn indexed(own: &BTreeMap<String, usize>, scanned: Seq<Scanned>) -> bool {
    &&& local_sound(own, scanned)
    &&& forall|i: int| 0 <= i < scanned.len() ==>
        (#[trigger] scanned[i].declares matches Some((name, _))
            ==> exists|key: String| #[trigger] own@.contains_key(key) && key@ == name@ && own@[key] == i)
}

#[verifier::prophetic]
spec fn observed<E, F: Fn(&str) -> Result<Scan, E>>(
    read: F, unit: &Unit, result: Result<Scanned, DeclarationError>,
) -> bool {
    exists|path: &str, scan: Scan| #[trigger] read.ensures((path,), Ok(scan))
        && path@ == unit.scan@ && scan.interprets(unit, result)
}

#[verifier::prophetic]
spec fn prefix<E, F: Fn(&str) -> Result<Scan, E>>(
    read: F, units: Seq<Unit>, scanned: Seq<Scanned>, own: &BTreeMap<String, usize>,
) -> bool {
    &&& scanned.len() <= units.len()
    &&& forall|i: int| 0 <= i < scanned.len()
        ==> #[trigger] observed(read, &units[i], Ok(scanned[i]))
    &&& indexed(own, scanned)
}

#[verifier::prophetic]
spec fn failed_read<E, F: Fn(&str) -> Result<Scan, E>>(read: F, unit: &Unit, e: E) -> bool {
    exists|path: &str| #[trigger] read.ensures((path,), Err(e)) && path@ == unit.scan@
}

#[verifier::prophetic]
spec fn stopped<E, F: Fn(&str) -> Result<Scan, E>>(
    read: F, units: Seq<Unit>, scanned: Seq<Scanned>, own: &BTreeMap<String, usize>,
    error: ScanFailure<E>,
) -> bool {
    &&& prefix(read, units, scanned, own)
    &&& scanned.len() < units.len()
    &&& {
        let unit = &units[scanned.len() as int];
        match error {
            ScanFailure::Reported(e) => failed_read(read, unit, e),
            ScanFailure::Declaration(u, e) => u == unit && observed(read, unit, Err(e)),
            ScanFailure::Duplicate(module, first, second) => {
                &&& second == unit
                &&& first < scanned.len()
                &&& scanned[first as int].declares matches Some((name, _)) && name@ == module@
                &&& exists|s: Scanned| #[trigger] observed(read, unit, Ok(s))
                    && (s.declares matches Some((name, _)) && name@ == module@)
            },
        }
    }
}

/// The reader accepts every scan path, reporting I/O and parse errors
/// as values. Its postcondition describes the possible reports for a
/// path. String ordering must satisfy the standard library.
fn scan_units<E, F: Fn(&str) -> Result<Scan, E>>(
    units: &[Unit], read: F,
) -> (result: Result<Local<'_>, ScanFailure<'_, E>>)
    requires
        forall|path: &str| read.requires((path,)),
    ensures
        obeys_cmp::<String>() ==> match result {
            Ok(local) => {
                &&& local.scanned@.len() == units@.len()
                &&& prefix(read, units@, local.scanned@, &local.own)
                &&& forall|i: int| 0 <= i < units@.len() ==>
                    (#[trigger] local.scanned@[i].declares matches Some((name, _))
                        ==> named_value(&local.own, name@) == Some(i as usize))
            },
            Err(error) => exists|scanned: Seq<Scanned>, own: BTreeMap<String, usize>|
                #[trigger] stopped(read, units@, scanned, &own, error),
        },
{
    let mut scanned = Vec::new();
    let mut own: BTreeMap<String, usize> = BTreeMap::new();
    for unit in rows: units
        invariant
            forall|path: &str| read.requires((path,)),
            scanned@.len() == rows.index(),
            obeys_cmp::<String>() ==> prefix(read, units@, scanned@, &own),
    {
        proof {
            lemma_text_order();
            reveal(vstd::laws_cmp::obeys_cmp_ord);
        }
        let path = unit.scan.as_str();
        let scan = match read(path) {
            Ok(scan) => scan,
            Err(e) => {
                assert(read.ensures((path,), Err(e)));
                assert(failed_read(read, unit, e));
                let error = ScanFailure::Reported(e);
                assert(obeys_cmp::<String>() ==> stopped(read, units@, scanned@, &own, error));
                return Err(error);
            },
        };
        let source = match scan.source(unit) {
            Ok(source) => source,
            Err(e) => {
                let error = ScanFailure::Declaration(unit, e);
                assert(obeys_cmp::<String>() ==> stopped(read, units@, scanned@, &own, error));
                return Err(error);
            },
        };
        assert(observed(read, unit, Ok(source)));
        let ghost before = own;
        if let Some((name, _)) = &source.declares {
            let key = name.clone();
            if let Some(first) = own.insert(key, scanned.len()) {
                proof {
                    if obeys_cmp::<String>() {
                        let earlier = choose|k: String| #[trigger] before@.contains_key(k)
                            && key.cmp_spec(&k) is Equal && before@[k] == first;
                        assert(earlier@ == name@);
                    }
                }
                let error = ScanFailure::Duplicate(name.clone(), first, unit);
                assert(obeys_cmp::<String>() ==> stopped(read, units@, scanned@, &before, error));
                return Err(error);
            }
            proof {
                if obeys_cmp::<String>() {
                    assert(own@ == before@.insert(key, scanned.len()) && !before@.contains_key(key));
                    assert(own@.contains_key(key));
                    assert(exists|k: String| #[trigger] own@.contains_key(k)
                        && k@ == name@ && own@[k] == scanned.len());
                }
            };
        }
        scanned.push(source);
        assert(obeys_cmp::<String>() ==> local_sound(&own, scanned@));
        proof {
            if obeys_cmp::<String>() {
                assert forall|i: int| 0 <= i < scanned@.len()
                    && #[trigger] scanned@[i].declares is Some implies
                    exists|k: String| #[trigger] own@.contains_key(k)
                        && k@ == scanned@[i].declares->Some_0.0@ && own@[k] == i by {
                    if i < rows.index() {
                        let k = choose|k: String| #[trigger] before@.contains_key(k)
                            && k@ == scanned@[i].declares->Some_0.0@ && before@[k] == i;
                        assert(own@.contains_key(k) && own@[k] == i);
                    }
                }
            }
        };
    }
    proof {
        if obeys_cmp::<String>() {
            lemma_text_order();
            reveal(vstd::laws_cmp::obeys_cmp_ord);
            assert forall|i: int| 0 <= i < scanned@.len()
                && #[trigger] scanned@[i].declares is Some implies
                named_value(&own, scanned@[i].declares->Some_0.0@) == Some(i as usize) by {
                let module = scanned@[i].declares->Some_0.0@;
                let key = choose|k: String| #[trigger] own@.contains_key(k)
                    && k@ == module && own@[k] == i;
                let found = choose|k: String| #[trigger] own@.contains_key(k) && k@ == module;
                assert(key.cmp_spec(&found) is Equal);
                assert(key == found);
            }
        }
    }
    Ok(Local { scanned, own })
}

type Providers<'a> = BTreeMap<&'a String, (&'a Table, &'a Module, bool)>;

spec fn free_name(
    own: &BTreeMap<String, usize>, before: &Providers, name: Seq<char>,
) -> bool {
    &&& named_value(own, name) is None
    &&& forall|k: &String| #[trigger] before@.contains_key(k) ==> k@ != name
}

/// The earlier providers survive unchanged, and only this table can add names.
spec fn retained(before: &Providers, table: &Table, visible: bool, now: &Providers) -> bool {
    &&& btree_map_inv(now)
    &&& forall|k: &String| #[trigger] before@.contains_key(k) ==>
        now@.contains_key(k) && now@[k] == before@[k]
    &&& forall|k: &String| #[trigger] now@.contains_key(k) && !before@.contains_key(k) ==>
        table.modules@.contains_key(*k) && now@[k] == (table, &table.modules@[*k], visible)
}

/// Even a hidden dependency participates in duplicate detection. The
/// visibility bit controls imports, never whether to index the declaration.
fn add_table<'a>(
    target: &'a str, own: &BTreeMap<String, usize>, table: &'a Table, visible: bool,
    providers: &mut Providers<'a>,
) -> (answer: Result<(), (&'a String, &'a str)>)
    ensures
        obeys_cmp::<String>() && btree_map_inv(own) && btree_map_inv(old(providers))
            && btree_map_inv(&table.modules) ==> match answer {
            Ok(()) => {
                &&& retained(old(providers), table, visible, final(providers))
                &&& forall|k: String| #[trigger] table.modules@.contains_key(k) ==> {
                    &&& free_name(own, old(providers), k@)
                    &&& final(providers)@.contains_key(&k)
                    &&& final(providers)@[&k] == (table, &table.modules@[k], visible)
                }
            },
            Err((name, first)) => {
                &&& table.modules@.contains_key(*name)
                &&& forall|k: String| #[trigger] table.modules@.contains_key(k)
                    && k.cmp_spec(name) is Less ==> free_name(own, old(providers), k@)
                &&& if named_value(own, name@) is Some {
                    first@ == target@
                } else {
                    exists|k: &String| #[trigger] old(providers)@.contains_key(k)
                        && k@ == name@ && first@ == old(providers)@[k].0.target@
                }
            },
        },
{
    let mut entries = table.modules.iter();
    let ghost all = entries.remaining();
    let ghost valid = obeys_cmp::<String>() && btree_map_inv(own)
        && btree_map_inv(providers) && btree_map_inv(&table.modules);
    // The finite count bounds the walk even without the map and order laws.
    let count = table.modules.len();
    for _seen in 0..count
        invariant
            valid == (obeys_cmp::<String>() && btree_map_inv(own)
                && btree_map_inv(old(providers)) && btree_map_inv(&table.modules)),
            valid ==> {
                &&& retained(old(providers), table, visible, providers)
                &&& all.len() == count
                &&& all.no_duplicates()
                &&& vstd::std_specs::btree::increasing_seq(
                    all.map_values(|kv: (&String, &Module)| *kv.0))
                &&& entries.remaining() == all.skip(_seen as int)
                &&& forall|k: String| #[trigger] table.modules@.contains_key(k) ==>
                    all.contains((&k, &table.modules@[k]))
                &&& forall|i: int| 0 <= i < all.len() ==>
                    table.modules@.contains_key(*(#[trigger] all[i]).0)
                        && table.modules@[*all[i].0] == *all[i].1
                &&& forall|i: int| 0 <= i < _seen ==> {
                    let k = (#[trigger] all[i]).0;
                    &&& free_name(own, old(providers), k@)
                    &&& providers@.contains_key(k)
                    &&& providers@[k] == (table, all[i].1, visible)
                }
                &&& forall|k: &String| #[trigger] providers@.contains_key(k)
                    && !old(providers)@.contains_key(k) ==>
                    exists|i: int| 0 <= i < _seen && (#[trigger] all[i]).0 == k
            },
    {
        proof {
            lemma_text_order();
            reveal(vstd::laws_cmp::obeys_cmp_ord);
        }
        let Some((name, module)) = entries.next() else {
            assert(!valid);
            continue;
        };
        proof {
            if valid {
                assert(all.skip(_seen as int)[0] == all[_seen as int]);
                assert(all.skip(_seen as int).drop_first() =~= all.skip(_seen + 1));
                assert(table.modules@.contains_key(*name));
                assert forall|k: String| #[trigger] table.modules@.contains_key(k)
                    && k.cmp_spec(name) is Less implies free_name(own, old(providers), k@) by {
                    reveal(vstd::laws_cmp::obeys_partial_cmp_spec_properties);
                    let i = choose|i: int| 0 <= i < all.len() && all[i] == (&k, &table.modules@[k]);
                    if i > _seen {
                        let keys = all.map_values(|kv: (&String, &Module)| *kv.0);
                        vstd::std_specs::btree::axiom_increasing_seq_meaning(keys);
                        assert(keys[_seen as int].cmp_spec(&keys[i]) is Less);
                        assert(false);
                    }
                    assert(i < _seen);
                }
            }
        }
        if lookup(own, name).is_some() {
            return Err((name, target));
        }
        let ghost prev = *providers;
        if let Some((first, ..)) = providers.insert(name, (table, module, visible)) {
            proof {
                if valid {
                    let k = choose|k: &String| #[trigger] prev@.contains_key(k)
                        && name.cmp_spec(&k) is Equal && prev@[k].0 == first;
                    assert(k@ == name@);
                    if !old(providers)@.contains_key(k) {
                        let i = choose|i: int| 0 <= i < _seen && (#[trigger] all[i]).0 == k;
                        assert(*k == *name);
                        assert(all[i] == all[_seen as int]);
                        assert(false);
                    }
                    assert(k@ == name@ && first.target@ == old(providers)@[k].0.target@);
                }
            }
            return Err((name, first.target.as_str()));
        }
    }
    proof {
        if valid {
            assert forall|k: String| #[trigger] table.modules@.contains_key(k) implies {
                &&& free_name(own, old(providers), k@)
                &&& providers@.contains_key(&k)
                &&& providers@[&k] == (table, &table.modules@[k], visible)
            } by {
                let i = choose|i: int| 0 <= i < all.len() && all[i] == (&k, &table.modules@[k]);
                assert(i < count);
                assert(providers@.contains_key(all[i].0));
            }
        }
    }
    Ok(())
}

/// Each name in the first `count` tables occurs once, outside the local
/// declarations, and identifies its original table, module and visibility.
spec fn dependency_index(
    own: &BTreeMap<String, usize>, tables: Seq<(Table, bool)>, count: int, providers: &Providers,
) -> bool {
    &&& btree_map_inv(providers)
    &&& forall|i: int, k: String| 0 <= i < count
        && #[trigger] tables[i].0.modules@.contains_key(k) ==> {
        &&& named_value(own, k@) is None
        &&& forall|j: int| 0 <= j < i ==> !(#[trigger] tables[j].0.modules@.contains_key(k))
        &&& providers@.contains_key(&k)
        &&& providers@[&k] == (&tables[i].0, &tables[i].0.modules@[k], tables[i].1)
    }
    &&& forall|k: &String| #[trigger] providers@.contains_key(k) ==>
        exists|i: int| 0 <= i < count && #[trigger] tables[i].0.modules@.contains_key(*k)
}

/// The first conflicting table in request order, then the least name
/// in that table that was already declared.
spec fn duplicate_dependency(
    target: &str, own: &BTreeMap<String, usize>, tables: Seq<(Table, bool)>, i: int,
    earlier: &Providers, error: (&String, &str, &str),
) -> bool {
    let (name, first, second) = error;
    &&& 0 <= i < tables.len()
    &&& dependency_index(own, tables, i, earlier)
    &&& second@ == tables[i].0.target@
    &&& tables[i].0.modules@.contains_key(*name)
    &&& forall|k: String| #[trigger] tables[i].0.modules@.contains_key(k)
        && k.cmp_spec(name) is Less ==> free_name(own, earlier, k@)
    &&& if named_value(own, name@) is Some {
        first@ == target@
    } else {
        exists|k: &String| #[trigger] earlier@.contains_key(k)
            && k@ == name@ && first@ == earlier@[k].0.target@
    }
}

spec fn valid_tables(own: &BTreeMap<String, usize>, tables: Seq<(Table, bool)>) -> bool {
    &&& obeys_cmp::<String>()
    &&& btree_map_inv(own)
    &&& forall|i: int| 0 <= i < tables.len() ==> #[trigger] btree_map_inv(&tables[i].0.modules)
}

spec fn first_duplicate(
    target: &str, own: &BTreeMap<String, usize>, tables: Seq<(Table, bool)>, error: (&String, &str, &str),
) -> bool {
    exists|i: int, earlier: Providers|
        #[trigger] duplicate_dependency(target, own, tables, i, &earlier, error)
}

fn index_dependencies<'a>(
    target: &'a str, own: &BTreeMap<String, usize>, tables: &'a [(Table, bool)],
) -> (result: Result<Providers<'a>, (&'a String, &'a str, &'a str)>)
    ensures
        valid_tables(own, tables@) ==> match result {
            Ok(providers) => dependency_index(own, tables@, tables@.len() as int, &providers),
            Err(error) => first_duplicate(target, own, tables@, error),
        },
{
    let mut providers = BTreeMap::new();
    for entry in rows: tables
        invariant
            valid_tables(own, tables@) ==> dependency_index(own, tables@, rows.index(), &providers),
    {
        let (table, visible) = entry;
        let ghost before = providers;
        if let Err((name, first)) = add_table(target, own, table, *visible, &mut providers) {
            let error = (name, first, table.target.as_str());
            assert(valid_tables(own, tables@) ==>
                duplicate_dependency(target, own, tables@, rows.index(), &before, error));
            return Err(error);
        }
        proof {
            if valid_tables(own, tables@) {
                assert forall|k: &String| #[trigger] providers@.contains_key(k) implies
                    exists|i: int| 0 <= i < rows.index() + 1
                        && #[trigger] tables@[i].0.modules@.contains_key(*k) by {
                    if before@.contains_key(k) {
                        let i = choose|i: int| 0 <= i < rows.index()
                            && #[trigger] tables@[i].0.modules@.contains_key(*k);
                        assert(i < rows.index() + 1);
                    } else {
                        assert(tables@[rows.index()].0.modules@.contains_key(*k));
                    }
                }
            }
        };
    }
    Ok(providers)
}

#[verifier::prophetic]
spec fn table_read<E, F: Fn(&str) -> Result<Table, E>>(
    read: F, dependency: Dependency, result: Result<Table, E>,
) -> bool {
    exists|path: &str| #[trigger] read.ensures((path,), result) && path@ == dependency.table@
}

#[verifier::prophetic]
spec fn loaded<E, F: Fn(&str) -> Result<Table, E>>(
    read: F, dependencies: Seq<Dependency>, tables: Seq<(Table, bool)>,
) -> bool {
    &&& tables.len() <= dependencies.len()
    &&& forall|i: int| 0 <= i < tables.len() ==> {
        &&& table_read(read, dependencies[i], Ok(#[trigger] tables[i].0))
        &&& tables[i].1 == dependencies[i].visible
    }
}

/// Hidden dependencies also take part in duplicate detection. The
/// reader accepts every path, returning I/O and parse errors as values.
fn read_tables<E, F: Fn(&str) -> Result<Table, E>>(
    dependencies: &[Dependency], read: F,
) -> (result: Result<Vec<(Table, bool)>, E>)
    requires
        forall|path: &str| read.requires((path,)),
    ensures
        match result {
            Ok(tables) => tables@.len() == dependencies@.len()
                && loaded(read, dependencies@, tables@),
            Err(e) => exists|prefix: Seq<(Table, bool)>| {
                &&& #[trigger] loaded(read, dependencies@, prefix)
                &&& prefix.len() < dependencies@.len()
                &&& table_read(read, dependencies@[prefix.len() as int], Err(e))
            },
        },
{
    let mut tables = Vec::new();
    for dependency in rows: dependencies
        invariant
            forall|path: &str| read.requires((path,)),
            tables@.len() == rows.index(),
            loaded(read, dependencies@, tables@),
    {
        let path = dependency.table.as_str();
        let table = match read(path) {
            Ok(table) => table,
            Err(e) => {
                assert(table_read(read, *dependency, Err(e)));
                return Err(e);
            },
        };
        assert(table_read(read, *dependency, Ok(table)));
        tables.push((table, dependency.visible));
    }
    Ok(tables)
}

#[verifier::prophetic]
spec fn all_scanned<E, F: Fn(&str) -> Result<Scan, E>>(
    read: F, request: &Request, local: &Local,
) -> bool {
    &&& local.scanned@.len() == request.units@.len()
    &&& prefix(read, request.units@, local.scanned@, &local.own)
}

#[verifier::prophetic]
spec fn input_failure<E, S: Fn(&str) -> Result<Scan, E>, T: Fn(&str) -> Result<Table, E>>(
    request: &Request, scan: S, table: T, error: ScanFailure<E>,
) -> bool {
    ||| exists|scanned: Seq<Scanned>, own: BTreeMap<String, usize>|
        #[trigger] stopped(scan, request.units@, scanned, &own, error)
    ||| error matches ScanFailure::Reported(e) && {
        &&& exists|local: Local| #[trigger] all_scanned(scan, request, &local)
        &&& exists|prior: Seq<(Table, bool)>| {
            &&& #[trigger] loaded(table, request.dependencies@, prior)
            &&& prior.len() < request.dependencies@.len()
            &&& table_read(table, request.dependencies@[prior.len() as int], Err(e))
        }
    }
}

type Inputs<'a> = (Local<'a>, Vec<(Table, bool)>);

/// Finish the local index before reading any dependency, including
/// hidden ones. Each reader accepts every path and reports I/O errors.
fn read_inputs<E, S: Fn(&str) -> Result<Scan, E>, T: Fn(&str) -> Result<Table, E>>(
    request: &Request, scan: S, table: T,
) -> (result: Result<Inputs<'_>, ScanFailure<'_, E>>)
    requires
        forall|path: &str| scan.requires((path,)),
        forall|path: &str| table.requires((path,)),
    ensures
        obeys_cmp::<String>() ==> match result {
            Ok((local, tables)) => {
                &&& all_scanned(scan, request, &local)
                &&& tables@.len() == request.dependencies@.len()
                &&& loaded(table, request.dependencies@, tables@)
                &&& local_sound(&local.own, local.scanned@)
                &&& (forall|i: int| 0 <= i < tables@.len() ==>
                    #[trigger] btree_map_inv(&tables@[i].0.modules)) ==>
                    valid_tables(&local.own, tables@)
            },
            Err(error) => input_failure(request, scan, table, error),
        },
{
    let local = scan_units(&request.units, scan)?;
    assert(obeys_cmp::<String>() ==> all_scanned(scan, request, &local));
    match read_tables(&request.dependencies, table) {
        Ok(tables) => Ok((local, tables)),
        Err(error) => Err(ScanFailure::Reported(error)),
    }
}

/// The planner lists the source of `std` first and then the one of
/// `std.compat`.
spec fn std_name(i: int) -> Seq<char> {
    if i == 0 { "std"@ } else { "std.compat"@ }
}

spec fn checked_std_name(target: Seq<char>, scanned: Seq<Scanned>, wrong: Option<(&str, &str, &str)>) -> bool {
    match wrong {
        None => forall|i: int| 0 <= i < scanned.len() && target == "std"@
            && (#[trigger] scanned[i]).declares is Some ==> scanned[i].declares.unwrap().0@ == std_name(i),
        Some((source, name, expected)) => target == "std"@ && name@ != expected@
            && exists|i: int| 0 <= i < scanned.len()
                && (#[trigger] scanned[i]).unit.source@ == source@ && expected@ == std_name(i)
                && scanned[i].declares is Some && scanned[i].declares.unwrap().0@ == name@,
    }
}

/// The planner names user targets `package:target` and the single
/// installed provider `std`. Only its scan can confirm the metadata.
fn wrong_std<'a>(target: &str, scanned: &'a [Scanned]) -> (wrong: Option<(&'a str, &'a str, &'static str)>)
    ensures checked_std_name(target@, scanned@, wrong),
{
    if target == "std" {
        let mut expected = "std";
        for unit in iter: scanned
            invariant
                target@ == "std"@,
                expected@ == std_name(iter.index()),
                forall|i: int| 0 <= i < iter.index() && (#[trigger] scanned@[i]).declares is Some
                    ==> scanned@[i].declares.unwrap().0@ == std_name(i),
        {
            match &unit.declares {
                Some((name, _)) if name.as_str() != expected => {
                    assert(scanned@[iter.index()].unit.source@ == unit.unit.source@);
                    return Some((unit.unit.source.as_str(), name.as_str(), expected));
                }
                _ => {}
            }
            expected = "std.compat";
        }
    }
    None
}

} // verus!

/// Collate the scans the request file at `request` names.  A module
/// map or table is left alone when it already holds what would be
/// written, so that only the compiles a changed import concerns run
/// again.  The dyndep file, an order-only input, is always written.
///
/// # Errors
/// When a file cannot be read or written, and when the target's
/// sources and its dependencies' modules do not fit together: see
/// [`CollateError`].
pub fn collate_modules(request: &Path) -> Result<(), CollateError> {
    let request: Request = read(&request.to_string_lossy())?;
    let (scanned, reads) = request_reads(&request, read, read, |error, sources| {
        error.diagnostic(&request, sources)
    })
    .map_err(|error| match error {
        ScanFailure::Reported(e) => e,
        ScanFailure::Declaration(unit, DeclarationError::Missing) => {
            CollateError::NoModuleDeclared {
                source_file: unit.source.clone(),
            }
        }
        ScanFailure::Declaration(unit, DeclarationError::Unexpected(module)) => {
            CollateError::ModuleInPlainSource {
                source_file: unit.source.clone(),
                module,
            }
        }
        ScanFailure::Duplicate(module, first, second) => CollateError::DeclaredTwice {
            module,
            first: request.units[first].source.clone(),
            second: second.source.clone(),
        },
    })?;
    Ok(write(&request, &scanned, reads)?)
}

verus! {

/// The dyndep file gives a compile the interfaces it reads, whatever
/// the module names they go by. As in [`Collation::sound`], the walk over
/// the map rests on the map's invariant and the order of its keys.
spec fn orders(row: Row, source: Scanned, reads: BTreeMap<String, String>) -> bool {
    &&& row.output@ == source.unit.output@
    &&& match (row.writes, source.declares) {
        (Some(path), Some((_, interface))) => path@ == interface@,
        (None, None) => true,
        _ => false,
    }
    &&& obeys_cmp::<String>() && btree_map_inv(&reads) ==> forall|file: Seq<char>|
        #[trigger] strings(row.reads@).contains(file) <==> exists|name: String|
            #[trigger] reads@.contains_key(name) && reads@[name]@ == file
}

/// The files of `reads`. Their order, that of the module names, is not in
/// the contract: `a_compile_is_given_and_ordered_after_every_interface_it_reads`
/// tests it.
fn files(reads: &BTreeMap<String, String>) -> (files: Vec<&str>)
    ensures
        obeys_cmp::<String>() && btree_map_inv(reads) ==> forall|file: Seq<char>|
            #[trigger] strings(files@).contains(file) <==> exists|name: String|
                #[trigger] reads@.contains_key(name) && reads@[name]@ == file,
{
    let mut files: Vec<&str> = Vec::with_capacity(reads.len());
    let mut entries = reads.iter();
    let ghost all = entries.remaining();
    let ghost valid = obeys_cmp::<String>() && btree_map_inv(reads);
    // The finite count bounds the walk even without the map and order laws.
    let count = reads.len();
    for _seen in 0..count
        invariant
            valid == (obeys_cmp::<String>() && btree_map_inv(reads)),
            valid ==> {
                &&& all.len() == count
                &&& entries.remaining() == all.skip(_seen as int)
                &&& files@.len() == _seen
                &&& forall|i: int| 0 <= i < _seen ==> (#[trigger] files@[i])@ == all[i].1@
                &&& forall|k: String| #[trigger] reads@.contains_key(k) ==>
                    all.contains((&k, &reads@[k]))
                &&& forall|i: int| 0 <= i < all.len() ==>
                    reads@.contains_key(*(#[trigger] all[i]).0) && reads@[*all[i].0] == *all[i].1
            },
    {
        proof {
            lemma_text_order();
            reveal(vstd::laws_cmp::obeys_cmp_ord);
        }
        let Some((_, file)) = entries.next() else {
            assert(!valid);
            continue;
        };
        proof {
            if valid {
                assert(all.skip(_seen as int)[0] == all[_seen as int]);
                assert(all.skip(_seen as int).drop_first() =~= all.skip(_seen + 1));
            }
        }
        files.push(file.as_str());
    }
    proof {
        if valid {
            let texts = strings(files@);
            assert forall|file: Seq<char>| #[trigger] texts.contains(file) <==> exists|name: String|
                #[trigger] reads@.contains_key(name) && reads@[name]@ == file by {
                if texts.contains(file) {
                    let i = choose|i: int| 0 <= i < texts.len() && texts[i] == file;
                    assert(files@[i]@ == all[i].1@);
                    assert(reads@.contains_key(*all[i].0));
                }
                if exists|name: String| #[trigger] reads@.contains_key(name) && reads@[name]@ == file {
                    let name = choose|name: String| #[trigger] reads@.contains_key(name)
                        && reads@[name]@ == file;
                    let i = choose|i: int| 0 <= i < all.len() && all[i] == (&name, &reads@[name]);
                    assert(files@[i]@ == file);
                    assert(texts[i] == file);
                }
            }
        }
    }
    files
}

/// `reads` holds, for each of `scanned`, the compiled interfaces its
/// compile reads, by module name.
#[allow(clippy::manual_map, reason = "the proof does not see through a closure")]
fn dyndep_rows<'a>(
    scanned: &'a [Scanned<'a>], reads: &'a [BTreeMap<String, String>],
) -> (rows: Vec<Row<'a>>)
    ensures
        scanned@.len() == reads@.len() ==> rows@.len() == scanned@.len()
            && forall|i: int| 0 <= i < rows@.len() ==>
                orders(#[trigger] rows@[i], scanned@[i], reads@[i]),
{
    let mut rows: Vec<Row> = Vec::with_capacity(scanned.len());
    let mut i = 0;
    while i < scanned.len() && i < reads.len()
        invariant
            i <= scanned.len(),
            i <= reads.len(),
            rows@.len() == i,
            forall|j: int| 0 <= j < i ==> orders(#[trigger] rows@[j], scanned@[j], reads@[j]),
        decreases scanned.len() - i,
    {
        let source = &scanned[i];
        rows.push(Row {
            output: source.unit.output.as_str(),
            writes: match &source.declares {
                Some((_, interface)) => Some(*interface),
                None => None,
            },
            reads: files(&reads[i]),
        });
        i += 1;
    }
    rows
}

} // verus!

/// Write what a collation found: `reads` holds, for each of `scanned`,
/// the compiled interfaces its compile reads, by module name.
fn write(
    request: &Request,
    scanned: &[Scanned],
    reads: Vec<BTreeMap<String, String>>,
) -> Result<(), NinjaError> {
    let dyndep = dyndep::render(&dyndep_rows(scanned, &reads))?;
    // An output is missing while the others change, so if the step ends early,
    // Ninja runs it again whatever its command is.
    let last = Path::new(&request.dyndep);
    if let Err(source) = std::fs::remove_file(last)
        && source.kind() != std::io::ErrorKind::NotFound
    {
        let path = last.to_path_buf();
        return Err(NinjaError::Io { path, source });
    }
    let mut table = Table {
        target: request.target.clone(),
        standard: request.standard.clone(),
        modules: BTreeMap::new(),
    };
    let mut changed = Changed::default();
    for (source, reads) in scanned.iter().zip(reads) {
        let declares = source.declares.as_ref();
        let declares = declares.map(|(name, interface)| (name.as_str(), *interface));

        // Verus has no model of the files this function writes. It assumes
        // that a compile's module map needs both its header units and its
        // modules, as `generated_unit_precedes_named_module_scan` tests.
        let headers = source
            .unit
            .headers
            .iter()
            .map(|(header, file)| (header, file));
        let imports: Vec<_> = headers
            .chain(&reads)
            .map(|(name, file)| (name.as_str(), file.as_str()))
            .collect();
        let map = request
            .format
            .map(declares, source.internal_partition, &imports);
        changed.add(Path::new(&source.unit.map), map);

        if let Some((name, interface)) = declares {
            let module = Module {
                interface: interface.to_owned(),
                imports: reads,
            };
            table.modules.insert(name.to_owned(), module);
        }
    }
    let table = serde_json::to_vec(&table).expect("strings serialize");
    changed.add(Path::new(&request.table), table);
    changed.write()?;
    let mut changed = Changed::default();
    changed.add(last, dyndep);
    changed.write()
}

#[verus_verify]
struct Collation<'a, 'p> {
    request: &'a Request,
    scanned: &'a [Scanned<'a>],
    own: &'a BTreeMap<String, usize>,
    theirs: &'p Providers<'a>,
}

verus! {

enum Refusal<'a> {
    NotDeclared,
    NotVisible(&'a Table),
    StandardMismatch(&'a Table),
}

fn import_hint(module: &str) -> (hint: &'static str)
    ensures hint@ == if module@ == "std"@ || module@ == "std.compat"@ {
        "; set `import-std = true` on the importing target"@
    } else { ""@ },
{
    if module == "std" || module == "std.compat" {
        "; set `import-std = true` on the importing target"
    } else {
        ""
    }
}

struct Issue<'a> {
    source: &'a str,
    module: &'a str,
    refusal: Refusal<'a>,
}

/// A private `std` interface can occur in a dependency's nested reads
/// without a corresponding declaration in this target's tables. Local
/// declarations have their own row in the same collation.
spec fn agrees_with(import: Import, path: Option<Seq<char>>) -> bool {
    &&& import.module@ == "std"@ ==> path == Some(import.interface@)
    &&& import.declared matches Declared::There(table)
        ==> (named_value(table, "std"@) matches Some(p) ==> path == Some(p@))
}

spec fn agrees(rows: Seq<Vec<Import>>, path: Option<Seq<char>>) -> bool {
    forall|i: int, k: int| 0 <= i < rows.len() && 0 <= k < rows[i]@.len()
        ==> agrees_with(#[trigger] rows[i]@[k], path)
}

spec fn one_std(rows: Seq<Vec<Import>>) -> bool {
    exists|path: Option<Seq<char>>| #[trigger] agrees(rows, path)
}

/// Do not let the order of imports decide which interface survives
/// in the compiler map and dyndep file.
fn compatible_std(rows: &[Vec<Import>]) -> (ok: bool)
    ensures tables_sound(rows@) ==> ok == one_std(rows@),
{
    let name = "std".to_owned();
    let mut first: Option<&str> = None;
    let ghost mut selected: Option<Seq<char>> = None;
    for row in outer: rows
        invariant
            name@ == "std"@,
            tables_sound(rows@) ==> {
                &&& selected == match first { Some(p) => Some(p@), None => None }
                &&& forall|p: Option<Seq<char>>| #[trigger] agrees(rows@, p) && selected is Some ==> p == selected
                &&& forall|i: int, k: int| 0 <= i < outer.index() && 0 <= k < rows@[i]@.len()
                    ==> agrees_with(#[trigger] rows@[i]@[k], selected)
            },
    {
        for import in inner: row
            invariant
                name@ == "std"@,
                0 <= outer.index() < rows@.len(),
                *row == rows@[outer.index()],
                tables_sound(rows@) ==> {
                    &&& selected == match first { Some(p) => Some(p@), None => None }
                    &&& forall|p: Option<Seq<char>>| #[trigger] agrees(rows@, p) && selected is Some ==> p == selected
                    &&& forall|i: int, k: int| 0 <= i < outer.index() && 0 <= k < rows@[i]@.len()
                        ==> agrees_with(#[trigger] rows@[i]@[k], selected)
                    &&& forall|k: int| 0 <= k < inner.index()
                        ==> agrees_with(#[trigger] row@[k], selected)
                },
        {
            assert(*import == rows@[outer.index()]@[inner.index()]);
            let nested = if let Declared::There(table) = import.declared {
                proof { lemma_text_order(); }
                assert(tables_sound(rows@) ==> btree_map_inv(table));
                lookup(table, &name)
            } else {
                None
            };
            let path = match (import.module == "std", nested) {
                (true, Some(p)) if p.as_str() != import.interface => return false,
                (true, _) => import.interface,
                (false, Some(p)) => p.as_str(),
                (false, None) => continue,
            };
            if let Some(old) = first {
                if old != path {
                    return false;
                }
            } else {
                proof { selected = Some(path@); }
                first = Some(path);
            }
        }
    }
    assert(tables_sound(rows@) ==> agrees(rows@, selected));
    true
}

impl<'a> Collation<'a, '_> {
    /// The indexes come from inserting declarations once. Their
    /// string ordering and the trees read from dependency tables
    /// must meet the standard library's contracts.
    spec fn sound(&self) -> bool {
        &&& obeys_cmp::<String>()
        &&& local_sound(self.own, self.scanned@)
        &&& btree_map_inv(self.theirs)
        &&& forall|key: &String| #[trigger] self.theirs@.contains_key(key)
            ==> btree_map_inv(&self.theirs@[key].1.imports)
    }

    /// Local declarations take precedence. An external module is
    /// usable exactly when visible and compiled to the same standard.
    spec fn meaning(&self, module: Seq<char>, result: Result<Import, Refusal>) -> bool {
        match named_value(self.own, module) {
            Some(d) => {
                &&& d < self.scanned@.len()
                &&& self.scanned@[d as int].declares matches Some((name, path))
                    && name@ == module && (result matches Ok(i) && i.module@ == module
                    && i.interface@ == path@ && i.declared == Declared::Here(d))
            },
            None => match named_value(self.theirs, module) {
                None => result == Err(Refusal::NotDeclared),
                Some((table, provider, visible)) => {
                    let same = table.standard@ == self.request.standard@;
                    &&& !visible ==> result == Err(Refusal::NotVisible(table))
                    &&& visible && !same ==> result == Err(Refusal::StandardMismatch(table))
                    &&& visible && same ==> (result matches Ok(i) && i.module@ == module
                        && i.interface@ == provider.interface@
                        && i.declared == Declared::There(&provider.imports))
                },
            },
        }
    }

    fn import(&self, module: &'a String) -> (answer: Result<Import<'a>, Refusal<'a>>)
        ensures
            self.sound() ==> self.meaning(module@, answer),
            answer matches Ok(i) ==> (self.sound() ==> (i.declared matches Declared::There(table)
                ==> btree_map_inv(table))),
            answer matches Ok(i) ==> i.module@ == module@
                && (i.declared matches Declared::Here(d) ==> d < self.scanned@.len()),
    {
        let name = module.as_str();
        proof { lemma_text_order(); }
        if let Some(declarer) = lookup(self.own, module) {
            let declarer = *declarer;
            if let Some(Scanned { declares: Some((_, interface)), .. }) = self.scanned.get(declarer) {
                return Ok(Import {
                    module: name,
                    interface,
                    declared: Declared::Here(declarer),
                });
            }
        }
        let Some((table, declared, may_import)) = lookup(self.theirs, &module) else {
            return Err(Refusal::NotDeclared);
        };
        if !*may_import {
            return Err(Refusal::NotVisible(table));
        }
        if table.standard != self.request.standard {
            return Err(Refusal::StandardMismatch(table));
        }
        Ok(Import {
            module: name,
            interface: declared.interface.as_str(),
            declared: Declared::There(&declared.imports),
        })
    }

    /// One decision per name in scanner order. Keep every successful
    /// import, including duplicates and successes after a failure.
    spec fn decisions(
        &self, source: &Scanned, outcomes: Seq<Result<Import, Refusal>>,
        row: Seq<Import>, issue: Option<Issue>,
    ) -> bool {
        &&& forall|k: int| 0 <= k < outcomes.len()
            ==> self.meaning(source.imports@[k]@, #[trigger] outcomes[k])
        &&& row.map_values(|i: Import| Ok::<Import, Refusal>(i))
            == outcomes.filter(|r: Result<Import, Refusal>| r is Ok)
        &&& match issue {
            None => forall|k: int| 0 <= k < outcomes.len() ==> #[trigger] outcomes[k] is Ok,
            Some(e) => {
                &&& e.source@ == source.unit.source@
                &&& exists|k: int| 0 <= k < outcomes.len()
                    && #[trigger] outcomes[k] == Err(e.refusal)
                    && e.module@ == source.imports@[k]@
                    && forall|j: int| 0 <= j < k ==> #[trigger] outcomes[j] is Ok
            },
        }
    }

    spec fn scanned_row(&self, source: &Scanned, row: Seq<Import>, issue: Option<Issue>) -> bool {
        exists|outcomes: Seq<Result<Import, Refusal>>| outcomes.len() == source.imports@.len()
            && #[trigger] self.decisions(source, outcomes, row, issue)
    }

    fn row(&self, source: &'a Scanned<'a>) -> (pair: (Vec<Import<'a>>, Option<Issue<'a>>))
        ensures
            self.sound() ==> self.scanned_row(source, pair.0@, pair.1),
            self.sound() ==> forall|k: int| 0 <= k < pair.0@.len() ==> (
                #[trigger] pair.0@[k].declared matches Declared::There(table) ==> btree_map_inv(table)),
            forall|k: int| 0 <= k < pair.0@.len() ==> (
                #[trigger] pair.0@[k].declared matches Declared::Here(d) ==> d < self.scanned@.len()),
    {
        let mut row: Vec<Import> = Vec::with_capacity(source.imports.len());
        let mut first = None;
        let ghost mut outcomes: Seq<Result<Import, Refusal>> = seq![];
        proof {
            reveal(Seq::<_>::filter);
            assert(row@.map_values(|i: Import| Ok::<Import, Refusal>(i)) =~=
                outcomes.filter(|r: Result<Import, Refusal>| r is Ok));
        }
        for module in iter: &source.imports
            invariant
                outcomes.len() == iter.index(),
                self.sound() ==> self.decisions(source, outcomes, row@, first),
                self.sound() ==> forall|k: int| 0 <= k < row@.len() ==> (
                    #[trigger] row@[k].declared matches Declared::There(table) ==> btree_map_inv(table)),
                forall|k: int| 0 <= k < row@.len() ==> (
                    #[trigger] row@[k].declared matches Declared::Here(d) ==> d < self.scanned@.len()),
        {
            // Keep later local imports for cycle detection, but report
            // only the first invalid import in scanner order.
            let decision = self.import(module);
            let ghost previous = first;
            match decision {
                Ok(import) => row.push(import),
                Err(refusal) if first.is_none() => {
                    first = Some(Issue {
                        source: source.unit.source.as_str(),
                        module: module.as_str(),
                        refusal,
                    });
                },
                Err(_) => {},
            }
            proof {
                let earlier = outcomes;
                outcomes = earlier.push(decision);
                if self.sound() {
                    assert(outcomes.drop_last() =~= earlier);
                    assert(outcomes.last() == decision);
                    reveal(Seq::<_>::filter);
                    assert(source.imports@[iter.index()] == *module);
                    assert(row@.map_values(|i: Import| Ok::<Import, Refusal>(i)) =~=
                        outcomes.filter(|r: Result<Import, Refusal>| r is Ok));
                    if let Some(e) = previous {
                        let k = choose|k: int| 0 <= k < earlier.len()
                            && #[trigger] earlier[k] == Err(e.refusal)
                            && e.module@ == source.imports@[k]@
                            && forall|j: int| 0 <= j < k ==> #[trigger] earlier[j] is Ok;
                        assert(outcomes[k] == Err(e.refusal));
                        assert(forall|j: int| 0 <= j < k ==> #[trigger] outcomes[j] is Ok);
                    } else {
                        assert(forall|j: int| 0 <= j < iter.index() ==> #[trigger] outcomes[j] is Ok);
                        assert(outcomes[iter.index()] == decision);
                    }
                    assert(self.decisions(source, outcomes, row@, first));
                }
            };
        }
        (row, first)
    }

    /// One row per scanner record in the same order. Each row records
    /// every successful lookup and the first failure, if any.
    spec fn scanned_inputs(&self, imports: Seq<Vec<Import>>, issues: Seq<Option<Issue>>) -> bool {
        &&& imports.len() == self.scanned@.len()
        &&& issues.len() == imports.len()
        &&& forall|i: int| 0 <= i < imports.len() ==> #[trigger] self.scanned_row(
            &self.scanned@[i], imports[i]@, issues[i],
        )
    }

    spec fn for_inputs(&self, request: &Request, local: &Local, tables: Seq<(Table, bool)>) -> bool {
        &&& self.request == request
        &&& self.scanned@ == local.scanned@
        &&& self.own == &local.own
        &&& dependency_index(&local.own, tables, tables.len() as int, self.theirs)
    }

    spec fn accounts_for(&self, answer: Result<ReadMaps, ReadFailure>) -> bool {
        exists|imports: Seq<Vec<Import>>, issues: Seq<Option<Issue>>|
            #[trigger] self.scanned_inputs(imports, issues)
            && tables_sound(imports) && match answer {
                Ok(maps) => one_std(imports) && resolved(imports, issues, Ok(maps)),
                Err(ReadFailure::Resolve(e)) => resolved(imports, issues, Err(e)),
                Err(ReadFailure::IncompatibleStd) => !one_std(imports)
                    && exists|maps: ReadMaps| #[trigger] resolved(imports, issues, Ok(maps)),
                _ => false,
            }
    }

    /// Each successful lookup of a local declaration identifies a
    /// scanned source. Every such source contributes exactly one row.
    fn reads(&self) -> (answer: Result<ReadMaps, ReadFailure<'a>>)
        ensures
            self.sound() ==> self.accounts_for(answer),
            answer matches Err(e) ==> (e is Resolve || e is IncompatibleStd),
            answer matches Ok(maps) ==> maps@.len() == self.scanned@.len(),
            answer matches Err(ReadFailure::Resolve(Failure::Cycle(c))) ==> forall|i: int|
                0 <= i < c@.len() ==> #[trigger] c@[i] < self.scanned@.len(),
    {
        let mut imports: Vec<Vec<Import>> = Vec::with_capacity(self.scanned.len());
        let mut issues = Vec::with_capacity(self.scanned.len());
        for source in iter: self.scanned
            invariant
                imports@.len() == iter.index(),
                issues@.len() == imports@.len(),
                self.sound() ==> tables_sound(imports@),
                self.sound() ==> forall|i: int| 0 <= i < imports@.len() ==> #[trigger] self.scanned_row(
                    &self.scanned@[i], imports@[i]@, issues@[i],
                ),
                forall|i: int, k: int| 0 <= i < imports@.len() && 0 <= k < imports@[i]@.len()
                    ==> (#[trigger] imports@[i]@[k].declared matches Declared::Here(d)
                        ==> d < self.scanned@.len()),
        {
            let (row, first) = self.row(source);
            imports.push(row);
            issues.push(first);
        }
        proof {
            assert forall|i: int, d: usize| 0 <= i < imports@.len()
                && #[trigger] crate::reads::from_here(imports@, i, d) implies d < imports@.len() by {
                let k = choose|k: int| 0 <= k < imports@[i]@.len()
                    && #[trigger] imports@[i]@[k].declared == Declared::Here(d);
            }
        }
        assert(self.sound() ==> self.scanned_inputs(imports@, issues@));
        // Graph construction and reads use the very same Here indices.
        // Exact interfaces (named) additionally rely on the planner supplying
        // every declaring dependency's table, written for this plan. A stale
        // nested entry need not name the interface of its declaration.
        let ghost diagnostics = issues@;
        match resolve(&imports, issues).expect("one row per source and valid local indices") {
            Ok(maps) if compatible_std(&imports) => Ok(maps),
            Ok(_maps) => {
                assert(resolved(imports@, diagnostics, Ok(_maps)));
                assert(exists|maps: ReadMaps| #[trigger] resolved(imports@, diagnostics, Ok(maps)));
                Err(ReadFailure::IncompatibleStd)
            },
            Err(e) => Err(ReadFailure::Resolve(e)),
        }
    }
}

enum ReadFailure<'a> {
    Duplicate((&'a String, &'a str, &'a str)),
    Resolve(Failure<Issue<'a>>),
    IncompatibleStd,
    WrongStd(&'a str, &'a str, &'static str),
}

spec fn valid_imports(tables: Seq<(Table, bool)>) -> bool {
    forall|i: int, k: String| 0 <= i < tables.len()
        && #[trigger] tables[i].0.modules@.contains_key(k) ==>
        btree_map_inv(&tables[i].0.modules@[k].imports)
}

spec fn answers(
    request: &Request, local: &Local, tables: Seq<(Table, bool)>,
    answer: Result<ReadMaps, ReadFailure>,
) -> bool {
    &&& checked_std_name(request.target@, local.scanned@, match answer {
        Err(ReadFailure::WrongStd(source, name, expected)) => Some((source, name, expected)),
        _ => None,
    })
    &&& valid_tables(&local.own, tables) ==> match answer {
        Err(ReadFailure::WrongStd(..)) => true,
        Err(ReadFailure::Duplicate(error)) =>
            exists|target: &str| #[trigger] target@ == request.target@
                && first_duplicate(target, &local.own, tables, error),
        _ => exists|c: Collation| #[trigger] c.for_inputs(request, local, tables)
            && (local_sound(&local.own, local.scanned@) && valid_imports(tables) ==> {
                &&& c.sound()
                &&& c.accounts_for(answer)
            }),
    }
}

/// Local declarations come from `scan_units`. The decoded dependency
/// tables and their nested maps must satisfy the library's tree invariants.
fn module_reads<'a>(
    request: &'a Request, local: &'a Local<'a>, tables: &'a [(Table, bool)],
) -> (answer: Result<ReadMaps, ReadFailure<'a>>)
    ensures
        answer matches Ok(maps) ==> maps@.len() == local.scanned@.len(),
        answer matches Err(ReadFailure::Resolve(Failure::Cycle(c))) ==> forall|i: int|
            0 <= i < c@.len() ==> #[trigger] c@[i] < local.scanned@.len(),
        answers(request, local, tables@, answer),
{
    if let Some((source, name, expected)) = wrong_std(request.target.as_str(), &local.scanned) {
        return Err(ReadFailure::WrongStd(source, name, expected));
    }
    let theirs = match index_dependencies(request.target.as_str(), &local.own, tables) {
        Ok(providers) => providers,
        Err(error) => return Err(ReadFailure::Duplicate(error)),
    };
    let collation = Collation {
        request,
        scanned: &local.scanned,
        own: &local.own,
        theirs: &theirs,
    };
    proof {
        if valid_tables(&local.own, tables@) {
            assert(collation.for_inputs(request, local, tables@));
            if local_sound(&local.own, local.scanned@) && valid_imports(tables@) {
                assert forall|k: &String| #[trigger] collation.theirs@.contains_key(k) implies
                    btree_map_inv(&collation.theirs@[k].1.imports) by {
                    let i = choose|i: int| 0 <= i < tables@.len()
                        && #[trigger] tables@[i].0.modules@.contains_key(*k);
                    assert(collation.theirs@[k].1 == &tables@[i].0.modules@[*k]);
                }
                assert(collation.sound());
            }
        }
    }
    collation.reads()
}

spec fn in_bounds(error: ReadFailure, scanned: Seq<Scanned>) -> bool {
    error matches ReadFailure::Resolve(Failure::Cycle(c)) ==> forall|i: int|
        0 <= i < c@.len() ==> #[trigger] c@[i] < scanned.len()
}

#[verifier::prophetic]
spec fn diagnosed<E, D: Fn(ReadFailure, &[Scanned]) -> E>(
    request: &Request, local: &Local, tables: Seq<(Table, bool)>, diagnose: D, e: E,
) -> bool {
    exists|error: ReadFailure, sources: &[Scanned]| {
        &&& #[trigger] diagnose.ensures((error, sources), e)
        &&& sources@ == local.scanned@
        &&& in_bounds(error, sources@)
        &&& answers(request, local, tables, Err(error))
    }
}

type Prepared<'a> = (Vec<Scanned<'a>>, ReadMaps);

/// The readers accept every path. The diagnostic can refer to sources by
/// index in a cycle, so it needs those indices to be in range.
fn request_reads<
    E, S: Fn(&str) -> Result<Scan, E>, T: Fn(&str) -> Result<Table, E>,
    D: Fn(ReadFailure, &[Scanned]) -> E,
>(
    request: &Request, scan: S, table: T, diagnose: D,
) -> (result: Result<Prepared<'_>, ScanFailure<'_, E>>)
    requires
        forall|path: &str| scan.requires((path,)),
        forall|path: &str| table.requires((path,)),
        forall|error: ReadFailure, sources: &[Scanned]| in_bounds(error, sources@) ==>
            #[trigger] diagnose.requires((error, sources)),
    ensures
        result matches Ok((sources, maps)) ==> {
            &&& sources@.len() == maps@.len()
            &&& obeys_cmp::<String>() ==> sources@.len() == request.units@.len()
        },
        obeys_cmp::<String>() ==> {
            ||| result matches Err(e) && input_failure(request, scan, table, e)
            ||| exists|local: Local, tables: Seq<(Table, bool)>| {
                &&& #[trigger] all_scanned(scan, request, &local)
                &&& #[trigger] loaded(table, request.dependencies@, tables)
                &&& tables.len() == request.dependencies@.len()
                &&& local_sound(&local.own, local.scanned@)
                &&& (forall|i: int| 0 <= i < tables.len() ==>
                    #[trigger] btree_map_inv(&tables[i].0.modules)) ==>
                    valid_tables(&local.own, tables)
                &&& match result {
                    Ok((sources, maps)) => {
                        &&& sources@ == local.scanned@
                        &&& answers(request, &local, tables, Ok(maps))
                    },
                    Err(ScanFailure::Reported(e)) => diagnosed(
                        request, &local, tables, diagnose, e),
                    _ => false,
                }
            }
        },
{
    let (local, tables) = read_inputs(request, scan, table)?;
    match module_reads(request, &local, &tables) {
        Ok(maps) => Ok((local.scanned, maps)),
        Err(error) => {
            let sources = local.scanned.as_slice();
            assert(in_bounds(error, sources@));
            let e = diagnose(error, sources);
            assert(diagnose.ensures((error, sources), e));
            assert(diagnosed(request, &local, tables@, diagnose, e));
            Err(ScanFailure::Reported(e))
        },
    }
}

} // verus!

impl ReadFailure<'_> {
    fn diagnostic(self, request: &Request, scanned: &[Scanned<'_>]) -> CollateError {
        let error = match self {
            Self::WrongStd(source_file, module, expected) => {
                return CollateError::WrongStd {
                    source_file: source_file.to_owned(),
                    module: module.to_owned(),
                    expected,
                };
            }
            Self::IncompatibleStd => {
                return CollateError::IncompatibleStd {
                    target: request.target.clone(),
                };
            }
            Self::Duplicate((module, first, second)) => {
                return CollateError::DeclaredTwice {
                    module: module.clone(),
                    first: first.to_owned(),
                    second: second.to_owned(),
                };
            }
            Self::Resolve(error) => error,
        };
        let target = request.target.clone();
        match error {
            Failure::Import(issue) => {
                let source_file = issue.source.to_owned();
                let module = issue.module.to_owned();
                match issue.refusal {
                    Refusal::NotDeclared => CollateError::NotDeclared {
                        source_file,
                        module,
                        target,
                    },
                    Refusal::NotVisible(table) => CollateError::NotVisible {
                        source_file,
                        module,
                        provider: table.target.clone(),
                        target,
                    },
                    Refusal::StandardMismatch(table) => CollateError::StandardMismatch {
                        source_file,
                        ours: request.standard.clone(),
                        module,
                        provider: table.target.clone(),
                        theirs: table.standard.clone(),
                    },
                }
            }
            Failure::Cycle(cycle) => {
                let around = cycle.iter().chain(cycle.first());
                let declared = around.filter_map(|&source| scanned[source].declares.as_ref());
                let names: Vec<&str> = declared.map(|(name, _)| name.as_str()).collect();
                CollateError::Cycle {
                    target,
                    cycle: names.join(" -> "),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use cabin_driver::CollateUnit;
    use camino::{Utf8Path, Utf8PathBuf};

    /// A target in `dir`: its sources, each with the module it
    /// declares and the modules it imports, as a scan reports them,
    /// and the targets it depends on with whether it sees them.
    fn target(
        dir: &TempDir,
        name: &str,
        sources: &[(&str, Option<&str>, &[&str])],
        dependencies: &[(&str, bool)],
    ) -> CollateAction {
        let path = |file: String| Utf8PathBuf::from_path_buf(dir.path().join(file)).unwrap();
        let units = sources.iter().map(|(source, declares, imports)| {
            let named = |name: &&str| serde_json::json!({ "logical-name": name });
            let provides: Vec<_> = declares.iter().map(named).collect();
            let requires: Vec<_> = imports.iter().map(named).collect();
            let rule = serde_json::json!({ "provides": provides, "requires": requires });
            let scan = serde_json::json!({ "version": 1, "rules": [rule] });
            dir.child(format!("{name}/{source}.o.ddi"))
                .write_str(&scan.to_string())
                .unwrap();
            let module = Utf8Path::new(source).extension() == Some("cppm");
            CollateUnit {
                source: Utf8PathBuf::from(format!("{name}/{source}")),
                scan: path(format!("{name}/{source}.o.ddi")),
                output: path(format!("{name}/{source}.o")),
                map: path(format!("{name}/{source}.o.modmap")),
                interface: module.then(|| path(format!("{name}/{source}.o.pcm"))),
                headers: Vec::new(),
            }
        });
        CollateAction {
            target: format!("{name}:{name}"),
            format: ModuleFormat::Clang,
            standard: "c++20".to_owned(),
            units: units.collect(),
            dependencies: dependencies
                .iter()
                .map(|(dependency, visible)| (path(format!("{dependency}+modules.json")), *visible))
                .collect(),
            dyndep: path(format!("{name}+modules.dd")),
            table: path(format!("{name}+modules.json")),
            description: String::new(),
        }
    }

    fn collate(dir: &TempDir, action: &CollateAction) -> Result<(), CollateError> {
        let request_file = dir.child("request.rsp");
        request_file.write_str(&request(action)).unwrap();
        collate_modules(request_file.path())
    }

    fn text(dir: &TempDir, file: &str) -> String {
        let text = std::fs::read_to_string(dir.path().join(file)).unwrap();
        let dir = dir.path().to_str().unwrap();
        // Ninja's `$:` and `$ ` escapes, and Clang's `\\` in a Windows
        // path.
        text.replace("$:", ":")
            .replace("$ ", " ")
            .replace("\\\\", "\\")
            .replace(dir, "")
            .replace('\\', "/")
    }

    #[test]
    fn an_unknown_module_format_is_a_malformed_request() {
        let dir = TempDir::new().unwrap();
        let action = target(&dir, "t", &[("m.cppm", Some("m"), &[])], &[]);
        let mut data: serde_json::Value = serde_json::from_str(&request(&action)).unwrap();
        data["format"] = "unknown".into();
        let file = dir.child("request.rsp");
        file.write_str(&data.to_string()).unwrap();

        assert!(matches!(
            collate_modules(file.path()),
            Err(CollateError::Parse { path, .. }) if path == file.path()
        ));
        assert!(!action.dyndep.exists() && !action.table.exists());
        assert!(!action.units[0].map.exists());
    }

    #[test]
    fn exports_require_a_table_for_the_planned_target() {
        let dir = TempDir::new().unwrap();
        let owner = target(&dir, "lib", &[("unit.cppm", Some("api"), &[])], &[]);
        assert!(matches!(
            read_modules(&owner.table, &owner.target),
            Err(CollateError::Read { .. })
        ));
        collate(&dir, &owner).unwrap();
        assert!(read_modules(&owner.table, "other:lib").unwrap().is_none());
        let mut modules = read_modules(&owner.table, &owner.target).unwrap().unwrap();
        let api = modules.next().unwrap();
        assert_eq!(api.name, "api");
        assert_eq!(
            api.interface,
            owner.units[0].interface.as_ref().unwrap().as_str()
        );
        assert!(modules.next().is_none());
        let report = &owner.units[0].scan;
        assert_eq!(api.is_interface(report).unwrap(), Some(true));
        std::fs::write(
            report,
            r#"{"rules":[{"provides":[{"logical-name":"unrelated"}]}]}"#,
        )
        .unwrap();
        assert_eq!(api.is_interface(report).unwrap(), None);
        std::fs::write(report, "{").unwrap();
        assert!(matches!(
            api.is_interface(report),
            Err(CollateError::Parse { path, .. }) if path == *report
        ));
        std::fs::remove_file(report).unwrap();
        assert!(matches!(
            api.is_interface(report),
            Err(CollateError::Read { path, .. }) if path == *report
        ));
    }

    #[test]
    fn an_exported_module_names_every_interface_that_an_import_reads() {
        let dir = TempDir::new().unwrap();
        // A Ninja file cannot hold every name of a temporary directory.
        let target = |name, sources: &[_], dependencies: &[_]| {
            let mut action = target(&dir, name, sources, dependencies);
            for unit in &mut action.units {
                unit.output = format!("{}.o", unit.source).into();
                unit.interface = Some(format!("{}.pcm", unit.source).into());
            }
            action
        };
        let base = target("base", &[("base.cppm", Some("base"), &[])], &[]);
        let sources = [
            ("api.cppm", Some("api"), &["zeta", "api:part"][..]),
            ("part.cppm", Some("api:part"), &["base"]),
            ("zeta.cppm", Some("zeta"), &[]),
        ];
        let lib = target("lib", &sources, &[("base", true)]);
        collate(&dir, &base).unwrap();
        collate(&dir, &lib).unwrap();
        let interface = |unit: &CollateUnit| unit.interface.as_ref().unwrap().to_string();
        let [api, part, zeta] = [0, 1, 2].map(|index| interface(&lib.units[index]));
        let base = interface(&base.units[0]);
        let mut modules = read_modules(&lib.table, &lib.target).unwrap().unwrap();
        let exported = modules.find(|module| module.name == "api").unwrap();
        assert_eq!(exported.interface, api);
        assert_eq!(
            exported.imports,
            [("api:part", part), ("base", base), ("zeta", zeta)]
                .map(|(name, file)| (name.to_owned(), file))
        );
    }

    #[test]
    fn a_gcc_request_writes_a_mapper_file() {
        let dir = TempDir::new().unwrap();
        let mut action = target(
            &dir,
            "t",
            &[
                ("m.cppm", Some("m"), &[]),
                ("main.cc", None, &["a.h", "m", "z.h"]),
            ],
            &[],
        );
        action.format = ModuleFormat::Gcc;
        let interface = action.format.interface_path(&action.units[0].output);
        action.units[0].interface = Some(interface.clone());
        action.units[1].headers = vec![
            ("z.h".into(), "first.gcm".into()),
            ("a.h".into(), "second.gcm".into()),
        ];
        collate(&dir, &action).unwrap();
        assert_eq!(
            std::fs::read_to_string(&action.units[0].map).unwrap(),
            format!("m {interface}\n")
        );
        assert_eq!(
            std::fs::read_to_string(&action.units[1].map).unwrap(),
            format!("z.h first.gcm\na.h second.gcm\nm {interface}\n")
        );
    }

    #[test]
    fn msvc_maps_follow_the_scan_and_quote_the_whole_reference() {
        let dir = TempDir::new().unwrap();
        let mut action = target(
            &dir,
            "my lib",
            &[
                ("part.cppm", Some("m:part"), &[]),
                ("m.cppm", Some("m"), &["m:part"]),
                ("main.cc", None, &["m"]),
            ],
            &[],
        );
        action.format = ModuleFormat::Msvc;
        for unit in &mut action.units[..2] {
            unit.interface = Some(action.format.interface_path(&unit.output));
        }
        dir.child("my lib/part.cppm.o.ddi")
            .write_str(
                r#"{"rules":[{"provides":[{"logical-name":"m:part","is-interface":false}]}]}"#,
            )
            .unwrap();
        collate(&dir, &action).unwrap();
        let part = action.units[0].interface.as_ref().unwrap();
        let primary = action.units[1].interface.as_ref().unwrap();
        let map = |i: usize| std::fs::read_to_string(&action.units[i].map).unwrap();
        assert_eq!(
            map(0),
            format!("\u{feff}/internalPartition /ifcOutput \"{part}\"\n")
        );
        assert_eq!(
            map(1),
            format!("\u{feff}/interface /ifcOutput \"{primary}\"\n/reference \"m:part={part}\"\n")
        );
        assert_eq!(
            map(2),
            format!("\u{feff}/reference \"m={primary}\"\n/reference \"m:part={part}\"\n")
        );
    }

    #[test]
    fn the_first_unreadable_scan_is_reported_at_its_requested_path() {
        let dir = TempDir::new().unwrap();
        let mut action = target(
            &dir,
            "t",
            &[
                ("first.cc", None, &[]),
                ("second.cc", None, &[]),
                ("later.cppm", None, &[]),
            ],
            &[("missing", true)],
        );
        let scan = action.units[1].scan.with_file_name("other.ddi");
        action.units[1].scan = scan.clone();
        assert!(matches!(
            collate(&dir, &action),
            Err(CollateError::Read { path, .. }) if path == scan.as_std_path()
        ));

        std::fs::write(&scan, r#"{"rules":[{"requires":[{}]}]}"#).unwrap();
        assert!(matches!(
            collate(&dir, &action),
            Err(CollateError::Parse { path, .. }) if path == scan.as_std_path()
        ));

        std::fs::write(&scan, r#"{"rules":[]}"#).unwrap();
        assert!(matches!(
            collate(&dir, &action),
            Err(CollateError::NoModuleDeclared { source_file }) if source_file == "t/later.cppm"
        ));
        assert!(!action.dyndep.exists() && !action.table.exists());
        assert!(action.units.iter().all(|unit| !unit.map.exists()));
    }

    #[test]
    fn a_hidden_table_must_be_read_before_later_dependencies() {
        let dir = TempDir::new().unwrap();
        collate(&dir, &target(&dir, "base", &[], &[])).unwrap();
        let action = target(
            &dir,
            "t",
            &[],
            &[("base", true), ("hidden", false), ("later", true)],
        );
        let hidden = &action.dependencies[1].0;
        assert!(matches!(
            collate(&dir, &action),
            Err(CollateError::Read { path, .. }) if path == hidden.as_std_path()
        ));
        std::fs::write(hidden, "{}").unwrap();
        assert!(matches!(
            collate(&dir, &action),
            Err(CollateError::Parse { path, .. }) if path == hidden.as_std_path()
        ));
        collate(&dir, &target(&dir, "hidden", &[], &[])).unwrap();
        assert!(matches!(
            collate(&dir, &action),
            Err(CollateError::Read { path, .. }) if path == action.dependencies[2].0.as_std_path()
        ));
        assert!(!action.dyndep.exists() && !action.table.exists());
    }

    #[test]
    fn a_scan_takes_imports_in_order_across_rules() {
        let scan: Scan = serde_json::from_str(
            r#"{"rules":[
                {"requires":[{"logical-name":"b"}]},
                {},
                {"provides":[{"logical-name":"m"}],
                 "requires":[{"logical-name":"a"},{"logical-name":"b"}]}
            ]}"#,
        )
        .unwrap();
        let unit = Unit {
            source: "m.cppm".into(),
            scan: "m.ddi".into(),
            output: "m.o".into(),
            map: "m.modmap".into(),
            interface: Some("m.pcm".into()),
            headers: Vec::new(),
        };
        let Ok(source) = scan.source(&unit) else {
            panic!("the second nonempty rule declares the module");
        };
        assert_eq!(source.declares, Some(("m".into(), "m.pcm")));
        assert_eq!(source.imports, ["b", "a", "b"]);
        // GCC reports a header unit as a module with the name of its path.
        let unit = Unit {
            headers: vec![("b".into(), "b.gcm".into())],
            ..unit
        };
        assert!(matches!(scan.source(&unit), Ok(source) if source.imports == ["a"]));

        // cl reports it by the name and the search in the source.
        let scan: Scan = serde_json::from_str(
            r#"{"rules":[{"requires":[
                {"logical-name":"b.hpp","source-path":"c:\\b.hpp","lookup-method":"include-quote"},
                {"logical-name":"a"},
                {"logical-name":"vector","source-path":"c:\\vector","lookup-method":"include-angle"},
                {"logical-name":"c","lookup-method":"by-name"}
            ]}]}"#,
        )
        .unwrap();
        let unit = Unit {
            interface: None,
            headers: Vec::new(),
            ..unit
        };
        assert!(matches!(scan.source(&unit), Ok(source) if source.imports == ["a", "c"]));
    }

    /// A compile reads the compiled interface of every module its
    /// source imports and of every module those import, its own
    /// target's and its dependencies', and is ordered after the
    /// compiles that write them.
    #[test]
    fn a_compile_is_given_and_ordered_after_every_interface_it_reads() {
        let dir = TempDir::new().unwrap();
        let base = target(&dir, "base", &[("base.cppm", Some("base"), &[])], &[]);
        collate(&dir, &base).unwrap();
        let greet = target(
            &dir,
            "greet",
            &[
                ("greet.cppm", Some("greet"), &["greet:part"]),
                ("part.cppm", Some("greet:part"), &["base"]),
                ("impl.cc", None, &["greet"]),
                ("plain.cc", None, &[]),
            ],
            &[("base", true)],
        );
        collate(&dir, &greet).unwrap();
        // It sees `greet`, and `base` only through it.
        let app = target(
            &dir,
            "app",
            &[("main.cc", None, &["greet"])],
            &[("greet", true), ("base", false)],
        );
        collate(&dir, &app).unwrap();

        assert_eq!(
            text(&dir, "greet+modules.dd"),
            "ninja_dyndep_version = 1
build /greet/greet.cppm.o | /greet/greet.cppm.o.pcm: dyndep | /base/base.cppm.o.pcm /greet/part.cppm.o.pcm
build /greet/part.cppm.o | /greet/part.cppm.o.pcm: dyndep | /base/base.cppm.o.pcm
build /greet/impl.cc.o: dyndep | /base/base.cppm.o.pcm /greet/greet.cppm.o.pcm /greet/part.cppm.o.pcm
build /greet/plain.cc.o: dyndep
"
        );
        assert_eq!(
            text(&dir, "greet/greet.cppm.o.modmap"),
            "\"-fmodule-output=/greet/greet.cppm.o.pcm\"
\"-fmodule-file=base=/base/base.cppm.o.pcm\"
\"-fmodule-file=greet:part=/greet/part.cppm.o.pcm\"
"
        );
        assert_eq!(text(&dir, "greet/plain.cc.o.modmap"), "");
        assert_eq!(
            text(&dir, "app+modules.dd"),
            "ninja_dyndep_version = 1
build /app/main.cc.o: dyndep | /base/base.cppm.o.pcm /greet/greet.cppm.o.pcm /greet/part.cppm.o.pcm
"
        );
    }

    #[test]
    fn an_undeclared_standard_module_names_the_manifest_key() {
        let dir = TempDir::new().unwrap();
        for module in ["std", "std.compat"] {
            let action = target(&dir, "app", &[("main.cc", None, &[module])], &[]);
            let error = collate(&dir, &action).unwrap_err().to_string();
            assert!(error.contains("import-std = true"), "{error}");
        }
    }

    #[test]
    fn the_installed_provider_declares_std_and_then_std_compat() {
        let dir = TempDir::new().unwrap();
        let collated = |std: &str, compat: &str| {
            let units: &[(&str, _, &[&str])] = &[
                ("std.cppm", Some(std), &[]),
                ("std.compat.cppm", Some(compat), &["std"]),
            ];
            let mut provider = target(&dir, "vendor", units, &[]);
            provider.target = "std".to_owned();
            collate(&dir, &provider)
        };
        collated("std", "std.compat").unwrap();
        for (std, compat, wrong) in [
            ("std.compat", "std", "std.compat"),
            ("std", "other", "other"),
        ] {
            assert!(matches!(
                collated(std, compat),
                Err(CollateError::WrongStd { module, .. }) if module == wrong
            ));
        }
    }

    #[test]
    fn private_std_reads_must_agree_with_direct_and_other_private_reads() {
        let dir = TempDir::new().unwrap();
        for (vendor, lib) in [("a", "one"), ("b", "two")] {
            let mut provider = target(&dir, vendor, &[("std.cppm", Some("std"), &[])], &[]);
            provider.target = "std".to_owned();
            collate(&dir, &provider).unwrap();
            let library = target(
                &dir,
                lib,
                &[("lib.cppm", Some(lib), &["std"])],
                &[(vendor, true)],
            );
            collate(&dir, &library).unwrap();
        }
        let app = |imports: &[&str], deps: &[(&str, bool)]| {
            let action = target(&dir, "app", &[("main.cc", None, imports)], deps);
            collate(&dir, &action)
        };
        let both = [("one", true), ("two", true)];
        assert!(
            app(&["std"], &both)
                .unwrap_err()
                .to_string()
                .contains("import-std = true")
        );
        assert!(matches!(
            app(&["one", "two", "std"], &both),
            Err(CollateError::NotDeclared { .. })
        ));
        let cycle = target(
            &dir,
            "cycle",
            &[("self.cppm", Some("self"), &["one", "two", "self"])],
            &both,
        );
        assert!(matches!(
            collate(&dir, &cycle),
            Err(CollateError::Cycle { .. })
        ));
        assert!(matches!(
            app(&["one", "two"], &both),
            Err(CollateError::IncompatibleStd { .. })
        ));
        for imports in [["std", "one"], ["one", "std"]] {
            assert!(matches!(
                app(&imports, &[("one", true), ("b", true)]),
                Err(CollateError::IncompatibleStd { .. })
            ));
            app(&imports, &[("one", true), ("a", true)]).unwrap();
        }
        let nested = BTreeMap::from([("std".to_owned(), "b.pcm".to_owned())]);
        assert!(!compatible_std(&[vec![Import {
            module: "std",
            interface: "a.pcm",
            declared: Declared::There(&nested),
        }]]));
    }

    /// Ninja reruns no compile for a scan that found the same modules.
    #[test]
    fn a_collation_leaves_unchanged_maps_and_tables_alone() {
        let dir = TempDir::new().unwrap();
        let base = target(&dir, "base", &[("base.cppm", Some("base"), &[])], &[]);
        collate(&dir, &base).unwrap();
        let written = |file: &str| {
            let path = dir.path().join(file);
            std::fs::metadata(path).unwrap().modified().unwrap()
        };
        let files = ["base+modules.json", "base/base.cppm.o.modmap"];
        let before = files.map(written);
        std::thread::sleep(std::time::Duration::from_millis(20));
        collate(&dir, &base).unwrap();
        assert_eq!(files.map(written), before);
    }

    #[test]
    fn a_collation_that_ends_early_lacks_an_output() {
        let dir = TempDir::new().unwrap();
        let sources = [("a.cc", None, &["base"][..]), ("b.cc", None, &["base"])];
        for base in ["one", "two"] {
            let base = target(&dir, base, &[("base.cppm", Some("base"), &[])], &[]);
            collate(&dir, &base).unwrap();
        }
        let (one, two) = (("one", true), ("two", true));
        collate(&dir, &target(&dir, "app", &sources, &[one])).unwrap();
        let dyndep = dir.child("app+modules.dd");
        let before = text(&dir, "app+modules.dd");

        // The second map cannot be written.
        let second = dir.child("app/b.cc.o.modmap");
        std::fs::remove_file(second.path()).unwrap();
        second.create_dir_all().unwrap();
        assert!(matches!(
            collate(&dir, &target(&dir, "app", &sources, &[two])),
            Err(CollateError::Write(NinjaError::Io { path, .. })) if path == second.path()
        ));
        assert!(text(&dir, "app/a.cc.o.modmap").contains("two/base"));
        assert!(!dyndep.exists());

        std::fs::remove_dir(second.path()).unwrap();
        collate(&dir, &target(&dir, "app", &sources, &[one])).unwrap();
        assert!(text(&dir, "app/a.cc.o.modmap").contains("one/base"));
        assert_eq!(text(&dir, "app+modules.dd"), before);
    }

    #[test]
    fn failures_follow_dependency_order_then_scanner_order() {
        let dir = TempDir::new().unwrap();
        let invalid = target(
            &dir,
            "t",
            &[
                ("a.cppm", Some("a"), &["missing", "b"]),
                ("b.cppm", Some("b"), &["first", "second"]),
            ],
            &[],
        );
        assert!(matches!(
            collate(&dir, &invalid),
            Err(CollateError::NotDeclared { source_file, module, .. })
                if source_file == "t/b.cppm" && module == "first"
        ));
        let cycle = target(
            &dir,
            "t",
            &[
                ("plain.cc", None, &[]),
                ("a.cppm", Some("a"), &["missing", "b"]),
                ("b.cppm", Some("b"), &["first", "a"]),
            ],
            &[("hidden", false)],
        );
        assert!(matches!(
            collate(&dir, &cycle),
            Err(CollateError::Read { path, .. }) if path == cycle.dependencies[0].0.as_std_path()
        ));
        collate(&dir, &target(&dir, "hidden", &[], &[])).unwrap();
        assert!(matches!(
            collate(&dir, &cycle),
            Err(CollateError::Cycle { cycle, .. }) if cycle == "a -> b -> a"
        ));
        assert!(!cycle.dyndep.exists() && !cycle.table.exists());
        assert!(cycle.units.iter().all(|unit| !unit.map.exists()));
    }

    #[test]
    fn hidden_dependencies_report_the_first_shared_module() {
        let dir = TempDir::new().unwrap();
        for name in ["left", "right"] {
            let provider = target(
                &dir,
                name,
                &[("z.cppm", Some("z"), &[]), ("a.cppm", Some("a"), &[])],
                &[],
            );
            collate(&dir, &provider).unwrap();
        }
        let consumer = target(
            &dir,
            "t",
            &[("t.cc", None, &[])],
            &[("right", false), ("left", false)],
        );
        assert_eq!(
            collate(&dir, &consumer).unwrap_err().to_string(),
            "the module `a` is declared twice: by `right:right` and by `left:left`"
        );
    }

    /// A C-only target has no scans. Its first duplicate follows dependency
    /// order even if a later conflict has a lexically smaller name.
    #[test]
    fn a_duplicate_dependency_reaches_a_target_without_scans() {
        let dir = TempDir::new().unwrap();
        for (name, module) in [("first", "z"), ("next", "a"), ("third", "z"), ("last", "a")] {
            let provider = target(&dir, name, &[("m.cppm", Some(module), &[])], &[]);
            collate(&dir, &provider).unwrap();
        }
        let mut consumer = target(
            &dir,
            "t",
            &[],
            &[
                ("first", false),
                ("next", true),
                ("third", false),
                ("last", true),
            ],
        );
        for standard in ["c++20", ""] {
            consumer.standard = standard.to_owned();
            assert!(matches!(
                collate(&dir, &consumer),
                Err(CollateError::DeclaredTwice { module, first, second })
                    if module == "z" && first == "first:first" && second == "third:third"
            ));
        }
    }

    /// The dyndep file is made first, so what it cannot hold leaves no
    /// module map and no table that a later build would take as current.
    #[test]
    fn a_path_the_dyndep_file_cannot_hold_writes_nothing() {
        let dir = TempDir::new().unwrap();
        let mut action = target(&dir, "t", &[("a.cppm", Some("a"), &[])], &[]);
        action.units[0].interface = Some(Utf8PathBuf::from("a|b.pcm"));
        assert!(matches!(
            collate(&dir, &action),
            Err(CollateError::Write(NinjaError::DyndepPathHasPipe(_)))
        ));
        action.units[0].interface = Some(Utf8PathBuf::new());
        assert!(matches!(
            collate(&dir, &action),
            Err(CollateError::Write(NinjaError::EmptyPath))
        ));
        assert!(!action.dyndep.exists() && !action.table.exists());
        assert!(!action.units[0].map.exists());
    }

    /// Sources and modules that do not fit together are reported by
    /// the names a reader knows them by.
    #[test]
    fn what_does_not_fit_together_is_reported() {
        let dir = TempDir::new().unwrap();
        let fails = |action: &CollateAction| collate(&dir, action).unwrap_err().to_string();
        let base = target(&dir, "base", &[("base.cppm", Some("base"), &[])], &[]);
        collate(&dir, &base).unwrap();

        let plain = target(&dir, "t", &[("a.cc", Some("a"), &[])], &[]);
        assert!(fails(&plain).starts_with("`t/a.cc` declares the module `a`, which only"));
        let empty = target(&dir, "t", &[("a.cppm", None, &[])], &[]);
        assert!(fails(&empty).starts_with("`t/a.cppm` declares no module"));

        let twice = target(
            &dir,
            "t",
            &[
                ("plain.cc", None, &[]),
                ("a.cppm", Some("a"), &[]),
                ("b.cppm", Some("a"), &[]),
                ("later.cppm", None, &[]),
            ],
            &[],
        );
        assert_eq!(
            fails(&twice),
            "the module `a` is declared twice: by `t/a.cppm` and by `t/b.cppm`"
        );
        let again = target(
            &dir,
            "t",
            &[("a.cppm", Some("base"), &[])],
            &[("base", true)],
        );
        assert_eq!(
            fails(&again),
            "the module `base` is declared twice: by `t:t` and by `base:base`"
        );

        let nowhere = target(
            &dir,
            "t",
            &[("a.cc", None, &["nowhere"])],
            &[("base", true)],
        );
        assert_eq!(
            fails(&nowhere),
            "`t/a.cc` imports the module `nowhere`, which neither `t:t` nor a target it depends on declares"
        );
        // One program links both, importable or not.
        let unseen = target(
            &dir,
            "t",
            &[("a.cppm", Some("base"), &[])],
            &[("base", false)],
        );
        assert_eq!(fails(&unseen), fails(&again));

        let hidden = target(&dir, "t", &[("a.cc", None, &["base"])], &[("base", false)]);
        assert!(fails(&hidden).starts_with(
            "`t/a.cc` imports the module `base` of `base:base`, which `t:t` reaches only through"
        ),);

        let mut newer = target(&dir, "t", &[("a.cc", None, &["base"])], &[("base", true)]);
        newer.standard = "c++23".to_owned();
        assert!(
            fails(&newer).starts_with(
                "`t/a.cc` compiles as c++23 and imports the module `base`, which `base:base` compiles as c++20;"
            ),
        );

        let cycle = target(
            &dir,
            "t",
            &[
                ("a.cppm", Some("a"), &["b"]),
                ("b.cppm", Some("b"), &["c"]),
                ("c.cppm", Some("c"), &["b"]),
            ],
            &[],
        );
        assert_eq!(
            fails(&cycle),
            "the modules of `t:t` import each other in a cycle: b -> c -> b"
        );
    }
}
