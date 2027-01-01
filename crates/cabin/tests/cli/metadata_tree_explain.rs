use super::*;

/// Workspace fixture: an `app` (executable) that depends on
/// a path-local `lib` (library).  Used to exercise tree
/// rendering and explain queries that need at least one
/// dependency edge.
fn write_app_with_path_dep(dir: &Path) {
    assert_fs::fixture::ChildPath::new(dir.join("cabin.toml"))
        .write_str(
            r#"[workspace]
members = ["app", "lib"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.join("app/cabin.toml"))
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
lib = { path = "../lib" }

[target.app]
type = "executable"
sources = ["src/main.cc"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.join("app/src/main.cc"))
        .write_str(HELLO_MAIN_CC)
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.join("lib/cabin.toml"))
        .write_str(
            r#"[package]
name = "lib"
version = "0.1.0"
cxx-standard = "c++17"

[target.lib]
type = "library"
sources = ["src/lib.cc"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.join("lib/src/lib.cc"))
        .write_str("int lib_value() { return 1; }\n")
        .unwrap();
}

#[test]
fn tree_human_format_default_emits_box_drawing() {
    let dir = TempDir::new().unwrap();
    write_app_with_path_dep(dir.path());
    // Each member is a root with its workspace label, and lib is
    // also a normal-kind child of app.
    cabin()
        .args(["tree", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .success()
        .stdout(
            "\
app v0.1.0 (workspace)
└── lib v0.1.0 [normal] (workspace)

lib v0.1.0 (workspace)
",
        );
}

#[test]
fn tree_json_format_is_valid_structured_document() {
    let dir = TempDir::new().unwrap();
    write_app_with_path_dep(dir.path());
    let stdout = |cmd: &mut Command| {
        String::from_utf8(cmd.assert().success().get_output().stdout.clone()).unwrap()
    };
    let tree = || {
        stdout(
            cabin()
                .args(["tree", "--manifest-path"])
                .arg(dir.path().join("cabin.toml"))
                .args(["--format", "json"]),
        )
    };
    let document = tree();
    assert_eq!(tree(), document, "tree output must be byte-stable");
    // Resolving the graph changes nothing here.
    let resolved =
        stdout(
            cabin()
                .current_dir(dir.path())
                .args(["tree", "--resolved", "--format", "json"]),
        );
    assert_eq!(resolved, document);
    let value: serde_json::Value = serde_json::from_str(&document).unwrap();
    let arr = value.as_array().expect("forest must be a JSON array");
    assert!(!dir.path().join("cabin.lock").exists());
    let app = arr
        .iter()
        .find(|n| n["name"] == "app")
        .expect("app must be a root in tree forest");
    assert_eq!(app["version"], "0.1.0");
    // Source provenance is a tagged enum; the workspace
    // member case has no extra fields.
    assert_eq!(app["source"]["kind"], "workspace-member");
    let children = app["children"].as_array().expect("children must be array");
    assert_eq!(children.len(), 1, "app should have exactly one child");
    assert_eq!(children[0]["name"], "lib");
    assert_eq!(children[0]["edge_kind"], "normal");
}

#[test]
fn tree_default_roots_honor_workspace_default_members() {
    let dir = TempDir::new().unwrap();
    write_app_with_path_dep(dir.path());
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["app", "lib"]
default-members = ["app"]
"#,
        )
        .unwrap();

    let output = cabin()
        .args(["tree", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["--format", "json"])
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let roots = value.as_array().expect("forest must be a JSON array");
    let root_names: Vec<&str> = roots
        .iter()
        .map(|node| node["name"].as_str().unwrap())
        .collect();

    assert_eq!(
        root_names,
        vec!["app"],
        "implicit tree selection should use default-members, got: {stdout}"
    );
    assert_eq!(roots[0]["children"][0]["name"], "lib");
}

#[test]
fn tree_kind_filter_restricts_to_normal_edges() {
    let dir = app_with_build_dependency();
    let normal = |args: &[&str]| {
        run_json(
            cabin()
                .args(["tree", "--manifest-path"])
                .arg(dir.path().join("app/cabin.toml"))
                .args(["--kind", "normal", "--format", "json"])
                .args(args),
        )
    };
    let tree = normal(&[]);
    let [app] = tree.as_array().unwrap().as_slice() else {
        panic!("expected only the app root: {tree}");
    };
    assert_eq!(app["name"], "app");
    assert!(app.get("edge_kind").is_none());
    let children = app["children"].as_array().unwrap();
    assert_eq!(children.len(), 2);
    assert_eq!(children[0]["name"], "lib");
    assert_eq!(children[1]["name"], "zlib");
    for child in children {
        assert_eq!(child["edge_kind"], "normal");
        assert!(child["children"].as_array().unwrap().is_empty());
    }

    // The build edge to gen must also disappear from the reverse walk.
    let inverted = normal(&["-i", "gen"]);
    let [generator] = inverted.as_array().unwrap().as_slice() else {
        panic!("expected only the gen root: {inverted}");
    };
    assert_eq!(generator["name"], "gen");
    assert!(generator["children"].as_array().unwrap().is_empty());

    // Both app and gen have a normal edge to lib. Filtering the build
    // edge from app to gen also removes gen from lib's dependents.
    let inverted = normal(&["-i", "lib"]);
    let [lib] = inverted.as_array().unwrap().as_slice() else {
        panic!("expected one build of lib: {inverted}");
    };
    assert_eq!(lib["name"], "lib");
    assert!(lib.get("edge_kind").is_none());
    let [user] = lib["children"].as_array().unwrap().as_slice() else {
        panic!("expected one dependent of lib: {lib}");
    };
    assert_eq!(user["name"], "app");
    assert_eq!(user["edge_kind"], "normal");
    assert!(user["children"].as_array().unwrap().is_empty());
}

#[test]
fn tree_inverts_and_limits_its_depth() {
    let dir = TempDir::new().unwrap();
    write_app_with_path_dep(dir.path());
    let tree = |args: &[&str]| {
        cabin()
            .current_dir(dir.path())
            .arg("tree")
            .args(args)
            .assert()
    };
    tree(&["-i", "lib"]).success().stdout(
        "lib v0.1.0 (workspace)\n\
         └── app v0.1.0 [normal] (workspace)\n",
    );
    tree(&["-p", "app", "--depth", "0"])
        .success()
        .stdout("app v0.1.0 (workspace)\n");
    tree(&["--invert", "missing"])
        .failure()
        .stderr(predicate::str::contains("`missing` was not found"));
}

fn app_with_build_dependency() -> TempDir {
    let dir = TempDir::new().unwrap();
    for (name, rest) in [
        (
            "app",
            r#"[dependencies]
lib = { path = "../lib" }
zlib = { path = "../zlib" }

[build-dependencies]
gen = { path = "../gen" }
"#,
        ),
        (
            "gen",
            r#"[dependencies]
lib = { path = "../lib", features = ["z"] }
zlib = { path = "../zlib" }
"#,
        ),
        (
            "lib",
            r#"[dependencies]
zlib = { path = "../zlib", optional = true }

[features]
z = ["dep:zlib"]
"#,
        ),
        ("zlib", ""),
    ] {
        dir.child(format!("{name}/cabin.toml"))
            .write_str(&format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nc-standard = \"c11\"\n\n{rest}"
            ))
            .unwrap();
    }
    dir
}

/// An optional dependency is an edge only where a feature enables it: not
/// where another package brings it into the tree, nor where the feature
/// is on only in the build for a build dependency.
#[test]
fn tree_shows_an_optional_dependency_only_in_the_build_that_enables_it() {
    let dir = app_with_build_dependency();
    cabin()
        .args(["tree", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .assert()
        .success()
        .stdout(
            "\
app v0.1.0 (workspace)
├── lib v0.1.0 [normal] (local path)
├── zlib v0.1.0 [normal] (local path)
└── gen v0.1.0 [build] (local path)
    ├── lib v0.1.0 [normal] (local path)
    │   └── zlib v0.1.0 [normal] (local path)
    └── zlib v0.1.0 [normal] (local path) (*)
",
        );
}

#[test]
fn resolved_tree_separates_build_features_and_walks_shared_registry_edges() {
    let dir = TempDir::new().unwrap();
    crate::optional_dependencies_and_features::write_registry_feature_chain(
        dir.path(),
        r#""acme/bbb" = "1"

[features]
forward = ["acme/bbb/withc"]"#,
        r#"
[features]
default = ["withc"]
withc = ["acme/aaa/forward"]

[build-dependencies]
gen = { path = "../gen" }
"#,
    );
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["app", "other"]
default-members = ["app"]

[patch]
"acme/ccc" = { path = "src-ccc" }
"#,
        )
        .unwrap();
    dir.child("other/cabin.toml")
        .write_str(
            r#"[package]
name = "other"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
"acme/missing" = "1"
"#,
        )
        .unwrap();
    dir.child("gen/cabin.toml")
        .write_str(
            r#"[package]
name = "gen"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
"acme/bbb" = { version = "1", features = ["withc"] }
"acme/ccc" = "1"
"#,
        )
        .unwrap();
    let run = |args: &[&str]| {
        let mut cmd = cabin();
        cmd.current_dir(dir.path())
            .args(args)
            .args(["--index-path", "registry"])
            .env("CABIN_CACHE_DIR", dir.path().join("cache"));
        cmd
    };
    run(&["fetch"]).assert().success();
    let tree =
        |args: &[&str]| run_json(run(&["tree", "--resolved", "--format", "json"]).args(args));
    let defaults = tree(&[]);
    assert_eq!(defaults, tree(&["-p", "app"]));
    assert_eq!(defaults, tree(&["--no-default-features", "-F", "withc"]));
    assert_eq!(defaults, tree(&["--no-default-features", "--all-features"]));
    run(&["tree", "--resolved", "--depth", "0"])
        .assert()
        .success()
        .stdout("app v0.1.0 (workspace)\n");
    assert_eq!(defaults, tree(&["--workspace", "--exclude", "other"]));
    cabin()
        .current_dir(dir.path().join("other"))
        .args(["tree", "--resolved", "--index-path"])
        .arg(dir.path().join("registry"))
        .arg("--cache-dir")
        .arg(dir.path().join("cache"))
        .assert()
        .failure()
        .stdout("")
        .stderr(
            predicate::str::contains("acme/missing").and(predicate::str::contains("cabin fetch")),
        );
    let without_defaults = tree(&["--no-default-features"]);
    let children = without_defaults[0]["children"].as_array().unwrap();
    let normal = &children[0]["children"][0];
    assert_eq!(normal["name"], "acme/bbb");
    assert_eq!(normal["source"]["kind"], "registry");
    assert!(normal["children"].as_array().unwrap().is_empty());
    assert_eq!(children[1]["edge_kind"], "build");
    let tools = &children[1]["children"];
    assert_eq!(tools[0]["children"][0]["name"], "acme/ccc");
    assert_eq!(tools[0]["children"][0]["source"]["kind"], "patched");
    assert_eq!(tools[1]["repeated"], true);
    let enabled = tree(&["--kind", "normal", "-i", "acme/ccc"]);
    assert_eq!(enabled.as_array().unwrap().len(), 1);
    let parent = &enabled[0]["children"][0];
    assert_eq!(parent["name"], "acme/bbb");
    assert_eq!(parent["children"][0]["name"], "acme/aaa");
    assert_eq!(parent["children"][0]["children"][0]["name"], "app");
    run(&["tree", "--resolved", "--workspace"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            r#"package "acme/missing" was not found in index"#,
        ));
    run(&["tree", "--resolved", "--no-patches"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "active patch / source-replacement policy differs",
        ));

    // Losing a declaration in a cached manifest would silently drop
    // aaa -> bbb even though bbb still appears under gen.
    let cache = cabin_artifact::ArtifactCache::new(dir.path().join("cache"));
    let key = children[0]["source"]["checksum"].as_str().unwrap();
    let manifest = cache
        .source_dir(key.strip_prefix("sha256:").unwrap())
        .join("cabin.toml");
    let original = fs::read(&manifest).unwrap();
    let lock = dir.path().join("cabin.lock");
    let pins = fs::read(&lock).unwrap();
    let inspect = [
        "tree",
        "--resolved",
        "--format",
        "json",
        "--kind",
        "normal",
        "-F",
        "withc",
        "-i",
        "acme/ccc",
    ];
    // Workspace loading and feature resolution can reject a damaged
    // manifest before the registry comparison. Both paths need recovery advice.
    for (tables, args, detail) in [
        (
            "",
            &["tree", "--resolved", "--no-default-features"][..],
            "disagreeondependencies",
        ),
        (
            r#"[dependencies]
"acme/bbb" = "1"

[features]
forward = []"#,
            &inspect[..],
            "disagreeonfeatures",
        ),
        (
            r#"[dependencies]
"acme/bbb" = { version = "1", default-features = false }

[features]
forward = ["acme/bbb/withc"]"#,
            &inspect[..],
            "disagreeondependencies",
        ),
        (
            r#"[dependencies]
"acme/absent" = "1""#,
            &inspect[..],
            "acme/absent",
        ),
        (
            r#"[dependencies]
"acme/bbb" = "1""#,
            &inspect[..],
            "forward",
        ),
    ] {
        let changed = format!(
            r#"[package]
name = "acme/aaa"
version = "1.0.0"
c-standard = "c11"

{tables}
"#
        );
        fs::write(&manifest, &changed).unwrap();
        let failed = run(args).assert().failure().stdout("");
        let message = stderr_with_wrapping_joined(&failed);
        assert!(message.contains(detail), "{message}");
        assert!(message.contains("empty`--cache-dir`"), "{message}");
        assert_eq!(fs::read_to_string(&manifest).unwrap(), changed);
        assert_eq!(fs::read(&lock).unwrap(), pins);
    }
    run(&["fetch", "--locked", "--cache-dir", "fresh"])
        .assert()
        .success();
    assert_eq!(
        run_json(run(&inspect).args(["--cache-dir", "fresh"])),
        enabled
    );
    assert_eq!(fs::read(lock).unwrap(), pins);
    fs::write(manifest, original).unwrap();

    // Even a view that cuts the tree off above bbb needs a complete graph.
    let checksum = normal["source"]["checksum"].as_str().unwrap();
    let source = cache.source_dir(checksum.strip_prefix("sha256:").unwrap());
    let marker = cabin_artifact::cache::extraction_marker_path(&source);
    fs::remove_file(&marker).unwrap();
    run(&["tree", "--resolved", "--depth", "0", "--format", "json"])
        .assert()
        .failure()
        .stdout("")
        .stderr(predicate::str::contains("acme/bbb"));
    assert!(!marker.exists());
}

#[test]
fn tree_omits_a_dev_dependency() {
    let dir = TempDir::new().unwrap();
    for (name, rest) in [
        (
            "app",
            r#"[dependencies]
lib = { path = "../lib" }

[dev-dependencies]
checks = { path = "../checks" }
"#,
        ),
        ("lib", ""),
        ("checks", ""),
    ] {
        dir.child(format!("{name}/cabin.toml"))
            .write_str(&format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n\n{rest}"
            ))
            .unwrap();
    }
    cabin()
        .args(["tree", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .assert()
        .success()
        .stdout(predicate::str::contains("lib v0.1.0"))
        .stdout(predicate::str::contains("checks").not());
}

/// The dev-dependency is declared, pinned and in the cache, so nothing is
/// missing that could keep it out by accident.
#[test]
fn resolved_tree_omits_a_locked_dev_dependency() {
    let dir = TempDir::new().unwrap();
    for name in ["used", "checks"] {
        crate::optional_dependencies_and_features::publish_c_lib(
            dir.path(),
            name,
            &format!(
                r#"
[target.{name}]
type = "library"
sources = ["src/{name}.c"]
include-dirs = ["include"]
c-standard = "c11""#
            ),
            &format!("int {name}_value(void) {{ return 1; }}\n"),
        );
    }
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
"acme/used" = "1"

[dev-dependencies]
"acme/checks" = "1"
"#,
        )
        .unwrap();
    let run = |args: &[&str]| {
        cabin()
            .current_dir(&dir)
            .args(args)
            .args(["--index-path", "registry"])
            .env("CABIN_CACHE_DIR", dir.path().join("cache"))
            .assert()
            .success()
    };
    run(&["fetch", "--include-dev"]);
    let lock = fs::read_to_string(dir.path().join("cabin.lock")).unwrap();
    assert!(lock.contains(r#"name = "acme/checks""#), "{lock}");
    let tree = run(&["tree", "--resolved"]).stdout(predicate::str::contains("acme/used"));
    tree.stdout(predicate::str::contains("acme/checks").not());
}

#[test]
fn resolved_tree_rejects_a_missing_index_edge_even_when_another_kind_loads_the_package() {
    let dir = TempDir::new().unwrap();
    crate::optional_dependencies_and_features::write_registry_feature_chain(
        dir.path(),
        r#""acme/bbb" = "1"

[build-dependencies]
"acme/bbb" = "1""#,
        "",
    );
    let run = |args: &[&str]| {
        let mut cmd = cabin();
        cmd.current_dir(dir.path()).args(args).args([
            "--manifest-path",
            "app/cabin.toml",
            "--index-path",
            "registry",
            "--cache-dir",
            "cache",
        ]);
        cmd
    };
    run(&["fetch"]).assert().success();
    let graph = run_json(&mut run(&["tree", "--resolved", "--format", "json"]));
    let edges = graph[0]["children"][0]["children"].as_array().unwrap();
    assert_eq!(edges.len(), 2);
    assert_eq!(edges[0]["edge_kind"], "normal");
    assert_eq!(edges[1]["edge_kind"], "build");
    assert!(edges.iter().all(|edge| edge["name"] == "acme/bbb"));

    let path = dir.child("registry/packages/acme/aaa.json");
    let mut index: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let metadata = index["versions"]["1.0.0"].as_object_mut().unwrap();
    assert!(metadata.remove("build-dependencies").is_some());
    path.write_str(&index.to_string()).unwrap();
    run(&["tree", "--resolved", "--format", "json"])
        .assert()
        .failure()
        .stdout("")
        .stderr(predicate::str::contains("build-dependencies"));
}

#[test]
fn explain_package_marks_selected_root() {
    let dir = TempDir::new().unwrap();
    write_app_with_path_dep(dir.path());
    let value = run_json(
        cabin()
            .args(["explain", "--manifest-path"])
            .arg(dir.path().join("cabin.toml"))
            .args(["--format", "json", "package", "app"]),
    );
    assert_eq!(value["kind"], "package");
    assert_eq!(value["name"], "app");
    assert_eq!(value["is_selected_root"], true);
    assert_eq!(value["source"]["kind"], "workspace-member");
}

/// The package queries match names exactly, so a spelling outside the
/// package grammar gets the grammar diagnostic, not a lookup miss.
#[test]
fn explain_package_queries_refuse_mixed_case_names() {
    let dir = TempDir::new().unwrap();
    write_app_with_path_dep(dir.path());
    for query in ["package", "source", "build-config"] {
        cabin()
            .args(["explain", "--manifest-path"])
            .arg(dir.path().join("cabin.toml"))
            .args([query, "App"])
            .assert()
            .failure()
            .stderr(predicate::str::contains(r#"did you mean "app"?"#));
    }
}

#[test]
fn explain_package_traces_dep_path_from_root() {
    let dir = TempDir::new().unwrap();
    write_app_with_path_dep(dir.path());
    // Constrain selection to `app` so the only reachable
    // path to lib is via `app -> lib`.  Without this the
    // workspace's other primary package (lib itself) would
    // contribute a length-1 self-path that sorts first.
    let value = run_json(
        cabin()
            .args(["explain", "--manifest-path"])
            .arg(dir.path().join("cabin.toml"))
            .args(["--package", "app"])
            .args(["--format", "json", "package", "lib"]),
    );
    let paths = value["paths"].as_array().unwrap();
    assert!(!paths.is_empty(), "lib must be reachable from a root");
    let first = paths[0].as_array().unwrap();
    assert_eq!(first[0]["name"], "app");
    assert_eq!(first[1]["name"], "lib");
    assert_eq!(first[1]["edge_kind"], "normal");
}

#[test]
fn explain_unknown_package_returns_diagnostic() {
    let dir = TempDir::new().unwrap();
    write_app_with_path_dep(dir.path());
    let assertion = cabin()
        .args(["explain", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["package", "missing"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("`missing` was not found among the loaded packages"),
        "expected package-not-found diagnostic, got: {stderr}"
    );
    assert!(
        stderr.contains("cabin::explain::error"),
        "the typed `ExplainError` must reach the diagnostic dispatcher so the stable code is emitted, got: {stderr}",
    );
}

#[test]
fn explain_target_reports_languages_and_kind() {
    let dir = TempDir::new().unwrap();
    write_app_with_path_dep(dir.path());
    let value = run_json(
        cabin()
            .args(["explain", "--manifest-path"])
            .arg(dir.path().join("cabin.toml"))
            .args(["--format", "json", "target", "lib"]),
    );
    assert_eq!(value["kind"], "target");
    assert_eq!(value["package"], "lib");
    assert_eq!(value["target"], "lib");
    assert_eq!(value["target_kind"], "library");
    assert!(value["is_buildable"].as_bool().unwrap());
    assert_eq!(value["languages"], serde_json::json!(["cxx"]));
}

#[test]
fn explain_target_tells_its_package_from_its_name() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.plain]
type = "executable"
sources = ["main.c"]

[target.mixed]
type = "executable"
sources = ["more.cc", "main.c"]
"#,
        )
        .unwrap();
    for (target, languages) in [("plain", &["c"][..]), ("mixed", &["c", "cxx"])] {
        let value = run_json(
            cabin()
                .args(["explain", "--manifest-path"])
                .arg(dir.path().join("cabin.toml"))
                .args(["--format", "json", "target", target]),
        );
        assert_eq!(value["package"], "app");
        assert_eq!(value["target"], target);
        assert_eq!(value["languages"], serde_json::json!(languages));
    }
}

#[test]
fn explain_source_reports_workspace_member_provenance() {
    let dir = TempDir::new().unwrap();
    write_app_with_path_dep(dir.path());
    let value = run_json(
        cabin()
            .args(["explain", "--manifest-path"])
            .arg(dir.path().join("cabin.toml"))
            .args(["--format", "json", "source", "app"]),
    );
    assert_eq!(value["kind"], "source");
    assert_eq!(value["name"], "app");
    assert_eq!(value["source"]["kind"], "workspace-member");
}

#[test]
fn explain_feature_query_without_separator_errors() {
    let dir = TempDir::new().unwrap();
    write_app_with_path_dep(dir.path());
    let assertion = cabin()
        .args(["explain", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["feature", "no-separator"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("`package/feature`"),
        "expected feature query diagnostic, got: {stderr}"
    );
}

#[test]
fn explain_tells_whether_a_scoped_package_has_a_feature_on() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "acme/app"
version = "0.1.0"

[features]
json = []
xml = []
"#,
        )
        .unwrap();
    for (feature, enabled) in [("json", true), ("xml", false)] {
        let value = run_json(
            cabin()
                .args(["explain", "--manifest-path"])
                .arg(dir.path().join("cabin.toml"))
                .args(["--features", "json", "--format", "json", "feature"])
                .arg(format!("acme/app/{feature}")),
        );
        assert_eq!(value["package"], "acme/app");
        assert_eq!(value["feature"], feature);
        assert_eq!(value["enabled"], enabled, "{feature}");
    }
}

#[test]
fn explain_build_config_emits_fingerprint_field() {
    let dir = TempDir::new().unwrap();
    write_app_with_path_dep(dir.path());
    let value = run_json(
        cabin()
            .args(["explain", "--manifest-path"])
            .arg(dir.path().join("cabin.toml"))
            .args(["--format", "json", "build-config", "app"]),
    );
    assert_eq!(value["kind"], "build-config");
    assert_eq!(value["package"], "app");
    let cfg = &value["configuration"];
    assert!(
        cfg["fingerprint"].is_string(),
        "fingerprint must be present, got: {cfg}"
    );
    assert!(cfg["profile"].is_object());
}
