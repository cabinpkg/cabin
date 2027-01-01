use std::assert_matches;
#[cfg(unix)]
use std::path::Path;

use camino::Utf8Path;

#[cfg(unix)]
use super::lowering::promote_dir;
use super::sources::check_manifest_sources;
use super::*;
use cabin_core::{
    Dependency, DependencySource, Package, PackageName, ProfileDefinition, ProfileName,
    ProfileSelection, ResolvedProfile, Target as CoreTarget, TargetName, resolve_profile,
};
use cabin_workspace::{PackageGraph, PackageKind, WorkspacePackage};
use camino::Utf8PathBuf;
use std::collections::BTreeMap;

use cabin_driver::{
    LinkAction, LinkOutput, LoweredAction, LoweredActionKind, PchFormat, PchUse,
    SharedLibraryFormat, lower,
};

/// Wrap a single standard as the `{ min, max }` interface
/// requirement shape the interface fields carry.
fn interface_req<S>(min: S) -> cabin_core::InterfaceRequirement<S> {
    cabin_core::InterfaceRequirement::Requirement(cabin_core::StandardRequirement::at_least(min))
}

/// Lower a semantic action to inspect the concrete argv / backend
/// kind the Ninja writer will render.  These tests anchor on the
/// GNU/Clang dialect.
fn lowered(action: &BuildAction) -> LoweredAction {
    lower(Dialect::GnuLike, action).unwrap()
}

/// The lowered (backend) kind of each action, in graph order.
fn lowered_kinds(bg: &BuildGraph) -> Vec<LoweredActionKind> {
    bg.actions.iter().map(|a| lowered(a).kind).collect()
}

/// Borrow every compile action in the graph, in order.
fn compile_actions(bg: &BuildGraph) -> Vec<&CompileAction> {
    bg.actions
        .iter()
        .filter_map(|a| match a {
            BuildAction::Compile(c) => Some(c),
            _ => None,
        })
        .collect()
}

/// The single link action in the graph.
fn link_action(bg: &BuildGraph) -> &LinkAction {
    bg.actions
        .iter()
        .find_map(|a| match a {
            BuildAction::Link(l) => Some(l),
            _ => None,
        })
        .expect("link action present")
}

/// Primary output of an action (object, library, or executable;
/// the stamp in syntax-only mode).
fn primary_output(action: &BuildAction) -> &Utf8Path {
    match action {
        BuildAction::Compile(c) => match &c.mode {
            CompileMode::Object | CompileMode::Precompile(_) | CompileMode::HeaderUnit { .. } => {
                &c.object
            }
            CompileMode::SyntaxOnly { stamp } => stamp,
            CompileMode::Scan { report, .. } => report,
        },
        BuildAction::Assemble(a) => &a.object,
        BuildAction::Archive(a) => &a.output,
        BuildAction::Link(l) => &l.output,
        BuildAction::Collate(c) => &c.dyndep,
    }
}

fn dev_profile() -> ResolvedProfile {
    resolve_profile(
        &ProfileSelection::default_dev(),
        &BTreeMap::<ProfileName, ProfileDefinition>::new(),
    )
    .expect("built-in dev resolves")
}

fn release_profile() -> ResolvedProfile {
    resolve_profile(
        &ProfileSelection::release_alias(),
        &BTreeMap::<ProfileName, ProfileDefinition>::new(),
    )
    .expect("built-in release resolves")
}

fn version() -> semver::Version {
    semver::Version::parse("0.1.0").unwrap()
}

fn pkg_name(name: &str) -> PackageName {
    PackageName::new(name).unwrap()
}

fn target_name(name: &str) -> TargetName {
    TargetName::new(name).unwrap()
}

/// Target-level `c11` / `c++17` declarations for exactly the
/// languages `sources` compile.  Manifest loading requires every
/// compiled language to declare a standard (there is no built-in
/// default), so the fixture helpers mirror that invariant without
/// creating interface relevance for languages a target never
/// compiles.
fn language_for_sources(sources: &[&str]) -> cabin_core::LanguageStandardSettings {
    use cabin_core::{CStandard, CxxStandard, SourceLanguage, StandardDeclaration};
    let mut language = cabin_core::LanguageStandardSettings::default();
    for source in sources {
        match cabin_core::classify_source(Utf8Path::new(source)) {
            Some(SourceLanguage::C) => {
                language.c_standard = Some(StandardDeclaration::Declared(CStandard::C11));
            }
            Some(SourceLanguage::Cxx) => {
                language.cxx_standard = Some(StandardDeclaration::Declared(CxxStandard::Cxx17));
            }
            None => {}
        }
    }
    language
}

fn target(name: &str, kind: TargetKind, sources: &[&str], deps: &[&str]) -> CoreTarget {
    CoreTarget {
        name: target_name(name),
        kind,
        sources: sources.iter().map(Utf8PathBuf::from).collect(),
        include_dirs: Vec::new(),
        defines: Vec::new(),
        deps: deps
            .iter()
            .map(|d| cabin_core::TargetDep::from(*d))
            .collect(),
        required_features: Vec::new(),
        language: language_for_sources(sources),
        links: None,
        interface_defines: Vec::new(),
        conditional_sources: Vec::new(),
        conditional_interface_defines: Vec::new(),
        instruction_sets: BTreeMap::new(),
        fp_contract: None,
        float_store: false,
        strict_aliasing: true,
        wrapv: false,
        objc_arc: false,
        header_units: BTreeMap::new(),
        pch: cabin_core::PrecompiledHeaders::default(),
    }
}

fn target_with_includes(
    name: &str,
    kind: TargetKind,
    sources: &[&str],
    includes: &[&str],
    deps: &[&str],
) -> CoreTarget {
    CoreTarget {
        name: target_name(name),
        kind,
        sources: sources.iter().map(Utf8PathBuf::from).collect(),
        include_dirs: includes.iter().map(Utf8PathBuf::from).collect(),
        defines: Vec::new(),
        deps: deps
            .iter()
            .map(|d| cabin_core::TargetDep::from(*d))
            .collect(),
        required_features: Vec::new(),
        language: language_for_sources(sources),
        links: None,
        interface_defines: Vec::new(),
        conditional_sources: Vec::new(),
        conditional_interface_defines: Vec::new(),
        instruction_sets: BTreeMap::new(),
        fp_contract: None,
        float_store: false,
        strict_aliasing: true,
        wrapv: false,
        objc_arc: false,
        header_units: BTreeMap::new(),
        pch: cabin_core::PrecompiledHeaders::default(),
    }
}

fn dep(name: &str, path: &str) -> Dependency {
    Dependency {
        name: pkg_name(name),
        source: DependencySource::Path(Utf8PathBuf::from(path)),
        kind: cabin_core::DependencyKind::Normal,
        optional: false,
        features: Vec::new(),
        default_features: true,
        condition: None,
        ignore_interface_standard: false,
        targets: std::collections::BTreeSet::new(),
    }
}

fn toolchain() -> ResolvedToolchain {
    use cabin_core::{ResolvedTool, ToolKind, ToolSource, ToolSpec};
    ResolvedToolchain {
        cxx: Some(ResolvedTool {
            kind: ToolKind::CxxCompiler,
            path: Utf8PathBuf::from("/usr/bin/g++"),
            spec: ToolSpec::Name("g++".into()),
            source: ToolSource::Default,
        }),
        ar: ResolvedTool {
            kind: ToolKind::Archiver,
            path: Utf8PathBuf::from("/usr/bin/ar"),
            spec: ToolSpec::Name("ar".into()),
            source: ToolSource::Default,
        },
        cc: None,
    }
}

/// Toolchain with both compilers resolved.  Used by tests that
/// exercise the C compile path or the link-driver pick.
pub(super) fn toolchain_with_cc() -> ResolvedToolchain {
    use cabin_core::{ResolvedTool, ToolKind, ToolSource, ToolSpec};
    let mut tc = toolchain();
    tc.cc = Some(ResolvedTool {
        kind: ToolKind::CCompiler,
        path: Utf8PathBuf::from("/usr/bin/cc"),
        spec: ToolSpec::Name("cc".into()),
        source: ToolSource::Default,
    });
    tc
}

/// A [`PlanRequest`] carrying the constant defaults nearly every
/// planner test uses: empty build flags, no language standards, no
/// flag conflicts, the dev profile, the default selection, and the
/// GNU dialect building for Linux, whatever the host.  Tests override
/// only the fields they exercise.
fn plan_request<'a>(
    graph: &'a PackageGraph,
    tc: &'a ResolvedToolchain,
    build_dir: &str,
) -> PlanRequest<'a> {
    use std::sync::LazyLock;
    static EMPTY_BUILD_FLAGS: LazyLock<HashMap<usize, ResolvedProfileFlags>> =
        LazyLock::new(HashMap::new);
    static NO_LANGUAGE_STANDARDS: LazyLock<HashMap<usize, cabin_core::ResolvedLanguageStandards>> =
        LazyLock::new(HashMap::new);
    static NO_FLAG_CONFLICTS: LazyLock<HashMap<usize, Vec<cabin_core::StandardFlagConflict>>> =
        LazyLock::new(HashMap::new);
    static NO_SCRIPT_OUTPUTS: LazyLock<HashMap<(usize, String), crate::BuildScriptOutput>> =
        LazyLock::new(HashMap::new);
    PlanRequest {
        graph,
        toolchain: tc,
        cxx_identity: None,
        probes: Probes {
            include_dirs: |_, _| Vec::new(),
            std_module: |_, _, _| panic!("the project did not request std"),
            std_runtime: |_, _, _| panic!("the project did not link std"),
        },
        build_flags: &EMPTY_BUILD_FLAGS,
        language_standards: &NO_LANGUAGE_STANDARDS,
        standard_flag_conflicts: &NO_FLAG_CONFLICTS,
        build_scripts: &[],
        build_script_outputs: &NO_SCRIPT_OUTPUTS,
        build_dir: PathBuf::from(build_dir),
        platform: cabin_core::TargetPlatform::from_triple("x86_64-unknown-linux-gnu").unwrap(),
        clang_target: None,
        sysroot: None,
        build_context: false,
        profile: dev_profile(),
        selected: None,
        selected_packages: None,
        compiler_wrapper: None,
        dialect: Dialect::GnuLike,
        archiver_windows_rsp_quoting: false,
        zc_cplusplus: false,
        msvc_external_includes: true,
        clang_cl: Vec::new(),
        gcc: Vec::new(),
        modules: Err("the test names none".to_owned()),
        pch: None,
        enabled_features: None,
        enabled_optional_deps: None,
        standard_compat: false,
        export: false,
    }
}

fn make_pkg(
    _name: &str,
    manifest_dir: &str,
    package: Package,
    deps: Vec<usize>,
) -> WorkspacePackage {
    let manifest_dir = PathBuf::from(manifest_dir);
    let manifest_path = manifest_dir.join("cabin.toml");
    WorkspacePackage {
        package,
        manifest_path,
        manifest_dir,
        inherits_from: None,
        deps: deps
            .into_iter()
            .map(|index| cabin_workspace::DependencyEdge {
                index,
                kind: cabin_core::DependencyKind::Normal,
                condition: None,
                ignore_interface_standard: false,
                targets: std::collections::BTreeSet::new(),
            })
            .collect(),
        kind: PackageKind::Local,
    }
}

fn graph_with(
    packages: Vec<WorkspacePackage>,
    primaries: Vec<usize>,
    root: Option<usize>,
) -> PackageGraph {
    let root_dir = packages
        .first()
        .map_or_else(|| PathBuf::from("/abs"), |p| p.manifest_dir.clone());
    let root_manifest = root_dir.join("cabin.toml");
    PackageGraph {
        root_manifest_path: root_manifest,
        root_dir,
        is_workspace_root: false,
        root_package: root,
        root_settings: Default::default(),
        primary_packages: primaries,
        default_members: Vec::new(),
        excluded_members: Vec::new(),
        packages,
    }
}

fn single_package_graph(package: Package, manifest_dir: &str) -> PackageGraph {
    let name = package.name.as_str().to_owned();
    let pkg = make_pkg(&name, manifest_dir, package, vec![]);
    graph_with(vec![pkg], vec![0], Some(0))
}

#[test]
fn plans_single_executable() {
    let package = Package::new(
        pkg_name("hello"),
        version(),
        vec![target(
            "hello",
            TargetKind::Executable,
            &["src/main.cc"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain();
    let bg = plan(&plan_request(&graph, &tc, "/abs/proj/build")).unwrap();
    assert_eq!(bg.actions.len(), 2);
    assert_eq!(
        lowered_kinds(&bg),
        vec![
            LoweredActionKind::CompileCpp,
            LoweredActionKind::LinkExecutable
        ]
    );
    assert_eq!(
        bg.default_outputs,
        vec![Utf8PathBuf::from(
            "/abs/proj/build/dev/packages/hello/hello"
        )]
    );
    let cc = &bg.compile_commands[0];
    assert_eq!(
        cc.output,
        Utf8PathBuf::from("/abs/proj/build/dev/packages/hello/obj/hello/src/main.cc.o")
    );
    // Ninja runs every compile from the profile directory, where a
    // relative include directory from `CFLAGS` resolves.
    assert_eq!(cc.directory, Utf8PathBuf::from("/abs/proj/build/dev"));
    assert!(cc.arguments.iter().any(|a| a == "-std=c++17"));
}

/// An inactive C++ source must not select the C++ linker. An inactive C
/// source must not require a C compiler on a C++-only plan.
#[test]
fn conditional_sources_compile_only_on_a_matching_platform() {
    let both = toolchain_with_cc();
    let c_only = c_only_toolchain();
    let cpp_only = toolchain();
    let cc = &both.cc.as_ref().unwrap().path;
    let cxx = &both.cxx.as_ref().unwrap().path;
    let linux = "x86_64-unknown-linux-gnu";
    let windows = "x86_64-pc-windows-gnu";
    let posix_c = "src/posix.c";
    let posix_cpp = "src/posix.cc";
    let win = "src/win32.cc";
    for (tc, platform, main, unix, compiled, linker) in [
        (&both, linux, "src/main.c", posix_c, posix_c, cc),
        (&c_only, linux, "src/main.c", posix_c, posix_c, cc),
        (&both, windows, "src/main.c", posix_c, win, cxx),
        (&both, linux, "src/main.cc", posix_c, posix_c, cxx),
        (&cpp_only, windows, "src/main.cc", posix_c, win, cxx),
        (&cpp_only, linux, "src/main.cc", posix_cpp, posix_cpp, cxx),
        (&cpp_only, windows, "src/main.cc", posix_cpp, win, cxx),
    ] {
        let mut hello = target("hello", TargetKind::Executable, &[main], &[]);
        hello.language = language_for_sources(&[main, unix, win]);
        for (condition, source) in [
            (r#"cfg(family = "unix")"#, unix),
            (r#"cfg(family = "windows")"#, win),
        ] {
            hello
                .conditional_sources
                .push(cabin_core::ConditionalSources {
                    condition: cabin_core::Condition::parse_cfg(condition).unwrap(),
                    sources: vec![Utf8PathBuf::from(source)],
                });
        }
        let package = Package::new(pkg_name("hello"), version(), vec![hello], Vec::new()).unwrap();
        let graph = single_package_graph(package, "/abs/proj");
        let mut request = plan_request(&graph, tc, "/abs/proj/build");
        request.platform = cabin_core::TargetPlatform::from_triple(platform).unwrap();
        let bg = plan(&request).unwrap();
        crate::validate_planned_standards(&bg).unwrap();
        assert_eq!(bg.actions.len(), 3);
        let actions = compile_actions(&bg);
        assert_eq!(actions.len(), 2);
        assert_eq!(bg.compile_commands.len(), 2);
        let mut inputs = Vec::new();
        for (i, file) in [main, compiled].into_iter().enumerate() {
            let (compiler, flag) = if Utf8Path::new(file).extension() == Some("c") {
                (cc, "-std=c11")
            } else {
                (cxx, "-std=c++17")
            };
            let source = Utf8Path::new("/abs/proj").join(file);
            let action = actions[i];
            assert_eq!(action.source, source);
            assert_eq!(&action.compiler, compiler);
            let command = &bg.compile_commands[i];
            assert_eq!(command.file, source);
            assert_eq!(command.output, action.object);
            assert_eq!(command.arguments[0], compiler.as_str());
            let standards: Vec<_> = command
                .arguments
                .iter()
                .filter(|arg| arg.starts_with("-std="))
                .map(String::as_str)
                .collect();
            assert_eq!(standards, [flag]);
            inputs.push(action.object.clone());
        }
        assert_ne!(inputs[0], inputs[1]);
        let link = link_action(&bg);
        assert_eq!(&link.linker, linker);
        assert_eq!(link.inputs, inputs);
    }
}

/// An assembly source becomes an `Assemble` action on the assembler
/// its syntax needs - the C++ driver for `.S`, the `ml64.exe` beside
/// `cl.exe` for `.asm` - carries the target's defines, and joins the
/// archive beside the C++ objects.
#[test]
fn assembly_sources_assemble_into_the_target_archive() {
    for (source, dialect, cxx, assembler) in [
        (
            "src/jump.S",
            Dialect::GnuLike,
            "/usr/bin/g++",
            "/usr/bin/g++",
        ),
        (
            "src/jump.asm",
            Dialect::Msvc,
            "/vs/bin/cl.exe",
            "/vs/bin/ml64.exe",
        ),
    ] {
        let mut lib = target("ctx", TargetKind::Library, &["src/ctx.cc", source], &[]);
        lib.defines = vec!["CTX_EXPORT=".to_owned()];
        let package = Package::new(pkg_name("ctx"), version(), vec![lib], Vec::new()).unwrap();
        let graph = single_package_graph(package, "/abs/proj");
        let mut tc = toolchain_with_cc();
        tc.cxx.as_mut().unwrap().path = Utf8PathBuf::from(cxx);
        let mut request = plan_request(&graph, &tc, "/abs/proj/build");
        request.dialect = dialect;
        let bg = plan(&request).unwrap();
        let assemble = bg
            .actions
            .iter()
            .find_map(|a| match a {
                BuildAction::Assemble(a) => Some(a),
                _ => None,
            })
            .expect("assemble action present");
        assert_eq!(assemble.assembler, assembler, "{source}");
        assert_eq!(assemble.source, Utf8Path::new("/abs/proj").join(source));
        assert_eq!(assemble.defines, ["CTX_EXPORT="]);
        let archive = bg
            .actions
            .iter()
            .find_map(|a| match a {
                BuildAction::Archive(a) => Some(a),
                _ => None,
            })
            .expect("archive action present");
        assert_eq!(archive.inputs.len(), 2, "{source}");
        assert!(archive.inputs.contains(&assemble.object), "{source}");
        // `compile_commands.json` lists only the C++ translation unit.
        assert_eq!(bg.compile_commands.len(), 1, "{source}");
    }
}

/// A `--target` build hands Clang its triple, and the sysroot, on
/// every compile, assemble, and link the planner emits.
#[test]
fn clang_target_and_sysroot_reach_every_compile_assemble_and_link() {
    let exe = target(
        "app",
        TargetKind::Executable,
        &["src/main.cc", "src/util.c", "src/jump.S"],
        &[],
    );
    let package = Package::new(pkg_name("app"), version(), vec![exe], Vec::new()).unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain_with_cc();
    let mut request = plan_request(&graph, &tc, "/abs/proj/build");
    request.clang_target = Some("aarch64-unknown-linux-gnu".to_owned());
    let sysroot = cabin_core::Sysroot {
        path: Utf8PathBuf::from("/usr/aarch64-linux-gnu"),
        apple: false,
    };
    request.sysroot = Some(sysroot.clone());
    let bg = plan(&request).unwrap();
    let targets: Vec<(Option<&str>, Option<&cabin_core::Sysroot>)> = bg
        .actions
        .iter()
        .filter_map(|action| match action {
            BuildAction::Compile(a) => Some((a.target.as_deref(), a.sysroot.as_ref())),
            BuildAction::Assemble(a) => Some((a.target.as_deref(), a.sysroot.as_ref())),
            BuildAction::Link(a) => Some((a.target.as_deref(), a.sysroot.as_ref())),
            BuildAction::Archive(_) | BuildAction::Collate(_) => None,
        })
        .collect();
    assert_eq!(
        targets,
        [(Some("aarch64-unknown-linux-gnu"), Some(&sysroot)); 4]
    );
}

/// An executable built only from assembly links with the validated
/// C++ driver, never the possibly-unchecked default C compiler.
#[test]
fn assembly_only_executable_links_with_the_cxx_driver() {
    let exe = target("ctx", TargetKind::Executable, &["src/main.S"], &[]);
    let package = Package::new(pkg_name("ctx"), version(), vec![exe], Vec::new()).unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain_with_cc();
    let bg = plan(&plan_request(&graph, &tc, "/abs/proj/build")).unwrap();
    let link = bg
        .actions
        .iter()
        .find_map(|a| match a {
            BuildAction::Link(l) => Some(l),
            _ => None,
        })
        .expect("link action present");
    assert_eq!(link.linker, tc.cxx.as_ref().unwrap().path);
}

#[test]
fn objective_c_takes_the_c_driver_and_standard_but_no_c_precompiled_header() {
    let mut exe = target(
        "app",
        TargetKind::Executable,
        &["src/main.c", "src/view.m"],
        &[],
    );
    exe.pch.c = Some(Utf8PathBuf::from("src/prefix.h"));
    let package = Package::new(pkg_name("app"), version(), vec![exe], Vec::new()).unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = c_only_toolchain();
    let bg = plan(&plan_request_with_pch(&graph, &tc)).unwrap();
    let objc = compile_for(&bg, "/view.m");
    assert_eq!(objc.compiler, tc.cc.as_ref().unwrap().path);
    assert_eq!(
        objc.standard,
        LanguageStandard::C(cabin_core::CStandard::C11)
    );
    assert_eq!(link_action(&bg).linker, objc.compiler);
    assert!(pch_artifact(compile_for(&bg, "/main.c")).is_some());
    assert!(objc.pch.is_none());
    assert_eq!(bg.pch_notes.len(), 1);
    assert_eq!(bg.pch_notes[0].source.as_ref(), Some(&objc.source));
    assert!(bg.pch_notes[0].reason.contains("Objective-C"));
}

/// No compiler imports a C++ module into Objective-C++, so a target's
/// modules leave such a source alone.
#[test]
fn objective_cxx_takes_the_cxx_driver_and_standard_but_no_module_or_precompiled_header() {
    let mut exe = target(
        "app",
        TargetKind::Executable,
        &["src/greet.cppm", "src/main.cc", "src/view.mm"],
        &[],
    );
    exe.language.cxx_standard = Some(StandardDeclaration::Declared(CxxStandard::Cxx20));
    exe.pch.cxx = Some(Utf8PathBuf::from("src/prefix.h"));
    let package = Package::new(pkg_name("app"), version(), vec![exe], Vec::new()).unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain();
    let mut req = plan_request_with_pch(&graph, &tc);
    req.modules = Ok(cabin_driver::ModuleSupport {
        format: cabin_driver::ModuleFormat::Clang,
        scanner: Some(Utf8PathBuf::from("/usr/bin/clang-scan-deps")),
        scan_compiler: None,
    });
    let bg = plan(&req).unwrap();
    let main = compile_for(&bg, "/main.cc");
    assert!(main.modules.is_some());
    assert!(pch_artifact(main).is_some());
    let objcxx = compile_for(&bg, "/view.mm");
    assert_eq!(objcxx.compiler, tc.cxx.as_ref().unwrap().path);
    assert_eq!(objcxx.standard, LanguageStandard::Cxx(CxxStandard::Cxx20));
    assert!(objcxx.modules.is_none());
    assert!(objcxx.pch.is_none());
    let note = bg
        .pch_notes
        .iter()
        .find(|note| note.source.as_ref() == Some(&objcxx.source))
        .unwrap();
    assert!(note.reason.contains("Objective-C++"));
}

#[test]
fn objc_arc_reaches_only_its_targets_objective_c_sources() {
    let sources = ["src/main.c", "src/view.m", "src/view_cxx.mm"];
    let mut arc = target("arc", TargetKind::Library, &sources, &[]);
    arc.objc_arc = true;
    let manual = target("manual", TargetKind::Library, &sources, &[]);
    let package = Package::new(pkg_name("app"), version(), vec![arc, manual], Vec::new()).unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain_with_cc();
    let bg = plan(&plan_request(&graph, &tc, "/abs/proj/build")).unwrap();
    let mut counted: Vec<_> = compile_actions(&bg)
        .iter()
        .filter(|compile| compile.arguments.objc_arc)
        .map(|compile| {
            let in_arc = compile
                .object
                .components()
                .any(|part| part.as_str() == "arc");
            (in_arc, compile.source.file_name().unwrap())
        })
        .collect();
    counted.sort_unstable();
    assert_eq!(counted, [(true, "view.m"), (true, "view_cxx.mm")]);
}

#[test]
fn wrapv_reaches_its_targets_c_sources_and_refuses_cxx() {
    let plan_sources = |sources: &[&str]| {
        let mut pq = target("pq", TargetKind::Library, sources, &[]);
        pq.wrapv = true;
        let app = target("app", TargetKind::Executable, &["src/main.cc"], &["pq"]);
        let package = Package::new(pkg_name("app"), version(), vec![pq, app], Vec::new()).unwrap();
        let graph = single_package_graph(package, "/abs/proj");
        plan(&plan_request(
            &graph,
            &toolchain_with_cc(),
            "/abs/proj/build",
        ))
    };
    let bg = plan_sources(&["src/misc.c", "src/view.m"]).unwrap();
    for compile in compile_actions(&bg) {
        assert_eq!(
            compile.arguments.wrapv,
            compile.source.extension() != Some("cc"),
            "{}",
            compile.source
        );
    }
    for source in ["src/misc.cc", "src/view.mm", "src/misc.cppm"] {
        let err = plan_sources(&["src/misc.c", source]).unwrap_err();
        assert!(
            matches!(&err, BuildError::WrapvOnCxx { path, .. } if path == source),
            "{err}"
        );
    }
}

#[test]
fn msvc_rejects_objective_c_only_when_the_compile_survives() {
    // The first standard of each language would normally produce a command.
    // For the second the driver error must also take precedence over the
    // missing standard flag.
    for (source, standard) in [
        ("src/view.m", LanguageStandard::C(CStandard::C11)),
        ("src/view.m", LanguageStandard::C(CStandard::C99)),
        ("src/view.mm", LanguageStandard::Cxx(CxxStandard::Cxx17)),
        ("src/view.mm", LanguageStandard::Cxx(CxxStandard::Cxx11)),
    ] {
        let mut lib = target("lib", TargetKind::Library, &[source], &[]);
        match standard {
            LanguageStandard::C(c) => {
                lib.language.c_standard = Some(StandardDeclaration::Declared(c));
            }
            LanguageStandard::Cxx(cxx) => {
                lib.language.cxx_standard = Some(StandardDeclaration::Declared(cxx));
            }
        }
        let exe = target("app", TargetKind::Executable, &["src/main.c"], &["lib"]);
        let graph = app_dep_graph(
            Package::new(
                pkg_name("app"),
                version(),
                vec![exe],
                vec![dep("lib", "../lib")],
            )
            .unwrap(),
            Package::new(pkg_name("lib"), version(), vec![lib], vec![]).unwrap(),
            "lib",
        );
        let bg = plan_with_standards(&graph, Dialect::Msvc).unwrap();
        assert_eq!(bg.compile_commands.len(), 1);
        assert!(bg.compile_commands[0].file.ends_with("main.c"));
        let selected =
            crate::into_check_graph(bg.clone(), &[PathBuf::from("/abs/build/dev/packages/lib")]);
        for plan in [&bg, &selected] {
            assert_matches!(
                crate::validate_planned_standards(plan),
                Err(BuildError::PlannedStandard(PlannedStandardError::ObjectiveCUnsupported { path, .. }))
                    if path.ends_with(source)
            );
        }
        let app = crate::into_check_graph(bg, &[PathBuf::from("/abs/build/dev/packages/app")]);
        crate::validate_planned_standards(&app).unwrap();
    }
}

/// A syntax the active toolchain cannot assemble fails planning
/// rather than handing the file to the wrong tool - including MASM
/// under `clang-cl`, which has no `ml64.exe` beside it.
#[test]
fn assembly_syntax_must_match_the_toolchain_dialect() {
    for (source, dialect, cxx) in [
        ("src/jump.S", Dialect::Msvc, "/vs/bin/cl.exe"),
        ("src/jump.asm", Dialect::GnuLike, "/usr/bin/g++"),
        ("src/jump.asm", Dialect::Msvc, "/llvm/bin/clang-cl.exe"),
    ] {
        let lib = target("ctx", TargetKind::Library, &["src/ctx.c", source], &[]);
        let package = Package::new(pkg_name("ctx"), version(), vec![lib], Vec::new()).unwrap();
        let graph = single_package_graph(package, "/abs/proj");
        let mut tc = toolchain_with_cc();
        tc.cxx.as_mut().unwrap().path = Utf8PathBuf::from(cxx);
        let mut request = plan_request(&graph, &tc, "/abs/proj/build");
        request.dialect = dialect;
        let bg = plan(&request).unwrap();
        let err = crate::validate_planned_standards(&bg).unwrap_err();
        assert_matches!(
            err,
            BuildError::PlannedStandard(PlannedStandardError::AssemblyNeedsToolchain { .. }),
            "{source}: {err}"
        );
        // `cabin check` assembles nothing, so the source does not gate
        // checking the package that lists it.
        let checked =
            crate::into_check_graph(bg, &[PathBuf::from("/abs/proj/build/dev/packages/ctx")]);
        crate::validate_planned_standards(&checked).unwrap();
    }
}

#[test]
fn default_selection_without_buildable_targets_errors() {
    // A package whose only target is a `test` (excluded from the
    // default build enumeration) yields no buildable default
    // selection, so `plan` reports `EmptySelectedPackages`.
    let package = Package::new(
        pkg_name("only_tests"),
        version(),
        vec![target("only_tests", TargetKind::Test, &["tests/t.cc"], &[])],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain();
    let req = plan_request(&graph, &tc, "/abs/proj/build");
    assert_matches!(plan(&req), Err(BuildError::EmptySelectedPackages));
}

fn ccache() -> ResolvedCompilerWrapper {
    ResolvedCompilerWrapper {
        kind: cabin_core::CompilerWrapperKind::from_spec(&cabin_core::ToolSpec::parse("ccache")),
        path: Utf8PathBuf::from("/usr/local/bin/ccache"),
        spec: "ccache".into(),
        source: cabin_core::CompilerWrapperSource::Cli,
        identity: None,
    }
}

#[test]
fn compiler_wrapper_prefixes_only_the_ninja_command() {
    let package = Package::new(
        pkg_name("hello"),
        version(),
        vec![target(
            "hello",
            TargetKind::Executable,
            &["src/main.cc"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain();
    let wrapper = ccache();
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.compiler_wrapper = Some(&wrapper);
    let bg = plan(&req).unwrap();
    let compile = lowered(
        bg.actions
            .iter()
            .find(|a| matches!(a, BuildAction::Compile(_)))
            .expect("compile action present"),
    );
    assert_eq!(compile.command[0], "/usr/local/bin/ccache");
    assert_eq!(compile.command[1], "/usr/bin/g++");
    let cc = &bg.compile_commands[0];
    // compile_commands.json must keep the underlying compiler
    // first so clangd / IDE tooling continues to recognize the
    // command shape.
    assert_eq!(cc.arguments[0], "/usr/bin/g++");
    // Link / archive paths are never wrapped.
    let link = lowered(
        bg.actions
            .iter()
            .find(|a| matches!(a, BuildAction::Link(_)))
            .expect("link action present"),
    );
    assert_eq!(link.command[0], "/usr/bin/g++");
    assert!(
        !link.command.iter().any(|a| a == "/usr/local/bin/ccache"),
        "wrapper must not appear in link command"
    );
}

#[test]
fn compiler_wrapper_prefixes_c_compile_commands() {
    let package = Package::new(
        pkg_name("hello"),
        version(),
        vec![target(
            "hello",
            TargetKind::Executable,
            &["src/main.c"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain_with_cc();
    let wrapper = ccache();
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.compiler_wrapper = Some(&wrapper);
    let bg = plan(&req).unwrap();
    let compile = lowered(
        bg.actions
            .iter()
            .find(|a| matches!(a, BuildAction::Compile(c) if c.standard.language() == SourceLanguage::C))
            .expect("C compile action present"),
    );
    assert_eq!(compile.command[0], "/usr/local/bin/ccache");
    assert_eq!(compile.command[1], "/usr/bin/cc");
}

#[test]
fn import_std_scans_only_cxx_and_separates_the_two_build_contexts() {
    use cabin_core::{Checksum, CxxStandard, StandardDeclaration};
    use cabin_driver::{ModuleFormat, ModuleSupport, std_module::StdModule};

    let sources = ["helper.c", "view.mm", "main.cc"];
    let mut app = target("app", TargetKind::Executable, &sources, &[]);
    app.language.cxx_standard = Some(StandardDeclaration::Declared(CxxStandard::Cxx23));
    let package = Package::new(pkg_name("app"), version(), vec![app], vec![]).unwrap();
    let mut graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain_with_cc();
    let plain = plan(&plan_request(&graph, &tc, "/abs/proj/build")).unwrap();
    assert!(compile_actions(&plain).iter().all(|c| c.modules.is_none()));

    graph.packages[0].package.targets[0].language.import_std = true;
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.modules = Err("no scanner".to_owned());
    let missing = plan(&req).unwrap_err().to_string();
    assert!(missing.contains("libc++") && missing.contains("clang-scan-deps"));
    req.modules = Ok(ModuleSupport {
        format: ModuleFormat::Clang,
        scanner: Some("/llvm/bin/clang-scan-deps".into()),
        scan_compiler: None,
    });
    req.clang_target = Some(req.platform.target.clone());
    req.probes.std_runtime = |_, _, _| true;
    req.probes.std_module = |format, compile, directory| {
        assert_eq!(directory, "/abs/proj/build/dev");
        assert_eq!(format, ModuleFormat::Clang);
        assert!(compile.source.ends_with("main.cc"));
        assert_eq!(compile.target.as_deref(), Some("x86_64-unknown-linux-gnu"));
        Ok(StdModule {
            identity: Checksum::of_bytes(b"toolchain"),
            source: "/llvm/std.cppm".into(),
            compat_source: "/llvm/std.compat.cppm".into(),
            system_include_dirs: vec!["/llvm".into()],
        })
    };
    let provider = |bg: BuildGraph| {
        let compiles = compile_actions(&bg);
        let object = |file: &str| {
            compiles
                .iter()
                .find(|c| c.source.ends_with(file) && matches!(c.mode, CompileMode::Object))
                .unwrap()
        };
        let user = object("main.cc");
        assert!(object("helper.c").modules.is_none());
        assert!(object("view.mm").modules.is_none());
        assert!(user.modules.is_some());
        assert!(user.arguments.system_include_dirs.is_empty());
        let std = object("std.cppm");
        assert!(
            std.arguments
                .extra_flags
                .windows(2)
                .any(|pair| pair == ["-isystem", "/llvm"])
        );
        assert_eq!(std.target, user.target);
        assert_eq!(std.standard, user.standard);
        let link = link_action(&bg);
        assert!(link.inputs.contains(&std.object));
        assert!(link.inputs.contains(&object("std.compat.cppm").object));
        assert!(link.arguments.iter().any(|arg| arg == "-stdlib=libc++"));
        std.object.clone()
    };
    let target = provider(plan(&req).unwrap());
    // Objective-C++ cannot import `std`, but links with it.
    let mut mixed = graph.clone();
    mixed.packages[0].package.targets[0].instruction_sets =
        [("view.mm".into(), vec![cabin_core::InstructionSet::Avx2])]
            .into_iter()
            .collect();
    let mut other = plan_request(&mixed, &tc, "/abs/proj/build");
    other.modules = req.modules.clone();
    other.probes.std_module = req.probes.std_module;
    other.clang_target = req.clang_target.clone();
    other.probes.std_runtime = |_, command, _| !command.iter().any(|word| word == "-mavx2");
    assert!(crate::validate_planned_standards(&plan(&other).unwrap()).is_err());
    req.build_context = true;
    assert_ne!(target, provider(plan(&req).unwrap()));

    let mut same = graph.clone();
    let mut other = same.packages[0].package.targets[0].clone();
    other.name = target_name("other");
    same.packages[0].package.targets.push(other);
    req.graph = &same;
    let shared = plan(&req).unwrap();
    let writers = compile_actions(&shared);
    let mut pair = writers.iter().filter(|c| c.source.ends_with("std.cppm"));
    let (scan, object) = (pair.next().unwrap(), pair.next().unwrap());
    assert!(pair.next().is_none());
    let CompileMode::Scan { report, .. } = &scan.mode else {
        panic!("missing provider scan")
    };
    let modules = object.modules.as_ref().unwrap();
    let mut tables = shared.actions.iter().filter_map(|action| match action {
        BuildAction::Collate(c) if c.target == "std" => Some(c),
        _ => None,
    });
    let table = tables.next().unwrap();
    assert!(tables.next().is_none());
    assert_eq!(table.dyndep, modules.dyndep);
    let sources: Vec<_> = table.units.iter().map(|unit| &unit.source).collect();
    assert_eq!(sources, ["/llvm/std.cppm", "/llvm/std.compat.cppm"]);
    assert_eq!(&table.units[0].scan, report);
    assert_eq!(table.units[0].map, modules.map);
    assert_eq!(table.units[0].output, object.object);
}

/// Private settings of one target must not give a link two providers.
#[test]
fn import_std_ignores_settings_that_a_module_need_not_share() {
    let mut graph = module_graph(cabin_core::CxxStandard::Cxx23);
    let targets = &mut graph.packages[0].package.targets;
    targets[0].kind = TargetKind::SharedLibrary;
    targets[0].include_dirs = vec!["include".into()];
    targets[0].defines = vec!["GREET=1".to_owned(), "_LIBCPP_X=1".to_owned()];
    targets[1].defines = vec!["_LIBCPP_X=1".to_owned()];
    targets[1].instruction_sets = [("src/main.cc".into(), vec![cabin_core::InstructionSet::Avx2])]
        .into_iter()
        .collect();
    targets[1].fp_contract = Some(cabin_core::FpContract::Off);
    targets[2].language = targets[1].language;
    targets[2].defines = vec!["ALONE=1".to_owned()];
    for target in targets {
        target.language.import_std = true;
    }
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.modules = Ok(cabin_driver::ModuleSupport {
        format: cabin_driver::ModuleFormat::Clang,
        scanner: Some("/llvm/bin/clang-scan-deps".into()),
        scan_compiler: None,
    });
    req.probes.std_module = |_, compile, _| {
        let command = cabin_driver::lower::probe_argv(Dialect::GnuLike, compile)
            .unwrap()
            .join(" ");
        Ok(cabin_driver::std_module::StdModule {
            identity: cabin_core::Checksum::of_bytes(command.as_bytes()),
            source: "/llvm/std.cppm".into(),
            compat_source: "/llvm/std.compat.cppm".into(),
            system_include_dirs: vec![],
        })
    };
    // The runtime check sees each source's own command: a header that its
    // flags name can depend on its private settings.
    req.probes.std_runtime = |_, command, _| {
        let own = ["-DGREET=1", "-mavx2", "-DALONE=1"];
        command.iter().any(|word| own.contains(&word.as_str()))
    };
    let bg = plan(&req).unwrap();
    crate::validate_planned_standards(&bg).unwrap();
    let compiles = compile_actions(&bg);
    let objects = |file: &str| -> Vec<_> {
        compiles
            .iter()
            .filter(|c| c.source.ends_with(file) && matches!(c.mode, CompileMode::Object))
            .map(|c| &c.arguments)
            .collect()
    };
    // The linked pair shares one. The program without the macro needs its own.
    let providers = objects("std.cppm");
    assert_eq!(providers.len(), 2);
    assert!(
        providers
            .iter()
            .all(|std| std.pic && std.include_dirs.is_empty())
    );
    assert!(
        providers
            .iter()
            .all(|std| std.instruction_sets.is_empty() && std.fp_contract.is_none())
    );
    let mut defines: Vec<_> = providers.iter().map(|std| std.defines.join(" ")).collect();
    defines.sort();
    assert_eq!(defines, ["", "_LIBCPP_X=1"]);
    // The importers keep what is theirs.
    let greet = objects("greet.cppm")[0];
    assert!(greet.pic && greet.defines.len() == 2 && greet.include_dirs.len() == 1);
    let main = objects("main.cc")[0];
    assert!(!main.pic && !main.instruction_sets.is_empty() && main.fp_contract.is_some());
}

/// `multi` with a library that declares a module, a program that
/// depends on it, and a program that does not, the first two as
/// `standard`.
fn module_graph(standard: cabin_core::CxxStandard) -> PackageGraph {
    let with_standard = |mut target: CoreTarget| {
        let declared = cabin_core::StandardDeclaration::Declared(standard);
        target.language.cxx_standard = Some(declared);
        target
    };
    let package = Package::new(
        pkg_name("multi"),
        version(),
        vec![
            with_standard(target(
                "greet",
                TargetKind::Library,
                &["src/greet.cppm", "src/impl.cc"],
                &[],
            )),
            with_standard(target(
                "hello",
                TargetKind::Executable,
                &["src/main.cc"],
                &["greet"],
            )),
            target("alone", TargetKind::Executable, &["src/alone.cc"], &[]),
        ],
        Vec::new(),
    )
    .unwrap();
    single_package_graph(package, "/abs/proj")
}

/// A target with a module source and its dependents scan only
/// their C++20 or later sources. A target that can reach no module
/// runs no scanner.
#[test]
fn a_module_source_has_its_target_and_its_dependents_scanned() {
    let mut graph = module_graph(cabin_core::CxxStandard::Cxx20);
    let hello = &mut graph.packages[0].package.targets[1];
    hello.sources.push(Utf8PathBuf::from("src/helper.c"));
    hello.language.c_standard = language_for_sources(&["src/helper.c"]).c_standard;
    let tc = toolchain_with_cc();
    let wrapper = ccache();
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.compiler_wrapper = Some(&wrapper);
    req.modules = Ok(cabin_driver::ModuleSupport {
        format: cabin_driver::ModuleFormat::Clang,
        scanner: Some(Utf8PathBuf::from("/usr/bin/clang-scan-deps")),
        scan_compiler: Some(Utf8PathBuf::from("/opt/llvm/bin/clang++")),
    });
    let bg = plan(&req).unwrap();

    let obj = "/abs/proj/build/dev/packages/multi/obj";
    let outputs: Vec<String> = bg
        .actions
        .iter()
        .map(|action| {
            let output = primary_output(action).as_str().replace('\\', "/");
            output.replace(obj, "")
        })
        .collect();
    assert_eq!(
        outputs,
        [
            "/alone/src/alone.cc.o",
            "/abs/proj/build/dev/packages/multi/alone",
            "/greet/src/greet.cppm.o",
            "/greet/src/greet.cppm.o.ddi",
            "/greet/src/impl.cc.o",
            "/greet/src/impl.cc.o.ddi",
            "/greet+modules.dd",
            "/abs/proj/build/dev/packages/multi/libgreet.a",
            "/hello/src/main.cc.o",
            "/hello/src/main.cc.o.ddi",
            "/hello/src/helper.c.o",
            "/hello+modules.dd",
            "/abs/proj/build/dev/packages/multi/hello",
        ]
    );

    let compiles = compile_actions(&bg);
    // The module-free target keeps its compiler cache; a compile that
    // reads a compiled interface, which no cache keys on, has none.
    assert!(compiles[0].modules.is_none());
    assert!(compiles[0].compiler_wrapper.is_some());
    let interface = compiles[1].modules.as_ref().unwrap();
    assert_eq!(
        interface.interface.as_deref(),
        Some(Utf8Path::new(&format!("{obj}/greet/src/greet.cppm.o.pcm")))
    );
    assert_eq!(interface.dyndep, format!("{obj}/greet+modules.dd"));
    assert_eq!(interface.map, format!("{}.modmap", compiles[1].object));
    assert_eq!(
        compiles[2].depfile,
        Some(Utf8PathBuf::from(format!("{}.ddi.d", compiles[1].object)))
    );
    assert!(compiles[1].compiler_wrapper.is_none());
    // The scan names the compiler as the toolchain resolved it, the
    // compile as it was given.
    assert_matches!(
        &compiles[2].mode,
        CompileMode::Scan { scanner: Some(scanner), .. }
            if scanner == "/usr/bin/clang-scan-deps"
    );
    assert_eq!(compiles[2].compiler, "/opt/llvm/bin/clang++");
    assert_ne!(compiles[1].compiler, compiles[2].compiler);
    // Only a module source writes an interface.
    assert_eq!(compiles[3].modules.as_ref().unwrap().interface, None);
    // Ninja is asked for that compile by name, so that a build of what
    // links nothing of `greet` still knows what writes its interface.
    assert_eq!(bg.default_outputs[0], compiles[1].object);

    let collations: Vec<&CollateAction> = bg
        .actions
        .iter()
        .filter_map(|action| match action {
            BuildAction::Collate(collate) => Some(collate),
            _ => None,
        })
        .collect();
    assert_eq!(collations[0].target, "multi:greet");
    assert_eq!(collations[0].standard, "c++20");
    assert!(collations[0].dependencies.is_empty());
    assert_eq!(
        collations[1].dependencies,
        [(Utf8PathBuf::from(format!("{obj}/greet+modules.json")), true)]
    );
}

/// A module name is declared once among a target's dependencies, and
/// a collation is what reports a second: a target with no source to
/// scan has one when two of its dependencies declare modules, and the
/// build asks for it by name, since no compile does.
#[test]
fn a_target_without_scans_collates_what_two_dependencies_declare() {
    let cxx20 = |mut target: CoreTarget| {
        let standard = cabin_core::CxxStandard::Cxx20;
        target.language.cxx_standard = Some(cabin_core::StandardDeclaration::Declared(standard));
        target
    };
    let library =
        |name: &str, source: &str| cxx20(target(name, TargetKind::Library, &[source], &[]));
    let program =
        |name: &str, deps: &[&str]| target(name, TargetKind::Executable, &["src/main.cc"], deps);
    let libraries = Package::new(
        pkg_name("modules"),
        version(),
        vec![library("a", "src/a.cppm"), library("b", "src/b.cppm")],
        Vec::new(),
    )
    .unwrap();
    let app = Package::new(
        pkg_name("app"),
        version(),
        vec![
            program("both", &["modules:a", "modules:b"]),
            program("one", &["modules:a"]),
        ],
        vec![dep("modules", "../modules")],
    )
    .unwrap();
    let graph = app_dep_graph(app, libraries, "modules");
    let tc = toolchain();
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.modules = Ok(cabin_driver::ModuleSupport {
        format: cabin_driver::ModuleFormat::Clang,
        scanner: Some(Utf8PathBuf::from("/usr/bin/clang-scan-deps")),
        scan_compiler: None,
    });
    let bg = plan(&req).unwrap();
    let unscanned: Vec<&CollateAction> = bg
        .actions
        .iter()
        .filter_map(|action| match action {
            BuildAction::Collate(collate) if collate.units.is_empty() => Some(collate),
            _ => None,
        })
        .collect();
    assert_eq!(unscanned.len(), 1, "{unscanned:?}");
    assert_eq!(unscanned[0].target, "app:both");
    assert_eq!(unscanned[0].dependencies.len(), 2);
    assert!(bg.default_outputs.contains(&unscanned[0].dyndep));

    let collate = unscanned[0].clone();
    let profile = crate::layout::profile_dir(&req.build_dir, &req.profile.name);
    let selected = crate::layout::package_dir(&profile, false, &graph.packages[0].package.name);
    let dependency = crate::layout::package_dir(&profile, false, &graph.packages[1].package.name);
    let other = crate::into_check_graph(bg.clone(), &[dependency]);
    assert!(!other.default_outputs.contains(&collate.dyndep));
    assert!(
        !other
            .actions
            .contains(&BuildAction::Collate(collate.clone()))
    );
    let check = crate::into_check_graph(bg, &[selected]);
    assert!(check.default_outputs.contains(&collate.dyndep));
    for (table, _) in &collate.dependencies {
        assert!(check.actions.iter().any(|action| matches!(action,
            BuildAction::Collate(producer) if &producer.table == table
                && producer.units.iter().any(|u| u.interface.is_some())
        )));
    }
    assert!(check.actions.contains(&BuildAction::Collate(collate)));
}

#[test]
fn a_library_exports_its_planned_collation_before_scanning() {
    let graph = module_graph(cabin_core::CxxStandard::Cxx20);
    let tc = toolchain();
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.modules = Ok(cabin_driver::ModuleSupport {
        format: cabin_driver::ModuleFormat::Clang,
        scanner: Some(Utf8PathBuf::from("/usr/bin/clang-scan-deps")),
        scan_compiler: None,
    });
    req.selected = Some(vec![ManifestTargetSelector {
        package: None,
        name: "greet".to_owned(),
    }]);
    assert!(plan(&req).unwrap().exports.is_empty());

    req.export = true;
    let plan = plan(&req).unwrap();
    let export = &plan.exports[&("multi".to_owned(), "greet".to_owned())];
    let [provider] = &export.modules[..] else {
        panic!("expected one module provider");
    };
    assert_eq!(provider.source_root, "/abs/proj");
    let collation = plan
        .actions
        .iter()
        .find_map(|action| match action {
            BuildAction::Collate(c) if c.target == "multi:greet" && c.table == provider.table => {
                Some(c)
            }
            _ => None,
        })
        .unwrap();
    let unit = collation
        .units
        .iter()
        .find(|unit| unit.interface.is_some())
        .unwrap();
    let bmi = unit.interface.as_ref().unwrap();
    let (scan, report) = provider.scan(&plan.actions, bmi.as_str()).unwrap();
    assert_eq!(report, &unit.scan);
    assert_eq!(scan.source, "/abs/proj/src/greet.cppm");
    assert!(provider.scan(&plan.actions, scan.source.as_str()).is_none());
    let mut other = provider.clone();
    other.dyndep = "/abs/proj/build/elsewhere.dd".into();
    assert!(other.scan(&plan.actions, bmi.as_str()).is_none());
}

#[test]
fn placement_checks_the_compile_language_and_module_interface() {
    let graph = module_graph(CxxStandard::Cxx20);
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.modules = Ok(cabin_driver::ModuleSupport {
        format: cabin_driver::ModuleFormat::Gcc,
        scanner: None,
        scan_compiler: None,
    });
    let bg = plan(&req).unwrap();
    let mut compile = compile_actions(&bg)
        .into_iter()
        .find(|c| c.source.ends_with("greet.cppm") && matches!(c.mode, CompileMode::Object))
        .unwrap()
        .clone();
    assert_eq!(
        compile.modules.as_ref().unwrap().interface,
        Some(Utf8PathBuf::from(format!("{}.gcm", compile.object)))
    );
    let (archive, input) = bg
        .actions
        .iter()
        .find_map(|a| {
            let BuildAction::Archive(ar) = a else {
                return None;
            };
            Some((a, ar.inputs.iter().position(|p| *p == compile.object)?))
        })
        .unwrap();
    let check = |path: &str, c: &CompileAction| {
        let mut action = c.clone();
        action.source = path.into();
        let sources = [(Utf8Path::new(path), action.source.clone())];
        let places = [Place::At { action: 0, input }];
        let actions = [BuildAction::Compile(action), archive.clone()];
        sources::first_unplaced(&sources, &places, &actions, &[], &tc, None)
    };
    assert_eq!(check("greet.cppm", &compile), None);
    assert_eq!(check("greet.cpp", &compile), Some(0));
    compile.modules.as_mut().unwrap().interface = None;
    assert_eq!(check("greet.ixx", &compile), Some(0));
    assert_eq!(check("greet.cpp", &compile), None);
    // GCC module options would force C++ even for a C translation unit.
    compile.standard = LanguageStandard::C(CStandard::C11);
    compile.compiler = tc.cc.as_ref().unwrap().path.clone();
    assert_eq!(check("greet.c", &compile), Some(0));
    compile.modules = None;
    assert_eq!(check("greet.c", &compile), None);
    compile.compiler = tc.cxx.as_ref().unwrap().path.clone();
    assert_eq!(check("greet.cpp", &compile), Some(0));
    compile.standard = LanguageStandard::Cxx(CxxStandard::Cxx20);
    assert_eq!(check("greet.ixx", &compile), Some(0));
}

#[test]
fn a_generated_module_alone_requires_scanning() {
    let mut lib = target("lib", TargetKind::Library, &["src/lib.c"], &[]);
    lib.language.cxx_standard = Some(cabin_core::StandardDeclaration::Declared(
        cabin_core::CxxStandard::Cxx20,
    ));
    let package = Package::new(pkg_name("demo"), version(), vec![lib], Vec::new()).unwrap();
    let graph = single_package_graph(package, "/abs/demo");
    let outputs = HashMap::from([(
        (0, "lib".to_owned()),
        BuildScriptOutput {
            sources: vec![Utf8PathBuf::from("generated.ixx")],
            ..Default::default()
        },
    )]);
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.build_script_outputs = &outputs;
    req.modules = Err("no scanner".to_owned());
    assert_matches!(plan(&req), Err(BuildError::ModulesUnsupported { .. }));

    req.modules = Ok(cabin_driver::ModuleSupport {
        format: cabin_driver::ModuleFormat::Clang,
        scanner: Some(Utf8PathBuf::from("/usr/bin/clang-scan-deps")),
        scan_compiler: None,
    });
    let bg = plan(&req).unwrap();
    let unit = bg
        .actions
        .iter()
        .find_map(|action| match action {
            BuildAction::Collate(c) if c.units.len() == 1 => c.units.first(),
            _ => None,
        })
        .unwrap();
    assert!(unit.source.ends_with("generated.ixx"));
    assert!(unit.interface.is_some());
    let compiles = compile_actions(&bg);
    let object = compiles
        .iter()
        .find(|c| c.source == unit.source && matches!(c.mode, CompileMode::Object))
        .unwrap();
    assert_eq!(unit.output, object.object);
    let modules = object.modules.as_ref().unwrap();
    assert_eq!(unit.map, modules.map);
    assert_eq!(unit.interface, modules.interface);
    assert!(compiles.iter().any(|scan| {
        scan.source == unit.source
            && scan.object == unit.output
            && matches!(&scan.mode, CompileMode::Scan { report, .. } if report == &unit.scan)
    }));
}

/// The manifest loader cannot refuse a source that a build script writes.
#[test]
fn a_generated_source_without_a_standard_names_the_field_to_set() {
    let tc = toolchain_with_cc();
    for (listed, generated, name, missing) in [
        ("lib.c", "generated.cc", "C++", "cxx-standard"),
        ("lib.cc", "generated.c", "C", "c-standard"),
    ] {
        let lib = target("lib", TargetKind::Library, &[listed], &[]);
        let package = Package::new(pkg_name("demo"), version(), vec![lib], Vec::new()).unwrap();
        let graph = single_package_graph(package, "/abs/demo");
        let outputs = HashMap::from([(
            (0, "lib".to_owned()),
            BuildScriptOutput {
                sources: vec![Utf8PathBuf::from(generated)],
                ..Default::default()
            },
        )]);
        let mut req = plan_request(&graph, &tc, "/abs/build");
        req.build_script_outputs = &outputs;
        assert_matches!(
            plan(&req),
            Err(BuildError::MissingLanguageStandard { target, language, field })
                if target == "demo:lib" && language == name && field == missing
        );
    }
}

/// A module source needs a C++ standard that has modules and a
/// compiler Cabin can build them with; the refusal names the target.
#[test]
fn a_module_source_is_refused_where_it_cannot_be_built() {
    let tc = toolchain();
    let graph = module_graph(cabin_core::CxxStandard::Cxx20);
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.modules = Err("it is too old".to_owned());
    assert_eq!(
        plan(&req).unwrap_err().to_string(),
        "`multi:greet` uses C++ modules, which this build does not support: it is too old"
    );

    let graph = module_graph(cabin_core::CxxStandard::Cxx17);
    let err = plan(&plan_request(&graph, &tc, "/abs/proj/build")).unwrap_err();
    assert_eq!(
        err.to_string().replace('\\', "/"),
        "`/abs/proj/src/greet.cppm` of `multi:greet` is a C++ module source, which needs C++20 or later; the target compiles as c++17"
    );

    let graph = module_graph(cabin_core::CxxStandard::Cxx20);
    let mut req = plan_request(&graph, &tc, "/abs/proj/why?");
    let support = |format| cabin_driver::ModuleSupport {
        format,
        scanner: None,
        scan_compiler: None,
    };
    req.modules = Ok(support(cabin_driver::ModuleFormat::Clang));
    plan(&req).unwrap();
    req.modules = Ok(support(cabin_driver::ModuleFormat::Gcc));
    let err = plan(&req).unwrap_err();
    assert_matches!(
        err,
        BuildError::ModuleMapPath { ref path }
            if path.as_path() == Utf8Path::new(
                "/abs/proj/why?/dev/packages/multi/obj/greet/src/greet.cppm.o.modmap"
            ),
        "{err}"
    );

    // GCC reads the path of a compiled interface back from the map, and
    // only in ASCII. An importer can have any other name.
    let mut req = plan_request(&graph, &tc, "/abs/プロジェクト/build");
    req.modules = Ok(support(cabin_driver::ModuleFormat::Clang));
    plan(&req).unwrap();
    req.modules = Ok(support(cabin_driver::ModuleFormat::Gcc));
    assert_matches!(plan(&req).unwrap_err(), BuildError::ModuleMapPath { .. });
    let mut graph = module_graph(cabin_core::CxxStandard::Cxx20);
    graph.packages[0].package.targets[0].sources[1] = "src/実装.cc".into();
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.modules = Ok(support(cabin_driver::ModuleFormat::Gcc));
    plan(&req).unwrap();
}

#[test]
fn release_profile_uses_release_flags() {
    let package = Package::new(
        pkg_name("hello"),
        version(),
        vec![target(
            "hello",
            TargetKind::Executable,
            &["src/main.cc"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain();
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.profile = release_profile();
    let bg = plan(&req).unwrap();
    let cc = &bg.compile_commands[0];
    assert!(cc.arguments.iter().any(|a| a == "-O3"));
    assert!(cc.arguments.iter().any(|a| a == "-DNDEBUG"));
    assert!(!cc.arguments.iter().any(|a| a == "-O0"));
}

#[test]
fn plans_library_then_executable_within_one_package() {
    let package = Package::new(
        pkg_name("multi"),
        version(),
        vec![
            target_with_includes(
                "greet",
                TargetKind::Library,
                &["src/greet.cc"],
                &["include"],
                &[],
            ),
            target(
                "hello",
                TargetKind::Executable,
                &["src/main.cc"],
                &["greet"],
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain();
    let bg = plan(&plan_request(&graph, &tc, "/abs/proj/build")).unwrap();
    assert_eq!(
        lowered_kinds(&bg),
        vec![
            LoweredActionKind::CompileCpp,
            LoweredActionKind::ArchiveStaticLibrary,
            LoweredActionKind::CompileCpp,
            LoweredActionKind::LinkExecutable,
        ]
    );
    let BuildAction::Link(link) = &bg.actions[3] else {
        panic!("expected a link action at index 3");
    };
    assert!(link.inputs.contains(&Utf8PathBuf::from(
        "/abs/proj/build/dev/packages/multi/libgreet.a"
    )));
    let BuildAction::Compile(hello_compile) = &bg.actions[2] else {
        panic!("expected a compile action at index 2");
    };
    // greet's include dir is carried semantically, not yet as argv.
    assert!(
        hello_compile
            .arguments
            .include_dirs
            .contains(&Utf8PathBuf::from("/abs/proj/include"))
    );
}

#[test]
fn cross_package_path_dep_links_library() {
    // greet at /abs/greet, app at /abs/app depending on greet.
    // `deps = ["greet"]` resolves to the dependency's sole
    // library target (here also named `greet`).
    let greet_proj = Package::new(
        pkg_name("greet"),
        version(),
        vec![target_with_includes(
            "greet",
            TargetKind::Library,
            &["src/greet.cc"],
            &["include"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap();
    let app_proj = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            &["greet"],
        )],
        vec![dep("greet", "../greet")],
    )
    .unwrap();
    let greet_pkg = make_pkg("greet", "/abs/greet", greet_proj, vec![]);
    let app_pkg = make_pkg("app", "/abs/app", app_proj, vec![0]);
    let graph = graph_with(vec![greet_pkg, app_pkg], vec![1], Some(1));
    let tc = toolchain();
    let bg = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();

    // Outputs should be namespaced by package.
    let greet_lib = Utf8PathBuf::from("/abs/build/dev/packages/greet/libgreet.a");
    let app_exe = Utf8PathBuf::from("/abs/build/dev/packages/app/app");
    let link = link_action(&bg);
    assert!(link.inputs.contains(&greet_lib));
    assert_eq!(link.output, app_exe);

    // Default outputs are only the primary package's targets (app).
    assert_eq!(bg.default_outputs, vec![app_exe]);

    // greet's include dir should propagate into app's compile action.
    let app_compile = compile_actions(&bg)
        .into_iter()
        // Normalize separators: object paths join with `\` on Windows.
        .find(|c| c.object.as_str().replace('\\', "/").contains("/app/"))
        .expect("app compile action present");
    assert!(
        app_compile
            .arguments
            .include_dirs
            .contains(&Utf8PathBuf::from("/abs/greet/include"))
    );
    // A plain path dependency is the user's own code: nothing routes
    // to the system bucket.
    assert!(app_compile.arguments.system_include_dirs.is_empty());
}

/// What pkg-config gives a library a build script takes from the
/// system reaches the C and C++ compiles that see the library like any
/// library's interface, its compile arguments ahead of the consumer's
/// own, and its link arguments follow the package's `ldflags` in every
/// link that reaches it, private edges included.
#[test]
fn a_system_library_supplies_its_interface_and_link_arguments() {
    let zlib = Package::new(
        pkg_name("zlib"),
        version(),
        vec![target("z", TargetKind::Library, &["src/z.c"], &[])],
        Vec::new(),
    )
    .unwrap();
    let lib = Package::new(
        pkg_name("lib"),
        version(),
        vec![target(
            "lib",
            TargetKind::Library,
            &["src/lib.c", "src/lib.cc"],
            &["zlib"],
        )],
        vec![dep("zlib", "../zlib")],
    )
    .unwrap();
    let app = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.c"],
            &["lib"],
        )],
        vec![dep("lib", "../lib")],
    )
    .unwrap();
    let graph = graph_with(
        vec![
            make_pkg("zlib", "/abs/zlib", zlib, vec![]),
            make_pkg("lib", "/abs/lib", lib, vec![0]),
            make_pkg("app", "/abs/app", app, vec![1]),
        ],
        vec![2],
        Some(2),
    );
    let output = BuildScriptOutput {
        external: true,
        provided: crate::SystemTargetInterface {
            include_dirs: vec![Utf8PathBuf::from("/usr/include")],
            system_include_dirs: vec![Utf8PathBuf::from("/opt/zlib/include")],
            compile_args: vec!["-pthread".to_owned()],
            link_args: vec!["-L/opt/zlib/lib".to_owned(), "-lz".to_owned()],
        },
        ..Default::default()
    };
    let outputs = HashMap::from([((0, "z".to_owned()), output)]);
    let build_flags = HashMap::from([
        (
            1,
            ResolvedProfileFlags {
                extra_compile_args: vec!["-Wlib".to_owned()],
                ..Default::default()
            },
        ),
        (
            2,
            ResolvedProfileFlags {
                ldflags: vec!["-Wl,--app".to_owned()],
                ..Default::default()
            },
        ),
    ]);
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.build_script_outputs = &outputs;
    req.build_flags = &build_flags;
    let bg = plan(&req).unwrap();
    assert!(
        compile_actions(&bg)
            .iter()
            .all(|c| c.source != "/abs/zlib/src/z.c")
    );

    let compiles_of = |package: &str| -> Vec<&CompileAction> {
        compile_actions(&bg)
            .into_iter()
            .filter(|c| {
                c.object
                    .as_str()
                    .replace('\\', "/")
                    .contains(&format!("/{package}/"))
            })
            .collect()
    };
    let lib_compiles = compiles_of("lib");
    assert_eq!(lib_compiles.len(), 2);
    for compile in &lib_compiles {
        let args = &compile.arguments;
        assert_eq!(args.include_dirs, [Utf8PathBuf::from("/usr/include")]);
        assert_eq!(
            args.system_include_dirs,
            [Utf8PathBuf::from("/opt/zlib/include")]
        );
        assert_eq!(args.provider_flags[2..], ["-pthread"]);
        assert_eq!(args.extra_flags, ["-Wlib"]);
    }
    // `lib` reaches zlib through a private edge: `app` compiles
    // without zlib's interface but links its libraries.
    let app_compile = &compiles_of("app")[0].arguments;
    assert!(app_compile.include_dirs.is_empty() && app_compile.system_include_dirs.is_empty());
    assert!(app_compile.defines.is_empty() && app_compile.provider_flags[2..].is_empty());
    assert_eq!(
        link_action(&bg).arguments,
        ["-Wl,--app", "-L/opt/zlib/lib", "-lz", "-fno-lto"]
    );

    // A definition its script reports that disagrees with a visible
    // `interface-defines` entry is a conflict.
    let graph = diamond_with_defines(&["ZLIB_CONST=1"], &[], &[]);
    let output = BuildScriptOutput {
        external: true,
        interface_defines: vec!["ZLIB_CONST=2".to_owned()],
        ..Default::default()
    };
    let outputs = HashMap::from([((1, "b".to_owned()), output)]);
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.build_script_outputs = &outputs;
    let err = crate::validate_planned_standards(&plan(&req).unwrap()).unwrap_err();
    assert_matches!(
        &err,
        BuildError::PlannedStandard(PlannedStandardError::ConflictingInterfaceDefines { name, .. }) if name == "ZLIB_CONST",
        "{err}"
    );
}

#[test]
fn bare_dep_resolves_sole_library_target() {
    // `deps = ["zlib"]` resolves to the dependency's *sole*
    // library-like target - here named `z`, not `zlib` - so a
    // package need not echo its own name in a target key.  The key
    // stays the package-local identity that drives the artifact
    // name (`libz.a`).  The dependency compiles a C source so the
    // shorthand is exercised for C alongside the C++ consumers.
    let zlib_proj = Package::new(
        pkg_name("zlib"),
        version(),
        vec![target_with_includes(
            "z",
            TargetKind::Library,
            &["src/z.c"],
            &["include"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap();
    let app_proj = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            &["zlib"],
        )],
        vec![dep("zlib", "../zlib")],
    )
    .unwrap();
    let zlib_pkg = make_pkg("zlib", "/abs/zlib", zlib_proj, vec![]);
    let app_pkg = make_pkg("app", "/abs/app", app_proj, vec![0]);
    let graph = graph_with(vec![zlib_pkg, app_pkg], vec![1], Some(1));
    let tc = toolchain_with_cc();
    let bg = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();
    let link = link_action(&bg);
    assert!(
        link.inputs
            .contains(&Utf8PathBuf::from("/abs/build/dev/packages/zlib/libz.a")),
        "sole library target `z` should be linked, inputs: {:?}",
        link.inputs
    );
    // zlib's include dir propagates into app's compile.
    let app_compile = compile_actions(&bg)
        .into_iter()
        .find(|c| c.object.as_str().replace('\\', "/").contains("/app/"))
        .expect("app compile action present");
    assert!(
        app_compile
            .arguments
            .include_dirs
            .contains(&Utf8PathBuf::from("/abs/zlib/include"))
    );
}

#[test]
fn bare_dep_resolves_sole_header_only_target() {
    // `header-only` is library-like: a dependency whose sole such
    // target is header-only resolves through the bare name, and its
    // include dirs reach the consumer without any archive.
    let hdr_proj = Package::new(
        pkg_name("hdrlib"),
        version(),
        vec![target_with_includes(
            "span",
            TargetKind::HeaderOnly,
            &[],
            &["include"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap();
    let app_proj = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            &["hdrlib"],
        )],
        vec![dep("hdrlib", "../hdrlib")],
    )
    .unwrap();
    let hdr_pkg = make_pkg("hdrlib", "/abs/hdrlib", hdr_proj, vec![]);
    let app_pkg = make_pkg("app", "/abs/app", app_proj, vec![0]);
    let graph = graph_with(vec![hdr_pkg, app_pkg], vec![1], Some(1));
    let tc = toolchain();
    let bg = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();
    let app_compile = compile_actions(&bg)
        .into_iter()
        .find(|c| c.object.as_str().replace('\\', "/").contains("/app/"))
        .expect("app compile action present");
    assert!(
        app_compile
            .arguments
            .include_dirs
            .contains(&Utf8PathBuf::from("/abs/hdrlib/include"))
    );
}

#[test]
fn bare_dep_with_multiple_library_targets_is_ambiguous() {
    // Two library-like targets without `required-features` leave no
    // principled pick for a bare name - even when one of them is named
    // after the package, the package name does not tie-break.  The
    // error lists the qualified candidates in the package's target
    // order.
    let greet_proj = Package::new(
        pkg_name("greet"),
        version(),
        vec![
            target("extras", TargetKind::Library, &["src/extras.cc"], &[]),
            target("greet", TargetKind::Library, &["src/greet.cc"], &[]),
        ],
        Vec::new(),
    )
    .unwrap();
    let app_proj = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            &["greet"],
        )],
        vec![dep("greet", "../greet")],
    )
    .unwrap();
    let greet_pkg = make_pkg("greet", "/abs/greet", greet_proj, vec![]);
    let app_pkg = make_pkg("app", "/abs/app", app_proj, vec![0]);
    let graph = graph_with(vec![greet_pkg, app_pkg], vec![1], Some(1));
    let tc = toolchain();
    let err = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap_err();
    match &err {
        BuildError::AmbiguousLibraryTargetInDependency {
            package,
            candidates,
        } => {
            assert_eq!(package, "greet");
            assert_eq!(
                candidates,
                &["greet:extras".to_owned(), "greet:greet".to_owned()]
            );
        }
        other => panic!("expected AmbiguousLibraryTargetInDependency, got {other:?}"),
    }
    let rendered = err.to_string();
    assert!(
        rendered.contains("`greet:extras` or `greet:greet`"),
        "error should list the qualified candidates, got: {rendered}"
    );
}

#[test]
fn local_target_shadows_same_named_dependency_package() {
    // A bare name is a same-package target reference first; only a
    // name with no local match falls through to the dependency
    // shorthand.  Here `greet` names both a local library and a
    // dependency package - the local target wins.
    let greet_proj = Package::new(
        pkg_name("greet"),
        version(),
        vec![target("core", TargetKind::Library, &["src/core.cc"], &[])],
        Vec::new(),
    )
    .unwrap();
    let app_proj = Package::new(
        pkg_name("app"),
        version(),
        vec![
            target("greet", TargetKind::Library, &["src/greet.cc"], &[]),
            target("app", TargetKind::Executable, &["src/main.cc"], &["greet"]),
        ],
        vec![dep("greet", "../greet")],
    )
    .unwrap();
    let greet_pkg = make_pkg("greet", "/abs/greet", greet_proj, vec![]);
    let app_pkg = make_pkg("app", "/abs/app", app_proj, vec![0]);
    let graph = graph_with(vec![greet_pkg, app_pkg], vec![1], Some(1));
    let tc = toolchain();
    let bg = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();
    let link = link_action(&bg);
    assert!(
        link.inputs
            .contains(&Utf8PathBuf::from("/abs/build/dev/packages/app/libgreet.a")),
        "local target must shadow the dependency package, inputs: {:?}",
        link.inputs
    );
    assert!(
        !link.inputs.contains(&Utf8PathBuf::from(
            "/abs/build/dev/packages/greet/libcore.a"
        )),
        "the dependency's library must not be picked when a local target matches"
    );
}

#[test]
fn qualified_reference_disambiguates_multiple_library_targets() {
    // The same two-library dependency resolves fine when the entry
    // picks its target explicitly.
    let greet_proj = Package::new(
        pkg_name("greet"),
        version(),
        vec![
            target("core", TargetKind::Library, &["src/core.cc"], &[]),
            target("extras", TargetKind::Library, &["src/extras.cc"], &[]),
        ],
        Vec::new(),
    )
    .unwrap();
    let app_proj = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            &["greet:extras"],
        )],
        vec![dep("greet", "../greet")],
    )
    .unwrap();
    let greet_pkg = make_pkg("greet", "/abs/greet", greet_proj, vec![]);
    let app_pkg = make_pkg("app", "/abs/app", app_proj, vec![0]);
    let graph = graph_with(vec![greet_pkg, app_pkg], vec![1], Some(1));
    let tc = toolchain();
    let bg = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();
    let link = link_action(&bg);
    assert!(
        link.inputs.contains(&Utf8PathBuf::from(
            "/abs/build/dev/packages/greet/libextras.a"
        )),
        "explicitly selected target should be linked, inputs: {:?}",
        link.inputs
    );
    assert!(
        !link.inputs.contains(&Utf8PathBuf::from(
            "/abs/build/dev/packages/greet/libcore.a"
        )),
        "unselected sibling library must not be linked"
    );
}

/// A scoped dependency nests its build outputs one directory per
/// name component (`packages/<scope>/<name>/...`) - the full
/// `scope/name` string is never one path component - and the bare
/// `deps` shorthand resolves to the dependency's sole library-like
/// target.  The dependency compiles a C source so the scoped layout
/// is exercised for C alongside the C++ consumers elsewhere in this
/// module.
#[test]
fn scoped_dependency_nests_build_dirs_and_links_sole_target() {
    let fmt_proj = Package::new(
        pkg_name("fmtlib/fmt"),
        version(),
        vec![target_with_includes(
            "fmt",
            TargetKind::Library,
            &["src/fmt.c"],
            &["include"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap();
    let app_proj = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            &["fmtlib/fmt"],
        )],
        vec![dep("fmtlib/fmt", "../fmt")],
    )
    .unwrap();
    let fmt_pkg = make_pkg("fmtlib/fmt", "/abs/fmt", fmt_proj, vec![]);
    let app_pkg = make_pkg("app", "/abs/app", app_proj, vec![0]);
    let graph = graph_with(vec![fmt_pkg, app_pkg], vec![1], Some(1));
    let tc = toolchain_with_cc();
    let bg = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();

    let fmt_lib = Utf8PathBuf::from("/abs/build/dev/packages/fmtlib/fmt/libfmt.a");
    let app_exe = Utf8PathBuf::from("/abs/build/dev/packages/app/app");
    let link = link_action(&bg);
    assert!(
        link.inputs.contains(&fmt_lib),
        "scoped dep archive expected at {fmt_lib}, link inputs: {:?}",
        link.inputs
    );
    assert_eq!(link.output, app_exe);

    // fmt's object nests one directory per name component
    // (normalize `\` for Windows object paths).
    let fmt_compile = compile_actions(&bg)
        .into_iter()
        .find(|c| c.object.as_str().replace('\\', "/").contains("/fmt/"))
        .expect("fmt compile action present");
    assert!(
        fmt_compile
            .object
            .as_str()
            .replace('\\', "/")
            .contains("/packages/fmtlib/fmt/"),
        "scoped object path must nest per component: {}",
        fmt_compile.object
    );
}

#[test]
fn check_selects_the_scoped_package_but_not_its_sibling() {
    let app = Package::new(
        pkg_name("acme/app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["main.cc", "helper.c"],
            &["acme/appkit"],
        )],
        vec![dep("acme/appkit", "../appkit")],
    )
    .unwrap();
    let kit = Package::new(
        pkg_name("acme/appkit"),
        version(),
        vec![target("kit", TargetKind::Library, &["kit.c"], &[])],
        Vec::new(),
    )
    .unwrap();
    let graph = app_dep_graph(app, kit, "acme/appkit");
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.selected_packages = Some(&[0]);
    let build = plan(&req).unwrap();
    let full = compile_actions(&build);
    assert_eq!(full.len(), 3);
    assert!(full.iter().any(|c| c.source.ends_with("kit.c")));
    let check = plan_check(&req).unwrap().unwrap();
    let checks = compile_actions(&check);
    assert_eq!(checks.len(), 2);
    assert_eq!(check.default_outputs.len(), 2);
    for (i, source) in ["main.cc", "helper.c"].iter().enumerate() {
        assert!(checks[i].source.ends_with(source));
        assert_matches!(&checks[i].mode, CompileMode::SyntaxOnly { stamp }
            if stamp == &check.default_outputs[i] && stamp.as_str() == format!("{}.check", checks[i].object));
    }
}

/// A scoped dependency resolves its bare shorthand exactly like a
/// bare one: the sole library-like target is selected whatever it
/// is named - the base name plays no role.
#[test]
fn scoped_bare_dep_resolves_sole_library_target() {
    let fmt_proj = Package::new(
        pkg_name("fmtlib/fmt"),
        version(),
        vec![target("core", TargetKind::Library, &["src/core.cc"], &[])],
        Vec::new(),
    )
    .unwrap();
    let app_proj = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            &["fmtlib/fmt"],
        )],
        vec![dep("fmtlib/fmt", "../fmt")],
    )
    .unwrap();
    let fmt_pkg = make_pkg("fmtlib/fmt", "/abs/fmt", fmt_proj, vec![]);
    let app_pkg = make_pkg("app", "/abs/app", app_proj, vec![0]);
    let graph = graph_with(vec![fmt_pkg, app_pkg], vec![1], Some(1));
    let tc = toolchain();
    let bg = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();
    let link = link_action(&bg);
    assert!(
        link.inputs.contains(&Utf8PathBuf::from(
            "/abs/build/dev/packages/fmtlib/fmt/libcore.a"
        )),
        "scoped dep's sole library target should be linked, inputs: {:?}",
        link.inputs
    );
}

/// An unrelated bare workspace member named like a dependency's
/// scope does not block a selection that never builds it: the
/// collision check covers only the packages planned into this build
/// tree.
#[test]
fn unplanned_bare_member_named_like_a_scope_does_not_block_the_plan() {
    let bare_proj = Package::new(
        pkg_name("fmtlib"),
        version(),
        vec![target("fmt", TargetKind::Library, &["src/fmt.cc"], &[])],
        Vec::new(),
    )
    .unwrap();
    let scoped_proj = Package::new(
        pkg_name("fmtlib/fmt"),
        version(),
        vec![target("fmt", TargetKind::Library, &["src/fmt.cc"], &[])],
        Vec::new(),
    )
    .unwrap();
    let app_proj = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            &["fmtlib/fmt"],
        )],
        vec![dep("fmtlib/fmt", "../fmt")],
    )
    .unwrap();
    let bare_pkg = make_pkg("fmtlib", "/abs/fmtlib", bare_proj, vec![]);
    let scoped_pkg = make_pkg("fmtlib/fmt", "/abs/fmt", scoped_proj, vec![]);
    let app_pkg = make_pkg("app", "/abs/app", app_proj, vec![1]);
    // Only `app` is primary: the bare `fmtlib` member exists in the
    // graph but nothing in the selection reaches it.
    let graph = graph_with(vec![bare_pkg, scoped_pkg, app_pkg], vec![2], Some(2));
    let tc = toolchain();
    let bg = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();
    assert!(
        bg.default_outputs
            .contains(&Utf8PathBuf::from("/abs/build/dev/packages/app/app"))
    );
    // The plan records exactly the packages it builds, so reverse
    // path parsers (banners, link diagnostics) can ignore the
    // unplanned bare member.
    let planned: Vec<&str> = bg.planned_packages.iter().map(String::as_str).collect();
    assert_eq!(planned, ["app", "fmtlib/fmt"]);
}

/// A bare package whose name equals another *planned* package's
/// scope would share `packages/<name>` with it; the planner rejects
/// the plan before any path is derived.
#[test]
fn bare_package_name_colliding_with_a_scope_is_rejected() {
    let library = |name: &str, dir: &str, source: &str| {
        let pkg = Package::new(
            pkg_name(name),
            version(),
            vec![target("fmt", TargetKind::Library, &[source], &[])],
            Vec::new(),
        )
        .unwrap();
        make_pkg(name, dir, pkg, vec![])
    };
    // The first scoped package in graph order wins, even when another
    // sorts first by name and appears earlier in the selection.
    let packages = vec![
        library("fmtlib/fmt", "/abs/fmt", "src/fmt.cc"),
        library("fmtlib/core", "/abs/core", "src/fmt.c"),
        library("fmtlib", "/abs/fmtlib", "src/fmt.c"),
    ];
    let graph = graph_with(packages, vec![2, 1, 0], Some(2));
    let tc = toolchain();
    let err = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap_err();
    match &err {
        BuildError::PackageNameCollidesWithScope { package, scoped } => {
            assert_eq!(package, "fmtlib");
            assert_eq!(scoped, "fmtlib/fmt");
        }
        other => panic!("expected PackageNameCollidesWithScope, got {other:?}"),
    }
}

#[test]
fn bare_dep_ignores_non_library_targets_when_picking_the_sole_candidate() {
    // The dependency declares an *executable* named like the
    // package plus a differently named library.  Only library-like
    // kinds are candidates (an executable contributes no include
    // dirs or archives), so the library is the sole pick even
    // though the executable shares the package's name.
    let tool_proj = Package::new(
        pkg_name("tool"),
        version(),
        vec![
            target("tool", TargetKind::Executable, &["src/main.cc"], &[]),
            target("toollib", TargetKind::Library, &["src/lib.cc"], &[]),
        ],
        Vec::new(),
    )
    .unwrap();
    let app_proj = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            &["tool"],
        )],
        vec![dep("tool", "../tool")],
    )
    .unwrap();
    let tool_pkg = make_pkg("tool", "/abs/tool", tool_proj, vec![]);
    let app_pkg = make_pkg("app", "/abs/app", app_proj, vec![0]);
    let graph = graph_with(vec![tool_pkg, app_pkg], vec![1], Some(1));
    let tc = toolchain();
    let bg = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();
    let link = link_action(&bg);
    assert!(
        link.inputs.contains(&Utf8PathBuf::from(
            "/abs/build/dev/packages/tool/libtoollib.a"
        )),
        "sole library target should be linked, inputs: {:?}",
        link.inputs
    );
}

#[test]
fn bare_dep_with_no_library_targets_errors() {
    // A dependency declaring only an executable has nothing a bare
    // name could link; the entry fails with the targeted diagnostic
    // instead of silently linking nothing.
    let tool_proj = Package::new(
        pkg_name("tool"),
        version(),
        vec![target(
            "tool",
            TargetKind::Executable,
            &["src/main.cc"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap();
    let app_proj = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            &["tool"],
        )],
        vec![dep("tool", "../tool")],
    )
    .unwrap();
    let tool_pkg = make_pkg("tool", "/abs/tool", tool_proj, vec![]);
    let app_pkg = make_pkg("app", "/abs/app", app_proj, vec![0]);
    let graph = graph_with(vec![tool_pkg, app_pkg], vec![1], Some(1));
    let tc = toolchain();
    let err = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap_err();
    match &err {
        BuildError::NoLibraryTargetInDependency { package } => {
            assert_eq!(package, "tool");
        }
        other => panic!("expected NoLibraryTargetInDependency, got {other:?}"),
    }
    let rendered = err.to_string();
    assert!(
        rendered.contains("no library or header-only target"),
        "error should explain the missing linkable target, got: {rendered}"
    );
}

// -----------------------------------------------------------------
// per-edge dependency visibility.
// -----------------------------------------------------------------

/// greet at index 0 (sole library target `greet`, plus a
/// non-library `extras` executable so qualified references have a
/// second name to point at), app at index 1 depending on greet.
/// The shared fixture for edge-visibility resolution tests.
fn visibility_fixture() -> PackageGraph {
    let greet_proj = Package::new(
        pkg_name("greet"),
        version(),
        vec![
            target("greet", TargetKind::Library, &["src/greet.cc"], &[]),
            target("extras", TargetKind::Executable, &["src/extras.cc"], &[]),
        ],
        Vec::new(),
    )
    .unwrap();
    let app_proj = Package::new(
        pkg_name("app"),
        version(),
        vec![
            target("core", TargetKind::Library, &["src/core.cc"], &[]),
            target("app", TargetKind::Executable, &["src/main.cc"], &[]),
        ],
        vec![dep("greet", "../greet")],
    )
    .unwrap();
    let greet_pkg = make_pkg("greet", "/abs/greet", greet_proj, vec![]);
    let app_pkg = make_pkg("app", "/abs/app", app_proj, vec![0]);
    graph_with(vec![greet_pkg, app_pkg], vec![1], Some(1))
}

fn resolve_edge(decl: &cabin_core::TargetDep, graph: &PackageGraph) -> TargetDepEdge {
    let tc = toolchain();
    let req = plan_request(graph, &tc, "/abs/build");
    lowering::resolve_target_dep_edge(decl, &(1, "app".to_owned()), false, &req).unwrap()
}

#[test]
fn dep_edge_visibility_defaults_private() {
    // The string shorthand is a private edge, across every
    // reference form: same-package bare name, bare dependency
    // package, and qualified `package:target`.
    let graph = visibility_fixture();
    for reference in ["core", "greet", "greet:extras"] {
        let edge = resolve_edge(&cabin_core::TargetDep::private(reference), &graph);
        assert!(!edge.public, "edge for {reference:?} must default private");
    }
}

#[test]
fn dep_edge_visibility_survives_bare_dep_resolution() {
    // `{ name = "greet", public = true }` resolves through the
    // sole-library shorthand.  The recorded edge names the concrete
    // (package, target) - never the pre-alias spelling - and still
    // carries the declared visibility.
    let graph = visibility_fixture();
    let decl = cabin_core::TargetDep {
        reference: "greet".to_owned(),
        public: true,
    };
    let edge = resolve_edge(&decl, &graph);
    assert_eq!(
        edge,
        TargetDepEdge {
            to: (0, "greet".to_owned()),
            public: true,
            left_out: None,
        }
    );
}

#[test]
fn dep_edge_visibility_attaches_to_qualified_and_local_references() {
    let graph = visibility_fixture();
    // Qualified reference to a non-library dependency target the
    // bare shorthand would never pick.
    let qualified = cabin_core::TargetDep {
        reference: "greet:extras".to_owned(),
        public: true,
    };
    let edge = resolve_edge(&qualified, &graph);
    assert_eq!(
        edge,
        TargetDepEdge {
            to: (0, "extras".to_owned()),
            public: true,
            left_out: None,
        }
    );
    // Same-package bare name.
    let local = cabin_core::TargetDep {
        reference: "core".to_owned(),
        public: true,
    };
    let edge = resolve_edge(&local, &graph);
    assert_eq!(
        edge,
        TargetDepEdge {
            to: (1, "core".to_owned()),
            public: true,
            left_out: None,
        }
    );
}

/// `app` (C++) -> `png` (C) -> `z` (C), where `z` declares
/// `interface-defines` and `png`'s edge onto it has the given
/// visibility.
fn visibility_graph(png_to_z_public: bool) -> PackageGraph {
    let mut z = target_with_includes("z", TargetKind::Library, &["src/z.c"], &["include"], &[]);
    z.interface_defines = vec!["Z_API=1".to_owned()];
    let mut png = target_with_includes(
        "png",
        TargetKind::Library,
        &["src/png.c"],
        &["include"],
        &[],
    );
    png.deps = vec![cabin_core::TargetDep {
        reference: "z".to_owned(),
        public: png_to_z_public,
    }];
    let z_pkg = Package::new(pkg_name("z"), version(), vec![z], Vec::new()).unwrap();
    let png_pkg = Package::new(
        pkg_name("png"),
        version(),
        vec![png],
        vec![dep("z", "../z")],
    )
    .unwrap();
    let app_pkg = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            &["png"],
        )],
        vec![dep("png", "../png")],
    )
    .unwrap();
    graph_with(
        vec![
            make_pkg("z", "/abs/z", z_pkg, vec![]),
            make_pkg("png", "/abs/png", png_pkg, vec![0]),
            make_pkg("app", "/abs/app", app_pkg, vec![1]),
        ],
        vec![2],
        Some(2),
    )
}

#[test]
fn private_edges_stop_the_dependency_interface_at_the_producer() {
    let graph = visibility_graph(false);
    let tc = toolchain_with_cc();
    let bg = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();
    let z_include = Utf8PathBuf::from("/abs/z/include");

    // The interface applies to consumers, not to `z` itself.
    let z = &compile_for(&bg, "z.c").arguments;
    assert!(!z.defines.contains(&"Z_API=1".to_owned()));
    let png = &compile_for(&bg, "png.c").arguments;
    assert!(png.include_dirs.contains(&z_include));
    assert!(png.defines.contains(&"Z_API=1".to_owned()));
    let app = &compile_for(&bg, "main.cc").arguments;
    assert!(
        app.include_dirs
            .contains(&Utf8PathBuf::from("/abs/png/include"))
    );
    assert!(!app.include_dirs.contains(&z_include));
    assert!(!app.defines.contains(&"Z_API=1".to_owned()));
    // The final link still takes the private dependency's archive.
    assert!(
        link_action(&bg)
            .inputs
            .contains(&Utf8PathBuf::from("/abs/build/dev/packages/z/libz.a"))
    );
}

#[test]
fn public_edges_reexport_the_dependency_interface() {
    let graph = visibility_graph(true);
    let tc = toolchain_with_cc();
    let bg = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();
    let app = &compile_for(&bg, "main.cc").arguments;
    assert_eq!(
        app.include_dirs,
        [
            Utf8PathBuf::from("/abs/png/include"),
            Utf8PathBuf::from("/abs/z/include"),
        ]
    );
    assert!(app.defines.contains(&"Z_API=1".to_owned()));
}

/// A C library package `name` with an `include` dir and the given
/// `(dependency, public)` target edges onto same-named packages.
fn edged_library(name: &str, edges: &[(&str, bool)]) -> Package {
    let mut lib =
        target_with_includes(name, TargetKind::Library, &["src/lib.c"], &["include"], &[]);
    lib.deps = edges
        .iter()
        .map(|(to, public)| cabin_core::TargetDep {
            reference: (*to).to_owned(),
            public: *public,
        })
        .collect();
    let deps = edges
        .iter()
        .map(|(to, _)| dep(to, &format!("../{to}")))
        .collect();
    Package::new(pkg_name(name), version(), vec![lib], deps).unwrap()
}

#[test]
fn reexports_cross_public_hops_and_any_public_path() {
    // app -> a =pub=> b =pub=> c, and app -> x -> s (private) while
    // app -> y =pub=> s: `c` is two public hops away, and `s` is
    // visible through `y` whatever `x` hides.
    let app = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.c"],
            &["a", "x", "y"],
        )],
        vec![dep("a", "../a"), dep("x", "../x"), dep("y", "../y")],
    )
    .unwrap();
    let graph = graph_with(
        vec![
            make_pkg("c", "/abs/c", edged_library("c", &[]), vec![]),
            make_pkg("b", "/abs/b", edged_library("b", &[("c", true)]), vec![0]),
            make_pkg("a", "/abs/a", edged_library("a", &[("b", true)]), vec![1]),
            make_pkg("s", "/abs/s", edged_library("s", &[]), vec![]),
            make_pkg("x", "/abs/x", edged_library("x", &[("s", false)]), vec![3]),
            make_pkg("y", "/abs/y", edged_library("y", &[("s", true)]), vec![3]),
            make_pkg("app", "/abs/app", app, vec![2, 4, 5]),
        ],
        vec![6],
        Some(6),
    );
    let tc = toolchain_with_cc();
    let bg = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();
    let mut seen = compile_for(&bg, "app/src/main.c")
        .arguments
        .include_dirs
        .clone();
    seen.sort();
    assert_eq!(
        seen,
        ["a", "b", "c", "s", "x", "y"].map(|p| Utf8PathBuf::from(format!("/abs/{p}/include")))
    );
    // `x` itself still compiles against its private dependency.
    assert!(
        compile_for(&bg, "x/src/lib.c")
            .arguments
            .include_dirs
            .contains(&Utf8PathBuf::from("/abs/s/include"))
    );
}

/// `app` -> `a` and `app` -> `b`, each library declaring the given
/// `interface-defines`; `app` declares `app_defines` itself.
fn diamond_with_defines(a: &[&str], b: &[&str], app_defines: &[&str]) -> PackageGraph {
    let library = |name: &str, defines: &[&str]| {
        let mut lib =
            target_with_includes(name, TargetKind::Library, &["src/lib.c"], &["include"], &[]);
        lib.interface_defines = defines.iter().map(|d| (*d).to_owned()).collect();
        Package::new(pkg_name(name), version(), vec![lib], Vec::new()).unwrap()
    };
    let mut app = target("app", TargetKind::Executable, &["src/main.c"], &["a", "b"]);
    app.defines = app_defines.iter().map(|d| (*d).to_owned()).collect();
    let app_pkg = Package::new(
        pkg_name("app"),
        version(),
        vec![app],
        vec![dep("a", "../a"), dep("b", "../b")],
    )
    .unwrap();
    graph_with(
        vec![
            make_pkg("a", "/abs/a", library("a", a), vec![]),
            make_pkg("b", "/abs/b", library("b", b), vec![]),
            make_pkg("app", "/abs/app", app_pkg, vec![0, 1]),
        ],
        vec![2],
        Some(2),
    )
}

#[test]
fn conflicting_interface_defines_name_both_paths() {
    let tc = toolchain_with_cc();
    let graph = diamond_with_defines(&["MODE=1"], &["EXTRA", "MODE=2"], &[]);
    let bg = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();
    let err = crate::validate_planned_standards(&bg).unwrap_err();
    let BuildError::PlannedStandard(PlannedStandardError::ConflictingInterfaceDefines {
        target,
        name,
        first,
        second,
    }) = err
    else {
        panic!("expected a definition conflict, got {err:?}");
    };
    assert_eq!(
        (
            target.as_str(),
            name.as_str(),
            first.as_str(),
            second.as_str()
        ),
        (
            "app:app",
            "MODE",
            "`MODE=2` from app:app -> b:b",
            "`MODE=1` from app:app -> a:a"
        )
    );

    // Agreeing definitions are one definition, `MODE` meaning `MODE=1`.
    let graph = diamond_with_defines(&["MODE"], &["MODE=1"], &[]);
    let bg = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();
    crate::validate_planned_standards(&bg).unwrap();
    let app = &compile_for(&bg, "main.c").arguments;
    assert_eq!(app.defines, ["MODE=1"]);
    // Siblings keep the walk's existing search order, last `deps`
    // entry first.
    assert_eq!(
        app.include_dirs,
        [
            Utf8PathBuf::from("/abs/b/include"),
            Utf8PathBuf::from("/abs/a/include"),
        ]
    );
}

#[test]
fn conflicting_interface_defines_escape_their_values() {
    let tc = toolchain_with_cc();
    let graph = diamond_with_defines(&["MODE=\u{202e}1"], &["MODE"], &[]);
    let bg = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();
    let err = crate::validate_planned_standards(&bg).unwrap_err();
    let message = err.to_string();
    assert!(message.contains("MODE=\\u{202e}1"), "{message}");
    assert!(!message.contains('\u{202e}'), "{message}");
}

/// A dependency's `[target.'cfg(...)'.interface-defines]` list reaches
/// a consumer's compile only on a platform its condition matches, and
/// overrides the unconditional value of the same macro there.
#[test]
fn conditional_interface_defines_reach_consumers_on_a_matching_platform() {
    let tc = toolchain_with_cc();
    let mut graph = diamond_with_defines(&["A_API", "LEVEL=1"], &[], &[]);
    graph.packages[0].package.targets[0]
        .conditional_interface_defines
        .push(cabin_core::ConditionalInterfaceDefines {
            condition: cabin_core::Condition::parse_cfg(r#"cfg(family = "windows")"#).unwrap(),
            defines: vec!["WIN32".to_owned(), "LEVEL=2".to_owned()],
        });
    for (family, expected) in [
        ("unix", &["A_API", "LEVEL=1"][..]),
        ("windows", &["A_API", "LEVEL=2", "WIN32"]),
    ] {
        let mut request = plan_request(&graph, &tc, "/abs/build");
        request.platform.family = family.to_owned();
        let bg = plan(&request).unwrap();
        crate::validate_planned_standards(&bg).unwrap();
        assert_eq!(
            compile_for(&bg, "main.c").arguments.defines,
            expected,
            "{family}"
        );
    }
}

/// A conflict inside a dependency's compiles gates building it, not
/// `cabin check` of a package that sees neither definition.
#[test]
fn check_prunes_a_dependency_definition_conflict() {
    let tc = toolchain_with_cc();
    let library = |name: &str, deps: &[&str], defines: &[&str]| {
        let mut lib = target(name, TargetKind::Library, &["src/lib.c"], deps);
        lib.interface_defines = defines.iter().map(|d| (*d).to_owned()).collect();
        let deps = deps.iter().map(|d| dep(d, &format!("../{d}"))).collect();
        Package::new(pkg_name(name), version(), vec![lib], deps).unwrap()
    };
    let top = Package::new(
        pkg_name("top"),
        version(),
        vec![target(
            "top",
            TargetKind::Executable,
            &["src/top.c"],
            &["mid"],
        )],
        vec![dep("mid", "../mid")],
    )
    .unwrap();
    let graph = graph_with(
        vec![
            make_pkg("a", "/abs/a", library("a", &[], &["MODE=1"]), vec![]),
            make_pkg("b", "/abs/b", library("b", &[], &["MODE=2"]), vec![]),
            make_pkg(
                "mid",
                "/abs/mid",
                library("mid", &["a", "b"], &[]),
                vec![0, 1],
            ),
            make_pkg("top", "/abs/top", top, vec![2]),
        ],
        vec![3],
        Some(3),
    );

    let bg = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();
    let err = crate::validate_planned_standards(&bg).unwrap_err();
    assert_matches!(
        &err,
        BuildError::PlannedStandard(PlannedStandardError::ConflictingInterfaceDefines { target, .. }) if target == "mid:mid",
        "{err}"
    );
    let checked = crate::into_check_graph(bg, &[PathBuf::from("/abs/build/dev/packages/top")]);
    crate::validate_planned_standards(&checked).unwrap();

    // A check does compile a dependency's module sources.
    let mut graph = graph;
    let mid = &mut graph.packages[2].package.targets[0];
    mid.sources.push(Utf8PathBuf::from("src/m.cppm"));
    let cxx20 = cabin_core::StandardDeclaration::Declared(cabin_core::CxxStandard::Cxx20);
    mid.language.cxx_standard = Some(cxx20);
    let checked = |graph: &PackageGraph| {
        let mut req = plan_request(graph, &tc, "/abs/build");
        req.modules = Ok(cabin_driver::ModuleSupport {
            format: cabin_driver::ModuleFormat::Clang,
            scanner: None,
            scan_compiler: None,
        });
        let bg = plan(&req).unwrap();
        crate::validate_planned_standards(&bg).unwrap_err();
        let checked = crate::into_check_graph(bg, &[PathBuf::from("/abs/build/dev/packages/top")]);
        crate::validate_planned_standards(&checked)
    };
    checked(&graph).unwrap_err();

    // But not its C source, which alone sees libraries that are not
    // offered to C++; the module alone sees those not offered to C.
    for (source, seen_by_module) in [("src/lib.c", false), ("src/lib.cc", true)] {
        let mut graph = graph.clone();
        for library in &mut graph.packages[..2] {
            let library = &mut library.package.targets[0];
            library.sources = vec![source.into()];
            library.language.cxx_standard = Some(cxx20);
            if !seen_by_module {
                library.language.interface_cxx_standard = Some(StandardDeclaration::Declared(
                    cabin_core::InterfaceRequirement::None,
                ));
            }
        }
        assert_eq!(checked(&graph).is_err(), seen_by_module, "{source}");
    }

    // The private provider keeps the C++ mode of an otherwise
    // pruned dependency even without a user-authored module.
    let mid = &mut graph.packages[2].package.targets[0];
    mid.sources[1] = "src/use.cc".into();
    mid.language.import_std = true;
    let a = &mut graph.packages[0].package.targets[0];
    a.interface_defines.clear();
    a.language.cxx_standard = Some(cabin_core::StandardDeclaration::Declared(
        cabin_core::CxxStandard::Cxx23,
    ));
    assert_matches!(
        plan(&plan_request(&graph, &tc, "/abs/build")),
        Err(BuildError::PlannedStandard(
            PlannedStandardError::IncompatibleLanguageStandard(error)
        )) if error.consumer == "mid:mid" && error.language == "C++"
    );

    // Nor does a check gate on a selected target's assembly, which it
    // never assembles.
    let mut graph = diamond_with_defines(&["MODE=1"], &["MODE=2"], &[]);
    graph.packages[2].package.targets[0].sources = vec![Utf8PathBuf::from("src/start.S")];
    let bg = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();
    crate::validate_planned_standards(&bg).unwrap_err();
    let checked = crate::into_check_graph(bg, &[PathBuf::from("/abs/build/dev/packages/app")]);
    crate::validate_planned_standards(&checked).unwrap();
}

#[test]
fn own_defines_override_an_incoming_interface_define() {
    let tc = toolchain_with_cc();
    let graph = diamond_with_defines(&["MODE=1", "EXTRA"], &[], &["MODE=3"]);
    let bg = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();
    let app = &compile_for(&bg, "main.c").arguments;
    assert_eq!(app.defines, ["MODE=3", "EXTRA"]);
}

#[test]
fn a_target_define_overrides_the_package_definition_of_the_same_macro() {
    let tc = toolchain_with_cc();
    let graph = diamond_with_defines(&[], &[], &["LEVEL=1"]);
    let flags = HashMap::from([(
        2,
        ResolvedProfileFlags {
            defines: vec!["LEVEL=2".to_owned(), "MODE".to_owned()],
            ..Default::default()
        },
    )]);
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.build_flags = &flags;
    let bg = plan(&req).unwrap();
    let app = &compile_for(&bg, "main.c").arguments;
    assert_eq!(app.defines, ["LEVEL=1", "MODE"]);
}

// -----------------------------------------------------------------
// required-features gating.
// -----------------------------------------------------------------

/// A package whose `[features]` table declares `features` (no
/// implications), for targets carrying `required-features`.
fn package_with_features(
    name: &str,
    targets: Vec<CoreTarget>,
    dependencies: Vec<Dependency>,
    features: &[&str],
) -> Package {
    let features = cabin_core::Features {
        features: features
            .iter()
            .map(|f| ((*f).to_owned(), Vec::new()))
            .collect(),
        ..cabin_core::Features::default()
    };
    Package::with_config(cabin_core::PackageConfigInput {
        name: pkg_name(name),
        version: version(),
        targets,
        dependencies,
        features,
    })
    .unwrap()
}

fn gated_target(
    name: &str,
    kind: TargetKind,
    sources: &[&str],
    deps: &[&str],
    required: &[&str],
) -> CoreTarget {
    let mut t = target(name, kind, sources, deps);
    t.required_features = required.iter().map(|f| (*f).to_owned()).collect();
    t
}

/// `demo` with an ungated `core` library and a `tls` library gated
/// on the `ssl` feature.
fn gated_single_package_graph() -> PackageGraph {
    let package = package_with_features(
        "demo",
        vec![
            target("core", TargetKind::Library, &["src/core.cc"], &[]),
            gated_target("tls", TargetKind::Library, &["src/tls.cc"], &[], &["ssl"]),
        ],
        Vec::new(),
        &["ssl"],
    );
    single_package_graph(package, "/abs/demo")
}

fn enabled(pairs: &[(usize, &[&str])]) -> HashMap<usize, BTreeSet<String>> {
    pairs
        .iter()
        .map(|(idx, names)| {
            (
                *idx,
                names
                    .iter()
                    .map(|n| (*n).to_owned())
                    .collect::<BTreeSet<_>>(),
            )
        })
        .collect()
}

#[test]
fn default_selection_skips_target_with_unmet_required_features() {
    let graph = gated_single_package_graph();
    let tc = toolchain();
    let bg = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();
    let outputs: Vec<String> = bg.default_outputs.iter().map(ToString::to_string).collect();
    assert!(
        outputs.iter().any(|o| o.contains("libcore.a")),
        "ungated library must build: {outputs:?}"
    );
    assert!(
        !outputs.iter().any(|o| o.contains("libtls.a")),
        "feature-gated library must be skipped: {outputs:?}"
    );
}

#[test]
fn default_selection_builds_gated_target_when_feature_enabled() {
    let graph = gated_single_package_graph();
    let tc = toolchain();
    let features = enabled(&[(0, &["ssl"])]);
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.enabled_features = Some(&features);
    let bg = plan(&req).unwrap();
    assert!(
        bg.default_outputs
            .iter()
            .any(|o| o.as_str().contains("libtls.a")),
        "gated library must build once its required features are enabled"
    );
}

#[test]
fn explicit_selector_on_gated_target_is_a_hard_error() {
    let graph = gated_single_package_graph();
    let tc = toolchain();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.selected = Some(vec![ManifestTargetSelector::parse("tls")]);
    let err = plan(&req).unwrap_err();
    match &err {
        BuildError::TargetRequiresFeatures {
            target,
            package,
            missing,
        } => {
            assert_eq!(target, "demo:tls");
            assert_eq!(package, "demo");
            assert_eq!(missing, &["ssl".to_owned()]);
        }
        other => panic!("expected TargetRequiresFeatures, got {other:?}"),
    }
    assert!(
        err.to_string().contains("--features ssl"),
        "help must name the flag: {err}"
    );
}

#[test]
fn same_package_dep_on_gated_target_errors_with_features_help() {
    let package = package_with_features(
        "demo",
        vec![
            gated_target("tls", TargetKind::Library, &["src/tls.cc"], &[], &["ssl"]),
            target("app", TargetKind::Executable, &["src/main.cc"], &["tls"]),
        ],
        Vec::new(),
        &["ssl"],
    );
    let graph = single_package_graph(package, "/abs/demo");
    let tc = toolchain();
    let err = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap_err();
    match &err {
        BuildError::TargetDepRequiresFeatures {
            consumer,
            dep_target,
            missing,
            fix,
            ..
        } => {
            assert_eq!(consumer, "demo:app");
            assert_eq!(dep_target, "demo:tls");
            assert_eq!(missing, &["ssl".to_owned()]);
            // `demo` is the selected root, so CLI selection applies.
            assert_eq!(*fix, crate::FeatureGateFix::RootSelection);
        }
        other => panic!("expected TargetDepRequiresFeatures, got {other:?}"),
    }
    assert!(
        err.to_string().contains("--features ssl"),
        "same-package help must name the flag: {err}"
    );
}

#[test]
fn cross_package_dep_on_gated_target_errors_with_edge_help() {
    let foo = package_with_features(
        "foo",
        vec![gated_target(
            "tls",
            TargetKind::Library,
            &["src/tls.cc"],
            &[],
            &["ssl"],
        )],
        Vec::new(),
        &["ssl"],
    );
    let app = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            &["foo:tls"],
        )],
        vec![dep("foo", "../foo")],
    )
    .unwrap();
    let foo_pkg = make_pkg("foo", "/abs/foo", foo, vec![]);
    let app_pkg = make_pkg("app", "/abs/app", app, vec![0]);
    let graph = graph_with(vec![foo_pkg, app_pkg], vec![1], Some(1));
    let tc = toolchain();
    let err = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap_err();
    match &err {
        BuildError::TargetDepRequiresFeatures {
            consumer,
            dep_target,
            dep_package,
            missing,
            fix,
        } => {
            assert_eq!(consumer, "app:app");
            assert_eq!(dep_target, "foo:tls");
            assert_eq!(dep_package, "foo");
            assert_eq!(missing, &["ssl".to_owned()]);
            assert_eq!(*fix, crate::FeatureGateFix::DependencyEdge);
        }
        other => panic!("expected TargetDepRequiresFeatures, got {other:?}"),
    }
    let rendered = err.to_string();
    assert!(
        rendered.contains("features = [\"ssl\"]"),
        "cross-package help must show the edge syntax: {rendered}"
    );
}

#[test]
fn dev_edge_dep_on_gated_target_points_help_at_dev_dependencies() {
    // A test target reaching a gated target through an activated
    // `[dev-dependencies]` edge must be told to add the feature
    // request on that edge - not to promote the dep to
    // `[dependencies]`.
    let kit = package_with_features(
        "kit",
        vec![gated_target(
            "tls",
            TargetKind::Library,
            &["src/tls.cc"],
            &[],
            &["ssl"],
        )],
        Vec::new(),
        &["ssl"],
    );
    let mut dev = dep("kit", "../kit");
    dev.kind = cabin_core::DependencyKind::Dev;
    let app = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "consumer",
            TargetKind::Test,
            &["src/consumer.cc"],
            &["kit:tls"],
        )],
        vec![dev],
    )
    .unwrap();
    let kit_pkg = make_pkg("kit", "/abs/kit", kit, vec![]);
    let mut app_pkg = make_pkg("app", "/abs/app", app, vec![0]);
    for edge in &mut app_pkg.deps {
        edge.kind = cabin_core::DependencyKind::Dev;
    }
    let graph = graph_with(vec![kit_pkg, app_pkg], vec![1], Some(1));
    let tc = toolchain();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.selected = Some(vec![ManifestTargetSelector::parse("consumer")]);
    let err = plan(&req).unwrap_err();
    assert_matches!(
        err,
        BuildError::TargetDepRequiresFeatures {
            fix: crate::FeatureGateFix::DevDependencyEdge,
            ..
        },
        "expected a dev-edge diagnostic, got {err:?}"
    );
    let rendered = err.to_string();
    assert!(
        rendered.contains("`[dev-dependencies]`"),
        "help must point at the dev edge: {rendered}"
    );
}

#[test]
fn cross_package_dep_on_gated_target_builds_when_feature_enabled() {
    let foo = package_with_features(
        "foo",
        vec![gated_target(
            "tls",
            TargetKind::Library,
            &["src/tls.cc"],
            &[],
            &["ssl"],
        )],
        Vec::new(),
        &["ssl"],
    );
    let app = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            &["foo:tls"],
        )],
        vec![dep("foo", "../foo")],
    )
    .unwrap();
    let foo_pkg = make_pkg("foo", "/abs/foo", foo, vec![]);
    let app_pkg = make_pkg("app", "/abs/app", app, vec![0]);
    let graph = graph_with(vec![foo_pkg, app_pkg], vec![1], Some(1));
    let tc = toolchain();
    let features = enabled(&[(0, &["ssl"])]);
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.enabled_features = Some(&features);
    let bg = plan(&req).unwrap();
    let link = link_action(&bg);
    assert!(
        link.inputs
            .contains(&Utf8PathBuf::from("/abs/build/dev/packages/foo/libtls.a")),
        "enabled feature must let the gated dep link: {:?}",
        link.inputs
    );
}

#[test]
fn bare_dep_with_gated_libraries_means_the_only_ungated_one() {
    // Plans an app whose `deps` entry is a bare `foo`, a package with
    // the given libraries, each with whether the `ssl` feature gates
    // it.
    let plan_app = |libraries: &[(&str, bool)], features: &[&str]| {
        let library = |&(name, gated): &(&str, bool)| {
            let required: &[&str] = if gated { &["ssl"] } else { &[] };
            gated_target(name, TargetKind::Library, &["src/lib.cc"], &[], required)
        };
        let targets = libraries.iter().map(library).collect();
        let foo = package_with_features("foo", targets, Vec::new(), &["ssl"]);
        let app = target("app", TargetKind::Executable, &["src/main.cc"], &["foo"]);
        let app = Package::new(
            pkg_name("app"),
            version(),
            vec![app],
            vec![dep("foo", "../foo")],
        )
        .unwrap();
        let foo_pkg = make_pkg("foo", "/abs/foo", foo, vec![]);
        let app_pkg = make_pkg("app", "/abs/app", app, vec![0]);
        let graph = graph_with(vec![foo_pkg, app_pkg], vec![1], Some(1));
        let (tc, features) = (toolchain(), enabled(&[(0, features)]));
        let mut req = plan_request(&graph, &tc, "/abs/build");
        req.enabled_features = Some(&features);
        plan(&req)
    };
    let archive =
        |name: &str| Utf8PathBuf::from("/abs/build/dev/packages/foo").join(format!("lib{name}.a"));

    // Enabling the feature must not change what the entry means.
    for features in [&[][..], &["ssl"]] {
        for libraries in [
            &[("http", false), ("tls", true)][..],
            &[("dtls", true), ("http", false), ("tls", true)],
        ] {
            let graph = plan_app(libraries, features).unwrap();
            let inputs = &link_action(&graph).inputs;
            assert!(inputs.contains(&archive("http")), "{inputs:?}");
            assert!(!inputs.contains(&archive("tls")), "{inputs:?}");
        }

        let two_ungated = &[("http", false), ("quic", false), ("tls", true)];
        assert_matches!(
            plan_app(two_ungated, features),
            Err(BuildError::AmbiguousLibraryTargetInDependency { .. })
        );
        let all_gated = &[("dtls", true), ("tls", true)];
        assert_matches!(
            plan_app(all_gated, features),
            Err(BuildError::AmbiguousLibraryTargetInDependency { .. })
        );
    }

    // The only library is the one meant, gated or not.
    let gated_only = &[("tls", true)];
    assert_matches!(
        plan_app(gated_only, &[]),
        Err(BuildError::TargetDepRequiresFeatures { .. })
    );
    let graph = plan_app(gated_only, &["ssl"]).unwrap();
    assert!(link_action(&graph).inputs.contains(&archive("tls")));
}

#[test]
fn transitive_gate_inside_dependency_points_help_upstream() {
    // app -> foo:api (ungated) -> foo:tls (gated).  `foo` is not a
    // selected root, so `--features` on the CLI cannot enable its
    // feature; the help must point at the dependency edge that
    // makes `foo` available instead.
    let foo = package_with_features(
        "foo",
        vec![
            {
                let mut api = target("api", TargetKind::Library, &["src/api.cc"], &["tls"]);
                api.deps = vec![cabin_core::TargetDep::private("tls")];
                api
            },
            gated_target("tls", TargetKind::Library, &["src/tls.cc"], &[], &["ssl"]),
        ],
        Vec::new(),
        &["ssl"],
    );
    let app = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            &["foo:api"],
        )],
        vec![dep("foo", "../foo")],
    )
    .unwrap();
    let foo_pkg = make_pkg("foo", "/abs/foo", foo, vec![]);
    let app_pkg = make_pkg("app", "/abs/app", app, vec![0]);
    let graph = graph_with(vec![foo_pkg, app_pkg], vec![1], Some(1));
    let tc = toolchain();
    let err = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap_err();
    assert_matches!(
        &err,
        BuildError::TargetDepRequiresFeatures {
            fix: crate::FeatureGateFix::UpstreamEdge,
            ..
        },
        "expected an upstream-edge diagnostic, got {err:?}"
    );
    let rendered = err.to_string();
    assert!(
        !rendered.contains("--features"),
        "CLI selection cannot enable a non-root package's feature: {rendered}"
    );
    assert!(
        rendered.contains("features = [\"ssl\"]"),
        "help must show the edge request: {rendered}"
    );
}

#[test]
fn all_gated_default_selection_reports_actionable_error() {
    let package = package_with_features(
        "demo",
        vec![gated_target(
            "tls",
            TargetKind::Library,
            &["src/tls.cc"],
            &[],
            &["ssl"],
        )],
        Vec::new(),
        &["ssl"],
    );
    let graph = single_package_graph(package, "/abs/demo");
    let tc = toolchain();
    let err = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap_err();
    match &err {
        BuildError::AllDefaultTargetsRequireFeatures {
            gated,
            build_context: false,
        } => {
            assert_eq!(gated.len(), 1);
            assert_eq!(gated[0].0, "demo:tls");
            assert_eq!(gated[0].1, vec!["ssl".to_owned()]);
        }
        other => panic!("expected AllDefaultTargetsRequireFeatures, got {other:?}"),
    }
    assert!(
        err.to_string().contains("--features"),
        "all-gated error must point at feature selection: {err}"
    );
}

#[test]
fn selector_required_features_met_matches_gating() {
    let graph = gated_single_package_graph();
    let sel = ManifestTargetSelector {
        package: Some("demo".to_owned()),
        name: "tls".to_owned(),
    };
    assert!(!selector_required_features_met(
        &sel,
        &graph,
        &HashMap::new()
    ));
    assert!(selector_required_features_met(
        &sel,
        &graph,
        &enabled(&[(0, &["ssl"])])
    ));
    // Unknown selectors stay `true`: resolution errors are plan()'s.
    let unknown = ManifestTargetSelector {
        package: Some("nope".to_owned()),
        name: "tls".to_owned(),
    };
    assert!(selector_required_features_met(
        &unknown,
        &graph,
        &HashMap::new()
    ));
}

// -----------------------------------------------------------------
// dev-dependency edge visibility.
// -----------------------------------------------------------------

/// Two-package fixture for dev-dependency resolution: `app`
/// declares `gtestish` under `[dev-dependencies]` and a `consumer`
/// target of the given kind referencing it via `dep_ref`.  The
/// graph edge is present only when `edge_active` - mirroring the
/// loader, which materializes dev edges only when the invocation
/// activates them (`cabin test` for the selected packages).
fn dev_dep_graph(consumer_kind: TargetKind, dep_ref: &str, edge_active: bool) -> PackageGraph {
    let gtestish = Package::new(
        pkg_name("gtestish"),
        version(),
        vec![target(
            "gtestish",
            TargetKind::Library,
            &["src/lib.cc"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap();
    let mut dev = dep("gtestish", "../gtestish");
    dev.kind = cabin_core::DependencyKind::Dev;
    let app = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "consumer",
            consumer_kind,
            &["src/consumer.cc"],
            &[dep_ref],
        )],
        vec![dev],
    )
    .unwrap();
    let gtestish_pkg = make_pkg("gtestish", "/abs/gtestish", gtestish, vec![]);
    let mut app_pkg = make_pkg(
        "app",
        "/abs/app",
        app,
        if edge_active { vec![0] } else { vec![] },
    );
    for edge in &mut app_pkg.deps {
        edge.kind = cabin_core::DependencyKind::Dev;
    }
    graph_with(vec![gtestish_pkg, app_pkg], vec![1], Some(1))
}

/// Plan the fixture's `consumer` target explicitly (dev-only kinds
/// are outside the default selection).
fn plan_dev_dep_consumer(graph: &PackageGraph) -> Result<BuildGraph, BuildError> {
    let tc = toolchain();
    let mut req = plan_request(graph, &tc, "/abs/build");
    req.selected = Some(vec![ManifestTargetSelector::parse("consumer")]);
    plan(&req)
}

#[test]
fn test_target_links_activated_dev_dependency_edge() {
    let graph = dev_dep_graph(TargetKind::Test, "gtestish", true);
    let bg = plan_dev_dep_consumer(&graph).unwrap();
    let link = link_action(&bg);
    assert!(
        link.inputs.contains(&Utf8PathBuf::from(
            "/abs/build/dev/packages/gtestish/libgtestish.a"
        )),
        "test executable must link the dev dependency's archive: {:?}",
        link.inputs
    );
}

#[test]
fn example_target_links_activated_dev_dependency_edge() {
    let graph = dev_dep_graph(TargetKind::Example, "gtestish", true);
    plan_dev_dep_consumer(&graph).expect("example targets share the dev-only dep policy");
}

#[test]
fn qualified_selector_resolves_activated_dev_dependency_edge() {
    let graph = dev_dep_graph(TargetKind::Test, "gtestish:gtestish", true);
    plan_dev_dep_consumer(&graph).expect("qualified selector must see the dev edge");
}

#[test]
fn ordinary_target_cannot_link_dev_dependency_edge() {
    // Even with the dev edge activated in the graph (as under
    // `cabin test`), a non-dev-only target must not resolve
    // through it: a library or executable linking a dev dep would
    // build differently under `cabin test` than under `cabin
    // build`.
    let graph = dev_dep_graph(TargetKind::Executable, "gtestish", true);
    let err = plan_dev_dep_consumer(&graph).unwrap_err();
    assert_matches!(
        err,
        BuildError::DevDependencyNotActive { ref dep, ref package } if dep == "gtestish" && package == "app",
        "expected DevDependencyNotActive, got {err:?}"
    );
}

#[test]
fn ordinary_target_cannot_link_dev_dependency_through_tests_or_examples() {
    let tc = toolchain_with_cc();
    for (kind, reference) in [
        (TargetKind::Test, "gtestish"),
        (TargetKind::Example, "gtestish:gtestish"),
    ] {
        let mut graph = dev_dep_graph(kind, reference, true);
        graph.packages[1].package.targets.extend([
            target("suite", TargetKind::Test, &["suite.cc"], &["consumer"]),
            target("program", TargetKind::Executable, &["main.c"], &["suite"]),
            target("outer", TargetKind::Test, &["outer.c"], &["program"]),
        ]);
        let plan_of = |graph: &PackageGraph, names: &[&str]| {
            let mut req = plan_request(graph, &tc, "/abs/build");
            req.selected = Some(
                names
                    .iter()
                    .map(|n| ManifestTargetSelector::parse(n))
                    .collect(),
            );
            plan(&req)
        };
        let links = |bg: &BuildGraph, name: &str| {
            bg.actions.iter().any(|action| {
                matches!(action, BuildAction::Link(link) if link.output.ends_with(name)
                    && link.inputs.iter().any(|input| input.ends_with("libgtestish.a")))
            })
        };

        assert!(links(&plan_of(&graph, &["suite"]).unwrap(), "suite"));
        // The last selection reaches `program` through a test alone.
        for names in [&["suite", "program"][..], &["program", "suite"], &["outer"]] {
            assert_matches!(plan_of(&graph, names),
                Err(BuildError::DevDependencyNotActive { dep, package })
                    if dep == "gtestish" && package == "app");
        }

        // A regular dependency links into both.
        let mut normal = graph.packages[1].deps[0].clone();
        normal.kind = cabin_core::DependencyKind::Normal;
        graph.packages[1].deps.push(normal);
        let bg = plan_of(&graph, &["suite", "program"]).unwrap();
        assert!(links(&bg, "suite") && links(&bg, "program"));
    }
}

#[test]
fn dev_dependency_without_activated_edge_diagnoses() {
    // The declaration exists but no edge was materialized - the
    // ordinary `cabin build` policy.  The failure must name the
    // dev-dependency policy instead of a generic unknown-target
    // reference.
    let graph = dev_dep_graph(TargetKind::Test, "gtestish", false);
    let err = plan_dev_dep_consumer(&graph).unwrap_err();
    assert_matches!(
        err,
        BuildError::DevDependencyNotActive { ref dep, ref package } if dep == "gtestish" && package == "app",
        "expected DevDependencyNotActive, got {err:?}"
    );
}

#[test]
fn qualified_dev_dependency_without_activated_edge_diagnoses() {
    let graph = dev_dep_graph(TargetKind::Test, "gtestish:gtestish", false);
    let err = plan_dev_dep_consumer(&graph).unwrap_err();
    assert_matches!(
        err,
        BuildError::DevDependencyNotActive { ref dep, .. } if dep == "gtestish",
        "expected DevDependencyNotActive, got {err:?}"
    );
}

/// Two-package fixture for the include-provenance tests: local `app`
/// (executable) depends on `greet` (library with an `include` dir),
/// with greet's provenance set by the caller.
fn provenance_graph(greet_kind: PackageKind) -> PackageGraph {
    let greet_proj = Package::new(
        pkg_name("greet"),
        version(),
        vec![target_with_includes(
            "greet",
            TargetKind::Library,
            &["src/greet.cc"],
            &["include"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap();
    let app_proj = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            &["greet"],
        )],
        vec![dep("greet", "../greet")],
    )
    .unwrap();
    let mut greet_pkg = make_pkg("greet", "/abs/greet", greet_proj, vec![]);
    greet_pkg.kind = greet_kind;
    let app_pkg = make_pkg("app", "/abs/app", app_proj, vec![0]);
    graph_with(vec![greet_pkg, app_pkg], vec![1], Some(1))
}

/// The compile action whose object path contains `marker`
/// (separator-normalized for Windows object paths).
fn compile_for<'a>(bg: &'a BuildGraph, marker: &str) -> &'a CompileAction {
    compile_actions(bg)
        .into_iter()
        .find(|c| c.object.as_str().replace('\\', "/").contains(marker))
        .expect("compile action present")
}

fn plan_provenance_graph(
    graph: &PackageGraph,
    dialect: Dialect,
    msvc_external_includes: bool,
) -> BuildGraph {
    let tc = toolchain();
    let mut req = plan_request(graph, &tc, "/abs/build");
    req.dialect = dialect;
    req.msvc_external_includes = msvc_external_includes;
    plan(&req).unwrap()
}

#[test]
fn registry_dep_include_dirs_become_system_includes() {
    // greet is an extracted registry archive: third-party code whose
    // headers the user cannot fix, so its include dir routes to the
    // system bucket (`-isystem`) on the consumer's compiles.
    let graph = provenance_graph(PackageKind::Registry);
    let bg = plan_provenance_graph(&graph, Dialect::GnuLike, true);

    let app_compile = compile_for(&bg, "/app/");
    let greet_include = Utf8PathBuf::from("/abs/greet/include");
    assert!(
        app_compile
            .arguments
            .system_include_dirs
            .contains(&greet_include)
    );
    assert!(!app_compile.arguments.include_dirs.contains(&greet_include));

    // Building greet itself keeps its own headers as user includes:
    // a package always sees its own code under `-I`.
    let greet_compile = compile_for(&bg, "/greet/");
    assert!(
        greet_compile
            .arguments
            .include_dirs
            .contains(&greet_include)
    );
    assert!(greet_compile.arguments.system_include_dirs.is_empty());

    // The compile database spells the system bucket as `-isystem`.
    let cc = bg
        .compile_commands
        .iter()
        .find(|c| c.output.as_str().replace('\\', "/").contains("/app/"))
        .expect("app compile command present");
    let isystem = cc
        .arguments
        .iter()
        .position(|a| a == "-isystem")
        .expect("-isystem present");
    // Normalize separators: the planner joins include dirs with `\`
    // on Windows.
    assert_eq!(
        cc.arguments[isystem + 1].replace('\\', "/"),
        "/abs/greet/include"
    );
}

#[test]
fn registry_dep_include_dir_shadowing_a_standard_header_is_refused() {
    let tmp = assert_fs::TempDir::new().unwrap();
    let plan_with = |kind, allow: &[&str]| {
        let mut graph = provenance_graph(kind);
        graph.packages[0].manifest_dir = tmp.path().to_path_buf();
        graph.root_settings.allow_standard_header_shadowing =
            allow.iter().map(|name| pkg_name(name)).collect();
        let tc = toolchain();
        plan(&plan_request(&graph, &tc, "/abs/build")).map(|_| ())
    };
    // Compilers skip a directory named like a header.
    std::fs::create_dir_all(tmp.path().join("include/vector")).unwrap();
    plan_with(PackageKind::Registry, &[]).unwrap();

    // A case-insensitive file system opens `VERSION` for `<version>`.
    std::fs::write(tmp.path().join("include/VERSION"), "1.0\n").unwrap();
    match plan_with(PackageKind::Registry, &[]) {
        Err(BuildError::StandardHeaderShadowing {
            package,
            target,
            include_dir,
            path,
            header,
            case_folded,
        }) => {
            assert_eq!(package, "greet");
            assert_eq!(target, "greet");
            assert_eq!(include_dir, "include");
            assert_eq!(path.file_name(), Some("VERSION"));
            assert_eq!(header, "version");
            assert!(case_folded);
        }
        other => panic!("expected StandardHeaderShadowing, got {other:?}"),
    }
    // Only the root manifest's allow list lifts it, and the user's
    // own (local) packages are never checked.
    plan_with(PackageKind::Registry, &["greet"]).unwrap();
    plan_with(PackageKind::Local, &[]).unwrap();
}

#[test]
fn a_registry_package_has_only_ascii_names_for_gnu_tools_on_windows() {
    type Change = fn(&mut Package);
    let changes: [Change; 7] = [
        |package| package.targets[0].sources = vec!["src/gr\u{fc}n.cc".into()],
        |package| {
            package.targets[0].conditional_sources = vec![cabin_core::ConditionalSources {
                condition: cabin_core::Condition::parse_cfg(r#"cfg(os = "windows")"#).unwrap(),
                sources: vec!["src/gr\u{fc}n.cc".into()],
            }];
        },
        |package| package.targets[0].include_dirs = vec!["gr\u{fc}n".into()],
        |package| package.targets[0].defines = vec!["NAME=\"\u{ff02}\"".to_owned()],
        |package| package.targets[0].interface_defines = vec!["NAME=\u{3000}".to_owned()],
        |package| package.targets[0].pch.cxx = Some("gr\u{fc}n.h".into()),
        |package| package.build.general.defines = vec!["NAME=gr\u{fc}n".to_owned()],
    ];
    let scripts = [build_script(0, "build.cpp", &[])];
    let refused = |kind, dialect, change: Change| {
        let mut graph = provenance_graph(kind);
        change(&mut graph.packages[0].package);
        let tc = toolchain();
        let mut req = plan_request(&graph, &tc, "/abs/build");
        req.build_scripts = &scripts;
        req.dialect = dialect;
        match plan(&req) {
            Err(BuildError::NonAsciiNamesForGnuTools { target }) => {
                assert_eq!(target, "greet:greet");
                true
            }
            other => {
                other.unwrap();
                false
            }
        }
    };
    for change in changes {
        let mut package = provenance_graph(PackageKind::Registry)
            .packages
            .remove(0)
            .package;
        assert!(has_ascii_names(&package, &package.targets[0]));
        change(&mut package);
        assert!(!has_ascii_names(&package, &package.targets[0]));

        assert_eq!(
            refused(PackageKind::Registry, Dialect::GnuLike, change),
            cfg!(windows)
        );
        assert!(!refused(PackageKind::Registry, Dialect::Msvc, change));
        assert!(!refused(PackageKind::Local, Dialect::GnuLike, change));
    }
    assert!(!refused(PackageKind::Registry, Dialect::GnuLike, |_| ()));
}

#[test]
fn msvc_with_external_support_keeps_system_includes() {
    let graph = provenance_graph(PackageKind::Registry);
    let bg = plan_provenance_graph(&graph, Dialect::Msvc, true);
    let app_compile = compile_for(&bg, "/app/");
    assert!(
        app_compile
            .arguments
            .system_include_dirs
            .contains(&Utf8PathBuf::from("/abs/greet/include"))
    );
    let cc = bg
        .compile_commands
        .iter()
        .find(|c| c.output.as_str().replace('\\', "/").contains("/app/"))
        .expect("app compile command present");
    assert!(cc.arguments.iter().any(|a| a == "/external:W0"));
    let ext = cc
        .arguments
        .iter()
        .position(|a| a == "/external:I")
        .expect("/external:I present");
    // Normalize separators: the planner joins include dirs with `\`
    // on Windows.
    assert_eq!(
        cc.arguments[ext + 1].replace('\\', "/"),
        "/abs/greet/include"
    );
}

#[test]
fn msvc_without_external_support_collapses_system_includes() {
    // A `cl` older than VS2019 16.10 rejects `/external:I`, so the
    // planner falls back to spelling every dependency include dir as
    // a plain `/I`.
    let graph = provenance_graph(PackageKind::Registry);
    let bg = plan_provenance_graph(&graph, Dialect::Msvc, false);
    let app_compile = compile_for(&bg, "/app/");
    let greet_include = Utf8PathBuf::from("/abs/greet/include");
    assert!(app_compile.arguments.system_include_dirs.is_empty());
    assert!(app_compile.arguments.include_dirs.contains(&greet_include));
    let cc = bg
        .compile_commands
        .iter()
        .find(|c| c.output.as_str().replace('\\', "/").contains("/app/"))
        .expect("app compile command present");
    assert!(!cc.arguments.iter().any(|a| a.starts_with("/external:")));
}

#[test]
fn link_libs_propagate_to_consumer_link_after_archives() {
    // A library package declares `link-libs` (resolved into its
    // per-package build flags); an executable in another package
    // depends on it.  The library's system libraries must appear on
    // the *executable's* link line, emitted as `-l<name>` after the
    // library archive so GNU `ld`'s left-to-right resolution finds
    // them. macOS/libSystem resolves regardless of order, so this
    // plan-level assertion is what guards the ordering.
    let crypto_proj = Package::new(
        pkg_name("crypto"),
        version(),
        vec![target(
            "crypto",
            TargetKind::Library,
            &["src/crypto.c"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap();
    let app_proj = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.c"],
            &["crypto"],
        )],
        vec![dep("crypto", "../crypto")],
    )
    .unwrap();
    let crypto_pkg = make_pkg("crypto", "/abs/crypto", crypto_proj, vec![]);
    let app_pkg = make_pkg("app", "/abs/app", app_proj, vec![0]);
    let graph = graph_with(vec![crypto_pkg, app_pkg], vec![1], Some(1));
    let tc = toolchain_with_cc();

    // crypto (package index 0) requires `-lpthread -lm`.
    let mut build_flags: HashMap<usize, ResolvedProfileFlags> = HashMap::new();
    build_flags.insert(
        0,
        ResolvedProfileFlags {
            link_libs: vec!["pthread".to_owned(), "m".to_owned()],
            ..Default::default()
        },
    );

    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.build_flags = &build_flags;
    let bg = plan(&req).unwrap();

    let link = link_action(&bg);
    assert_eq!(
        link.link_libs,
        vec!["pthread".to_owned(), "m".to_owned()],
        "library link-libs propagate to the consumer link as bare names"
    );
    assert_eq!(
        link.arguments,
        ["-fno-lto"],
        "link-libs live in their own field, not in `arguments`"
    );

    // Order check on the fully lowered GNU argv: the archive input
    // must precede the `-l` flags the dialect layer spells.
    let argv = lowered(&BuildAction::Link(link.clone())).command;
    let archive_pos = argv
        .iter()
        .position(|a| a.replace('\\', "/").ends_with("/libcrypto.a"))
        .expect("crypto archive on link line");
    let lpthread_pos = argv
        .iter()
        .position(|a| a == "-lpthread")
        .expect("-lpthread on link line");
    assert!(
        archive_pos < lpthread_pos,
        "archive must precede -lpthread for GNU ld; argv = {argv:?}"
    );
}

/// `app` -> `a` and `app` -> `b`, with `a` -> `b` privately, planned
/// with the given per-package flags (`b` is package 0, `a` 1).
fn plan_link_diamond(
    b: ResolvedProfileFlags,
    a: ResolvedProfileFlags,
    os: &str,
) -> Result<BuildGraph, BuildError> {
    let app = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.c"],
            &["a", "b"],
        )],
        vec![dep("a", "../a"), dep("b", "../b")],
    )
    .unwrap();
    let graph = graph_with(
        vec![
            make_pkg("b", "/abs/b", edged_library("b", &[]), vec![]),
            make_pkg("a", "/abs/a", edged_library("a", &[("b", false)]), vec![0]),
            make_pkg("app", "/abs/app", app, vec![1, 0]),
        ],
        vec![2],
        Some(2),
    );
    let tc = toolchain_with_cc();
    let flags = HashMap::from([(0, b), (1, a)]);
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.build_flags = &flags;
    req.platform.os = os.to_owned();
    req.export = true;
    req.selected = Some(vec![
        ManifestTargetSelector::parse("app:app"),
        ManifestTargetSelector::parse("a:a"),
    ]);
    plan(&req)
}

fn link_libs(names: &[&str]) -> ResolvedProfileFlags {
    ResolvedProfileFlags {
        link_libs: names.iter().map(|n| (*n).to_owned()).collect(),
        ..Default::default()
    }
}

/// System libraries follow the link order, dependents first, even when
/// a sibling edge reaches the dependency first; a name two packages
/// list repeats, since a left-to-right linker needs it after both.
#[test]
fn link_libs_follow_link_order() {
    let bg = plan_link_diamond(link_libs(&["z", "x"]), link_libs(&["x", "y"]), "linux").unwrap();
    let link = link_action(&bg);
    let archives: Vec<_> = link.inputs.iter().filter_map(|p| p.file_name()).collect();
    assert_eq!(archives, ["main.c.o", "liba.a", "libb.a"]);
    assert_eq!(link.link_libs, ["x", "y", "z", "x"]);
}

/// A link's archive order is observable (the first archive defining a
/// symbol wins), so it is pinned: `app` -> [`a`, `b`], `a` -> [`c`, `d`],
/// `b` -> `c`. Siblings come in the reverse of their declared order
/// because the link order is a reverse postorder.
#[test]
fn link_archives_order_siblings_in_reverse_declared_order() {
    let app = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.c"],
            &["a", "b"],
        )],
        vec![dep("a", "../a"), dep("b", "../b")],
    )
    .unwrap();
    let graph = graph_with(
        vec![
            make_pkg("c", "/abs/c", edged_library("c", &[]), vec![]),
            make_pkg("d", "/abs/d", edged_library("d", &[]), vec![]),
            make_pkg(
                "a",
                "/abs/a",
                edged_library("a", &[("c", false), ("d", false)]),
                vec![0, 1],
            ),
            make_pkg("b", "/abs/b", edged_library("b", &[("c", false)]), vec![0]),
            make_pkg("app", "/abs/app", app, vec![2, 3]),
        ],
        vec![4],
        Some(4),
    );
    let tc = toolchain_with_cc();
    let bg = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();
    let link = link_action(&bg);
    let archives: Vec<_> = link.inputs.iter().filter_map(|p| p.file_name()).collect();
    assert_eq!(
        archives,
        ["main.c.o", "libb.a", "liba.a", "libd.a", "libc.a"]
    );
}

/// Apple's linker resolves archives in any order and warns on a
/// repeated `-l`, so its links name each library once.
#[test]
fn apple_links_name_each_library_once() {
    let bg = plan_link_diamond(link_libs(&["z", "x"]), link_libs(&["x", "y"]), "macos").unwrap();
    assert_eq!(link_action(&bg).link_libs, ["x", "y", "z"]);
}

/// A package's libraries follow every package its linked targets
/// depend on, even when another of its targets is reached first.
#[test]
fn link_libs_order_packages_by_their_linked_targets() {
    // `app` -> [`a`, `b:extra`]; `a` -> `b:core`.
    let mut a = target("a", TargetKind::Library, &["src/a.c"], &["b:core"]);
    a.deps[0].public = false;
    let a = Package::new(pkg_name("a"), version(), vec![a], vec![dep("b", "../b")]).unwrap();
    let b = Package::new(
        pkg_name("b"),
        version(),
        vec![
            target("core", TargetKind::Library, &["src/core.c"], &[]),
            target("extra", TargetKind::Library, &["src/extra.c"], &[]),
        ],
        Vec::new(),
    )
    .unwrap();
    let app = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.c"],
            &["a", "b:extra"],
        )],
        vec![dep("a", "../a"), dep("b", "../b")],
    )
    .unwrap();
    let graph = graph_with(
        vec![
            make_pkg("b", "/abs/b", b, vec![]),
            make_pkg("a", "/abs/a", a, vec![0]),
            make_pkg("app", "/abs/app", app, vec![1, 0]),
        ],
        vec![2],
        Some(2),
    );
    let tc = toolchain_with_cc();
    let flags = HashMap::from([(0, link_libs(&["crypto"])), (1, link_libs(&["ssl"]))]);
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.build_flags = &flags;
    let bg = plan(&req).unwrap();
    assert_eq!(link_action(&bg).link_libs, ["ssl", "crypto"]);
}

#[test]
fn frameworks_reach_apple_links_only() {
    let framework = || ResolvedProfileFlags {
        frameworks: vec!["CoreFoundation".to_owned()],
        ..Default::default()
    };
    let bg = plan_link_diamond(framework(), ResolvedProfileFlags::default(), "macos").unwrap();
    assert_eq!(link_action(&bg).frameworks, ["CoreFoundation"]);
    let bg = plan_link_diamond(framework(), ResolvedProfileFlags::default(), "linux").unwrap();
    assert!(link_action(&bg).frameworks.is_empty());
}

/// The linker links a framework weakly if one option asks for it, in
/// either order, so a link must not pass a weak one that a package needs.
#[test]
fn a_framework_is_weak_only_where_every_package_can_run_without_it() {
    let lists = |needed: &[&str], weak: &[&str]| ResolvedProfileFlags {
        frameworks: needed.iter().map(ToString::to_string).collect(),
        weak_frameworks: weak.iter().map(ToString::to_string).collect(),
        ..Default::default()
    };
    let one = lists(&["Cocoa"], &["Metal", "CoreHaptics", "Cocoa"]);
    let other = lists(&["Metal"], &["CoreHaptics"]);
    for (left, right) in [(&one, &other), (&other, &one)] {
        for os in ["macos", "ios"] {
            let bg = plan_link_diamond(left.clone(), right.clone(), os).unwrap();
            let link = link_action(&bg);
            let mut needed = link.frameworks.clone();
            needed.sort();
            assert_eq!(needed, ["Cocoa", "Metal"]);
            assert_eq!(link.weak_frameworks, ["CoreHaptics"]);
            // An installed library asks for what its own link would.
            let installed = &bg.exports[&("a".to_owned(), "a".to_owned())];
            assert_eq!(installed.frameworks, link.frameworks);
            assert_eq!(installed.weak_frameworks, link.weak_frameworks);
        }
        let bg = plan_link_diamond(left.clone(), right.clone(), "linux").unwrap();
        assert!(link_action(&bg).weak_frameworks.is_empty());
        let installed = &bg.exports[&("a".to_owned(), "a".to_owned())];
        assert!(installed.frameworks.is_empty() && installed.weak_frameworks.is_empty());
    }
}

/// Whether each link of `bg` loads Objective-C classes and categories from
/// the archives it takes, by its file.
fn objective_c_loads(bg: &BuildGraph) -> std::collections::BTreeMap<String, bool> {
    let links = bg.actions.iter().filter_map(|action| match action {
        BuildAction::Link(link) => Some(link),
        _ => None,
    });
    let loads = links.map(|link| {
        let flags = link.arguments.iter().filter(|flag| *flag == "-Wl,-ObjC");
        let count = flags.count();
        assert!(count <= 1, "{link:?}");
        (link.output.file_name().unwrap().to_owned(), count == 1)
    });
    loads.collect()
}

/// An Apple link that takes in an archive with Objective-C objects loads
/// them all, however far down its dependencies the archive is, and so does
/// the link of an installed library.  Its own objects need nothing.
#[test]
fn apple_links_load_objective_c_from_archives() {
    for (os, source, own, loads) in [
        ("macos", "src/view.m", "src/main.c", true),
        ("ios", "src/view.mm", "src/main.c", true),
        ("macos", "src/view.c", "src/main.m", false),
        ("linux", "src/view.m", "src/main.c", false),
    ] {
        let user = |name: &str, kind, deps: &[&str]| target(name, kind, &[own], deps);
        let package = Package::new(
            pkg_name("p"),
            version(),
            vec![
                target("view", TargetKind::Library, &["src/base.c", source], &[]),
                target("headers", TargetKind::HeaderOnly, &[], &["view"]),
                target("mid", TargetKind::Library, &["src/mid.c"], &["headers"]),
                user("app", TargetKind::Executable, &["mid"]),
                user("lib", TargetKind::SharedLibrary, &["mid"]),
                user("plug", TargetKind::Plugin, &["mid"]),
                user("alone", TargetKind::SharedLibrary, &[]),
                user("over-alone", TargetKind::Executable, &["alone"]),
            ],
            Vec::new(),
        );
        let graph = single_package_graph(package.unwrap(), "/abs/p");
        let tc = toolchain_with_cc();
        let mut req = plan_request(&graph, &tc, "/abs/build");
        req.platform.os = os.to_owned();
        req.export = true;
        let bg = plan(&req).unwrap();
        for (library, loads) in [
            ("view", loads),
            ("mid", loads),
            ("lib", false),
            ("alone", false),
        ] {
            let installed = &bg.exports[&("p".to_owned(), library.to_owned())];
            let argument = loads.then_some("-Wl,-ObjC");
            assert_eq!(installed.objective_c, argument, "{os} {source} {library}");
        }
        let links = objective_c_loads(&bg);
        assert_eq!(links.len(), 5);
        for (file, found) in links {
            let expected = loads && !file.contains("alone");
            assert_eq!(found, expected, "{os} {source} {file}");
        }
    }
}

/// The sources that count are those the target compiles: the platform's own
/// and those of its build script as well, and none for another platform.
#[test]
fn objective_c_of_a_platform_or_a_build_script_counts() {
    let conditional = |os: &str| cabin_core::ConditionalSources {
        condition: cabin_core::Condition::parse_cfg(&format!(r#"cfg(os = "{os}")"#)).unwrap(),
        sources: vec![Utf8PathBuf::from("src/view.m")],
    };
    let generated = BuildScriptOutput {
        sources: vec![Utf8PathBuf::from("view.m")],
        ..Default::default()
    };
    let supplied = BuildScriptOutput {
        external: true,
        link_files: vec![Utf8PathBuf::from("/sdk/lib/libview.a")],
        ..Default::default()
    };
    for (source, rows, script, loads) in [
        ("src/base.c", vec![conditional("macos")], None, true),
        ("src/base.c", vec![conditional("ios")], None, false),
        ("src/base.c", Vec::new(), Some(generated), true),
        ("src/base.m", Vec::new(), Some(supplied), true),
    ] {
        let mut view = target("view", TargetKind::Library, &[source], &[]);
        view.conditional_sources = rows;
        let app = target(
            "app",
            TargetKind::Executable,
            &["src/main.c"],
            &["kit:view"],
        );
        let app = Package::new(
            pkg_name("app"),
            version(),
            vec![app],
            vec![dep("kit", "../kit")],
        );
        let kit = Package::new(pkg_name("kit"), version(), vec![view], Vec::new());
        let graph = app_dep_graph(app.unwrap(), kit.unwrap(), "kit");
        let tc = toolchain_with_cc();
        let outputs = script.map(|script| ((1, "view".to_owned()), script));
        let outputs = outputs.into_iter().collect();
        let mut req = plan_request(&graph, &tc, "/abs/build");
        req.platform.os = "macos".to_owned();
        req.build_script_outputs = &outputs;
        assert_eq!(objective_c_loads(&plan(&req).unwrap())["app"], loads);
    }
}

/// A link loads the Objective-C archives that it reaches without passing a
/// shared library, and uses the classes of the library for any other.
#[test]
fn objective_c_behind_a_shared_library_is_not_loaded_again() {
    let shared = |name: &str, deps: &[(&str, bool)]| {
        let source = format!("src/{name}.c");
        let mut shared = target(name, TargetKind::SharedLibrary, &[&source], &[]);
        let deps = deps.iter().map(|&(dep, public)| cabin_core::TargetDep {
            reference: dep.to_owned(),
            public,
        });
        shared.deps = deps.collect();
        shared
    };
    let app = |name: &str, deps: &[&str]| {
        let source = format!("src/{name}.c");
        target(name, TargetKind::Executable, &[&source], deps)
    };
    let kit = Package::new(
        pkg_name("kit"),
        version(),
        vec![
            target("plug", TargetKind::Plugin, &["src/plug.c"], &["view"]),
            target("view", TargetKind::Library, &["src/view.m"], &[]),
            target("more", TargetKind::Library, &["src/more.m"], &[]),
            shared("inner", &[("view", false)]),
            shared("outer", &[("inner", false)]),
            shared("open", &[("view", true)]),
            shared("again", &[("open", true)]),
            shared("both", &[("open", false), ("view", true)]),
        ],
        Vec::new(),
    );
    let apps = Package::new(
        pkg_name("app"),
        version(),
        vec![
            app("over-inner", &["kit:inner"]),
            app("beside-inner", &["kit:inner", "kit:view"]),
            app("beside-outer", &["kit:outer", "kit:view"]),
            app("beside-plugin", &["kit:plug"]),
            app("over-open", &["kit:open"]),
            app("beside-open", &["kit:view", "kit:open"]),
            app("over-again", &["kit:again"]),
            app("over-both", &["kit:both"]),
            app("with-more", &["kit:open", "kit:more"]),
        ],
        vec![dep("kit", "../kit")],
    );
    let graph = app_dep_graph(apps.unwrap(), kit.unwrap(), "kit");
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.platform.os = "macos".to_owned();
    let loads = objective_c_loads(&plan(&req).unwrap());
    let loading: Vec<&str> = loads
        .iter()
        .filter_map(|(file, loads)| loads.then_some(file.as_str()))
        .collect();
    let expected = [
        "beside-inner",
        "beside-open",
        "beside-outer",
        "libboth.dylib",
        "libinner.dylib",
        "libopen.dylib",
        "plug.so",
        "with-more",
    ];
    assert_eq!(loading, expected);
}

/// `sum` compiles `src/sum_avx2.c` and `src/sum_avx2.cc` with AVX2
/// and `app` links it, planned for `arch` with the given dialect and
/// `clang-cl` languages.
fn plan_instruction_sets(arch: &str, dialect: Dialect, clang_cl: &[SourceLanguage]) -> BuildGraph {
    let mut sum = target(
        "sum",
        TargetKind::Library,
        &["src/sum.c", "src/sum_avx2.c", "src/sum_avx2.cc"],
        &[],
    );
    sum.instruction_sets = ["src/sum_avx2.c", "src/sum_avx2.cc"]
        .into_iter()
        .map(|path| {
            (
                Utf8PathBuf::from(path),
                vec![cabin_core::InstructionSet::Avx2],
            )
        })
        .collect();
    let app = target("app", TargetKind::Executable, &["src/main.c"], &["sum"]);
    let package = Package::new(pkg_name("demo"), version(), vec![sum, app], Vec::new()).unwrap();
    let graph = single_package_graph(package, "/abs/demo");
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.platform.arch = arch.to_owned();
    req.dialect = dialect;
    req.clang_cl = clang_cl.to_vec();
    plan(&req).unwrap()
}

/// An instruction set reaches its own source's compile only, and off
/// x86 none.  On the MSVC dialect `clang-cl` spells it `-m<name>` and
/// `cl.exe` `/arch:`, in the build and the compilation database.
#[test]
fn instruction_sets_reach_their_source_only() {
    use cabin_core::InstructionSet::Avx2;
    let sets =
        |bg: &BuildGraph, marker: &str| compile_for(bg, marker).arguments.instruction_sets.clone();
    for arch in ["x86_64", "x86"] {
        let bg = plan_instruction_sets(arch, Dialect::GnuLike, &[]);
        assert_eq!(sets(&bg, "sum_avx2.c."), [Avx2]);
        assert_eq!(sets(&bg, "sum_avx2.cc"), [Avx2]);
        assert!(sets(&bg, "/sum.c").is_empty());
        assert!(sets(&bg, "main.c").is_empty());
    }
    for dialect in [Dialect::GnuLike, Dialect::Msvc] {
        let bg = plan_instruction_sets("aarch64", dialect, &[]);
        assert!(sets(&bg, "sum_avx2.c.").is_empty());
        assert!(sets(&bg, "sum_avx2.cc").is_empty());
    }
    let isa = |argv: Vec<String>| -> Vec<String> {
        argv.into_iter()
            .filter(|arg| arg.starts_with("/arch:") || arg.starts_with("-m"))
            .collect()
    };
    let words = |bg: &BuildGraph, marker: &str| {
        isa(cabin_driver::compile_argv(Dialect::Msvc, compile_for(bg, marker)).unwrap())
    };
    // `clang-cl` for one language and `cl.exe` for the other.
    let bg = plan_instruction_sets("x86_64", Dialect::Msvc, &[SourceLanguage::C]);
    assert_eq!(words(&bg, "sum_avx2.c."), ["-mavx2"]);
    assert_eq!(words(&bg, "sum_avx2.cc"), ["/arch:AVX2"]);
    assert!(words(&bg, "/sum.c").is_empty());
    assert!(words(&bg, "main.c").is_empty());
    let database = |source: &str| {
        let entry = bg
            .compile_commands
            .iter()
            .find(|entry| entry.file.as_str().ends_with(source));
        isa(entry.unwrap().arguments.clone())
    };
    assert_eq!(database("sum_avx2.c"), ["-mavx2"]);
    assert_eq!(database("sum_avx2.cc"), ["/arch:AVX2"]);
    let bg = plan_instruction_sets("x86_64", Dialect::Msvc, &[SourceLanguage::Cxx]);
    assert_eq!(words(&bg, "sum_avx2.c."), ["/arch:AVX2"]);
    assert_eq!(words(&bg, "sum_avx2.cc"), ["-mavx2"]);
}

/// `gemm`, with `fp-contract = "off"` and `float-store = true`,
/// compiles C and C++ sources, one only on Unix and one its build
/// script generates, after a precompiled C++ header; `app` links it.
/// `adjust` sets what the test varies of the request.
fn plan_gemm(dialect: Dialect, adjust: impl FnOnce(&mut PlanRequest<'_>)) -> BuildGraph {
    let mut gemm = target(
        "gemm",
        TargetKind::Library,
        &["src/gemm.c", "src/gemm.cc"],
        &[],
    );
    gemm.conditional_sources
        .push(cabin_core::ConditionalSources {
            condition: cabin_core::Condition::parse_cfg(r#"cfg(family = "unix")"#).unwrap(),
            sources: vec![Utf8PathBuf::from("src/gemm_unix.c")],
        });
    gemm.pch.cxx = Some(Utf8PathBuf::from("src/pch.h"));
    gemm.fp_contract = Some(cabin_core::FpContract::Off);
    gemm.float_store = true;
    let app = target("app", TargetKind::Executable, &["src/main.cc"], &["gemm"]);
    let package = Package::new(pkg_name("demo"), version(), vec![gemm, app], Vec::new()).unwrap();
    let graph = single_package_graph(package, "/abs/demo");
    let outputs = HashMap::from([(
        (0, "gemm".to_owned()),
        BuildScriptOutput {
            sources: vec![Utf8PathBuf::from("kernel.c")],
            ..Default::default()
        },
    )]);
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.dialect = dialect;
    req.build_script_outputs = &outputs;
    req.pch = Some(vec![(
        SourceLanguage::Cxx,
        match dialect {
            Dialect::GnuLike => PchFormat::Clang,
            Dialect::Msvc => PchFormat::Msvc,
        },
    )]);
    adjust(&mut req);
    plan(&req).unwrap()
}

/// `fp-contract` reaches every C and C++ compile of its own target,
/// a precompile included, and no compile of a target that links it.
#[test]
fn fp_contract_reaches_its_targets_compiles_only() {
    let off = |bg: &BuildGraph, marker: &str| {
        let setting = compile_for(bg, marker).arguments.fp_contract;
        setting == Some(cabin_core::FpContract::Off)
    };
    for dialect in [Dialect::GnuLike, Dialect::Msvc] {
        let bg = plan_gemm(dialect, |_| {});
        for marker in [
            "/gemm.c.",
            "/gemm.cc.",
            "/gemm_unix.c.",
            "/kernel.c.",
            "cxx-pch",
        ] {
            assert!(off(&bg, marker), "{dialect:?} {marker}");
        }
        assert!(!off(&bg, "/main.cc."));
    }
}

/// The languages validation holds to `fp-contract` are those of the
/// compiles the final graph keeps: a check of `app` compiles nothing
/// of `gemm`.
#[test]
fn fp_contract_requests_follow_the_compiles_a_check_keeps() {
    let mut gemm = target(
        "gemm",
        TargetKind::Library,
        &["src/gemm.c", "src/gemm.cc"],
        &[],
    );
    gemm.fp_contract = Some(cabin_core::FpContract::Off);
    let gemm = Package::new(pkg_name("gemm"), version(), vec![gemm], Vec::new()).unwrap();
    let graph_for = |app_fp_contract| {
        let mut app = target(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            &["gemm:gemm"],
        );
        app.fp_contract = app_fp_contract;
        let app = Package::new(
            pkg_name("app"),
            version(),
            vec![app],
            vec![dep("gemm", "../gemm")],
        )
        .unwrap();
        graph_with(
            vec![
                make_pkg("gemm", "/abs/gemm", gemm.clone(), vec![]),
                make_pkg("app", "/abs/app", app, vec![0]),
            ],
            vec![1],
            Some(1),
        )
    };
    let tc = toolchain_with_cc();
    let requested = |app_fp_contract, check: bool| {
        let graph = graph_for(app_fp_contract);
        let mut bg = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();
        if check {
            bg = crate::into_check_graph(bg, &[PathBuf::from("/abs/build/dev/packages/app")]);
        }
        crate::requested_standards_of(&bg).fp_contract_off
    };
    let both = [SourceLanguage::C, SourceLanguage::Cxx];
    assert_eq!(requested(None, false), both);
    assert!(requested(None, true).is_empty());
    let off = Some(cabin_core::FpContract::Off);
    assert_eq!(requested(off, false), both);
    assert_eq!(requested(off, true), [SourceLanguage::Cxx]);
}

/// A C++ module's scan and its compile read the setting alike.
#[test]
fn fp_contract_reaches_a_module_scan() {
    let mut graph = module_graph(cabin_core::CxxStandard::Cxx20);
    graph.packages[0].package.targets[0].fp_contract = Some(cabin_core::FpContract::Off);
    let tc = toolchain();
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.modules = Ok(cabin_driver::ModuleSupport {
        format: cabin_driver::ModuleFormat::Clang,
        scanner: Some(Utf8PathBuf::from("/usr/bin/clang-scan-deps")),
        scan_compiler: None,
    });
    let bg = plan(&req).unwrap();
    let greet: Vec<_> = compile_actions(&bg)
        .into_iter()
        .filter(|compile| {
            compile
                .object
                .as_str()
                .replace('\\', "/")
                .contains("/greet/")
        })
        .collect();
    assert_eq!(greet.len(), 4, "{greet:?}");
    assert!(
        greet
            .iter()
            .all(|compile| compile.arguments.fp_contract == Some(cabin_core::FpContract::Off))
    );
    let hello = compile_for(&bg, "/hello/src/main.cc.o");
    assert_eq!(hello.arguments.fp_contract, None);
}

/// A build script compiles as no target of its package does.
#[test]
fn fp_contract_skips_a_build_script() {
    let mut app = target("app", TargetKind::Executable, &["src/main.c"], &[]);
    app.fp_contract = Some(cabin_core::FpContract::Off);
    let app = Package::new(pkg_name("app"), version(), vec![app], Vec::new()).unwrap();
    let graph = graph_with(
        vec![make_pkg("app", "/abs/app", app, vec![])],
        vec![0],
        Some(0),
    );
    let scripts = [build_script(0, "build.c", &[])];
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.build_context = true;
    req.selected_packages = Some(&[]);
    req.build_scripts = &scripts;
    let bg = plan(&req).unwrap();
    let script = compile_for(&bg, "/.build-script/");
    assert_eq!(script.arguments.fp_contract, None);
}

/// `float-store` reaches every C and C++ compile of its own target,
/// a precompile included, when GCC compiles it for 32-bit x86, and no
/// compile of a target that links it.  Clang, `cl.exe`, and every
/// other architecture take no flag.
#[test]
fn float_store_reaches_its_targets_gcc_compiles_for_x86_only() {
    let stored = |bg: &BuildGraph, marker: &str| compile_for(bg, marker).arguments.float_store;
    let gemm = [
        "/gemm.c.",
        "/gemm.cc.",
        "/gemm_unix.c.",
        "/kernel.c.",
        "cxx-pch",
    ];
    let platform = |triple| cabin_core::TargetPlatform::from_triple(triple).unwrap();
    let both = [SourceLanguage::C, SourceLanguage::Cxx];
    let bg = plan_gemm(Dialect::GnuLike, |req| {
        req.platform = platform("i686-unknown-linux-gnu");
        req.gcc = both.to_vec();
        req.pch = Some(vec![(SourceLanguage::Cxx, PchFormat::Gcc)]);
    });
    for marker in gemm {
        assert!(stored(&bg, marker), "{marker}");
    }
    assert!(!stored(&bg, "/main.cc."));

    // GCC for C, Clang for C++.
    let bg = plan_gemm(Dialect::GnuLike, |req| {
        req.platform = platform("i686-unknown-linux-gnu");
        req.gcc = vec![SourceLanguage::C];
    });
    assert!(stored(&bg, "/gemm.c."));
    assert!(!stored(&bg, "/gemm.cc."));
    assert!(!stored(&bg, "cxx-pch"));

    for triple in [
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu",
        "armv7-unknown-linux-gnueabihf",
    ] {
        let bg = plan_gemm(Dialect::GnuLike, |req| {
            req.platform = platform(triple);
            req.gcc = both.to_vec();
        });
        for compile in compile_actions(&bg) {
            assert!(!compile.arguments.float_store, "{triple}: {compile:?}");
        }
    }
    let bg = plan_gemm(Dialect::Msvc, |req| {
        req.platform = platform("i686-pc-windows-msvc");
        req.clang_cl = vec![SourceLanguage::C];
    });
    for compile in compile_actions(&bg) {
        assert!(!compile.arguments.float_store, "{compile:?}");
    }
}

/// A C++ module's scan and its compile read the settings alike, and a
/// build script compiles as no target of its package does.
#[test]
fn typed_settings_reach_a_module_scan_and_skip_a_build_script() {
    let x86 = cabin_core::TargetPlatform::from_triple("i686-unknown-linux-gnu").unwrap();
    let mut graph = module_graph(cabin_core::CxxStandard::Cxx20);
    graph.packages[0].package.targets[0].float_store = true;
    graph.packages[0].package.targets[0].strict_aliasing = false;
    let tc = toolchain();
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.platform = x86.clone();
    req.gcc = vec![SourceLanguage::Cxx];
    req.modules = Ok(cabin_driver::ModuleSupport {
        format: cabin_driver::ModuleFormat::Gcc,
        scanner: None,
        scan_compiler: None,
    });
    let bg = plan(&req).unwrap();
    let greet: Vec<_> = compile_actions(&bg)
        .into_iter()
        .filter(|compile| {
            compile
                .object
                .as_str()
                .replace('\\', "/")
                .contains("/greet/")
        })
        .collect();
    assert!(
        greet
            .iter()
            .any(|compile| matches!(compile.mode, CompileMode::Scan { .. })),
        "{greet:?}"
    );
    assert!(greet.iter().all(|compile| compile.arguments.float_store));
    assert!(
        greet
            .iter()
            .all(|compile| !compile.arguments.strict_aliasing)
    );
    let hello: Vec<_> = compile_actions(&bg)
        .into_iter()
        .filter(|compile| compile.source.as_str().ends_with("main.cc"))
        .collect();
    assert_eq!(hello.len(), 2, "{hello:?}");
    assert!(hello.iter().all(|compile| !compile.arguments.float_store));
    assert!(
        hello
            .iter()
            .all(|compile| compile.arguments.strict_aliasing)
    );

    let mut app = target("app", TargetKind::Executable, &["src/main.c"], &[]);
    app.float_store = true;
    app.strict_aliasing = false;
    app.wrapv = true;
    let app = Package::new(pkg_name("app"), version(), vec![app], Vec::new()).unwrap();
    let graph = graph_with(
        vec![make_pkg("app", "/abs/app", app, vec![])],
        vec![0],
        Some(0),
    );
    let scripts = [build_script(0, "build.c", &[])];
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.platform = x86;
    req.gcc = vec![SourceLanguage::C, SourceLanguage::Cxx];
    req.build_context = true;
    req.selected_packages = Some(&[]);
    req.build_scripts = &scripts;
    let bg = plan(&req).unwrap();
    let script = compile_for(&bg, "/.build-script/");
    assert!(!script.arguments.float_store);
    assert!(script.arguments.strict_aliasing);
    assert!(!script.arguments.wrapv);
}

/// A `clang-cl` compile writes its own depfile, unless a compiler
/// wrapper runs it; a `cl.exe` compile never does.
#[test]
fn clang_cl_compiles_write_a_depfile_unless_wrapped() {
    let package = Package::new(
        pkg_name("hello"),
        version(),
        vec![target(
            "hello",
            TargetKind::Library,
            &["src/a.c", "src/b.cc"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.dialect = Dialect::Msvc;
    req.clang_cl = vec![SourceLanguage::Cxx];
    let bg = plan(&req).unwrap();
    assert!(compile_for(&bg, "b.cc").clang_depfile);
    assert!(!compile_for(&bg, "a.c").clang_depfile);
    // The database keeps `/showIncludes`, which clang-tidy drops.
    let entry = bg
        .compile_commands
        .iter()
        .find(|cc| cc.file.as_str().ends_with("b.cc"))
        .unwrap();
    assert!(entry.arguments.iter().any(|a| a == "/showIncludes"));
    assert!(!entry.arguments.iter().any(|a| a.starts_with("/clang:")));

    let wrapper = ResolvedCompilerWrapper {
        kind: cabin_core::CompilerWrapperKind::from_spec(&cabin_core::ToolSpec::parse("sccache")),
        path: Utf8PathBuf::from("/usr/local/bin/sccache"),
        spec: "sccache".into(),
        source: cabin_core::CompilerWrapperSource::Cli,
        identity: None,
    };
    req.compiler_wrapper = Some(&wrapper);
    let bg = plan(&req).unwrap();
    assert!(!compile_for(&bg, "b.cc").clang_depfile);

    let graph = module_graph(CxxStandard::Cxx20);
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.dialect = Dialect::Msvc;
    req.clang_cl = vec![SourceLanguage::Cxx];
    req.compiler_wrapper = Some(&wrapper);
    req.modules = Ok(cabin_driver::ModuleSupport {
        format: cabin_driver::ModuleFormat::ClangCl,
        scanner: Some("/opt/llvm/clang-scan-deps.exe".into()),
        scan_compiler: None,
    });
    let bg = plan(&req).unwrap();
    let unit = compile_for(&bg, "greet.cppm");
    assert!(unit.compiler_wrapper.is_none() && unit.clang_depfile);
    assert!(unit.module_response.is_some());
    let plain = compile_for(&bg, "alone.cc");
    assert!(plain.compiler_wrapper.is_some() && !plain.clang_depfile);
    assert!(plain.module_response.is_none());
}

/// A `cl` that takes `/Zc:__cplusplus` gets it on its C++ compiles and
/// not its C ones, in the build and the compile database alike.
#[test]
fn cl_cxx_compiles_take_zc_cplusplus() {
    let package = Package::new(
        pkg_name("hello"),
        version(),
        vec![target(
            "hello",
            TargetKind::Library,
            &["src/a.c", "src/b.cc"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.dialect = Dialect::Msvc;
    let count = |bg: &BuildGraph, source: &str| {
        let entry = bg
            .compile_commands
            .iter()
            .find(|cc| cc.file.as_str().ends_with(source))
            .unwrap();
        let argv = cabin_driver::compile_argv(Dialect::Msvc, compile_for(bg, source)).unwrap();
        assert_eq!(argv, entry.arguments);
        argv.iter().filter(|a| *a == "/Zc:__cplusplus").count()
    };
    let bg = plan(&req).unwrap();
    assert_eq!(count(&bg, "b.cc"), 0);
    req.zc_cplusplus = true;
    let bg = plan(&req).unwrap();
    assert_eq!(count(&bg, "b.cc"), 1);
    assert_eq!(count(&bg, "a.c"), 0);
}

#[test]
fn qualified_target_selector_picks_specific_target() {
    let tc = toolchain_with_cc();
    for (ext, language, driver) in [
        ("c", SourceLanguage::C, "/usr/bin/cc"),
        ("cc", SourceLanguage::Cxx, "/usr/bin/g++"),
    ] {
        let library = format!("src/greet.{ext}");
        let main = format!("src/main.{ext}");
        let greet_proj = Package::new(
            pkg_name("greet"),
            version(),
            vec![target("greet", TargetKind::Library, &[&library], &[])],
            Vec::new(),
        )
        .unwrap();
        let app_proj = Package::new(
            pkg_name("app"),
            version(),
            vec![
                target("app", TargetKind::Executable, &[&main], &["greet"]),
                target("other", TargetKind::Executable, &["src/other.cc"], &[]),
            ],
            vec![dep("greet", "../greet")],
        )
        .unwrap();
        let greet_pkg = make_pkg("greet", "/abs/greet", greet_proj, vec![]);
        let app_pkg = make_pkg("app", "/abs/app", app_proj, vec![0]);
        let graph = PackageGraph {
            is_workspace_root: true,
            root_dir: app_pkg.manifest_dir.clone(),
            root_manifest_path: app_pkg.manifest_path.clone(),
            ..graph_with(vec![greet_pkg, app_pkg], vec![0, 1], Some(1))
        };
        let mut req = plan_request(&graph, &tc, "/abs/build");
        req.selected_packages = Some(&[0]);
        req.selected = Some(vec![ManifestTargetSelector::parse("app")]);
        assert_matches!(
            plan(&req),
            Err(BuildError::UnknownTargetReference(name)) if name == "app"
        );

        req.selected = Some(vec![ManifestTargetSelector::parse("app:app")]);
        let bg = plan(&req).unwrap();
        let [
            BuildAction::Compile(greet),
            BuildAction::Archive(archive),
            BuildAction::Compile(app),
            BuildAction::Link(link),
        ] = bg.actions.as_slice()
        else {
            panic!("expected only the library and the selected executable");
        };
        assert_eq!(greet.source, Utf8Path::new("/abs/greet").join(library));
        assert_eq!(app.source, Utf8Path::new("/abs/app").join(main));
        for compile in [greet, app] {
            assert_eq!(compile.standard.language(), language);
            assert_eq!(compile.compiler, driver);
        }
        assert_eq!(archive.inputs, std::slice::from_ref(&greet.object));
        assert_eq!(link.linker, driver);
        assert_eq!(link.inputs, [app.object.clone(), archive.output.clone()]);
        assert!(link.output.ends_with("packages/app/app"));
        assert_eq!(bg.default_outputs, std::slice::from_ref(&link.output));
        assert_eq!(
            bg.target_outputs,
            BTreeMap::from([(("app".into(), "app".into()), link.output.clone())])
        );

        req.selected_packages = Some(&[1]);
        req.selected = Some(vec![ManifestTargetSelector::parse("app")]);
        assert_eq!(plan(&req).unwrap().default_outputs, bg.default_outputs);
    }
}

#[test]
fn ambiguous_unqualified_target_errors() {
    // Workspace with two member packages each having a target "build".
    let a = Package::new(
        pkg_name("a"),
        version(),
        vec![target("build", TargetKind::Executable, &["a.cc"], &[])],
        Vec::new(),
    )
    .unwrap();
    let b = Package::new(
        pkg_name("b"),
        version(),
        vec![target("build", TargetKind::Executable, &["b.cc"], &[])],
        Vec::new(),
    )
    .unwrap();
    let pkg_a = make_pkg("a", "/abs/a", a, vec![]);
    let pkg_b = make_pkg("b", "/abs/b", b, vec![]);
    let mut graph = graph_with(vec![pkg_a, pkg_b], vec![0, 1], None);
    graph.is_workspace_root = true;
    let tc = toolchain();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.selected = Some(vec![ManifestTargetSelector::parse("build")]);
    let err = plan(&req).unwrap_err();
    assert_matches!(err, BuildError::AmbiguousTarget(_, _));
}

#[test]
fn unknown_package_in_qualified_selector_errors() {
    let package = Package::new(
        pkg_name("hello"),
        version(),
        vec![target(
            "hello",
            TargetKind::Executable,
            &["src/main.cc"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.selected = Some(vec![ManifestTargetSelector::parse("nope:thing")]);
    let err = plan(&req).unwrap_err();
    assert_matches!(err, BuildError::UnknownPackageInTargetSelector { .. });
}

#[test]
fn target_dep_cycle_within_package_is_reported() {
    let package = Package {
        name: pkg_name("cyc"),
        version: version(),
        targets: vec![
            target("a", TargetKind::Library, &["a.cc"], &["b"]),
            target("b", TargetKind::Library, &["b.cc"], &["a"]),
        ],
        dependencies: Vec::new(),
        features: Default::default(),
        profiles: Default::default(),
        toolchain: Default::default(),
        build: Default::default(),
        language: Default::default(),
        compiler_wrapper: Default::default(),
        patches: Default::default(),
        upstream: None,
        license: None,
        display: Default::default(),
        include: Vec::new(),
        inherited: Default::default(),
        shared_spelling: Default::default(),
    };
    let graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain();
    let err = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap_err();
    match err {
        BuildError::DependencyCycle(cycle) => {
            assert_eq!(cycle.first(), cycle.last());
            assert!(cycle.iter().any(|s| s == "cyc:a"));
            assert!(cycle.iter().any(|s| s == "cyc:b"));
        }
        other => panic!("expected DependencyCycle, got {other:?}"),
    }
}

#[test]
fn unknown_target_in_qualified_selector_errors() {
    let package = Package::new(
        pkg_name("hello"),
        version(),
        vec![target(
            "hello",
            TargetKind::Executable,
            &["src/main.cc"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.selected = Some(vec![ManifestTargetSelector::parse("hello:missing")]);
    let err = plan(&req).unwrap_err();
    assert_matches!(err, BuildError::UnknownTargetInPackage { .. });
}

/// Helper: the lowered link-action argv of a planned graph, so
/// tests can assert on `command[0]` (the chosen driver).  Panics if
/// no link action is present.
fn link_command(bg: &BuildGraph) -> Vec<String> {
    let action = bg
        .actions
        .iter()
        .find(|a| matches!(a, BuildAction::Link(_)))
        .expect("link action present");
    lowered(action).command
}

#[test]
fn link_driver_is_c_when_target_has_only_c_sources() {
    // A pure-C executable must link through the C driver so
    // the C++ runtime is not pulled in.
    let package = Package::new(
        pkg_name("cdemo"),
        version(),
        vec![target(
            "cdemo_exe",
            TargetKind::Executable,
            &["src/main.c"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/cdemo");
    let tc = toolchain_with_cc();
    let bg = plan(&plan_request(&graph, &tc, "/abs/cdemo/build")).unwrap();
    let link = link_command(&bg);
    assert_eq!(link[0], "/usr/bin/cc", "{link:?}");
}

#[test]
fn link_driver_is_cxx_when_target_has_any_cpp_source() {
    // Mixed C/C++ executable in a single target must link
    // through the C++ driver because the closure has C++
    // objects.
    let package = Package::new(
        pkg_name("mixed"),
        version(),
        vec![target(
            "mixed_exe",
            TargetKind::Executable,
            &["src/c_part.c", "src/cpp_part.cc"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/mixed");
    let tc = toolchain_with_cc();
    let bg = plan(&plan_request(&graph, &tc, "/abs/mixed/build")).unwrap();
    let link = link_command(&bg);
    assert_eq!(link[0], "/usr/bin/g++");
}

#[test]
fn link_driver_is_cxx_when_dependency_has_cpp_objects() {
    // Pure-C executable that links a C++ static library
    // must use the C++ driver - the runtime is required
    // because the library carries C++ objects.
    let cpp_lib = target("cppcore", TargetKind::Library, &["src/cpp_part.cc"], &[]);
    let c_exe = target(
        "c_runner",
        TargetKind::Executable,
        &["src/main.c"],
        &["cppcore"],
    );
    let package = Package::new(
        pkg_name("interop"),
        version(),
        vec![cpp_lib, c_exe],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/interop");
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/interop/build");
    req.selected = Some(vec![ManifestTargetSelector::parse("c_runner")]);
    let bg = plan(&req).unwrap();
    let link = link_command(&bg);
    assert_eq!(link[0], "/usr/bin/g++");
}

#[test]
fn link_driver_stays_c_when_dependency_is_also_pure_c() {
    // C executable + C library: still link through the C
    // driver because the closure has no C++ objects.
    let c_lib = target("ccore", TargetKind::Library, &["src/util.c"], &[]);
    let c_exe = target(
        "c_runner",
        TargetKind::Executable,
        &["src/main.c"],
        &["ccore"],
    );
    let package = Package::new(
        pkg_name("clib_only"),
        version(),
        vec![c_lib, c_exe],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/clib_only");
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/clib_only/build");
    req.selected = Some(vec![ManifestTargetSelector::parse("c_runner")]);
    let bg = plan(&req).unwrap();
    let link = link_command(&bg);
    assert_eq!(link[0], "/usr/bin/cc", "{link:?}");
}

#[test]
fn link_driver_follows_libraries_linked_through_a_header_only_target() {
    // The link reaches `core`'s archive through `hdr`, so `core`'s
    // language picks the driver even though `hdr` compiles nothing.
    for (source, driver) in [
        ("src/core.cc", "/usr/bin/g++"),
        ("src/core.c", "/usr/bin/cc"),
    ] {
        let package = Package::new(
            pkg_name("via_hdr"),
            version(),
            vec![
                target("core", TargetKind::Library, &[source], &[]),
                target("hdr", TargetKind::HeaderOnly, &[], &["core"]),
                target(
                    "c_runner",
                    TargetKind::Executable,
                    &["src/main.c"],
                    &["hdr"],
                ),
            ],
            Vec::new(),
        )
        .unwrap();
        let graph = single_package_graph(package, "/abs/via_hdr");
        let tc = toolchain_with_cc();
        let mut req = plan_request(&graph, &tc, "/abs/via_hdr/build");
        req.selected = Some(vec![ManifestTargetSelector::parse("c_runner")]);
        let link = link_command(&plan(&req).unwrap());
        assert_eq!(link[0], driver, "core source {source}");
    }
}

#[test]
fn link_driver_ignores_the_own_objects_of_an_executable_dependency() {
    // `c_runner` links `ccore`'s archive through `tool`, never `tool`'s
    // own C++ objects, so the C compiler drives the link.
    let package = Package::new(
        pkg_name("via_exe"),
        version(),
        vec![
            target("ccore", TargetKind::Library, &["src/ccore.c"], &[]),
            target("tool", TargetKind::Executable, &["src/tool.cc"], &["ccore"]),
            target(
                "c_runner",
                TargetKind::Executable,
                &["src/main.c"],
                &["tool"],
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/via_exe");
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/via_exe/build");
    req.selected = Some(vec![ManifestTargetSelector::parse("c_runner")]);
    let graph = plan(&req).unwrap();
    let link = graph
        .actions
        .iter()
        .find(|a| matches!(a, BuildAction::Link(l) if l.output.ends_with("c_runner")))
        .map(|a| lowered(a).command)
        .expect("c_runner link");
    assert_eq!(link[0], "/usr/bin/cc", "{link:?}");
    assert!(
        link.iter().any(|arg| arg.ends_with("libccore.a")),
        "{link:?}"
    );
}

/// A toolchain with a C compiler and no C++ compiler, as on a machine
/// that has only `cc` installed.
fn c_only_toolchain() -> ResolvedToolchain {
    let mut tc = toolchain_with_cc();
    tc.cxx = None;
    tc
}

#[test]
fn missing_cxx_compiler_yields_actionable_error_with_target_id() {
    let package = Package::new(
        pkg_name("cxxdemo"),
        version(),
        vec![target(
            "cxxdemo_exe",
            TargetKind::Executable,
            &["src/main.cc"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/cxxdemo");
    let tc = c_only_toolchain();
    let err = plan(&plan_request(&graph, &tc, "/abs/cxxdemo/build")).unwrap_err();
    assert_matches!(
        &err,
        BuildError::MissingCxxCompiler { target, path }
            if target == "cxxdemo:cxxdemo_exe" && path == Utf8Path::new("/abs/cxxdemo/src/main.cc")
    );
}

/// Without a C++ compiler the C compiler is the lead: it assembles
/// `.S` and drives the link of an assembly-only executable, which
/// otherwise takes the C++ driver.
#[test]
fn c_only_toolchain_assembles_and_links_with_the_c_driver() {
    let exe = target("ctx", TargetKind::Executable, &["src/start.S"], &[]);
    let package = Package::new(pkg_name("ctx"), version(), vec![exe], Vec::new()).unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = c_only_toolchain();
    let cc = tc.cc.as_ref().unwrap().path.clone();
    let bg = plan(&plan_request(&graph, &tc, "/abs/proj/build")).unwrap();
    assert_eq!(bg.actions.len(), 2);
    assert!(
        bg.actions
            .iter()
            .any(|a| matches!(a, BuildAction::Assemble(a) if a.assembler == cc))
    );
    assert_eq!(link_action(&bg).linker, cc);
}

#[test]
fn missing_c_compiler_yields_actionable_error_with_target_id() {
    // C source + no `cc` resolved → MissingCCompiler error
    // that names both the package and the target so a
    // monorepo user can map the failure to the right
    // manifest.
    let package = Package::new(
        pkg_name("cdemo"),
        version(),
        vec![target(
            "cdemo_exe",
            TargetKind::Executable,
            &["src/main.c"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/cdemo");
    let tc = toolchain(); // no cc populated
    let err = plan(&plan_request(&graph, &tc, "/abs/cdemo/build")).unwrap_err();
    assert_matches!(
        &err,
        BuildError::MissingCCompiler { target, path }
            if target == "cdemo:cdemo_exe" && path == Utf8Path::new("/abs/cdemo/src/main.c")
    );
    let rendered = err.to_string();
    assert!(
        rendered.contains("cdemo:cdemo_exe"),
        "error should name the package:target, got: {rendered}"
    );
    assert!(
        rendered.contains("CC") || rendered.contains("`--cc"),
        "error should suggest how to set the C compiler, got: {rendered}"
    );
}

#[test]
fn unrecognized_source_extension_yields_actionable_error() {
    let package = Package::new(
        pkg_name("broken"),
        version(),
        vec![target(
            "broken",
            TargetKind::Library,
            &["src/file.txt"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/broken");
    let tc = toolchain_with_cc();
    let err = plan(&plan_request(&graph, &tc, "/abs/broken/build")).unwrap_err();
    let rendered = err.to_string();
    assert!(
        rendered.contains("broken:broken"),
        "error should name package:target, got: {rendered}"
    );
    assert!(
        rendered.contains(".c") && rendered.contains(".cc"),
        "error should enumerate the supported extensions, got: {rendered}"
    );
}

// Flag order within a compile argv is `cabin-driver`'s lowering's
// to test; the tests below cover which flags reach which compile.

/// Build a single-package graph with a `mixed` library
/// target carrying one C source and one C++ source.  Used by
/// the per-language flag-routing tests below.
fn graph_with_mixed_sources() -> PackageGraph {
    let package = Package::new(
        pkg_name("mixed"),
        version(),
        vec![target(
            "mixed",
            TargetKind::Library,
            &["src/c_part.c", "src/cpp_part.cc"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap();
    single_package_graph(package, "/abs/mixed")
}

#[test]
fn check_rejects_unknown_package_indices_before_resolving_targets() {
    let graph = graph_with_mixed_sources();
    let tools = toolchain_with_cc();
    let mut req = plan_request(&graph, &tools, "/abs/mixed/build");
    req.selected_packages = Some(&[0, 1]);
    assert!(plan_check(&req).unwrap().is_none());

    req.selected = Some(vec![ManifestTargetSelector::parse("mixed")]);
    assert!(plan_check(&req).unwrap().is_none());
}

#[test]
fn shared_sources_feed_each_targets_own_archive() {
    let sources = ["src/common.c", "src/common.cc", "src/common.S"];
    let package = Package::new(
        pkg_name("mixed"),
        version(),
        vec![
            target("one", TargetKind::Library, &sources, &[]),
            target("two", TargetKind::Library, &sources, &[]),
        ],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/mixed");
    let tools = toolchain_with_cc();
    let bg = plan(&plan_request(&graph, &tools, "/abs/mixed/build")).unwrap();
    let archives: Vec<_> = bg
        .actions
        .iter()
        .filter_map(|action| match action {
            BuildAction::Archive(a) => Some(&a.inputs),
            _ => None,
        })
        .collect();
    assert_eq!(archives.len(), 2);
    for inputs in &archives {
        assert_eq!(inputs.len(), sources.len());
    }
    assert!(archives[0].iter().all(|obj| !archives[1].contains(obj)));
}

#[test]
fn placement_checks_the_compiler_of_each_language() {
    let mut graph = graph_with_mixed_sources();
    let mixed = &mut graph.packages[0].package.targets[0];
    mixed
        .conditional_sources
        .push(cabin_core::ConditionalSources {
            condition: cabin_core::Condition::parse_cfg(r#"cfg(family = "unix")"#).unwrap(),
            sources: vec![mixed.sources.pop().unwrap()],
        });
    let tools = toolchain_with_cc();
    let request = plan_request(&graph, &tools, "/abs/mixed/build");
    let actions = plan(&request).unwrap().actions;
    let target = &graph.packages[0].package.targets[0];
    let dirs = (
        Utf8Path::new("/abs/mixed"),
        Utf8Path::new("/abs/mixed/build/out"),
    );
    let places = [0, 1].map(|i| Place::At {
        action: i,
        input: i,
    });
    let check = |actions: &[BuildAction], reported, places: &[Place]| {
        check_manifest_sources(
            (
                &target.sources,
                &target.conditional_sources,
                &request.platform,
            ),
            reported,
            dirs,
            places,
            (actions, &[]),
            &tools,
            None,
        )
    };
    let report = BuildScriptOutput {
        sources: vec!["src/c_part.c".into()],
        ..Default::default()
    };
    assert_eq!(check(&actions, None, &places), None);
    assert_eq!(check(&actions, Some(&report), &places), Some(2));
    // The manifest's object does not cover the same path under the script output directory.
    let reused = [places[0], places[1], places[0]];
    assert_eq!(check(&actions, Some(&report), &reused), Some(2));

    for (i, tag) in ["CC", "CXX"].into_iter().enumerate() {
        let mut wrong = actions.clone();
        let BuildAction::Compile(compile) = &mut wrong[i] else {
            panic!("expected an object compile");
        };
        assert_eq!(compile.description, format!("{tag} {}", compile.object));
        compile.compiler = "other-compiler".into();
        assert_eq!(check(&wrong, None, &places), Some(i));
    }
}

/// Build per-package flag map carrying a single
/// `ResolvedProfileFlags` for the mixed package.
fn build_flags_map(flags: ResolvedProfileFlags) -> HashMap<usize, ResolvedProfileFlags> {
    let mut out = HashMap::new();
    out.insert(0usize, flags);
    out
}

/// Plan and return the compile actions for the mixed
/// fixture under the supplied build flags.
fn plan_compile_actions(flags: ResolvedProfileFlags) -> Vec<CompileAction> {
    let graph = graph_with_mixed_sources();
    let tc = toolchain_with_cc();
    let map = build_flags_map(flags);
    let mut req = plan_request(&graph, &tc, "/abs/mixed/build");
    req.build_flags = &map;
    let bg = plan(&req).unwrap();
    bg.actions
        .into_iter()
        .filter_map(|a| match a {
            BuildAction::Compile(c) => Some(c),
            _ => None,
        })
        .collect()
}

fn compile_action_for(actions: &[CompileAction], language: SourceLanguage) -> &CompileAction {
    actions
        .iter()
        .find(|c| c.standard.language() == language)
        .unwrap_or_else(|| panic!("expected a {language:?} compile action"))
}

#[test]
fn cflags_route_to_c_compile_only() {
    // The C-only escape-hatch reaches every C compile
    // command and never reaches a C++ compile.  Without this
    // routing, a flag that is invalid for C++ (`-std=c99`,
    // `-Wno-pointer-sign`) would break C++ builds.
    let flags = ResolvedProfileFlags {
        cflags: vec!["-DC_ONLY_FLAG=1".to_owned()],
        ..ResolvedProfileFlags::default()
    };
    let actions = plan_compile_actions(flags);
    let c = compile_action_for(&actions, SourceLanguage::C);
    let cxx = compile_action_for(&actions, SourceLanguage::Cxx);
    assert!(
        c.arguments
            .extra_flags
            .iter()
            .any(|a| a == "-DC_ONLY_FLAG=1"),
        "C compile must include the C-only define, got: {:?}",
        c.arguments.extra_flags
    );
    assert!(
        !cxx.arguments
            .extra_flags
            .iter()
            .any(|a| a == "-DC_ONLY_FLAG=1"),
        "C-only define must NOT leak into the C++ compile, got: {:?}",
        cxx.arguments.extra_flags
    );
}

#[test]
fn cxxflags_route_to_cxx_compile_only() {
    // Mirror of the C-only test: a C++-only flag never
    // reaches the C compile command.  Required so a flag
    // that is invalid for C (`-fno-rtti`, `-std=c++20`)
    // does not break C builds.
    let flags = ResolvedProfileFlags {
        cxxflags: vec!["-DCXX_ONLY_FLAG=1".to_owned()],
        ..ResolvedProfileFlags::default()
    };
    let actions = plan_compile_actions(flags);
    let c = compile_action_for(&actions, SourceLanguage::C);
    let cxx = compile_action_for(&actions, SourceLanguage::Cxx);
    assert!(
        cxx.arguments
            .extra_flags
            .iter()
            .any(|a| a == "-DCXX_ONLY_FLAG=1"),
        "C++ compile must include the C++-only define, got: {:?}",
        cxx.arguments.extra_flags
    );
    assert!(
        !c.arguments
            .extra_flags
            .iter()
            .any(|a| a == "-DCXX_ONLY_FLAG=1"),
        "C++-only define must NOT leak into the C compile, got: {:?}",
        c.arguments.extra_flags
    );
}

#[test]
fn language_neutral_extra_compile_args_reach_both_compile_kinds() {
    // The language-neutral slot is the documented home for
    // flags that are valid for both C/C++.  It must
    // appear on every compile command.
    let flags = ResolvedProfileFlags {
        extra_compile_args: vec!["-Wall".to_owned()],
        ..ResolvedProfileFlags::default()
    };
    let actions = plan_compile_actions(flags);
    let c = compile_action_for(&actions, SourceLanguage::C);
    let cxx = compile_action_for(&actions, SourceLanguage::Cxx);
    assert!(
        c.arguments.extra_flags.iter().any(|a| a == "-Wall"),
        "C compile must include the language-neutral flag, got: {:?}",
        c.arguments.extra_flags
    );
    assert!(
        cxx.arguments.extra_flags.iter().any(|a| a == "-Wall"),
        "C++ compile must include the language-neutral flag, got: {:?}",
        cxx.arguments.extra_flags
    );
}

#[test]
fn ldflags_appear_on_link_command_only() {
    // Link-only flags must reach every link command, in order and as
    // often as given, and never appear on a compile command.
    let package = Package::new(
        pkg_name("mixed"),
        version(),
        vec![
            target(
                "mixedlib",
                TargetKind::Library,
                &["src/c_part.c", "src/cpp_part.cc"],
                &[],
            ),
            target(
                "app",
                TargetKind::Executable,
                &["src/main.cc"],
                &["mixedlib"],
            ),
            target("tool", TargetKind::Example, &["examples/tool.c"], &[]),
            target("shared", TargetKind::SharedLibrary, &["src/lib.c"], &[]),
            target("plugin", TargetKind::Plugin, &["src/plugin.c"], &[]),
            target("check", TargetKind::Test, &["tests/check.c"], &[]),
        ],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/mixed");
    let tc = toolchain_with_cc();
    let mut map = HashMap::new();
    let ldflags = ["-Wl,--as-needed", "-la", "-lb", "-lb", "-la"].map(str::to_owned);
    let flags = ResolvedProfileFlags {
        ldflags: ldflags.to_vec(),
        ..ResolvedProfileFlags::default()
    };
    map.insert(0usize, flags);
    let mut req = plan_request(&graph, &tc, "/abs/mixed/build");
    req.build_flags = &map;
    let linked = ["app", "tool", "shared", "plugin", "check"];
    req.selected = Some(linked.map(ManifestTargetSelector::parse).to_vec());
    let bg = plan(&req).unwrap();
    let mut links = 0;
    for action in &bg.actions {
        let given: Vec<String> = lowered(action)
            .command
            .into_iter()
            .filter(|arg| ldflags.contains(arg))
            .collect();
        if matches!(action, BuildAction::Link(_)) {
            links += 1;
            assert_eq!(given, ldflags);
        } else {
            assert!(given.is_empty(), "{action:?}");
        }
    }
    assert_eq!(links, linked.len());
}

/// A GNU link says `-fno-lto`, last, unless a profile or environment
/// flag of a package it links asks for link-time optimization.
#[test]
fn gnu_links_turn_lto_off_unless_asked_for() {
    let package = Package::new(
        pkg_name("app"),
        version(),
        vec![
            target("lib", TargetKind::Library, &["src/lib.c"], &[]),
            target("app", TargetKind::Executable, &["src/main.c"], &["lib"]),
        ],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/app");
    let tc = toolchain_with_cc();
    let link_arguments = |flags: ResolvedProfileFlags, dialect| {
        let map = HashMap::from([(0usize, flags)]);
        let mut req = plan_request(&graph, &tc, "/abs/app/build");
        req.build_flags = &map;
        req.dialect = dialect;
        link_action(&plan(&req).unwrap()).arguments.clone()
    };
    let cflags = |flags: &[&str]| ResolvedProfileFlags {
        cflags: flags.iter().map(|&flag| flag.to_owned()).collect(),
        ..ResolvedProfileFlags::default()
    };
    let gnu = |flags| link_arguments(flags, Dialect::GnuLike);

    for off in [
        &[][..],
        &["-flto-partition=none"],
        &["-flto", "-fno-lto"],
        &["-flto=auto", "-O2", "-fno-lto"],
    ] {
        assert_eq!(gnu(cflags(off)), ["-fno-lto"], "{off:?}");
    }
    for on in [
        cflags(&["-flto"]),
        cflags(&["-fno-lto", "-flto"]),
        ResolvedProfileFlags {
            extra_compile_args: vec!["-flto=thin".to_owned()],
            ..ResolvedProfileFlags::default()
        },
        ResolvedProfileFlags {
            ldflags: vec!["-flto=auto".to_owned()],
            ..ResolvedProfileFlags::default()
        },
    ] {
        let arguments = gnu(on);
        assert!(!arguments.iter().any(|a| a == "-fno-lto"), "{arguments:?}");
    }
    assert!(link_arguments(ResolvedProfileFlags::default(), Dialect::Msvc).is_empty());
}

/// A dependency's flags count, since its objects are built with them;
/// what pkg-config reports does not.
#[test]
fn a_linked_package_flag_asks_for_lto_and_a_system_library_does_not() {
    // `app` (package 1) links `greet` (package 0).
    let graph = provenance_graph(PackageKind::Local);
    let tc = toolchain();
    let dependency = HashMap::from([(
        0usize,
        ResolvedProfileFlags {
            cflags: vec!["-flto".to_owned()],
            ..ResolvedProfileFlags::default()
        },
    )]);
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.build_flags = &dependency;
    let arguments = link_action(&plan(&req).unwrap()).arguments.clone();
    assert!(!arguments.iter().any(|a| a == "-fno-lto"), "{arguments:?}");

    let outputs = HashMap::from([(
        (0, "greet".to_owned()),
        BuildScriptOutput {
            external: true,
            provided: crate::SystemTargetInterface {
                compile_args: vec!["-flto".to_owned()],
                link_args: vec!["-flto".to_owned()],
                ..Default::default()
            },
            ..Default::default()
        },
    )]);
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.build_script_outputs = &outputs;
    let arguments = link_action(&plan(&req).unwrap()).arguments.clone();
    assert!(arguments.iter().any(|a| a == "-flto"), "{arguments:?}");
    assert_eq!(arguments.last().unwrap(), "-fno-lto");
}

#[test]
fn object_path_rejects_a_nul_in_a_source_path() {
    let object = |source: &str| {
        object_path(
            Utf8Path::new("/b"),
            "app",
            Utf8Path::new(source),
            Dialect::GnuLike,
        )
    };
    assert!(object("src/a.c").is_ok());
    assert!(object("src/a.c.o\0b.c").is_err());
    // On Windows, `C:.` would put the object at the drive's current
    // directory.
    assert_eq!(object("src/C:./a.c").is_err(), cfg!(windows));
}

#[cfg(unix)]
#[test]
fn promote_dir_rejects_non_utf8() {
    use std::os::unix::ffi::OsStrExt;
    // A non-UTF-8 build or manifest directory cannot anchor the
    // UTF-8 build model, so the planner rejects it with a typed
    // error rather than lossily promoting it.
    let p = Path::new(std::ffi::OsStr::from_bytes(b"/tmp/\xff/build"));
    assert_matches!(promote_dir(p), Err(BuildError::NonUtf8Path(_)));
}

// ---------------------------------------------------------------------------
// language standards
// ---------------------------------------------------------------------------

/// Per-package effective standards for `graph`, mirroring the CLI's
/// `resolve_per_package_language_standards` loop.
fn standards_for(graph: &PackageGraph) -> HashMap<usize, cabin_core::ResolvedLanguageStandards> {
    graph
        .packages
        .iter()
        .enumerate()
        .map(|(idx, pkg)| {
            (
                idx,
                cabin_core::resolve_language_standards(&pkg.package.language),
            )
        })
        .collect()
}

fn plan_with_standards(graph: &PackageGraph, dialect: Dialect) -> Result<BuildGraph, BuildError> {
    let tc = toolchain_with_cc();
    let standards = standards_for(graph);
    let mut req = plan_request(graph, &tc, "/abs/build");
    req.language_standards = &standards;
    req.dialect = dialect;
    plan(&req)
}

fn target_with_language(
    name: &str,
    kind: TargetKind,
    sources: &[&str],
    deps: &[&str],
    language: cabin_core::LanguageStandardSettings,
) -> CoreTarget {
    let mut t = target(name, kind, sources, deps);
    t.language = language;
    t
}

#[test]
fn compile_actions_carry_per_target_effective_standards() {
    use cabin_core::{
        CStandard, CxxStandard, LanguageStandard, LanguageStandardSettings, StandardDeclaration,
    };
    let package = Package::new(
        pkg_name("demo"),
        version(),
        vec![
            target_with_language(
                "core",
                TargetKind::Library,
                &["src/core.cc"],
                &[],
                LanguageStandardSettings {
                    cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
                    // Keep the interface at the package default so the
                    // c++14 consumer below stays compatible.
                    interface_cxx_standard: Some(StandardDeclaration::Declared(interface_req(
                        CxxStandard::Cxx14,
                    ))),
                    ..Default::default()
                },
            ),
            // Declare only the C standard target-level so the C++
            // side exercises the package tier.
            target_with_language(
                "app",
                TargetKind::Executable,
                &["src/main.cc", "src/util.c"],
                &["core"],
                LanguageStandardSettings {
                    c_standard: Some(StandardDeclaration::Declared(CStandard::C11)),
                    ..Default::default()
                },
            ),
        ],
        Vec::new(),
    )
    .unwrap()
    .with_language(LanguageStandardSettings {
        cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx14)),
        ..Default::default()
    });
    let graph = single_package_graph(package, "/abs/proj");
    let bg = plan_with_standards(&graph, Dialect::GnuLike).unwrap();

    crate::validate_planned_standards(&bg).unwrap();
    // `core` overrides the package default with c++20.
    let core_compile = compile_for(&bg, "/core/");
    assert_eq!(
        core_compile.standard,
        LanguageStandard::Cxx(CxxStandard::Cxx20)
    );
    // `app`'s C++ source inherits the package-level c++14; its C
    // source uses its target-level c11.
    let compiles = compile_actions(&bg);
    let app_cxx = compiles
        .iter()
        .find(|c| c.source.as_str().ends_with("main.cc"))
        .unwrap();
    assert_eq!(app_cxx.standard, LanguageStandard::Cxx(CxxStandard::Cxx14));
    let app_c = compiles
        .iter()
        .find(|c| c.source.as_str().ends_with("util.c"))
        .unwrap();
    assert_eq!(app_c.standard, LanguageStandard::C(CStandard::C11));
    // The lowered compile database spells both.
    let cc = bg
        .compile_commands
        .iter()
        .find(|c| c.file.as_str().ends_with("main.cc"))
        .unwrap();
    assert!(cc.arguments.iter().any(|a| a == "-std=c++14"));
    let c = bg
        .compile_commands
        .iter()
        .find(|c| c.file.as_str().ends_with("util.c"))
        .unwrap();
    assert!(c.arguments.iter().any(|a| a == "-std=c11"));
}

#[test]
fn msvc_dialect_rejects_standards_without_stable_flag() {
    use cabin_core::{CxxStandard, LanguageStandardSettings, StandardDeclaration};
    let package = Package::new(
        pkg_name("demo"),
        version(),
        vec![target_with_language(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            &[],
            LanguageStandardSettings {
                cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx26)),
                ..Default::default()
            },
        )],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    // Planning records the violation (deferred so `cabin check` can
    // prune dependency compiles first) and omits the un-lowerable
    // compile-commands entry; surfacing it is
    // `validate_planned_standards`' job.
    let bg = plan_with_standards(&graph, Dialect::Msvc).unwrap();
    assert_eq!(bg.standard_violations.len(), 1);
    assert_matches!(
        bg.standard_violations[0].error,
        PlannedStandardError::StandardUnsupportedOnMsvcDialect {
            standard: "c++26",
            ..
        }
    );
    assert!(
        bg.compile_commands.is_empty(),
        "a compile without a stable /std: flag has no lowerable argv"
    );
    let err = crate::validate_planned_standards(&bg).unwrap_err();
    match err {
        BuildError::PlannedStandard(PlannedStandardError::StandardUnsupportedOnMsvcDialect {
            standard,
            ..
        }) => {
            assert_eq!(standard, "c++26");
        }
        other => panic!("expected StandardUnsupportedOnMsvcDialect, got {other}"),
    }
    // The same plan succeeds on the GNU dialect, with no violations
    // and a normal compile-commands entry.
    let bg = plan_with_standards(&graph, Dialect::GnuLike).unwrap();
    assert!(bg.standard_violations.is_empty());
    assert_eq!(bg.compile_commands.len(), 1);
    crate::validate_planned_standards(&bg).unwrap();
}

#[test]
fn gnu_extensions_spell_the_gnu_std_flag_per_target() {
    use cabin_core::{CStandard, CxxStandard, LanguageStandardSettings, StandardDeclaration};
    let package = Package::new(
        pkg_name("demo"),
        version(),
        vec![
            // `core` opts in at target level (and overrides the
            // level); `app` stays on the ISO spelling.  Two targets
            // in one build differ in both level and gnu-extensions.
            target_with_language(
                "core",
                TargetKind::Library,
                &["src/core.cc"],
                &[],
                LanguageStandardSettings {
                    cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
                    gnu_extensions: Some(cabin_core::GnuExtensions::On),
                    ..Default::default()
                },
            ),
            target_with_language(
                "app",
                TargetKind::Executable,
                &["src/main.cc", "src/util.c"],
                &["core"],
                LanguageStandardSettings {
                    c_standard: Some(StandardDeclaration::Declared(CStandard::C17)),
                    ..Default::default()
                },
            ),
        ],
        Vec::new(),
    )
    .unwrap()
    .with_language(LanguageStandardSettings {
        cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
        ..Default::default()
    });
    let graph = single_package_graph(package, "/abs/proj");
    let bg = plan_with_standards(&graph, Dialect::GnuLike).unwrap();
    assert!(bg.standard_violations.is_empty());
    let flag_for = |suffix: &str| {
        let cc = bg
            .compile_commands
            .iter()
            .find(|c| c.file.as_str().ends_with(suffix))
            .unwrap();
        cc.arguments[3].clone()
    };
    assert_eq!(flag_for("core.cc"), "-std=gnu++20");
    assert_eq!(flag_for("main.cc"), "-std=c++20");
    assert_eq!(flag_for("util.c"), "-std=c17");
}

#[test]
fn msvc_dialect_rejects_gnu_extensions_at_planning_time() {
    use cabin_core::{CxxStandard, LanguageStandardSettings, StandardDeclaration};
    let package = Package::new(
        pkg_name("demo"),
        version(),
        vec![target_with_language(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            &[],
            LanguageStandardSettings {
                // c++20 has a stable /std: flag; only the
                // gnu-extensions request is unsatisfiable.
                cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
                gnu_extensions: Some(cabin_core::GnuExtensions::On),
                ..Default::default()
            },
        )],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    // Recorded (not failed eagerly) for the same check-rewrite
    // reason as the missing-spelling case, and never silently
    // ignored: the un-honorable compile-commands entry is omitted.
    let bg = plan_with_standards(&graph, Dialect::Msvc).unwrap();
    assert_eq!(bg.standard_violations.len(), 1);
    assert_matches!(
        bg.standard_violations[0].error,
        PlannedStandardError::GnuExtensionsUnsupportedOnMsvcDialect { .. }
    );
    assert!(
        bg.compile_commands.is_empty(),
        "a gnu-extensions compile cannot be honored on the MSVC dialect"
    );
    let err = crate::validate_planned_standards(&bg).unwrap_err();
    match &err {
        BuildError::PlannedStandard(
            PlannedStandardError::GnuExtensionsUnsupportedOnMsvcDialect { target },
        ) => {
            assert_eq!(target, "demo:app");
            let message = err.to_string();
            assert!(
                message.contains("no GNU dialect mode")
                    && message.contains("remove `gnu-extensions`")
                    && message.contains(r#"`"if-available"`"#)
                    && message.contains("GCC/Clang"),
                "unexpected message: {message}"
            );
        }
        other => panic!("expected GnuExtensionsUnsupportedOnMsvcDialect, got {other}"),
    }
    // The same plan succeeds on the GNU dialect with the GNU
    // spelling.
    let bg = plan_with_standards(&graph, Dialect::GnuLike).unwrap();
    assert!(bg.standard_violations.is_empty());
    assert!(
        bg.compile_commands[0]
            .arguments
            .iter()
            .any(|a| a == "-std=gnu++20")
    );
    crate::validate_planned_standards(&bg).unwrap();
}

/// `"if-available"` takes the GNU spelling on the GNU dialect, like
/// `true`, and the plain `/std:` flag on the MSVC dialect, where `true`
/// is refused.
#[test]
fn gnu_extensions_if_available_spells_gnu_only_where_the_dialect_has_it() {
    use cabin_core::{
        CStandard, CxxStandard, GnuExtensions, LanguageStandardSettings, StandardDeclaration,
    };
    let package = Package::new(
        pkg_name("demo"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.cc", "src/util.c"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap()
    .with_language(LanguageStandardSettings {
        c_standard: Some(StandardDeclaration::Declared(CStandard::C11)),
        cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx17)),
        gnu_extensions: Some(GnuExtensions::IfAvailable),
        ..Default::default()
    });
    let graph = single_package_graph(package, "/abs/proj");
    let flags = |dialect| {
        let bg = plan_with_standards(&graph, dialect).unwrap();
        assert!(bg.standard_violations.is_empty());
        crate::validate_planned_standards(&bg).unwrap();
        let flag_for = |suffix: &str| {
            let cc = bg
                .compile_commands
                .iter()
                .find(|c| c.file.as_str().ends_with(suffix))
                .unwrap();
            cc.arguments
                .iter()
                .find(|a| a.starts_with("-std=") || a.starts_with("/std:"))
                .unwrap()
                .clone()
        };
        (flag_for("main.cc"), flag_for("util.c"))
    };
    assert_eq!(
        flags(Dialect::GnuLike),
        ("-std=gnu++17".to_owned(), "-std=gnu11".to_owned())
    );
    assert_eq!(
        flags(Dialect::Msvc),
        ("/std:c++17".to_owned(), "/std:c11".to_owned())
    );
}

/// Clang reads the database and does not know the flag `cl` needs.
#[test]
fn the_database_spells_msvc_cxx23_for_clang() {
    use cabin_core::{
        CompilerKind, CxxStandard, LanguageStandardSettings, StandardDeclaration,
        parse_cxx_version_output,
    };
    let package = Package::new(
        pkg_name("demo"),
        version(),
        vec![target_with_language(
            "app",
            TargetKind::Executable,
            &["main.cc"],
            &[],
            LanguageStandardSettings {
                cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx23)),
                ..Default::default()
            },
        )],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let bg = plan_with_standards(&graph, Dialect::Msvc).unwrap();
    let built = cabin_driver::compile_argv(Dialect::Msvc, compile_for(&bg, "/main.cc")).unwrap();
    let mut recorded = bg.compile_commands[0].arguments.clone();
    assert!(
        recorded.contains(&"/std:c++23preview".to_owned()),
        "{recorded:?}"
    );
    for word in &mut recorded {
        if word == "/std:c++23preview" {
            "/std:c++23".clone_into(word);
        }
    }
    assert_eq!(recorded, built);

    // The other compilers of this dialect only warn about the flag.
    let toolchain = toolchain();
    for (kind, version, refused) in [
        (CompilerKind::Msvc, "19.52.36530", 0),
        (CompilerKind::Msvc, "19.51.36248", 1),
        (CompilerKind::ClangCl, "23.1.7", 1),
    ] {
        let identity = cabin_core::CompilerIdentity {
            kind,
            ..parse_cxx_version_output(&format!("clang version {version}"))
        };
        let mut req = plan_request(&graph, &toolchain, "/abs/build");
        req.dialect = Dialect::Msvc;
        req.cxx_identity = Some(&identity);
        let planned = plan(&req).unwrap();
        assert_eq!(planned.standard_violations.len(), refused, "{identity:?}");
    }
}

#[test]
fn interface_requirement_blocks_lower_consumer() {
    use cabin_core::{CxxStandard, LanguageStandardSettings, StandardDeclaration};
    let package = Package::new(
        pkg_name("demo"),
        version(),
        vec![
            target_with_language(
                "core",
                TargetKind::Library,
                &["src/core.cc"],
                &[],
                LanguageStandardSettings {
                    cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
                    ..Default::default()
                },
            ),
            target_with_language(
                "app",
                TargetKind::Executable,
                &["src/main.cc"],
                &["core"],
                LanguageStandardSettings {
                    cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx17)),
                    ..Default::default()
                },
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    // Planning records the incompatibility (deferred so the
    // `cabin check` rewrite can prune dependency compiles first);
    // surfacing it is `validate_planned_standards`' job.
    let bg = plan_with_standards(&graph, Dialect::GnuLike).unwrap();
    assert_eq!(bg.standard_violations.len(), 1);
    let err = crate::validate_planned_standards(&bg).unwrap_err();
    match err {
        BuildError::PlannedStandard(PlannedStandardError::IncompatibleLanguageStandard(
            payload,
        )) => {
            assert_eq!(payload.consumer, "demo:app");
            assert_eq!(payload.dependency, "demo:core");
            assert_eq!(payload.required, "c++20 or newer");
            assert!(
                payload
                    .requirement_source
                    .contains("effective implementation standard"),
                "unexpected source: {}",
                payload.requirement_source
            );
        }
        other => panic!("expected IncompatibleLanguageStandard, got {other}"),
    }
}

#[test]
fn interface_maximum_blocks_newer_consumer() {
    use cabin_core::{
        CxxStandard, InterfaceRequirement, LanguageStandardSettings, StandardDeclaration,
        StandardRequirement,
    };
    let package = Package::new(
        pkg_name("demo"),
        version(),
        vec![
            target_with_language(
                "legacy",
                TargetKind::Library,
                &["src/legacy.cc"],
                &[],
                LanguageStandardSettings {
                    cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx14)),
                    interface_cxx_standard: Some(StandardDeclaration::Declared(
                        InterfaceRequirement::Requirement(
                            StandardRequirement::bounded(
                                CxxStandard::Cxx11,
                                Some(CxxStandard::Cxx14),
                            )
                            .unwrap(),
                        ),
                    )),
                    ..Default::default()
                },
            ),
            target_with_language(
                "app",
                TargetKind::Executable,
                &["src/main.cc"],
                &["legacy"],
                LanguageStandardSettings {
                    cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx17)),
                    ..Default::default()
                },
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let bg = plan_with_standards(&graph, Dialect::GnuLike).unwrap();
    assert_eq!(bg.standard_violations.len(), 1);
    match &bg.standard_violations[0].error {
        PlannedStandardError::IncompatibleLanguageStandard(payload) => {
            assert_eq!(
                payload.kind,
                crate::InterfaceViolationKind::AboveMaximum { max: "c++14" }
            );
        }
        other => panic!("expected InterfaceIncompatibility, got {other:?}"),
    }
    let err = crate::validate_planned_standards(&bg).unwrap_err();
    match err {
        BuildError::PlannedStandard(PlannedStandardError::IncompatibleLanguageStandard(
            payload,
        )) => {
            assert_eq!(payload.required, "c++11..c++14");
            let message = payload.to_string();
            assert!(
                message.contains("lower `demo:app`'s C++ standard to at most `c++14`"),
                "expected the lower remedy in: {message}"
            );
            assert!(
                !message.contains("raise `demo:app`"),
                "an above-maximum violation must not suggest raising: {message}"
            );
        }
        other => panic!("expected IncompatibleLanguageStandard, got {other}"),
    }

    // A consumer inside the range plans cleanly.
    let package = Package::new(
        pkg_name("demo"),
        version(),
        vec![
            target_with_language(
                "legacy",
                TargetKind::Library,
                &["src/legacy.cc"],
                &[],
                LanguageStandardSettings {
                    cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx14)),
                    interface_cxx_standard: Some(StandardDeclaration::Declared(
                        InterfaceRequirement::Requirement(
                            StandardRequirement::bounded(
                                CxxStandard::Cxx11,
                                Some(CxxStandard::Cxx14),
                            )
                            .unwrap(),
                        ),
                    )),
                    ..Default::default()
                },
            ),
            target_with_language(
                "app",
                TargetKind::Executable,
                &["src/main.cc"],
                &["legacy"],
                LanguageStandardSettings {
                    cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx14)),
                    ..Default::default()
                },
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let bg = plan_with_standards(&graph, Dialect::GnuLike).unwrap();
    assert!(bg.standard_violations.is_empty());
    crate::validate_planned_standards(&bg).unwrap();
}

#[test]
fn package_level_interface_range_binds_compiled_targets_without_that_language() {
    use cabin_core::{
        CxxStandard, InterfaceRequirement, LanguageStandardSettings, StandardDeclaration,
        StandardRequirement,
    };
    // The library compiles only C and declares nothing itself; the
    // package-level interface default is what caps C++ consumers
    // (the D6 mapping applies it to every library-like
    // target), so the always-on layer must enforce it here too -
    // otherwise the per-edge override could silence a range
    // violation, which it must never be able to do.
    let mut package = Package::new(
        pkg_name("demo"),
        version(),
        vec![
            target("clib", TargetKind::Library, &["src/clib.c"], &[]),
            target_with_language(
                "app",
                TargetKind::Executable,
                &["src/main.cc"],
                &["clib"],
                LanguageStandardSettings {
                    cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx17)),
                    ..Default::default()
                },
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    package.language.interface_cxx_standard = Some(StandardDeclaration::Declared(
        InterfaceRequirement::Requirement(
            StandardRequirement::bounded(CxxStandard::Cxx11, Some(CxxStandard::Cxx14)).unwrap(),
        ),
    ));
    let graph = single_package_graph(package, "/abs/proj");
    let bg = plan_with_standards(&graph, Dialect::GnuLike).unwrap();
    assert_eq!(bg.standard_violations.len(), 1);
    match &bg.standard_violations[0].error {
        PlannedStandardError::IncompatibleLanguageStandard(payload) => {
            assert_eq!(
                payload.kind,
                crate::InterfaceViolationKind::AboveMaximum { max: "c++14" }
            );
        }
        other => panic!("expected InterfaceIncompatibility, got {other:?}"),
    }
}

#[test]
fn interface_override_unblocks_consumer() {
    use cabin_core::{LanguageStandard, LanguageStandardSettings};
    let package = Package::new(
        pkg_name("demo"),
        version(),
        vec![
            target_with_language(
                "core",
                TargetKind::Library,
                &["src/core.cc", "src/codec.c"],
                &[],
                LanguageStandardSettings {
                    c_standard: Some(StandardDeclaration::Declared(CStandard::C17)),
                    interface_c_standard: Some(StandardDeclaration::Declared(interface_req(
                        CStandard::C11,
                    ))),
                    cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
                    interface_cxx_standard: Some(StandardDeclaration::Declared(interface_req(
                        CxxStandard::Cxx17,
                    ))),
                    ..Default::default()
                },
            ),
            target_with_language(
                "app",
                TargetKind::Executable,
                &["src/main.cc", "src/util.c"],
                &["core"],
                LanguageStandardSettings {
                    c_standard: Some(StandardDeclaration::Declared(CStandard::C11)),
                    cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx17)),
                    ..Default::default()
                },
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let bg = plan_with_standards(&graph, Dialect::GnuLike).unwrap();
    crate::validate_planned_standards(&bg).unwrap();
    let actions = compile_actions(&bg);
    for (file, expected) in [
        ("codec.c", LanguageStandard::C(CStandard::C17)),
        ("core.cc", LanguageStandard::Cxx(CxxStandard::Cxx20)),
        ("util.c", LanguageStandard::C(CStandard::C11)),
        ("main.cc", LanguageStandard::Cxx(CxxStandard::Cxx17)),
    ] {
        let action = actions.iter().find(|a| a.source.ends_with(file)).unwrap();
        assert_eq!(action.standard, expected, "{file}");
    }

    // Lower just one consumer standard below its interface minimum.
    for (c, cxx, language, min) in [
        (CStandard::C99, CxxStandard::Cxx17, "C", "c11"),
        (CStandard::C11, CxxStandard::Cxx14, "C++", "c++17"),
    ] {
        let mut graph = graph.clone();
        let app = &mut graph.packages[0].package.targets[1];
        app.language.c_standard = Some(StandardDeclaration::Declared(c));
        app.language.cxx_standard = Some(StandardDeclaration::Declared(cxx));
        let bg = plan_with_standards(&graph, Dialect::GnuLike).unwrap();
        assert_eq!(bg.standard_violations.len(), 1);
        let err = crate::validate_planned_standards(&bg).unwrap_err();
        let BuildError::PlannedStandard(PlannedStandardError::IncompatibleLanguageStandard(
            payload,
        )) = err
        else {
            panic!("unexpected standards error: {err}");
        };
        assert_eq!(payload.language, language);
        assert_eq!(
            payload.kind,
            crate::InterfaceViolationKind::BelowMinimum { min }
        );
    }
}

#[test]
fn pure_c_dependency_imposes_no_cxx_requirement() {
    use cabin_core::{CxxStandard, LanguageStandardSettings, StandardDeclaration};
    let package = Package::new(
        pkg_name("demo"),
        version(),
        vec![
            target("clib", TargetKind::Library, &["src/clib.c"], &[]),
            target_with_language(
                "app",
                TargetKind::Executable,
                &["src/main.cc"],
                &["clib"],
                LanguageStandardSettings {
                    cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx14)),
                    ..Default::default()
                },
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    // The C library declares no interface, and its c11 is irrelevant
    // to the consumer's C++ side; `app` compiles no C sources, so its
    // effective C standard never compares against the dependency.
    let bg = plan_with_standards(&graph, Dialect::GnuLike).unwrap();
    crate::validate_planned_standards(&bg).unwrap();
}

#[test]
fn package_level_implementation_default_creates_no_relevance() {
    use cabin_core::{CxxStandard, LanguageStandardSettings, StandardDeclaration};
    // Dependency package declares a package-level cxx-standard, but
    // its library target carries only C sources: no C++ relevance,
    // so the c++17 consumer plans fine.
    let dep_proj = Package::new(
        pkg_name("greet"),
        version(),
        vec![target("greet", TargetKind::Library, &["src/greet.c"], &[])],
        Vec::new(),
    )
    .unwrap()
    .with_language(LanguageStandardSettings {
        cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
        ..Default::default()
    });
    let app_proj = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            &["greet"],
        )],
        vec![dep("greet", "../greet")],
    )
    .unwrap();
    let greet_pkg = make_pkg("greet", "/abs/greet", dep_proj, vec![]);
    let app_pkg = make_pkg("app", "/abs/app", app_proj, vec![0]);
    let graph = graph_with(vec![greet_pkg, app_pkg], vec![1], Some(1));
    let bg = plan_with_standards(&graph, Dialect::GnuLike).unwrap();
    crate::validate_planned_standards(&bg).unwrap();
}

#[test]
fn header_only_package_interface_standard_binds_consumers() {
    use cabin_core::{CxxStandard, LanguageStandardSettings, StandardDeclaration};
    let dep_proj = Package::new(
        pkg_name("hdrs"),
        version(),
        vec![target_with_includes(
            "hdrs",
            TargetKind::HeaderOnly,
            &[],
            &["include"],
            &[],
        )],
        Vec::new(),
    )
    .unwrap()
    .with_language(LanguageStandardSettings {
        interface_cxx_standard: Some(StandardDeclaration::Declared(interface_req(
            CxxStandard::Cxx20,
        ))),
        ..Default::default()
    });
    let app_proj = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            &["hdrs"],
        )],
        vec![dep("hdrs", "../hdrs")],
    )
    .unwrap();
    let hdrs_pkg = make_pkg("hdrs", "/abs/hdrs", dep_proj, vec![]);
    let app_pkg = make_pkg("app", "/abs/app", app_proj, vec![0]);
    let graph = graph_with(vec![hdrs_pkg, app_pkg], vec![1], Some(1));
    let bg = plan_with_standards(&graph, Dialect::GnuLike).unwrap();
    assert_eq!(bg.standard_violations.len(), 1);
    let err = crate::validate_planned_standards(&bg).unwrap_err();
    match err {
        BuildError::PlannedStandard(PlannedStandardError::IncompatibleLanguageStandard(
            payload,
        )) => {
            assert_eq!(payload.dependency, "hdrs:hdrs");
            assert_eq!(payload.required, "c++20 or newer");
            assert!(
                payload
                    .requirement_source
                    .contains("package-level interface standard"),
                "unexpected source: {}",
                payload.requirement_source
            );
        }
        other => panic!("expected IncompatibleLanguageStandard, got {other}"),
    }
}

#[test]
fn dependency_internal_interface_violation_is_pruned_by_check() {
    use cabin_core::{CxxStandard, LanguageStandardSettings, StandardDeclaration};
    // app (c++20) -> liba (impl c++17) -> libb (interface c++20):
    // the incompatible pair is liba/libb, recorded on liba's compile.
    // `cabin build` of app surfaces it; `cabin check` of app prunes
    // liba's compiles and with them the violation.
    let leaf_proj = Package::new(
        pkg_name("libb"),
        version(),
        vec![target_with_language(
            "libb",
            TargetKind::Library,
            &["src/b.cc"],
            &[],
            LanguageStandardSettings {
                cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
                ..Default::default()
            },
        )],
        Vec::new(),
    )
    .unwrap();
    let mid_proj = Package::new(
        pkg_name("liba"),
        version(),
        vec![target_with_language(
            "liba",
            TargetKind::Library,
            &["src/a.cc"],
            &["libb"],
            LanguageStandardSettings {
                cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx17)),
                ..Default::default()
            },
        )],
        vec![dep("libb", "../libb")],
    )
    .unwrap();
    let app_proj = Package::new(
        pkg_name("app"),
        version(),
        vec![target_with_language(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            &["liba"],
            LanguageStandardSettings {
                cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
                ..Default::default()
            },
        )],
        vec![dep("liba", "../liba")],
    )
    .unwrap();
    let leaf_pkg = make_pkg("libb", "/abs/libb", leaf_proj, vec![]);
    let mid_pkg = make_pkg("liba", "/abs/liba", mid_proj, vec![0]);
    let app_pkg = make_pkg("app", "/abs/app", app_proj, vec![1]);
    let graph = graph_with(vec![leaf_pkg, mid_pkg, app_pkg], vec![2], Some(2));
    let bg = plan_with_standards(&graph, Dialect::GnuLike).unwrap();
    assert_eq!(bg.standard_violations.len(), 1);
    let object = &bg.standard_violations[0].object;
    match &bg.standard_violations[0].error {
        PlannedStandardError::IncompatibleLanguageStandard(payload) => {
            assert_eq!(payload.consumer, "liba:liba");
            assert_eq!(payload.dependency, "libb:libb");
            assert!(
                object.starts_with("/abs/build/dev/packages/liba"),
                "violation must sit on the consumer's own compile, got {object}"
            );
        }
        other => panic!("expected InterfaceIncompatibility, got {other:?}"),
    }
    // A full build still surfaces the incompatibility...
    assert!(crate::validate_planned_standards(&bg).is_err());
    // ...while checking only `app` prunes liba's compiles and with
    // them the dependency-internal violation.
    let checked = crate::into_check_graph(bg, &[PathBuf::from("/abs/build/dev/packages/app")]);
    assert!(checked.standard_violations.is_empty());
    crate::validate_planned_standards(&checked).unwrap();

    // A check does compile liba's module source, with libb's headers.
    let mut graph = graph;
    let cxx = |standard| Some(StandardDeclaration::Declared(standard));
    graph.packages[0].package.targets[0].language.cxx_standard = cxx(CxxStandard::Cxx23);
    let liba = &mut graph.packages[1].package.targets[0];
    liba.language.cxx_standard = cxx(CxxStandard::Cxx20);
    liba.sources.push(Utf8PathBuf::from("src/m.cppm"));
    let tc = toolchain_with_cc();
    let standards = standards_for(&graph);
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.language_standards = &standards;
    req.modules = Ok(cabin_driver::ModuleSupport {
        format: cabin_driver::ModuleFormat::Clang,
        scanner: None,
        scan_compiler: None,
    });
    let bg = plan(&req).unwrap();
    let checked = crate::into_check_graph(bg, &[PathBuf::from("/abs/build/dev/packages/app")]);
    assert_eq!(checked.standard_violations.len(), 1);
}

#[test]
fn requested_standards_follow_the_planned_selection() {
    use cabin_core::{CxxStandard, LanguageStandardSettings, StandardDeclaration};
    // Two executables; only `app` is selected.  The sibling's c++23
    // must not appear in the requested set - it is never planned, so
    // it must not gate toolchain validation (`cabin run --bin app`).
    let package = Package::new(
        pkg_name("demo"),
        version(),
        vec![
            target("app", TargetKind::Executable, &["src/main.cc"], &[]),
            target_with_language(
                "exotic",
                TargetKind::Executable,
                &["src/exotic.cc"],
                &[],
                LanguageStandardSettings {
                    cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx23)),
                    ..Default::default()
                },
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain();
    let standards = standards_for(&graph);
    let plan_for = |selected: Option<Vec<ManifestTargetSelector>>| {
        let mut req = plan_request(&graph, &tc, "/abs/build");
        req.language_standards = &standards;
        req.selected = selected;
        plan(&req).unwrap()
    };

    let narrowed = plan_for(Some(vec![ManifestTargetSelector::parse("app")]));
    let requested = crate::requested_standards_of(&narrowed);
    assert_eq!(
        requested.cxx,
        std::collections::BTreeSet::from([CxxStandard::Cxx17]),
        "the unbuilt sibling's c++23 must not gate validation"
    );
    assert!(requested.c.is_empty());

    // The default selection plans both executables, so both
    // standards are requested.
    let full = plan_for(None);
    let requested = crate::requested_standards_of(&full);
    assert_eq!(
        requested.cxx,
        std::collections::BTreeSet::from([CxxStandard::Cxx17, CxxStandard::Cxx23])
    );
}

#[test]
fn flag_conflicts_scope_to_planned_compiles() {
    use cabin_core::{
        CxxStandard, LanguageStandardSettings, SourceLanguage, StandardDeclaration,
        StandardFlagConflict,
    };
    // `exotic` declares a target-level cxx-standard while the package
    // flags pin one via `-std=`: the candidate covers only `exotic`'s
    // compiles, so selecting `app` must plan without a violation.
    let package = Package::new(
        pkg_name("demo"),
        version(),
        vec![
            target("app", TargetKind::Executable, &["src/main.cc"], &[]),
            target_with_language(
                "exotic",
                TargetKind::Executable,
                &["src/exotic.cc"],
                &[],
                LanguageStandardSettings {
                    cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
                    ..Default::default()
                },
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let conflicts: HashMap<usize, Vec<StandardFlagConflict>> = HashMap::from([(
        0,
        vec![StandardFlagConflict {
            package: "demo".to_owned(),
            language: SourceLanguage::Cxx,
            field: "cxx-standard",
            flag_list: "cxxflags",
            flag: "-std=c++17".to_owned(),
            target: Some("exotic".to_owned()),
        }],
    )]);
    let tc = toolchain();
    let standards = standards_for(&graph);
    let plan_for = |selected: Option<Vec<ManifestTargetSelector>>| {
        let mut req = plan_request(&graph, &tc, "/abs/build");
        req.language_standards = &standards;
        req.standard_flag_conflicts = &conflicts;
        req.selected = selected;
        plan(&req).unwrap()
    };

    // Only `app` planned: the candidate's scope is never compiled.
    let narrowed = plan_for(Some(vec![ManifestTargetSelector::parse("app")]));
    assert!(narrowed.standard_violations.is_empty());
    crate::validate_planned_standards(&narrowed).unwrap();

    // Default selection plans `exotic` too: the conflict surfaces.
    let full = plan_for(None);
    assert_matches!(
        full.standard_violations.first().map(|v| &v.error),
        Some(PlannedStandardError::StandardFlagConflict(_))
    );
    let err = crate::validate_planned_standards(&full).unwrap_err();
    assert!(
        std::error::Error::source(&err).is_some_and(|s| s.to_string().contains("cxx-standard")),
        "the typed conflict must stay on the error chain: {err}"
    );
}

// ---------------------------------------------------------------------------
// standard-compat pass (D13 over resolved edges)
// ---------------------------------------------------------------------------

use crate::standard_compat::{
    DeclScope, EdgeRequirement, RequirementOrigin, StandardCompatViolation,
};
use cabin_core::{CStandard, CxxStandard, StandardDeclaration};

/// A library package named `name` exposing one same-named target,
/// compiled from one C++ source at `impl_std`, with the given
/// interface declaration (target level).
fn cxx_lib_package(
    name: &str,
    impl_std: CxxStandard,
    interface: Option<cabin_core::InterfaceRequirement<CxxStandard>>,
    deps: &[cabin_core::TargetDep],
) -> Package {
    let mut lib = target(name, TargetKind::Library, &["src/lib.cc"], &[]);
    lib.language.cxx_standard = Some(StandardDeclaration::Declared(impl_std));
    lib.language.interface_cxx_standard = interface.map(StandardDeclaration::Declared);
    lib.deps = deps.to_vec();
    Package::new(pkg_name(name), version(), vec![lib], Vec::new()).unwrap()
}

/// An `app` package whose executable target depends on the given
/// references, compiled from one C++ source at c++17.
fn cxx_app_package(deps: &[&str], pkg_deps: Vec<Dependency>) -> Package {
    Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.cc"],
            deps,
        )],
        pkg_deps,
    )
    .unwrap()
}

/// Two-package graph: `app` (primary, index 0) depending on `dep`
/// (index 1).
fn app_dep_graph(app: Package, dep_pkg: Package, dep_name: &str) -> PackageGraph {
    graph_with(
        vec![
            make_pkg("app", "/abs/app", app, vec![1]),
            make_pkg(dep_name, &format!("/abs/{dep_name}"), dep_pkg, vec![]),
        ],
        vec![0],
        Some(0),
    )
}

fn standard_compat_violations(graph: &PackageGraph) -> Vec<StandardCompatViolation> {
    let tc = toolchain_with_cc();
    let mut req = plan_request(graph, &tc, "/abs/app/build");
    req.standard_compat = true;
    plan(&req).unwrap().standard_compat_violations
}

/// Opt-out no-op: with `standard_compat: false` (as `cabin tidy`
/// sets it) a graph carrying a clear violation records no
/// violations.
#[test]
fn standard_compat_off_records_nothing() {
    let graph = app_dep_graph(
        cxx_app_package(&["lib"], vec![dep("lib", "../lib")]),
        cxx_lib_package(
            "lib",
            CxxStandard::Cxx20,
            Some(interface_req(CxxStandard::Cxx20)),
            &[],
        ),
        "lib",
    );
    let tc = toolchain();
    let bg = plan(&plan_request(&graph, &tc, "/abs/app/build")).unwrap();
    assert!(bg.standard_compat_violations.is_empty());
}

/// D9 row 2 / D13: an explicit interface minimum above the
/// consumer's effective level violates the edge, with the origin at
/// the dependency's own declaration.
#[test]
fn standard_compat_reports_direct_interface_minimum_violation() {
    let graph = app_dep_graph(
        cxx_app_package(&["lib"], vec![dep("lib", "../lib")]),
        cxx_lib_package(
            "lib",
            CxxStandard::Cxx20,
            Some(interface_req(CxxStandard::Cxx20)),
            &[],
        ),
        "lib",
    );
    let violations = standard_compat_violations(&graph);
    assert_eq!(violations.len(), 1);
    let w = &violations[0];
    assert_eq!(w.consumer, "app:app");
    assert_eq!(w.language, SourceLanguage::Cxx);
    assert_eq!(w.consumer_standard, "c++17");
    assert_eq!(w.consumer_site.field, "cxx-standard");
    assert_eq!(w.consumer_site.scope, DeclScope::Target("app".to_owned()));
    assert_eq!(
        w.consumer_site.manifest_path,
        PathBuf::from("/abs/app/cabin.toml")
    );
    assert_eq!(w.dependency, "lib:lib");
    assert_eq!(w.requirement, EdgeRequirement::Min("c++20"));
    assert_eq!(w.origin_target, "lib:lib");
    assert_eq!(w.chain, vec!["lib:lib".to_owned()]);
    let RequirementOrigin::Declared { site } = &w.origin else {
        panic!("expected a declared origin, got {:?}", w.origin);
    };
    assert_eq!(site.field, "interface-cxx-standard");
    assert_eq!(site.scope, DeclScope::Target("lib".to_owned()));
    assert_eq!(site.manifest_path, PathBuf::from("/abs/lib/cabin.toml"));
    assert!(!w.dependency_is_registry);
}

/// A consuming package's `ignore-interface-standard = true` edge
/// still evaluates - the violation is recorded, marked `ignored`,
/// so the CLI can report the edge as unchecked instead of failing.
#[test]
fn standard_compat_marks_ignored_edge_violations() {
    let mut graph = app_dep_graph(
        cxx_app_package(&["lib"], vec![dep("lib", "../lib")]),
        cxx_lib_package(
            "lib",
            CxxStandard::Cxx20,
            Some(interface_req(CxxStandard::Cxx20)),
            &[],
        ),
        "lib",
    );
    assert!(!standard_compat_violations(&graph)[0].ignored);
    graph.packages[0].deps[0].ignore_interface_standard = true;
    let violations = standard_compat_violations(&graph);
    assert_eq!(violations.len(), 1);
    let v = &violations[0];
    assert!(v.ignored);
    assert_eq!(
        v.consumer_manifest_path,
        PathBuf::from("/abs/app/cabin.toml")
    );
}

/// `consumer_is_registry` follows the package that declares the
/// edge, independently of `dependency_is_registry`: the CLI keys
/// unchecked-edge visibility on who owns the override.
#[test]
fn standard_compat_records_consumer_and_dependency_origins_separately() {
    let mut graph = app_dep_graph(
        cxx_app_package(&["lib"], vec![dep("lib", "../lib")]),
        cxx_lib_package(
            "lib",
            CxxStandard::Cxx20,
            Some(interface_req(CxxStandard::Cxx20)),
            &[],
        ),
        "lib",
    );
    for (consumer, dependency) in [
        (PackageKind::Local, PackageKind::Registry),
        (PackageKind::Registry, PackageKind::Local),
    ] {
        graph.packages[0].kind = consumer;
        graph.packages[1].kind = dependency;
        let v = &standard_compat_violations(&graph)[0];
        assert_eq!(v.consumer_is_registry, consumer == PackageKind::Registry);
        assert_eq!(
            v.dependency_is_registry,
            dependency == PackageKind::Registry
        );
    }
}

/// The opt-out only counts on package-dependency edges the
/// consuming target could resolve through (the planner's own
/// visibility rule): a flag on an activated `[dev-dependencies]`
/// edge must not suppress an ordinary target's `[dependencies]`
/// edge to the same package.
#[test]
fn standard_compat_dev_edge_flag_does_not_cover_ordinary_targets() {
    let mut graph = app_dep_graph(
        cxx_app_package(&["lib"], vec![dep("lib", "../lib")]),
        cxx_lib_package(
            "lib",
            CxxStandard::Cxx20,
            Some(interface_req(CxxStandard::Cxx20)),
            &[],
        ),
        "lib",
    );
    // A second, dev-kind package edge to the same dependency
    // carries the opt-out; the Normal edge does not.
    graph.packages[0]
        .deps
        .push(cabin_workspace::DependencyEdge {
            index: 1,
            kind: cabin_core::DependencyKind::Dev,
            condition: None,
            ignore_interface_standard: true,
            targets: std::collections::BTreeSet::new(),
        });
    let violations = standard_compat_violations(&graph);
    assert_eq!(violations.len(), 1);
    assert!(
        !violations[0].ignored,
        "a dev-only opt-out must not cover an executable's edge"
    );
}

/// The opt-out must sit on the package-dependency entry that
/// resolution actually selected (`resolve_target_dep`: Normal
/// wins): a dev-only target consuming a package declared under
/// both kinds resolves through the Normal entry, so an opt-out on
/// the dev entry alone suppresses nothing - until the Normal
/// entry is gone and the dev entry is the one selected.
#[test]
fn standard_compat_matches_override_to_the_selected_edge() {
    let app = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app_test",
            TargetKind::Test,
            &["src/main.cc"],
            &["lib"],
        )],
        vec![dep("lib", "../lib")],
    )
    .unwrap();
    let mut graph = app_dep_graph(
        app,
        cxx_lib_package(
            "lib",
            CxxStandard::Cxx20,
            Some(interface_req(CxxStandard::Cxx20)),
            &[],
        ),
        "lib",
    );
    // Both kinds of package edge exist; only the dev entry opts
    // out.
    graph.packages[0]
        .deps
        .push(cabin_workspace::DependencyEdge {
            index: 1,
            kind: cabin_core::DependencyKind::Dev,
            condition: None,
            ignore_interface_standard: true,
            targets: std::collections::BTreeSet::new(),
        });
    let tc = toolchain_with_cc();
    let on = enabled(&[(0, &["lib"])]);
    let violations_of = |graph: &PackageGraph, lib_enabled: bool| {
        let mut req = plan_request(graph, &tc, "/abs/app/build");
        req.standard_compat = true;
        req.selected = Some(vec![ManifestTargetSelector::parse("app_test")]);
        req.enabled_optional_deps = lib_enabled.then_some(&on);
        plan(&req).unwrap().standard_compat_violations
    };
    // The Normal entry is the one selected, not optional or optional
    // and enabled.
    for optional in [false, true] {
        graph.packages[0].package.dependencies[0].optional = optional;
        let violations = violations_of(&graph, optional);
        assert_eq!(violations.len(), 1);
        assert!(
            !violations[0].ignored,
            "resolution selected the [dependencies] entry, whose edge does not opt out"
        );
        assert_eq!(
            violations[0].override_section.as_deref(),
            Some("[dependencies]")
        );
    }
    // With the Normal entry optional and not enabled, and then with
    // its edge gone, the dev-only target resolves through the dev
    // entry and its opt-out applies.
    for normal_edge_in_graph in [true, false] {
        graph.packages[0].deps.retain(|pkg_edge| {
            normal_edge_in_graph || pkg_edge.kind == cabin_core::DependencyKind::Dev
        });
        let violations = violations_of(&graph, false);
        assert_eq!(violations.len(), 1);
        assert!(violations[0].ignored);
        assert_eq!(
            violations[0].override_section.as_deref(),
            Some("[dev-dependencies]")
        );
    }
}

/// A conditional dependency entry's edge names its
/// condition-qualified table in the violation, so the override
/// remedy never points at a top-level table that
/// `Package::validate_dependencies` would reject as a duplicate.
#[test]
fn standard_compat_names_the_conditional_table_for_cfg_edges() {
    let mut graph = app_dep_graph(
        cxx_app_package(&["lib"], vec![dep("lib", "../lib")]),
        cxx_lib_package(
            "lib",
            CxxStandard::Cxx20,
            Some(interface_req(CxxStandard::Cxx20)),
            &[],
        ),
        "lib",
    );
    // The edge is active on the platform the plan builds for.
    let os = "linux";
    graph.packages[0].deps[0].condition =
        Some(cabin_core::Condition::parse_cfg(&format!("cfg(os = \"{os}\")")).unwrap());
    let violations = standard_compat_violations(&graph);
    assert_eq!(violations.len(), 1);
    assert_eq!(
        violations[0].override_section,
        Some(format!("[target.'cfg(os = \"{os}\")'.dependencies]"))
    );
}

/// The graph holds every platform's edges, so a target dependency
/// reached only through an edge gated to another platform does not
/// resolve on this one, and turns into a link once it is.
#[test]
fn target_deps_resolve_through_edges_active_on_the_planned_platform() {
    let mut graph = app_dep_graph(
        cxx_app_package(&["lib"], vec![dep("lib", "../lib")]),
        cxx_lib_package("lib", CxxStandard::Cxx20, None, &[]),
        "lib",
    );
    graph.packages[0].deps[0].condition =
        Some(cabin_core::Condition::parse_cfg(r#"cfg(os = "plan9")"#).unwrap());
    let tc = toolchain_with_cc();
    let req = plan_request(&graph, &tc, "/abs/app/build");
    assert_matches!(
        plan(&req).unwrap_err(),
        BuildError::UnknownTargetReference(reference) if reference == "lib"
    );

    let mut req = plan_request(&graph, &tc, "/abs/app/build");
    req.platform.os = "plan9".to_owned();
    plan(&req).unwrap();
}

/// D9 row 4: a compiled dependency with *no* interface
/// declaration imposes nothing at this layer - deliberately unlike
/// the build-time enforcement, whose implementation-standard
/// fallback still records its own violation for the same graph.
#[test]
fn standard_compat_imposes_nothing_for_compiled_without_declaration() {
    let graph = app_dep_graph(
        cxx_app_package(&["lib"], vec![dep("lib", "../lib")]),
        cxx_lib_package("lib", CxxStandard::Cxx20, None, &[]),
        "lib",
    );
    let tc = toolchain();
    let mut req = plan_request(&graph, &tc, "/abs/app/build");
    req.standard_compat = true;
    let bg = plan(&req).unwrap();
    assert!(bg.standard_compat_violations.is_empty());
    // The build-time layer still catches it through its documented
    // implementation-standard fallback - the two layers differ here,
    // as `docs/language-standards.md` documents.
    assert_matches!(
        bg.standard_violations.first().map(|v| &v.error),
        Some(PlannedStandardError::IncompatibleLanguageStandard(_))
    );
}

/// D9 row 1: `interface-cxx-standard = "none"` is forbidden -
/// unsatisfiable at every consumer level.
#[test]
fn standard_compat_reports_declared_none_as_forbidden() {
    let graph = app_dep_graph(
        cxx_app_package(&["lib"], vec![dep("lib", "../lib")]),
        cxx_lib_package(
            "lib",
            CxxStandard::Cxx20,
            Some(cabin_core::InterfaceRequirement::None),
            &[],
        ),
        "lib",
    );
    let violations = standard_compat_violations(&graph);
    assert_eq!(violations.len(), 1);
    let w = &violations[0];
    assert_eq!(w.requirement, EdgeRequirement::Forbidden);
    let RequirementOrigin::DeclaredNone { site } = &w.origin else {
        panic!("expected a declared-none origin, got {:?}", w.origin);
    };
    assert_eq!(site.field, "interface-cxx-standard");
}

/// D10 / Example 3's mechanism: a requirement declared two
/// levels down reaches the consumer through a public edge, and the
/// provenance chain names every hop down to the origin declaration.
#[test]
fn standard_compat_propagates_through_public_edges_with_provenance() {
    let bottom = cxx_lib_package(
        "libb",
        CxxStandard::Cxx20,
        Some(interface_req(CxxStandard::Cxx20)),
        &[],
    );
    let middle = cxx_lib_package(
        "liba",
        CxxStandard::Cxx20,
        None,
        &[cabin_core::TargetDep {
            reference: "libb".to_owned(),
            public: true,
        }],
    );
    let app = cxx_app_package(&["liba"], vec![dep("liba", "../liba")]);
    let graph = graph_with(
        vec![
            make_pkg("app", "/abs/app", app, vec![1]),
            make_pkg("liba", "/abs/liba", middle, vec![2]),
            make_pkg("libb", "/abs/libb", bottom, vec![]),
        ],
        vec![0],
        Some(0),
    );
    let violations = standard_compat_violations(&graph);
    // `liba` itself compiles c++20, so only the app edge violates.
    assert_eq!(violations.len(), 1);
    let w = &violations[0];
    assert_eq!(w.consumer, "app:app");
    assert_eq!(w.dependency, "liba:liba");
    assert_eq!(w.origin_target, "libb:libb");
    assert_eq!(
        w.chain,
        vec!["liba:liba".to_owned(), "libb:libb".to_owned()]
    );
    assert_eq!(w.requirement, EdgeRequirement::Min("c++20"));
    assert_matches!(w.origin, RequirementOrigin::Declared { .. });
}

/// D10: private edges do not propagate - the same graph with a
/// private `liba -> libb` edge is clean at every consumer.
#[test]
fn standard_compat_does_not_propagate_through_private_edges() {
    let bottom = cxx_lib_package(
        "libb",
        CxxStandard::Cxx20,
        Some(interface_req(CxxStandard::Cxx20)),
        &[],
    );
    let middle = cxx_lib_package(
        "liba",
        CxxStandard::Cxx20,
        None,
        &[cabin_core::TargetDep::private("libb")],
    );
    let app = cxx_app_package(&["liba"], vec![dep("liba", "../liba")]);
    let graph = graph_with(
        vec![
            make_pkg("app", "/abs/app", app, vec![1]),
            make_pkg("liba", "/abs/liba", middle, vec![2]),
            make_pkg("libb", "/abs/libb", bottom, vec![]),
        ],
        vec![0],
        Some(0),
    );
    assert!(standard_compat_violations(&graph).is_empty());
    // The build-time check follows the same visibility: `app` sees
    // `liba`'s headers but not `libb`'s.
    let tc = toolchain_with_cc();
    let bg = plan(&plan_request(&graph, &tc, "/abs/app/build")).unwrap();
    let seen_by_app: Vec<&str> = bg
        .standard_violations
        .iter()
        .filter_map(|v| match &v.error {
            PlannedStandardError::IncompatibleLanguageStandard(payload)
                if payload.consumer == "app:app" =>
            {
                Some(payload.dependency.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(seen_by_app, ["liba:liba"]);
}

/// D9 row 3: a header-only dependency without an interface
/// declaration infers its minimum from its (target-level)
/// implementation standard, and the origin says so.
#[test]
fn standard_compat_reports_header_only_inference() {
    let mut hdr = target("hdr", TargetKind::HeaderOnly, &[], &[]);
    hdr.language.cxx_standard = Some(StandardDeclaration::Declared(CxxStandard::Cxx20));
    let hdr_pkg = Package::new(pkg_name("hdr"), version(), vec![hdr], Vec::new()).unwrap();
    let graph = app_dep_graph(
        cxx_app_package(&["hdr"], vec![dep("hdr", "../hdr")]),
        hdr_pkg,
        "hdr",
    );
    let violations = standard_compat_violations(&graph);
    assert_eq!(violations.len(), 1);
    let w = &violations[0];
    assert_eq!(w.dependency, "hdr:hdr");
    assert_eq!(w.requirement, EdgeRequirement::Min("c++20"));
    let RequirementOrigin::HeaderOnlyInference { site } = &w.origin else {
        panic!("expected header-only inference, got {:?}", w.origin);
    };
    assert_eq!(site.field, "cxx-standard");
    assert_eq!(site.scope, DeclScope::Target("hdr".to_owned()));
}

/// D13: a mixed-language consumer checks every language it
/// compiles on the same edge, and each violated language reports
/// separately (sorted C before C++).
#[test]
fn standard_compat_reports_each_violated_language_separately() {
    let mut w_lib = target("w", TargetKind::Library, &["src/w.c"], &[]);
    w_lib.language.c_standard = Some(StandardDeclaration::Declared(CStandard::C17));
    w_lib.language.interface_c_standard =
        Some(StandardDeclaration::Declared(interface_req(CStandard::C17)));
    w_lib.language.interface_cxx_standard = Some(StandardDeclaration::Declared(interface_req(
        CxxStandard::Cxx23,
    )));
    let w_pkg = Package::new(pkg_name("w"), version(), vec![w_lib], Vec::new()).unwrap();
    let app = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.c", "src/main.cc"],
            &["w"],
        )],
        vec![dep("w", "../w")],
    )
    .unwrap();
    let graph = app_dep_graph(app, w_pkg, "w");
    let violations = standard_compat_violations(&graph);
    assert_eq!(violations.len(), 2);
    assert_eq!(violations[0].language, SourceLanguage::C);
    assert_eq!(violations[0].consumer_standard, "c11");
    assert_eq!(violations[0].requirement, EdgeRequirement::Min("c17"));
    assert_eq!(violations[1].language, SourceLanguage::Cxx);
    assert_eq!(violations[1].consumer_standard, "c++17");
    assert_eq!(violations[1].requirement, EdgeRequirement::Min("c++23"));
    assert_eq!(violations[0].dependency, violations[1].dependency);
}

/// D9 row 6: a C consumer of a C++-only dependency with no
/// declared C interface hits the strict cross-language default.
#[test]
fn standard_compat_reports_strict_cxx_to_c_default() {
    let cxxlib = cxx_lib_package("cxxlib", CxxStandard::Cxx17, None, &[]);
    let app = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.c"],
            &["cxxlib"],
        )],
        vec![dep("cxxlib", "../cxxlib")],
    )
    .unwrap();
    let graph = app_dep_graph(app, cxxlib, "cxxlib");
    let violations = standard_compat_violations(&graph);
    assert_eq!(violations.len(), 1);
    let w = &violations[0];
    assert_eq!(w.language, SourceLanguage::C);
    assert_eq!(w.requirement, EdgeRequirement::Forbidden);
    assert_eq!(w.origin, RequirementOrigin::CrossLanguageDefault);
}

/// `app`, whose target compiles `sources`, depending on `c` (offered to C
/// only), on `cxx` (offered to C++ only) and on `again`, which offers its
/// own headers to both and depends on `c` over a public edge.  Each defines
/// a macro for its consumers and has a folder of headers.
fn split_graph(sources: &[&str], deps: &[&str], defines: [&str; 2]) -> PackageGraph {
    use cabin_core::InterfaceRequirement::None as NotOffered;
    let library = |name: &str, source: &str, define: &str, deps: &[cabin_core::TargetDep]| {
        let mut lib = target_with_includes(name, TargetKind::Library, &[source], &["include"], &[]);
        lib.interface_defines = vec![define.to_owned()];
        lib.deps = deps.to_vec();
        lib
    };
    let mut c = library("c", "src/c.c", defines[0], &[]);
    c.language.interface_cxx_standard = Some(StandardDeclaration::Declared(NotOffered));
    let mut cxx = library("cxx", "src/cxx.cc", defines[1], &[]);
    cxx.language.interface_c_standard = Some(StandardDeclaration::Declared(NotOffered));
    let public = cabin_core::TargetDep {
        reference: "c".to_owned(),
        public: true,
    };
    let again = library("again", "src/again.c", "AGAIN", &[public]);
    let app = target("app", TargetKind::Executable, sources, deps);
    let package = Package::new(
        pkg_name("app"),
        version(),
        vec![c, cxx, again, app],
        Vec::new(),
    );
    single_package_graph(package.unwrap(), "/abs/app")
}

/// A target of both languages uses a library offered to one of them: that
/// language's compiles see it, the other's do not, and assembly sees every
/// library.
#[test]
fn a_library_is_seen_by_the_language_it_is_offered_to() {
    let sources = ["src/part.c", "src/main.cc", "src/jump.S"];
    let graph = split_graph(&sources, &["c", "cxx"], ["C_ONLY", "CXX_ONLY"]);
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/app/build");
    req.standard_compat = true;
    let bg = plan(&req).unwrap();
    assert_eq!(bg.standard_compat_violations, []);
    assert_eq!(bg.standard_violations, []);
    assert_eq!(compile_for(&bg, "src/part.c").arguments.defines, ["C_ONLY"]);
    assert_eq!(
        compile_for(&bg, "src/main.cc").arguments.defines,
        ["CXX_ONLY"]
    );
    let assembly = bg.actions.iter().find_map(|action| match action {
        BuildAction::Assemble(assemble) => Some(&assemble.defines),
        _ => None,
    });
    assert_eq!(assembly.unwrap(), &["CXX_ONLY", "C_ONLY"]);
}

/// Two libraries that no source sees together can define one macro
/// differently, until a source sees both.
#[test]
fn definitions_conflict_only_where_a_source_sees_both() {
    let tc = toolchain_with_cc();
    for (sources, conflicts) in [
        (&["src/part.c", "src/main.cc"][..], 0),
        (&["src/part.c", "src/main.cc", "src/jump.S"], 1),
    ] {
        let graph = split_graph(sources, &["c", "cxx"], ["MODE=1", "MODE=2"]);
        let bg = plan(&plan_request(&graph, &tc, "/abs/app/build")).unwrap();
        assert_eq!(bg.standard_violations.len(), conflicts, "{sources:?}");
    }
}

/// Assembly sees every library, so a conflict that only it meets is not
/// recorded a second time for C, which has a source on Windows alone.
#[test]
fn a_conflict_that_only_assembly_sees_is_recorded_once() {
    let tc = toolchain_with_cc();
    let sources = ["src/main.cc", "src/jump.S", "src/part.c"];
    let deps = ["c", "cxx", "again"];
    let mut graph = split_graph(&sources, &deps, ["MODE=1", "CXX_ONLY"]);
    let [_, _, again, app] = &mut graph.packages[0].package.targets[..] else {
        panic!("four targets");
    };
    again.interface_defines = vec!["MODE=2".to_owned()];
    again.language.interface_cxx_standard = Some(StandardDeclaration::Declared(
        cabin_core::InterfaceRequirement::None,
    ));
    let windows = cabin_core::ConditionalSources {
        condition: cabin_core::Condition::parse_cfg(r#"cfg(family = "windows")"#).unwrap(),
        sources: vec![app.sources.pop().unwrap()],
    };
    app.conditional_sources.push(windows);
    for (family, conflicts) in [("unix", 1), ("windows", 2)] {
        let mut request = plan_request(&graph, &tc, "/abs/app/build");
        request.platform.family = family.to_owned();
        let violations = plan(&request).unwrap().standard_violations;
        assert_eq!(violations.len(), conflicts, "{family}: {violations:?}");
    }
}

/// Leaving a language out of one edge does not let it reach the library
/// over another: `again` offers its headers to C++ and re-exports `c`,
/// which does not.
#[test]
fn a_reexport_to_a_language_the_library_is_not_offered_to_is_reported() {
    let sources = ["src/part.c", "src/main.cc"];
    let graph = split_graph(&sources, &["c", "again"], ["C_ONLY", "CXX_ONLY"]);
    let violations = standard_compat_violations(&graph);
    assert_eq!(violations.len(), 1);
    let w = &violations[0];
    assert_eq!(
        (w.dependency.as_str(), w.language),
        ("app:again", SourceLanguage::Cxx)
    );
    assert_eq!(w.requirement, EdgeRequirement::Forbidden);
}

/// A target with sources of one language keeps the check for it, whatever
/// language the library is offered to.
#[test]
fn a_target_of_one_language_cannot_use_a_library_offered_to_the_other() {
    for (sources, dependency, language) in [
        (["src/part.c", "src/view.m"], "cxx", SourceLanguage::C),
        (["src/main.cc", "src/view.mm"], "c", SourceLanguage::Cxx),
    ] {
        let graph = split_graph(&sources, &[dependency], ["C_ONLY", "CXX_ONLY"]);
        let violations = standard_compat_violations(&graph);
        assert_eq!(violations.len(), 1, "{sources:?}");
        assert_eq!(violations[0].language, language);
        assert_eq!(violations[0].requirement, EdgeRequirement::Forbidden);
    }
}

/// What a library re-exports sets no standard for a language that does not
/// see the library, and does for the other.
#[test]
fn a_language_does_not_reach_past_a_library_it_does_not_see() {
    let tc = toolchain_with_cc();
    for (between, seen) in [("src/between.c", "part.c"), ("src/between.cc", "main.cc")] {
        let mut below = target("below", TargetKind::Library, &["src/below.c"], &[]);
        below.language.c_standard = Some(StandardDeclaration::Declared(CStandard::C17));
        below.language.interface_c_standard =
            Some(StandardDeclaration::Declared(interface_req(CStandard::C17)));
        below.language.interface_cxx_standard = Some(StandardDeclaration::Declared(interface_req(
            CxxStandard::Cxx23,
        )));
        let mut middle = target("middle", TargetKind::Library, &[between], &[]);
        middle.deps = vec![cabin_core::TargetDep {
            reference: "below".to_owned(),
            public: true,
        }];
        if seen == "part.c" {
            middle.language.interface_cxx_standard = Some(StandardDeclaration::Declared(
                cabin_core::InterfaceRequirement::None,
            ));
        }
        let sources = ["src/part.c", "src/main.cc"];
        let app = target("app", TargetKind::Executable, &sources, &["middle"]);
        let targets = vec![below, middle, app];
        let package = Package::new(pkg_name("p"), version(), targets, Vec::new()).unwrap();
        let graph = single_package_graph(package, "/abs/p");
        let bg = plan(&plan_request(&graph, &tc, "/abs/p/build")).unwrap();
        let objects = bg.standard_violations.iter().map(|v| &v.object);
        let of_app: Vec<_> = objects
            .filter(|object| object.iter().any(|part| part == "app"))
            .collect();
        assert_eq!(of_app.len(), 1, "{of_app:?}");
        assert!(of_app[0].as_str().contains(seen), "{of_app:?}");
    }
}

/// Only C++ imports modules, so those of a library that is not offered to
/// C++ are out of reach, though C sources see its headers.
#[test]
fn a_library_not_offered_to_cxx_offers_no_module() {
    use cabin_core::InterfaceRequirement::None as NotOffered;
    let cxx20 = Some(StandardDeclaration::Declared(CxxStandard::Cxx20));
    let tc = toolchain_with_cc();
    for offered in [true, false] {
        let mut engine = target("engine", TargetKind::Library, &["src/engine.cppm"], &[]);
        engine.language.cxx_standard = cxx20;
        engine.language.interface_c_standard =
            Some(StandardDeclaration::Declared(interface_req(CStandard::C11)));
        if !offered {
            engine.language.interface_cxx_standard =
                Some(StandardDeclaration::Declared(NotOffered));
        }
        let sources = ["src/part.c", "src/main.cc"];
        let mut app = target("app", TargetKind::Executable, &sources, &["engine"]);
        app.language.cxx_standard = cxx20;
        let targets = vec![engine, app];
        let package = Package::new(pkg_name("app"), version(), targets, Vec::new()).unwrap();
        let graph = single_package_graph(package, "/abs/app");
        let mut req = plan_request(&graph, &tc, "/abs/app/build");
        req.modules = Ok(cabin_driver::ModuleSupport {
            format: cabin_driver::ModuleFormat::Clang,
            scanner: Some(Utf8PathBuf::from("/usr/bin/clang-scan-deps")),
            scan_compiler: None,
        });
        let bg = plan(&req).unwrap();
        let reach = bg.actions.iter().find_map(|action| match action {
            BuildAction::Collate(collate) if collate.target == "app:app" => {
                Some(collate.dependencies.iter().map(|(_, visible)| *visible))
            }
            _ => None,
        });
        assert_eq!(reach.unwrap().collect::<Vec<_>>(), [offered]);
    }
}

/// `ignore-interface-standard` shows the library, and what it re-exports,
/// to every source, on a dev-dependency of a test as well.
#[test]
fn an_unchecked_edge_leaves_no_language_out() {
    use cabin_core::DependencyKind::{Dev, Normal};
    let library = |name: &str, sources: &[&str], define: &str| {
        let mut lib = target(name, TargetKind::Library, sources, &[]);
        lib.interface_defines = vec![define.to_owned()];
        lib
    };
    let tc = toolchain_with_cc();
    for (sources, user, kind) in [
        (&["a.cc"][..], TargetKind::Executable, Normal),
        (&["a.cc"], TargetKind::Test, Dev),
        (&["a.c", "a.cc"], TargetKind::Executable, Normal),
    ] {
        let inner = library("inner", &["inner.cc"], "INNER");
        let mut lib = library("lib", sources, "LIB");
        lib.deps = vec![cabin_core::TargetDep {
            reference: "inner".to_owned(),
            public: true,
        }];
        let lib = Package::new(pkg_name("lib"), version(), vec![inner, lib], Vec::new()).unwrap();
        // Hidden from C, so that the two languages see different libraries.
        let beside = library("beside", &["beside.cc"], "BESIDE");
        let app = target("app", user, &["main.c", "main.cc"], &["lib:lib", "beside"]);
        let mut edge = dep("lib", "../lib");
        edge.kind = kind;
        edge.ignore_interface_standard = true;
        let app = Package::new(pkg_name("app"), version(), vec![beside, app], vec![edge]);
        let mut graph = app_dep_graph(app.unwrap(), lib, "lib");
        graph.packages[0].deps[0].kind = kind;
        graph.packages[0].deps[0].ignore_interface_standard = true;
        let mut req = plan_request(&graph, &tc, "/abs/app/build");
        req.selected = Some(vec![ManifestTargetSelector::parse("app:app")]);
        req.standard_compat = true;
        let bg = plan(&req).unwrap();
        assert!(bg.standard_compat_violations.iter().all(|v| v.ignored));
        for (source, seen) in [
            ("main.c", &["LIB", "INNER"][..]),
            ("main.cc", &["BESIDE", "LIB", "INNER"]),
        ] {
            let defines = &compile_for(&bg, source).arguments.defines;
            assert_eq!(defines, seen, "{source}, {user:?}, {sources:?}");
        }
    }
}

/// Only a library is offered to a language: what an executable re-exports
/// stays checked for both.
#[test]
fn an_executable_dependency_leaves_no_language_out() {
    let sources = ["src/part.c", "src/main.cc"];
    let mut graph = split_graph(&sources, &["tool"], ["C_ONLY", "CXX_ONLY"]);
    let mut tool = target("tool", TargetKind::Executable, &["src/tool.cc"], &[]);
    tool.deps = vec![cabin_core::TargetDep {
        reference: "cxx".to_owned(),
        public: true,
    }];
    graph.packages[0].package.targets.push(tool);
    let violations = standard_compat_violations(&graph);
    assert_eq!(violations.len(), 1, "{violations:?}");
    assert_eq!(violations[0].dependency, "app:tool");
    assert_eq!(violations[0].language, SourceLanguage::C);
}

/// Which languages a library is offered to follows the standards and the
/// interface that its own package declares.
#[test]
fn a_library_is_offered_as_its_package_declares() {
    use cabin_core::LanguageStandardSettings;
    let mut lib = target("lib", TargetKind::Library, &["lib.c"], &[]);
    lib.language = LanguageStandardSettings::default();
    lib.interface_defines = vec!["LIB".to_owned()];
    let lib = Package::new(pkg_name("lib"), version(), vec![lib], Vec::new());
    let lib = lib.unwrap().with_language(LanguageStandardSettings {
        c_standard: Some(StandardDeclaration::Declared(CStandard::C11)),
        interface_cxx_standard: Some(StandardDeclaration::Declared(
            cabin_core::InterfaceRequirement::None,
        )),
        ..LanguageStandardSettings::default()
    });
    let sources = ["part.c", "main.cc"];
    let app = target("app", TargetKind::Executable, &sources, &["lib"]);
    let edges = vec![dep("lib", "../lib")];
    let app = Package::new(pkg_name("app"), version(), vec![app], edges).unwrap();
    let graph = app_dep_graph(app, lib, "lib");
    let (tc, standards) = (toolchain_with_cc(), standards_for(&graph));
    let mut req = plan_request(&graph, &tc, "/abs/app/build");
    req.language_standards = &standards;
    req.standard_compat = true;
    let bg = plan(&req).unwrap();
    assert_eq!(bg.standard_compat_violations, []);
    assert_eq!(compile_for(&bg, "part.c").arguments.defines, ["LIB"]);
    let none: [&str; 0] = [];
    assert_eq!(compile_for(&bg, "main.cc").arguments.defines, none);
}

/// D13's vacuous case plus D10 propagation: a header-only
/// consumer's own edges never violate, but requirements flow
/// through it to the compiling consumer above, chain included.
#[test]
fn standard_compat_chains_through_header_only_dependencies() {
    let libb = cxx_lib_package(
        "libb",
        CxxStandard::Cxx20,
        Some(interface_req(CxxStandard::Cxx20)),
        &[],
    );
    let mut hdr = target("hdr", TargetKind::HeaderOnly, &[], &[]);
    hdr.language.interface_c_standard =
        Some(StandardDeclaration::Declared(interface_req(CStandard::C99)));
    hdr.deps = vec![cabin_core::TargetDep {
        reference: "libb".to_owned(),
        public: true,
    }];
    let hdr_pkg = Package::new(pkg_name("hdr"), version(), vec![hdr], Vec::new()).unwrap();
    let app = cxx_app_package(&["hdr"], vec![dep("hdr", "../hdr")]);
    let graph = graph_with(
        vec![
            make_pkg("app", "/abs/app", app, vec![1]),
            make_pkg("hdr", "/abs/hdr", hdr_pkg, vec![2]),
            make_pkg("libb", "/abs/libb", libb, vec![]),
        ],
        vec![0],
        Some(0),
    );
    let violations = standard_compat_violations(&graph);
    assert_eq!(violations.len(), 1);
    let w = &violations[0];
    assert_eq!(w.consumer, "app:app");
    assert_eq!(w.dependency, "hdr:hdr");
    assert_eq!(w.origin_target, "libb:libb");
    assert_eq!(w.chain, vec!["hdr:hdr".to_owned(), "libb:libb".to_owned()]);
}

/// Workspace-inherited declarations cite the workspace root
/// manifest: the consumer's standard and the origin's interface
/// both carry `Workspace` / `Package` scopes with the manifest that
/// actually declares the value.
#[test]
fn standard_compat_sites_follow_declaration_tiers() {
    // app: no target-level cxx standard; the package opted into the
    // workspace default (rewritten to `Inherited` by the loader).
    let mut app_target = target("app", TargetKind::Executable, &["src/main.cc"], &["lib"]);
    app_target.language = Default::default();
    let mut app = Package::new(
        pkg_name("app"),
        version(),
        vec![app_target],
        vec![dep("lib", "../lib")],
    )
    .unwrap();
    app.language.cxx_standard = Some(StandardDeclaration::Inherited(CxxStandard::Cxx17));
    // lib: package-level interface declaration (no target override).
    let mut lib_target = target("lib", TargetKind::Library, &["src/lib.cc"], &[]);
    lib_target.language.cxx_standard = Some(StandardDeclaration::Declared(CxxStandard::Cxx20));
    let mut lib = Package::new(pkg_name("lib"), version(), vec![lib_target], Vec::new()).unwrap();
    lib.language.interface_cxx_standard = Some(StandardDeclaration::Declared(interface_req(
        CxxStandard::Cxx20,
    )));
    let mut graph = app_dep_graph(app, lib, "lib");
    // Not the loaded root, which `graph_with` takes from the first
    // package.
    graph.packages[0].inherits_from = Some(PathBuf::from("/abs/cabin.toml"));
    let tc = toolchain();
    let standards = standards_for(&graph);
    let mut req = plan_request(&graph, &tc, "/abs/app/build");
    req.language_standards = &standards;
    req.standard_compat = true;
    let violations = plan(&req).unwrap().standard_compat_violations;
    assert_eq!(violations.len(), 1);
    let w = &violations[0];
    assert_eq!(w.consumer_standard, "c++17");
    assert_eq!(w.consumer_site.scope, DeclScope::Workspace);
    assert_eq!(
        w.consumer_site.manifest_path,
        PathBuf::from("/abs/cabin.toml")
    );
    let RequirementOrigin::Declared { site } = &w.origin else {
        panic!("expected a declared origin, got {:?}", w.origin);
    };
    assert_eq!(site.scope, DeclScope::Package);
    assert_eq!(site.manifest_path, PathBuf::from("/abs/lib/cabin.toml"));
}

/// D9 row 5: the permissive C-to-C++ default - a pure-C
/// library with no C++ implementation and no C++ interface
/// declaration imposes nothing on C++ consumers, so the pass stays
/// silent.
#[test]
fn standard_compat_permissive_c_to_cxx_default_imposes_nothing() {
    let mut c_lib = target("clib", TargetKind::Library, &["src/c.c"], &[]);
    c_lib.language.c_standard = Some(StandardDeclaration::Declared(CStandard::C17));
    let c_pkg = Package::new(pkg_name("clib"), version(), vec![c_lib], Vec::new()).unwrap();
    let graph = app_dep_graph(
        cxx_app_package(&["clib"], vec![dep("clib", "../clib")]),
        c_pkg,
        "clib",
    );
    assert!(standard_compat_violations(&graph).is_empty());
}

/// Example 2's diamond: two consumers at different levels
/// share one dependency; only the too-old consumer's edge is
/// violated - a compatible sibling edge neither rescues nor taints
/// it (D13 is per edge).
#[test]
fn standard_compat_diamond_reports_only_the_violating_edge() {
    let z = cxx_lib_package(
        "z",
        CxxStandard::Cxx20,
        Some(interface_req(CxxStandard::Cxx20)),
        &[],
    );
    let x = cxx_app_package(&["z"], vec![dep("z", "../z")]);
    let mut y_target = target("y", TargetKind::Executable, &["src/main.cc"], &["z"]);
    y_target.language.cxx_standard = Some(StandardDeclaration::Declared(CxxStandard::Cxx23));
    let y = Package::new(
        pkg_name("y"),
        version(),
        vec![y_target],
        vec![dep("z", "../z")],
    )
    .unwrap();
    let graph = graph_with(
        vec![
            make_pkg("app", "/abs/app", x, vec![2]),
            make_pkg("y", "/abs/y", y, vec![2]),
            make_pkg("z", "/abs/z", z, vec![]),
        ],
        vec![0, 1],
        Some(0),
    );
    let violations = standard_compat_violations(&graph);
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].consumer, "app:app");
    assert_eq!(violations[0].dependency, "z:z");
    assert_eq!(violations[0].requirement, EdgeRequirement::Min("c++20"));
}

/// One C library shared by a C++ consumer and a C consumer: the
/// C++ side rides the permissive row-5 default (no warning), while
/// the C side violates the library's declared C interface minimum -
/// the two languages are judged independently per edge.
#[test]
fn standard_compat_judges_shared_c_library_per_consumer_language() {
    let mut c_lib = target("clib", TargetKind::Library, &["src/c.c"], &[]);
    c_lib.language.c_standard = Some(StandardDeclaration::Declared(CStandard::C17));
    c_lib.language.interface_c_standard =
        Some(StandardDeclaration::Declared(interface_req(CStandard::C17)));
    let c_pkg = Package::new(pkg_name("clib"), version(), vec![c_lib], Vec::new()).unwrap();
    let cxx_app = cxx_app_package(&["clib"], vec![dep("clib", "../clib")]);
    let mut c_target = target("capp", TargetKind::Executable, &["src/main.c"], &["clib"]);
    c_target.language.c_standard = Some(StandardDeclaration::Declared(CStandard::C11));
    let c_app = Package::new(
        pkg_name("capp"),
        version(),
        vec![c_target],
        vec![dep("clib", "../clib")],
    )
    .unwrap();
    let graph = graph_with(
        vec![
            make_pkg("app", "/abs/app", cxx_app, vec![2]),
            make_pkg("capp", "/abs/capp", c_app, vec![2]),
            make_pkg("clib", "/abs/clib", c_pkg, vec![]),
        ],
        vec![0, 1],
        Some(0),
    );
    let violations = standard_compat_violations(&graph);
    // Only the C consumer's edge is violated; the C++ consumer
    // rides the permissive default silently.
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].consumer, "capp:capp");
    assert_eq!(violations[0].language, SourceLanguage::C);
    assert_eq!(violations[0].requirement, EdgeRequirement::Min("c17"));
}

/// Package-level interface defaults describe a library's public
/// interface: a qualified edge to an executable-like target in a
/// package carrying an `interface-cxx-standard` default takes no
/// requirement from it, while a library target in the same package
/// still does.
#[test]
fn standard_compat_package_interface_default_skips_executable_targets() {
    let mut tool = target("tool", TargetKind::Executable, &["src/tool.cc"], &[]);
    tool.language.cxx_standard = Some(StandardDeclaration::Declared(CxxStandard::Cxx20));
    let mut toollib = target("toollib", TargetKind::Library, &["src/lib.cc"], &[]);
    toollib.language.cxx_standard = Some(StandardDeclaration::Declared(CxxStandard::Cxx20));
    let mut tools_pkg = Package::new(
        pkg_name("tools"),
        version(),
        vec![tool, toollib],
        Vec::new(),
    )
    .unwrap();
    tools_pkg.language.interface_cxx_standard = Some(StandardDeclaration::Declared(interface_req(
        CxxStandard::Cxx20,
    )));
    let app = cxx_app_package(
        &["tools:tool", "tools:toollib"],
        vec![dep("tools", "../tools")],
    );
    let graph = app_dep_graph(app, tools_pkg, "tools");
    let violations = standard_compat_violations(&graph);
    // Only the library edge violates; the executable edge takes no
    // package-level interface default.
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].dependency, "tools:toollib");
    let RequirementOrigin::Declared { site } = &violations[0].origin else {
        panic!("expected a declared origin, got {:?}", violations[0].origin);
    };
    assert_eq!(site.scope, DeclScope::Package);
}

/// An executable-like dependency target has no consumable
/// interface: the strict C++-to-C default never fires for a
/// qualified edge onto it, while the same consumer's edge onto a
/// C++ library still does.
#[test]
fn standard_compat_skips_cross_language_default_of_executable_deps() {
    let mut tool = target("tool", TargetKind::Executable, &["src/tool.cc"], &[]);
    tool.language.cxx_standard = Some(StandardDeclaration::Declared(CxxStandard::Cxx17));
    let tools_pkg = Package::new(pkg_name("tools"), version(), vec![tool], Vec::new()).unwrap();
    let cxxlib = cxx_lib_package("cxxlib", CxxStandard::Cxx17, None, &[]);
    let mut c_app = target(
        "app",
        TargetKind::Executable,
        &["src/main.c"],
        &["tools:tool", "cxxlib"],
    );
    c_app.language.c_standard = Some(StandardDeclaration::Declared(CStandard::C11));
    let app = Package::new(
        pkg_name("app"),
        version(),
        vec![c_app],
        vec![dep("tools", "../tools"), dep("cxxlib", "../cxxlib")],
    )
    .unwrap();
    let graph = graph_with(
        vec![
            make_pkg("app", "/abs/app", app, vec![1, 2]),
            make_pkg("tools", "/abs/tools", tools_pkg, vec![]),
            make_pkg("cxxlib", "/abs/cxxlib", cxxlib, vec![]),
        ],
        vec![0],
        Some(0),
    );
    let violations = standard_compat_violations(&graph);
    // The library edge keeps its row-6 warning; the executable
    // edge is interface-less and stays silent.
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].dependency, "cxxlib:cxxlib");
    assert_eq!(
        violations[0].origin,
        RequirementOrigin::CrossLanguageDefault
    );
}

/// A requirement passing *through* an executable-like target from
/// a library behind it keeps warning: the origin is the library,
/// not the interface-less intermediary.
#[test]
fn standard_compat_keeps_requirements_through_executable_deps() {
    let libb = cxx_lib_package(
        "libb",
        CxxStandard::Cxx20,
        Some(interface_req(CxxStandard::Cxx20)),
        &[],
    );
    let mut tool = target("tool", TargetKind::Executable, &["src/tool.cc"], &[]);
    tool.language.cxx_standard = Some(StandardDeclaration::Declared(CxxStandard::Cxx20));
    tool.deps = vec![cabin_core::TargetDep {
        reference: "libb".to_owned(),
        public: true,
    }];
    let tools_pkg = Package::new(pkg_name("tools"), version(), vec![tool], Vec::new()).unwrap();
    let app = cxx_app_package(&["tools:tool"], vec![dep("tools", "../tools")]);
    let graph = graph_with(
        vec![
            make_pkg("app", "/abs/app", app, vec![1]),
            make_pkg("tools", "/abs/tools", tools_pkg, vec![2]),
            make_pkg("libb", "/abs/libb", libb, vec![]),
        ],
        vec![0],
        Some(0),
    );
    let violations = standard_compat_violations(&graph);
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].dependency, "tools:tool");
    assert_eq!(violations[0].origin_target, "libb:libb");
    assert_eq!(
        violations[0].chain,
        vec!["tools:tool".to_owned(), "libb:libb".to_owned()]
    );
}

/// A C consumer sees a C++ library's headers through a C++-only
/// executable's public edge, so the library's forbidden C requirement
/// (a declared `"none"`, or the strict C++-to-C default) is still
/// reported even though the executable's own C++-to-C default is
/// skipped.
#[test]
fn standard_compat_keeps_forbidden_c_requirements_through_cxx_executable_deps() {
    for interface_c in [Some(cabin_core::InterfaceRequirement::None), None] {
        let mut lib = target("cxxlib", TargetKind::Library, &["src/lib.cc"], &[]);
        lib.language.cxx_standard = Some(StandardDeclaration::Declared(CxxStandard::Cxx17));
        lib.language.interface_c_standard = interface_c.map(StandardDeclaration::Declared);
        let cxxlib = Package::new(pkg_name("cxxlib"), version(), vec![lib], Vec::new()).unwrap();
        let mut tool = target("tool", TargetKind::Executable, &["src/tool.cc"], &[]);
        tool.language.cxx_standard = Some(StandardDeclaration::Declared(CxxStandard::Cxx17));
        tool.deps = vec![cabin_core::TargetDep {
            reference: "cxxlib".to_owned(),
            public: true,
        }];
        let tools_pkg = Package::new(pkg_name("tools"), version(), vec![tool], Vec::new()).unwrap();
        let mut c_app = target(
            "app",
            TargetKind::Executable,
            &["src/main.c"],
            &["tools:tool"],
        );
        c_app.language.c_standard = Some(StandardDeclaration::Declared(CStandard::C11));
        let app = Package::new(
            pkg_name("app"),
            version(),
            vec![c_app],
            vec![dep("tools", "../tools")],
        )
        .unwrap();
        let graph = graph_with(
            vec![
                make_pkg("app", "/abs/app", app, vec![1]),
                make_pkg("tools", "/abs/tools", tools_pkg, vec![2]),
                make_pkg("cxxlib", "/abs/cxxlib", cxxlib, vec![]),
            ],
            vec![0],
            Some(0),
        );
        let violations = standard_compat_violations(&graph);
        assert_eq!(violations.len(), 1, "{interface_c:?}: {violations:?}");
        let w = &violations[0];
        assert_eq!(w.language, SourceLanguage::C);
        assert_eq!(w.dependency, "tools:tool");
        assert_eq!(w.requirement, EdgeRequirement::Forbidden);
        assert_eq!(w.origin_target, "cxxlib:cxxlib");
        assert_eq!(
            w.chain,
            vec!["tools:tool".to_owned(), "cxxlib:cxxlib".to_owned()]
        );
        match (interface_c, &w.origin) {
            (Some(_), RequirementOrigin::DeclaredNone { site }) => {
                assert_eq!(site.field, "interface-c-standard");
            }
            (None, RequirementOrigin::CrossLanguageDefault) => {}
            (_, origin) => panic!("{interface_c:?}: unexpected origin {origin:?}"),
        }
    }
}

/// The pass's inputs are manifest-declared values only: the same
/// graph yields identical C and C++ violations when every
/// toolchain-shaped planner input changes at once (compiler paths,
/// dialect, MSVC include spelling).  No toolchain probing, nothing
/// read from the environment - so a lockfile-loaded graph warns
/// identically on every machine that shares the manifests.
#[test]
fn standard_compat_violations_are_toolchain_independent() {
    let mut w_lib = target("w", TargetKind::Library, &["src/w.c"], &[]);
    w_lib.language.c_standard = Some(StandardDeclaration::Declared(CStandard::C17));
    w_lib.language.interface_c_standard =
        Some(StandardDeclaration::Declared(interface_req(CStandard::C17)));
    w_lib.language.interface_cxx_standard = Some(StandardDeclaration::Declared(interface_req(
        CxxStandard::Cxx23,
    )));
    let w_pkg = Package::new(pkg_name("w"), version(), vec![w_lib], Vec::new()).unwrap();
    let app = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.c", "src/main.cc"],
            &["w"],
        )],
        vec![dep("w", "../w")],
    )
    .unwrap();
    let graph = app_dep_graph(app, w_pkg, "w");

    let gnu_tc = toolchain_with_cc();
    let mut gnu_req = plan_request(&graph, &gnu_tc, "/abs/app/build");
    gnu_req.standard_compat = true;
    let gnu = plan(&gnu_req).unwrap().standard_compat_violations;

    let mut msvc_tc = toolchain_with_cc();
    msvc_tc.cxx.as_mut().unwrap().path = Utf8PathBuf::from("C:/tools/msvc/cl.exe");
    msvc_tc.cc.as_mut().unwrap().path = Utf8PathBuf::from("C:/tools/msvc/cl.exe");
    let mut msvc_req = plan_request(&graph, &msvc_tc, "/abs/app/build");
    msvc_req.dialect = Dialect::Msvc;
    msvc_req.msvc_external_includes = false;
    msvc_req.standard_compat = true;
    let msvc = plan(&msvc_req).unwrap().standard_compat_violations;

    assert_eq!(gnu.len(), 2, "the fixture violates both languages");
    assert_eq!(
        gnu, msvc,
        "violations must not depend on the resolved toolchain or dialect"
    );
}

fn output_conflict(
    targets: Vec<CoreTarget>,
    dialect: Dialect,
    ignores_case: Option<bool>,
) -> Option<(String, String, &'static str)> {
    let package = Package::new(pkg_name("app"), version(), targets, Vec::new()).unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.dialect = dialect;
    let packages = "/abs/proj/build/dev/packages/app/";
    match crate::validate::validate_output_paths_folding(&plan(&req).unwrap(), ignores_case) {
        Ok(()) => None,
        Err(BuildError::OutputPathConflict {
            first,
            second,
            reason,
        }) => Some((
            first.as_str().replace('\\', "/").replace(packages, ""),
            second.as_str().replace('\\', "/").replace(packages, ""),
            reason,
        )),
        Err(other) => panic!("{other}"),
    }
}

/// Outputs are compared as the dialect names them, so a target named
/// like another's artifact collides only where the names meet.
#[test]
fn output_conflicts_follow_the_dialects_file_names() {
    let targets = || {
        vec![
            target("foo", TargetKind::Library, &["src/foo.c"], &[]),
            target(
                "libfoo.a",
                TargetKind::Executable,
                &["src/main.c"],
                &["foo"],
            ),
        ]
    };
    assert_eq!(
        output_conflict(targets(), Dialect::GnuLike, Some(false)),
        Some((
            "libfoo.a".into(),
            "libfoo.a".into(),
            "they are the same file"
        ))
    );
    // MSVC writes `foo.lib` and `libfoo.a.exe`.
    assert_eq!(output_conflict(targets(), Dialect::Msvc, Some(true)), None);

    // An executable named `obj` is a file where objects need a directory,
    // even with `obj-tool`, which bytewise sorts between `obj` and `obj/`.
    let targets = || {
        vec![
            target("foo", TargetKind::Library, &["src/foo.c"], &[]),
            target("obj", TargetKind::Executable, &["src/main.c"], &["foo"]),
            target(
                "obj-tool",
                TargetKind::Executable,
                &["src/tool.c"],
                &["foo"],
            ),
        ]
    };
    assert_eq!(
        output_conflict(targets(), Dialect::GnuLike, Some(false)),
        Some((
            "obj".into(),
            "obj/foo/src/foo.c.o".into(),
            "the second needs a directory where the first is a file"
        ))
    );
    assert_eq!(output_conflict(targets(), Dialect::Msvc, Some(true)), None);
}

/// A source listed twice writes one object twice everywhere.  Sources
/// one letter case apart, such as C `foo.c` and C++ `foo.C`, collide
/// only where the filesystem ignores case.
#[test]
fn output_conflicts_compare_paths_as_the_filesystem_does() {
    let twice = || {
        vec![target(
            "app",
            TargetKind::Executable,
            &["./src/main.c", "src/main.c"],
            &[],
        )]
    };
    for ignores_case in [Some(false), Some(true), None] {
        assert_eq!(
            output_conflict(twice(), Dialect::GnuLike, ignores_case),
            Some((
                "obj/app/src/main.c.o".into(),
                "obj/app/src/main.c.o".into(),
                "they are the same file"
            ))
        );
    }
    let cased = || {
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/foo.C", "src/foo.c"],
            &[],
        )]
    };
    assert_eq!(
        output_conflict(cased(), Dialect::GnuLike, Some(false)),
        None
    );
    for ignores_case in [Some(true), None] {
        assert_eq!(
            output_conflict(cased(), Dialect::GnuLike, ignores_case),
            Some((
                "obj/app/src/foo.C.o".into(),
                "obj/app/src/foo.c.o".into(),
                "they differ only in letter case, which this filesystem ignores"
            ))
        );
    }
}

/// Several executables linking one library share it as an input, and
/// the build context's units live apart from the target context's.
/// `target_outputs` keys each selected library and executable by its
/// full package name and target name, and maps it to the archive or
/// binary the plan produces for it.
#[test]
fn target_outputs_map_each_target_to_its_archive_or_binary() {
    let lib = target("core", TargetKind::Library, &["src/core.cc"], &[]);
    let exe = target("app", TargetKind::Executable, &["src/main.cc"], &["core"]);
    let package = Package::new(
        pkg_name("fmtlib/fmt"),
        version(),
        vec![lib, exe],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/fmt");
    let tc = toolchain();
    let bg = plan(&plan_request(&graph, &tc, "/abs/fmt/build")).unwrap();
    let archive = bg
        .actions
        .iter()
        .find_map(|a| match a {
            BuildAction::Archive(a) => Some(a.output.clone()),
            _ => None,
        })
        .unwrap();
    let binary = bg
        .actions
        .iter()
        .find_map(|a| match a {
            BuildAction::Link(l) => Some(l.output.clone()),
            _ => None,
        })
        .unwrap();
    let key = |t: &str| ("fmtlib/fmt".to_owned(), t.to_owned());
    assert_eq!(
        bg.target_outputs,
        BTreeMap::from([(key("core"), archive), (key("app"), binary.clone())])
    );

    // `core` is built for `app` but not selected.
    let mut req = plan_request(&graph, &tc, "/abs/fmt/build");
    req.selected = Some(vec![ManifestTargetSelector::parse("app")]);
    let bg = plan(&req).unwrap();
    assert_eq!(bg.target_outputs, BTreeMap::from([(key("app"), binary)]));
}

#[test]
fn shared_inputs_and_both_contexts_do_not_conflict() {
    let package = Package::new(
        pkg_name("app"),
        version(),
        vec![
            target("foo", TargetKind::Library, &["src/foo.c"], &[]),
            target("a", TargetKind::Executable, &["src/a.c"], &["foo"]),
            target("b", TargetKind::Executable, &["src/b.c"], &["foo"]),
        ],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.selected = Some(vec![ManifestTargetSelector::parse("a")]);
    let mut bg = plan(&req).unwrap();
    req.selected = None;
    req.build_context = true;
    let target_outputs = bg.target_outputs.clone();
    bg.append(plan(&req).unwrap());
    crate::validate::validate_output_paths_folding(&bg, Some(true)).unwrap();
    // A lookup by name never answers with a build-machine artifact.
    assert_eq!(bg.target_outputs, target_outputs);
}

fn build_script(package: usize, source: &str, libraries: &[(usize, &str)]) -> BuildScript {
    BuildScript {
        package,
        build_context: false,
        source: Utf8PathBuf::from(source),
        libraries: libraries
            .iter()
            .map(|(index, name)| (*index, (*name).to_owned()))
            .collect(),
        flags: ResolvedProfileFlags::default(),
    }
}

/// `app`, package 1, and the `helper` library of package 0, which
/// `app`'s manifest does not depend on.
fn script_graph(helper: CoreTarget) -> PackageGraph {
    let helper = Package::new(pkg_name("helper"), version(), vec![helper], Vec::new()).unwrap();
    let app = Package::new(
        pkg_name("app"),
        version(),
        vec![target("app", TargetKind::Executable, &["src/main.c"], &[])],
        Vec::new(),
    )
    .unwrap()
    .with_language(cabin_core::LanguageStandardSettings {
        gnu_extensions: Some(cabin_core::GnuExtensions::On),
        ..Default::default()
    });
    graph_with(
        vec![
            make_pkg("helper", "/abs/helper", helper, vec![]),
            make_pkg("app", "/abs/app", app, vec![]),
        ],
        vec![1],
        Some(1),
    )
}

/// A build script is an executable of the build context.  It links the
/// libraries it names and takes its own flags: its package's describe
/// the package's targets.
#[test]
fn a_build_script_is_an_executable_of_the_build_context() {
    let graph = script_graph(target_with_includes(
        "helper",
        TargetKind::Library,
        &["src/helper.cc"],
        &["include"],
        &[],
    ));
    let build_flags = HashMap::from([
        (
            0,
            ResolvedProfileFlags {
                link_libs: vec!["m".to_owned()],
                ..Default::default()
            },
        ),
        (
            1,
            ResolvedProfileFlags {
                defines: vec!["APP".to_owned()],
                cxxflags: vec!["-fapp".to_owned()],
                ldflags: vec!["-Lapp".to_owned()],
                link_libs: vec!["app".to_owned()],
                ..Default::default()
            },
        ),
    ]);
    let mut for_target = build_script(1, "build.cpp", &[(0, "helper")]);
    for_target.flags.cxxflags = vec!["-fenv".to_owned()];
    for_target.flags.ldflags = vec!["-Lenv".to_owned()];
    for_target.flags.link_libs = vec!["env".to_owned()];
    let mut for_build_machine = build_script(1, "build.cpp", &[]);
    for_build_machine.build_context = true;
    let scripts = [for_target, for_build_machine];
    // A flag of `app`'s own that sets a standard is no flag of the script.
    let conflicts = HashMap::from([(
        1,
        vec![cabin_core::StandardFlagConflict {
            package: "app".to_owned(),
            language: SourceLanguage::Cxx,
            field: "cxx-standard",
            flag_list: "cxxflags",
            flag: "-std=c++20".to_owned(),
            target: None,
        }],
    )]);
    let tc = toolchain();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.build_context = true;
    req.selected_packages = Some(&[]);
    req.build_flags = &build_flags;
    req.standard_flag_conflicts = &conflicts;
    req.standard_compat = true;
    req.build_scripts = &scripts;
    let bg = plan(&req).unwrap();
    assert!(bg.standard_violations.is_empty());

    let packages = "/abs/build/dev/build-machine/packages";
    let dir = format!("{packages}/app/.build-script");
    let executable = |name: &str| &bg.target_outputs[&("app".to_owned(), name.to_owned())];
    assert_eq!(
        *executable("build script"),
        Utf8PathBuf::from(format!("{dir}/target/build"))
    );
    assert_eq!(
        *executable("build script (build machine)"),
        Utf8PathBuf::from(format!("{dir}/build-machine/build"))
    );

    let compile = compile_for(&bg, "/.build-script/target/");
    assert_eq!(compile.source, Utf8PathBuf::from("/abs/app/build.cpp"));
    assert_eq!(
        compile.object,
        Utf8PathBuf::from(format!("{dir}/target/obj/build/build.cpp.o"))
    );
    assert_eq!(
        compile.arguments.include_dirs,
        [Utf8PathBuf::from("/abs/helper/include")]
    );
    assert!(compile.arguments.defines.is_empty());
    assert_eq!(compile.arguments.extra_flags, ["-fenv"]);
    let command = bg
        .compile_commands
        .iter()
        .find(|command| command.output == compile.object)
        .unwrap();
    assert_eq!(command.arguments[3], "-std=c++17");

    let link = bg
        .actions
        .iter()
        .find_map(|action| match action {
            BuildAction::Link(link) if link.output == *executable("build script") => Some(link),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        link.inputs,
        [
            compile.object.clone(),
            Utf8PathBuf::from(format!("{packages}/helper/libhelper.a"))
        ]
    );
    assert_eq!(link.arguments, ["-Lenv", "-fno-lto"]);
    assert_eq!(link.link_libs, ["env", "m"]);

    // Naming targets leaves the scripts planned.
    req.selected = Some(vec![ManifestTargetSelector::parse("helper:helper")]);
    let named = plan(&req).unwrap();
    assert!(
        named
            .target_outputs
            .contains_key(&("app".to_owned(), "build script".to_owned()))
    );
}

/// A build-context plan asked for nothing but gated targets fails as it
/// does without a script.
#[test]
fn a_build_script_does_not_stand_in_for_gated_targets() {
    let tool = gated_target(
        "tool",
        TargetKind::Executable,
        &["src/main.c"],
        &[],
        &["extra"],
    );
    let tools = package_with_features("tools", vec![tool], Vec::new(), &["extra"]);
    let app = Package::new(
        pkg_name("app"),
        version(),
        vec![target("app", TargetKind::Executable, &["src/main.c"], &[])],
        Vec::new(),
    )
    .unwrap();
    let graph = graph_with(
        vec![
            make_pkg("tools", "/abs/tools", tools, vec![]),
            make_pkg("app", "/abs/app", app, vec![]),
        ],
        vec![1],
        Some(1),
    );
    let scripts = [build_script(1, "build.c", &[])];
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.build_context = true;
    req.selected_packages = Some(&[0]);
    req.build_scripts = &scripts;
    let err = plan(&req).unwrap_err();
    assert_matches!(err, BuildError::AllDefaultTargetsRequireFeatures { .. });
    let message = err.to_string();
    assert!(message.contains("[build-dependencies]"), "{message}");
    assert!(!message.contains("--features"), "{message}");
    assert!(!message.contains("-p "), "{message}");
}

/// No manifest field sets a script's standard, so it follows the
/// libraries the script sees.
#[test]
fn a_build_script_compiles_within_the_standards_its_libraries_accept() {
    use cabin_core::{
        CStandard, CxxStandard, InterfaceRequirement, LanguageStandardSettings,
        StandardDeclaration, StandardRequirement,
    };
    let planned = |graph: &PackageGraph, script: BuildScript| {
        let tc = toolchain_with_cc();
        let scripts = [script];
        let mut req = plan_request(graph, &tc, "/abs/build");
        req.build_context = true;
        req.selected_packages = Some(&[]);
        req.build_scripts = &scripts;
        let bg = plan(&req).unwrap();
        assert!(bg.standard_violations.is_empty());
        compile_for(&bg, "/.build-script/").standard
    };
    let linking = |standard, interface: Option<StandardRequirement<CxxStandard>>| {
        let language = LanguageStandardSettings {
            cxx_standard: Some(StandardDeclaration::Declared(standard)),
            interface_cxx_standard: interface.map(|required| {
                StandardDeclaration::Declared(InterfaceRequirement::Requirement(required))
            }),
            ..Default::default()
        };
        let helper = target_with_language(
            "helper",
            TargetKind::Library,
            &["src/helper.cc"],
            &[],
            language,
        );
        planned(
            &script_graph(helper),
            build_script(1, "build.cpp", &[(0, "helper")]),
        )
    };
    let up_to_cxx14 =
        StandardRequirement::bounded(CxxStandard::Cxx11, Some(CxxStandard::Cxx14)).unwrap();
    for (standard, interface, expected) in [
        (CxxStandard::Cxx11, None, CxxStandard::Cxx17),
        (CxxStandard::Cxx20, None, CxxStandard::Cxx20),
        (CxxStandard::Cxx14, Some(up_to_cxx14), CxxStandard::Cxx14),
    ] {
        assert_eq!(
            linking(standard, interface),
            LanguageStandard::Cxx(expected)
        );
    }

    let alone = script_graph(target("helper", TargetKind::Library, &["src/h.c"], &[]));
    assert_eq!(
        planned(&alone, build_script(1, "build.c", &[])),
        LanguageStandard::C(CStandard::C11)
    );
    let c17 = LanguageStandardSettings {
        c_standard: Some(StandardDeclaration::Declared(CStandard::C17)),
        ..Default::default()
    };
    let in_c = target_with_language("helper", TargetKind::Library, &["src/h.c"], &[], c17);
    assert_eq!(
        planned(
            &script_graph(in_c),
            build_script(1, "build.c", &[(0, "helper")])
        ),
        LanguageStandard::C(CStandard::C17)
    );

    // No standard is inside both libraries' ranges, which the plan
    // records against the script's compile.
    let library = |name: &str, language| {
        let library =
            target_with_language(name, TargetKind::Library, &["src/lib.cc"], &[], language);
        let package = Package::new(pkg_name(name), version(), vec![library], Vec::new()).unwrap();
        make_pkg(name, &format!("/abs/{name}"), package, vec![])
    };
    let cxx =
        |standard, interface: Option<StandardRequirement<CxxStandard>>| LanguageStandardSettings {
            cxx_standard: Some(StandardDeclaration::Declared(standard)),
            interface_cxx_standard: interface.map(|required| {
                StandardDeclaration::Declared(InterfaceRequirement::Requirement(required))
            }),
            ..Default::default()
        };
    let app = target("app", TargetKind::Executable, &["src/main.c"], &[]);
    let app = Package::new(pkg_name("app"), version(), vec![app], Vec::new()).unwrap();
    let graph = graph_with(
        vec![
            library("old", cxx(CxxStandard::Cxx14, Some(up_to_cxx14))),
            library("new", cxx(CxxStandard::Cxx20, None)),
            make_pkg("app", "/abs/app", app, vec![]),
        ],
        vec![2],
        Some(2),
    );
    let scripts = [build_script(2, "build.cpp", &[(0, "old"), (1, "new")])];
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.build_context = true;
    req.selected_packages = Some(&[]);
    req.build_scripts = &scripts;
    let bg = plan(&req).unwrap();
    let [violation] = bg.standard_violations.as_slice() else {
        panic!("one violation: {:?}", bg.standard_violations);
    };
    assert_eq!(violation.object, compile_for(&bg, "/.build-script/").object);
}

/// What a build script reported joins what the manifest declares for
/// the target.  A generated source compiles after the declared ones,
/// its object apart from that of a declared source at the same path.
#[test]
fn what_a_build_script_reported_applies_to_its_target() {
    let mut codec = target(
        "codec",
        TargetKind::Library,
        &["src/codec.c", "src/unix.cc"],
        &[],
    );
    codec
        .conditional_sources
        .push(cabin_core::ConditionalSources {
            condition: cabin_core::Condition::parse_cfg(r#"cfg(family = "unix")"#).unwrap(),
            sources: vec![codec.sources.pop().unwrap()],
        });
    let avx2 = vec![cabin_core::InstructionSet::Avx2];
    codec.instruction_sets = [(Utf8PathBuf::from("src/codec.c"), avx2.clone())].into();
    let package = Package::new(
        pkg_name("demo"),
        version(),
        vec![
            codec,
            target("app", TargetKind::Executable, &["src/main.c"], &["codec"]),
        ],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/demo");
    let build_flags = HashMap::from([(
        0,
        ResolvedProfileFlags {
            defines: vec!["CODEC_IMPL=0".to_owned()],
            ..Default::default()
        },
    )]);
    let demo = "/abs/build/dev/packages/demo";
    let include = Utf8PathBuf::from(format!("{demo}/.build-script/out/include"));
    let outputs = HashMap::from([(
        (0, "codec".to_owned()),
        BuildScriptOutput {
            include_dirs: vec![include.clone()],
            defines: vec!["CODEC_IMPL".to_owned()],
            interface_defines: vec!["CODEC_API=2".to_owned()],
            sources: vec![
                Utf8PathBuf::from("src/codec.c"),
                Utf8PathBuf::from("table.c"),
            ],
            ..Default::default()
        },
    )]);
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.build_flags = &build_flags;
    req.build_script_outputs = &outputs;
    let bg = plan(&req).unwrap();

    let compiles = compile_actions(&bg);
    let (codec, app): (Vec<_>, Vec<_>) = compiles
        .into_iter()
        .partition(|compile| compile.arguments.defines == ["CODEC_IMPL"]);
    let paths = |source: &str, object: &str| (Utf8PathBuf::from(source), Utf8PathBuf::from(object));
    assert_eq!(
        codec
            .iter()
            .map(|compile| (compile.source.clone(), compile.object.clone()))
            .collect::<Vec<_>>(),
        [
            paths(
                "/abs/demo/src/codec.c",
                &format!("{demo}/obj/codec/src/codec.c.o")
            ),
            paths(
                "/abs/demo/src/unix.cc",
                &format!("{demo}/obj/codec/src/unix.cc.o")
            ),
            paths(
                &format!("{demo}/.build-script/out/src/codec.c"),
                &format!("{demo}/.build-script/obj/codec/src/codec.c.o")
            ),
            paths(
                &format!("{demo}/.build-script/out/table.c"),
                &format!("{demo}/.build-script/obj/codec/table.c.o")
            ),
        ]
    );
    assert_eq!(
        codec
            .iter()
            .map(|compile| compile.arguments.instruction_sets.clone())
            .collect::<Vec<_>>(),
        [avx2, Vec::new(), Vec::new(), Vec::new()]
    );
    let [app] = app.as_slice() else {
        panic!("one compile for `app`: {app:?}");
    };
    assert_eq!(app.arguments.defines, ["CODEC_IMPL=0", "CODEC_API=2"]);
    for compile in codec.iter().chain([app]) {
        assert_eq!(
            compile.arguments.include_dirs,
            std::slice::from_ref(&include)
        );
    }
    let archived = bg
        .actions
        .iter()
        .find_map(|action| match action {
            BuildAction::Archive(archive) => Some(&archive.inputs),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        *archived,
        codec
            .iter()
            .map(|compile| compile.object.clone())
            .collect::<Vec<_>>()
    );
}

/// A library a build script supplies is not built: nothing of it is
/// compiled or archived, what depends on it sees what the script
/// reported and none of what the manifest declares, and a link takes
/// the script's files where the archive would go, before the libraries
/// the target depends on.  What pkg-config gave the library reaches the
/// same compiles and links, where a linker that reads left to right
/// finds the libraries the target depends on after it once more.
#[test]
fn a_library_a_build_script_supplies_is_linked_and_not_built() {
    let mut z = target("z", TargetKind::Library, &["src/z.c"], &["base"]);
    z.include_dirs = vec![Utf8PathBuf::from("include")];
    z.interface_defines = vec!["Z_BUNDLED".to_owned()];
    let package = Package::new(
        pkg_name("demo"),
        version(),
        vec![
            target("base", TargetKind::Library, &["src/base.c"], &[]),
            z,
            target("app", TargetKind::Executable, &["src/main.c"], &["z"]),
        ],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/demo");
    let outputs = HashMap::from([(
        (0, "z".to_owned()),
        BuildScriptOutput {
            include_dirs: vec![Utf8PathBuf::from("/sdk/include")],
            interface_defines: vec!["Z_SYSTEM".to_owned()],
            external: true,
            link_files: vec![
                Utf8PathBuf::from("/sdk/lib/libz.a"),
                Utf8PathBuf::from("/sdk/lib/libm.a"),
            ],
            provided: crate::SystemTargetInterface {
                system_include_dirs: vec![Utf8PathBuf::from("/opt/png/include")],
                compile_args: vec!["-pthread".to_owned()],
                link_args: vec!["-L/opt/png/lib".to_owned(), "-lpng".to_owned()],
                ..Default::default()
            },
            ..Default::default()
        },
    )]);
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.build_script_outputs = &outputs;
    let bg = plan(&req).unwrap();

    let demo = "/abs/build/dev/packages/demo";
    let compiles = compile_actions(&bg);
    assert_eq!(
        compiles
            .iter()
            .map(|compile| &compile.source)
            .collect::<Vec<_>>(),
        ["/abs/demo/src/base.c", "/abs/demo/src/main.c"]
    );
    let app = compiles[1];
    assert_eq!(app.arguments.include_dirs, ["/sdk/include"]);
    assert_eq!(app.arguments.defines, ["Z_SYSTEM"]);
    assert_eq!(app.arguments.system_include_dirs, ["/opt/png/include"]);
    assert_eq!(app.arguments.provider_flags[2..], ["-pthread"]);
    let arguments = &link_action(&bg).arguments;
    assert_eq!(arguments[..2], ["-L/opt/png/lib", "-lpng"]);
    assert_eq!(arguments.last().unwrap(), "-fno-lto");
    // A path, whose separators are the platform's.
    assert_eq!(
        arguments[2..arguments.len() - 1]
            .iter()
            .map(Utf8PathBuf::from)
            .collect::<Vec<_>>(),
        [format!("{demo}/libbase.a")]
    );
    assert_eq!(
        link_action(&bg).inputs,
        [
            format!("{demo}/obj/app/src/main.c.o"),
            "/sdk/lib/libz.a".to_owned(),
            "/sdk/lib/libm.a".to_owned(),
            format!("{demo}/libbase.a"),
        ]
    );
    req.platform = cabin_core::TargetPlatform::from_triple("aarch64-apple-darwin").unwrap();
    assert_eq!(
        link_action(&plan(&req).unwrap()).arguments,
        ["-L/opt/png/lib", "-lpng", "-fno-lto"]
    );
    // Its language is the one its manifest's sources are in.
    assert_eq!(link_command(&bg)[0], "/usr/bin/cc");
    let mut package = graph.packages[0].package.clone();
    package.targets[1].sources = vec![Utf8PathBuf::from("src/z.cc")];
    let graph = single_package_graph(package, "/abs/demo");
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.build_script_outputs = &outputs;
    assert_eq!(link_command(&plan(&req).unwrap())[0], "/usr/bin/g++");
}

/// A build script links a build dependency's library when there is one
/// to pick and may run its executables; `targets` names them otherwise.
#[test]
fn a_build_script_takes_what_its_build_dependencies_select() {
    let package = |name: &str, targets: Vec<CoreTarget>| {
        let package = package_with_features(name, targets, Vec::new(), &["extra"]);
        make_pkg(name, &format!("/abs/{name}"), package, vec![])
    };
    let library = |name: &str| target(name, TargetKind::Library, &["src/lib.c"], &[]);
    let executable = |name: &str| target(name, TargetKind::Executable, &["src/main.c"], &[]);
    let gated = gated_target(
        "extra",
        TargetKind::Library,
        &["src/extra.c"],
        &[],
        &["extra"],
    );
    let mut graph = graph_with(
        vec![
            package(
                "one",
                vec![
                    library("one"),
                    gated,
                    executable("generate"),
                    target("check", TargetKind::Test, &["tests/check.c"], &[]),
                ],
            ),
            package("tools", vec![executable("tool")]),
            package(
                "two",
                vec![library("a"), target("b", TargetKind::HeaderOnly, &[], &[])],
            ),
            package("app", vec![executable("app")]),
        ],
        vec![3],
        Some(3),
    );
    let build = |index: usize, targets: &[&str]| cabin_workspace::DependencyEdge {
        index,
        kind: cabin_core::DependencyKind::Build,
        condition: None,
        ignore_interface_standard: false,
        targets: targets.iter().map(|name| target_name(name)).collect(),
    };
    let linux = cabin_core::TargetPlatform::from_triple("x86_64-unknown-linux-gnu").unwrap();
    let inputs_with = |graph: &PackageGraph, features: &[(usize, &str)]| {
        let features = features
            .iter()
            .map(|(index, feature)| (*index, BTreeSet::from([(*feature).to_owned()])))
            .collect();
        build_script_inputs(graph, 3, &linux, &BTreeSet::new(), &features)
    };
    let inputs = |graph: &PackageGraph| inputs_with(graph, &[]);
    let ids = |ids: &[(usize, &str)]| -> Vec<(usize, String)> {
        ids.iter()
            .map(|(index, name)| (*index, (*name).to_owned()))
            .collect()
    };

    graph.packages[3].deps = vec![build(0, &[]), build(1, &["tool"]), build(2, &["b"])];
    assert_eq!(
        inputs(&graph).unwrap(),
        BuildScriptInputs {
            libraries: ids(&[(0, "one"), (2, "b")]),
            tools: ids(&[(0, "generate"), (1, "tool")]),
        }
    );
    // The dependency's features decide what it offers, not the script's
    // package's.
    match inputs_with(&graph, &[(0, "extra")]) {
        Err(BuildError::AmbiguousBuildDependencyLibrary { candidates, .. }) => {
            assert_eq!(candidates, ["one", "extra"]);
        }
        other => panic!("expected AmbiguousBuildDependencyLibrary, got {other:?}"),
    }
    assert!(inputs_with(&graph, &[(3, "extra")]).is_ok());

    graph.packages[3].deps = vec![build(2, &[])];
    match inputs(&graph) {
        Err(BuildError::AmbiguousBuildDependencyLibrary { candidates, .. }) => {
            assert_eq!(candidates, ["a", "b"]);
        }
        other => panic!("expected AmbiguousBuildDependencyLibrary, got {other:?}"),
    }

    // Neither an entry of another kind nor one for another platform
    // reaches the script.
    let mut normal = build(2, &[]);
    normal.kind = cabin_core::DependencyKind::Normal;
    let mut elsewhere = build(2, &[]);
    elsewhere.condition = Some(cabin_core::Condition::parse_cfg(r#"cfg(os = "plan9")"#).unwrap());
    graph.packages[3].deps = vec![normal, elsewhere];
    assert_eq!(inputs(&graph).unwrap(), BuildScriptInputs::default());
}

/// `proj:app` links the static `solo` and the C++ shared library
/// `engine`, which takes a private and a public static library (`core`,
/// `api`) and a private and a public shared one (`dep:base`, `plug`).
fn shared_library_fixture(api_source: &str) -> PackageGraph {
    let library = |name: &str, kind| target(name, kind, &[&format!("src/{name}.c")], &[]);
    let public = |reference: &str| cabin_core::TargetDep {
        reference: reference.to_owned(),
        public: true,
    };
    let mut engine = target(
        "engine",
        TargetKind::SharedLibrary,
        &["src/engine.cc"],
        &["core", "dep:base"],
    );
    engine.deps.extend([public("api"), public("plug")]);
    let base = Package::new(
        pkg_name("dep"),
        version(),
        vec![library("base", TargetKind::SharedLibrary)],
        Vec::new(),
    )
    .unwrap();
    let proj = Package::new(
        pkg_name("proj"),
        version(),
        vec![
            library("core", TargetKind::Library),
            library("detail", TargetKind::Library),
            target("api", TargetKind::Library, &[api_source], &["detail"]),
            library("plug", TargetKind::SharedLibrary),
            library("solo", TargetKind::Library),
            engine,
            target(
                "app",
                TargetKind::Executable,
                &["src/main.c"],
                &["engine", "solo"],
            ),
        ],
        vec![dep("dep", "../dep")],
    )
    .unwrap();
    graph_with(
        vec![
            make_pkg("dep", "/abs/dep", base, vec![]),
            make_pkg("proj", "/abs/proj", proj, vec![0]),
        ],
        vec![1],
        Some(1),
    )
}

/// The link writing the file named `file`.
fn link_of<'a>(bg: &'a BuildGraph, file: &str) -> &'a LinkAction {
    let links = bg.actions.iter().filter_map(|action| match action {
        BuildAction::Link(link) => Some(link),
        _ => None,
    });
    let mut found = links.filter(|link| link.output.file_name() == Some(file));
    found.next().expect("a link of that file")
}

/// The file names of the libraries `link` takes, sorted.
fn libraries_of(link: &LinkAction) -> Vec<&str> {
    let inputs = link.inputs.iter();
    let mut libraries: Vec<&str> = inputs
        .filter(|input| !matches!(input.extension(), Some("o" | "obj")))
        .filter_map(|input| input.file_name())
        .collect();
    libraries.sort_unstable();
    libraries
}

fn sorted(dirs: &[Utf8PathBuf]) -> Vec<Utf8PathBuf> {
    let mut dirs = dirs.to_vec();
    dirs.sort();
    dirs
}

/// The directory `/abs/build` holds the shared library `target` of
/// `package` in.
fn shared_dir(package: &str, target: &str) -> Utf8PathBuf {
    Utf8PathBuf::from(format!(
        "/abs/build/dev/packages/{package}/.shared/{target}"
    ))
}

/// A shared library's link takes everything it reaches.  A dependent
/// links the shared library and, of what lies beyond it, what its
/// public edges lead to, an archive there with all the archive needs;
/// its run path still names every shared library it loads.  What is
/// linked into a shared library is compiled position-independent, and
/// nothing else is.
#[test]
fn a_shared_library_ends_its_dependents_link_closure() {
    let graph = shared_library_fixture("src/api.c");
    let tc = toolchain_with_cc();
    let bg = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();
    let (base, plug) = (shared_dir("dep", "base"), shared_dir("proj", "plug"));

    let engine = link_of(&bg, "libengine.so");
    assert_eq!(
        engine.produces,
        LinkOutput::SharedLibrary(SharedLibraryFormat::Elf)
    );
    assert_eq!(
        libraries_of(engine),
        [
            "libapi.a",
            "libbase.so",
            "libcore.a",
            "libdetail.a",
            "libplug.so"
        ]
    );
    assert_eq!(sorted(&engine.rpath), [base.clone(), plug.clone()]);
    assert_eq!(engine.linker, "/usr/bin/g++");

    let app = link_of(&bg, "app");
    assert_eq!(app.produces, LinkOutput::Executable);
    assert_eq!(
        libraries_of(app),
        [
            "libapi.a",
            "libdetail.a",
            "libengine.so",
            "libplug.so",
            "libsolo.a"
        ]
    );
    assert_eq!(
        sorted(&app.rpath),
        [base.clone(), shared_dir("proj", "engine"), plug.clone()]
    );
    // The C++ runtime is `engine`'s to link.
    assert_eq!(app.linker, "/usr/bin/cc");
    // Not so for a C++ archive `engine` passes on to `app`'s own link.
    let graph = shared_library_fixture("src/api.cc");
    let passed_on = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap();
    assert_eq!(link_of(&passed_on, "app").linker, "/usr/bin/g++");
    let loaded = [
        base.join("libbase.so"),
        shared_dir("proj", "engine").join("libengine.so"),
        plug.join("libplug.so"),
    ];
    let key = |target: &str| ("proj".to_owned(), target.to_owned());
    assert_eq!(sorted(&bg.shared_libraries[&key("app")]), loaded);

    // An installation holds `app` in `bin` and the three in `lib`.
    // The link finds in the build what `engine` loads in turn.
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.export = true;
    let installed = plan(&req).unwrap();
    assert_eq!(link_of(&installed, "app").rpath, ["$ORIGIN/../lib"]);
    assert_eq!(
        sorted(&link_of(&installed, "app").rpath_link),
        sorted(&app.rpath)
    );
    assert!(app.rpath_link.is_empty());
    assert_eq!(link_of(&installed, "libengine.so").rpath, ["$ORIGIN"]);
    assert!(link_of(&installed, "libplug.so").rpath.is_empty());
    let export = &installed.exports[&key("engine")];
    assert!(export.shared);
    assert_eq!(export.libraries[0].file_name(), Some("libengine.so"));
    assert_eq!(export.shared_libraries[0], loaded[1]);
    assert_eq!(sorted(&export.shared_libraries), loaded);
    req.platform = cabin_core::TargetPlatform::from_triple("aarch64-apple-darwin").unwrap();
    let installed = plan(&req).unwrap();
    assert_eq!(link_of(&installed, "app").rpath, ["@loader_path/../lib"]);
    assert!(link_of(&installed, "app").rpath_link.is_empty());

    let mut pic: Vec<&str> = compile_actions(&bg)
        .into_iter()
        .filter(|compile| compile.arguments.pic)
        .filter_map(|compile| compile.source.file_name())
        .collect();
    pic.sort_unstable();
    assert_eq!(
        pic,
        [
            "api.c",
            "base.c",
            "core.c",
            "detail.c",
            "engine.cc",
            "plug.c"
        ]
    );
    assert!(
        compile_actions(&bg)
            .iter()
            .all(|c| !c.arguments.dynamic_runtime)
    );
}

/// A Windows shared library is linked through its import library and
/// found on `PATH`, and a plan building one compiles against the DLL
/// C runtime.
#[test]
fn a_windows_shared_library_is_linked_by_its_import_library() {
    let graph = shared_library_fixture("src/api.c");
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.dialect = Dialect::Msvc;
    req.platform = cabin_core::TargetPlatform::from_triple("x86_64-pc-windows-msvc").unwrap();
    let bg = plan(&req).unwrap();
    let dir = shared_dir("proj", "engine");

    let engine = link_of(&bg, "engine.dll");
    let import_library = dir.join("engine.lib");
    let format = SharedLibraryFormat::Coff { import_library };
    assert_eq!(engine.produces, LinkOutput::SharedLibrary(format));
    assert!(engine.rpath.is_empty());
    let app = link_of(&bg, "app.exe");
    assert_eq!(
        libraries_of(app),
        [
            "api.lib",
            "detail.lib",
            "engine.lib",
            "plug.lib",
            "solo.lib"
        ]
    );
    assert!(app.rpath.is_empty());
    let key = |target: &str| ("proj".to_owned(), target.to_owned());
    assert_eq!(
        bg.shared_libraries.keys().collect::<Vec<_>>(),
        [&key("app"), &key("engine")]
    );
    assert_eq!(
        sorted(&bg.shared_libraries[&key("app")]),
        [
            shared_dir("dep", "base").join("base.dll"),
            dir.join("engine.dll"),
            shared_dir("proj", "plug").join("plug.dll")
        ]
    );
    let compiles = compile_actions(&bg);
    assert!(
        compiles
            .iter()
            .all(|c| c.arguments.dynamic_runtime && !c.arguments.pic)
    );

    // A plan that builds no shared library keeps `cl`'s default.
    req.selected = Some(vec![ManifestTargetSelector {
        package: None,
        name: "solo".to_owned(),
    }]);
    let bg = plan(&req).unwrap();
    assert!(
        compile_actions(&bg)
            .iter()
            .all(|c| !c.arguments.dynamic_runtime)
    );
}

/// An ELF loader would read the one directory as two, and replace the
/// other's `$LIB`.
#[test]
fn an_elf_run_path_directory_the_loader_would_misread_is_refused() {
    let graph = shared_library_fixture("src/api.c");
    let tc = toolchain_with_cc();
    for build_dir in ["/abs/bu:ild", "/abs/$LIB/build"] {
        let err = plan(&plan_request(&graph, &tc, build_dir)).unwrap_err();
        assert_matches!(
            &err,
            BuildError::RunPathDirectory { dir } if dir.starts_with(build_dir),
            "{build_dir}: {err:?}"
        );
    }
}

#[test]
fn two_shared_libraries_of_one_name_in_a_program_are_refused() {
    // One name to Windows, and to a file system that ignores case.
    let core = |package: &str, name: &str| {
        Package::new(
            pkg_name(package),
            version(),
            vec![target(
                name,
                TargetKind::SharedLibrary,
                &["src/core.c"],
                &[],
            )],
            Vec::new(),
        )
        .unwrap()
    };
    let app = Package::new(
        pkg_name("app"),
        version(),
        vec![target(
            "app",
            TargetKind::Executable,
            &["src/main.c"],
            &["a:Core", "b:core"],
        )],
        vec![dep("a", "../a"), dep("b", "../b")],
    )
    .unwrap();
    let graph = graph_with(
        vec![
            make_pkg("a", "/abs/a", core("a", "Core"), vec![]),
            make_pkg("b", "/abs/b", core("b", "core"), vec![]),
            make_pkg("app", "/abs/app", app, vec![0, 1]),
        ],
        vec![2],
        Some(2),
    );
    let tc = toolchain_with_cc();
    let err = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap_err();
    assert_matches!(
        &err,
        BuildError::SharedLibraryNameCollision { target, .. } if target == "app:app"
    );
}

/// A plugin's modules, and those of what it links, are its own: the
/// target that names it is not scanned for imports of them.
#[test]
fn a_plugin_s_modules_are_no_dependent_s_to_import() {
    let cxx20 = |mut target: CoreTarget| {
        let standard = cabin_core::CxxStandard::Cxx20;
        target.language.cxx_standard = Some(cabin_core::StandardDeclaration::Declared(standard));
        target
    };
    let package = Package::new(
        pkg_name("proj"),
        version(),
        vec![
            cxx20(target(
                "codec",
                TargetKind::Library,
                &["src/codec.cppm"],
                &[],
            )),
            cxx20(target(
                "answer",
                TargetKind::Plugin,
                &["src/answer.cppm"],
                &["codec"],
            )),
            cxx20(target(
                "app",
                TargetKind::Executable,
                &["src/main.cc"],
                &["answer"],
            )),
        ],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain();
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.modules = Ok(cabin_driver::ModuleSupport {
        format: cabin_driver::ModuleFormat::Clang,
        scanner: Some(Utf8PathBuf::from("/usr/bin/clang-scan-deps")),
        scan_compiler: None,
    });
    let bg = plan(&req).unwrap();
    let collated: Vec<&str> = bg
        .actions
        .iter()
        .filter_map(|action| match action {
            BuildAction::Collate(collate) => Some(collate.target.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(collated, ["proj:codec", "proj:answer"]);
}

/// A plugin is linked like a shared library, and into nothing: what
/// names it in `deps` has it built and is told where it is, and links
/// neither the plugin nor what the plugin links.
#[test]
fn a_plugin_is_built_for_its_dependents_and_linked_into_none() {
    let package = Package::new(
        pkg_name("proj"),
        version(),
        vec![
            target("base", TargetKind::Library, &["src/base.c"], &[]),
            target("codec", TargetKind::SharedLibrary, &["src/codec.c"], &[]),
            target(
                "answer",
                TargetKind::Plugin,
                &["src/answer.cc"],
                &["base", "codec"],
            ),
            target("app", TargetKind::Executable, &["src/main.c"], &["answer"]),
        ],
        Vec::new(),
    )
    .unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.selected = Some(vec![ManifestTargetSelector {
        package: None,
        name: "app".to_owned(),
    }]);
    let bg = plan(&req).unwrap();
    let dir = Utf8PathBuf::from("/abs/build/dev/packages/proj/.plugins/answer");
    let key = ("proj".to_owned(), "app".to_owned());

    let plugin = link_of(&bg, "answer.so");
    assert_eq!(
        plugin.produces,
        LinkOutput::SharedLibrary(SharedLibraryFormat::Elf)
    );
    assert_eq!(libraries_of(plugin), ["libbase.a", "libcodec.so"]);
    assert_eq!(plugin.rpath, [shared_dir("proj", "codec")]);
    let app = link_of(&bg, "app");
    assert!(libraries_of(app).is_empty(), "{:?}", app.inputs);
    // The program that loads the plugin loads `codec` with it.
    assert_eq!(app.rpath, [shared_dir("proj", "codec")]);
    // The C++ runtime is the plugin's to link.
    assert_eq!(app.linker, "/usr/bin/cc");
    let mut pic: Vec<&str> = compile_actions(&bg)
        .into_iter()
        .filter(|compile| compile.arguments.pic)
        .filter_map(|compile| compile.source.file_name())
        .collect();
    pic.sort_unstable();
    assert_eq!(pic, ["answer.cc", "base.c", "codec.c"]);
    // No edge of the build ties the plugin to `app`.
    assert!(bg.default_outputs.contains(&dir.join("answer.so")));
    assert_eq!(
        bg.plugins[&key],
        [("answer".to_owned(), dir.join("answer.so"))]
    );

    // A plugin is loaded by what names it, not by what links that.
    let mut indirect = graph.clone();
    let targets = &mut indirect.packages[0].package.targets;
    targets.push(target(
        "wrap",
        TargetKind::Library,
        &["src/wrap.c"],
        &["answer"],
    ));
    targets.push(target(
        "tool",
        TargetKind::Executable,
        &["src/tool.c"],
        &["wrap"],
    ));
    // `libcodec.so` is the file of the shared library `codec` too.
    targets.push(target(
        "libcodec",
        TargetKind::Plugin,
        &["src/p.c"],
        &["codec"],
    ));
    let mut indirect = plan_request(&indirect, &tc, "/abs/build");
    indirect.selected = Some(vec![ManifestTargetSelector {
        package: None,
        name: "tool".to_owned(),
    }]);
    assert!(link_of(&plan(&indirect).unwrap(), "tool").rpath.is_empty());
    indirect.selected.as_mut().unwrap()[0].name = "libcodec".to_owned();
    let err = plan(&indirect).unwrap_err();
    assert_matches!(
        &err,
        BuildError::SharedLibraryNameCollision { target, .. } if target == "proj:libcodec"
    );

    req.platform = cabin_core::TargetPlatform::from_triple("aarch64-apple-darwin").unwrap();
    let bundle = plan(&req).unwrap();
    assert_eq!(
        link_of(&bundle, "answer.so").produces,
        LinkOutput::SharedLibrary(SharedLibraryFormat::MachOBundle)
    );

    req.dialect = Dialect::Msvc;
    req.platform = cabin_core::TargetPlatform::from_triple("x86_64-pc-windows-msvc").unwrap();
    let bg = plan(&req).unwrap();
    // Not the import library its link writes.
    assert_eq!(bg.plugins[&key][0].1, dir.join("answer.dll"));
    assert!(libraries_of(link_of(&bg, "app.exe")).is_empty());
    // Windows looks for `codec.dll` on the program's `PATH`.
    let codec = shared_dir("proj", "codec").join("codec.dll");
    assert_eq!(bg.shared_libraries[&key], [codec]);
    let compiles = compile_actions(&bg);
    assert!(compiles.iter().all(|c| c.arguments.dynamic_runtime));
}

#[test]
fn the_build_machine_builds_no_shared_library() {
    let graph = shared_library_fixture("src/api.c");
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.build_context = true;
    let err = plan(&req).unwrap_err();
    assert_matches!(err, BuildError::SharedLibraryOnBuildMachine { .. });
}

/// A library whose dependents are refused for the two definitions of
/// a macro it passes on is not exported with one of them picked.
#[test]
fn a_library_that_passes_on_conflicting_defines_is_not_exported() {
    let library = |name: &str, define: &str| {
        let mut library = target(name, TargetKind::Library, &[&format!("src/{name}.c")], &[]);
        library.interface_defines = vec![define.to_owned()];
        library
    };
    let mut api = library("api", "MODE=1");
    api.deps.push(cabin_core::TargetDep {
        reference: "base".to_owned(),
        public: true,
    });
    let proj = Package::new(
        pkg_name("proj"),
        version(),
        vec![library("base", "MODE=2"), api],
        vec![],
    );
    let graph = graph_with(
        vec![make_pkg("proj", "/abs/proj", proj.unwrap(), vec![])],
        vec![0],
        Some(0),
    );
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.selected = Some(vec![ManifestTargetSelector {
        package: None,
        name: "api".to_owned(),
    }]);
    // `api` itself compiles with `base`'s definition alone.
    crate::validate_planned_standards(&plan(&req).unwrap()).unwrap();

    req.export = true;
    let err = plan(&req).unwrap_err();
    assert!(
        err.to_string().contains(
            "target \"proj:a dependent of api\" receives conflicting definitions of `MODE`"
        ),
        "{err}"
    );
}

/// A library is exported with what a dependent of it gets: the
/// archives of everything behind it, and the include directories of
/// the public ones only.
#[test]
fn a_library_is_exported_with_what_its_dependents_get() {
    let library = |name: &str, deps: &[&str]| {
        let mut library = target(name, TargetKind::Library, &[&format!("src/{name}.c")], deps);
        library.include_dirs = vec![Utf8PathBuf::from(format!("include/{name}"))];
        library
    };
    let mut api = library("api", &["detail"]);
    api.deps.push(cabin_core::TargetDep {
        reference: "dep:base".to_owned(),
        public: true,
    });
    let base = Package::new(
        pkg_name("dep"),
        version(),
        vec![library("base", &[])],
        vec![],
    );
    let proj = Package::new(
        pkg_name("proj"),
        version(),
        vec![library("detail", &[]), api, library("other", &[])],
        vec![dep("dep", "../dep")],
    );
    let graph = graph_with(
        vec![
            make_pkg("dep", "/abs/dep", base.unwrap(), vec![]),
            make_pkg("proj", "/abs/proj", proj.unwrap(), vec![0]),
        ],
        vec![1],
        Some(1),
    );
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.selected = Some(vec![ManifestTargetSelector {
        package: None,
        name: "api".to_owned(),
    }]);
    let key = ("proj".to_owned(), "api".to_owned());
    assert!(plan(&req).unwrap().exports.is_empty());

    req.export = true;
    let bg = plan(&req).unwrap();
    assert_eq!(bg.exports.keys().collect::<Vec<_>>(), [&key]);
    let export = &bg.exports[&key];
    assert_eq!(export.libraries[0].file_name(), Some("libapi.a"));
    // The build makes them all, not `api`'s archive alone.
    assert_eq!(bg.default_outputs, export.libraries);
    assert_eq!(
        sorted(&export.libraries[1..])
            .iter()
            .map(|f| f.file_name().unwrap().to_owned())
            .collect::<Vec<_>>(),
        ["libbase.a", "libdetail.a"]
    );
    assert_eq!(
        sorted(&export.include_dirs),
        ["/abs/dep/include/base", "/abs/proj/include/api"]
    );

    // A build script supplies `base` in place of the build.
    let outputs = HashMap::from([(
        (0, "base".to_owned()),
        BuildScriptOutput {
            external: true,
            ..BuildScriptOutput::default()
        },
    )]);
    req.build_script_outputs = &outputs;
    let err = plan(&req).unwrap_err();
    assert_matches!(
        &err,
        BuildError::ExportOfSuppliedLibrary { supplied, .. } if supplied == "dep:base"
    );
}

/// `words` declares a C++ and a C precompiled header for its sources,
/// one of which compiles with AVX2 and one of which is excluded.
fn pch_graph() -> PackageGraph {
    let mut words = target(
        "words",
        TargetKind::Executable,
        &[
            "src/a.cc",
            "src/b.cc",
            "src/simd.cc",
            "src/x.c",
            "src/ex.cc",
        ],
        &[],
    );
    words.instruction_sets = BTreeMap::from([(
        Utf8PathBuf::from("src/simd.cc"),
        vec![cabin_core::InstructionSet::Avx2],
    )]);
    words.pch = cabin_core::PrecompiledHeaders {
        c: Some(Utf8PathBuf::from("src/c_pch.h")),
        cxx: Some(Utf8PathBuf::from("src/pch.h")),
        exclude: [Utf8PathBuf::from("src/ex.cc")].into(),
    };
    let package = Package::new(pkg_name("words"), version(), vec![words], Vec::new()).unwrap();
    single_package_graph(package, "/abs/proj")
}

fn pch_formats(format: cabin_driver::PchFormat) -> Vec<(SourceLanguage, cabin_driver::PchFormat)> {
    vec![(SourceLanguage::C, format), (SourceLanguage::Cxx, format)]
}

#[test]
fn header_units_follow_source_flags_and_build_context_without_a_scanner() {
    use cabin_core::{CompilerKind, CxxStandard, StandardDeclaration, parse_cxx_version_output};
    let mut graph = pch_graph();
    let words = &mut graph.packages[0].package.targets[0];
    words.language.cxx_standard = Some(StandardDeclaration::Declared(CxxStandard::Cxx20));
    for source in ["src/a.cc", "src/b.cc", "src/simd.cc"] {
        words
            .header_units
            .insert(source.into(), vec!["src/value.h".into()]);
    }
    let mut tc = toolchain_with_cc();
    tc.cxx.as_mut().unwrap().path = "/usr/bin/clang++".into();
    let clang = parse_cxx_version_output("clang version 18.1.3");
    for (kind, banner) in [
        (CompilerKind::ClangCl, "clang version 19.1.7"),
        (CompilerKind::AppleClang, "clang version 20.1.8"),
        (CompilerKind::Gcc, "clang version 14.3.0"),
        (CompilerKind::Msvc, "clang version 19.43.1"),
    ] {
        let unsupported = cabin_core::CompilerIdentity {
            kind,
            ..parse_cxx_version_output(banner)
        };
        let mut req = plan_request(&graph, &tc, "/abs/build");
        req.cxx_identity = Some(&unsupported);
        assert_matches!(plan(&req), Err(BuildError::HeaderUnitsUnsupported { .. }));
    }
    let mut req = plan_request(&graph, &tc, "/abs/build");
    let wrapper = ccache();
    req.compiler_wrapper = Some(&wrapper);
    req.cxx_identity = Some(&clang);
    let planned = plan(&req).unwrap();
    for action in compile_actions(&planned) {
        let ordinary = action.source.ends_with("x.c") || action.source.ends_with("ex.cc");
        assert_eq!(
            action.compiler_wrapper.is_some(),
            ordinary,
            "{}",
            action.source
        );
    }
    let pcms = |bg: &BuildGraph| {
        compile_actions(bg)
            .into_iter()
            .filter(|c| c.source.ends_with("value.h"))
            .map(|c| c.object.clone())
            .collect::<Vec<_>>()
    };
    let paths = pcms(&planned);
    assert_eq!(paths.len(), 2);
    assert_ne!(paths[0], paths[1]);
    let edges = planned.actions.iter().map(lowered).collect::<Vec<_>>();
    for (source, inputs) in [
        ("a.cc", &paths[0..1]),
        ("b.cc", &paths[0..1]),
        ("simd.cc", &paths[1..2]),
        ("x.c", &[]),
        ("ex.cc", &[]),
    ] {
        let edge = edges
            .iter()
            .find(|edge| edge.inputs.iter().any(|p| p.ends_with(source)))
            .unwrap();
        assert_eq!(edge.implicit_inputs, inputs);
    }
    let BuildAction::Link(link) = planned.actions.last().unwrap() else {
        panic!()
    };
    assert_eq!(link.inputs.len(), 5);
    assert!(link.inputs.iter().all(|p| !paths.contains(p)));
    let updated = parse_cxx_version_output("clang version 18.1.4");
    req.cxx_identity = Some(&updated);
    let upgraded = pcms(&plan(&req).unwrap());
    assert_eq!(upgraded.len(), 2);
    assert!(upgraded.iter().all(|p| !paths.contains(p)));
    req.cxx_identity = Some(&clang);
    req.build_context = true;
    let host = pcms(&plan(&req).unwrap());
    assert_eq!(host.len(), 2);
    assert!(host.iter().all(|p| !paths.contains(p)));
}

/// GCC turns an include of a header in its map into an import, so the map
/// of a unit has only what the unit declares.
#[test]
fn maps_give_a_unit_its_own_imports_and_a_source_all_it_reaches() {
    use cabin_core::{CompilerKind, CxxStandard, StandardDeclaration, parse_cxx_version_output};
    let mut app = target("app", TargetKind::Executable, &["a.cc"], &[]);
    app.language.cxx_standard = Some(StandardDeclaration::Declared(CxxStandard::Cxx20));
    app.header_units = BTreeMap::from([
        ("a.cc".into(), vec!["one.h".into(), "two.h".into()]),
        ("one.h".into(), vec!["deep.h".into()]),
    ]);
    let build = |app: &CoreTarget, dir: &str| {
        let package = Package::new(pkg_name("app"), version(), vec![app.clone()], vec![]).unwrap();
        let graph = single_package_graph(package, "/abs/proj");
        let tc = toolchain_with_cc();
        let gcc = cabin_core::CompilerIdentity {
            kind: CompilerKind::Gcc,
            ..parse_cxx_version_output("clang version 15.2.0")
        };
        let mut req = plan_request(&graph, &tc, dir);
        req.cxx_identity = Some(&gcc);
        plan(&req)
    };
    let planned = build(&app, "/abs/build").unwrap();
    let headers = |source: &str| {
        let compile = compile_for(&planned, source);
        let map = compile.header_map.as_ref().unwrap();
        assert!(map.file.as_str().starts_with(compile.object.as_str()));
        let row = |(header, unit): &(Utf8PathBuf, Utf8PathBuf)| {
            let name = header.strip_prefix("/abs/proj").unwrap().to_string();
            assert!(unit.ends_with(format!("{name}.gcm")), "{unit}");
            name
        };
        let mut names: Vec<_> = map.rows.iter().map(row).collect();
        names.sort();
        // On Windows, a header has a row for each separator GCC may use.
        names.dedup();
        names
    };
    assert_eq!(headers("a.cc"), ["deep.h", "one.h", "two.h"]);
    assert_eq!(headers("one.h"), ["deep.h", "one.h"]);
    assert_eq!(headers("two.h"), ["two.h"]);
    assert_eq!(headers("deep.h"), ["deep.h"]);

    for dir in ["/abs/my build", "/abs/build?"] {
        assert_matches!(build(&app, dir), Err(BuildError::HeaderUnitPath { path, .. }) if path.starts_with(dir));
    }

    // Ninja would compile again if each of two plans replaced the other's map.
    let file = |plan: &BuildGraph| {
        let compile = compile_for(plan, "a.cc");
        compile.header_map.as_ref().unwrap().file.clone()
    };
    app.header_units.insert("a.cc".into(), vec!["one.h".into()]);
    assert_ne!(file(&build(&app, "/abs/build").unwrap()), file(&planned));
}

#[test]
fn clang_cl_header_units_are_named_on_the_command_and_have_no_object() {
    use cabin_core::{CompilerKind, CxxStandard, StandardDeclaration, parse_cxx_version_output};
    let mut app = target("app", TargetKind::Executable, &["a.cc"], &[]);
    app.language.cxx_standard = Some(StandardDeclaration::Declared(CxxStandard::Cxx20));
    app.header_units = BTreeMap::from([
        ("a.cc".into(), vec!["one.h".into()]),
        ("one.h".into(), vec!["deep.h".into()]),
    ]);
    let package = Package::new(pkg_name("app"), version(), vec![app], vec![]).unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain_with_cc();
    let clang_cl = cabin_core::CompilerIdentity {
        kind: CompilerKind::ClangCl,
        ..parse_cxx_version_output("clang version 20.1.8")
    };
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.dialect = Dialect::Msvc;
    req.clang_cl = vec![SourceLanguage::C, SourceLanguage::Cxx];
    req.cxx_identity = Some(&clang_cl);
    let planned = plan(&req).unwrap();

    let deep = compile_for(&planned, "deep.h");
    let one = compile_for(&planned, "one.h");
    let source = compile_for(&planned, "a.cc");
    assert_eq!(one.header_units, std::slice::from_ref(&deep.object));
    // The compiled `one.h` names the file of `deep.h`.
    assert_eq!(source.header_units, std::slice::from_ref(&one.object));
    for compile in [deep, one, source] {
        assert!(compile.header_map.is_none() && compile.clang_depfile);
        let argv = cabin_driver::compile_argv(Dialect::Msvc, compile).unwrap();
        for unit in &compile.header_units {
            assert!(argv.contains(&format!("-fmodule-file={unit}")), "{argv:?}");
        }
    }
    let BuildAction::Link(link) = planned.actions.last().unwrap() else {
        panic!()
    };
    assert_eq!(link.inputs, std::slice::from_ref(&source.object));
}

#[test]
fn each_msvc_archive_contains_the_objects_of_shared_header_units() {
    use cabin_core::{CompilerKind, CxxStandard, StandardDeclaration, parse_cxx_version_output};

    let library = |name: &str, source: &str| {
        let mut lib = target(name, TargetKind::Library, &[source], &[]);
        lib.language.cxx_standard = Some(StandardDeclaration::Declared(CxxStandard::Cxx20));
        lib.header_units = BTreeMap::from([
            (source.into(), vec!["outer.h".into()]),
            ("outer.h".into(), vec!["inner.h".into()]),
        ]);
        lib
    };
    let mut plain = library("plain", "plain.cc");
    plain.header_units.clear();
    let libs = vec![
        library("left", "left.cc"),
        library("right", "right.cc"),
        plain,
    ];
    let package = Package::new(pkg_name("libs"), version(), libs, vec![]).unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain_with_cc();
    let msvc = cabin_core::CompilerIdentity {
        kind: CompilerKind::Msvc,
        ..parse_cxx_version_output("clang version 19.44.35230")
    };
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.dialect = Dialect::Msvc;
    req.cxx_identity = Some(&msvc);
    let bg = plan(&req).unwrap();

    let compiles = compile_actions(&bg);
    assert_eq!(compiles.len(), 5);
    let linked = |header: &str| {
        let unit = compiles
            .iter()
            .find(|c| c.source.ends_with(header))
            .unwrap();
        let CompileMode::HeaderUnit {
            linked: Some(object),
            ..
        } = &unit.mode
        else {
            panic!("missing object for {header}");
        };
        object.clone()
    };
    for (source, library) in [
        ("left.cc", "left.lib"),
        ("right.cc", "right.lib"),
        ("plain.cc", "plain.lib"),
    ] {
        let inputs = bg
            .actions
            .iter()
            .find_map(|action| match action {
                BuildAction::Archive(archive) if archive.output.ends_with(library) => {
                    Some(&archive.inputs)
                }
                _ => None,
            })
            .unwrap();
        let own = compile_for(&bg, source);
        let mut expected = vec![own.object.clone()];
        if source != "plain.cc" {
            expected.extend([linked("outer.h"), linked("inner.h")]);
        }
        assert_eq!(sorted(inputs), sorted(&expected));
    }
}

/// cl writes an object beside each unit, which the target links once, and
/// does not report which file a system name is.
#[test]
fn msvc_links_the_object_of_each_header_unit_and_gets_the_file_of_a_system_header() {
    use cabin_core::{CompilerKind, CxxStandard, StandardDeclaration, parse_cxx_version_output};
    let tmp = assert_fs::TempDir::new().unwrap();
    let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
    for dir in ["one", "two"] {
        std::fs::create_dir(root.join(dir)).unwrap();
        std::fs::write(root.join(dir).join("sys.h"), "").unwrap();
    }
    // MSVC splits only the pairs in the map at `=`, not the name of the map.
    let mut app = target("app", TargetKind::Executable, &["a.cc", "b=1.cc"], &[]);
    app.language.cxx_standard = Some(StandardDeclaration::Declared(CxxStandard::Cxx20));
    app.include_dirs = vec!["one".into(), "two".into()];
    app.header_units = BTreeMap::from([
        ("a.cc".into(), vec!["one.h".into(), "@system/sys.h".into()]),
        ("b=1.cc".into(), vec!["one.h".into()]),
        ("one.h".into(), vec!["deep.h".into()]),
    ]);
    let build = |app: &CoreTarget, dir: &str| {
        let package = Package::new(pkg_name("app"), version(), vec![app.clone()], vec![]).unwrap();
        let graph = single_package_graph(package, root.as_str());
        let tc = toolchain_with_cc();
        let msvc = cabin_core::CompilerIdentity {
            kind: CompilerKind::Msvc,
            ..parse_cxx_version_output("clang version 19.44.35230")
        };
        let mut req = plan_request(&graph, &tc, dir);
        req.dialect = Dialect::Msvc;
        req.cxx_identity = Some(&msvc);
        req.probes.include_dirs = |format, command| {
            assert_eq!(format, ModuleFormat::Msvc);
            let dirs = command.windows(2).filter(|words| words[0] == "/I");
            dirs.map(|words| words[1].as_str().into()).collect()
        };
        plan(&req)
    };
    let planned = build(&app, "/abs/build").unwrap();
    let compile = |source: &Utf8Path| {
        let mut compiles = compile_actions(&planned).into_iter();
        compiles.find(|compile| compile.source == source).unwrap()
    };
    let rows = |source: &str| {
        let map = compile(&root.join(source)).header_map.as_ref()?;
        let rows = map.rows.iter().map(|(header, unit)| {
            assert_eq!(&compile(header).object, unit);
            header.strip_prefix(&root).unwrap().to_string()
        });
        let mut rows: Vec<_> = rows.collect();
        rows.sort();
        Some(rows)
    };
    let system = Utf8Path::new("one").join("sys.h").to_string();
    assert_eq!(rows("a.cc").unwrap(), ["deep.h", "one.h", system.as_str()]);
    assert_eq!(rows("b=1.cc").unwrap(), ["deep.h", "one.h"]);
    assert_eq!(rows("one.h").unwrap(), ["deep.h"]);
    assert_eq!(rows("deep.h"), None);

    let mut linked = Vec::new();
    for compile in compile_actions(&planned) {
        let mode = match &compile.mode {
            CompileMode::HeaderUnit { system, linked } => Some((*system, linked.clone().unwrap())),
            _ => None,
        };
        let quiet = compile.arguments.extra_flags.contains(&"/w".to_owned());
        assert_eq!(quiet, compile.source.ends_with("sys.h"));
        if let Some((system, object)) = mode {
            assert!(!system && object.as_str() == format!("{}.obj", compile.object));
            linked.push(object);
        } else {
            linked.push(compile.object.clone());
        }
    }
    let BuildAction::Link(link) = planned.actions.last().unwrap() else {
        panic!()
    };
    let mut inputs = link.inputs.clone();
    inputs.sort();
    linked.sort();
    assert_eq!(linked.len(), 5);
    assert_eq!(inputs, linked);

    assert_matches!(build(&app, "/abs/a=b"), Err(BuildError::HeaderUnitPath { path, .. }) if path.starts_with("/abs/a=b"));
    app.header_units
        .insert("b=1.cc".into(), vec!["@system/none.h".into()]);
    assert_matches!(build(&app, "/abs/build"), Err(BuildError::HeaderUnitMissing { header, .. }) if header == "none.h");
    // cl has no flag for C++26, which the plan reports for each source.
    app.language.cxx_standard = Some(StandardDeclaration::Declared(CxxStandard::Cxx26));
    let refused = build(&app, "/abs/build").unwrap();
    assert_eq!(refused.standard_violations.len(), 2);
}

/// GCC names a header by the directory it found it in, as the command
/// spells that, or by its real path in a system directory.
#[cfg(unix)]
#[test]
fn gcc_header_units_have_a_row_for_each_path_gcc_may_use() {
    let tmp = assert_fs::TempDir::new().unwrap();
    let root = Utf8PathBuf::from_path_buf(tmp.path().canonicalize().unwrap()).unwrap();
    for file in ["real/a.h", "later/a.h", "pkg/a.h"] {
        std::fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
        std::fs::write(root.join(file), "").unwrap();
    }
    std::os::unix::fs::symlink("real", root.join("link")).unwrap();
    let names = |base: Option<&str>, name: &str, plain: &[&str], dirs: &[&str]| {
        let plain: Vec<_> = plain.iter().map(|dir| root.join(dir)).collect();
        let plain: Vec<_> = plain.iter().map(Utf8PathBuf::as_path).collect();
        let dirs: Vec<_> = dirs.iter().map(|dir| root.join(dir)).collect();
        let base = base.map(|base| root.join(base));
        super::header_units::gcc_names(base.as_deref(), name, &plain, &dirs)
            .into_iter()
            .map(|file| file.as_str().replace(root.as_str(), ""))
            .collect::<Vec<_>>()
    };
    // The first directory with the file.
    assert_eq!(
        names(None, "a.h", &[], &["none", "link", "later"]),
        ["/link/a.h", "/real/a.h"]
    );
    assert_eq!(names(None, "b.h", &[], &["later"]), [""; 0]);
    // A package header has the path of its source and one per spelling.
    assert_eq!(
        names(Some("pkg"), "a.h", &["./pkg"], &["./pkg", "later"]),
        ["/./pkg/a.h", "/pkg/a.h"]
    );
    assert_eq!(
        names(Some("link"), "a.h", &["link"], &["link"]),
        ["/link/a.h"]
    );
    assert_eq!(
        names(Some("link"), "a.h", &[], &["link"]),
        ["/link/a.h", "/real/a.h"]
    );
}

#[test]
fn header_unit_cycles_must_be_reachable_from_the_source() {
    let source = Utf8Path::new("src/app.cc");
    let rows = BTreeMap::from([
        ("start.h".into(), vec!["a.h".into()]),
        ("a.h".into(), vec!["b.h".into()]),
        ("b.h".into(), vec!["a.h".into()]),
    ]);
    assert_eq!(
        header_units::reachable(source, &["leaf.h".into()], &rows).unwrap(),
        ["leaf.h"]
    );
    assert_matches!(
        header_units::reachable(source, &["start.h".into()], &rows),
        Err(BuildError::HeaderUnitCycle { source_path, cycle })
            if source_path == source && cycle == ["a.h", "b.h", "a.h"]
    );
}

#[test]
fn targets_sharing_a_header_unit_must_agree_on_its_nested_imports() {
    use cabin_core::{CxxStandard, StandardDeclaration, parse_cxx_version_output};
    let app = |name: &str, source: &str| {
        let mut app = target(name, TargetKind::Executable, &[source], &[]);
        app.language.cxx_standard = Some(StandardDeclaration::Declared(CxxStandard::Cxx20));
        app.header_units.insert(source.into(), vec!["a.h".into()]);
        app.header_units.insert("a.h".into(), vec!["b.h".into()]);
        app
    };
    let apps = vec![app("one", "one.cc"), app("two", "two.cc")];
    let package = Package::new(pkg_name("apps"), version(), apps, vec![]).unwrap();
    let mut graph = single_package_graph(package, "/abs/proj");
    let tc = toolchain_with_cc();
    let clang = parse_cxx_version_output("clang version 20.1.8");
    let build = |graph: &PackageGraph| {
        let mut req = plan_request(graph, &tc, "/abs/build");
        req.cxx_identity = Some(&clang);
        plan(&req)
    };
    let shared = build(&graph).unwrap();
    assert_eq!(compile_actions(&shared).len(), 4);
    let targets = &mut graph.packages[0].package.targets;
    targets[1]
        .header_units
        .insert("b.h".into(), vec!["c.h".into()]);
    assert_matches!(build(&graph), Err(BuildError::HeaderUnitConflict { path }) if path.ends_with("b.h"));
    graph.packages[0].package.targets[1]
        .defines
        .push("CUSTOM".into());
    assert_eq!(compile_actions(&build(&graph).unwrap()).len(), 7);
}

fn precompiles(bg: &BuildGraph) -> Vec<&CompileAction> {
    compile_actions(bg)
        .into_iter()
        .filter(|c| matches!(c.mode, CompileMode::Precompile(_)))
        .collect()
}

fn pch_artifact(compile: &CompileAction) -> Option<&Utf8Path> {
    match &compile.pch {
        Some(cabin_driver::PchUse::Binary(pch)) => Some(&pch.artifact),
        _ => None,
    }
}

/// What GCC preprocesses names a precompiled header's file and holds
/// none of it, and only ccache reads that file for its key: another
/// wrapper stays off the compiles that write or read one.
#[test]
fn only_ccache_wraps_the_compiles_of_a_gcc_precompiled_header() {
    let graph = pch_graph();
    let tc = toolchain_with_cc();
    // What runs through the wrapper `name`: a source that reads a
    // header, how many of the three precompiles, the excluded source.
    let wrapped = |name: &str, format| {
        let chosen = ResolvedCompilerWrapper {
            kind: cabin_core::CompilerWrapperKind::from_spec(&cabin_core::ToolSpec::parse(name)),
            path: Utf8PathBuf::from(format!("/usr/local/bin/{name}")),
            spec: name.into(),
            source: cabin_core::CompilerWrapperSource::Cli,
            identity: None,
        };
        let mut req = plan_request(&graph, &tc, "/abs/proj/build");
        req.compiler_wrapper = Some(&chosen);
        req.pch = Some(pch_formats(format));
        let bg = plan(&req).unwrap();
        let through = |c: &CompileAction| c.compiler_wrapper.is_some();
        (
            through(compile_for(&bg, "/a.cc")),
            precompiles(&bg).into_iter().filter(|c| through(c)).count(),
            through(compile_for(&bg, "/ex.cc")),
        )
    };
    assert_eq!(wrapped("sccache", PchFormat::Gcc), (false, 0, true));
    assert_eq!(wrapped("ccache", PchFormat::Gcc), (true, 3, true));
    assert_eq!(wrapped("sccache", PchFormat::Clang), (true, 3, true));
}

#[test]
fn clang_cl_database_uses_textual_headers_and_show_includes() {
    let graph = pch_graph();
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.dialect = Dialect::Msvc;
    req.clang_cl = vec![SourceLanguage::C, SourceLanguage::Cxx];
    req.pch = Some(pch_formats(PchFormat::Msvc));
    let bg = plan(&req).unwrap();

    for (source, header) in [("/x.c", "c_pch.h"), ("/a.cc", "pch.h")] {
        let build = compile_for(&bg, source);
        assert!(build.clang_depfile);
        assert_matches!(build.pch, Some(PchUse::Binary(_)));
        let entry = bg
            .compile_commands
            .iter()
            .find(|entry| entry.file == build.source)
            .unwrap();
        assert_eq!(entry.output, build.object);
        let args = &entry.arguments;
        let text = format!("/FI/abs/proj/src/{header}");
        assert!(
            args.iter().any(|arg| arg.replace('\\', "/") == text),
            "{args:?}"
        );
        assert!(args.iter().any(|arg| arg == "/showIncludes"));
        assert!(
            !args
                .iter()
                .any(|arg| arg.starts_with("/Yu") || arg.starts_with("/Fp") || arg == "/clang:-MD")
        );
    }
}

/// Sources that compile alike share one precompiled header per
/// language; a source with its own instruction set gets its own, an
/// excluded one none, and the database spells the header itself.
#[test]
fn precompiled_headers_are_shared_by_the_sources_that_compile_alike() {
    let graph = pch_graph();
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.pch = Some(pch_formats(cabin_driver::PchFormat::Gcc));
    let bg = plan(&req).unwrap();

    let generated = precompiles(&bg);
    assert_eq!(generated.len(), 3, "{generated:#?}");
    let a = pch_artifact(compile_for(&bg, "/a.cc")).unwrap();
    assert_eq!(pch_artifact(compile_for(&bg, "/b.cc")), Some(a));
    let simd = pch_artifact(compile_for(&bg, "/simd.cc")).unwrap();
    let x = pch_artifact(compile_for(&bg, "/x.c")).unwrap();
    assert!(a != simd && a != x && simd != x);
    assert_eq!(pch_artifact(compile_for(&bg, "/ex.cc")), None);
    let simd_generate = generated.iter().find(|c| c.object == simd).unwrap();
    assert_eq!(
        simd_generate.arguments.instruction_sets,
        [cabin_core::InstructionSet::Avx2]
    );
    let header = |c: &CompileAction| match &c.mode {
        CompileMode::Precompile(pch) => pch.header.clone(),
        _ => unreachable!(),
    };
    assert_eq!(header(simd_generate), "/abs/proj/src/pch.h");
    let x_generate = generated.iter().find(|c| c.object == x).unwrap();
    assert_eq!(x_generate.standard.language(), SourceLanguage::C);
    assert_eq!(header(x_generate), "/abs/proj/src/c_pch.h");
    assert!(bg.pch_notes.is_empty(), "{:?}", bg.pch_notes);

    let database = |source: &str| {
        let entry = bg
            .compile_commands
            .iter()
            .find(|c| c.file.as_str().ends_with(source));
        entry.unwrap().arguments.join(" ").replace('\\', "/")
    };
    assert!(
        database("/a.cc").contains("-include /abs/proj/src/pch.h"),
        "{}",
        database("/a.cc")
    );
    assert!(!database("/a.cc").contains("pch-preprocess"));
    assert!(!database("/ex.cc").contains("-include"));

    req.pch = None;
    let bg = plan(&req).unwrap();
    assert!(precompiles(&bg).is_empty());
    assert!(compile_actions(&bg).iter().all(|c| c.pch.is_none()));
    assert!(bg.pch_notes.is_empty());
}

#[test]
fn an_msvc_archive_contains_the_objects_of_both_precompiled_headers() {
    let mut graph = pch_graph();
    graph.packages[0].package.targets[0].kind = TargetKind::Library;
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.dialect = Dialect::Msvc;
    req.pch = Some(pch_formats(cabin_driver::PchFormat::Msvc));
    let bg = plan(&req).unwrap();

    let generated = precompiles(&bg);
    assert_eq!(generated.len(), 3);
    for action in &generated {
        let CompileMode::Precompile(header) = &action.mode else {
            unreachable!();
        };
        assert_ne!(action.object, header.artifact);
    }
    for language in [SourceLanguage::C, SourceLanguage::Cxx] {
        assert!(generated.iter().any(|c| c.standard.language() == language));
    }
    let BuildAction::Archive(archive) = bg.actions.last().unwrap() else {
        panic!("expected an archive");
    };
    let objects: Vec<_> = compile_actions(&bg)
        .iter()
        .map(|c| c.object.clone())
        .collect();
    assert_eq!(objects.len(), 8);
    assert_eq!(objects.iter().collect::<BTreeSet<_>>().len(), 8);
    assert_eq!(sorted(&archive.inputs), sorted(&objects));
}

/// `cl.exe` writes an object beside the precompiled header, which the
/// target links.  The AVX2 sources read a header precompiled with
/// their `/arch:AVX2`, and the other C++ sources, the SSE one included,
/// share one without.
#[test]
fn msvc_links_the_object_its_precompiled_header_compiles_to() {
    use cabin_core::InstructionSet::{Avx, Avx2, Sse41};
    let mut graph = pch_graph();
    let words = &mut graph.packages[0].package.targets[0];
    words.sources.push(Utf8PathBuf::from("src/avx.cc"));
    words.instruction_sets.extend([
        (Utf8PathBuf::from("src/b.cc"), vec![Sse41]),
        (Utf8PathBuf::from("src/avx.cc"), vec![Avx, Avx2]),
    ]);
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.dialect = Dialect::Msvc;
    req.pch = Some(pch_formats(cabin_driver::PchFormat::Msvc));
    let bg = plan(&req).unwrap();
    let generated = precompiles(&bg);
    assert_eq!(generated.len(), 3, "{generated:#?}");
    let inputs = &link_action(&bg).inputs;
    for compile in &generated {
        assert!(inputs.contains(&compile.object), "{inputs:?}");
        assert!(compile.object.as_str().ends_with("pch.obj"));
    }
    let artifact = |source| pch_artifact(compile_for(&bg, source)).unwrap();
    assert_eq!(artifact("/b.cc"), artifact("/a.cc"));
    assert_eq!(artifact("/avx.cc"), artifact("/simd.cc"));
    assert_ne!(artifact("/a.cc"), artifact("/simd.cc"));
    let isa = |compile: &CompileAction| -> Vec<String> {
        let argv = cabin_driver::compile_argv(Dialect::Msvc, compile).unwrap();
        argv.into_iter()
            .filter(|arg| arg.starts_with("/arch:") || arg.starts_with("-m"))
            .collect()
    };
    let precompile = |source| {
        let artifact = artifact(source);
        let generate = generated
            .iter()
            .find(|c| matches!(&c.mode, CompileMode::Precompile(pch) if pch.artifact == artifact));
        generate.unwrap()
    };
    for (source, words) in [
        ("/simd.cc", &["/arch:AVX2"][..]),
        ("/avx.cc", &["/arch:AVX2"]),
        ("/a.cc", &[]),
        ("/b.cc", &[]),
    ] {
        assert_eq!(isa(compile_for(&bg, source)), words, "{source}");
        assert_eq!(isa(precompile(source)), words, "{source}");
    }
}

#[test]
fn gcc_still_precompiles_c_headers_alongside_cxx_modules() {
    use cabin_driver::{ModuleFormat, ModuleSupport, PchFormat};

    let mut graph = module_graph(cabin_core::CxxStandard::Cxx20);
    let greet = &mut graph.packages[0].package.targets[0];
    greet.sources.push("src/helper.c".into());
    greet.language.c_standard = language_for_sources(&["src/helper.c"]).c_standard;
    greet.pch.c = Some("src/c_pch.h".into());
    greet.pch.cxx = Some("src/pch.h".into());
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.modules = Ok(ModuleSupport {
        format: ModuleFormat::Gcc,
        scanner: None,
        scan_compiler: None,
    });
    req.pch = Some(pch_formats(PchFormat::Gcc));
    let bg = plan(&req).unwrap();

    let helper = compile_for(&bg, "helper.c.o");
    assert!(helper.modules.is_none());
    assert_matches!(&helper.pch, Some(PchUse::Binary(pch))
        if pch.header == "/abs/proj/src/c_pch.h");
    for source in ["impl.cc.o", "greet.cppm.o"] {
        let compile = compile_for(&bg, source);
        assert!(compile.modules.is_some(), "{source}");
        assert_eq!(compile.pch, None, "{source}");
    }
    let producers = precompiles(&bg);
    assert_matches!(producers.as_slice(), [producer]
        if producer.standard.language() == SourceLanguage::C
            && Some(producer.object.as_path()) == pch_artifact(helper));
}

/// A precompiled header the compiler cannot read in a compile is
/// reported per source, and once for the target when none reads it.
#[test]
fn modules_and_unknown_compilers_leave_a_precompiled_header_unread() {
    use cabin_driver::{ModuleFormat, ModuleSupport, PchFormat};
    let with_pch = |mut graph: PackageGraph| {
        let greet = &mut graph.packages[0].package.targets[0];
        assert_eq!(greet.name.as_str(), "greet");
        greet.pch.cxx = Some(Utf8PathBuf::from("src/pch.h"));
        graph
    };
    let graph = with_pch(module_graph(cabin_core::CxxStandard::Cxx20));
    let tc = toolchain();
    let notes = |module: ModuleFormat, pch: Option<PchFormat>| {
        let mut req = plan_request(&graph, &tc, "/abs/proj/build");
        req.modules = Ok(ModuleSupport {
            format: module,
            scanner: None,
            scan_compiler: None,
        });
        req.pch = Some(
            pch.map(|pch| (SourceLanguage::Cxx, pch))
                .into_iter()
                .collect(),
        );
        let bg = plan(&req).unwrap();
        let reads = |marker| pch_artifact(compile_for(&bg, marker)).is_some();
        let read = [reads("greet.cppm.o"), reads("impl.cc.o")];
        if module == ModuleFormat::Clang && pch.is_some() {
            let compile = compile_for(&bg, "impl.cc.o");
            let entry = bg
                .compile_commands
                .iter()
                .find(|entry| entry.file == compile.source)
                .unwrap();
            assert_eq!(entry.output, compile.object);
            let map = format!("@{}.modmap", compile.object);
            assert!(entry.arguments.contains(&map), "missing {map}");
            assert!(entry.arguments.windows(2).any(|pair| {
                pair[0] == "-include"
                    && Utf8Path::new(&pair[1]) == Utf8Path::new("/abs/proj/src/pch.h")
            }));
            assert!(!entry.arguments.iter().any(|arg| arg == "-include-pch"));
        }
        let notes = bg.pch_notes.iter().map(|note| {
            let source = note
                .source
                .as_ref()
                .map(|s| s.file_name().unwrap().to_owned());
            (source, note.reason)
        });
        (read, notes.collect::<Vec<_>>())
    };

    let interface = "it is a C++ module interface";
    assert_eq!(
        notes(ModuleFormat::Clang, Some(PchFormat::Clang)),
        (
            [false, true],
            vec![(Some("greet.cppm".to_owned()), interface)]
        )
    );
    let gcc = "GCC reads no precompiled header in a compile that uses C++ modules";
    assert_eq!(
        notes(ModuleFormat::Gcc, Some(PchFormat::Gcc)),
        (
            [false, false],
            vec![
                (Some("greet.cppm".to_owned()), gcc),
                (Some("impl.cc".to_owned()), gcc),
                (None, gcc)
            ]
        )
    );
    let unknown = "Cabin does not know how its compiler precompiles a header";
    assert_eq!(
        notes(ModuleFormat::Clang, None).1.last(),
        Some(&(None, unknown))
    );
}

/// The files under `build_dir` that an edge of `graph` reads and none
/// of its actions writes, as an output of its edge or as a file the
/// Ninja writer puts there before Ninja runs.
fn unbuilt_inputs(graph: &BuildGraph, build_dir: &str) -> Vec<Utf8PathBuf> {
    let built: std::collections::HashSet<&Utf8PathBuf> = graph
        .actions
        .iter()
        .flat_map(BuildAction::products)
        .collect();
    graph
        .actions
        .iter()
        .map(|action| lower(graph.dialect, action).unwrap())
        .flat_map(|edge| {
            let read = edge.inputs.into_iter().chain(edge.implicit_inputs);
            read.chain(edge.dyndep)
        })
        .filter(|path| path.starts_with(build_dir) && !built.contains(path))
        .collect()
}

/// A plan writes every file of the build directory that one of its
/// actions reads, and so does the check made from it, whichever
/// packages it checks: Ninja takes a file no edge writes for a source,
/// and would hand a check what an earlier build left there.
#[test]
fn a_build_and_a_check_write_every_file_they_read() {
    use cabin_driver::{ModuleFormat, ModuleSupport, PchFormat};
    let build_dir = "/abs/proj/build";
    let assert_closed = |req: &PlanRequest<'_>| {
        let bg = plan(req).unwrap();
        assert_eq!(unbuilt_inputs(&bg, build_dir), [] as [&str; 0]);
        let package = PathBuf::from(build_dir).join("dev/packages");
        for selected in [vec![], vec![package]] {
            let checked = crate::into_check_graph(bg.clone(), &selected);
            assert_eq!(
                unbuilt_inputs(&checked, build_dir),
                [] as [&str; 0],
                "checking {selected:?}"
            );
        }
    };

    // Scans, a collation, a module interface, and a modular compile
    // that reads a precompiled header.
    let mut modules = module_graph(cabin_core::CxxStandard::Cxx20);
    modules.packages[0].package.targets[0].pch.cxx = Some(Utf8PathBuf::from("src/pch.h"));
    let tc = toolchain();
    let mut req = plan_request(&modules, &tc, build_dir);
    req.modules = Ok(ModuleSupport {
        format: ModuleFormat::Clang,
        scanner: Some(Utf8PathBuf::from("/usr/bin/clang-scan-deps")),
        scan_compiler: None,
    });
    req.pch = Some(vec![(SourceLanguage::Cxx, PchFormat::Clang)]);
    assert_closed(&req);

    let headers = pch_graph();
    let tc = toolchain_with_cc();
    for (dialect, format) in [
        (Dialect::GnuLike, PchFormat::Gcc),
        (Dialect::GnuLike, PchFormat::Clang),
        (Dialect::Msvc, PchFormat::Msvc),
    ] {
        let mut req = plan_request(&headers, &tc, build_dir);
        req.dialect = dialect;
        req.pch = Some(pch_formats(format));
        assert_closed(&req);
    }
}

/// A header declared for a language that no source of the target
/// compiles in, or whose sources are all excluded, is reported.
#[test]
fn a_precompiled_header_without_a_reader_is_reported() {
    let mut graph = pch_graph();
    let words = &mut graph.packages[0].package.targets[0];
    words.pch.exclude.insert(Utf8PathBuf::from("src/x.c"));
    words.sources.retain(|source| source != "src/simd.cc");
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.pch = Some(pch_formats(cabin_driver::PchFormat::Clang));
    let bg = plan(&req).unwrap();
    let notes: Vec<_> = bg
        .pch_notes
        .iter()
        .map(|n| (n.language, n.source.is_some(), n.reason))
        .collect();
    assert_eq!(
        notes,
        [(
            SourceLanguage::C,
            false,
            "each of its sources in that language is in `pch-exclude`"
        )]
    );

    let words = &mut graph.packages[0].package.targets[0];
    words.sources.retain(|source| source != "src/x.c");
    let bg = plan(&plan_request_with_pch(&graph, &tc)).unwrap();
    assert_eq!(
        bg.pch_notes[0].reason,
        "the target has no source in that language"
    );
}

fn plan_request_with_pch<'a>(
    graph: &'a PackageGraph,
    tc: &'a ResolvedToolchain,
) -> PlanRequest<'a> {
    let mut req = plan_request(graph, tc, "/abs/proj/build");
    req.pch = Some(pch_formats(cabin_driver::PchFormat::Clang));
    req
}

#[test]
fn only_declared_sources_are_subject_to_precompiled_header_exclusions() {
    let mut graph = pch_graph();
    let words = &mut graph.packages[0].package.targets[0];
    words.pch.exclude.insert("src/x.c".into());
    let outputs = HashMap::from([(
        (0, "words".to_owned()),
        BuildScriptOutput {
            sources: vec!["src/x.c".into(), "src/ex.cc".into()],
            ..Default::default()
        },
    )]);
    let tc = toolchain_with_cc();
    let mut req = plan_request_with_pch(&graph, &tc);
    req.build_script_outputs = &outputs;
    let bg = plan(&req).unwrap();
    let compiles = compile_actions(&bg);
    for (source, header) in [("x.c", "c_pch.h"), ("ex.cc", "pch.h")] {
        let path = format!("src/{source}");
        let declared = compiles
            .iter()
            .find(|c| c.source == format!("/abs/proj/{path}"))
            .unwrap();
        assert_eq!(declared.pch, None, "{source}");
        let generated = compiles
            .iter()
            .find(|c| c.source.ends_with(format!(".build-script/out/{path}")))
            .unwrap();
        let Some(PchUse::Binary(pch)) = &generated.pch else {
            panic!("missing binary header for {source}");
        };
        assert_eq!(pch.header, format!("/abs/proj/src/{header}"));
        let producer = precompiles(&bg)
            .into_iter()
            .find(|c| c.object == pch.artifact)
            .unwrap();
        assert_eq!(producer.source, pch.header);
        assert_eq!(producer.standard, generated.standard);
        assert_eq!(
            producer.arguments.instruction_sets,
            generated.arguments.instruction_sets
        );
    }
}

/// A GNU compile without a precompiled header of Cabin's starts with
/// `-imacros` and the profile directory's empty header, ahead of the
/// user's own flags.
#[test]
fn a_gnu_compile_without_a_cabin_pch_starts_with_the_empty_header() {
    let mut graph = pch_graph();
    // Neither reads the target's precompiled header.
    let objective_c = ["src/view.m", "src/view_cxx.mm"];
    graph.packages[0].package.targets[0]
        .sources
        .extend(objective_c.map(Utf8PathBuf::from));
    let tc = toolchain_with_cc();
    let header = crate::layout::EMPTY_HEADER;
    let starts = |compile: &CompileAction| match compile.arguments.provider_flags.as_slice() {
        [flag, path, ..] => flag == "-imacros" && path == header,
        _ => false,
    };

    let bg = plan(&plan_request_with_pch(&graph, &tc)).unwrap();
    for compile in compile_actions(&bg) {
        let builds = matches!(compile.mode, CompileMode::Precompile(_));
        let expected = !builds && pch_artifact(compile).is_none();
        assert_eq!(starts(compile), expected, "{}", compile.object);
    }
    // `src/ex.cc` is in `pch-exclude`.
    for source in ["src/ex.cc"].into_iter().chain(objective_c) {
        assert!(starts(compile_for(&bg, source)), "{source}");
    }

    let user = ResolvedProfileFlags {
        cxxflags: vec!["-imacros".to_owned(), "mine.h".to_owned()],
        ..Default::default()
    };
    let map = HashMap::from([(0, user)]);
    let mut req = plan_request(&graph, &tc, "/abs/proj/build");
    req.build_flags = &map;
    let bg = plan(&req).unwrap();
    for compile in compile_actions(&bg) {
        assert!(starts(compile), "{}", compile.object);
    }
    for command in &bg.compile_commands {
        let first = command.arguments.iter().position(|a| a == "-imacros");
        let ours = first.and_then(|at| command.arguments.get(at + 1));
        assert!(ours.is_some_and(|path| path == header));
    }

    req.dialect = Dialect::Msvc;
    let bg = plan(&req).unwrap();
    assert!(!compile_actions(&bg).into_iter().any(starts));
}

/// A target's own flags cannot also pass a precompiled header.
#[test]
fn a_flag_that_passes_its_own_precompiled_header_is_refused() {
    let graph = pch_graph();
    let tc = toolchain_with_cc();
    for (dialect, flag, next) in [
        (Dialect::GnuLike, "-include-pch", "other.h"),
        (Dialect::GnuLike, "-include", "other.h"),
        (Dialect::GnuLike, "-includeother.h", "-g"),
        (Dialect::GnuLike, "-imacros", "other.h"),
        (Dialect::GnuLike, "-imacrosother.h", "-g"),
        (Dialect::GnuLike, "--include", "other.h"),
        (Dialect::GnuLike, "--include=other.h", "-g"),
        (Dialect::GnuLike, "--imacros", "other.h"),
        (Dialect::GnuLike, "--imacros=other.h", "-g"),
        (Dialect::GnuLike, "--includeother.h", "-g"),
        (Dialect::GnuLike, "--imacrosother.h", "-g"),
        (Dialect::GnuLike, "-Xclang=-include", "-Xclang=other.h"),
        (Dialect::GnuLike, "-chain-include", "-Xclang"),
        (Dialect::GnuLike, "-Wp,-include,other.h", "-g"),
        (Dialect::GnuLike, "-Wp,-DX,--includeother.h", "-g"),
        (Dialect::GnuLike, "-Wp,-imacros", "-Wp,other.h"),
        (Dialect::Msvc, "/FIconfig.h", "/Zi"),
        (Dialect::Msvc, "-Yupch.h", "/Zi"),
    ] {
        let flags = vec![flag.to_owned(), next.to_owned()];
        for build_flags in [
            ResolvedProfileFlags {
                cflags: flags.clone(),
                ..Default::default()
            },
            ResolvedProfileFlags {
                cxxflags: flags.clone(),
                ..Default::default()
            },
        ] {
            let build_flags = HashMap::from([(0, build_flags)]);
            let mut req = plan_request_with_pch(&graph, &tc);
            req.dialect = dialect;
            if dialect == Dialect::Msvc {
                req.pch = Some(pch_formats(cabin_driver::PchFormat::Msvc));
            }
            req.build_flags = &build_flags;
            let error = plan(&req).unwrap_err();
            assert_matches!(
                &error,
                BuildError::PchFlagConflict { flag: found, .. } if found == flag,
                "{error}"
            );
        }
    }
    // Only a compile that reads the header refuses one, and these flags
    // force no include.
    let build_flags = HashMap::from([(
        0,
        ResolvedProfileFlags {
            cflags: vec!["-include".to_owned(), "config.h".to_owned()],
            cxxflags: vec![
                "--include-directory=inc".to_owned(),
                "-Wp,-DX,-Iinc".to_owned(),
                "-Xclang=-fno-pch-timestamp".to_owned(),
            ],
            ..Default::default()
        },
    )]);
    let mut graph = graph;
    graph.packages[0].package.targets[0].pch.c = None;
    let mut req = plan_request_with_pch(&graph, &tc);
    req.build_flags = &build_flags;
    plan(&req).unwrap();

    // What a system library supplies its dependents counts too.
    let mut words = pch_graph().packages.remove(0).package;
    words.targets[0].deps = target("w", TargetKind::Executable, &[], &["sys"]).deps;
    words.dependencies = vec![dep("sys", "../sys")];
    let sys = Package::new(
        pkg_name("sys"),
        version(),
        vec![target("sys", TargetKind::Library, &["src/s.c"], &[])],
        Vec::new(),
    )
    .unwrap();
    let graph = graph_with(
        vec![
            make_pkg("sys", "/abs/sys", sys, vec![]),
            make_pkg("words", "/abs/proj", words, vec![0]),
        ],
        vec![1],
        Some(1),
    );
    let output = BuildScriptOutput {
        external: true,
        provided: crate::SystemTargetInterface {
            compile_args: vec!["-include".to_owned(), "config.h".to_owned()],
            ..Default::default()
        },
        ..Default::default()
    };
    let outputs = HashMap::from([((0, "sys".to_owned()), output)]);
    let mut req = plan_request_with_pch(&graph, &tc);
    req.build_script_outputs = &outputs;
    let error = plan(&req).unwrap_err();
    assert_matches!(
        &error,
        BuildError::PchFlagConflict { flag, .. } if flag == "-include",
        "{error}"
    );
}

/// GCC takes a long option by its first letters, and preprocesses C++
/// itself under `-traditional-cpp`.  Clang reports such flags, but not that
/// it reads no precompiled header under `-ignore-pch`, which GCC refuses.
#[test]
fn a_flag_that_keeps_a_precompiled_header_from_its_sources_is_refused() {
    use SourceLanguage::{C, Cxx};
    use cabin_driver::PchFormat::{Clang, Gcc};
    let graph = pch_graph();
    let tc = toolchain_with_cc();
    for (format, language, flag, refused) in [
        (Gcc, C, "-no-integrated-cpp", true),
        (Gcc, Cxx, "-no-integrated-cpp", true),
        (Gcc, Cxx, "--no-i", true),
        (Gcc, Cxx, "--no-integrated-cpp", true),
        (Gcc, C, "-traditional-cpp", true),
        (Gcc, C, "--traditional-", true),
        (Gcc, Cxx, "-traditional-cpp", false),
        (Gcc, C, "-traditional", false),
        (Gcc, C, "--traditional", false),
        (Gcc, C, "-nostdinc", false),
        (Clang, C, "-no-integrated-cpp", false),
        (Clang, C, "-ignore-pch", true),
        (Clang, Cxx, "-ignore-pch", true),
        (Gcc, Cxx, "-ignore-pch", false),
    ] {
        let flags = vec![flag.to_owned()];
        let (cflags, cxxflags) = match language {
            C => (flags, Vec::new()),
            Cxx => (Vec::new(), flags),
        };
        let user = ResolvedProfileFlags {
            cflags,
            cxxflags,
            ..Default::default()
        };
        let build_flags = HashMap::from([(0, user)]);
        let mut req = plan_request_with_pch(&graph, &tc);
        req.pch = Some(pch_formats(format));
        req.build_flags = &build_flags;
        let result = crate::saved_temps::validate_precompiled_macros(&plan(&req).unwrap());
        let named = matches!(&result, Err(BuildError::PchLosesMacros { flag: f, .. }) if f == flag);
        assert_eq!(named, refused, "{format:?} {language:?} {flag}");
        assert_eq!(result.is_err(), refused, "{format:?} {language:?} {flag}");
    }
}

/// `clang-cl` takes `-save-temps` behind `/clang:` alone, whichever
/// spelling comes last, and `cl` does not take it.
#[test]
fn a_precompile_loses_its_macros_only_with_a_flag_its_compiler_takes() {
    let graph = pch_graph();
    let tc = toolchain_with_cc();
    let (clang, both) = (
        "/clang:-save-temps",
        [SourceLanguage::C, SourceLanguage::Cxx],
    );
    for (format, clang_cl, flags, refused) in [
        (
            cabin_driver::PchFormat::Msvc,
            &both[..],
            [clang, "-save-temps"],
            true,
        ),
        (
            cabin_driver::PchFormat::Msvc,
            &both,
            ["-save-temps", "/W4"],
            false,
        ),
        (
            cabin_driver::PchFormat::Msvc,
            &[],
            ["-save-temps", clang],
            false,
        ),
        (
            cabin_driver::PchFormat::Clang,
            &[],
            ["-save-temps", "-Wall"],
            true,
        ),
        (
            cabin_driver::PchFormat::Clang,
            &[],
            ["--save-stats", "-Wall"],
            false,
        ),
        (cabin_driver::PchFormat::Gcc, &[], ["--save", "-Wall"], true),
    ] {
        let user = ResolvedProfileFlags {
            cflags: flags.map(str::to_owned).to_vec(),
            ..Default::default()
        };
        let build_flags = HashMap::from([(0, user)]);
        let mut req = plan_request_with_pch(&graph, &tc);
        if format == cabin_driver::PchFormat::Msvc {
            req.dialect = Dialect::Msvc;
        }
        req.pch = Some(pch_formats(format));
        req.clang_cl = clang_cl.to_vec();
        req.build_flags = &build_flags;
        let result = crate::saved_temps::validate_precompiled_macros(&plan(&req).unwrap());
        let found = match &result {
            Err(BuildError::PchLosesMacros { header, flag }) => {
                assert!(header.ends_with("src/c_pch.h"), "{header}");
                Some(flag.as_str())
            }
            _ => None,
        };
        assert_eq!(found, refused.then_some(flags[0]), "{flags:?}");
    }
}

/// The plan of a program with these raw flags, whose `main.cc` imports
/// the header `units`, and the C++ compiler it is for.
fn module_plan(
    format: cabin_driver::ModuleFormat,
    flags: &[&str],
    modules: &[&str],
    units: &[&str],
) -> (BuildGraph, cabin_core::CompilerIdentity) {
    use cabin_core::CompilerKind;
    use cabin_driver::ModuleFormat::{Clang, ClangCl, Gcc, Msvc};
    let sources: Vec<_> = modules.iter().copied().chain(["main.cc"]).collect();
    let mut app = target("app", TargetKind::Executable, &sources, &[]);
    app.language.cxx_standard = Some(StandardDeclaration::Declared(CxxStandard::Cxx20));
    if !units.is_empty() {
        let units = units.iter().map(|unit| (*unit).into()).collect();
        app.header_units = BTreeMap::from([("main.cc".into(), units)]);
    }
    let package = Package::new(pkg_name("app"), version(), vec![app], vec![]).unwrap();
    let graph = single_package_graph(package, "/abs/proj");
    let user = ResolvedProfileFlags {
        cxxflags: flags.iter().map(|&flag| flag.to_owned()).collect(),
        ..Default::default()
    };
    let build_flags = HashMap::from([(0, user)]);
    let identity = cabin_core::CompilerIdentity {
        kind: match format {
            Clang => CompilerKind::Clang,
            ClangCl => CompilerKind::ClangCl,
            Gcc => CompilerKind::Gcc,
            Msvc => CompilerKind::Msvc,
        },
        ..cabin_core::parse_cxx_version_output("clang version 21.1.8")
    };
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, "/abs/build");
    if matches!(format, ClangCl | Msvc) {
        req.dialect = Dialect::Msvc;
    }
    if format == ClangCl {
        req.clang_cl = vec![SourceLanguage::Cxx];
    }
    req.cxx_identity = Some(&identity);
    req.build_flags = &build_flags;
    req.modules = Ok(cabin_driver::ModuleSupport {
        format,
        scanner: None,
        scan_compiler: None,
    });
    (plan(&req).unwrap(), identity)
}

/// Clang tells the texts of two module interfaces that one source imports
/// apart by their names, so with `-save-temps` each needs its own file.
#[test]
fn clang_interfaces_do_not_share_the_name_of_their_text() {
    use cabin_driver::ModuleFormat::{Clang, ClangCl, Gcc, Msvc};
    let (cwd, obj) = ("-save-temps", "-save-temps=obj");
    let cl_obj = "/clang:-save-temps=obj";
    // `None` asks for the whole check that runs ahead of Ninja.
    let refused = |format, flag: &str, modules: &[&str], fold_case| {
        let (planned, _) = module_plan(format, &[flag], modules, &[]);
        let result = match fold_case {
            Some(fold) => crate::saved_temps::validate_kept_interfaces(&planned, fold),
            None => crate::validate_output_paths(&planned, "/abs/build/dev".as_ref()),
        };
        match result {
            Ok(()) => {
                // With a directory each, they can compile at once.
                assert!(!flag.ends_with("=obj") || !planned.needs_one_job());
                false
            }
            Err(BuildError::SharedInterfaceTemps {
                first,
                second,
                flag: named,
            }) => {
                assert_ne!(first, second);
                assert!(
                    modules
                        .iter()
                        .all(|p| first.ends_with(p) || second.ends_with(p))
                );
                assert_eq!(named, flag);
                true
            }
            Err(other) => panic!("{other}"),
        }
    };
    let two_dirs = &["a/calc.cppm", "b/calc.cppm"][..];
    let one_dir = &["a/calc.cppm", "a/calc.ccm"][..];
    for (format, flag, modules, expected) in [
        (Clang, cwd, two_dirs, true),
        (Clang, obj, two_dirs, false),
        (Clang, obj, one_dir, true),
        (Clang, "-g", one_dir, false),
        // Nothing reads what is kept of an ordinary source.
        (Clang, cwd, &["a/calc.cppm", "b/calc.cc"], false),
        (Clang, cwd, &["a/one.cppm", "a/two.cppm"], false),
        (ClangCl, cl_obj, two_dirs, true),
        (ClangCl, cwd, two_dirs, false),
        (Gcc, cwd, two_dirs, false),
        (Msvc, cwd, two_dirs, false),
    ] {
        let found = refused(format, flag, modules, None);
        assert_eq!(found, expected, "{format:?} {flag} {modules:?}");
    }
    let cased = &["a/Calc.cppm", "b/calc.cppm"][..];
    assert!(refused(Clang, cwd, cased, Some(true)));
    assert!(!refused(Clang, cwd, cased, Some(false)));
    let sigma = &["a/xΣ.cppm", "b/xσ.cppm"][..];
    assert!(refused(Clang, cwd, sigma, Some(true)));
    assert!(!refused(Clang, cwd, sigma, Some(false)));
}

/// Clang's importers read again what a module interface or a header unit
/// was compiled from.  Another command can replace a file that
/// `-save-temps` keeps, so an interface takes a copy of it, and a header
/// unit gets no such flag.
#[test]
fn clang_importers_read_no_kept_file() {
    use cabin_core::{ToolDetection, ToolchainDetectionReport};
    use cabin_driver::ModuleFormat::{Clang, ClangCl, Gcc, Msvc};
    // The raw flags of the interface, the header unit and their importer.
    let named = |format, flags: &[&str]| {
        let units = &["one/unit.h", "two/unit.h"];
        let (planned, identity) = module_plan(format, flags, &["calc.cppm"], units);
        let ar = cabin_core::parse_ar_version_output("GNU ar (GNU Binutils) 2.45");
        let report = ToolchainDetectionReport {
            cxx: Some(ToolDetection {
                path: "/usr/bin/c++".into(),
                capabilities: cabin_core::derive_cxx_capabilities(&identity),
                identity,
            }),
            cc: None,
            ar: ToolDetection {
                path: "/usr/bin/ar".into(),
                capabilities: cabin_core::derive_ar_capabilities(&ar),
                identity: ar,
            },
        };
        let planned = planned.name_temps(&report);
        crate::validate_output_paths(&planned, "/abs/build/dev".as_ref()).unwrap();
        let raw = ["calc.cppm", "one/unit.h", "main.cc"].map(|source| {
            let compile = planned.actions.iter().find_map(|action| match action {
                BuildAction::Compile(c)
                    if !matches!(c.mode, CompileMode::Scan { .. })
                        && c.source.ends_with(source) =>
                {
                    Some(c)
                }
                _ => None,
            });
            compile.unwrap().arguments.extra_flags.join(" ")
        });
        (raw, planned.leaves_out_unit_temps())
    };
    let embed = "-Xclang -fmodules-embed-all-files";
    for (format, flags, interface, unit, left_out) in [
        (Clang, &["-save-temps"][..], embed, "", true),
        (Clang, &["--sa", "-g", "-save-temps=obj"], embed, "-g", true),
        // Alone, the second would delete the text that importers read.
        (
            Clang,
            &["-save-temps", "-no-integrated-cpp"],
            embed,
            "",
            true,
        ),
        (Clang, &["-g"], "", "-g", false),
        (ClangCl, &["/clang:-save-temps", "/W4"], embed, "/W4", true),
        (
            ClangCl,
            &["/clang:-save-temps", "/clang:-no-integrated-cpp"],
            embed,
            "",
            true,
        ),
        (ClangCl, &["-save-temps"], "", "-save-temps", false),
        (Msvc, &["-save-temps"], "", "-save-temps", false),
    ] {
        let user = flags.join(" ");
        let interface = format!("{user} {interface}").trim_end().to_owned();
        let expected = [interface, unit.to_owned(), user];
        assert_eq!(named(format, flags), (expected, left_out), "{format:?}");
    }
    // GCC's importers read the interface alone.
    let (raw, left_out) = named(Gcc, &["-save-temps"]);
    assert!(
        raw.iter()
            .all(|raw| raw.contains("-save-temps -c -dumpbase"))
    );
    assert!(!left_out && !raw[0].contains(embed));
}

// ---------------------------------------------------------------------------
// `deps` entries through an optional dependency
// ---------------------------------------------------------------------------

/// `lib` (index 0) has one C library.  `app` (index 1) declares it
/// with `declaration`, has the feature `with-lib = ["dep:lib"]`, and
/// holds `targets`; a normal edge backs the declaration, as the loader
/// records for a path dependency whether or not it is enabled.
fn optional_dep_graph(targets: Vec<CoreTarget>, declaration: Dependency) -> PackageGraph {
    let lib = Package::new(
        pkg_name("lib"),
        version(),
        vec![target("lib", TargetKind::Library, &["src/lib.c"], &[])],
        Vec::new(),
    )
    .unwrap();
    let features = cabin_core::Features {
        features: [("with-lib".to_owned(), vec!["dep:lib".to_owned()])].into(),
        ..cabin_core::Features::default()
    };
    let app = Package::with_config(cabin_core::PackageConfigInput {
        name: pkg_name("app"),
        version: version(),
        targets,
        dependencies: vec![declaration],
        features,
    })
    .unwrap();
    let mut app = make_pkg("app", "/abs/app", app, vec![0]);
    app.deps[0].condition = app.package.dependencies[0].condition.clone();
    app.deps[0].kind = app.package.dependencies[0].kind;
    graph_with(
        vec![make_pkg("lib", "/abs/lib", lib, vec![]), app],
        vec![1],
        Some(1),
    )
}

fn optional_lib() -> Dependency {
    Dependency {
        optional: true,
        ..dep("lib", "../lib")
    }
}

fn app_naming(reference: cabin_core::TargetDep) -> CoreTarget {
    let mut app = target("app", TargetKind::Executable, &["src/main.cc"], &[]);
    app.deps = vec![reference];
    app
}

/// Whether the plan archives a library `lib` of the package `package`.
fn archives_lib(graph: &BuildGraph, package: &str) -> bool {
    graph.actions.iter().any(|action| {
        let output = primary_output(action);
        output.file_name() == Some("liblib.a")
            && output.parent().and_then(Utf8Path::file_name) == Some(package)
    })
}

/// Every spelling of a `deps` entry resolves through an optional
/// dependency only once its own package enables it.
#[test]
fn deps_entry_needs_its_optional_dependency_enabled() {
    let tc = toolchain_with_cc();
    let on = enabled(&[(1, &["lib"])]);
    for reference in [
        cabin_core::TargetDep::private("lib"),
        cabin_core::TargetDep::private("lib:lib"),
        cabin_core::TargetDep {
            reference: "lib".to_owned(),
            public: true,
        },
    ] {
        let written = reference.reference.clone();
        let graph = optional_dep_graph(vec![app_naming(reference)], optional_lib());
        let mut req = plan_request(&graph, &tc, "/abs/build");
        let error = plan(&req).unwrap_err();
        assert_matches!(
            &error,
            BuildError::OptionalDependencyNotEnabled { consumer, reference, package, .. }
                if consumer == "app:app" && *reference == written && package == "app",
            "{error}"
        );
        let message = error.to_string();
        assert!(
            message.contains("but `lib` is an optional dependency")
                && message.contains("`--features with-lib`"),
            "{message}"
        );
        req.enabled_optional_deps = Some(&on);
        assert!(archives_lib(&plan(&req).unwrap(), "lib"));
    }
}

/// The gate is the declaring package's in the plan's context: another
/// package that reaches `lib`, or enables it for itself, links it
/// without making `app`'s disabled edge resolve.
#[test]
fn optional_dependency_is_enabled_per_declaring_package() {
    let tc = toolchain_with_cc();
    let mut graph = optional_dep_graph(
        vec![app_naming(cabin_core::TargetDep::private("lib"))],
        optional_lib(),
    );
    let other = Package::new(
        pkg_name("other"),
        version(),
        vec![target(
            "other",
            TargetKind::Executable,
            &["src/main.c"],
            &["lib"],
        )],
        vec![optional_lib()],
    )
    .unwrap();
    graph
        .packages
        .push(make_pkg("other", "/abs/other", other, vec![0]));
    graph.primary_packages.push(2);

    let elsewhere = enabled(&[(2, &["lib"])]);
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.enabled_optional_deps = Some(&elsewhere);
    let error = plan(&req).unwrap_err();
    assert_matches!(
        &error,
        BuildError::OptionalDependencyNotEnabled { consumer, .. } if consumer == "app:app",
        "{error}"
    );
    req.selected_packages = Some(&[2]);
    assert!(archives_lib(&plan(&req).unwrap(), "lib"));
}

/// Command-line features reach a selected package of the target
/// context only; elsewhere the fix names the dependency entry.
#[test]
fn disabled_optional_dependency_fix_follows_where_features_come_from() {
    let tc = toolchain_with_cc();
    let graph = optional_dep_graph(
        vec![app_naming(cabin_core::TargetDep::private("lib"))],
        optional_lib(),
    );
    let mut req = plan_request(&graph, &tc, "/abs/build");
    let not_cli = |req: &PlanRequest<'_>| {
        let message = plan(req).unwrap_err().to_string();
        assert!(!message.contains("--features"), "{message}");
        assert!(
            message.contains(r#"list `with-lib` in the `[features] default` of "app""#)
                && message.contains(r#"`features = ["with-lib"]`"#),
            "{message}"
        );
    };
    // Feature flags must name a feature of every selected package.
    req.selected_packages = Some(&[0, 1]);
    not_cli(&req);
    // A tool built for the build machine.
    req.selected_packages = None;
    req.build_context = true;
    not_cli(&req);
    // A package the selection only reaches.
    req.build_context = false;
    req.selected = Some(vec![ManifestTargetSelector::parse("app:app")]);
    req.selected_packages = Some(&[0]);
    not_cli(&req);

    // A request on the dependency enables it too; with no feature
    // that does, the fix is to declare one.
    let mut graph = graph;
    let features = |name: &str, entries: &[&str]| {
        let entries = entries.iter().map(|&entry| entry.to_owned()).collect();
        cabin_core::Features {
            features: [(name.to_owned(), entries)].into(),
            ..cabin_core::Features::default()
        }
    };
    graph.packages[0].package.features = features("fancy", &[]);
    graph.packages[1].package.features = features("with-fancy", &["lib/fancy"]);
    let message = plan(&plan_request(&graph, &tc, "/abs/build"))
        .unwrap_err()
        .to_string();
    assert!(message.contains("`--features with-fancy`"), "{message}");
    graph.packages[1].package.features = cabin_core::Features::default();
    let message = plan(&plan_request(&graph, &tc, "/abs/build"))
        .unwrap_err()
        .to_string();
    assert!(
        message.contains(r#"no feature of "app" enables it"#) && !message.contains("--features"),
        "{message}"
    );
}

/// What resolved before still resolves without the optional
/// dependency: a same-package target of that name, and an activated
/// dev edge under a dev-only target.  A declaration for another
/// platform or another kind stays an unknown reference.
#[test]
fn disabled_optional_dependency_leaves_other_lookups_alone() {
    let tc = toolchain_with_cc();
    let app = || app_naming(cabin_core::TargetDep::private("lib"));

    let own = target("lib", TargetKind::Library, &["src/own.cc"], &[]);
    let graph = optional_dep_graph(vec![app(), own], optional_lib());
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.selected = Some(vec![ManifestTargetSelector::parse("app:app")]);
    let own_first = plan(&req).unwrap();
    assert!(archives_lib(&own_first, "app") && !archives_lib(&own_first, "lib"));

    let mut test = app();
    test.kind = TargetKind::Test;
    let mut graph = optional_dep_graph(vec![test], optional_lib());
    let dev = cabin_workspace::DependencyEdge {
        kind: cabin_core::DependencyKind::Dev,
        ..graph.packages[1].deps[0].clone()
    };
    graph.packages[1].deps.push(dev);
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.selected = Some(vec![ManifestTargetSelector::parse("app")]);
    assert!(archives_lib(&plan(&req).unwrap(), "lib"));
    // The build context activates no dev dependency.
    req.build_context = true;
    let error = plan(&req).unwrap_err();
    assert_matches!(
        &error,
        BuildError::OptionalDependencyNotEnabled { .. },
        "{error}"
    );
    // Nor may a program link it through the test.
    let program = target("program", TargetKind::Executable, &["src/main.c"], &["app"]);
    graph.packages[1].package.targets.push(program);
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.selected = Some(vec![ManifestTargetSelector::parse("program")]);
    let error = plan(&req).unwrap_err();
    assert_matches!(
        &error,
        BuildError::OptionalDependencyNotEnabled { consumer, .. } if consumer == "app:app",
        "{error}"
    );

    let mut elsewhere = optional_lib();
    elsewhere.condition = Some(cabin_core::Condition::parse_cfg(r#"cfg(os = "plan9")"#).unwrap());
    let mut build = optional_lib();
    build.kind = cabin_core::DependencyKind::Build;
    for declaration in [elsewhere, build] {
        let graph = optional_dep_graph(vec![app()], declaration);
        let error = plan(&plan_request(&graph, &tc, "/abs/build")).unwrap_err();
        assert_matches!(&error, BuildError::UnknownTargetReference(name) if name == "lib", "{error}");
    }
}

/// A link with `ldflags` depends on its package's build script, once it
/// has run: the flags can name a file the script watches.
#[test]
fn only_a_link_with_ldflags_depends_on_the_build_script() {
    let app = target("app", TargetKind::Executable, &["src/main.cc"], &[]);
    let package = Package::new(pkg_name("app"), version(), vec![app], Vec::new()).unwrap();
    let graph = single_package_graph(package, "/abs/app");
    let tc = toolchain();
    let flags = HashMap::from([(
        0,
        ResolvedProfileFlags {
            ldflags: vec!["-Wl,-T,/abs/app/layout.ld".to_owned()],
            ..Default::default()
        },
    )]);
    let ran = HashMap::from([(
        (0, crate::planner::script_name(false).to_owned()),
        crate::BuildScriptOutput::default(),
    )]);
    let stamp = |flagged: bool, scripted: bool| {
        let mut req = plan_request(&graph, &tc, "/abs/build");
        if flagged {
            req.build_flags = &flags;
        }
        if scripted {
            req.build_script_outputs = &ran;
        }
        link_action(&plan(&req).unwrap()).rerun_stamp.clone()
    };
    assert_eq!(
        stamp(true, true).unwrap(),
        "/abs/build/dev/packages/app/.build-script/stamp"
    );
    assert_eq!(stamp(false, true), None);
    assert_eq!(stamp(true, false), None);

    // The script's own link never waits for what its run writes.
    let mut script = build_script(0, "build.cpp", &[]);
    script.build_context = true;
    script.flags = flags[&0].clone();
    let ran = HashMap::from([(
        (0, script.name().to_owned()),
        crate::BuildScriptOutput::default(),
    )]);
    let mut req = plan_request(&graph, &tc, "/abs/build");
    req.build_context = true;
    req.selected_packages = Some(&[]);
    req.build_scripts = std::slice::from_ref(&script);
    req.build_script_outputs = &ran;
    assert_eq!(link_action(&plan(&req).unwrap()).rerun_stamp, None);
}

/// A compile or link depends on each file its flags name, and on a stamp of
/// each name.  A file that does not exist is left to the tool to report.
#[test]
fn compiles_and_links_depend_on_the_files_their_flags_name() {
    let tmp = assert_fs::TempDir::new().unwrap();
    let dir = Utf8PathBuf::from_path_buf(tmp.path().to_owned()).unwrap();
    for file in ["c.txt", "cxx.txt", "all.txt", "link.txt"] {
        std::fs::write(dir.join(file), "").unwrap();
    }
    let sources = &["src/main.c", "src/util.cc"];
    let app = target("app", TargetKind::Executable, sources, &[]);
    let package = Package::new(pkg_name("app"), version(), vec![app], Vec::new()).unwrap();
    let graph = single_package_graph(package, "/abs/app");
    let tc = toolchain_with_cc();
    let flags = HashMap::from([(
        0,
        ResolvedProfileFlags {
            extra_compile_args: vec![format!("@{dir}/all.txt")],
            cflags: vec![format!("@{dir}/c.txt"), format!("@{dir}/missing.txt")],
            cxxflags: vec![format!("@{dir}/cxx.txt")],
            ldflags: vec![format!("-Wl,-T,{dir}/link.txt,-Map,{dir}/c.txt")],
            ..Default::default()
        },
    )]);
    let mut req = plan_request(&graph, &tc, dir.join("build").as_str());
    req.build_flags = &flags;
    let before = plan(&req).unwrap();
    let stamps_of = |inputs: &[Utf8PathBuf], names: &[&str]| {
        let (files, stamps): (Vec<_>, Vec<_>) = inputs
            .iter()
            .cloned()
            .partition(|input| input.parent() == Some(&dir));
        let named: Vec<Utf8PathBuf> = names.iter().map(|name| dir.join(name)).collect();
        assert_eq!(files, named);
        stamps
    };
    let compiles: Vec<CompileAction> = compile_actions(&before).into_iter().cloned().collect();
    let c = compile_action_for(&compiles, SourceLanguage::C);
    let c = stamps_of(&c.flag_files, &["all.txt", "c.txt"]);
    let cxx = compile_action_for(&compiles, SourceLanguage::Cxx);
    let cxx = stamps_of(&cxx.flag_files, &["all.txt", "cxx.txt"]);
    let link = stamps_of(&link_action(&before).flag_files, &["link.txt"]);
    assert_eq!((c.len(), cxx.len(), link.len()), (3, 2, 1));
    // Two lists of names can come with the same command, so what one build
    // found under a name must count for both.
    assert_eq!(c[0], cxx[0]);

    std::fs::write(dir.join("missing.txt"), "").unwrap();
    let after = plan(&req).unwrap();
    let changed = after
        .flag_stamps
        .iter()
        .filter(|(stamp, text)| before.flag_stamps[*stamp] != **text);
    assert!(changed.map(|(stamp, _)| stamp).eq([&c[2]]));
}

/// Every compile waits for the stamps of its search, and only a header with
/// a choice changes one.
#[test]
fn a_stamp_says_which_headers_have_a_choice() {
    let tmp = assert_fs::TempDir::new().unwrap();
    let dir = Utf8PathBuf::from_path_buf(tmp.path().to_owned()).unwrap();
    let write = |file: &str| {
        let file = dir.join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "").unwrap();
    };
    let mut app = target("app", TargetKind::Executable, &["src/main.c"], &[]);
    app.include_dirs = vec!["one".into(), "two".into(), "three".into()];
    // The same directories have the same stamps in each spelling, or a build
    // of one target would leave an old stamp to the other.
    let mut other = target("other", TargetKind::Executable, &["src/other.c"], &[]);
    other.include_dirs = vec!["one/.".into(), "two/".into(), "three".into()];
    let targets = vec![app, other];
    let package = Package::new(pkg_name("app"), version(), targets, Vec::new()).unwrap();
    let graph = single_package_graph(package, dir.as_str());
    let tc = toolchain_with_cc();
    let stamps = || {
        let graph = plan(&plan_request(&graph, &tc, dir.join("build").as_str())).unwrap();
        for compile in compile_actions(&graph) {
            let waited: BTreeSet<_> = compile.flag_files.iter().collect();
            assert!(graph.flag_stamps.keys().eq(waited));
        }
        graph.flag_stamps
    };
    // `cl` checks a source with the same command for each spelling.
    let names = |build: &str, name: &str| {
        let mut req = plan_request(&graph, &tc, dir.join(build).as_str());
        req.selected = Some(vec![ManifestTargetSelector::parse(name)]);
        let stamps = plan(&req).unwrap().flag_stamps.into_keys();
        let names = stamps.map(|stamp| stamp.file_name().unwrap().to_owned());
        names.collect::<BTreeSet<_>>()
    };
    let expected = names("build", "app");
    assert_eq!(names("./build", "app"), expected);
    assert_eq!(names("build", "other"), expected);
    write("one/a.h");
    write("two/b.h");
    write("two/api");
    write("three/d.h");
    write("three/late.h");
    write("src/main.c");
    #[cfg(unix)]
    for link in ["late.h", ".cabin-workspace"] {
        let missing = Utf8Path::new("../missing").join(link);
        std::os::unix::fs::symlink(missing, dir.join("one").join(link)).unwrap();
    }
    // `<app/a.h>` finds `a.h` through such a link.
    #[cfg(unix)]
    for link in ["app", "twin"] {
        for include in ["one", "two", "three"] {
            std::os::unix::fs::symlink(".", dir.join(include).join(link)).unwrap();
        }
    }
    let mut before = stamps();
    assert_eq!(before.len(), 2);
    for (file, changed) in [
        ("two/c.h", 0),
        ("one/b.h", 1),
        ("three/b.h", 1),
        ("two/deep/er/d.h", 0),
        ("one/deep/er/d.h", 1),
        ("one/deep/stdio.h", 0),
        ("one/stdio.h", 1),
        ("src/e.h", 0),
        ("one/api/detail.h", 0),
        // Two directories have this header, and a source only the directory.
        ("one/raw", 0),
        ("three/raw", 1),
        ("src/raw/unrelated.h", 0),
        ("one/.DS_Store", 0),
        ("two/.DS_Store", 0),
        ("one/.git/index", 0),
        ("two/.git/index", 0),
        // What another build makes there is no reason to compile again.
        ("one/build/.cabin-workspace", 0),
        ("two/build/.cabin-workspace", 0),
        ("one/build/dev/f.h", 0),
        ("two/build/dev/f.h", 0),
        ("one/build/g.h", 0),
        ("two/build/g.h", 1),
        // A quoted include in `main.c` finds these first.
        ("src/a.h", 1),
        ("src/deep/er/unrelated.h", 0),
        ("src/deep/er/d.h", 1),
        #[cfg(unix)]
        ("src/app/a.h", 1),
        #[cfg(unix)]
        ("src/twin/a.h", 1),
        #[cfg(unix)]
        ("missing/late.h", 1),
    ] {
        write(file);
        let after = stamps();
        assert!(after.keys().eq(before.keys()));
        let differ = after
            .iter()
            .filter(|(stamp, text)| before[*stamp] != **text);
        assert_eq!(differ.count(), changed, "{file}");
        before = after;
    }
    // `<api>` finds `two/api` as long as this is a directory.
    std::fs::remove_dir_all(dir.join("one/api")).unwrap();
    assert_eq!(stamps(), before);
    write("one/api");
    assert_ne!(stamps(), before);

    // As many places as before, but other ones.
    write("two/moved.h");
    write("three/moved.h");
    let before = stamps();
    std::fs::remove_file(dir.join("three/moved.h")).unwrap();
    write("one/moved.h");
    assert_ne!(stamps(), before);
}

/// The compiler gets a file of Cabin's for the first of these, and the others
/// lie below the build directory too.
#[test]
fn a_quoted_include_starts_beside_a_precompiled_header_and_a_generated_source() {
    let tmp = assert_fs::TempDir::new().unwrap();
    let dir = Utf8PathBuf::from_path_buf(tmp.path().to_owned()).unwrap();
    let sources = &["src/main.c", "build/dev/made/listed.c"];
    let mut app = target("app", TargetKind::Executable, sources, &[]);
    app.include_dirs = vec!["include".into()];
    app.pch.c = Some("pch/all.h".into());
    let package = Package::new(pkg_name("app"), version(), vec![app], Vec::new()).unwrap();
    let graph = single_package_graph(package, dir.as_str());
    let outputs = HashMap::from([(
        (0, "app".to_owned()),
        BuildScriptOutput {
            sources: vec!["generated.c".into()],
            ..Default::default()
        },
    )]);
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, dir.join("build").as_str());
    req.pch = Some(pch_formats(cabin_driver::PchFormat::Gcc));
    req.build_script_outputs = &outputs;
    let write_header = |beside: &Utf8Path| std::fs::write(beside.join("value.h"), "").unwrap();
    std::fs::create_dir(dir.join("include")).unwrap();
    write_header(&dir.join("include"));
    let before = plan(&req).unwrap();
    let generated = compile_for(&before, "generated.c").source.parent();
    for (object, beside) in [
        (".gch", &*dir.join("pch")),
        ("generated.c", generated.unwrap()),
        ("listed.c", &*dir.join("build/dev/made")),
    ] {
        std::fs::create_dir_all(beside).unwrap();
        let (before, compile) = (plan(&req).unwrap(), compile_for(&before, object));
        write_header(beside);
        let after = plan(&req).unwrap().flag_stamps;
        let mut again = compile_actions(&before);
        again.retain(|compile| {
            let mut stamps = compile.flag_files.iter();
            stamps.any(|stamp| before.flag_stamps[stamp] != after[stamp])
        });
        assert_eq!(again, [compile]);
    }
}

/// `include-dirs = ["."]` has the sources of a small package in one of their
/// include directories, and a link can name it once more.
#[cfg(unix)]
#[test]
fn a_directory_has_no_choice_with_itself() {
    let tmp = assert_fs::TempDir::new().unwrap();
    let dir = Utf8PathBuf::from_path_buf(tmp.path().canonicalize().unwrap()).unwrap();
    std::os::unix::fs::symlink(".", dir.join("again")).unwrap();
    let mut app = target("app", TargetKind::Executable, &["main.c"], &[]);
    app.include_dirs = vec![".".into(), "deep".into(), "again".into()];
    let package = Package::new(pkg_name("app"), version(), vec![app], Vec::new()).unwrap();
    let graph = single_package_graph(package, dir.as_str());
    let tc = toolchain_with_cc();
    let stamps = || {
        let req = plan_request(&graph, &tc, dir.join("build").as_str());
        plan(&req).unwrap().flag_stamps
    };
    let before = stamps();
    std::fs::create_dir(dir.join("deep")).unwrap();
    for file in ["a.h", "deep/b.h"] {
        std::fs::write(dir.join(file), "").unwrap();
    }
    assert_eq!(stamps(), before);
    // Another directory now, though the search has it already: which mention
    // counts can depend on how the compiler gets each of them.
    std::fs::remove_file(dir.join("again")).unwrap();
    std::os::unix::fs::symlink("deep", dir.join("again")).unwrap();
    assert_ne!(stamps(), before);
}

/// Such a directory has no path of its own here, by which the walk could tell
/// that it has been there.
#[test]
#[cfg(target_os = "linux")]
fn a_link_to_a_name_that_is_not_utf8_is_not_followed() {
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::symlink;

    let tmp = assert_fs::TempDir::new().unwrap();
    let dir = Utf8PathBuf::from_path_buf(tmp.path().to_owned()).unwrap();
    let odd = tmp.path().join(std::ffi::OsStr::from_bytes(b"\xff"));
    std::fs::create_dir(&odd).unwrap();
    symlink(".", odd.join("again")).unwrap();
    std::fs::write(odd.join("value.h"), "").unwrap();
    let mut app = target("app", TargetKind::Executable, &["src/main.c"], &[]);
    app.include_dirs = vec!["first".into(), "last".into()];
    for include in &app.include_dirs {
        std::fs::create_dir(dir.join(include)).unwrap();
    }
    let package = Package::new(pkg_name("app"), version(), vec![app], Vec::new()).unwrap();
    let graph = single_package_graph(package, dir.as_str());
    let tc = toolchain_with_cc();
    let stamps = || {
        let req = plan_request(&graph, &tc, dir.join("build").as_str());
        plan(&req).unwrap().flag_stamps
    };
    std::fs::write(dir.join("last/value.h"), "").unwrap();
    let before = stamps();
    for include in ["first", "last"] {
        symlink(&odd, dir.join(include).join("vendor")).unwrap();
    }
    assert_eq!(stamps(), before);
    std::fs::write(dir.join("first/value.h"), "").unwrap();
    assert_ne!(stamps(), before);
}

#[test]
fn a_relative_directory_of_pkg_config_starts_where_the_compiler_runs() {
    let tmp = assert_fs::TempDir::new().unwrap();
    let dir = Utf8PathBuf::from_path_buf(tmp.path().to_owned()).unwrap();
    std::fs::create_dir(dir.join("first")).unwrap();
    std::fs::create_dir(dir.join("last")).unwrap();
    std::fs::write(dir.join("last/value.h"), "").unwrap();
    let targets = vec![
        target("system", TargetKind::Library, &["src/system.c"], &[]),
        target("app", TargetKind::Executable, &["src/main.c"], &["system"]),
    ];
    let package = Package::new(pkg_name("app"), version(), targets, Vec::new()).unwrap();
    let graph = single_package_graph(package, dir.as_str());
    let provided = crate::SystemTargetInterface {
        system_include_dirs: vec!["../../first".into(), dir.join("last")],
        ..Default::default()
    };
    let output = BuildScriptOutput {
        external: true,
        provided,
        ..Default::default()
    };
    let outputs = HashMap::from([((0, "system".to_owned()), output)]);
    let tc = toolchain_with_cc();
    let mut req = plan_request(&graph, &tc, dir.join("build").as_str());
    req.build_script_outputs = &outputs;
    // The first plan of a build comes before the profile directory.
    let before = plan(&req).unwrap().flag_stamps;
    std::fs::create_dir_all(dir.join("build/dev")).unwrap();
    assert_eq!(plan(&req).unwrap().flag_stamps, before);
    std::fs::write(dir.join("first/value.h"), "").unwrap();
    assert_ne!(plan(&req).unwrap().flag_stamps, before);
}

#[cfg(unix)]
#[test]
fn a_new_link_to_a_directory_of_the_search_counts() {
    let tmp = assert_fs::TempDir::new().unwrap();
    let dir = Utf8PathBuf::from_path_buf(tmp.path().to_owned()).unwrap();
    for file in [
        "first/pkg/value.h",
        "mid/k.h",
        "last/pkg/value.h",
        "src/main.c",
    ] {
        let file = dir.join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "").unwrap();
    }
    std::os::unix::fs::symlink("pkg", dir.join("last/twin")).unwrap();
    for (include_dirs, link) in [
        // `"pkg/value.h"` in `main.c` finds the one here now.
        (&["first", "last"][..], "src/pkg"),
        (&["first", "last", "src"], "src/pkg"),
        // As `<twin/value.h>` does.
        (&["first", "last"], "first/twin"),
        // From here `#include_next` goes on in `last`.
        (&["mid", "last"], "mid/pkg"),
        (&["first", "mid", "last"], "mid/pkg"),
        // A header in `mid` finds `"pkg/value.h"` here.
        (&["first", "last", "mid"], "mid/pkg"),
    ] {
        let mut app = target("app", TargetKind::Executable, &["src/main.c"], &[]);
        app.include_dirs = include_dirs.iter().map(Into::into).collect();
        let package = Package::new(pkg_name("app"), version(), vec![app], Vec::new()).unwrap();
        let graph = single_package_graph(package, dir.as_str());
        let tc = toolchain_with_cc();
        let stamps = || {
            let req = plan_request(&graph, &tc, dir.join("build").as_str());
            plan(&req).unwrap().flag_stamps
        };
        let before = stamps();
        let [one, other] = ["../first/pkg", "../last/pkg"].map(|to| {
            std::os::unix::fs::symlink(to, dir.join(link)).unwrap();
            let stamps = stamps();
            std::fs::remove_file(dir.join(link)).unwrap();
            stamps
        });
        assert!(one != before && other != before, "{link}");
        assert_ne!(one, other, "{link}");
        assert_eq!(stamps(), before);
    }
}

/// Both files have one time, and at first one size, so only the stamp can
/// tell them apart.  Plans of both contexts go into one Ninja file.
#[cfg(unix)]
#[test]
fn a_stamp_says_where_a_link_leads() {
    let tmp = assert_fs::TempDir::new().unwrap();
    let dir = Utf8PathBuf::from_path_buf(tmp.path().to_owned()).unwrap();
    let write = |file: &str, text: &str| {
        let file = dir.join(file);
        std::fs::write(&file, text).unwrap();
        let file = std::fs::File::options().write(true).open(file).unwrap();
        file.set_modified(std::time::UNIX_EPOCH).unwrap();
    };
    write("one.txt", "");
    write("two.txt", "");
    let app = target("app", TargetKind::Executable, &["src/main.c"], &[]);
    let package = Package::new(pkg_name("app"), version(), vec![app], Vec::new()).unwrap();
    let graph = single_package_graph(package, "/abs/app");
    let tc = toolchain_with_cc();
    let flags = |file: &str| {
        let flags = ResolvedProfileFlags {
            cflags: vec![format!("@{dir}/{file}")],
            ..Default::default()
        };
        HashMap::from([(0, flags)])
    };
    let (target_flags, build_flags) = (flags("one.txt"), flags("link.txt"));
    let stamps = |file: &str| {
        let link = dir.join("link.txt");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(file, link).unwrap();
        let mut req = plan_request(&graph, &tc, dir.join("build").as_str());
        req.build_flags = &target_flags;
        let mut plans = plan(&req).unwrap();
        req.build_context = true;
        req.build_flags = &build_flags;
        plans.append(plan(&req).unwrap());
        plans.flag_stamps
    };
    let (one, two) = (stamps("one.txt"), stamps("two.txt"));
    assert_eq!(one.len(), 2, "a stamp of each context");
    assert!(one.keys().eq(two.keys()));
    assert_ne!(one, two);
    write("two.txt", "longer");
    assert_ne!(stamps("two.txt"), two);
}

/// Ninja sees by itself that it built a file again.  Would the stamp say
/// so too, the build after that one would link once more, and so would each
/// change between selections with and without the target.  A file of the
/// user can be beside the packages, where the tools run.
#[test]
fn a_stamp_does_not_describe_what_cabin_builds() {
    let tmp = assert_fs::TempDir::new().unwrap();
    let dir = Utf8PathBuf::from_path_buf(tmp.path().to_owned()).unwrap();
    let parts = target("parts", TargetKind::Library, &["src/parts.c"], &[]);
    let app = target("app", TargetKind::Executable, &["src/main.c"], &[]);
    let package = Package::new(pkg_name("app"), version(), vec![parts, app], Vec::new()).unwrap();
    let graph = single_package_graph(package, "/abs/app");
    let tc = toolchain_with_cc();
    let built = [
        "packages/app/libparts.a",
        "build-machine/packages/app/libparts.a",
    ];
    let others = [
        "layout.ld",
        "packages/app/.build-script/result/script.ld",
        "build-machine/packages/app/.build-script/result/script.ld",
    ];
    let flags = HashMap::from([(
        0,
        ResolvedProfileFlags {
            ldflags: built.into_iter().chain(others).map(Into::into).collect(),
            ..Default::default()
        },
    )]);
    let stamps = |selected: &[&str]| {
        let mut req = plan_request(&graph, &tc, dir.as_str());
        req.build_flags = &flags;
        let selected = selected.iter().copied();
        req.selected = Some(selected.map(ManifestTargetSelector::parse).collect());
        plan(&req).unwrap().flag_stamps
    };
    let write = |file: &str, text: &str| {
        let file = dir.join("dev").join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    let missing = stamps(&["app"]);
    assert_eq!(missing.len(), built.len() + others.len());
    for file in built {
        write(file, "");
    }
    let there = stamps(&["app"]);
    assert_ne!(there, missing);
    for file in built {
        write(file, "again");
        assert_eq!(stamps(&["app"]), there, "{file}");
        assert_eq!(stamps(&["app", "parts"]), there, "{file}");
    }
    for file in others {
        write(file, "");
        let there = stamps(&["app"]);
        write(file, "again");
        assert_ne!(stamps(&["app"]), there, "{file}");
    }
}

/// An archive that `ldflags` names gives the same command as one that is an
/// input.  Only the stamp then tells Ninja that the last link was that of the
/// other manifest and found another script.
#[test]
fn the_stamp_of_a_linker_search_belongs_to_the_link() {
    let tmp = assert_fs::TempDir::new().unwrap();
    let dir = Utf8PathBuf::from_path_buf(tmp.path().to_owned()).unwrap();
    let tc = toolchain_with_cc();
    let search = ["-L../first", "-L../second", "-Wl,-T,/layout.ld"].map(String::from);
    let planned = |deps: &[&str], ldflags: Vec<String>| {
        let parts = target("parts", TargetKind::Library, &["src/parts.c"], &[]);
        let app = target("app", TargetKind::Executable, &["src/main.c"], deps);
        let targets = vec![parts, app];
        let package = Package::new(pkg_name("app"), version(), targets, Vec::new()).unwrap();
        let graph = single_package_graph(package, "/abs/app");
        let flags = ResolvedProfileFlags {
            ldflags,
            ..Default::default()
        };
        let flags = HashMap::from([(0, flags)]);
        let mut req = plan_request(&graph, &tc, dir.as_str());
        req.build_flags = &flags;
        plan(&req).unwrap()
    };
    let add = |file: &str| {
        let file = dir.join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "").unwrap();
    };
    let finds = |plan: &BuildGraph, file: &str| {
        let mut files = link_of(plan, "app").flag_files.iter();
        files.any(|found| found.ends_with(file))
    };

    add("second/layout.ld");
    let input = planned(&["parts"], search.to_vec());
    assert!(finds(&input, "second/layout.ld"));
    add("first/layout.ld");
    let archive = link_of(&input, "app").inputs.last().unwrap().to_string();
    let flag = planned(&[], [vec![archive], search.to_vec()].concat());
    assert!(finds(&flag, "first/layout.ld"));

    let words = |plan| {
        let link = link_of(plan, "app");
        let inputs = link.inputs.iter().map(ToString::to_string);
        inputs.chain(link.arguments.clone()).collect::<Vec<_>>()
    };
    assert_eq!(words(&input), words(&flag));
    let mut before = input.flag_stamps.iter();
    assert!(before.any(|(stamp, text)| flag.flag_stamps.get(stamp).is_some_and(|now| now != text)));

    // What a build script adds leaves the stamp of the plan before it alone.
    let more = planned(&["parts"], [&["-L../more".into()][..], &search].concat());
    let stamp_of = |plan: &BuildGraph| {
        let stamp = link_of(plan, "app").flag_files.last().unwrap().clone();
        assert!(plan.flag_stamps.contains_key(&stamp), "{stamp}");
        stamp
    };
    assert_eq!(link_of(&more, "app").output, link_of(&input, "app").output);
    assert_ne!(stamp_of(&more), stamp_of(&input));
}

/// The linker of the first build finds the script through a directory that
/// this build makes.  The next plan has to miss a script that is gone.
#[test]
fn a_linker_search_goes_through_a_directory_that_is_not_there_yet() {
    let tmp = assert_fs::TempDir::new().unwrap();
    let dir = Utf8PathBuf::from_path_buf(tmp.path().to_owned()).unwrap();
    let app = target("app", TargetKind::Executable, &["src/main.c"], &[]);
    let package = Package::new(pkg_name("app"), version(), vec![app], Vec::new()).unwrap();
    let graph = single_package_graph(package, "/abs/app");
    let flags = ResolvedProfileFlags {
        ldflags: vec!["-L..".into(), "-Wl,-T,../layout.ld".into()],
        ..Default::default()
    };
    let flags = HashMap::from([(0, flags)]);
    let tc = toolchain_with_cc();
    let planned = || {
        let mut req = plan_request(&graph, &tc, dir.join("build").as_str());
        req.build_flags = &flags;
        plan(&req).unwrap()
    };
    std::fs::write(dir.join("layout.ld"), "").unwrap();
    let first = planned();
    std::fs::create_dir_all(dir.join("build/dev")).unwrap();
    assert_eq!(planned().flag_stamps, first.flag_stamps);
    std::fs::remove_file(dir.join("layout.ld")).unwrap();
    let gone = planned();
    let waits = &link_of(&gone, "app").flag_files;
    assert!(
        waits
            .iter()
            .any(|stamp| gone.flag_stamps[stamp] != first.flag_stamps[stamp])
    );
}

/// Ninja reads no path that is not UTF-8, so only the stamp can tell that
/// such a file changed.
#[test]
#[cfg(target_os = "linux")]
fn a_stamp_describes_a_file_that_ninja_cannot_name() {
    use std::os::unix::ffi::OsStrExt as _;

    let tmp = assert_fs::TempDir::new().unwrap();
    let dir = Utf8PathBuf::from_path_buf(tmp.path().to_owned()).unwrap();
    let packages = dir.join("dev/packages/app").into_std_path_buf();
    let odd = packages.join(std::ffi::OsStr::from_bytes(b"\xff"));
    std::fs::create_dir_all(odd.join("sub")).unwrap();
    std::os::unix::fs::symlink(odd.join("sub"), dir.join("link")).unwrap();
    let app = target("app", TargetKind::Executable, &["src/main.c"], &[]);
    let package = Package::new(pkg_name("app"), version(), vec![app], Vec::new()).unwrap();
    let graph = single_package_graph(package, "/abs/app");
    let tc = toolchain_with_cc();
    let flags = ResolvedProfileFlags {
        cflags: vec!["@../link/../options.txt".into()],
        ..Default::default()
    };
    let flags = HashMap::from([(0, flags)]);
    let mut req = plan_request(&graph, &tc, dir.as_str());
    req.build_flags = &flags;
    let stamps = |text: &str| {
        std::fs::write(odd.join("options.txt"), text).unwrap();
        plan(&req).unwrap().flag_stamps
    };
    assert_ne!(stamps("-DA"), stamps("-DLONGER"));
}

/// The proof that a finished plan is still that of its request
/// (`plan::lemma_finished`) assumes this of the loop in `plan_for`.
#[test]
fn a_scan_depends_on_the_files_of_its_compile() {
    use cabin_core::{Checksum, CxxStandard, StandardDeclaration};
    use cabin_driver::{ModuleFormat, ModuleSupport, std_module::StdModule};

    let tmp = assert_fs::TempDir::new().unwrap();
    let dir = Utf8PathBuf::from_path_buf(tmp.path().to_owned()).unwrap();
    std::fs::write(dir.join("all.txt"), "").unwrap();
    let mut app = target("app", TargetKind::Executable, &["main.cc"], &[]);
    app.language.cxx_standard = Some(StandardDeclaration::Declared(CxxStandard::Cxx23));
    app.language.import_std = true;
    app.include_dirs = vec!["include".into()];
    let package = Package::new(pkg_name("app"), version(), vec![app], Vec::new()).unwrap();
    let graph = single_package_graph(package, "/abs/app");
    let tc = toolchain_with_cc();
    let flags = HashMap::from([(
        0,
        ResolvedProfileFlags {
            extra_compile_args: vec![format!("@{dir}/all.txt")],
            ..Default::default()
        },
    )]);
    let mut req = plan_request(&graph, &tc, dir.join("build").as_str());
    req.build_flags = &flags;
    req.modules = Ok(ModuleSupport {
        format: ModuleFormat::Clang,
        scanner: Some("/llvm/bin/clang-scan-deps".into()),
        scan_compiler: None,
    });
    req.probes.std_runtime = |_, _, _| true;
    req.probes.std_module = |_, _, _| {
        Ok(StdModule {
            identity: Checksum::of_bytes(b"toolchain"),
            source: "/llvm/std.cppm".into(),
            compat_source: "/llvm/std.compat.cppm".into(),
            system_include_dirs: Vec::new(),
        })
    };
    let plan = plan(&req).unwrap();
    let (scans, compiles): (Vec<_>, Vec<_>) = compile_actions(&plan)
        .into_iter()
        .partition(|c| matches!(c.mode, CompileMode::Scan { .. }));
    assert_eq!((scans.len(), compiles.len()), (3, 3));
    // Equal paths can be spelled differently, which the proof does not allow.
    let files = |c: &CompileAction| -> Vec<String> {
        c.flag_files.iter().map(ToString::to_string).collect()
    };
    for scan in scans {
        let compile = compiles.iter().find(|c| c.source == scan.source).unwrap();
        assert_eq!(files(scan), files(compile));
        assert_eq!(files(scan)[0], format!("{dir}/all.txt"));
        let mut stamps = scan.flag_files[1..].iter();
        assert!(stamps.all(|stamp| plan.flag_stamps.contains_key(stamp)));
        // The source of the standard module has no include directories.
        let searches = if scan.source == "/abs/app/main.cc" {
            2
        } else {
            0
        };
        assert_eq!(scan.flag_files.len(), 2 + searches);
    }
}
