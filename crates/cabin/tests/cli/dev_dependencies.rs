//! `cabin test` dev-dependency activation: `[dev-dependencies]` of
//! the selected packages become real graph edges (path and
//! versioned sources), so `test` targets may link dev-only
//! packages.  A build without a flag that can select a test or an
//! example keeps dev deps declaration-only, and the activation never
//! propagates to transitive deps.

use super::*;

/// Write the shared two-package fixture: `app` declares `harness`
/// under `[dev-dependencies]` via a path source, and only the
/// `app_test` target references it.  Returns the app manifest path.
fn write_app_with_dev_path_harness(root: &Path) -> PathBuf {
    assert_fs::fixture::ChildPath::new(root.join("harness/cabin.toml"))
        .write_str(
            r#"[package]
name = "harness"
version = "0.1.0"
cxx-standard = "c++17"

[target.harness]
type = "library"
sources = ["src/harness.cc"]
include-dirs = ["include"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join("harness/include/harness.h"))
        .write_str("#pragma once\nint harness_answer();\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join("harness/src/harness.cc"))
        .write_str("#include \"harness.h\"\nint harness_answer() { return 42; }\n")
        .unwrap();

    assert_fs::fixture::ChildPath::new(root.join("app/cabin.toml"))
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dev-dependencies]
harness = { path = "../harness" }

[target.applib]
type = "library"
sources = ["src/applib.cc"]
include-dirs = ["include"]

[target.app_test]
type = "test"
sources = ["tests/app_test.cc"]
deps = ["applib", "harness"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join("app/include/applib.h"))
        .write_str("#pragma once\nint applib_answer();\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join("app/src/applib.cc"))
        .write_str("#include \"applib.h\"\nint applib_answer() { return 42; }\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join("app/tests/app_test.cc"))
        .write_str(
            r#"#include "applib.h"
#include "harness.h"
int main() { return applib_answer() == harness_answer() ? 0 : 1; }
"#,
        )
        .unwrap();
    root.join("app/cabin.toml")
}

#[test]
fn test_links_dev_path_dependency_into_test_target() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let manifest = write_app_with_dev_path_harness(dir.path());
    let assertion = cabin()
        .args(["test", "--manifest-path"])
        .arg(&manifest)
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    assert!(
        stdout.contains("test app:app_test ... ok"),
        "test executable linking the dev path dep should run: {stdout}"
    );
}

#[test]
fn build_keeps_dev_path_dependency_declaration_only() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let manifest = write_app_with_dev_path_harness(dir.path());
    let build_dir = dir.path().join("build");
    cabin()
        .args(["build", "--manifest-path"])
        .arg(&manifest)
        .arg("--build-dir")
        .arg(&build_dir)
        .assert()
        .success();
    let ninja = fs::read_to_string(build_dir.join("dev/build.ninja")).unwrap();
    assert!(
        !ninja.contains("harness"),
        "dev path dep must stay out of the ordinary build graph: {ninja}"
    );
}

#[test]
fn build_tolerates_missing_dev_path_dependency_directory() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let manifest = write_app_with_dev_path_harness(dir.path());
    fs::remove_dir_all(dir.path().join("harness")).unwrap();
    // A build without a flag that can select a test or an example does
    // not load the dev edge, so the missing directory cannot break it.
    cabin()
        .args(["build", "--manifest-path"])
        .arg(&manifest)
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success();
}

#[test]
fn test_links_dev_path_dependency_into_c_test_target() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("charness/cabin.toml"))
        .write_str(
            r#"[package]
name = "charness"
version = "0.1.0"
c-standard = "c11"

[target.charness]
type = "library"
sources = ["src/charness.c"]
include-dirs = ["include"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("charness/include/charness.h"))
        .write_str("#pragma once\nint charness_answer(void);\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("charness/src/charness.c"))
        .write_str("#include \"charness.h\"\nint charness_answer(void) { return 7; }\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("capp/cabin.toml"))
        .write_str(
            r#"[package]
name = "capp"
version = "0.1.0"
c-standard = "c11"

[dev-dependencies]
charness = { path = "../charness" }

[target.capp_test]
type = "test"
sources = ["tests/capp_test.c"]
deps = ["charness"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("capp/tests/capp_test.c"))
        .write_str(
            "#include \"charness.h\"\nint main(void) { return charness_answer() == 7 ? 0 : 1; }\n",
        )
        .unwrap();
    let assertion = cabin()
        .args(["test", "--manifest-path"])
        .arg(dir.path().join("capp/cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    assert!(
        stdout.contains("test capp:capp_test ... ok"),
        "C test executable linking the dev path dep should run: {stdout}"
    );
}

#[test]
fn dev_activation_does_not_propagate_to_transitive_path_deps() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    // `lib` declares a dev path dep whose directory does not
    // exist.  Because activation is scoped to the *selected*
    // packages, testing `app` must not try to materialize it.
    assert_fs::fixture::ChildPath::new(dir.path().join("lib/cabin.toml"))
        .write_str(
            r#"[package]
name = "lib"
version = "0.1.0"
cxx-standard = "c++17"

[dev-dependencies]
ghost = { path = "../ghost-does-not-exist" }

[target.lib]
type = "library"
sources = ["src/lib.cc"]
include-dirs = ["include"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("lib/include/lib.h"))
        .write_str("#pragma once\nint lib_answer();\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("lib/src/lib.cc"))
        .write_str("#include \"lib.h\"\nint lib_answer() { return 3; }\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/cabin.toml"))
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
lib = { path = "../lib" }

[target.app_test]
type = "test"
sources = ["tests/app_test.cc"]
deps = ["lib"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/tests/app_test.cc"))
        .write_str("#include \"lib.h\"\nint main() { return lib_answer() == 3 ? 0 : 1; }\n")
        .unwrap();
    cabin()
        .args(["test", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success();
}

#[test]
fn build_diagnoses_ordinary_target_referencing_dev_dependency() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let manifest = write_app_with_dev_path_harness(dir.path());
    // Rewire the *library* target to reference the dev dep: the
    // planner must name the dev-dependency policy instead of a
    // generic unknown-target error.
    let body = fs::read_to_string(&manifest).unwrap();
    assert_fs::fixture::ChildPath::new(&manifest)
        .write_str(&body.replace(
            "sources = [\"src/applib.cc\"]",
            "sources = [\"src/applib.cc\"]\ndeps = [\"harness\"]",
        ))
        .unwrap();
    let assertion = cabin()
        .args(["build", "--manifest-path"])
        .arg(&manifest)
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("[dev-dependencies]") && stderr.contains("harness"),
        "expected the dev-dependency diagnostic: {stderr}"
    );
}

/// A `test` target that leaves an activated dev-dependency out of its
/// `deps` misses that dependency's header; the hint names the table
/// the dependency is declared in.
#[test]
fn test_hint_names_the_dev_dependencies_table() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let manifest = write_app_with_dev_path_harness(dir.path());
    let body = fs::read_to_string(&manifest).unwrap();
    let edited = body.replace("deps = [\"applib\", \"harness\"]", "deps = [\"applib\"]");
    assert_ne!(edited, body);
    fs::write(&manifest, edited).unwrap();
    cabin()
        .args(["test", "--manifest-path"])
        .arg(&manifest)
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "package `app` declares `harness` in `[dev-dependencies]`,",
        ));
}

/// Only a `test` or `example` target can list a dev-dependency, so a
/// library missing a dev-dependency's header under `cabin test` gets
/// no hint to add it.
#[test]
fn test_hint_omits_dev_dependencies_for_a_library() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let manifest = write_app_with_dev_path_harness(dir.path());
    fs::write(
        dir.path().join("app/src/applib.cc"),
        "#include \"harness.h\"\nint applib_answer() { return harness_answer(); }\n",
    )
    .unwrap();
    let assertion = cabin()
        .args(["test", "--manifest-path"])
        .arg(&manifest)
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(stderr.contains("harness.h"), "{stderr}");
    assert!(!stderr.contains("does not list it in `deps`"), "{stderr}");
}

#[test]
fn test_resolves_versioned_deps_of_dev_path_dependency() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    // `app` dev-depends on path package `harness`, whose *normal*
    // `[dependencies]` include registry package `depcheck`.  The
    // dev edge makes `harness` reachable, so its versioned dep
    // must resolve, fetch, link, and lock like any other: Cabin
    // collects versioned dependencies from the graph with the dev
    // edges, not from the first one, which has none.
    let archive = dir.path().join("index/archives/depcheck-1.0.0.zip");
    let hex = make_archive(
        &archive,
        &[
            (
                "cabin.toml",
                r#"[package]
name = "depcheck"
version = "1.0.0"
cxx-standard = "c++17"

[target.depcheck]
type = "library"
sources = ["src/depcheck.cc"]
include-dirs = ["include"]
"#,
            ),
            (
                "include/depcheck.h",
                "#pragma once\nint depcheck_answer();\n",
            ),
            (
                "src/depcheck.cc",
                "#include \"depcheck.h\"\nint depcheck_answer() { return 11; }\n",
            ),
        ],
    );
    write_index_entry(
        &dir.path().join("index"),
        "depcheck",
        "1.0.0",
        "{}",
        &hex,
        "archives/depcheck-1.0.0.zip",
    );
    assert_fs::fixture::ChildPath::new(dir.path().join("harness/cabin.toml"))
        .write_str(
            r#"[package]
name = "harness"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
depcheck = ">=1"

[target.harness]
type = "library"
sources = ["src/harness.cc"]
include-dirs = ["include"]
deps = ["depcheck"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("harness/include/harness.h"))
        .write_str("#pragma once\nint harness_answer();\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("harness/src/harness.cc"))
        .write_str(
            r#"#include "harness.h"
#include "depcheck.h"
int harness_answer() { return depcheck_answer(); }
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/cabin.toml"))
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dev-dependencies]
harness = { path = "../harness" }

[target.applib]
type = "library"
sources = ["src/applib.cc"]

[target.app_test]
type = "test"
sources = ["tests/app_test.cc"]
deps = ["harness"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/src/applib.cc"))
        .write_str("int applib_answer() { return 11; }\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/tests/app_test.cc"))
        .write_str(
            "#include \"harness.h\"\nint main() { return harness_answer() == 11 ? 0 : 1; }\n",
        )
        .unwrap();

    let assertion = cabin()
        .args(["test", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .arg("--cache-dir")
        .arg(dir.path().join("cache"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    assert!(
        stdout.contains("test app:app_test ... ok"),
        "test linking through the dev path dep's registry dep should run: {stdout}"
    );
    let lock = fs::read_to_string(dir.path().join("app/cabin.lock")).unwrap();
    assert!(
        lock.contains(r#"name = "depcheck""#),
        "the dev path dep's registry dep should be locked: {lock}"
    );
}

#[test]
fn test_resolves_feature_gated_optional_dep_of_dev_path_dependency() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    // `app` dev-depends on path package `harness`, whose default
    // feature enables the optional registry dep `optdep`.
    // Feature resolution must traverse the activated dev edge so
    // the optional dep reaches the resolver, fetches, links, and
    // locks.
    let archive = dir.path().join("index/archives/optdep-1.0.0.zip");
    let hex = make_archive(
        &archive,
        &[
            (
                "cabin.toml",
                r#"[package]
name = "optdep"
version = "1.0.0"
cxx-standard = "c++17"

[target.optdep]
type = "library"
sources = ["src/optdep.cc"]
include-dirs = ["include"]
"#,
            ),
            ("include/optdep.h", "#pragma once\nint optdep_answer();\n"),
            (
                "src/optdep.cc",
                "#include \"optdep.h\"\nint optdep_answer() { return 21; }\n",
            ),
        ],
    );
    write_index_entry(
        &dir.path().join("index"),
        "optdep",
        "1.0.0",
        "{}",
        &hex,
        "archives/optdep-1.0.0.zip",
    );
    assert_fs::fixture::ChildPath::new(dir.path().join("harness/cabin.toml"))
        .write_str(
            r#"[package]
name = "harness"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
optdep = { version = ">=1", optional = true }

[features]
withopt = ["dep:optdep"]
default = ["withopt"]

[target.harness]
type = "library"
sources = ["src/harness.cc"]
include-dirs = ["include"]
deps = ["optdep"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("harness/include/harness.h"))
        .write_str("#pragma once\nint harness_answer();\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("harness/src/harness.cc"))
        .write_str(
            r#"#include "harness.h"
#include "optdep.h"
int harness_answer() { return optdep_answer(); }
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/cabin.toml"))
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dev-dependencies]
harness = { path = "../harness" }

[target.applib]
type = "library"
sources = ["src/applib.cc"]

[target.app_test]
type = "test"
sources = ["tests/app_test.cc"]
deps = ["harness"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/src/applib.cc"))
        .write_str("int applib_answer() { return 21; }\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/tests/app_test.cc"))
        .write_str(
            "#include \"harness.h\"\nint main() { return harness_answer() == 21 ? 0 : 1; }\n",
        )
        .unwrap();

    let assertion = cabin()
        .args(["test", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .arg("--cache-dir")
        .arg(dir.path().join("cache"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    assert!(
        stdout.contains("test app:app_test ... ok"),
        "test linking the dev path dep's feature-gated optional dep should run: {stdout}"
    );
    let lock = fs::read_to_string(dir.path().join("app/cabin.lock")).unwrap();
    assert!(
        lock.contains(r#"name = "optdep""#),
        "the feature-gated optional dep should be locked: {lock}"
    );
}

#[test]
fn allow_no_tests_skips_dev_dep_resolution_without_index() {
    // No test targets are selected, so `--allow-no-tests` must
    // succeed before the versioned-dep check - even though the
    // dev path dep's own registry dependency would otherwise
    // require an index.  No build tools needed: the command
    // exits before toolchain detection.
    let dir = TempDir::new().unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("harness/cabin.toml"))
        .write_str(
            r#"[package]
name = "harness"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
depcheck = ">=1"

[target.harness]
type = "library"
sources = ["src/harness.cc"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("harness/src/harness.cc"))
        .write_str("int h() { return 1; }\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/cabin.toml"))
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dev-dependencies]
harness = { path = "../harness" }

[target.applib]
type = "library"
sources = ["src/applib.cc"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/src/applib.cc"))
        .write_str("int a() { return 1; }\n")
        .unwrap();
    cabin()
        .args(["test", "--allow-no-tests", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success()
        .stdout(predicate::str::contains("no test targets found"));

    // A *missing* dev path dep directory must not fail the run
    // either: the no-tests shortcut fires before any dev-aware load
    // touches the dev edge.
    fs::remove_dir_all(dir.path().join("harness")).unwrap();
    cabin()
        .args(["test", "--allow-no-tests", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success()
        .stdout(predicate::str::contains("no test targets found"));
}

#[test]
fn test_resolves_feature_entry_referencing_versioned_dev_dep() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    // A `[features]` entry of the selected package references its
    // *versioned* dev dep (`devkit/simd`).  Feature resolution
    // must treat the activated dev dep as declared even before
    // its registry edge is fetched - the pre-resolution probe
    // would otherwise fail with `UnknownDependency`.
    let archive = dir.path().join("index/archives/devkit-1.0.0.zip");
    let hex = make_archive(
        &archive,
        &[
            (
                "cabin.toml",
                r#"[package]
name = "devkit"
version = "1.0.0"
cxx-standard = "c++17"

[features]
simd = []

[target.devkit]
type = "library"
sources = ["src/devkit.cc"]
include-dirs = ["include"]
"#,
            ),
            ("include/devkit.h", "#pragma once\nint devkit_answer();\n"),
            (
                "src/devkit.cc",
                "#include \"devkit.h\"\nint devkit_answer() { return 8; }\n",
            ),
        ],
    );
    write_index_entry(
        &dir.path().join("index"),
        "devkit",
        "1.0.0",
        "{}",
        &hex,
        "archives/devkit-1.0.0.zip",
    );
    // The index records the archive's `[features]`, as publish does:
    // resolution only selects a version that declares `simd`.
    let entry_path = dir.path().join("index/devkit.json");
    let mut entry: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&entry_path).unwrap()).unwrap();
    entry["versions"]["1.0.0"]["features"] =
        serde_json::json!({ "default": [], "features": { "simd": [] } });
    fs::write(&entry_path, entry.to_string()).unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/cabin.toml"))
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dev-dependencies]
devkit = ">=1"

[features]
simd-tests = ["devkit/simd"]
default = ["simd-tests"]

[target.applib]
type = "library"
sources = ["src/applib.cc"]

[target.app_test]
type = "test"
sources = ["tests/app_test.cc"]
deps = ["devkit"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/src/applib.cc"))
        .write_str("int applib_answer() { return 8; }\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/tests/app_test.cc"))
        .write_str("#include \"devkit.h\"\nint main() { return devkit_answer() == 8 ? 0 : 1; }\n")
        .unwrap();

    let assertion = cabin()
        .args(["test", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .arg("--cache-dir")
        .arg(dir.path().join("cache"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    assert!(
        stdout.contains("test app:app_test ... ok"),
        "feature entry referencing the versioned dev dep should not break cabin test: {stdout}"
    );

    // Under `cabin build` the dev dep is not activated, so the
    // enabled default feature's `devkit/simd` entry still
    // surfaces the unknown-dependency error.
    cabin()
        .args(["build", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build-ordinary"))
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            r#"references unknown dependency "devkit""#,
        ));
}

#[test]
fn test_resolves_versioned_dev_dependency_and_locks_it() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let archive = dir.path().join("index/archives/devcheck-1.2.0.zip");
    let hex = make_archive(
        &archive,
        &[
            (
                "cabin.toml",
                r#"[package]
name = "devcheck"
version = "1.2.0"
cxx-standard = "c++17"

[target.devcheck]
type = "library"
sources = ["src/devcheck.cc"]
include-dirs = ["include"]
"#,
            ),
            (
                "include/devcheck.h",
                "#pragma once\nint devcheck_answer();\n",
            ),
            (
                "src/devcheck.cc",
                "#include \"devcheck.h\"\nint devcheck_answer() { return 5; }\n",
            ),
        ],
    );
    write_index_entry(
        &dir.path().join("index"),
        "devcheck",
        "1.2.0",
        "{}",
        &hex,
        "archives/devcheck-1.2.0.zip",
    );
    assert_fs::fixture::ChildPath::new(dir.path().join("app/cabin.toml"))
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dev-dependencies]
devcheck = ">=1 <2"

[target.applib]
type = "library"
sources = ["src/applib.cc"]

[target.app_test]
type = "test"
sources = ["tests/app_test.cc"]
deps = ["devcheck"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/src/applib.cc"))
        .write_str("int applib_answer() { return 5; }\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/tests/app_test.cc"))
        .write_str(
            "#include \"devcheck.h\"\nint main() { return devcheck_answer() == 5 ? 0 : 1; }\n",
        )
        .unwrap();

    let assertion = cabin()
        .args(["test", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .arg("--cache-dir")
        .arg(dir.path().join("cache"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    assert!(
        stdout.contains("test app:app_test ... ok"),
        "test executable linking the versioned dev dep should run: {stdout}"
    );

    let lock = fs::read_to_string(dir.path().join("app/cabin.lock")).unwrap();
    assert!(
        lock.contains(r#"name = "devcheck""#),
        "activated dev dep should be locked: {lock}"
    );

    // The same tree under `cabin build` ignores the dev dep
    // entirely - no index needed, nothing of `devcheck` in the
    // ordinary build graph.
    let build_dir = dir.path().join("build-ordinary");
    cabin()
        .args(["build", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--build-dir")
        .arg(&build_dir)
        .assert()
        .success();
    let ninja = fs::read_to_string(build_dir.join("dev/build.ninja")).unwrap();
    assert!(
        !ninja.contains("devcheck"),
        "versioned dev dep must stay out of the ordinary build graph: {ninja}"
    );
}
