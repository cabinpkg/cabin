use super::*;

fn write_simple_package(root: &Path) {
    assert_fs::fixture::ChildPath::new(root.join("cabin.toml"))
        .write_str(
            r#"[package]
name = "fmtlib/fmt"
version = "10.2.1"
license = "MIT"
cxx-standard = "c++17"

[target.fmt]
type = "library"
sources = ["src/fmt.cc"]
include-dirs = ["include"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join("include/fmt.h"))
        .write_str("#pragma once\nvoid say_hello();\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join("src/fmt.cc"))
        .write_str(
            r#"#include <iostream>
#include "fmt.h"
void say_hello() { std::cout << "hello from fmt\n"; }
"#,
        )
        .unwrap();
}

#[test]
fn publish_creates_registry_layout() {
    let dir = TempDir::new().unwrap();
    let pkg_root = dir.path().join("pkg");
    write_simple_package(&pkg_root);
    let registry = dir.path().join("registry");

    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(pkg_root.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .success();

    assert!(registry.join("config.json").is_file());
    assert!(registry.join("packages/fmtlib/fmt.json").is_file());
    // The artifact filename embeds the packaging revision the index
    // records for the version.
    let body = fs::read_to_string(registry.join("packages/fmtlib/fmt.json")).unwrap();
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    let revision = value["versions"]["10.2.1"]["revision"].as_str().unwrap();
    assert!(
        registry
            .join(format!(
                "archives/fmtlib/fmt/fmtlib-fmt-10.2.1-{revision}.zip"
            ))
            .is_file()
    );
}

#[test]
fn published_package_index_is_well_formed() {
    let dir = TempDir::new().unwrap();
    let pkg_root = dir.path().join("pkg");
    write_simple_package(&pkg_root);
    let registry = dir.path().join("registry");

    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(pkg_root.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .success();

    let body = fs::read_to_string(registry.join("packages/fmtlib/fmt.json")).unwrap();
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["schema"], 1);
    assert_eq!(value["name"], "fmtlib/fmt");
    let entry = &value["versions"]["10.2.1"];
    assert_eq!(entry["yanked"], false);
    let revision = entry["revision"].as_str().unwrap();
    let rev_entry = &entry["revisions"][revision];
    let checksum = rev_entry["checksum"].as_str().unwrap();
    assert!(checksum.starts_with("sha256:"));
    assert_eq!(&checksum["sha256:".len()..][..16], revision);
    assert!(
        rev_entry["published-at"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert_eq!(rev_entry["source"]["type"], "archive");
    assert_eq!(rev_entry["source"]["format"], "zip");
    assert_eq!(
        rev_entry["source"]["path"],
        format!("../../archives/fmtlib/fmt/fmtlib-fmt-10.2.1-{revision}.zip")
    );
}

#[test]
fn published_index_preserves_manifest_compiler_wrapper_setting() {
    let dir = TempDir::new().unwrap();
    let pkg_root = dir.path().join("pkg");
    write_simple_package(&pkg_root);
    let manifest_path = pkg_root.join("cabin.toml");
    let mut manifest = fs::read_to_string(&manifest_path).unwrap();
    manifest.push_str(
        r#"
[build]
compiler-wrapper = "sccache"
"#,
    );
    assert_fs::fixture::ChildPath::new(&manifest_path)
        .write_str(&manifest)
        .unwrap();
    let registry = dir.path().join("registry");

    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(&manifest_path)
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .success();

    let body = fs::read_to_string(registry.join("packages/fmtlib/fmt.json")).unwrap();
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    let entry = &value["versions"]["10.2.1"];
    assert_eq!(
        entry["compiler_wrapper"],
        serde_json::json!({"kind": "use", "wrapper": "sccache"})
    );
}

/// A multi-target package with declared interface standards, a
/// header-only target, and a `gnu-extensions` target: `cabin publish`
/// derives the per-target `standards` table into the index entry.
fn write_standards_package(root: &Path) {
    assert_fs::fixture::ChildPath::new(root.join("cabin.toml"))
        .write_str(
            r#"[package]
name = "acme/demo"
version = "1.0.0"
license = "MIT"

[target.cxxlib]
type = "library"
sources = ["src/cxxlib.cc"]
cxx-standard = "c++20"
interface-cxx-standard = "c++17"

[target.plain]
type = "library"
sources = ["src/plain.cc"]
cxx-standard = "c++17"

[target.clib]
type = "library"
sources = ["src/clib.c"]
c-standard = "c11"
interface-c-standard = "c11"
gnu-extensions = true

[target.hdr]
type = "header-only"
include-dirs = ["include"]
cxx-standard = "c++20"
interface-cxx-standard = "c++20"

[target.app]
type = "executable"
sources = ["src/main.cc"]
cxx-standard = "c++17"
"#,
        )
        .unwrap();
    for (path, body) in [
        ("src/cxxlib.cc", "void cxxlib() {}\n"),
        ("src/plain.cc", "void plain() {}\n"),
        ("src/clib.c", "void clib(void) {}\n"),
        ("src/main.cc", "int main() { return 0; }\n"),
        ("include/hdr.h", "#pragma once\n"),
    ] {
        assert_fs::fixture::ChildPath::new(root.join(path))
            .write_str(body)
            .unwrap();
    }
}

/// `cabin publish` projects declared `links` claims into the index
/// entry keyed by target name; claim-free packages omit the field.
#[test]
fn published_index_carries_links_table() {
    let dir = TempDir::new().unwrap();
    let pkg_root = dir.path().join("pkg");
    assert_fs::fixture::ChildPath::new(pkg_root.join("cabin.toml"))
        .write_str(
            r#"[package]
name = "acme/zlib"
version = "1.3.1"
license = "MIT"

[target.z]
type = "library"
sources = ["src/z.c"]
c-standard = "c11"
links = "z"

[target.extras]
type = "library"
sources = ["src/extras.c"]
c-standard = "c11"
"#,
        )
        .unwrap();
    for (path, body) in [
        ("src/z.c", "void z(void) {}\n"),
        ("src/extras.c", "void extras(void) {}\n"),
    ] {
        assert_fs::fixture::ChildPath::new(pkg_root.join(path))
            .write_str(body)
            .unwrap();
    }
    let registry = dir.path().join("registry");

    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(pkg_root.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .success();

    let body = fs::read_to_string(registry.join("packages/acme/zlib.json")).unwrap();
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    let entry = &value["versions"]["1.3.1"];
    assert_eq!(entry["links"], serde_json::json!({ "z": "z" }));

    // And the entry loads back through the resolver path: a consumer
    // colliding with the published claim is refused.
    assert_fs::fixture::ChildPath::new(dir.path().join("app/cabin.toml"))
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
"acme/zlib" = ">=1"

[target.vendored]
type = "library"
sources = ["src/vendored.c"]
c-standard = "c11"
links = "z"
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/src/vendored.c"))
        .write_str("void v(void) {}\n")
        .unwrap();
    let output = cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(registry.join("packages"))
        .assert()
        .failure()
        .get_output()
        .clone();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        crate::standard_compat::flat_contains(
            &stderr,
            "is claimed by multiple packages in the dependency graph"
        ),
        "expected the collision diagnostic in: {stderr}"
    );
}

#[test]
fn published_index_carries_per_target_standards_table() {
    let dir = TempDir::new().unwrap();
    let pkg_root = dir.path().join("pkg");
    write_standards_package(&pkg_root);
    let registry = dir.path().join("registry");

    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(pkg_root.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .success();

    let body = fs::read_to_string(registry.join("packages/acme/demo.json")).unwrap();
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    let targets = &value["versions"]["1.0.0"]["standards"]["targets"];

    // Declared C++ interface on a compiled library (D9 row 2); C is
    // forbidden by the strict C++-to-C default (row 6), written as
    // `"none"`.
    assert_eq!(targets["cxxlib"]["interface"]["c++"]["min"], "c++17");
    assert!(targets["cxxlib"]["interface"]["c++"].get("max").is_none());
    assert_eq!(targets["cxxlib"]["interface"]["c"], "none");
    assert!(targets["cxxlib"].get("header-only").is_none());

    // Undeclared C++ library: C++ is unconstrained (row 4), so the
    // `c++` key is omitted - the unconstrained encoding.
    assert_eq!(targets["plain"]["interface"]["c"], "none");
    assert!(targets["plain"]["interface"].get("c++").is_none());

    // C library carrying the `gnu-extensions` flag; C++ is
    // unconstrained by the permissive C-to-C++ default (row 5).
    assert_eq!(targets["clib"]["gnu-extensions"], true);
    assert_eq!(targets["clib"]["interface"]["c"]["min"], "c11");
    assert!(targets["clib"]["interface"].get("c++").is_none());

    // Header-only target carries its flag and its declared minimum.
    assert_eq!(targets["hdr"]["header-only"], true);
    assert_eq!(targets["hdr"]["interface"]["c++"]["min"], "c++20");

    // The executable never constrains consumers and is omitted.
    assert!(targets.get("app").is_none());
}

/// The file registry's revision semantics end to end: a byte-identical
/// republish is an idempotent no-op, different bytes demand the
/// `--new-revision` opt-in with a diagnostic explaining the mechanism,
/// and the opt-in publishes the changed bytes as a new current
/// revision while the superseded revision's artifact stays fetchable.
#[test]
fn republishing_a_version_follows_the_revision_rules() {
    let dir = TempDir::new().unwrap();
    let pkg_root = dir.path().join("pkg");
    write_simple_package(&pkg_root);
    let registry = dir.path().join("registry");

    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(pkg_root.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .success();
    let index_path = registry.join("packages/fmtlib/fmt.json");
    let value: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&index_path).unwrap()).unwrap();
    let first_rev = value["versions"]["10.2.1"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();

    // Byte-identical republish: no-op success, index unchanged.
    let before = fs::read_to_string(&index_path).unwrap();
    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(pkg_root.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .success()
        .stdout(predicate::str::contains("identical bytes; nothing to do"));
    assert_eq!(fs::read_to_string(&index_path).unwrap(), before);

    // Change the source tree: different bytes for the same version.
    assert_fs::fixture::ChildPath::new(pkg_root.join("src/fmt.cc"))
        .write_str("#include \"fmt.h\"\nint fmt_value() { return 43; }\n")
        .unwrap();
    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(pkg_root.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .failure()
        .stderr(predicate::str::contains("--new-revision"));

    // The opt-in publishes the respin as the new current revision.
    cabin()
        .args([
            "publish",
            "--no-verify",
            "--new-revision",
            "--manifest-path",
        ])
        .arg(pkg_root.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .success();
    let value: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&index_path).unwrap()).unwrap();
    let entry = &value["versions"]["10.2.1"];
    let second_rev = entry["revision"].as_str().unwrap().to_owned();
    assert_ne!(first_rev, second_rev);
    let revisions = entry["revisions"].as_object().unwrap();
    assert_eq!(revisions.len(), 2);
    // Both revisions' artifacts remain on disk - superseded revisions
    // stay fetchable for pinned lockfiles.
    for rev in [&first_rev, &second_rev] {
        assert!(
            registry
                .join(format!("archives/fmtlib/fmt/fmtlib-fmt-10.2.1-{rev}.zip"))
                .is_file(),
            "revision {rev} artifact must exist"
        );
    }
}

#[test]
fn publish_json_format_emits_machine_readable_summary() {
    let dir = TempDir::new().unwrap();
    let pkg_root = dir.path().join("pkg");
    write_simple_package(&pkg_root);
    let registry = dir.path().join("registry");

    let value = run_json(
        cabin()
            .args(["publish", "--no-verify", "--manifest-path"])
            .arg(pkg_root.join("cabin.toml"))
            .arg("--registry-dir")
            .arg(&registry)
            .args(["--format", "json"]),
    );
    let archive = fs::read(value["artifact_path"].as_str().unwrap()).unwrap();
    let checksum = cabin_core::Checksum::of_bytes(&archive).to_string();
    let revision = &checksum["sha256:".len()..][..16];
    let file_name = format!("fmtlib-fmt-10.2.1-{revision}.zip");
    assert_eq!(
        value,
        serde_json::json!({
            "published": true,
            "dry_run": false,
            "name": "fmtlib/fmt",
            "version": "10.2.1",
            "registry_dir": registry,
            "package_index_path": registry.join("packages").join("fmtlib").join("fmt.json"),
            "artifact_path": registry.join("archives").join("fmtlib").join("fmt").join(&file_name),
            "checksum": checksum,
            "revision": revision,
            "no_op": false,
            "source_path": format!("../../archives/fmtlib/fmt/{file_name}"),
            "registry_modified": true,
            "registry_initialized": true,
            "warnings": [],
        })
    );
}

#[test]
fn dry_run_against_registry_does_not_mutate() {
    let dir = TempDir::new().unwrap();
    let pkg_root = dir.path().join("pkg");
    write_simple_package(&pkg_root);
    let registry = dir.path().join("registry");

    let output = cabin()
        .args(["publish", "--no-verify", "--dry-run", "--manifest-path"])
        .arg(pkg_root.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("dry-run") || stdout.contains("dry run"));
    assert!(stdout.contains("No registry was modified"));
    assert!(!registry.join("config.json").exists());
    assert!(!registry.join("packages").exists());
    assert!(!registry.join("archives").exists());
}

#[test]
fn dry_run_against_registry_json_reports_no_mutation() {
    let dir = TempDir::new().unwrap();
    let pkg_root = dir.path().join("pkg");
    write_simple_package(&pkg_root);
    let registry = dir.path().join("registry");

    let value = run_json(
        cabin()
            .args(["publish", "--no-verify", "--dry-run", "--manifest-path"])
            .arg(pkg_root.join("cabin.toml"))
            .arg("--registry-dir")
            .arg(&registry)
            .args(["--format", "json"]),
    );
    assert_eq!(value["dry_run"], true);
    assert_eq!(value["registry_modified"], false);
    assert_eq!(value["published"], false);
}

#[test]
fn publish_without_dry_run_or_registry_dir_fails_clearly() {
    let dir = TempDir::new().unwrap();
    let pkg_root = dir.path().join("pkg");
    write_simple_package(&pkg_root);
    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(pkg_root.join("cabin.toml"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("--registry-dir"))
        .stderr(predicate::str::contains("--dry-run"));
}

#[test]
fn publish_rejects_output_dir_with_registry_dir() {
    let dir = TempDir::new().unwrap();
    let pkg_root = dir.path().join("pkg");
    write_simple_package(&pkg_root);
    let registry = dir.path().join("registry");
    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(pkg_root.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .arg("--output-dir")
        .arg(dir.path().join("dist"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("--output-dir"))
        .stderr(predicate::str::contains("--registry-dir"));
}

#[test]
fn path_dependency_publish_fails_clearly() {
    let dir = TempDir::new().unwrap();
    let pkg_root = dir.path().join("pkg");
    assert_fs::fixture::ChildPath::new(pkg_root.join("cabin.toml"))
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
local = { path = "../local" }
"#,
        )
        .unwrap();
    let registry = dir.path().join("registry");
    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(pkg_root.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .failure()
        .stderr(predicate::str::contains("path dependencies"));
}

#[test]
fn workspace_root_publish_fails_clearly() {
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
    let registry = dir.path().join("registry");
    // `cabin publish` against a workspace root must refuse
    // without a single `--package <name>` selection.
    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .failure()
        .stderr(predicate::str::contains("--package <name>"));
}

fn publish_simple_package(dir: &Path) -> std::path::PathBuf {
    let pkg_root = dir.join("pkg");
    write_simple_package(&pkg_root);
    let registry = dir.join("registry");
    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(pkg_root.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .success();
    registry
}

#[test]
fn published_registry_can_be_resolved() {
    let dir = TempDir::new().unwrap();
    let registry = publish_simple_package(dir.path());
    write_app_using_scoped_fmt(dir.path(), None);

    let value = run_json(
        cabin()
            .args(["resolve", "--manifest-path"])
            .arg(dir.path().join("app/cabin.toml"))
            .arg("--index-path")
            .arg(&registry)
            .args(["--format", "json"]),
    );
    let names: Vec<&str> = value["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"fmtlib/fmt"),
        "fmtlib/fmt missing from resolve: {names:?}"
    );
}

/// Resolution reads only the documents its dependencies reach: damage
/// to a package nothing depends on does not fail it, while the same
/// damage to a required document does.
#[test]
fn resolution_reads_only_the_documents_it_needs() {
    let dir = TempDir::new().unwrap();
    let registry = publish_simple_package(dir.path());
    write_app_using_scoped_fmt(dir.path(), None);
    let resolve = || {
        let mut cmd = cabin();
        cmd.args(["resolve", "--manifest-path"])
            .arg(dir.path().join("app/cabin.toml"))
            .arg("--index-path")
            .arg(&registry);
        cmd
    };
    fs::write(registry.join("packages/unrelated.json"), "{ not json").unwrap();
    resolve().assert().success();
    fs::write(registry.join("packages/fmtlib/fmt.json"), "{ not json").unwrap();
    resolve()
        .assert()
        .failure()
        .stderr(predicate::str::contains("failed to load index"));
}

/// A damaged package index names the entry once and shows each cause
/// once: an entry that cannot be read, a version that is not SemVer, and a
/// dependency requirement that is not SemVer.
#[test]
fn index_errors_show_each_cause_once() {
    let dir = TempDir::new().unwrap();
    let registry = publish_simple_package(dir.path());
    write_app_using_scoped_fmt(dir.path(), None);
    let entry_path = registry.join("packages/fmtlib/fmt.json");
    let original: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&entry_path).unwrap()).unwrap();
    let mut bad_version = original.clone();
    let version = bad_version["versions"]["10.2.1"].take();
    bad_version["versions"] = serde_json::json!({ "10.x": version });
    let mut bad_requirement = original;
    bad_requirement["versions"]["10.2.1"]["dependencies"] =
        serde_json::json!({ "acme/zlib": "bad!!" });

    let semver_cause = |err: semver::Error| err.to_string().replace(' ', "");
    let cases = [
        (None, "(oserror".to_owned()),
        (
            Some(bad_version),
            semver_cause(semver::Version::parse("10.x").unwrap_err()),
        ),
        (
            Some(bad_requirement),
            semver_cause(semver::VersionReq::parse("bad!!").unwrap_err()),
        ),
    ];
    for (document, cause) in cases {
        fs::remove_dir_all(&entry_path).ok();
        fs::remove_file(&entry_path).ok();
        match document {
            Some(document) => fs::write(&entry_path, document.to_string()).unwrap(),
            // A directory in place of the entry fails the read on every platform.
            None => fs::create_dir(&entry_path).unwrap(),
        }
        let assertion = cabin()
            .args(["resolve", "--manifest-path"])
            .arg(dir.path().join("app/cabin.toml"))
            .arg("--index-path")
            .arg(&registry)
            .assert()
            .failure()
            .stdout("");
        let stderr = stderr_with_wrapping_joined(&assertion);
        assert_eq!(stderr.matches(&cause).count(), 1, "{cause}: {stderr}");
    }
}

/// A failure of the file-registry layer shows its cause once on the path
/// that renders the error chain (`publish`).
#[test]
fn registry_io_error_shows_its_cause_once() {
    let dir = TempDir::new().unwrap();
    let pkg_root = dir.path().join("pkg");
    write_simple_package(&pkg_root);
    let registry = dir.path().join("registry");
    // A directory where the registry config file belongs fails its write on
    // every platform.
    fs::create_dir_all(registry.join("config.json")).unwrap();

    let assertion = cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(pkg_root.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .failure()
        .stdout("");
    let stderr = stderr_with_wrapping_joined(&assertion);
    assert_eq!(stderr.matches("(oserror").count(), 1, "{stderr}");
}

/// A cache failure while fetching an archive shows its cause once.
#[test]
fn fetch_cache_io_error_shows_its_cause_once() {
    let dir = TempDir::new().unwrap();
    let registry = publish_simple_package(dir.path());
    write_app_using_scoped_fmt(dir.path(), None);
    let entry: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(registry.join("packages/fmtlib/fmt.json")).unwrap(),
    )
    .unwrap();
    let version = &entry["versions"]["10.2.1"];
    let revision = version["revision"].as_str().unwrap();
    let checksum = version["revisions"][revision]["checksum"].as_str().unwrap();
    let hex = checksum.strip_prefix("sha256:").unwrap();
    let cache = dir.path().join("cache");
    // A directory where the archive's lock file belongs is refused on every
    // platform.
    fs::create_dir_all(cache.join(format!("archives/sha256/{hex}.zip.lock"))).unwrap();

    let assertion = cabin()
        .args(["fetch", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(&registry)
        .arg("--cache-dir")
        .arg(&cache)
        .assert()
        .failure();
    let stderr = stderr_with_wrapping_joined(&assertion);
    assert_eq!(stderr.matches("isnotaregularfile").count(), 1, "{stderr}");
}

#[test]
fn published_registry_can_be_fetched() {
    let dir = TempDir::new().unwrap();
    let registry = publish_simple_package(dir.path());
    write_app_using_scoped_fmt(dir.path(), None);

    let cache = dir.path().join("cache");
    cabin()
        .args(["fetch", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(&registry)
        .arg("--cache-dir")
        .arg(&cache)
        .assert()
        .success();
    let sources = cache.join("sources/sha256");
    let mut found_cabin_toml = false;
    for entry in fs::read_dir(&sources).unwrap() {
        let entry = entry.unwrap();
        if entry.path().join("cabin.toml").is_file() {
            found_cabin_toml = true;
            break;
        }
    }
    assert!(
        found_cabin_toml,
        "expected an extracted cabin.toml in cache"
    );
}

#[test]
fn published_registry_can_be_built() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let registry = publish_simple_package(dir.path());
    let app_main = "#include \"fmt.h\"\nint main() { say_hello(); return 0; }\n";
    write_app_using_scoped_fmt(dir.path(), Some(app_main));

    let cache = dir.path().join("cache");
    let build_dir = dir.path().join("build");
    cabin()
        .args(["build", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(&registry)
        .arg("--cache-dir")
        .arg(&cache)
        .arg("--build-dir")
        .arg(&build_dir)
        .assert()
        .success();
    let exe = build_dir.join("dev/packages/app").join(host_exe("app"));
    assert!(exe.is_file());
    let output = std::process::Command::new(&exe).output().unwrap();
    assert!(String::from_utf8_lossy(&output.stdout).contains("hello from fmt"));
}

/// A registry dependency's `[target.'cfg(...)'.interface-defines]`
/// lists survive publishing and reach its consumer's C and C++ compiles
/// on the platforms their conditions match, and only there.
#[test]
fn a_registry_dependency_defines_for_its_consumers_per_platform() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let root = assert_fs::fixture::ChildPath::new(dir.path());
    root.child("plat/cabin.toml")
        .write_str(
            r#"[package]
name = "acme/plat"
version = "1.0.0"
license = "MIT"
c-standard = "c11"

[target.plat]
type = "header-only"
include-dirs = ["include"]
interface-c-standard = "c99"
interface-defines = ["PLAT_API", "PLAT_KIND=0"]

[target.'cfg(family = "windows")'.interface-defines]
plat = ["PLAT_KIND=1"]

[target.'cfg(not(family = "windows"))'.interface-defines]
plat = ["PLAT_KIND=2"]
"#,
        )
        .unwrap();
    root.child("plat/include/plat.h")
        .write_str(
            r#"#if !defined(PLAT_API) || PLAT_KIND == 0
#error "expected PLAT_API and the platform's PLAT_KIND"
#endif
#if PLAT_KIND == 1
#define PLAT_NAME "windows"
#else
#define PLAT_NAME "elsewhere"
#endif
"#,
        )
        .unwrap();
    let registry = dir.path().join("registry");
    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(dir.path().join("plat/cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .success();
    root.child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[dependencies]
"acme/plat" = "=1.0.0"

[target.app]
type = "executable"
sources = ["src/main.c", "src/name.cc"]
deps = ["acme/plat"]
"#,
        )
        .unwrap();
    root.child("app/src/main.c")
        .write_str(
            r#"#include <stdio.h>
#include <plat.h>
const char *cxx_name(void);
int main(void) { printf("%s %s\n", PLAT_NAME, cxx_name()); return 0; }
"#,
        )
        .unwrap();
    root.child("app/src/name.cc")
        .write_str("#include <plat.h>\nextern \"C\" const char *cxx_name() { return PLAT_NAME; }\n")
        .unwrap();

    let build_dir = dir.path().join("build");
    cabin()
        .args(["build", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(&registry)
        .arg("--cache-dir")
        .arg(dir.path().join("cache"))
        .arg("--build-dir")
        .arg(&build_dir)
        .assert()
        .success();
    let kind = if cfg!(windows) {
        "PLAT_KIND=1"
    } else {
        "PLAT_KIND=2"
    };
    let database: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(build_dir.join("dev/compile_commands.json")).unwrap(),
    )
    .unwrap();
    let entries = database.as_array().unwrap();
    assert_eq!(entries.len(), 2, "{database:#}");
    // The matching table's value replaces the unconditional one.
    for entry in entries {
        let defines: Vec<&str> = (entry["arguments"].as_array().unwrap().iter())
            .filter_map(|a| a.as_str()?.strip_prefix(['-', '/'])?.strip_prefix('D'))
            .filter(|define| define.starts_with("PLAT_"))
            .collect();
        assert_eq!(defines, ["PLAT_API", kind], "{entry}");
    }
    let exe = build_dir.join("dev/packages/app").join(host_exe("app"));
    let name = if cfg!(windows) {
        "windows"
    } else {
        "elsewhere"
    };
    Command::new(&exe)
        .assert()
        .success()
        .stdout(predicate::str::diff(format!("{name} {name}")).trim());
}

/// The strict reload after the artifact pipeline must not require a
/// dormant patch's versioned deps either: an ordinary registry
/// dependency plus an unused patch whose fork declares its own
/// versioned dep builds cleanly.
#[test]
fn build_with_registry_dep_tolerates_dormant_patch() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let registry = publish_simple_package(dir.path());
    assert_fs::fixture::ChildPath::new(dir.path().join("app/cabin.toml"))
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
"fmtlib/fmt" = ">=10.0.0 <11.0.0"

[patch]
ghost = { path = "../ghost-fork" }

[target.app]
type = "executable"
sources = ["src/main.cc"]
deps = ["fmtlib/fmt"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/src/main.cc"))
        .write_str("#include \"fmt.h\"\nint main() { say_hello(); return 0; }\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("ghost-fork/cabin.toml"))
        .write_str(
            r#"[package]
name = "ghost"
version = "1.0.0"
cxx-standard = "c++17"

[dependencies]
absent = ">=1"

[target.ghost]
type = "library"
sources = ["src/ghost.cc"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("ghost-fork/src/ghost.cc"))
        .write_str("void g() {}\n")
        .unwrap();
    let cache = dir.path().join("cache");
    let build_dir = dir.path().join("build");
    cabin()
        .args(["build", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(&registry)
        .arg("--cache-dir")
        .arg(&cache)
        .arg("--build-dir")
        .arg(&build_dir)
        .assert()
        .success();
    assert!(
        build_dir
            .join("dev/packages/app")
            .join(host_exe("app"))
            .is_file()
    );
}

/// One `cabin publish` invocation covers several packages: each
/// `--manifest-path` publishes into the same registry (the argv-order
/// guarantee is pinned on the remote path, where the wire records
/// it).
#[test]
fn multiple_manifest_paths_publish_each_package() {
    let dir = TempDir::new().unwrap();
    let first = dir.path().join("first");
    write_simple_package(&first);
    let second = dir.path().join("second");
    assert_fs::fixture::ChildPath::new(second.join("cabin.toml"))
        .write_str(
            r#"[package]
name = "acme/consumer"
version = "0.2.0"
license = "MIT"

[dependencies]
"fmtlib/fmt" = "=10.2.1"
"#,
        )
        .unwrap();
    let registry = dir.path().join("registry");

    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(first.join("cabin.toml"))
        .arg("--manifest-path")
        .arg(second.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .success();

    assert!(registry.join("packages/fmtlib/fmt.json").is_file());
    assert!(registry.join("packages/acme/consumer.json").is_file());
}

/// `--format json` emits one JSON object per package, one per line
/// (JSON Lines), in the order given: a machine consumer reads each
/// receipt as it lands, and a mid-batch failure cannot leave a larger
/// document unclosed.
#[test]
fn a_batch_json_publish_emits_one_json_object_per_line() {
    let dir = TempDir::new().unwrap();
    let first = dir.path().join("first");
    write_simple_package(&first);
    let second = dir.path().join("second");
    assert_fs::fixture::ChildPath::new(second.join("cabin.toml"))
        .write_str(
            r#"[package]
name = "acme/consumer"
version = "0.2.0"
license = "MIT"

[dependencies]
"fmtlib/fmt" = "=10.2.1"
"#,
        )
        .unwrap();
    let registry = dir.path().join("registry");

    let assertion = cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(first.join("cabin.toml"))
        .arg("--manifest-path")
        .arg(second.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .args(["--format", "json"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout).to_string();
    let names: Vec<String> = stdout
        .lines()
        .map(|line| {
            let value: serde_json::Value = serde_json::from_str(line)
                .unwrap_or_else(|_| panic!("line should be one JSON object: {line}"));
            value["name"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(names, ["fmtlib/fmt", "acme/consumer"], "in: {stdout}");
}

/// Distinct package names can flatten to one artifact stem
/// (`a-b/c` and `a/b-c`), and a staging-only batch shares one
/// `--output-dir`: the collision fails closed on the second member
/// (nothing is clobbered), naming the member via the batch context.
/// Stem-colliding same-version packages need separate invocations
/// with separate output directories.
#[test]
fn a_batch_dist_stem_collision_fails_closed_on_the_second_member() {
    let dir = TempDir::new().unwrap();
    for (root, name) in [("first", "a-b/c"), ("second", "a/b-c")] {
        let root = dir.path().join(root);
        assert_fs::fixture::ChildPath::new(root.join("cabin.toml"))
            .write_str(&format!(
                r#"[package]
name = "{name}"
version = "1.0.0"
license = "MIT"

[target.demo]
type = "library"
sources = ["src/demo.c"]
c-standard = "c11"
"#
            ))
            .unwrap();
        assert_fs::fixture::ChildPath::new(root.join("src/demo.c"))
            .write_str("int demo(void) { return 0; }\n")
            .unwrap();
    }
    let assertion = cabin()
        .args(["publish", "--no-verify", "--dry-run", "--manifest-path"])
        .arg(dir.path().join("first/cabin.toml"))
        .arg("--manifest-path")
        .arg(dir.path().join("second/cabin.toml"))
        .arg("--output-dir")
        .arg(dir.path().join("dist"))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(
        crate::standard_compat::flat_contains(&stderr, "dry-running") && stderr.contains("second"),
        "expected the second member named in: {stderr}"
    );
    assert!(
        crate::standard_compat::flat_contains(&stderr, "already exists"),
        "expected the fail-closed refusal in: {stderr}"
    );
}

/// A manifest that fails to resolve stops the batch before any work:
/// every path is parsed and selected up front, so a broken manifest
/// anywhere leaves the registry untouched.  (On this local
/// `--registry-dir` flow, later per-package staging failures are not
/// all-or-nothing - the remote flow is the one that stages everything
/// before its first upload.)
#[test]
fn a_bad_manifest_fails_the_batch_before_any_publish() {
    let dir = TempDir::new().unwrap();
    let good = dir.path().join("good");
    write_simple_package(&good);
    let bad = dir.path().join("bad");
    assert_fs::fixture::ChildPath::new(bad.join("cabin.toml"))
        .write_str("not a manifest at all")
        .unwrap();
    let registry = dir.path().join("registry");

    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(good.join("cabin.toml"))
        .arg("--manifest-path")
        .arg(bad.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .failure();

    assert!(
        !registry.join("packages/fmtlib/fmt.json").exists(),
        "nothing may publish when any manifest in the batch fails to stage"
    );
}

/// `--manifest-path-file` names a batch as repeated `--manifest-path`
/// does, one path a line with a byte order mark, CRLF endings and
/// empty lines allowed and relative paths read from the current
/// directory; a file that names
/// none is refused rather than falling back to the current directory's
/// manifest.
#[test]
fn a_manifest_path_file_names_a_batch() {
    let dir = TempDir::new().unwrap();
    write_simple_package(&dir.path().join("fmt"));
    write_standards_package(&dir.path().join("demo"));
    let list = dir.path().join("batch.txt");
    fs::write(&list, "\u{feff}fmt/cabin.toml\r\n\r\ndemo/cabin.toml\r\n").unwrap();
    let registry = dir.path().join("registry");

    cabin()
        .current_dir(dir.path())
        .args(["publish", "--no-verify", "--manifest-path-file"])
        .arg(&list)
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .success();
    assert!(registry.join("packages/fmtlib/fmt.json").is_file());
    assert!(registry.join("packages/acme/demo.json").is_file());

    fs::write(&list, "\n").unwrap();
    cabin()
        .current_dir(dir.path())
        .args(["publish", "--no-verify", "--manifest-path-file"])
        .arg(&list)
        .arg("--registry-dir")
        .arg(dir.path().join("other"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("names no manifest path"));
}

/// Repeated `--manifest-path` names an explicit batch; combining it
/// with `--package` is contradictory and refused.
#[test]
fn multiple_manifest_paths_refuse_package_selection() {
    let dir = TempDir::new().unwrap();
    let first = dir.path().join("first");
    write_simple_package(&first);
    let second = dir.path().join("second");
    write_simple_package(&second);

    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(first.join("cabin.toml"))
        .arg("--manifest-path")
        .arg(second.join("cabin.toml"))
        .args(["--package", "fmtlib/fmt", "--registry-dir"])
        .arg(dir.path().join("registry"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("--manifest-path"));
}
