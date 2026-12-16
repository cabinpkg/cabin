//! Transform a normal build graph into a syntax-check graph for
//! `cabin check`.  Each compile of a selected package becomes a
//! syntax-only check that produces a stamp instead of an object, which
//! `cabin-ninja` lowers via [`cabin_driver::lower()`] and renders
//! through the `c_check` / `cxx_check` rules; every other action is
//! dropped.

use std::path::PathBuf;

use camino::{Utf8Path, Utf8PathBuf};

use cabin_driver::{BuildAction, CompileAction, CompileMode, PchUse};

use crate::PlannedStandardError;
use crate::graph::BuildGraph;

/// Stamp file `cabin stamp` writes after a successful syntax check.  Lives
/// beside the object the normal build would have produced, so Ninja
/// creates the same parent directory and the retained depfile write
/// lands in an existing directory.
fn check_stamp_path(object: &Utf8Path) -> Utf8PathBuf {
    Utf8PathBuf::from(format!("{object}.check"))
}

/// Rewrite a build graph into a syntax-check graph: every compile of a
/// selected workspace package becomes an `-fsyntax-only` check that
/// produces a stamp instead of an object, and all assemble, archive, link,
/// and dependency-package actions are dropped. `selected_pkg_dirs` are the
/// per-package build directories (`<build_dir>/<profile>/packages/<pkg>`)
/// whose translation units should be checked.  The scans and collations
/// of C++ modules stay, and so does the real compile of each source
/// other sources import, of any package: a check reads the compiled
/// module interface it writes.
///
/// The transform is purely semantic: it flips each surviving compile's
/// [`CompileMode`] from [`CompileMode::Object`] to
/// [`CompileMode::SyntaxOnly`] and retypes its description.  The
/// compiler driver, wrapper, depfile, and flags are preserved
/// untouched; the actual `-fsyntax-only` / `-MT <stamp>`
/// argv is produced later by lowering, not here. `compile_commands` is
/// passed through unchanged so IDE tooling keeps the real object-build
/// commands.  Recorded MSVC standard violations are pruned with the
/// same path filter as their compiles: a dependency compile the
/// check drops must not gate the check.
///
/// `selected_pkg_dirs` stay [`std::path::PathBuf`]: they are
/// filesystem build directories used only for an ancestor comparison
/// against each object, never embedded in a command.
pub fn into_check_graph(graph: BuildGraph, selected_pkg_dirs: &[PathBuf]) -> BuildGraph {
    let mut actions = Vec::new();
    let mut default_outputs = Vec::new();
    // Workspace-own scope: only check translation units whose
    // object would live under a selected package's build dir.
    let selected = |object: &Utf8Path| {
        selected_pkg_dirs
            .iter()
            .any(|dir| object.as_std_path().starts_with(dir))
    };
    let mut precompiles = Vec::new();
    for action in graph.actions {
        let mut compile = match action {
            BuildAction::Compile(compile) if matches!(compile.mode, CompileMode::Precompile(_)) => {
                precompiles.push(compile);
                continue;
            }
            BuildAction::Compile(compile) => compile,
            // What its target's kept compiles need, and nothing of
            // those dropped below: Ninja refuses a dyndep file that
            // names an edge the build does not have.
            BuildAction::Collate(mut collate) => {
                collate
                    .units
                    .retain(|unit| unit.interface.is_some() || selected(&unit.output));
                for unit in &mut collate.units {
                    if unit.interface.is_none() {
                        unit.output = check_stamp_path(&unit.output);
                    }
                }
                if !collate.units.is_empty() {
                    actions.push(BuildAction::Collate(collate));
                }
                continue;
            }
            _ => continue,
        };
        // A check of a source that imports a module reads the module's
        // compiled interface, which only the real compile of its
        // source writes, whichever package it is in.
        let interface = compile
            .modules
            .as_ref()
            .is_some_and(|modules| modules.interface.is_some());
        if !interface && !selected(&compile.object) {
            continue;
        }
        if interface || matches!(compile.mode, CompileMode::Scan { .. }) {
            // A dependency's too: Ninja learns which compile writes a
            // compiled interface only from a compile it was asked for.
            if compile.mode == CompileMode::Object {
                default_outputs.push(compile.object.clone());
            }
            actions.push(BuildAction::Compile(compile));
            continue;
        }
        let stamp = check_stamp_path(&compile.object);
        compile.description = format!("CHECK {}", compile.object);
        compile.mode = CompileMode::SyntaxOnly {
            stamp: stamp.clone(),
        };
        // A check reads the header itself rather than build what it
        // does not otherwise need.  A modular compile keeps the
        // precompiled form: Clang reads a module's interface with the
        // same flags it was compiled with.
        if compile.modules.is_none()
            && let Some(PchUse::Binary(pch)) = &compile.pch
        {
            compile.pch = Some(PchUse::Text(pch.header.clone()));
        }
        actions.push(BuildAction::Compile(compile));
        default_outputs.push(stamp);
    }
    // The precompiles that the compiles kept still read.
    let read: Vec<Utf8PathBuf> = actions
        .iter()
        .filter_map(|action| match action {
            BuildAction::Compile(CompileAction {
                pch: Some(PchUse::Binary(pch)),
                ..
            }) => Some(pch.artifact.clone()),
            _ => None,
        })
        .collect();
    actions.extend(
        precompiles
            .into_iter()
            .filter(|precompile| match &precompile.mode {
                CompileMode::Precompile(pch) => read.contains(&pch.artifact),
                _ => false,
            })
            .map(BuildAction::Compile),
    );
    let compiled = |object: &Utf8Path| {
        let compiles =
            |action: &BuildAction| matches!(action, BuildAction::Compile(c) if c.object == object);
        actions.iter().any(compiles)
    };
    let standard_violations = graph
        .standard_violations
        .into_iter()
        .filter(|violation| match violation.error {
            PlannedStandardError::AssemblyNeedsToolchain { .. } => false,
            // Recorded against an assembly object when the target
            // compiles no C/C++, which a check never assembles.
            PlannedStandardError::ConflictingInterfaceDefines { .. } => compiled(&violation.object),
            // A dependency's compile that stays is held to its standard.
            _ => selected(&violation.object) || compiled(&violation.object),
        })
        .collect();
    BuildGraph {
        actions,
        dialect: graph.dialect,
        default_outputs,
        // A check links nothing.
        target_outputs: std::collections::BTreeMap::new(),
        shared_libraries: std::collections::BTreeMap::new(),
        exports: std::collections::BTreeMap::new(),
        plugins: std::collections::BTreeMap::new(),
        planned_packages: graph.planned_packages,
        build_context_packages: graph.build_context_packages,
        compile_commands: graph.compile_commands,
        standard_violations,
        // Edge-level standard-compat violations describe the
        // resolved dependency graph, not planned compiles, so the
        // check rewrite's compile pruning does not apply to them.
        standard_compat_violations: graph.standard_compat_violations,
        pch_notes: graph.pch_notes,
        fp_contract_off: graph.fp_contract_off,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::CompileCommand;
    use cabin_core::{OptLevel, SourceLanguage};
    use cabin_driver::{
        ArchiveAction, CompileAction, CompileArguments, Dialect, LinkAction, LoweredActionKind,
        lower,
    };
    use std::assert_matches;
    use std::collections::BTreeSet;

    fn compile(language: SourceLanguage, object: &str) -> BuildAction {
        let depfile = format!("{object}.d");
        let standard = match language {
            SourceLanguage::C => cabin_core::LanguageStandard::C(cabin_core::CStandard::C11),
            SourceLanguage::Cxx => {
                cabin_core::LanguageStandard::Cxx(cabin_core::CxxStandard::Cxx17)
            }
        };
        BuildAction::Compile(CompileAction {
            standard,
            gnu_extensions: false,
            source: Utf8PathBuf::from("/src/a.cc"),
            object: Utf8PathBuf::from(object),
            mode: CompileMode::Object,
            depfile: Some(Utf8PathBuf::from(depfile)),
            clang_depfile: false,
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
                fp_contract_off: false,
                pic: false,
                dynamic_runtime: false,
                zc_cplusplus: false,
                provider_flags: vec![],
                extra_flags: vec![],
            },
            modules: None,
            pch: None,
            description: format!("CXX {object}"),
        })
    }

    fn archive(object_input: &str, lib: &str) -> BuildAction {
        BuildAction::Archive(ArchiveAction {
            archiver: Utf8PathBuf::from("/usr/bin/ar"),
            windows_rsp_quoting: false,
            output: Utf8PathBuf::from(lib),
            inputs: vec![Utf8PathBuf::from(object_input)],
            description: format!("AR {lib}"),
        })
    }

    fn link(object_input: &str, exe: &str) -> BuildAction {
        BuildAction::Link(LinkAction {
            linker: Utf8PathBuf::from("/usr/bin/c++"),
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
            description: format!("LINK {exe}"),
        })
    }

    #[test]
    fn rewrites_workspace_compile_to_syntax_only() {
        let object = "/b/dev/packages/app/obj/app/src/a.cc.o";
        let graph = BuildGraph {
            dialect: Dialect::GnuLike,
            actions: vec![compile(SourceLanguage::Cxx, object)],
            default_outputs: vec![Utf8PathBuf::from("/b/dev/packages/app/app")],
            target_outputs: std::collections::BTreeMap::new(),
            shared_libraries: std::collections::BTreeMap::new(),
            exports: std::collections::BTreeMap::new(),
            plugins: std::collections::BTreeMap::new(),
            compile_commands: Vec::<CompileCommand>::new(),
            standard_violations: Vec::new(),
            standard_compat_violations: Vec::new(),
            pch_notes: Vec::new(),
            fp_contract_off: std::collections::BTreeSet::new(),
            planned_packages: BTreeSet::default(),
            build_context_packages: BTreeSet::default(),
        };
        let out = into_check_graph(graph, &[PathBuf::from("/b/dev/packages/app")]);

        assert_eq!(out.actions.len(), 1);
        let stamp = Utf8PathBuf::from(format!("{object}.check"));
        // The transform is semantic: the surviving action is still a
        // compile, now in syntax-only mode with the stamp as its
        // target.  Driver, depfile, and flags are untouched.
        let BuildAction::Compile(c) = &out.actions[0] else {
            panic!("expected a compile action");
        };
        assert_eq!(c.standard.language(), SourceLanguage::Cxx);
        assert_eq!(
            c.mode,
            CompileMode::SyntaxOnly {
                stamp: stamp.clone()
            }
        );
        // depfile retained for incrementality; description retyped.
        assert_eq!(c.depfile, Some(Utf8PathBuf::from(format!("{object}.d"))));
        assert_eq!(c.description, format!("CHECK {object}"));
        // The new default target is the stamp, not the old exe.
        assert_eq!(out.default_outputs, vec![stamp.clone()]);

        // Lowering drops `-c` and `-o <object>`, retargets the retained
        // depfile at the stamp with `-MT`, appends `-fsyntax-only`, and
        // emits the stamp as the sole output.
        let lowered = lower(Dialect::GnuLike, &out.actions[0]).unwrap();
        assert_eq!(lowered.kind, LoweredActionKind::SyntaxCheckCpp);
        assert!(lowered.command.contains(&"-fsyntax-only".to_string()));
        assert!(
            !lowered.command.contains(&"-c".to_string()),
            "argv = {:?}",
            lowered.command
        );
        assert!(
            !lowered.command.contains(&"-o".to_string()),
            "argv = {:?}",
            lowered.command
        );
        assert!(lowered.command.contains(&"-MD".to_string()));
        assert!(lowered.command.contains(&"-MF".to_string()));
        let mt = lowered
            .command
            .iter()
            .position(|t| t == "-MT")
            .expect("-MT present");
        assert_eq!(lowered.command[mt + 1], format!("{object}.check"));
        assert_eq!(lowered.outputs, vec![stamp]);
        assert_eq!(
            lowered.depfile,
            Some(Utf8PathBuf::from(format!("{object}.d")))
        );
    }

    #[test]
    fn rewrites_c_compile_to_c_syntax_check() {
        let object = "/b/dev/packages/app/obj/app/src/a.c.o";
        let graph = BuildGraph {
            dialect: Dialect::GnuLike,
            actions: vec![compile(SourceLanguage::C, object)],
            default_outputs: vec![],
            target_outputs: std::collections::BTreeMap::new(),
            shared_libraries: std::collections::BTreeMap::new(),
            exports: std::collections::BTreeMap::new(),
            plugins: std::collections::BTreeMap::new(),
            compile_commands: Vec::<CompileCommand>::new(),
            standard_violations: Vec::new(),
            standard_compat_violations: Vec::new(),
            pch_notes: Vec::new(),
            fp_contract_off: std::collections::BTreeSet::new(),
            planned_packages: BTreeSet::default(),
            build_context_packages: BTreeSet::default(),
        };
        let out = into_check_graph(graph, &[PathBuf::from("/b/dev/packages/app")]);
        assert_eq!(
            lower(Dialect::GnuLike, &out.actions[0]).unwrap().kind,
            LoweredActionKind::SyntaxCheckC
        );
    }

    #[test]
    fn drops_archive_and_link_actions() {
        let object = "/b/dev/packages/app/obj/app/src/a.cc.o";
        let graph = BuildGraph {
            dialect: Dialect::GnuLike,
            actions: vec![
                compile(SourceLanguage::Cxx, object),
                archive(object, "/b/dev/packages/app/libfoo.a"),
                link(object, "/b/dev/packages/app/app"),
            ],
            default_outputs: vec![],
            target_outputs: std::collections::BTreeMap::new(),
            shared_libraries: std::collections::BTreeMap::new(),
            exports: std::collections::BTreeMap::new(),
            plugins: std::collections::BTreeMap::new(),
            compile_commands: Vec::<CompileCommand>::new(),
            standard_violations: Vec::new(),
            standard_compat_violations: Vec::new(),
            pch_notes: Vec::new(),
            fp_contract_off: std::collections::BTreeSet::new(),
            planned_packages: BTreeSet::default(),
            build_context_packages: BTreeSet::default(),
        };
        let out = into_check_graph(graph, &[PathBuf::from("/b/dev/packages/app")]);
        assert_eq!(out.actions.len(), 1, "only the compile survives");
        assert_matches!(
            &out.actions[0],
            BuildAction::Compile(c) if matches!(c.mode, CompileMode::SyntaxOnly { .. })
        );
    }

    #[test]
    fn preserves_compiler_wrapper_into_check_command() {
        // A ccache-wrapped C++ compile keeps its wrapper through the
        // check transform: the field is untouched, so lowering still
        // prefixes the check command with `ccache`.
        let object = "/b/dev/packages/app/obj/app/src/a.cc.o";
        let BuildAction::Compile(mut c) = compile(SourceLanguage::Cxx, object) else {
            unreachable!("compile builds a compile action");
        };
        c.compiler_wrapper = Some(Utf8PathBuf::from("/usr/local/bin/ccache"));
        let graph = BuildGraph {
            dialect: Dialect::GnuLike,
            actions: vec![BuildAction::Compile(c)],
            default_outputs: vec![],
            target_outputs: std::collections::BTreeMap::new(),
            shared_libraries: std::collections::BTreeMap::new(),
            exports: std::collections::BTreeMap::new(),
            plugins: std::collections::BTreeMap::new(),
            compile_commands: Vec::<CompileCommand>::new(),
            standard_violations: Vec::new(),
            standard_compat_violations: Vec::new(),
            pch_notes: Vec::new(),
            fp_contract_off: std::collections::BTreeSet::new(),
            planned_packages: BTreeSet::default(),
            build_context_packages: BTreeSet::default(),
        };
        let out = into_check_graph(graph, &[PathBuf::from("/b/dev/packages/app")]);
        let lowered = lower(Dialect::GnuLike, &out.actions[0]).unwrap();
        assert_eq!(lowered.command[0], "/usr/local/bin/ccache");
        assert_eq!(lowered.command[1], "/usr/bin/c++");
        assert!(lowered.command.contains(&"-fsyntax-only".to_string()));
    }

    #[test]
    fn drops_dependency_package_compiles() {
        // `app` is selected; `dep` is a dependency package, so its
        // object lives under a different package dir and is not checked.
        let app_obj = "/b/dev/packages/app/obj/app/src/a.cc.o";
        let dep_obj = "/b/dev/packages/dep/obj/dep/src/d.cc.o";
        let graph = BuildGraph {
            dialect: Dialect::GnuLike,
            actions: vec![
                compile(SourceLanguage::Cxx, app_obj),
                compile(SourceLanguage::Cxx, dep_obj),
            ],
            default_outputs: vec![],
            target_outputs: std::collections::BTreeMap::new(),
            shared_libraries: std::collections::BTreeMap::new(),
            exports: std::collections::BTreeMap::new(),
            plugins: std::collections::BTreeMap::new(),
            compile_commands: Vec::<CompileCommand>::new(),
            standard_violations: Vec::new(),
            standard_compat_violations: Vec::new(),
            pch_notes: Vec::new(),
            fp_contract_off: std::collections::BTreeSet::new(),
            planned_packages: BTreeSet::default(),
            build_context_packages: BTreeSet::default(),
        };
        let out = into_check_graph(graph, &[PathBuf::from("/b/dev/packages/app")]);
        assert_eq!(out.actions.len(), 1);
        let app_stamp = Utf8PathBuf::from(format!("{app_obj}.check"));
        let BuildAction::Compile(c) = &out.actions[0] else {
            panic!("expected a compile action");
        };
        assert_eq!(
            c.mode,
            CompileMode::SyntaxOnly {
                stamp: app_stamp.clone()
            }
        );
        assert_eq!(out.default_outputs, vec![app_stamp]);
    }

    /// A check of a source that imports a module reads the compiled
    /// interface only a real compile writes, so those compiles stay,
    /// in a dependency too, with the scans and collations that order
    /// them; the collation no longer names a compile the check drops.
    #[test]
    fn keeps_what_compiles_the_module_interfaces_a_check_reads() {
        use cabin_driver::{CollateAction, CollateUnit, ModuleCompile, ModuleFormat};
        let unit = |object: &str, importable: bool| CollateUnit {
            source: Utf8PathBuf::from("/src/a.cc"),
            scan: Utf8PathBuf::from(format!("{object}.ddi")),
            output: Utf8PathBuf::from(object),
            map: Utf8PathBuf::from(format!("{object}.modmap")),
            interface: importable.then(|| Utf8PathBuf::from(format!("{object}.pcm"))),
        };
        // The compile of `object` and its scan.
        let modular = |object: &str, importable: bool| {
            let BuildAction::Compile(mut compile) = compile(SourceLanguage::Cxx, object) else {
                unreachable!()
            };
            compile.modules = Some(Box::new(ModuleCompile {
                format: ModuleFormat::Clang,
                interface: unit(object, importable).interface,
                map: unit(object, importable).map,
                dyndep: Utf8PathBuf::from("/build/modules.dd"),
            }));
            let mut scan = compile.clone();
            scan.mode = CompileMode::Scan {
                report: unit(object, importable).scan,
                scanner: None,
            };
            [BuildAction::Compile(compile), BuildAction::Compile(scan)]
        };
        let collate = |units: Vec<CollateUnit>| {
            BuildAction::Collate(CollateAction {
                target: "t".to_owned(),
                format: ModuleFormat::Clang,
                standard: "c++20".to_owned(),
                units,
                dependencies: Vec::new(),
                dyndep: Utf8PathBuf::from("/build/modules.dd"),
                table: Utf8PathBuf::from("/build/modules.json"),
                description: "MODULES t".to_owned(),
            })
        };
        let dep = "/build/dev/packages/dep/obj";
        let app = "/build/dev/packages/app/obj";
        let violation = |object: String| crate::graph::StandardViolation {
            object: Utf8PathBuf::from(object),
            error: PlannedStandardError::StandardUnsupportedOnMsvcDialect {
                target: "dep:lib".to_owned(),
                language: "C++",
                standard: "c++23",
            },
        };
        let mut actions = Vec::new();
        actions.extend(modular(&format!("{dep}/m.cppm.o"), true));
        actions.extend(modular(&format!("{dep}/impl.cc.o"), false));
        actions.push(collate(vec![
            unit(&format!("{dep}/m.cppm.o"), true),
            unit(&format!("{dep}/impl.cc.o"), false),
        ]));
        actions.extend(modular(&format!("{app}/n.cppm.o"), true));
        actions.extend(modular(&format!("{app}/main.cc.o"), false));
        actions.push(collate(vec![
            unit(&format!("{app}/n.cppm.o"), true),
            unit(&format!("{app}/main.cc.o"), false),
        ]));
        let checked = into_check_graph(
            BuildGraph {
                actions,
                dialect: Dialect::GnuLike,
                default_outputs: vec![],
                target_outputs: std::collections::BTreeMap::new(),
                shared_libraries: std::collections::BTreeMap::new(),
                exports: std::collections::BTreeMap::new(),
                plugins: std::collections::BTreeMap::new(),
                compile_commands: vec![],
                standard_violations: vec![
                    violation(format!("{dep}/m.cppm.o")),
                    violation(format!("{dep}/impl.cc.o")),
                ],
                standard_compat_violations: Vec::new(),
                pch_notes: Vec::new(),
                fp_contract_off: std::collections::BTreeSet::new(),
                planned_packages: BTreeSet::default(),
                build_context_packages: BTreeSet::default(),
            },
            &[PathBuf::from("/build/dev/packages/app")],
        );
        // A dependency's compile that stays is held to its standard.
        let violations = checked.standard_violations.iter();
        assert_eq!(
            violations.map(|v| v.object.as_str()).collect::<Vec<_>>(),
            [format!("{dep}/m.cppm.o")]
        );

        let outputs: Vec<String> = checked
            .actions
            .iter()
            .map(|action| match action {
                BuildAction::Collate(collate) => {
                    let units = collate.units.iter().map(|unit| unit.output.as_str());
                    format!("collate {}", units.collect::<Vec<_>>().join(" "))
                }
                action => lower(Dialect::GnuLike, action).unwrap().outputs[0].to_string(),
            })
            .collect();
        assert_eq!(
            outputs,
            [
                format!("{dep}/m.cppm.o"),
                format!("{dep}/m.cppm.o.ddi"),
                format!("collate {dep}/m.cppm.o"),
                format!("{app}/n.cppm.o"),
                format!("{app}/n.cppm.o.ddi"),
                format!("{app}/main.cc.o.check"),
                format!("{app}/main.cc.o.ddi"),
                format!("collate {app}/n.cppm.o {app}/main.cc.o.check"),
            ]
        );
        // The selected package's sources, and every compile that
        // writes a compiled interface.
        assert_eq!(
            checked.default_outputs,
            [
                format!("{dep}/m.cppm.o"),
                format!("{app}/n.cppm.o"),
                format!("{app}/main.cc.o.check")
            ]
        );
    }

    #[test]
    fn passes_compile_commands_through_unchanged() {
        let cc = CompileCommand {
            directory: Utf8PathBuf::from("/b"),
            file: Utf8PathBuf::from("/src/a.cc"),
            arguments: vec!["/usr/bin/c++".into(), "-c".into(), "/src/a.cc".into()],
            output: Utf8PathBuf::from("/b/dev/packages/app/obj/app/src/a.cc.o"),
        };
        let graph = BuildGraph {
            dialect: Dialect::GnuLike,
            actions: vec![],
            default_outputs: vec![],
            target_outputs: std::collections::BTreeMap::new(),
            shared_libraries: std::collections::BTreeMap::new(),
            exports: std::collections::BTreeMap::new(),
            plugins: std::collections::BTreeMap::new(),
            compile_commands: vec![cc.clone()],
            standard_violations: Vec::new(),
            standard_compat_violations: Vec::new(),
            pch_notes: Vec::new(),
            fp_contract_off: std::collections::BTreeSet::new(),
            planned_packages: BTreeSet::default(),
            build_context_packages: BTreeSet::default(),
        };
        let out = into_check_graph(graph, &[]);
        assert_eq!(out.compile_commands, vec![cc]);
    }

    #[test]
    fn check_rewrite_prunes_dependency_standard_violations() {
        use crate::graph::StandardViolation;
        let violation = |object: &str| StandardViolation {
            object: Utf8PathBuf::from(object),
            error: PlannedStandardError::StandardUnsupportedOnMsvcDialect {
                target: "dep:lib".to_owned(),
                language: "C++",
                standard: "c++23",
            },
        };
        let graph = BuildGraph {
            actions: vec![compile(
                SourceLanguage::Cxx,
                "/abs/build/dev/packages/app/app/main.o",
            )],
            dialect: Dialect::Msvc,
            default_outputs: Vec::new(),
            target_outputs: std::collections::BTreeMap::new(),
            shared_libraries: std::collections::BTreeMap::new(),
            exports: std::collections::BTreeMap::new(),
            plugins: std::collections::BTreeMap::new(),
            compile_commands: Vec::new(),
            standard_violations: vec![
                violation("/abs/build/dev/packages/dep/lib/dep.o"),
                violation("/abs/build/dev/packages/app/app/exotic.o"),
            ],
            standard_compat_violations: Vec::new(),
            pch_notes: Vec::new(),
            fp_contract_off: std::collections::BTreeSet::new(),
            planned_packages: BTreeSet::default(),
            build_context_packages: BTreeSet::default(),
        };
        let selected = vec![PathBuf::from("/abs/build/dev/packages/app")];
        let checked = into_check_graph(graph, &selected);
        // The dependency package's violation is pruned with its
        // compile; the selected package's own violation survives and
        // still gates the check.
        assert_eq!(checked.standard_violations.len(), 1);
        assert_eq!(
            checked.standard_violations[0].object,
            Utf8PathBuf::from("/abs/build/dev/packages/app/app/exotic.o")
        );
        assert!(crate::validate_planned_standards(&checked).is_err());
    }
}
