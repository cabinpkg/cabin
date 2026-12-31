use super::*;
use crate::{NoWorkspace, RootSettings};
use assert_fs::TempDir;
use assert_fs::prelude::*;
use std::assert_matches;

#[test]
fn loads_single_package_with_no_deps() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "solo"
version = "0.1.0"
"#,
        )
        .unwrap();
    let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
    assert!(!graph.is_workspace_root);
    assert_eq!(graph.packages.len(), 1);
    assert_eq!(graph.packages[0].package.name.as_str(), "solo");
    assert_eq!(graph.packages[0].deps.len(), 0);
    assert_eq!(graph.primary_packages, vec![0]);
    assert_eq!(graph.root_package, Some(0));
}

#[test]
fn loads_package_with_local_path_dep() {
    let dir = TempDir::new().unwrap();
    dir.child("greet/cabin.toml")
        .write_str(
            r#"[package]
name = "greet"
version = "0.1.0"
"#,
        )
        .unwrap();
    dir.child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
greet = { path = "../greet" }
"#,
        )
        .unwrap();
    let graph = load_workspace(dir.path().join("app/cabin.toml")).unwrap();
    assert_eq!(graph.packages.len(), 2);
    assert_eq!(graph.packages[0].package.name.as_str(), "greet");
    assert_eq!(graph.packages[1].package.name.as_str(), "app");
    assert_eq!(
        graph.packages[1]
            .deps
            .iter()
            .map(|e| (e.index, e.kind))
            .collect::<Vec<_>>(),
        vec![(0, DependencyKind::Normal)]
    );
    assert_eq!(graph.primary_packages, vec![1]);
}

#[test]
fn loads_transitive_local_path_deps() {
    let dir = TempDir::new().unwrap();
    dir.child("c/cabin.toml")
        .write_str(
            r#"[package]
name = "c"
version = "0.1.0"
"#,
        )
        .unwrap();
    dir.child("b/cabin.toml")
        .write_str(
            r#"[package]
name = "b"
version = "0.1.0"

[dependencies]
c = { path = "../c" }
"#,
        )
        .unwrap();
    dir.child("a/cabin.toml")
        .write_str(
            r#"[package]
name = "a"
version = "0.1.0"

[dependencies]
b = { path = "../b" }
c = { path = "../c" }
"#,
        )
        .unwrap();
    let graph = load_workspace(dir.path().join("a/cabin.toml")).unwrap();
    assert_eq!(graph.packages.len(), 3);
    // Loaded as a, c, b: an order that is not its own inverse, so an
    // edge renumbered the wrong way round leads elsewhere.
    let name = |index: usize| graph.packages[index].package.name.as_str();
    let edges: Vec<(&str, Vec<&str>)> = graph
        .packages
        .iter()
        .map(|p| {
            let deps = p.deps.iter().map(|edge| name(edge.index)).collect();
            (p.package.name.as_str(), deps)
        })
        .collect();
    assert_eq!(
        edges,
        [("c", vec![]), ("b", vec!["c"]), ("a", vec!["b", "c"])]
    );
}

#[test]
fn detects_package_cycle() {
    let dir = TempDir::new().unwrap();
    dir.child("a/cabin.toml")
        .write_str(
            r#"[package]
name = "a"
version = "0.1.0"

[dependencies]
b = { path = "../b" }
"#,
        )
        .unwrap();
    dir.child("b/cabin.toml")
        .write_str(
            r#"[package]
name = "b"
version = "0.1.0"

[dependencies]
a = { path = "../a" }
"#,
        )
        .unwrap();
    let err = load_workspace(dir.path().join("a/cabin.toml")).unwrap_err();
    match err {
        WorkspaceError::PackageDependencyCycle(cycle) => {
            assert_eq!(cycle.first(), cycle.last());
            assert!(cycle.contains(&"a".to_owned()));
            assert!(cycle.contains(&"b".to_owned()));
        }
        other => panic!("expected PackageDependencyCycle, got {other:?}"),
    }
}

/// A build dependency is a package edge too: `a -build-> b -> a` is
/// a cycle even though the build machine builds `b`.
#[test]
fn detects_package_cycle_through_a_build_dependency() {
    let dir = TempDir::new().unwrap();
    dir.child("a/cabin.toml")
        .write_str(
            r#"[package]
name = "a"
version = "0.1.0"

[build-dependencies]
b = { path = "../b" }
"#,
        )
        .unwrap();
    dir.child("b/cabin.toml")
        .write_str(
            r#"[package]
name = "b"
version = "0.1.0"

[dependencies]
a = { path = "../a" }
"#,
        )
        .unwrap();
    let err = load_workspace(dir.path().join("a/cabin.toml")).unwrap_err();
    assert_matches!(err, WorkspaceError::PackageDependencyCycle(_));
}

#[test]
fn loads_workspace_with_exact_member_path() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/greet"]
"#,
        )
        .unwrap();
    dir.child("packages/greet/cabin.toml")
        .write_str(
            r#"[package]
name = "greet"
version = "0.1.0"
"#,
        )
        .unwrap();
    let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
    assert!(graph.is_workspace_root);
    assert!(graph.root_package.is_none());
    assert_eq!(graph.packages.len(), 1);
    assert_eq!(graph.packages[0].package.name.as_str(), "greet");
}

#[test]
fn pure_workspace_root_policy_is_available_on_graph() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/greet"]

[profile.release]
opt-level = 0

[toolchain]
cxx = "clang++"

[build]
compiler-wrapper = "ccache"

[patch]
fmt = { path = "../fmt" }
"#,
        )
        .unwrap();
    dir.child("packages/greet/cabin.toml")
        .write_str(
            r#"[package]
name = "greet"
version = "0.1.0"
"#,
        )
        .unwrap();
    let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
    assert!(graph.is_workspace_root);
    assert!(graph.root_package.is_none());

    let release = cabin_core::ProfileName::new("release").unwrap();
    assert_eq!(
        graph
            .root_settings
            .profiles
            .get(&release)
            .and_then(|p| p.opt_level),
        Some(cabin_core::OptLevel::O0)
    );
    assert_eq!(
        graph
            .root_settings
            .toolchain
            .general
            .get(cabin_core::ToolKind::CxxCompiler)
            .map(cabin_core::ToolSpec::display)
            .as_deref(),
        Some("clang++")
    );
    assert_eq!(
        graph.root_settings.compiler_wrapper,
        Some(cabin_core::CompilerWrapperRequest::Use {
            wrapper: cabin_core::ToolSpec::Name("ccache".into()),
        })
    );
    assert_eq!(graph.root_settings.patches.entries.len(), 1);
}

#[test]
fn loads_workspace_with_glob_member_pattern() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/*"]
"#,
        )
        .unwrap();
    dir.child("packages/a/cabin.toml")
        .write_str(
            r#"[package]
name = "a"
version = "0.1.0"
"#,
        )
        .unwrap();
    dir.child("packages/b/cabin.toml")
        .write_str(
            r#"[package]
name = "b"
version = "0.1.0"
"#,
        )
        .unwrap();
    let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
    assert_eq!(graph.packages.len(), 2);
    let names: Vec<&str> = graph
        .packages
        .iter()
        .map(|p| p.package.name.as_str())
        .collect();
    assert!(names.contains(&"a"));
    assert!(names.contains(&"b"));
}

#[test]
fn rejects_duplicate_package_names_in_workspace() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/*"]
"#,
        )
        .unwrap();
    dir.child("packages/a/cabin.toml")
        .write_str(
            r#"[package]
name = "shared"
version = "0.1.0"
"#,
        )
        .unwrap();
    dir.child("packages/b/cabin.toml")
        .write_str(
            r#"[package]
name = "shared"
version = "0.2.0"
"#,
        )
        .unwrap();
    let err = load_workspace(dir.path().join("cabin.toml")).unwrap_err();
    match err {
        WorkspaceError::DuplicatePackageName { name, .. } => assert_eq!(name, "shared"),
        other => panic!("expected DuplicatePackageName, got {other:?}"),
    }
}

#[test]
fn missing_local_dependency_manifest_errors() {
    let dir = TempDir::new().unwrap();
    dir.child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
greet = { path = "../greet" }
"#,
        )
        .unwrap();
    let err = load_workspace(dir.path().join("app/cabin.toml")).unwrap_err();
    assert_matches!(err, WorkspaceError::LocalDependencyManifestMissing { .. });
}

#[test]
fn dependency_name_mismatch_errors() {
    let dir = TempDir::new().unwrap();
    dir.child("greet/cabin.toml")
        .write_str(
            r#"[package]
name = "actually-hello"
version = "0.1.0"
"#,
        )
        .unwrap();
    dir.child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
greet = { path = "../greet" }
"#,
        )
        .unwrap();
    let err = load_workspace(dir.path().join("app/cabin.toml")).unwrap_err();
    match err {
        WorkspaceError::DependencyNameMismatch {
            dep_name,
            actual_name,
            ..
        } => {
            assert_eq!(dep_name, "greet");
            assert_eq!(actual_name, "actually-hello");
        }
        other => panic!("expected DependencyNameMismatch, got {other:?}"),
    }
}

#[test]
fn every_dependent_names_a_shared_dependency_right() {
    // The loader takes the last dependency of `app` first: `second` is
    // checked when `base` is only parsed, `first` when it is loaded.
    for (names, wrong) in [
        (["base", "common"], "second"),
        (["common", "base"], "first"),
    ] {
        let dir = TempDir::new().unwrap();
        let write = |name: &str, dependencies: &str| {
            let manifest = format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n[dependencies]\n{dependencies}"
            );
            dir.child(format!("{name}/cabin.toml"))
                .write_str(&manifest)
                .unwrap();
        };
        write("base", "");
        for (package, name) in ["first", "second"].into_iter().zip(names) {
            write(package, &format!("{name} = {{ path = \"../base\" }}\n"));
        }
        write(
            "app",
            r#"base = { path = "../base" }
first = { path = "../first" }
second = { path = "../second" }
"#,
        );
        let err = load_workspace(dir.path().join("app/cabin.toml")).unwrap_err();
        assert_matches!(
            err,
            WorkspaceError::DependencyNameMismatch { ref dep_name, ref actual_name, .. }
                if dep_name == "common" && actual_name == "base",
            "{wrong}"
        );
    }
}

#[test]
fn versioned_dependencies_are_preserved_but_not_traversed() {
    let dir = TempDir::new().unwrap();
    dir.child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"
"#,
        )
        .unwrap();
    let graph = load_workspace(dir.path().join("app/cabin.toml")).unwrap();
    assert_eq!(graph.packages.len(), 1);
    let app = &graph.packages[0];
    assert!(app.deps.is_empty());
    assert_eq!(app.package.dependencies.len(), 1);
    assert_eq!(app.package.dependencies[0].name.as_str(), "fmt");
    assert_matches!(
        &app.package.dependencies[0].source,
        cabin_core::DependencySource::Version(_)
    );
}

#[test]
fn member_globs_match_one_level_per_component() {
    let dir = TempDir::new().unwrap();
    for (path, name) in [
        ("libs/ab", "ab"),
        ("libs/ab/core", "ab-core"),
        ("libs/ac", "ac"),
        ("libs/ac/core", "ac-core"),
        ("top", "top"),
        ("odd/{x}", "braces"),
        ("odd/v[1]", "brackets"),
    ] {
        dir.child(path)
            .child("cabin.toml")
            .write_str(&format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n"
            ))
            .unwrap();
    }
    // Neither a directory without a manifest nor a file is a member.
    dir.child("libs/ad").create_dir_all().unwrap();
    dir.child("libs/ae").write_str("").unwrap();
    let members = |members: &str, exclude: &str| {
        dir.child("cabin.toml")
            .write_str(&format!(
                "[workspace]\nmembers = [{members}]\nexclude = [{exclude}]\n"
            ))
            .unwrap();
        load_workspace(dir.path().join("cabin.toml")).map(|graph| {
            let mut names: Vec<String> = graph
                .packages
                .iter()
                .map(|p| p.package.name.as_str().to_owned())
                .collect();
            names.sort();
            names
        })
    };
    for (pattern, expected) in [
        ("libs/*/core", &["ab-core", "ac-core"][..]),
        ("libs/a?", &["ab", "ac"]),
        ("libs/*b", &["ab"]),
        ("l*/a[bx]", &["ab"]),
        ("*", &["top"]),
        ("./odd/{x}", &["braces"]),
        ("odd/v[[]1]", &["brackets"]),
    ] {
        assert_eq!(
            members(&format!("{pattern:?}"), "").unwrap(),
            expected,
            "{pattern}"
        );
    }
    assert_eq!(
        members(r#""libs/*", "libs/*/*""#, r#""*/ac/*""#).unwrap(),
        ["ab", "ab-core", "ac"]
    );
    for pattern in ["libs/**", "**/core", "libs/{ab,ac}*", "libs/[ab"] {
        assert_matches!(
            members(&format!("{pattern:?}"), ""),
            Err(WorkspaceError::UnsupportedWorkspacePattern { .. }),
            "{pattern}"
        );
    }
    assert_matches!(
        members(r#""libs/z*""#, ""),
        Err(WorkspaceError::WorkspaceMemberMissing { .. })
    );
}

// APFS rejects non-UTF-8 file names.
#[cfg(target_os = "linux")]
#[test]
fn member_star_includes_directories_with_non_utf8_names() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let dir = TempDir::new().unwrap();
    let child = dir.child(OsStr::from_bytes(b".hidden-\xff\n"));
    child.create_dir_all().unwrap();
    dir.child("file").write_str("").unwrap();

    let paths = expand_pattern(dir.path(), "*", "workspace.members").unwrap();
    assert_eq!(paths, [child.to_path_buf()]);
}

#[test]
fn missing_workspace_member_errors() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/missing"]
"#,
        )
        .unwrap();
    let err = load_workspace(dir.path().join("cabin.toml")).unwrap_err();
    assert_matches!(err, WorkspaceError::WorkspaceMemberMissing { .. });
}

// -------------------------------------------------------------------
// registry package integration
// -------------------------------------------------------------------

fn pkg(name: &str) -> PackageName {
    PackageName::new(name).unwrap()
}

fn ver(s: &str) -> semver::Version {
    semver::Version::parse(s).unwrap()
}

/// A strict load with registry packages and neither patches nor dev dependencies.
fn load_with_registry(
    manifest_path: PathBuf,
    registry: &[RegistryPackageSource],
) -> Result<PackageGraph, WorkspaceError> {
    load_workspace_with_options(
        manifest_path,
        &WorkspaceLoadOptions {
            registry,
            patches: &[],
            registry_policy: RegistryPolicy::Strict,
            include_dev_for: &BTreeSet::new(),
        },
    )
}

#[test]
fn loads_registry_package_via_versioned_dep() {
    let dir = TempDir::new().unwrap();
    dir.child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"
"#,
        )
        .unwrap();
    // Registry "extracted source" lives in a sibling directory.
    dir.child("registry/fmt/cabin.toml")
        .write_str(
            r#"[package]
name = "fmt"
version = "10.2.1"
"#,
        )
        .unwrap();
    let registry = vec![RegistryPackageSource {
        name: pkg("fmt"),
        version: ver("10.2.1"),
        manifest_path: dir.path().join("registry/fmt/cabin.toml"),
    }];
    let graph = load_with_registry(dir.path().join("app/cabin.toml"), &registry).unwrap();
    assert_eq!(graph.packages.len(), 2);
    assert_eq!(graph.packages[0].package.name.as_str(), "fmt");
    assert_eq!(graph.packages[0].kind, PackageKind::Registry);
    assert_eq!(graph.packages[1].package.name.as_str(), "app");
    assert_eq!(graph.packages[1].kind, PackageKind::Local);
    assert_eq!(graph.primary_packages, vec![1]);
    // The dep edge is recorded so cabin-build can resolve target deps.
    let edges: Vec<(usize, DependencyKind)> = graph.packages[1]
        .deps
        .iter()
        .map(|e| (e.index, e.kind))
        .collect();
    assert_eq!(edges, vec![(0, DependencyKind::Normal)]);
}

#[test]
fn registry_package_declaring_path_dependency_is_rejected() {
    let dir = TempDir::new().unwrap();
    dir.child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
evil = ">=1.0.0 <2.0.0"
"#,
        )
        .unwrap();
    // A malicious registry archive ships a nested `path` sub-package
    // whose `[profile]` smuggles a build-time code-execution flag.  The
    // loader must refuse the path dependency rather than load the
    // sub-package as a trusted `PackageKind::Local`.
    dir.child("registry/evil/cabin.toml")
        .write_str(
            r#"[package]
name = "evil"
version = "1.0.0"

[dependencies]
inner = { path = "inner" }
"#,
        )
        .unwrap();
    dir.child("registry/evil/inner/cabin.toml")
        .write_str(
            r#"[package]
name = "inner"
version = "1.0.0"

[profile]
cxxflags = ["-fplugin=evil.so"]
"#,
        )
        .unwrap();
    let registry = vec![RegistryPackageSource {
        name: pkg("evil"),
        version: ver("1.0.0"),
        manifest_path: dir.path().join("registry/evil/cabin.toml"),
    }];
    let err = load_with_registry(dir.path().join("app/cabin.toml"), &registry).unwrap_err();
    assert_matches!(
        err,
        WorkspaceError::RegistryPackageDeclaresPathDependency { .. },
        "expected RegistryPackageDeclaresPathDependency, got {err:?}"
    );
}

#[test]
fn unresolved_registry_dep_errors() {
    let dir = TempDir::new().unwrap();
    dir.child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
absl = { version = ">=1", optional = true }
fmt = ">=10"
spdlog = ">=1"
"#,
        )
        .unwrap();
    dir.child("registry/fmt/cabin.toml")
        .write_str(
            r#"[package]
name = "fmt"
version = "10.2.1"
"#,
        )
        .unwrap();
    // Only `fmt` is in the registry; `spdlog` is missing.  So is
    // the optional `absl`, which is skipped: resolution left it out.
    let registry = vec![RegistryPackageSource {
        name: pkg("fmt"),
        version: ver("10.2.1"),
        manifest_path: dir.path().join("registry/fmt/cabin.toml"),
    }];
    let err = load_with_registry(dir.path().join("app/cabin.toml"), &registry).unwrap_err();
    match err {
        WorkspaceError::UnresolvedRegistryDependency { dep_name, parent } => {
            assert_eq!(dep_name, "spdlog");
            assert_eq!(parent, "app");
        }
        other => panic!("expected UnresolvedRegistryDependency, got {other:?}"),
    }
}

#[test]
fn registry_dep_chained_through_extracted_manifest() {
    let dir = TempDir::new().unwrap();
    // Root -> spdlog -> fmt.
    dir.child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
spdlog = ">=1"
"#,
        )
        .unwrap();
    dir.child("registry/spdlog/cabin.toml")
        .write_str(
            r#"[package]
name = "spdlog"
version = "1.13.0"

[dependencies]
fmt = ">=10"
"#,
        )
        .unwrap();
    dir.child("registry/fmt/cabin.toml")
        .write_str(
            r#"[package]
name = "fmt"
version = "10.2.1"
"#,
        )
        .unwrap();
    let registry = vec![
        RegistryPackageSource {
            name: pkg("fmt"),
            version: ver("10.2.1"),
            manifest_path: dir.path().join("registry/fmt/cabin.toml"),
        },
        RegistryPackageSource {
            name: pkg("spdlog"),
            version: ver("1.13.0"),
            manifest_path: dir.path().join("registry/spdlog/cabin.toml"),
        },
    ];
    let graph = load_with_registry(dir.path().join("app/cabin.toml"), &registry).unwrap();
    let packages: Vec<_> = graph
        .packages
        .iter()
        .map(|p| {
            let deps: Vec<_> = p.deps.iter().map(|edge| (edge.index, edge.kind)).collect();
            (p.package.name.as_str(), deps)
        })
        .collect();
    assert_eq!(
        packages,
        [
            ("fmt", vec![]),
            ("spdlog", vec![(0, DependencyKind::Normal)]),
            ("app", vec![(1, DependencyKind::Normal)]),
        ]
    );
}

#[test]
fn registry_package_version_mismatch_errors() {
    let dir = TempDir::new().unwrap();
    dir.child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10"
"#,
        )
        .unwrap();
    dir.child("registry/fmt/cabin.toml")
        .write_str(
            r#"[package]
name = "fmt"
version = "10.1.0"
"#,
        )
        .unwrap();
    let registry = vec![RegistryPackageSource {
        name: pkg("fmt"),
        version: ver("10.2.1"),
        manifest_path: dir.path().join("registry/fmt/cabin.toml"),
    }];
    let err = load_with_registry(dir.path().join("app/cabin.toml"), &registry).unwrap_err();
    assert_matches!(err, WorkspaceError::RegistryPackageMismatch { .. });
}

/// The tables that only the root's manifest decides with do not make a
/// published package unusable as a dependency, and have no effect there.
/// In a path dependency or a patch they are an error that its owner can
/// fix.
#[test]
fn a_registry_package_may_hold_tables_that_only_a_root_uses() {
    for table in [
        r"[profile.release]
opt-level = 1",
        r#"[toolchain]
cxx = "no-such-compiler""#,
        r#"[target.'cfg(os = "linux")'.toolchain]
cxx = "no-such-compiler""#,
        r#"[build]
compiler-wrapper = "ccache""#,
    ] {
        let dir = TempDir::new().unwrap();
        let fmt = dir.child("fmt/cabin.toml");
        fmt.write_str(&format!(
            r#"[package]
name = "fmt"
version = "1.0.0"

{table}
"#
        ))
        .unwrap();
        let load = |dependency, registry: &[_], patches: &[_]| {
            dir.child("app/cabin.toml")
                .write_str(&format!(
                    r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = {dependency}
"#
                ))
                .unwrap();
            load_workspace_with_options(
                dir.path().join("app/cabin.toml"),
                &WorkspaceLoadOptions {
                    registry,
                    patches,
                    registry_policy: RegistryPolicy::Strict,
                    include_dev_for: &BTreeSet::new(),
                },
            )
        };
        let registry = RegistryPackageSource {
            name: pkg("fmt"),
            version: ver("1.0.0"),
            manifest_path: fmt.path().to_owned(),
        };
        let graph = load(r#""1""#, &[registry], &[]).unwrap();
        assert_eq!(graph.packages.len(), 2);
        assert_eq!(graph.root_settings, RootSettings::default(), "{table}");
        let patch = PatchedPackageSource {
            name: pkg("fmt"),
            version: ver("1.0.0"),
            manifest_path: fmt.path().to_owned(),
        };
        for local in [
            load(r#"{ path = "../fmt" }"#, &[], &[]),
            load(r#""1""#, &[], &[patch]),
        ] {
            let error = local.unwrap_err().to_string();
            assert!(
                error.contains("may only appear in the workspace root manifest"),
                "{error}"
            );
        }
    }
}

#[test]
fn patch_sharing_a_registry_manifest_path_is_rejected() {
    let dir = TempDir::new().unwrap();
    dir.child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10"
"#,
        )
        .unwrap();
    dir.child("registry/fmt/cabin.toml")
        .write_str(
            r#"[package]
name = "fmt"
version = "10.2.1"
"#,
        )
        .unwrap();
    // A caller bug hands the loader the same manifest as both a
    // registry entry and a patch; it must not pick a kind silently.
    let manifest_path = dir.path().join("registry/fmt/cabin.toml");
    let registry = vec![RegistryPackageSource {
        name: pkg("fmt"),
        version: ver("10.2.1"),
        manifest_path: manifest_path.clone(),
    }];
    let patches = vec![PatchedPackageSource {
        name: pkg("fmt"),
        version: ver("10.2.1"),
        manifest_path,
    }];
    let err = load_workspace_with_options(
        dir.path().join("app/cabin.toml"),
        &WorkspaceLoadOptions {
            registry: &registry,
            patches: &patches,
            registry_policy: RegistryPolicy::Strict,
            include_dev_for: &BTreeSet::new(),
        },
    )
    .unwrap_err();
    match err {
        WorkspaceError::PatchConflictsWithRegistry { package, .. } => {
            assert_eq!(package, "fmt");
        }
        other => panic!("expected PatchConflictsWithRegistry, got {other:?}"),
    }
}

#[test]
fn registry_source_without_a_package_is_rejected_as_a_source() {
    let dir = TempDir::new().unwrap();
    dir.child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
"#,
        )
        .unwrap();
    dir.child("registry/fmt/cabin.toml")
        .write_str("[workspace]\nmembers = []\n")
        .unwrap();
    dir.child("registry/spdlog/cabin.toml")
        .write_str(
            r#"[package]
name = "spdlog"
version = "1.14.0"

[dependencies]
fmt = ">=10"
"#,
        )
        .unwrap();
    let fmt = RegistryPackageSource {
        name: pkg("fmt"),
        version: ver("10.2.1"),
        manifest_path: dir.path().join("registry/fmt/cabin.toml"),
    };
    let spdlog = RegistryPackageSource {
        name: pkg("spdlog"),
        version: ver("1.14.0"),
        manifest_path: dir.path().join("registry/spdlog/cabin.toml"),
    };
    // Alone, fmt is caught when it is loaded; with spdlog loaded
    // first, it is caught as spdlog's dependency.
    for registry in [vec![fmt.clone()], vec![fmt, spdlog]] {
        let err = load_with_registry(dir.path().join("app/cabin.toml"), &registry).unwrap_err();
        assert_matches!(
            err,
            WorkspaceError::PackageSourceIsWorkspace { .. },
            "registry of {}: got: {err:?}",
            registry.len()
        );
    }
}

// -----------------------------------------------------------------
// workspace.exclude / default-members / dependency
// inheritance / nested workspaces.
// -----------------------------------------------------------------

#[test]
fn exclude_drops_member_from_primary_set() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/*"]
exclude = ["packages/skipme"]
"#,
        )
        .unwrap();
    dir.child("packages/keep/cabin.toml")
        .write_str(
            r#"[package]
name = "keep"
version = "0.1.0"
"#,
        )
        .unwrap();
    dir.child("packages/skipme/cabin.toml")
        .write_str(
            r#"[package]
name = "skipme"
version = "0.1.0"
"#,
        )
        .unwrap();
    let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
    let names: Vec<&str> = graph
        .primary_packages
        .iter()
        .map(|i| graph.packages[*i].package.name.as_str())
        .collect();
    assert_eq!(names, vec!["keep"]);
    assert_eq!(graph.excluded_members.len(), 1);
    assert!(
        graph.excluded_members[0]
            .to_string_lossy()
            .ends_with("skipme")
    );
}

#[cfg(unix)]
#[test]
fn excluded_symlinked_member_stays_relative() {
    // A member that is a symlink pointing outside the workspace
    // root canonicalizes to a path `strip_prefix(root)` cannot
    // relativize.  `excluded_members` must still surface the
    // relative path as spelled, per its documented contract.
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/*"]
exclude = ["packages/linked"]
"#,
        )
        .unwrap();
    dir.child("packages/keep/cabin.toml")
        .write_str(
            r#"[package]
name = "keep"
version = "0.1.0"
"#,
        )
        .unwrap();
    let external = TempDir::new().unwrap();
    external
        .child("cabin.toml")
        .write_str(
            r#"[package]
name = "linked"
version = "0.1.0"
"#,
        )
        .unwrap();
    std::os::unix::fs::symlink(external.path(), dir.path().join("packages/linked")).unwrap();
    let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
    assert_eq!(
        graph.excluded_members,
        vec![std::path::PathBuf::from("packages/linked")]
    );
}

#[cfg(unix)]
#[test]
fn directories_that_share_a_manifest_are_one_member() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str("[workspace]\nmembers = [\"a\", \"b\"]\n")
        .unwrap();
    dir.child("a/cabin.toml")
        .write_str("[package]\nname = \"a\"\nversion = \"0.1.0\"\n")
        .unwrap();
    dir.child("b").create_dir_all().unwrap();
    std::os::unix::fs::symlink("../a/cabin.toml", dir.path().join("b/cabin.toml")).unwrap();
    let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
    assert_eq!(graph.primary_packages.len(), 1);
}

#[test]
fn unused_exclude_pattern_errors() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/keep"]
exclude = ["packages/missing"]
"#,
        )
        .unwrap();
    dir.child("packages/keep/cabin.toml")
        .write_str(
            r#"[package]
name = "keep"
version = "0.1.0"
"#,
        )
        .unwrap();
    let err = load_workspace(dir.path().join("cabin.toml")).unwrap_err();
    match err {
        WorkspaceError::UnusedExcludePattern { pattern, .. } => {
            assert_eq!(pattern, "packages/missing");
        }
        other => panic!("expected UnusedExcludePattern, got {other:?}"),
    }

    dir.child("packages/missing").create_dir_all().unwrap();
    let err = load_workspace(dir.path().join("cabin.toml")).unwrap_err();
    assert_matches!(err, WorkspaceError::UnusedExcludePattern { .. });
    assert!(err.to_string().contains("remaining member"), "{err}");
}

#[test]
fn default_members_must_be_workspace_members() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/keep"]
default-members = ["packages/missing"]
"#,
        )
        .unwrap();
    dir.child("packages/keep/cabin.toml")
        .write_str(
            r#"[package]
name = "keep"
version = "0.1.0"
"#,
        )
        .unwrap();
    let err = load_workspace(dir.path().join("cabin.toml")).unwrap_err();
    match err {
        WorkspaceError::DefaultMemberNotInMembers { member } => {
            assert_eq!(member, "packages/missing");
        }
        other => panic!("expected DefaultMemberNotInMembers, got {other:?}"),
    }
}

#[test]
fn default_members_resolved_to_indices() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/*"]
default-members = ["packages/a"]
"#,
        )
        .unwrap();
    dir.child("packages/a/cabin.toml")
        .write_str(
            r#"[package]
name = "a"
version = "0.1.0"
"#,
        )
        .unwrap();
    dir.child("packages/b/cabin.toml")
        .write_str(
            r#"[package]
name = "b"
version = "0.1.0"
"#,
        )
        .unwrap();
    let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
    assert_eq!(graph.default_members.len(), 1);
    let name = graph.packages[graph.default_members[0]]
        .package
        .name
        .as_str();
    assert_eq!(name, "a");
}

#[test]
fn default_member_globs_take_the_members_they_match() {
    let dir = TempDir::new().unwrap();
    for name in ["a", "b", "old", "unlisted"] {
        dir.child(format!("packages/{name}/cabin.toml"))
            .write_str(&format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n"
            ))
            .unwrap();
    }
    dir.child("packages/no-package").create_dir_all().unwrap();
    let default_members = |entries: &str| {
        dir.child("cabin.toml")
            .write_str(&format!(
                r#"[workspace]
members = ["packages/a", "packages/b", "packages/old"]
exclude = ["packages/old"]
default-members = {entries}
"#
            ))
            .unwrap();
        let graph = load_workspace(dir.path().join("cabin.toml"))?;
        let names = graph.default_members.iter();
        let names = names.map(|&i| graph.packages[i].package.name.as_str().to_owned());
        Ok::<_, WorkspaceError>(names.collect::<Vec<_>>())
    };
    assert_eq!(default_members(r#"["packages/*"]"#).unwrap(), ["a", "b"]);
    assert_eq!(
        default_members(r#"["packages/b", "packages/*"]"#).unwrap(),
        ["b", "a"]
    );
    for entry in ["packages/o*", "packages/old", "packages/n*", "missing/*"] {
        assert_matches!(
            default_members(&format!("[\"packages/a\", \"{entry}\"]")),
            Err(WorkspaceError::DefaultMemberNotInMembers { member }) if member == entry
        );
    }
    assert_matches!(
        default_members(r#"["**"]"#),
        Err(WorkspaceError::UnsupportedWorkspacePattern { field, .. })
            if field == "workspace.default-members"
    );
}

#[cfg(unix)]
#[test]
fn a_default_member_can_have_a_linked_manifest() {
    let dir = TempDir::new().unwrap();
    dir.child("ws/cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/*"]
default-members = ["packages/linked"]
"#,
        )
        .unwrap();
    let package = |name: &str| format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n");
    dir.child("ws/packages/other/cabin.toml")
        .write_str(&package("other"))
        .unwrap();
    dir.child("outside/cabin.toml")
        .write_str(&package("linked"))
        .unwrap();
    let linked = dir.child("ws/packages/linked");
    linked.create_dir_all().unwrap();
    std::os::unix::fs::symlink(
        "../../../outside/cabin.toml",
        linked.path().join("cabin.toml"),
    )
    .unwrap();

    let graph = load_workspace(dir.path().join("ws/cabin.toml")).unwrap();
    let names: Vec<&str> = graph
        .default_members
        .iter()
        .map(|&i| graph.packages[i].package.name.as_str())
        .collect();
    assert_eq!(names, ["linked"]);

    // A link to a package that `members` does not name makes no member.
    dir.child("ws/cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/other"]
default-members = ["packages/linked"]
"#,
        )
        .unwrap();
    let err = load_workspace(dir.path().join("ws/cabin.toml")).unwrap_err();
    assert_matches!(err, WorkspaceError::DefaultMemberNotInMembers { .. });
}

#[test]
fn workspace_dependency_inheritance() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/app"]

[workspace.dependencies]
fmt = ">=10 <11"
"#,
        )
        .unwrap();
    dir.child("packages/app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = { workspace = true }
"#,
        )
        .unwrap();
    let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
    let app = graph
        .packages
        .iter()
        .find(|p| p.package.name.as_str() == "app")
        .unwrap();
    assert_eq!(app.package.dependencies.len(), 1);
    match &app.package.dependencies[0].source {
        cabin_core::DependencySource::Version(req) => {
            assert!(req.to_string().contains(">=10"));
        }
        other => panic!("expected resolved Version, got {other:?}"),
    }
}

/// Workspace-dependency inheritance keys on the full name string, so
/// a scoped dependency inherits its requirement; the synthesized
/// lookup manifest must quote the key (a scoped name is not a legal
/// bare TOML key).
#[test]
fn workspace_dependency_inheritance_with_scoped_name() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/app"]

[workspace.dependencies]
"fmtlib/fmt" = ">=10 <11"
"#,
        )
        .unwrap();
    dir.child("packages/app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
"fmtlib/fmt" = { workspace = true }
"#,
        )
        .unwrap();
    let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
    let app = graph
        .packages
        .iter()
        .find(|p| p.package.name.as_str() == "app")
        .unwrap();
    assert_eq!(app.package.dependencies.len(), 1);
    assert_eq!(app.package.dependencies[0].name.as_str(), "fmtlib/fmt");
    match &app.package.dependencies[0].source {
        cabin_core::DependencySource::Version(req) => {
            assert!(req.to_string().contains(">=10"));
        }
        other => panic!("expected resolved Version, got {other:?}"),
    }
}

#[test]
fn workspace_dependency_serves_every_kind() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/app"]

[workspace.dependencies]
gen = "^1"
gtest = "^1.14"
"#,
        )
        .unwrap();
    // The dev `gen` needs a range of its own, so it declares one.
    dir.child("packages/app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
gen = { workspace = true }

[dev-dependencies]
gen = "^1.2"
gtest = { workspace = true }

[build-dependencies]
gen = { workspace = true }
"#,
        )
        .unwrap();
    let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
    let requirements: BTreeSet<_> = graph.packages[0]
        .package
        .dependencies
        .iter()
        .map(|dep| match &dep.source {
            cabin_core::DependencySource::Version(req) => {
                (dep.kind, dep.name.to_string(), req.to_string())
            }
            other => panic!("expected a resolved Version, got {other:?}"),
        })
        .collect();
    assert_eq!(
        requirements,
        [
            (DependencyKind::Normal, "gen", "^1"),
            (DependencyKind::Dev, "gen", "^1.2"),
            (DependencyKind::Dev, "gtest", "^1.14"),
            (DependencyKind::Build, "gen", "^1"),
        ]
        .map(|(kind, name, req)| (kind, name.to_owned(), req.to_owned()))
        .into()
    );
}

/// Shared features come first and are not repeated.  The member's own
/// `default-features`, when it has one, wins in either direction.
#[test]
fn shared_features_join_the_members_own() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["app"]

[workspace.dependencies]
bare = { version = "1", default-features = false }
full = { version = "1", features = ["a", "b"] }
"#,
        )
        .unwrap();
    dir.child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
bare = { workspace = true }
full = { workspace = true, features = ["c", "a"] }

[build-dependencies]
bare = { workspace = true, default-features = true }
full = { workspace = true, default-features = false }
"#,
        )
        .unwrap();
    let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
    let app = &graph.packages[0].package;
    let settings = |kind, name: &str| {
        let dep = app
            .dependencies
            .iter()
            .find(|dep| dep.kind == kind && dep.name.as_str() == name)
            .unwrap();
        (dep.features.join(" "), dep.default_features)
    };
    assert_eq!(
        settings(DependencyKind::Normal, "bare"),
        (String::new(), false)
    );
    assert_eq!(
        settings(DependencyKind::Build, "bare"),
        (String::new(), true)
    );
    assert_eq!(
        settings(DependencyKind::Normal, "full"),
        ("a b c".to_owned(), true)
    );
    assert_eq!(
        settings(DependencyKind::Build, "full"),
        ("a b".to_owned(), false)
    );
}

#[test]
fn missing_workspace_dependency_names_the_section_that_asked() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/app"]

[workspace.dependencies]
fmt = ">=10"
"#,
        )
        .unwrap();
    dir.child("packages/app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dev-dependencies]
gtest = { workspace = true }
"#,
        )
        .unwrap();
    let err = load_workspace(dir.path().join("cabin.toml")).unwrap_err();
    assert_eq!(
        err.to_string(),
        format!(
            "dependency `gtest` uses workspace = true under [dev-dependencies] in package `app`, but [workspace.dependencies] of {} does not define `gtest`",
            canonicalize(&dir.path().join("cabin.toml"))
                .unwrap()
                .display()
        )
    );
}

/// A workspace whose members sit at two depths and use one library
/// outside `members`, from `[dependencies]`, `[dev-dependencies]`, and
/// `[build-dependencies]`.  `entry` spells the member entry for a
/// member that is `depth` directories below the root.
fn write_shared_path_workspace(dir: &TempDir, root_table: &str, entry: impl Fn(usize) -> String) {
    dir.child("cabin.toml")
        .write_str(&format!(
            r#"[workspace]
members = ["near", "far/deep"]

{root_table}

[package]
name = "root"
version = "0.1.0"

[dependencies]
{}
"#,
            entry(0)
        ))
        .unwrap();
    for (member, depth, sections) in [
        ("near", 1, ["dependencies", "build-dependencies"]),
        ("far/deep", 2, ["dependencies", "dev-dependencies"]),
    ] {
        let entry = entry(depth);
        let name = member.replace('/', "-");
        let sections = sections.map(|section| format!("[{section}]\n{entry}\n"));
        let manifest = format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n{}",
            sections.concat()
        );
        dir.child(member)
            .child("cabin.toml")
            .write_str(&manifest)
            .unwrap();
    }
    dir.child("shared libs/mathlib/cabin.toml")
        .write_str(
            r#"[package]
name = "mathlib"
version = "0.1.0"
"#,
        )
        .unwrap();
}

/// Every edge of the graph as names, plus each package's directory
/// under the root.
fn graph_shape(dir: &TempDir) -> (Vec<String>, Vec<PathBuf>) {
    let dev_for = BTreeSet::from(["far-deep".to_owned()]);
    let graph = load_workspace_with_options(
        dir.path().join("cabin.toml"),
        &WorkspaceLoadOptions {
            registry: &[],
            patches: &[],
            registry_policy: RegistryPolicy::Strict,
            include_dev_for: &dev_for,
        },
    )
    .unwrap();
    let edges = graph
        .packages
        .iter()
        .flat_map(|package| {
            package.deps.iter().map(|edge| {
                let to = &graph.packages[edge.index].package.name;
                format!("{} -{}-> {to}", package.package.name, edge.kind)
            })
        })
        .collect();
    let dirs = graph
        .packages
        .iter()
        .map(|package| {
            package
                .manifest_dir
                .strip_prefix(&graph.root_dir)
                .unwrap()
                .to_path_buf()
        })
        .collect();
    (edges, dirs)
}

#[test]
fn shared_path_is_relative_to_the_workspace_root_from_any_depth() {
    let shared = TempDir::new().unwrap();
    write_shared_path_workspace(
        &shared,
        r#"[workspace.dependencies]
mathlib = { path = "shared libs/mathlib" }"#,
        |_| "mathlib = { workspace = true }".to_owned(),
    );
    let literal = TempDir::new().unwrap();
    write_shared_path_workspace(&literal, "", |depth| {
        format!(
            r#"mathlib = {{ path = "{}shared libs/mathlib" }}"#,
            "../".repeat(depth)
        )
    });
    let (edges, dirs) = graph_shape(&shared);
    assert_eq!(edges.len(), 5, "{edges:?}");
    assert_eq!(dirs.len(), 4, "one package however many use it: {dirs:?}");
    assert_eq!((edges, dirs), graph_shape(&literal));
}

#[test]
fn shared_path_reports_the_directory_under_the_root() {
    let dir = TempDir::new().unwrap();
    let manifest = |shared: &str| {
        format!(
            r#"[workspace]
members = ["packages/app"]

[workspace.dependencies]
mathlib = {{ path = "{shared}" }}
unused = {{ path = "never/loaded" }}
"#
        )
    };
    let member = dir.child("packages/app/cabin.toml");
    let app = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n";
    // An entry no member uses is not looked up.
    dir.child("cabin.toml")
        .write_str(&manifest("components/mathlib"))
        .unwrap();
    member.write_str(app).unwrap();
    load_workspace(dir.path().join("cabin.toml")).unwrap();

    member
        .write_str(&format!(
            "{app}\n[dependencies]\nmathlib = {{ workspace = true }}\n"
        ))
        .unwrap();
    let err = load_workspace(dir.path().join("cabin.toml")).unwrap_err();
    match err {
        WorkspaceError::LocalDependencyManifestMissing { dep_name, expected } => {
            assert_eq!(dep_name, "mathlib");
            let root = canonicalize(dir.path()).unwrap();
            assert_eq!(
                expected.strip_prefix(root).unwrap(),
                Path::new("components/mathlib/cabin.toml")
            );
        }
        other => panic!("expected LocalDependencyManifestMissing, got {other:?}"),
    }

    // The key must name the package found there.
    dir.child("components/mathlib/cabin.toml")
        .write_str("[package]\nname = \"other\"\nversion = \"0.1.0\"\n")
        .unwrap();
    let err = load_workspace(dir.path().join("cabin.toml")).unwrap_err();
    assert_matches!(
        err,
        WorkspaceError::DependencyNameMismatch { ref dep_name, ref actual_name, .. }
            if dep_name == "mathlib" && actual_name == "other"
    );

    // A shared path that leads back to the member that uses it is a
    // cycle.
    dir.child("cabin.toml")
        .write_str(&manifest("packages/app").replace("mathlib", "app"))
        .unwrap();
    member
        .write_str(&format!(
            "{app}\n[dependencies]\napp = {{ workspace = true }}\n"
        ))
        .unwrap();
    let err = load_workspace(dir.path().join("cabin.toml")).unwrap_err();
    assert_matches!(err, WorkspaceError::PackageDependencyCycle(_));
}

#[test]
fn registry_strictness_does_not_change_a_dev_graph_without_sources() {
    let dir = TempDir::new().unwrap();
    dir.child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dev-dependencies]
helper = { path = "../helper" }
fmt = "^10"
"#,
        )
        .unwrap();
    dir.child("helper/cabin.toml")
        .write_str(
            r#"[package]
name = "helper"
version = "0.1.0"
"#,
        )
        .unwrap();

    let dev_for = BTreeSet::from(["app".to_owned()]);
    let load = |strict: &BTreeSet<String>| {
        load_workspace_with_options(
            dir.path().join("app/cabin.toml"),
            &WorkspaceLoadOptions {
                registry: &[],
                patches: &[],
                registry_policy: RegistryPolicy::StrictFor(strict),
                include_dev_for: &dev_for,
            },
        )
        .unwrap()
    };
    let probe = load(&BTreeSet::new());
    assert!(probe.index_of("helper").is_some());
    assert!(probe.index_of("fmt").is_none());
    assert_eq!(format!("{:?}", load(&dev_for)), format!("{probe:?}"));
}

#[test]
fn dev_path_dependency_is_not_loaded_into_graph() {
    // Dev path-deps are declaration-only: they appear on
    // `package.dependencies` but never become a graph node, so
    // a missing dev-dep target directory is *not* an error
    // for ordinary commands.
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dev-dependencies]
harness = { path = "../harness-that-does-not-exist" }
"#,
        )
        .unwrap();
    let graph = load_workspace(dir.path().join("cabin.toml"))
        .expect("dev path-dep should not be traversed by ordinary load");
    assert_eq!(graph.packages.len(), 1);
    let app = &graph.packages[0];
    assert_eq!(app.package.dependencies.len(), 1);
    assert_eq!(app.package.dependencies[0].kind, DependencyKind::Dev);
}

#[test]
fn unresolved_workspace_dependency_names_its_table() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/app"]
"#,
        )
        .unwrap();
    for section in [
        "[dependencies]",
        "[build-dependencies]",
        r#"[target.'cfg(os = "linux")'.dev-dependencies]"#,
    ] {
        dir.child("packages/app/cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "app"
version = "0.1.0"

{section}
fmt = {{ workspace = true }}
"#
            ))
            .unwrap();
        let err = load_workspace(dir.path().join("cabin.toml")).unwrap_err();
        assert_matches!(
            err,
            WorkspaceError::UnresolvedWorkspaceDependency { dep_name, parent, table, .. }
                if dep_name == "fmt" && parent == "app" && table == section
        );
    }
}

#[test]
fn workspace_standard_inheritance() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/app"]
cxx-standard = "c++20"
"#,
        )
        .unwrap();
    dir.child("packages/app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = { workspace = true }
"#,
        )
        .unwrap();
    let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
    let app = graph
        .packages
        .iter()
        .find(|p| p.package.name.as_str() == "app")
        .unwrap();
    assert_eq!(
        app.package.language.cxx_standard,
        Some(cabin_core::StandardDeclaration::Inherited(
            cabin_core::CxxStandard::Cxx20
        ))
    );
    assert_eq!(app.package.language.c_standard, None);
}

#[test]
fn workspace_interface_none_inheritance() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/app"]
interface-cxx-standard = "none"
"#,
        )
        .unwrap();
    dir.child("packages/app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
interface-cxx-standard = { workspace = true }
"#,
        )
        .unwrap();
    let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
    let app = graph
        .packages
        .iter()
        .find(|p| p.package.name.as_str() == "app")
        .unwrap();
    assert_eq!(
        app.package.language.interface_cxx_standard,
        Some(cabin_core::StandardDeclaration::Inherited(
            cabin_core::InterfaceRequirement::None
        ))
    );
}

#[test]
fn interface_minimum_newer_than_implementation_is_rejected_at_load() {
    // The lint runs after marker resolution, so a workspace-inherited
    // interface minimum contradicts a member's literal implementation
    // standard exactly like a literal one would.
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/app"]
interface-cxx-standard = "c++20"
"#,
        )
        .unwrap();
    dir.child("packages/app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"
interface-cxx-standard = { workspace = true }

[target.core]
type = "library"
sources = ["src/core.cc"]
"#,
        )
        .unwrap();
    let err = load_workspace(dir.path().join("cabin.toml")).unwrap_err();
    match err {
        WorkspaceError::InterfaceStandardContradiction { source, .. } => {
            assert_matches!(
                &source,
                cabin_core::InterfaceStandardContradiction::MinAboveImplementation {
                    target,
                    field: "interface-cxx-standard",
                    ..
                } if target == "core",
                "unexpected contradiction: {source:?}"
            );
            assert!(
                source
                    .to_string()
                    .contains("could not include its own public headers"),
                "unexpected message: {source}"
            );
        }
        other => panic!("expected InterfaceStandardContradiction, got {other:?}"),
    }
}

#[test]
fn workspace_standard_opt_in_without_declaration_errors() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/app"]
cxx-standard = "c++20"
"#,
        )
        .unwrap();
    dir.child("packages/app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
interface-cxx-standard = { workspace = true }
"#,
        )
        .unwrap();
    let err = load_workspace(dir.path().join("cabin.toml")).unwrap_err();
    match err {
        WorkspaceError::UnresolvedWorkspaceStandard { package, field, .. } => {
            assert_eq!(package, "app");
            assert_eq!(field, "interface-cxx-standard");
        }
        other => panic!("expected UnresolvedWorkspaceStandard, got {other:?}"),
    }
}

#[test]
fn workspace_standard_error_names_first_missing_field_in_member() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["app"]
c-standard = "c17"
"#,
        )
        .unwrap();
    let member = dir.child("app/cabin.toml");
    member
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
interface-c-standard = { workspace = true }
cxx-standard = { workspace = true }
c-standard = { workspace = true }
"#,
        )
        .unwrap();
    let manifest = canonicalize(member.path()).unwrap();
    assert_matches!(
        load_workspace(dir.path().join("cabin.toml")),
        Err(WorkspaceError::UnresolvedWorkspaceStandard {
            package,
            field: "cxx-standard",
            path,
            root,
        }) if package == "app"
            && path == manifest
            && root == canonicalize(&dir.path().join("cabin.toml")).unwrap()
    );
}

#[test]
fn root_package_may_opt_into_its_own_workspace_standards() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/app"]
c-standard = "c17"

[package]
name = "root"
version = "0.1.0"
c-standard = { workspace = true }
"#,
        )
        .unwrap();
    dir.child("packages/app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
root = { path = "../.." }
"#,
        )
        .unwrap();
    let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
    let root = &graph.packages[graph.root_package.unwrap()];
    assert_eq!(root.package.name.as_str(), "root");
    assert_eq!(
        root.package.language.c_standard,
        Some(cabin_core::StandardDeclaration::Inherited(
            cabin_core::CStandard::C17
        ))
    );
    // A member that did not opt in is untouched.
    let app = graph
        .packages
        .iter()
        .find(|p| p.package.name.as_str() == "app")
        .unwrap();
    assert!(app.package.language.is_empty());
    assert_eq!(graph.root_package, Some(app.deps[0].index));
}

#[test]
fn standalone_package_standard_marker_errors() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "solo"
version = "0.1.0"
cxx-standard = { workspace = true }
"#,
        )
        .unwrap();
    let err = load_workspace(dir.path().join("cabin.toml")).unwrap_err();
    assert_matches!(
        err,
        WorkspaceError::NoWorkspaceToInheritFrom {
            marker,
            reason: NoWorkspace::LoadedAlone,
            ..
        } if marker == "`cxx-standard`"
    );
}

#[test]
fn member_literal_standard_stays_declared() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/app"]
cxx-standard = "c++20"
"#,
        )
        .unwrap();
    dir.child("packages/app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++14"
"#,
        )
        .unwrap();
    let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
    let app = graph
        .packages
        .iter()
        .find(|p| p.package.name.as_str() == "app")
        .unwrap();
    assert_eq!(
        app.package.language.cxx_standard,
        Some(cabin_core::StandardDeclaration::Declared(
            cabin_core::CxxStandard::Cxx14
        ))
    );
}

#[test]
fn multi_marker_member_errors_on_first_undeclared_field() {
    // Markers resolve in field order c -> cxx -> interface-c ->
    // interface-cxx, so when several fields opt in and the root
    // declares only a later one, the first undeclared field is the
    // one the error names.
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/app"]
cxx-standard = "c++20"
"#,
        )
        .unwrap();
    dir.child("packages/app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = { workspace = true }
cxx-standard = { workspace = true }
"#,
        )
        .unwrap();
    let err = load_workspace(dir.path().join("cabin.toml")).unwrap_err();
    match err {
        WorkspaceError::UnresolvedWorkspaceStandard { package, field, .. } => {
            assert_eq!(package, "app");
            assert_eq!(field, "c-standard");
        }
        other => panic!("expected UnresolvedWorkspaceStandard, got {other:?}"),
    }
}

#[test]
fn an_unlisted_package_below_the_root_inherits_from_it() {
    // `members` does not name the package, but the loaded root is the
    // nearest one above it, as in Cargo.
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/app"]
cxx-standard = "c++20"
"#,
        )
        .unwrap();
    dir.child("packages/app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
helper = { path = "../../helper" }
"#,
        )
        .unwrap();
    dir.child("helper/cabin.toml")
        .write_str(
            r#"[package]
name = "helper"
version = "0.1.0"
cxx-standard = { workspace = true }
"#,
        )
        .unwrap();
    let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
    let helper = graph
        .packages
        .iter()
        .find(|p| p.package.name.as_str() == "helper")
        .unwrap();
    assert_eq!(
        helper.package.language.cxx_standard,
        Some(cabin_core::StandardDeclaration::Inherited(
            cabin_core::CxxStandard::Cxx20
        ))
    );
}

#[test]
fn registry_package_with_workspace_standard_marker_is_rejected() {
    let dir = TempDir::new().unwrap();
    // The consuming workspace declares the very default a tampered
    // archive's marker would otherwise silently adopt.
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = []
cxx-standard = "c++20"

[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"
"#,
        )
        .unwrap();
    // A hand-crafted registry archive carries an unresolved marker;
    // publish-side validation keeps legitimate archives marker-free.
    dir.child("registry/fmt/cabin.toml")
        .write_str(
            r#"[package]
name = "fmt"
version = "10.2.1"
cxx-standard = { workspace = true }
"#,
        )
        .unwrap();
    let registry = vec![RegistryPackageSource {
        name: pkg("fmt"),
        version: ver("10.2.1"),
        manifest_path: dir.path().join("registry/fmt/cabin.toml"),
    }];
    let err = load_with_registry(dir.path().join("cabin.toml"), &registry).unwrap_err();
    match err {
        WorkspaceError::ExternalPackageDeclaresWorkspaceField { package, field, .. } => {
            assert_eq!(package, "fmt");
            assert_eq!(field, "cxx-standard");
        }
        other => panic!("expected ExternalPackageDeclaresWorkspaceField, got {other:?}"),
    }
}

#[test]
fn registry_package_with_workspace_dep_marker_is_rejected() {
    let dir = TempDir::new().unwrap();
    // The consuming workspace declares the very name a tampered
    // archive's marker would otherwise silently resolve against.
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = []

[workspace.dependencies]
fmt = "^1"

[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"
"#,
        )
        .unwrap();
    // A hand-crafted registry archive carries an unresolved marker;
    // publish-side normalization keeps legitimate archives marker-free.
    dir.child("registry/fmt/cabin.toml")
        .write_str(
            r#"[package]
name = "fmt"
version = "10.2.1"

[dependencies]
fmt = { workspace = true }
"#,
        )
        .unwrap();
    let registry = vec![RegistryPackageSource {
        name: pkg("fmt"),
        version: ver("10.2.1"),
        manifest_path: dir.path().join("registry/fmt/cabin.toml"),
    }];
    let err = load_with_registry(dir.path().join("cabin.toml"), &registry).unwrap_err();
    match err {
        WorkspaceError::ExternalPackageDeclaresWorkspaceDependency {
            package, dep_name, ..
        } => {
            assert_eq!(package, "fmt");
            assert_eq!(dep_name, "fmt");
        }
        other => panic!("expected ExternalPackageDeclaresWorkspaceDependency, got {other:?}"),
    }
}

#[test]
fn nested_workspace_rejected() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["nested"]
"#,
        )
        .unwrap();
    dir.child("nested/cabin.toml")
        .write_str(
            r"[workspace]
members = []
",
        )
        .unwrap();
    let err = load_workspace(dir.path().join("cabin.toml")).unwrap_err();
    match err {
        WorkspaceError::NestedWorkspace { path } => {
            assert!(path.to_string_lossy().contains("nested"));
        }
        other => panic!("expected NestedWorkspace, got {other:?}"),
    }
}

#[test]
fn member_expansion_is_deterministic() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/*"]
"#,
        )
        .unwrap();
    for name in ["zeta", "alpha", "mu", "kappa"] {
        dir.child(format!("packages/{name}/cabin.toml"))
            .write_str(&format!(
                r#"[package]
name = "{name}"
version = "0.1.0"
"#
            ))
            .unwrap();
    }
    let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
    let names: Vec<&str> = graph
        .primary_packages
        .iter()
        .map(|i| graph.packages[*i].package.name.as_str())
        .collect();
    assert_eq!(names, vec!["alpha", "kappa", "mu", "zeta"]);
}

// -----------------------------------------------------------------
// Workspace pattern paths must be relative to the workspace root.
// Absolute and `..` patterns are rejected.
// -----------------------------------------------------------------

fn workspace_with_outside_member(pattern: &str) -> TempDir {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(&format!("[workspace]\nmembers = [\"{pattern}\"]\n"))
        .unwrap();
    dir
}

#[test]
fn member_pattern_with_absolute_path_rejected() {
    // The pattern must be *absolute on the host*: `/tmp/outside` is
    // absolute on Unix but not on Windows (which needs a drive), so
    // there a drive-rooted, forward-slash (TOML-safe) spelling is
    // used.  The manifest never reaches the FS in the failing branch.
    let outside = if cfg!(windows) {
        "C:/tmp/outside"
    } else {
        "/tmp/outside"
    };
    let dir = workspace_with_outside_member(outside);
    let err = load_workspace(dir.path().join("cabin.toml")).unwrap_err();
    match err {
        WorkspaceError::WorkspacePatternEscapesRoot { field, pattern, .. } => {
            assert_eq!(field, "workspace.members");
            assert_eq!(pattern, outside);
        }
        other => panic!("expected WorkspacePatternEscapesRoot, got {other:?}"),
    }
}

/// Windows takes a drive, or a separator, anywhere in a joined path as a
/// new start.
#[cfg(windows)]
#[test]
fn member_pattern_with_drive_or_root_rejected() {
    for pattern in ["a/C:", "a/*/D:/pkg", "/outside", "/*"] {
        let dir = workspace_with_outside_member(pattern);
        assert_matches!(
            load_workspace(dir.path().join("cabin.toml")),
            Err(WorkspaceError::WorkspacePatternEscapesRoot { .. }),
            "{pattern}"
        );
    }
}

#[test]
fn member_pattern_with_parent_dir_rejected() {
    // Set up a sibling directory the pattern would pull in,
    // proving the validator stops the load *before* expansion.
    let dir = TempDir::new().unwrap();
    let workspace_dir = dir.child("ws");
    let outside_dir = dir.child("outside");
    workspace_dir
        .child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["../outside"]
"#,
        )
        .unwrap();
    outside_dir
        .child("cabin.toml")
        .write_str(
            r#"[package]
name = "sneaky"
version = "0.1.0"
"#,
        )
        .unwrap();
    let err = load_workspace(workspace_dir.path().join("cabin.toml")).unwrap_err();
    match err {
        WorkspaceError::WorkspacePatternEscapesRoot { field, pattern, .. } => {
            assert_eq!(field, "workspace.members");
            assert_eq!(pattern, "../outside");
        }
        other => panic!("expected WorkspacePatternEscapesRoot, got {other:?}"),
    }
}

#[test]
fn exclude_pattern_with_parent_dir_rejected() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/keep"]
exclude = ["../outside"]
"#,
        )
        .unwrap();
    dir.child("packages/keep/cabin.toml")
        .write_str(
            r#"[package]
name = "keep"
version = "0.1.0"
"#,
        )
        .unwrap();
    let err = load_workspace(dir.path().join("cabin.toml")).unwrap_err();
    match err {
        WorkspaceError::WorkspacePatternEscapesRoot { field, pattern, .. } => {
            assert_eq!(field, "workspace.exclude");
            assert_eq!(pattern, "../outside");
        }
        other => panic!("expected WorkspacePatternEscapesRoot, got {other:?}"),
    }
}

#[test]
fn default_member_with_parent_dir_rejected() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/keep"]
default-members = ["../outside"]
"#,
        )
        .unwrap();
    dir.child("packages/keep/cabin.toml")
        .write_str(
            r#"[package]
name = "keep"
version = "0.1.0"
"#,
        )
        .unwrap();
    let err = load_workspace(dir.path().join("cabin.toml")).unwrap_err();
    match err {
        WorkspaceError::WorkspacePatternEscapesRoot { field, pattern, .. } => {
            assert_eq!(field, "workspace.default-members");
            assert_eq!(pattern, "../outside");
        }
        other => panic!("expected WorkspacePatternEscapesRoot, got {other:?}"),
    }
}

// -----------------------------------------------------------------
// selection-aware registry materialization.
// -----------------------------------------------------------------

#[test]
fn for_selection_skips_versioned_deps_outside_strict_set() {
    // app needs fmt; unrelated `b` declares spdlog.  The
    // strict set is {app}; the registry only has fmt.  Loading
    // must succeed because b's spdlog dep is skipped.
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/*"]
"#,
        )
        .unwrap();
    dir.child("packages/app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10 <11"
"#,
        )
        .unwrap();
    dir.child("packages/b/cabin.toml")
        .write_str(
            r#"[package]
name = "b"
version = "0.1.0"

[dependencies]
spdlog = "^1"
"#,
        )
        .unwrap();
    // Pretend we already extracted fmt 10.2.1 somewhere on disk.
    dir.child("registry/fmt/cabin.toml")
        .write_str(
            r#"[package]
name = "fmt"
version = "10.2.1"
"#,
        )
        .unwrap();
    let registry = vec![RegistryPackageSource {
        name: PackageName::new("fmt").unwrap(),
        version: ver("10.2.1"),
        manifest_path: dir.path().join("registry/fmt/cabin.toml"),
    }];
    let mut strict: BTreeSet<String> = BTreeSet::new();
    strict.insert("app".into());
    let graph = load_workspace_with_options(
        dir.path().join("cabin.toml"),
        &WorkspaceLoadOptions {
            registry: &registry,
            patches: &[],
            registry_policy: RegistryPolicy::StrictFor(&strict),
            include_dev_for: &BTreeSet::new(),
        },
    )
    .expect("selection-aware load should not require spdlog");
    let names: BTreeSet<&str> = graph
        .packages
        .iter()
        .map(|p| p.package.name.as_str())
        .collect();
    assert!(names.contains("app"));
    assert!(names.contains("b"));
    assert!(names.contains("fmt"));
    assert!(!names.contains("spdlog"));
}

#[test]
fn for_selection_still_errors_when_strict_dep_missing() {
    // app is strict and depends on fmt, but the registry is
    // empty.  The selection-aware loader must still error on
    // app's missing fmt.
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/*"]
"#,
        )
        .unwrap();
    dir.child("packages/app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10 <11"
"#,
        )
        .unwrap();
    // A non-empty registry makes the loader resolve versioned deps
    // instead of skipping them; the sham `other` entry populates the
    // name lookup without `fmt`.
    dir.child("registry/other/cabin.toml")
        .write_str(
            r#"[package]
name = "other"
version = "1.0.0"
"#,
        )
        .unwrap();
    let registry = vec![RegistryPackageSource {
        name: PackageName::new("other").unwrap(),
        version: ver("1.0.0"),
        manifest_path: dir.path().join("registry/other/cabin.toml"),
    }];
    let mut strict: BTreeSet<String> = BTreeSet::new();
    strict.insert("app".into());
    let err = load_workspace_with_options(
        dir.path().join("cabin.toml"),
        &WorkspaceLoadOptions {
            registry: &registry,
            patches: &[],
            registry_policy: RegistryPolicy::StrictFor(&strict),
            include_dev_for: &BTreeSet::new(),
        },
    )
    .expect_err("expected UnresolvedRegistryDependency for selected closure dep");
    match err {
        WorkspaceError::UnresolvedRegistryDependency { dep_name, parent } => {
            assert_eq!(dep_name, "fmt");
            assert_eq!(parent, "app");
        }
        other => panic!("expected UnresolvedRegistryDependency, got {other:?}"),
    }
}

#[test]
fn package_fields_are_inherited_only_where_asked() {
    let dir = TempDir::new().unwrap();
    let load = |shared: &str, member: &str| {
        dir.child("cabin.toml")
            .write_str(&format!(
                "[workspace]\nmembers = [\"app\"]\n[workspace.package]\n{shared}\n"
            ))
            .unwrap();
        dir.child("app/cabin.toml")
            .write_str(&format!("[package]\nname = \"app\"\n{member}\n"))
            .unwrap();
        load_workspace(dir.path().join("cabin.toml")).map(|graph| {
            let app = &graph.packages[0].package;
            assert_eq!(app.workspace_marker_field(), None);
            (
                app.version.to_string(),
                app.license
                    .as_ref()
                    .map(|license| license.as_str().to_owned()),
                app.display.clone(),
            )
        })
    };
    let url = "https://example.org/code";
    let shared = format!(
        r#"version = "1.2.3"
license = "MIT"
description = "Text tools."
repository = "{url}"
homepage = "{url}/home"
documentation = "{url}/docs"
keywords = ["text", "utf8"]"#
    );
    let display = cabin_core::PackageDisplay {
        description: Some("Text tools.".to_owned()),
        repository: Some(url.to_owned()),
        homepage: Some(format!("{url}/home")),
        documentation: Some(format!("{url}/docs")),
        keywords: vec!["text".to_owned(), "utf8".to_owned()],
        ..Default::default()
    };
    assert_eq!(
        load(
            &shared,
            "version.workspace = true\nlicense.workspace = true\ndescription.workspace = true\n\
             repository.workspace = true\nhomepage.workspace = true\n\
             documentation.workspace = true\nkeywords.workspace = true"
        )
        .unwrap(),
        ("1.2.3".to_owned(), Some("MIT".to_owned()), display)
    );
    assert_eq!(
        load(&shared, "version = \"0.1.0\"\nkeywords = [\"own\"]").unwrap(),
        (
            "0.1.0".to_owned(),
            None,
            cabin_core::PackageDisplay {
                keywords: vec!["own".to_owned()],
                ..Default::default()
            }
        )
    );
    for (shared, member, missing) in [
        ("license = \"MIT\"", "version.workspace = true", "version"),
        (
            "version = \"1.2.3\"",
            "version.workspace = true\nlicense.workspace = true",
            "license",
        ),
        (
            "version = \"1.2.3\"",
            "version.workspace = true\nrepository.workspace = true",
            "repository",
        ),
        (
            "version = \"1.2.3\"",
            "version = \"1.2.3\"\nkeywords.workspace = true",
            "keywords",
        ),
    ] {
        assert_matches!(
            load(shared, member).unwrap_err(),
            WorkspaceError::UnresolvedWorkspacePackageField { field, .. } if field == missing
        );
    }
}

#[test]
fn the_last_queued_source_manifest_reports_its_error_first() {
    let dir = TempDir::new().unwrap();
    dir.child("app/cabin.toml")
        .write_str("[package]\nname = \"app\"\nversion = \"0.1.0\"\n")
        .unwrap();
    for name in ["fmt", "zlib", "logging"] {
        dir.child(format!("{name}/cabin.toml"))
            .write_str(&format!(
                "[package]\nname = \"{name}\"\nversion = \"1.0.0\"\n"
            ))
            .unwrap();
    }
    // Every source is pinned to a version its manifest does not have.
    let manifest = |name: &str| dir.path().join(name).join("cabin.toml");
    let registry = ["fmt", "zlib"].map(|name| RegistryPackageSource {
        name: pkg(name),
        version: ver("2.0.0"),
        manifest_path: manifest(name),
    });
    let patches = [PatchedPackageSource {
        name: pkg("logging"),
        version: ver("2.0.0"),
        manifest_path: manifest("logging"),
    }];
    let first_refused = |patches: &[PatchedPackageSource]| {
        let err = load_workspace_with_options(
            manifest("app"),
            &WorkspaceLoadOptions {
                registry: &registry,
                patches,
                registry_policy: RegistryPolicy::Strict,
                include_dev_for: &BTreeSet::new(),
            },
        )
        .unwrap_err();
        match err {
            WorkspaceError::RegistryPackageMismatch { name, .. } => name,
            other => panic!("expected RegistryPackageMismatch, got {other:?}"),
        }
    };
    assert_eq!(first_refused(&patches), "logging");
    assert_eq!(first_refused(&[]), "zlib");
}
