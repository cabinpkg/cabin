use super::*;
use std::collections::BTreeSet;

fn write_simple_package(root: &Path) {
    assert_fs::fixture::ChildPath::new(root.join("cabin.toml"))
        .write_str(
            r#"[package]
name = "fmt"
version = "10.2.1"
cxx-standard = "c++17"

[target.fmt]
type = "library"
sources = ["src/fmt.cc"]
include-dirs = ["include"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join("include/example.h"))
        .write_str("#pragma once\nvoid say_hello();\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join("src/fmt.cc"))
        .write_str("#include \"example.h\"\nvoid say_hello() {}\n")
        .unwrap();
}

/// Same sources as [`write_simple_package`], but with a scoped package
/// name so `cabin publish` accepts it: the registry rejects bare names.
/// The staged artifacts flatten the scope into `acme-fmt-10.2.1.*`.
fn write_scoped_package(root: &Path) {
    write_simple_package(root);
    assert_fs::fixture::ChildPath::new(root.join("cabin.toml"))
        .write_str(
            r#"[package]
name = "acme/fmt"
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
}

fn read_archive_entries(archive: &Path) -> BTreeSet<String> {
    let f = fs::File::open(archive).unwrap();
    let mut zip = zip::ZipArchive::new(f).unwrap();
    let mut out = BTreeSet::new();
    for i in 0..zip.len() {
        out.insert(zip.by_index(i).unwrap().name().unwrap().into_owned());
    }
    out
}

/// The archive takes every file of the package directory, also a secret
/// that git ignores, so both commands that write one say so.
#[test]
fn packaging_warns_about_files_that_git_ignores() {
    let dir = TempDir::new().unwrap();
    let package = dir.path().join("fmt");
    write_scoped_package(&package);
    fs::create_dir(dir.path().join(".git")).unwrap();
    fs::write(dir.path().join(".gitignore"), ".env\n").unwrap();
    fs::write(package.join(".env"), "secret\n").unwrap();
    let run = |args: &[&str]| cabin().current_dir(&package).args(args).assert().success();
    let stderr = stderr_with_wrapping_joined(&run(&["package", "--output-dir", "../one"]));
    let one = "thearchiveof`acme/fmt10.2.1`holdsfilesthatgitignores:.env;";
    assert!(stderr.contains(one), "{stderr}");

    fs::create_dir(package.join("keys")).unwrap();
    fs::write(package.join("keys/.gitignore"), "*.key\n!public.key\n").unwrap();
    for key in ["a", "b", "c", "d", "e", "f", "public"] {
        fs::write(package.join(format!("keys/{key}.key")), "secret\n").unwrap();
    }
    let named = ":.env,keys/a.key,keys/b.key,keys/c.key,keys/d.key,and2more;";
    let publish = ["publish", "--dry-run", "--no-verify"];
    for args in [&["package"][..], &publish] {
        let stderr = stderr_with_wrapping_joined(&run(args));
        assert!(stderr.contains(named), "{stderr}");
    }
    let archived = read_archive_entries(&package.join("dist/acme-fmt-10.2.1.zip"));
    assert!(archived.contains("keys/a.key"), "{archived:?}");

    // A link to the manifest packages the directory that it leads to.
    #[cfg(unix)]
    {
        let link = TempDir::new().unwrap();
        std::os::unix::fs::symlink(package.join("cabin.toml"), link.path().join("cabin.toml"))
            .unwrap();
        let linked = cabin().current_dir(&link).arg("package").assert().success();
        let stderr = stderr_with_wrapping_joined(&linked);
        assert!(stderr.contains(named), "{stderr}");
    }

    // Also when the archive cannot join the older metadata beside it.
    fs::remove_file(package.join("dist/acme-fmt-10.2.1.zip")).unwrap();
    fs::write(package.join("dist/acme-fmt-10.2.1.json"), "{}").unwrap();
    let failed = cabin()
        .current_dir(&package)
        .arg("package")
        .assert()
        .failure();
    let stderr = stderr_with_wrapping_joined(&failed);
    assert!(stderr.contains(named), "{stderr}");

    // A manifest that lists its files means them.
    let manifest = fs::read_to_string(package.join("cabin.toml")).unwrap();
    fs::write(
        package.join("cabin.toml"),
        manifest.replace(
            "license = \"MIT\"\n",
            "license = \"MIT\"\ninclude = [\"include\", \"src\", \"keys\"]\n",
        ),
    )
    .unwrap();
    fs::remove_dir_all(package.join("dist")).unwrap();
    for args in [&["package"][..], &publish] {
        run(args).stderr(predicate::str::contains("git ignores").not());
    }
}

#[test]
fn package_display_matches_metadata_and_references_only_shipped_files() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo/text"
version = "2.0.0"
license = "MIT AND LicenseRef-Extra"
description = "Decode UTF-8 text — café examples included."
repository = "https://EXAMPLE.org/code/text"
homepage = "https://example.org"
documentation = "https://example.org/docs/text/"
readme = "README.md"
license-file = "LICENSES/extra.txt"
keywords = ["utf-8", "C++", "text"]
include = ["include", "LICENSES", "NOTICE", "README.md"]
interface-cxx-standard = "c++17"

[target.text]
type = "header-only"
include-dirs = ["include"]
"#,
        )
        .unwrap();
    dir.child("include/text.hpp")
        .write_str("#pragma once\n")
        .unwrap();
    dir.child("README.md").write_str("# Text\n").unwrap();
    dir.child("LICENSES/extra.txt")
        .write_str("Extra terms\n")
        .unwrap();
    dir.child("NOTICE")
        .write_str("Additional credits\n")
        .unwrap();
    dir.child("other.txt").write_str("Unselected\n").unwrap();

    let local = run_json(cabin().current_dir(dir.path()).arg("metadata"));
    cabin()
        .current_dir(dir.path())
        .arg("package")
        .assert()
        .success();
    let staged: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.path().join("dist/demo-text-2.0.0.json")).unwrap())
            .unwrap();
    let expected = serde_json::json!({
        "description": "Decode UTF-8 text — café examples included.",
        "repository": "https://example.org/code/text",
        "homepage": "https://example.org/",
        "documentation": "https://example.org/docs/text/",
        "readme": "README.md",
        "license-file": "LICENSES/extra.txt",
        "keywords": ["utf-8", "C++", "text"]
    });
    for (field, value) in expected.as_object().unwrap() {
        assert_eq!(&local["packages"][0][field], value, "{field}");
        assert_eq!(&staged[field], value, "{field}");
    }
    let file = fs::File::open(dir.path().join("dist/demo-text-2.0.0.zip")).unwrap();
    let mut zip = zip::ZipArchive::new(file).unwrap();
    for path in ["README.md", "LICENSES/extra.txt", "NOTICE"] {
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut zip.by_name(path).unwrap(), &mut bytes).unwrap();
        assert_eq!(bytes, fs::read(dir.path().join(path)).unwrap());
    }
    assert!(zip.by_name("other.txt").is_err());
}

#[test]
fn package_creates_archive_and_metadata() {
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    let dist = dir.path().join("dist");
    cabin()
        .args(["package", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--output-dir")
        .arg(&dist)
        .assert()
        .success();

    let archive = dist.join("fmt-10.2.1.zip");
    let metadata = dist.join("fmt-10.2.1.json");
    assert!(archive.is_file(), "archive missing: {archive:?}");
    assert!(metadata.is_file(), "metadata missing: {metadata:?}");

    let body = fs::read_to_string(&metadata).unwrap();
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["schema"], 1);
    assert_eq!(value["name"], "fmt");
    assert_eq!(value["version"], "10.2.1");
    assert_eq!(value["yanked"], false);
    for field in [
        "description",
        "repository",
        "homepage",
        "documentation",
        "readme",
        "license-file",
        "keywords",
    ] {
        assert!(value.get(field).is_none(), "{field}");
    }
    let checksum = value["checksum"].as_str().unwrap();
    assert!(checksum.starts_with("sha256:"));
    assert_eq!(value["source"]["type"], "archive");
    assert_eq!(value["source"]["format"], "zip");
    // The canonical source path embeds the packaging revision (the
    // checksum's 16-hex prefix), derived from the archive bytes.
    let revision = &checksum["sha256:".len()..][..16];
    assert!(
        value["source"]["path"]
            .as_str()
            .unwrap()
            .ends_with(&format!("fmt-10.2.1-{revision}.zip"))
    );
}

#[test]
fn package_metadata_preserves_manifest_compiler_wrapper_setting() {
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    let manifest_path = dir.path().join("cabin.toml");
    let mut manifest = fs::read_to_string(&manifest_path).unwrap();
    manifest.push_str(
        r#"
[build]
compiler-wrapper = "ccache"
"#,
    );
    assert_fs::fixture::ChildPath::new(&manifest_path)
        .write_str(&manifest)
        .unwrap();
    let dist = dir.path().join("dist");
    cabin()
        .args(["package", "--manifest-path"])
        .arg(&manifest_path)
        .arg("--output-dir")
        .arg(&dist)
        .assert()
        .success();

    let body = fs::read_to_string(dist.join("fmt-10.2.1.json")).unwrap();
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        value["compiler_wrapper"],
        serde_json::json!({"kind": "use", "wrapper": "ccache"})
    );
}

#[test]
fn package_json_format_emits_machine_readable_summary() {
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    let dist = dir.path().join("dist");
    let value = run_json(
        cabin()
            .args(["package", "--manifest-path"])
            .arg(dir.path().join("cabin.toml"))
            .arg("--output-dir")
            .arg(&dist)
            .args(["--format", "json"]),
    );
    assert_eq!(value["name"], "fmt");
    assert_eq!(value["version"], "10.2.1");
    assert!(
        value["archive_path"]
            .as_str()
            .unwrap()
            .ends_with("fmt-10.2.1.zip")
    );
    assert!(
        value["metadata_path"]
            .as_str()
            .unwrap()
            .ends_with("fmt-10.2.1.json")
    );
    assert!(value["checksum"].as_str().unwrap().starts_with("sha256:"));
}

#[test]
fn package_excludes_generated_and_vcs_files() {
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    dir.child(".git/config").write_str("leak-this").unwrap();
    dir.child("build/build.ninja")
        .write_str("leak-this")
        .unwrap();
    dir.child("dist/old.zip").write_str("leak-this").unwrap();
    dir.child(".cabin/cache/x").write_str("leak-this").unwrap();
    dir.child("node_modules/foo/x")
        .write_str("leak-this")
        .unwrap();
    dir.child("compile_commands.json")
        .write_str("leak-this")
        .unwrap();
    dir.child("cabin.lock").write_str("leak-this").unwrap();
    dir.child("build.ninja").write_str("leak-this").unwrap();

    let dist = dir.path().join("artifact-out");
    cabin()
        .args(["package", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--output-dir")
        .arg(&dist)
        .assert()
        .success();

    let entries = read_archive_entries(&dist.join("fmt-10.2.1.zip"));
    assert!(entries.contains("cabin.toml"));
    assert!(entries.contains("src/fmt.cc"));
    assert!(entries.contains("include/example.h"));
    for forbidden in &[
        ".git/config",
        "build/build.ninja",
        "dist/old.zip",
        ".cabin/cache/x",
        "node_modules/foo/x",
        "compile_commands.json",
        "cabin.lock",
        "build.ninja",
    ] {
        assert!(
            !entries.iter().any(|e| e == forbidden),
            "archive leaked {forbidden}: {entries:?}"
        );
    }
}

#[test]
fn package_excludes_in_tree_custom_output_dir() {
    // An --output-dir inside the package tree and not in
    // `EXCLUDED_DIR_NAMES` must be skipped during staging.
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    let out = dir.path().join("myoutput");
    cabin()
        .args(["package", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--output-dir")
        .arg(&out)
        .assert()
        .success();
    // Staging `myoutput/` would embed the first run's archive, so
    // the idempotent rewrite would refuse the differing bytes.
    cabin()
        .args(["package", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--output-dir")
        .arg(&out)
        .assert()
        .success();
    let entries = read_archive_entries(&out.join("fmt-10.2.1.zip"));
    assert!(entries.contains("cabin.toml"));
    assert!(entries.contains("src/fmt.cc"));
    assert!(
        !entries.iter().any(|e| e.starts_with("myoutput/")),
        "custom output dir leaked into archive: {entries:?}"
    );
}

#[test]
fn package_rejects_output_dir_equal_to_package_root() {
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    let assertion = cabin()
        .args(["package", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--output-dir")
        .arg(dir.path())
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("equals the package source root"),
        "expected output_dir == package_root rejection, got: {stderr}"
    );
}

#[test]
fn package_is_byte_deterministic_across_runs() {
    // Identical packages in separate roots.  Each output dir lies
    // outside both roots, so neither archive can pick up a `dist-*/`.
    let dir = TempDir::new().unwrap();
    let pkg_a = dir.path().join("pkg-a");
    let pkg_b = dir.path().join("pkg-b");
    write_simple_package(&pkg_a);
    write_simple_package(&pkg_b);

    let dist_a = dir.path().join("dist-a");
    let dist_b = dir.path().join("dist-b");
    cabin()
        .args(["package", "--manifest-path"])
        .arg(pkg_a.join("cabin.toml"))
        .arg("--output-dir")
        .arg(&dist_a)
        .assert()
        .success();
    cabin()
        .args(["package", "--manifest-path"])
        .arg(pkg_b.join("cabin.toml"))
        .arg("--output-dir")
        .arg(&dist_b)
        .assert()
        .success();

    let bytes_a = fs::read(dist_a.join("fmt-10.2.1.zip")).unwrap();
    let bytes_b = fs::read(dist_b.join("fmt-10.2.1.zip")).unwrap();
    assert_eq!(bytes_a, bytes_b, "archives must be byte-identical");
}

#[test]
fn publish_dry_run_creates_archive_and_reports_no_registry_modified() {
    let dir = TempDir::new().unwrap();
    write_scoped_package(dir.path());
    let dist = dir.path().join("dist");
    let output = cabin()
        .args(["publish", "--no-verify", "--dry-run", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--output-dir")
        .arg(&dist)
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Publish dry-run"));
    assert!(stdout.contains("No registry was modified"));
    assert!(dist.join("acme-fmt-10.2.1.zip").is_file());
    assert!(dist.join("acme-fmt-10.2.1.json").is_file());
}

#[test]
fn publish_dry_run_json_format_is_valid_json() {
    let dir = TempDir::new().unwrap();
    write_scoped_package(dir.path());
    let dist = dir.path().join("dist");
    let value = run_json(
        cabin()
            .args(["publish", "--no-verify", "--dry-run", "--manifest-path"])
            .arg(dir.path().join("cabin.toml"))
            .arg("--output-dir")
            .arg(&dist)
            .args(["--format", "json"]),
    );
    assert_eq!(value["dry_run"], true);
    assert_eq!(value["registry_modified"], false);
    assert_eq!(value["name"], "acme/fmt");
    assert_eq!(value["version"], "10.2.1");
}

#[test]
fn publish_without_dry_run_fails_clearly() {
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("--dry-run"));
}

#[test]
fn package_with_path_dependency_fails_clearly() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
local = { path = "../local" }
"#,
        )
        .unwrap();
    cabin()
        .args(["package", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("path dependencies"));
}

#[test]
fn package_workspace_root_without_project_fails_clearly() {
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
    cabin()
        .args(["package", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("--package <name>"));
}

#[test]
fn package_overwrite_with_identical_bytes_succeeds() {
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    let dist = dir.path().join("dist");
    let package = || {
        cabin()
            .args(["package", "--manifest-path"])
            .arg(dir.path().join("cabin.toml"))
            .arg("--output-dir")
            .arg(&dist)
            .assert()
            .success()
            .stderr("")
            .get_output()
            .stdout
            .clone()
    };
    let first = package();
    // Second run with the same input must succeed silently: no
    // diagnostic, and the same report as the first run.
    assert_eq!(
        String::from_utf8(package()).unwrap(),
        String::from_utf8(first).unwrap()
    );
}

#[test]
fn package_overwrite_with_different_bytes_fails() {
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    let dist = dir.path().join("dist");
    cabin()
        .args(["package", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--output-dir")
        .arg(&dist)
        .assert()
        .success();
    assert_fs::fixture::ChildPath::new(dist.join("fmt-10.2.1.zip"))
        .write_binary(b"not the same bytes")
        .unwrap();
    cabin()
        .args(["package", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--output-dir")
        .arg(&dist)
        .assert()
        .failure()
        .stderr(predicate::str::contains("already exists"));
}

/// `[package.upstream]` provenance rides through `cabin package`
/// into the canonical metadata document in canonical normalized
/// form (the URL in its `url`-crate serialization).  The archive
/// contents are unchanged: provenance never adds archive entries,
/// and packaging never fetches the upstream URL (this test runs
/// fully offline against an unreachable host).
#[test]
fn package_metadata_preserves_upstream_provenance() {
    let sha = "9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23";
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    let manifest_path = dir.path().join("cabin.toml");
    let manifest = fs::read_to_string(&manifest_path).unwrap()
        + &format!(
            r#"
[package.upstream]
url = "https://upstream.invalid/fmt-10.2.1.tar.gz"
checksum = "sha256:{sha}"
format = "tar.gz"
strip-prefix = "fmt-10.2.1"

[[package.upstream.copy]]
from = "support/config.h.in"
to = "config.h"
"#
        );
    assert_fs::fixture::ChildPath::new(&manifest_path)
        .write_str(&manifest)
        .unwrap();
    let dist = dir.path().join("dist");
    cabin()
        .args(["package", "--manifest-path"])
        .arg(&manifest_path)
        .arg("--output-dir")
        .arg(&dist)
        .assert()
        .success();

    let body = fs::read_to_string(dist.join("fmt-10.2.1.json")).unwrap();
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        value["upstream"],
        serde_json::json!({
            "url": "https://upstream.invalid/fmt-10.2.1.tar.gz",
            "checksum": format!("sha256:{sha}"),
            "format": "tar.gz",
            "strip-prefix": "fmt-10.2.1",
            "copy": [{"from": "support/config.h.in", "to": "config.h"}],
        })
    );

    let entries = read_archive_entries(&dist.join("fmt-10.2.1.zip"));
    assert!(entries.contains("cabin.toml"));
    assert!(!entries.iter().any(|e| e.contains("config.h")));
}

/// Declared patch files ride through packaging: the metadata carries
/// the `patches` list and the archive ships the patch file itself.
#[test]
fn package_carries_declared_upstream_patches() {
    let sha = "9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23";
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    let manifest_path = dir.path().join("cabin.toml");
    let manifest = fs::read_to_string(&manifest_path).unwrap()
        + &format!(
            r#"
[package.upstream]
url = "https://upstream.invalid/fmt-10.2.1.tar.gz"
checksum = "sha256:{sha}"
format = "tar.gz"
patches = ["patches/0001-fix-msvc-build.patch"]
"#
        );
    assert_fs::fixture::ChildPath::new(&manifest_path)
        .write_str(&manifest)
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("patches/0001-fix-msvc-build.patch"))
        .write_str(
            r"--- a/src/fmt.cc
+++ b/src/fmt.cc
@@ -1,1 +1,1 @@
-x
+y
",
        )
        .unwrap();
    fs::create_dir(dir.path().join(".git")).unwrap();
    fs::write(dir.path().join(".gitignore"), "patches\n").unwrap();
    let dist = dir.path().join("dist");
    // No warning that git ignores the patch: the manifest asks for it.
    cabin()
        .args(["package", "--manifest-path"])
        .arg(&manifest_path)
        .arg("--output-dir")
        .arg(&dist)
        .assert()
        .success()
        .stderr("");

    let body = fs::read_to_string(dist.join("fmt-10.2.1.json")).unwrap();
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        value["upstream"]["patches"],
        serde_json::json!(["patches/0001-fix-msvc-build.patch"])
    );
    let entries = read_archive_entries(&dist.join("fmt-10.2.1.zip"));
    assert!(entries.contains("patches/0001-fix-msvc-build.patch"));
}

/// A declared patch file absent from the package tree fails staging
/// before anything is written.
#[test]
fn package_rejects_a_missing_declared_patch_file() {
    let sha = "9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23";
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    let manifest_path = dir.path().join("cabin.toml");
    let manifest = fs::read_to_string(&manifest_path).unwrap()
        + &format!(
            r#"
[package.upstream]
url = "https://upstream.invalid/fmt-10.2.1.tar.gz"
checksum = "sha256:{sha}"
format = "tar.gz"
patches = ["patches/0001-fix-msvc-build.patch"]
"#
        );
    assert_fs::fixture::ChildPath::new(&manifest_path)
        .write_str(&manifest)
        .unwrap();
    let dist = dir.path().join("dist");
    cabin()
        .args(["package", "--manifest-path"])
        .arg(&manifest_path)
        .arg("--output-dir")
        .arg(&dist)
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "patches/0001-fix-msvc-build.patch",
        ));
    assert!(!dist.exists(), "nothing staged on a rejected manifest");
}

/// An invalid `[package.upstream]` declaration fails `cabin package`
/// with the manifest diagnostic, before anything is staged.
#[test]
fn package_rejects_invalid_upstream_declaration() {
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    let manifest_path = dir.path().join("cabin.toml");
    let mut manifest = fs::read_to_string(&manifest_path).unwrap();
    manifest.push_str(
        r#"
[package.upstream]
url = "http://upstream.invalid/fmt.tar.gz"
checksum = "sha256:9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23"
format = "tar.gz"
"#,
    );
    assert_fs::fixture::ChildPath::new(&manifest_path)
        .write_str(&manifest)
        .unwrap();
    let dist = dir.path().join("dist");
    cabin()
        .args(["package", "--manifest-path"])
        .arg(&manifest_path)
        .arg("--output-dir")
        .arg(&dist)
        .assert()
        .failure()
        .stderr(predicates::str::contains("https"));
    assert!(!dist.exists(), "nothing staged on a rejected manifest");
}

/// `PackageError::Io` and `PublishError::RecordIo` show the OS error
/// once, not once in the wrapper and again as its source.
#[test]
fn package_io_errors_show_each_cause_once() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_scoped_package(dir.path());
    let manifest = dir.path().join("cabin.toml");
    let not_a_directory = dir.path().join("file");
    fs::write(&not_a_directory, "").unwrap();

    let assertion = cabin()
        .args(["package", "--manifest-path"])
        .arg(&manifest)
        .arg("--output-dir")
        .arg(&not_a_directory)
        .assert()
        .failure()
        .stdout("");
    let stderr = stderr_with_wrapping_joined(&assertion);
    assert_eq!(stderr.matches("(oserror").count(), 1, "{stderr}");

    let assertion = cabin()
        .args(["publish", "--dry-run", "--manifest-path"])
        .arg(&manifest)
        .arg("--output-dir")
        .arg(dir.path().join("dist"))
        .arg("--record")
        .arg(dir.path().join("missing/record.json"))
        .assert()
        .failure();
    let stderr = stderr_with_wrapping_joined(&assertion);
    assert!(stderr.contains("verificationrecord"), "{stderr}");
    assert_eq!(stderr.matches("(oserror").count(), 1, "{stderr}");
}

/// `ScaffoldError::Io` shows the OS error once, not once in the
/// wrapper and again as its source.
#[test]
fn init_io_errors_show_each_cause_once() {
    let dir = TempDir::new().unwrap();
    // `init` creates `src/`; a file of that name makes it fail.
    fs::write(dir.path().join("src"), "").unwrap();
    let assertion = cabin()
        .current_dir(dir.path())
        .args(["init", "--name", "hello"])
        .assert()
        .failure()
        .stdout("")
        .stderr(predicate::str::starts_with("error: "));
    let stderr = stderr_with_wrapping_joined(&assertion);
    assert_eq!(stderr.matches("(oserror").count(), 1, "{stderr}");
}

#[cfg(unix)]
#[test]
fn a_symlinked_default_dist_is_used_only_when_named() {
    let dir = TempDir::new().unwrap();
    let elsewhere = dir.path().join("elsewhere");
    let package = dir.path().join("package");
    fs::create_dir_all(&elsewhere).unwrap();
    write_scoped_package(&package);
    // With an `include` list the archive walk never reaches `dist`.
    let manifest = fs::read_to_string(package.join("cabin.toml")).unwrap();
    fs::write(
        package.join("cabin.toml"),
        manifest.replace(
            "license = \"MIT\"\n",
            "license = \"MIT\"\ninclude = [\"include\", \"src\"]\n",
        ),
    )
    .unwrap();
    std::os::unix::fs::symlink(&elsewhere, package.join("dist")).unwrap();

    for args in [&["package"][..], &["publish", "--dry-run", "--no-verify"]] {
        cabin()
            .args(args)
            .current_dir(&package)
            .assert()
            .failure()
            .stderr(predicate::str::contains("the default output directory"));
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0, "{args:?}");
    }

    // Named, the link is the user's choice.
    cabin()
        .args(["package", "--output-dir", "dist"])
        .current_dir(&package)
        .assert()
        .success();
    assert!(elsewhere.join("acme-fmt-10.2.1.zip").is_file());
}
