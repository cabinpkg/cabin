//! End-to-end coverage for optional package dependencies, dependency
//! feature requests, and the cross-package feature resolver.

use super::*;

/// Feature-aware fixture: `app` has an optional `openssl`
/// dependency that is gated by feature `ssl`.  Default features
/// do not enable `ssl`, so the optional dep stays out of
/// resolution unless the user passes `--features ssl`.
fn write_app_with_optional_openssl(root: &Path) {
    assert_fs::fixture::ChildPath::new(root.join("cabin.toml"))
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[features]
default = []
ssl = ["dep:openssl"]

[dependencies]
fmt = ">=10 <11"
openssl = { version = "^3", optional = true }
"#,
        )
        .unwrap();
    // The index has `openssl`, so only the feature gate can keep it
    // out of resolution.
    write_index_entry_no_source(&root.join("index"), "fmt", "10.2.1", &"0".repeat(64));
    write_index_entry_no_source(&root.join("index"), "openssl", "3.2.0", &"0".repeat(64));
}

#[test]
fn resolve_without_feature_skips_optional_dep() {
    let dir = TempDir::new().unwrap();
    write_app_with_optional_openssl(dir.path());
    let assertion = cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["--index-path"])
        .arg(dir.path().join("index"))
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    assert!(stdout.contains("fmt"), "fmt should appear: {stdout}");
    assert!(
        !stdout.contains("openssl"),
        "disabled optional dep openssl must not appear: {stdout}"
    );
}

#[test]
fn resolve_with_feature_includes_optional_dep() {
    let dir = TempDir::new().unwrap();
    write_app_with_optional_openssl(dir.path());
    let assertion = cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["--index-path"])
        .arg(dir.path().join("index"))
        .args(["--features", "ssl"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    assert!(
        stdout.contains("openssl"),
        "feature ssl should pull openssl in: {stdout}"
    );
}

#[test]
fn resolve_no_default_features_disables_root_default_chain() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[features]
default = ["ssl"]
ssl = ["dep:openssl"]

[dependencies]
openssl = { version = "^3", optional = true }
"#,
        )
        .unwrap();
    write_index_entry_no_source(
        &dir.path().join("index"),
        "openssl",
        "3.2.0",
        &"0".repeat(64),
    );
    let with_default = cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["--index-path"])
        .arg(dir.path().join("index"))
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&with_default.get_output().stdout).contains("openssl"));
    let no_default = cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["--index-path"])
        .arg(dir.path().join("index"))
        .args(["--no-default-features"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&no_default.get_output().stdout);
    assert!(
        !stdout.contains("openssl"),
        "no-default-features must drop openssl: {stdout}"
    );
}

#[test]
fn fetch_does_not_pull_disabled_optional_into_lockfile() {
    // `cabin fetch` resolves with default features (no
    // `--features` flag is exposed on this command today).
    // The disabled optional `openssl` must not appear in the
    // lockfile that fetch writes, even though the artifact
    // step itself fails on the missing fmt artifact (the
    // index fixture names an archive that does not exist -
    // that's a fetch concern, not a feature concern).  We only assert the
    // dep-set decision the feature resolver made.
    let dir = TempDir::new().unwrap();
    write_app_with_optional_openssl(dir.path());
    cabin()
        .args(["fetch", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["--index-path"])
        .arg(dir.path().join("index"))
        .arg("--cache-dir")
        .arg(dir.path().join("cache"))
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "source archive for `fmt 10.2.1` is not a file inside the registry root",
        ));
    let lock_body = fs::read_to_string(dir.path().join("cabin.lock")).unwrap();
    assert!(
        lock_body.contains("fmt"),
        "fmt should be locked: {lock_body}"
    );
    assert!(
        !lock_body.contains("openssl"),
        "disabled optional openssl must not be locked: {lock_body}"
    );
}

#[test]
fn metadata_round_trips_optional_and_features_in_dependency_view() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"

[dependencies]
fmt = { version = ">=10", features = ["compile"], default-features = false }
openssl = { version = "^3", optional = true }
"#,
        )
        .unwrap();
    let value = run_metadata(&dir.path().join("cabin.toml"));
    let demo = package_in(&value, "demo");
    let deps = demo["dependencies"].as_array().unwrap();
    // `DependencyView` omits `optional`, `features`, and
    // `default_features` at their defaults (false, empty, true), so
    // the fixture sets each to a non-default value.
    let openssl = deps
        .iter()
        .find(|d| d["name"] == "openssl")
        .expect("openssl listed");
    assert_eq!(openssl["optional"].as_bool(), Some(true));
    let fmt = deps.iter().find(|d| d["name"] == "fmt").unwrap();
    assert_eq!(fmt["default_features"].as_bool(), Some(false));
    let features: Vec<&str> = fmt["features"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(features, vec!["compile"]);
}

#[test]
fn package_metadata_round_trips_optional_and_features() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"

[dependencies]
fmt = ">=10"
openssl = { version = "^3", optional = true }
"#,
        )
        .unwrap();
    let out = dir.path().join("dist");
    cabin()
        .args(["package", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["--output-dir"])
        .arg(&out)
        .assert()
        .success();
    let metadata: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(out.join("demo-0.1.0.json")).unwrap()).unwrap();
    // Bare entry: `fmt` has no overrides, so it stays a string.
    assert!(metadata["dependencies"]["fmt"].is_string());
    // Rich entry: `openssl` is optional, so it's a table with
    // `version` + `optional`.
    let openssl = &metadata["dependencies"]["openssl"];
    assert_eq!(openssl["version"].as_str().unwrap(), "^3");
    assert!(openssl["optional"].as_bool().unwrap());
}

#[test]
fn unknown_root_feature_errors_clearly_at_cli() {
    let dir = TempDir::new().unwrap();
    write_app_with_optional_openssl(dir.path());
    let assertion = cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["--index-path"])
        .arg(dir.path().join("index"))
        .args(["--features", "no-such-feature"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("unknown feature") && stderr.contains("no-such-feature"),
        "expected unknown-feature error, got: {stderr}"
    );
}

#[test]
fn dep_colon_on_non_optional_dep_is_rejected_at_cli() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"

[features]
ssl = ["dep:fmt"]

[dependencies]
fmt = ">=10"
"#,
        )
        .unwrap();
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["--features", "ssl"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("not optional") || stderr.contains("DepIsNotOptional"),
        "expected non-optional dep error, got: {stderr}"
    );
}

/// Publish a C library `acme/<short>` from `root/src-<short>` into the
/// `root/registry` file registry.  `extra` lands after `[package]`;
/// `body` is the library's single source file.
pub(crate) fn publish_c_lib(root: &Path, short: &str, extra: &str, body: &str) {
    let pkg_root = root.join(format!("src-{short}"));
    assert_fs::fixture::ChildPath::new(pkg_root.join("cabin.toml"))
        .write_str(&format!(
            r#"[package]
name = "acme/{short}"
version = "1.0.0"
license = "MIT"
{extra}
"#
        ))
        .unwrap();
    assert_fs::fixture::ChildPath::new(pkg_root.join(format!("include/{short}.h")))
        .write_str(&format!("#pragma once\nint {short}_value(void);\n"))
        .unwrap();
    assert_fs::fixture::ChildPath::new(pkg_root.join(format!("src/{short}.c")))
        .write_str(body)
        .unwrap();
    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(pkg_root.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(root.join("registry"))
        .assert()
        .success();
}

/// The registry chain `acme/aaa -> acme/bbb -> acme/ccc`: bbb's only
/// target, which links ccc, is gated on feature `withc`, and `withc`
/// is what enables bbb's optional `acme/ccc`.  `aaa_edge` is aaa's
/// declaration of `acme/bbb`.  `app` depends on aaa and checks the
/// value ccc returns; `app_extra` is appended to its manifest.
pub(crate) fn write_registry_feature_chain(
    root: &Path,
    aaa_edge: &str,
    app_extra: &str,
) -> PathBuf {
    publish_c_lib(
        root,
        "ccc",
        r#"
[target.ccc]
type = "library"
sources = ["src/ccc.c"]
include-dirs = ["include"]
c-standard = "c11""#,
        "int ccc_value(void) { return 7; }\n",
    );
    publish_c_lib(
        root,
        "bbb",
        r#"
[dependencies]
"acme/ccc" = { version = "^1", optional = true }

[features]
withc = ["dep:acme/ccc"]

[target.bbb]
type = "library"
sources = ["src/bbb.c"]
include-dirs = ["include"]
c-standard = "c11"
deps = ["acme/ccc"]
required-features = ["withc"]"#,
        "#include \"ccc.h\"\nint bbb_value(void) { return ccc_value(); }\n",
    );
    publish_c_lib(
        root,
        "aaa",
        &format!(
            r#"
[dependencies]
{aaa_edge}

[target.aaa]
type = "library"
sources = ["src/aaa.c"]
include-dirs = ["include"]
c-standard = "c11"
deps = ["acme/bbb"]"#
        ),
        "#include \"bbb.h\"\nint aaa_value(void) { return bbb_value(); }\n",
    );
    assert_fs::fixture::ChildPath::new(root.join("app/cabin.toml"))
        .write_str(&format!(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
"acme/aaa" = "^1"

[target.app]
type = "executable"
sources = ["src/main.c"]
c-standard = "c11"
deps = ["acme/aaa"]
{app_extra}"#
        ))
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join("app/src/main.c"))
        .write_str("#include \"aaa.h\"\nint main(void) { return aaa_value() == 7 ? 0 : 1; }\n")
        .unwrap();
    root.join("app/cabin.toml")
}

fn chain_cmd(root: &Path, command: &str, manifest: &Path) -> Command {
    let mut cmd = cabin();
    cmd.args([command, "--manifest-path"])
        .arg(manifest)
        .arg("--index-path")
        .arg(root.join("registry"))
        .arg("--cache-dir")
        .arg(root.join("cache"))
        .arg("--build-dir")
        .arg(root.join("build"));
    cmd
}

/// A feature request on a registry edge enables the requested
/// package's optional registry dependency: resolution selects and
/// locks it, the build links it, and a locked offline rebuild
/// replays the same graph.
#[test]
fn registry_feature_chain_enables_an_optional_registry_dependency() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let manifest = write_registry_feature_chain(
        dir.path(),
        r#""acme/bbb" = { version = "^1", default-features = false, features = ["withc"] }"#,
        "",
    );

    chain_cmd(dir.path(), "run", &manifest).assert().success();
    let lock = fs::read_to_string(dir.path().join("app/cabin.lock")).unwrap();
    for name in ["acme/aaa", "acme/bbb", "acme/ccc"] {
        assert!(
            lock.contains(&format!("name = \"{name}\"")),
            "{name} must be locked: {lock}"
        );
    }
    chain_cmd(dir.path(), "run", &manifest)
        .arg("--frozen")
        .assert()
        .success();
}

/// Without a feature that enables it, a registry package's optional
/// dependency is neither selected nor required to exist: removing it
/// from the registry entirely changes nothing, over a file index and
/// over sparse HTTP.
#[test]
fn registry_optional_dependency_is_inert_until_a_feature_enables_it() {
    let dir = TempDir::new().unwrap();
    let manifest = write_registry_feature_chain(dir.path(), r#""acme/bbb" = "^1""#, "");
    fs::remove_file(dir.path().join("registry/packages/acme/ccc.json")).unwrap();

    let server = crate::sparse_http::TestServer::serve(dir.path().join("registry"));
    for index in [
        [
            "--index-path",
            dir.path().join("registry").to_str().unwrap(),
        ],
        ["--index-url", server.url()],
    ] {
        cabin()
            .args(["resolve", "--manifest-path"])
            .arg(&manifest)
            .args(index)
            .assert()
            .success();
        let lock = fs::read_to_string(dir.path().join("app/cabin.lock")).unwrap();
        assert!(lock.contains("name = \"acme/bbb\""), "{lock}");
        assert!(!lock.contains("acme/ccc"), "{lock}");
    }
}

/// Resolution fetches none of a disabled optional path dependency's
/// registry dependencies, so the build must not require them, whether
/// the edge is gated to this platform or another.
#[test]
fn disabled_optional_path_dependency_needs_none_of_its_registry_dependencies() {
    require_c_and_cxx_build_tools();
    let other_os = if std::env::consts::OS == "linux" {
        "macos"
    } else {
        "linux"
    };
    for os in [std::env::consts::OS, other_os] {
        let dir = TempDir::new().unwrap();
        publish_c_lib(
            dir.path(),
            "ccc",
            r#"
[target.ccc]
type = "library"
sources = ["src/ccc.c"]
include-dirs = ["include"]
c-standard = "c11""#,
            "int ccc_value(void) { return 7; }\n",
        );
        dir.child("app/cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
"acme/ccc" = "^1"

[target.'cfg(os = "{os}")'.dependencies]
helper = {{ path = "../helper", optional = true }}

[target.app]
type = "executable"
sources = ["src/main.c"]
c-standard = "c11"
deps = ["acme/ccc"]
"#
            ))
            .unwrap();
        dir.child("app/src/main.c")
            .write_str("#include \"ccc.h\"\nint main(void) { return ccc_value() == 7 ? 0 : 1; }\n")
            .unwrap();
        dir.child("helper/cabin.toml")
            .write_str(
                r#"[package]
name = "helper"
version = "0.1.0"

[dependencies]
zlib = "^1"
"#,
            )
            .unwrap();
        chain_cmd(dir.path(), "build", &dir.path().join("app/cabin.toml"))
            .assert()
            .success();
    }
}

/// A registry edge requesting a feature no in-range version declares
/// fails resolution; the explanation names the feature as
/// `<package>[<feature>]`.
#[test]
fn registry_edge_requesting_an_undeclared_feature_fails() {
    let dir = TempDir::new().unwrap();
    let manifest = write_registry_feature_chain(
        dir.path(),
        r#""acme/bbb" = { version = "^1", features = ["nope"] }"#,
        "",
    );

    let output = cabin()
        .args(["resolve", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(dir.path().join("registry"))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(
        stderr.contains("acme/aaa >=1.0.0, <2.0.0 depends on acme/bbb[nope]"),
        "{stderr}"
    );
}

/// A `[patch]`ed name a registry package reaches resolves to the fork
/// under that registry edge's feature request, so the fork's optional
/// *versioned* dependency is selected, locked, and linked.
#[test]
fn registry_reached_patch_enables_its_optional_versioned_dependency() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    // The published bbb source tree doubles as the fork.
    let manifest = write_registry_feature_chain(
        dir.path(),
        r#""acme/bbb" = { version = "^1", default-features = false, features = ["withc"] }"#,
        "\n[patch]\n\"acme/bbb\" = { path = \"../src-bbb\" }\n",
    );

    chain_cmd(dir.path(), "run", &manifest).assert().success();
    let lock = fs::read_to_string(dir.path().join("app/cabin.lock")).unwrap();
    assert!(lock.contains("name = \"acme/ccc\""), "{lock}");
    assert!(!lock.contains("name = \"acme/bbb\""), "{lock}");
}

/// `lib` is a C++ library returning 42.  `app` declares it optional
/// and calls it from the executable `app`, whose `[target.app]` table
/// ends with `app_target`; `features` is app's `[features]` table and
/// `siblings` further target tables.
fn write_optional_lib_consumer(root: &Path, features: &str, app_target: &str, siblings: &str) {
    let root = assert_fs::fixture::ChildPath::new(root);
    root.child("lib/cabin.toml")
        .write_str(
            r#"[package]
name = "lib"
version = "0.1.0"
cxx-standard = "c++17"

[features]
fancy = []

[target.lib]
type = "library"
sources = ["src/lib.cpp"]
include-dirs = ["include"]
"#,
        )
        .unwrap();
    root.child("lib/include/lib.hpp")
        .write_str("int lib_answer();\n")
        .unwrap();
    root.child("lib/src/lib.cpp")
        .write_str(
            r#"#include "lib.hpp"
int lib_answer() { return 42; }
"#,
        )
        .unwrap();
    root.child("app/cabin.toml")
        .write_str(&format!(
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
lib = {{ path = "../lib", optional = true }}

[features]
{features}

[target.app]
type = "executable"
sources = ["main.cpp"]
deps = ["lib"]
{app_target}
{siblings}"#
        ))
        .unwrap();
    root.child("app/main.cpp")
        .write_str(
            r#"#include <cstdio>
#include "lib.hpp"
int main() { std::printf("value=%d\n", lib_answer()); }
"#,
        )
        .unwrap();
}

/// The diagnostic for the `deps` entry `reference` through a disabled
/// optional dependency, once in `stderr`.
fn assert_disabled_optional_once(stderr: &str, consumer: &str, reference: &str) {
    let dep = reference.split(':').next().unwrap();
    let lead =
        format!("target`{consumer}`lists`{reference}`in`deps`,but`{dep}`isanoptionaldependency");
    assert_eq!(stderr.matches(&lead).count(), 1, "{stderr}");
}

/// A `deps` entry never enables an optional dependency: the default
/// build stops at planning, and the enabling feature builds, links,
/// and runs the program.  Inspection still lists the declaration.
#[test]
fn deps_entry_through_a_disabled_optional_dependency_fails_before_compiling() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_optional_lib_consumer(
        dir.path(),
        r#"with-lib = ["dep:lib"]
fancy = ["lib/fancy"]"#,
        "",
        "",
    );
    let app = dir.path().join("app");
    for command in ["build", "check"] {
        let failed = cabin().current_dir(&app).arg(command).assert().failure();
        let stderr = stderr_with_wrapping_joined(&failed);
        assert_disabled_optional_once(&stderr, "app:app", "lib");
        // `fancy` enables `lib` too, with a request on it; the fix
        // names the feature that only enables the dependency.
        assert!(stderr.contains("`--featureswith-lib`"), "{stderr}");
        // Nothing compiles through the disabled edge.
        dir.child("app/build/dev/packages")
            .assert(predicate::path::missing());
    }
    // `dep:lib`, and a `lib/<feature>` request, each enable it.
    for feature in ["with-lib", "fancy"] {
        cabin()
            .current_dir(&app)
            .args(["run", "--features", feature])
            .assert()
            .success()
            .stdout(predicate::str::contains("value=42"));
    }
    let metadata = cabin()
        .current_dir(&app)
        .args(["metadata", "--format", "json"])
        .assert()
        .success();
    let metadata: serde_json::Value =
        serde_json::from_slice(&metadata.get_output().stdout).unwrap();
    let app_package = metadata["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|package| package["name"] == "app")
        .unwrap();
    assert_eq!(app_package["dependencies"][0]["name"], "lib");
    assert_eq!(app_package["dependencies"][0]["optional"], true);
}

/// `[features].default` enables the dependency like any other
/// feature, and `--no-default-features` takes it away again.
#[test]
fn default_features_enable_a_referenced_optional_dependency() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_optional_lib_consumer(
        dir.path(),
        r#"default = ["with-lib"]
with-lib = ["dep:lib"]"#,
        "",
        "",
    );
    let app = dir.path().join("app");
    cabin()
        .current_dir(&app)
        .arg("run")
        .assert()
        .success()
        .stdout(predicate::str::contains("value=42"));
    let failed = cabin()
        .current_dir(&app)
        .args(["build", "--no-default-features"])
        .assert()
        .failure();
    assert_disabled_optional_once(&stderr_with_wrapping_joined(&failed), "app:app", "lib");
}

/// Gating the consumer on the enabling feature is the valid way to
/// keep the dependency optional: the default build skips the gated
/// target and builds its ungated sibling, and the existing
/// explicit-selection and all-gated errors are unchanged.
#[test]
fn gated_consumer_of_an_optional_dependency_is_skipped_by_default() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let gate = "required-features = [\"with-lib\"]";
    let plain = r#"
[target.plain]
type = "executable"
sources = ["plain.cpp"]
"#;
    write_optional_lib_consumer(dir.path(), "with-lib = [\"dep:lib\"]", gate, plain);
    dir.child("app/plain.cpp")
        .write_str("int main() { return 0; }\n")
        .unwrap();
    let app = dir.path().join("app");
    let products = dir.child("app/build/dev/packages");

    cabin().current_dir(&app).arg("build").assert().success();
    products
        .child("app")
        .child(host_exe("plain"))
        .assert(predicate::path::is_file());
    products
        .child("app")
        .child(host_exe("app"))
        .assert(predicate::path::missing());
    products.child("lib").assert(predicate::path::missing());

    let failed = cabin()
        .current_dir(&app)
        .args(["run", "--bin", "app"])
        .assert()
        .failure();
    let stderr = stderr_with_wrapping_joined(&failed);
    assert!(
        stderr.contains("target`app:app`requiresthefeatures[\"with-lib\"]"),
        "{stderr}"
    );

    cabin()
        .current_dir(&app)
        .args(["run", "--bin", "app", "--features", "with-lib"])
        .assert()
        .success()
        .stdout(predicate::str::contains("value=42"));

    write_optional_lib_consumer(dir.path(), "with-lib = [\"dep:lib\"]", gate, "");
    let failed = cabin().current_dir(&app).arg("build").assert().failure();
    let stderr = stderr_with_wrapping_joined(&failed);
    assert!(
        stderr.contains("everydefault-buildabletargetintheselectedpackagesrequiresfeatures"),
        "{stderr}"
    );
}

/// A C library names its package's optional dependency and an
/// executable in another package links that library.  The library's
/// package is not selected, so the fix is the feature request on the
/// edge that reaches it, never a command-line feature.
#[test]
fn library_consumer_of_a_disabled_optional_dependency_names_the_edge_fix() {
    require_c_and_cxx_build_tools();
    let write = |root: &Path, edge: &str| {
        let root = assert_fs::fixture::ChildPath::new(root);
        root.child("leaf/cabin.toml")
            .write_str(
                r#"[package]
name = "leaf"
version = "0.1.0"
c-standard = "c11"

[target.leaf]
type = "library"
sources = ["leaf.c"]
include-dirs = ["."]
"#,
            )
            .unwrap();
        root.child("leaf/leaf.h")
            .write_str("int leaf_value(void);\n")
            .unwrap();
        root.child("leaf/leaf.c")
            .write_str(
                r#"#include "leaf.h"
int leaf_value(void) { return 7; }
"#,
            )
            .unwrap();
        root.child("mid/cabin.toml")
            .write_str(
                r#"[package]
name = "mid"
version = "0.1.0"
c-standard = "c11"

[dependencies]
leaf = { path = "../leaf", optional = true }

[features]
with-leaf = ["dep:leaf"]

[target.mid]
type = "library"
sources = ["mid.c"]
include-dirs = ["."]
deps = [{ name = "leaf:leaf", public = true }]
"#,
            )
            .unwrap();
        root.child("mid/mid.h")
            .write_str(
                r#"#include "leaf.h"
int mid_value(void);
"#,
            )
            .unwrap();
        root.child("mid/mid.c")
            .write_str(
                r#"#include "mid.h"
int mid_value(void) { return leaf_value() + 1; }
"#,
            )
            .unwrap();
        root.child("app/cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"

[dependencies]
mid = {{ path = "../mid"{edge} }}

[target.app]
type = "executable"
sources = ["main.c"]
deps = ["mid"]
"#
            ))
            .unwrap();
        root.child("app/main.c")
            .write_str(
                r#"#include <stdio.h>
#include "mid.h"
int main(void) { printf("value=%d\n", mid_value() + leaf_value()); return 0; }
"#,
            )
            .unwrap();
    };
    let dir = TempDir::new().unwrap();
    write(dir.path(), "");
    let app = dir.path().join("app");
    let failed = cabin().current_dir(&app).arg("build").assert().failure();
    let stderr = stderr_with_wrapping_joined(&failed);
    assert_disabled_optional_once(&stderr, "mid:mid", "leaf:leaf");
    assert!(stderr.contains("`features=[\"with-leaf\"]`"), "{stderr}");
    assert!(!stderr.contains("--features"), "{stderr}");

    write(dir.path(), ", features = [\"with-leaf\"]");
    cabin()
        .current_dir(&app)
        .arg("run")
        .assert()
        .success()
        .stdout(predicate::str::contains("value=15"));
}

/// A disabled optional registry dependency a target names is refused
/// by name without being resolved or fetched: the registry does not
/// even hold it.  A `[patch]` fork of it is loaded from disk, and is
/// refused the same way until the feature enables it.
#[test]
fn deps_entry_through_a_disabled_optional_registry_dependency_needs_no_fetch() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    publish_c_lib(
        dir.path(),
        "ccc",
        r#"
[target.ccc]
type = "library"
sources = ["src/ccc.c"]
include-dirs = ["include"]
c-standard = "c11""#,
        "int ccc_value(void) { return 7; }\n",
    );
    for reference in ["acme/ghost", "acme/ghost:ghost"] {
        dir.child("app/cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
"acme/ccc" = "^1"
"acme/ghost" = {{ version = "^1", optional = true }}

[features]
haunted = ["dep:acme/ghost"]

[target.app]
type = "executable"
sources = ["src/main.c"]
c-standard = "c11"
deps = ["acme/ccc", "{reference}"]
"#
            ))
            .unwrap();
        dir.child("app/src/main.c")
            .write_str(
                r#"#include "ccc.h"
int main(void) { return ccc_value() == 7 ? 0 : 1; }
"#,
            )
            .unwrap();
        let failed = chain_cmd(dir.path(), "build", &dir.path().join("app/cabin.toml"))
            .assert()
            .failure();
        let stderr = stderr_with_wrapping_joined(&failed);
        assert_disabled_optional_once(&stderr, "app:app", reference);
        assert!(stderr.contains("`--featureshaunted`"), "{stderr}");
        let lock = fs::read_to_string(dir.path().join("app/cabin.lock")).unwrap();
        assert!(lock.contains("name = \"acme/ccc\""), "{lock}");
        assert!(!lock.contains("acme/ghost"), "{lock}");
    }

    dir.child("fork/cabin.toml")
        .write_str(
            r#"[package]
name = "acme/ghost"
version = "1.0.0"

[target.ghost]
type = "library"
sources = ["ghost.c"]
c-standard = "c11"
"#,
        )
        .unwrap();
    dir.child("fork/ghost.c")
        .write_str("int ghost_value(void) { return 3; }\n")
        .unwrap();
    let manifest = dir.path().join("app/cabin.toml");
    let patched = fs::read_to_string(&manifest).unwrap()
        + r#"
[patch]
"acme/ghost" = { path = "../fork" }
"#;
    dir.child("app/cabin.toml").write_str(&patched).unwrap();
    let failed = chain_cmd(dir.path(), "build", &manifest).assert().failure();
    assert_disabled_optional_once(
        &stderr_with_wrapping_joined(&failed),
        "app:app",
        "acme/ghost:ghost",
    );
    chain_cmd(dir.path(), "build", &manifest)
        .args(["--features", "haunted"])
        .assert()
        .success();
    dir.child("build/dev/packages/acme/ghost")
        .child(host_static_lib("ghost"))
        .assert(predicate::path::is_file());
}

/// Each context enables an optional dependency for itself.  `util`
/// names its optional `helper`; the program reaches `util` through a
/// normal edge and the build tool `gen` through its own.  An edge
/// that enables `helper` in one context leaves the other's plan
/// refused.
#[test]
fn optional_dependency_enabled_in_one_context_stays_disabled_in_the_other() {
    require_c_and_cxx_build_tools();
    let write = |root: &Path, app_edge: &str, gen_edge: &str| {
        let root = assert_fs::fixture::ChildPath::new(root);
        root.child("helper/cabin.toml")
            .write_str(
                r#"[package]
name = "helper"
version = "0.1.0"
c-standard = "c11"

[target.helper]
type = "library"
sources = ["helper.c"]
include-dirs = ["."]
"#,
            )
            .unwrap();
        root.child("helper/helper.h")
            .write_str("int helper_value(void);\n")
            .unwrap();
        root.child("helper/helper.c")
            .write_str(
                r#"#include "helper.h"
int helper_value(void) { return 5; }
"#,
            )
            .unwrap();
        root.child("util/cabin.toml")
            .write_str(
                r#"[package]
name = "util"
version = "0.1.0"
c-standard = "c11"

[dependencies]
helper = { path = "../helper", optional = true }

[features]
with-helper = ["dep:helper"]

[target.util]
type = "library"
sources = ["util.c"]
include-dirs = ["."]
deps = ["helper"]
"#,
            )
            .unwrap();
        root.child("util/util.h")
            .write_str("int util_value(void);\n")
            .unwrap();
        root.child("util/util.c")
            .write_str(
                r#"#include "helper.h"
#include "util.h"
int util_value(void) { return helper_value(); }
"#,
            )
            .unwrap();
        root.child("gen/cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "gen"
version = "0.1.0"
c-standard = "c11"

[dependencies]
util = {{ path = "../util"{gen_edge} }}

[target.gen]
type = "executable"
sources = ["gen.c"]
deps = ["util"]
"#
            ))
            .unwrap();
        root.child("gen/gen.c")
            .write_str(
                r#"#include "util.h"
int main(void) { return util_value() == 5 ? 0 : 1; }
"#,
            )
            .unwrap();
        root.child("app/cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
util = {{ path = "../util"{app_edge} }}

[build-dependencies]
gen = {{ path = "../gen" }}

[target.app]
type = "executable"
sources = ["main.cpp"]
deps = ["util"]
"#
            ))
            .unwrap();
        root.child("app/main.cpp")
            .write_str(
                r#"#include <cstdio>
extern "C" {
#include "util.h"
}
int main() { std::printf("value=%d\n", util_value()); }
"#,
            )
            .unwrap();
    };
    let enable = ", features = [\"with-helper\"]";
    let build_machine = "cannotplanthe`[build-dependencies]`forthebuildmachine";
    let dir = TempDir::new().unwrap();
    let app = dir.path().join("app");
    let explain = |query: &[&str]| {
        run_json(
            cabin()
                .current_dir(&app)
                .args(["explain", "--format", "json"])
                .args(query),
        )
    };
    let paths_to_helper = || path_names(&explain(&["package", "helper"]));

    // Enabled for the build machine only: the program's plan fails.
    // `cabin explain feature` answers for the `util` the program links.
    write(dir.path(), "", enable);
    assert_eq!(
        paths_to_helper(),
        serde_json::json!([["app", "gen", "util", "helper"]])
    );
    assert_eq!(explain(&["feature", "util/with-helper"])["enabled"], false);
    let failed = cabin().current_dir(&app).arg("build").assert().failure();
    let stderr = stderr_with_wrapping_joined(&failed);
    assert_disabled_optional_once(&stderr, "util:util", "helper");
    assert!(!stderr.contains(build_machine), "{stderr}");
    assert!(!stderr.contains("--features"), "{stderr}");

    // Enabled for the program only: the build machine's plan fails.
    write(dir.path(), enable, "");
    assert_eq!(
        paths_to_helper(),
        serde_json::json!([["app", "util", "helper"]])
    );
    assert_eq!(explain(&["feature", "util/with-helper"])["enabled"], true);
    let failed = cabin().current_dir(&app).arg("build").assert().failure();
    let stderr = stderr_with_wrapping_joined(&failed);
    assert_disabled_optional_once(&stderr, "util:util", "helper");
    assert!(stderr.contains(build_machine), "{stderr}");
    assert!(!stderr.contains("--features"), "{stderr}");

    write(dir.path(), enable, enable);
    cabin()
        .current_dir(&app)
        .arg("run")
        .assert()
        .success()
        .stdout(predicate::str::contains("value=5"));
    for context in ["packages", "build-machine/packages"] {
        dir.child("app/build/dev")
            .child(context)
            .child("helper")
            .child(host_static_lib("helper"))
            .assert(predicate::path::is_file());
    }
}

#[test]
fn a_fetched_feature_cannot_enable_an_unselected_edge_to_a_selected_package() {
    require_c_and_cxx_build_tools();
    for (kind, other, omitted) in [
        ("dependencies", "build-dependencies", "features"),
        ("build-dependencies", "dependencies", "features"),
        ("dependencies", "build-dependencies", "build-dependencies"),
    ] {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[features]
default = ["use-base"]
use-base = ["dep:acme/base"]

[target.app]
type = "executable"
sources = ["main.cc"]

[{kind}]
"acme/base" = {{ version = "^1", optional = true }}
"acme/via" = "^1"

[{other}]
"acme/base" = {{ version = "^1", optional = true }}
"#
            ))
            .unwrap();
        dir.child("main.cc").write_str("int main() {}\n").unwrap();
        publish_c_lib(
            dir.path(),
            "base",
            r#"[target.base]
type = "library"
sources = ["src/base.c"]
c-standard = "c11"
"#,
            "int base_value(void) { return 1; }\n",
        );
        publish_c_lib(
            dir.path(),
            "via",
            r#"[dependencies]
"acme/base" = { version = "^1", optional = true }

[build-dependencies]
"acme/base" = { version = "^1", optional = true }

[features]
default = ["use-base"]
use-base = ["dep:acme/base"]

[target.via]
type = "library"
sources = ["src/via.c"]
c-standard = "c11"
"#,
            "int via_value(void) { return 1; }\n",
        );
        // A legacy index can lack features. An incomplete file index can
        // also select via's normal dependency but omit its build edge.
        let path = dir.child("registry/packages/acme/via.json");
        let mut entry: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let version = entry["versions"]["1.0.0"].as_object_mut().unwrap();
        assert!(version.remove(omitted).is_some());
        if omitted == "features" {
            // A bare index requirement selects that kind unconditionally.
            version.get_mut(other).unwrap()["acme/base"] = serde_json::json!("^1");
        }
        path.write_str(&entry.to_string()).unwrap();
        let build = || {
            let mut cmd = cabin();
            cmd.current_dir(dir.path()).args([
                "build",
                "--offline",
                "--index-path",
                "registry",
                "--cache-dir",
                "cache",
            ]);
            cmd
        };
        let failed = build()
            .assert()
            .failure()
            .stdout("")
            .stderr(predicate::str::starts_with("cabin::"));
        let stderr = stderr_with_wrapping_joined(&failed);
        assert_eq!(
            stderr.matches("cabin::feature::error").count(),
            1,
            "{stderr}"
        );
        assert_eq!(
            stderr
                .matches("whichdependencyresolutiondidnotselect")
                .count(),
            1,
            "{stderr}"
        );
        assert!(stderr.contains("`acme/base`"), "{stderr}");
        assert!(stderr.contains("`acme/via`"), "{stderr}");
        if omitted == "features" && kind == "dependencies" {
            assert!(stderr.contains("normaldependency"), "{stderr}");
        } else {
            assert!(stderr.contains("builddependency"), "{stderr}");
        }
        if omitted == "features" {
            entry["versions"]["1.0.0"][kind]["acme/base"] = serde_json::json!("^1");
            path.write_str(&entry.to_string()).unwrap();
            build().assert().success();
        }
    }
}
