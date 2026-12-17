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
//! they re-export through `public` edges.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use camino::Utf8Path;
use serde::{Deserialize, Serialize};

use cabin_driver::{CollateAction, ModuleFormat};
use cabin_workspace::topo::topological_order;

use crate::NinjaError;
use crate::escape::escape_dyndep_path;
use crate::reads::{Declared, Import, reads};
use crate::writer::write_if_changed;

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
        "`{source_file}` imports the module `{module}`, which neither `{target}` nor a target it depends on declares"
    )]
    NotDeclared {
        source_file: String,
        module: String,
        target: String,
    },

    #[error(
        "`{source_file}` imports the module `{module}` of `{provider}`, which `{target}` reaches only through another target's private dependency; name `{provider}` in the `deps` of `{target}`"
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
}

/// What a collation is asked: a [`CollateAction`], as the build file
/// hands it over.
#[derive(Serialize, Deserialize)]
struct Request {
    target: String,
    format: String,
    standard: String,
    units: Vec<Unit>,
    dependencies: Vec<Dependency>,
    dyndep: String,
    table: String,
}

#[derive(Serialize, Deserialize)]
struct Unit {
    source: String,
    scan: String,
    output: String,
    map: String,
    interface: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Dependency {
    table: String,
    visible: bool,
}

/// The modules one target declares.
#[derive(Serialize, Deserialize)]
struct Table {
    target: String,
    standard: String,
    modules: BTreeMap<String, Module>,
}

#[derive(Serialize, Deserialize)]
struct Module {
    /// The compiled module interface.
    interface: String,
    /// The compiled interface of every module a compile importing
    /// this one reads with it, by module name.
    imports: BTreeMap<String, String>,
}

/// The parts of a P1689 report a collation reads.
#[derive(Deserialize)]
struct Scan {
    #[serde(default)]
    rules: Vec<Rule>,
}

#[derive(Deserialize)]
struct Rule {
    #[serde(default)]
    provides: Vec<Named>,
    #[serde(default)]
    requires: Vec<Named>,
}

#[derive(Deserialize)]
struct Named {
    #[serde(rename = "logical-name")]
    name: String,
}

/// The request [`collate_modules`] reads for `action`, on one line.
pub(crate) fn request(action: &CollateAction) -> String {
    let request = Request {
        target: action.target.clone(),
        format: action.format.as_str().to_owned(),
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
struct Scanned<'a> {
    unit: &'a Unit,
    /// The module it declares, and the compiled interface of it.
    declares: Option<(String, &'a str)>,
    imports: Vec<String>,
}

/// Collate the scans the request file at `request` names.  Every
/// output is left alone when it already holds what would be written,
/// so that only the compiles a changed import concerns run again.
///
/// # Errors
/// When a file cannot be read or written, and when the target's
/// sources and its dependencies' modules do not fit together: see
/// [`CollateError`].
pub fn collate_modules(request: &Path) -> Result<(), CollateError> {
    let request: Request = read(&request.to_string_lossy())?;
    let target = &request.target;

    let mut scanned = Vec::new();
    // By module name, the index in `scanned` of the source declaring it.
    let mut own: BTreeMap<String, usize> = BTreeMap::new();
    for unit in &request.units {
        let scan: Scan = read(&unit.scan)?;
        let source_file = || unit.source.clone();
        let imports = scan.rules.iter().flat_map(|rule| &rule.requires);
        let imports = imports.map(|import| import.name.clone()).collect();
        let provided = scan.rules.iter().flat_map(|rule| &rule.provides).next();
        let declares = match (provided, &unit.interface) {
            (None, Some(_)) => {
                return Err(CollateError::NoModuleDeclared {
                    source_file: source_file(),
                });
            }
            (Some(module), None) => {
                return Err(CollateError::ModuleInPlainSource {
                    source_file: source_file(),
                    module: module.name.clone(),
                });
            }
            (Some(module), Some(interface)) => {
                if let Some(first) = own.insert(module.name.clone(), scanned.len()) {
                    let first: &Scanned = &scanned[first];
                    return Err(CollateError::DeclaredTwice {
                        module: module.name.clone(),
                        first: first.unit.source.clone(),
                        second: source_file(),
                    });
                }
                Some((module.name.clone(), interface.as_str()))
            }
            (None, None) => None,
        };
        scanned.push(Scanned {
            unit,
            declares,
            imports,
        });
    }

    // By module name, what the dependencies declare, and whether the
    // target may import it.  One program links them all, so a name is
    // declared once among them, importable or not.
    let mut tables: Vec<(Table, bool)> = Vec::new();
    for dependency in &request.dependencies {
        tables.push((read(&dependency.table)?, dependency.visible));
    }
    let mut theirs: BTreeMap<&str, (&Table, &Module, bool)> = BTreeMap::new();
    for (table, may_import) in &tables {
        for (name, module) in &table.modules {
            let ours = own.get(name).map(|_| target.as_str());
            let first =
                ours.or_else(|| theirs.get(name.as_str()).map(|(first, ..)| &*first.target));
            if let Some(first) = first {
                return Err(CollateError::DeclaredTwice {
                    module: name.clone(),
                    first: first.to_owned(),
                    second: table.target.clone(),
                });
            }
            theirs.insert(name, (table, module, *may_import));
        }
    }

    let collation = Collation {
        request: &request,
        scanned: &scanned,
        own: &own,
        theirs: &theirs,
    };
    Ok(write(&request, &scanned, collation.reads()?)?)
}

/// Write what a collation found: `reads` holds, for each of `scanned`,
/// the compiled interfaces its compile reads, by module name.
fn write(
    request: &Request,
    scanned: &[Scanned],
    reads: Vec<BTreeMap<String, String>>,
) -> Result<(), NinjaError> {
    let format = ModuleFormat::from_name(&request.format)
        .unwrap_or_else(|| unreachable!("`request` writes a format's own name"));
    let mut dyndep = String::from("ninja_dyndep_version = 1\n");
    let mut table = Table {
        target: request.target.clone(),
        standard: request.standard.clone(),
        modules: BTreeMap::new(),
    };
    for (source, reads) in scanned.iter().zip(reads) {
        let declares = source.declares.as_ref();
        let declares = declares.map(|(name, interface)| (name.as_str(), *interface));

        let imports: Vec<(&str, &Utf8Path)> = reads
            .iter()
            .map(|(name, interface)| (name.as_str(), Utf8Path::new(interface)))
            .collect();
        let map = format.map(
            declares.map(|(name, interface)| (name, Utf8Path::new(interface))),
            &imports,
        );
        write_if_changed(Path::new(&source.unit.map), map.as_bytes())?;

        dyndep.push_str("build ");
        dyndep.push_str(&escape_dyndep_path(&source.unit.output)?);
        if let Some((_, interface)) = declares {
            dyndep.push_str(" | ");
            dyndep.push_str(&escape_dyndep_path(interface)?);
        }
        dyndep.push_str(": dyndep");
        for (position, interface) in reads.values().enumerate() {
            dyndep.push_str(if position == 0 { " | " } else { " " });
            dyndep.push_str(&escape_dyndep_path(interface)?);
        }
        dyndep.push('\n');

        if let Some((name, interface)) = declares {
            let module = Module {
                interface: interface.to_owned(),
                imports: reads,
            };
            table.modules.insert(name.to_owned(), module);
        }
    }
    write_if_changed(Path::new(&request.dyndep), dyndep.as_bytes())?;
    let table = serde_json::to_vec(&table).expect("strings serialize");
    write_if_changed(Path::new(&request.table), &table)?;
    Ok(())
}

struct Collation<'a> {
    request: &'a Request,
    scanned: &'a [Scanned<'a>],
    own: &'a BTreeMap<String, usize>,
    theirs: &'a BTreeMap<&'a str, (&'a Table, &'a Module, bool)>,
}

impl Collation<'_> {
    /// For each source, the compiled interface of every module its
    /// compile reads, by module name: those it imports and those they
    /// import.
    fn reads(&self) -> Result<Vec<BTreeMap<String, String>>, CollateError> {
        let target = &self.request.target;
        // The source of this target declaring `module`, and the
        // compiled interface.
        let own = |module: &String| {
            let &source = self.own.get(module)?;
            let (_, interface) = self.scanned[source].declares.as_ref()?;
            Some((source, *interface))
        };
        // Per source, the sources it imports a module from.
        let declarers = |source: &Scanned| {
            let imports = source.imports.iter();
            imports.filter_map(|module| Some(own(module)?.0)).collect()
        };
        let edges: Vec<Vec<usize>> = self.scanned.iter().map(declarers).collect();
        let order = topological_order(&edges).expect("a module's declarer is one of the sources");
        let order = order.map_err(|cycle| {
            let around = cycle.iter().chain(cycle.first());
            let declared = around.filter_map(|&source| self.scanned[source].declares.as_ref());
            let names: Vec<&str> = declared.map(|(name, _)| name.as_str()).collect();
            CollateError::Cycle {
                target: target.clone(),
                cycle: names.join(" -> "),
            }
        })?;

        // Sources in `order`, imports as scanned: the first import that
        // does not fit, read that way, is the one reported.
        let mut imports: Vec<Vec<Import>> = self.scanned.iter().map(|_| Vec::new()).collect();
        for &index in &order {
            let source = &self.scanned[index];
            let source_file = || source.unit.source.clone();
            for module in &source.imports {
                let (interface, declared) = if let Some((declarer, interface)) = own(module) {
                    (interface, Declared::Here(declarer))
                } else if let Some((table, declared, may_import)) = self.theirs.get(module.as_str())
                {
                    if !may_import {
                        return Err(CollateError::NotVisible {
                            source_file: source_file(),
                            module: module.clone(),
                            provider: table.target.clone(),
                            target: target.clone(),
                        });
                    }
                    if table.standard != self.request.standard {
                        return Err(CollateError::StandardMismatch {
                            source_file: source_file(),
                            ours: self.request.standard.clone(),
                            module: module.clone(),
                            provider: table.target.clone(),
                            theirs: table.standard.clone(),
                        });
                    }
                    (
                        declared.interface.as_str(),
                        Declared::There(&declared.imports),
                    )
                } else {
                    return Err(CollateError::NotDeclared {
                        source_file: source_file(),
                        module: module.clone(),
                        target: target.clone(),
                    });
                };
                imports[index].push(Import {
                    module,
                    interface,
                    declared,
                });
            }
        }
        // The same `own` lookup supplies every local edge and its
        // `Here` index, so the topological order covers these imports.
        // Exact interfaces (`named`) also rely on the planner supplying
        // the complete set of declaring dependencies' tables, each
        // produced by `write` for this plan.
        // Each nested import then traces to a unique declaration checked
        // by `collate_modules`. Stale nested entries aren't checked.
        Ok(reads(&imports, &order).expect("a source comes after those it imports from"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use cabin_driver::CollateUnit;
    use camino::Utf8PathBuf;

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

    /// What a collation would not change it does not write, so Ninja
    /// reruns no compile for a scan that found the same modules.
    #[test]
    fn a_collation_that_changes_nothing_writes_nothing() {
        let dir = TempDir::new().unwrap();
        let base = target(&dir, "base", &[("base.cppm", Some("base"), &[])], &[]);
        collate(&dir, &base).unwrap();
        let written = |file: &str| {
            let path = dir.path().join(file);
            std::fs::metadata(path).unwrap().modified().unwrap()
        };
        let files = [
            "base+modules.dd",
            "base+modules.json",
            "base/base.cppm.o.modmap",
        ];
        let before = files.map(written);
        std::thread::sleep(std::time::Duration::from_millis(20));
        collate(&dir, &base).unwrap();
        assert_eq!(files.map(written), before);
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
            &[("a.cppm", Some("a"), &[]), ("b.cppm", Some("a"), &[])],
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
