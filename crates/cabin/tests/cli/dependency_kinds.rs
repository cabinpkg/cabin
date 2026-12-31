//! End-to-end coverage for the dependency-kind feature: every
//! kind shows up in `cabin metadata` and in the package document,
//! and ordinary resolution leaves dev deps out.

use super::*;

/// Single-package manifest declaring a dependency of every kind.
const MIXED_KINDS_MANIFEST: &str = r#"[package]
name = "demo"
version = "0.1.0"

[dependencies]
fmt = ">=10"
asio = "^1.30"

[dev-dependencies]
gtest = "^1.14"

[build-dependencies]
codegen = "^3"
"#;

/// Find a dep entry on a `cabin metadata` package view by
/// `(name, dependency_kind)`.
fn dep_entry<'a>(package: &'a serde_json::Value, name: &str, kind: &str) -> &'a serde_json::Value {
    package["dependencies"]
        .as_array()
        .expect("dependencies array")
        .iter()
        .find(|d| d["name"] == name && d["dependency_kind"] == kind)
        .unwrap_or_else(|| panic!("dep {name:?} of kind {kind:?} not found in {package}"))
}

#[test]
fn metadata_reports_interface_standard_overrides_per_dependency_kind() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[dependencies]
"demo/codec" = { version = "^1", ignore-interface-standard = true }
"demo/text" = "^2"

[dev-dependencies]
"demo/codec" = { version = "^1", ignore-interface-standard = false }
"demo/text" = { version = "^2", ignore-interface-standard = true }
"#,
        )
        .unwrap();
    let value = run_metadata(&dir.path().join("cabin.toml"));
    let app = package_in(&value, "app");
    let field = "ignore_interface_standard";
    for (name, enabled, default) in [
        ("demo/codec", "normal", "dev"),
        ("demo/text", "dev", "normal"),
    ] {
        assert_eq!(dep_entry(app, name, enabled)[field], true);
        assert!(dep_entry(app, name, default).get(field).is_none());
    }
}

#[test]
fn metadata_dependency_listing_is_sorted_by_kind_then_name() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(MIXED_KINDS_MANIFEST)
        .unwrap();
    let value = run_metadata(&dir.path().join("cabin.toml"));
    let demo = package_in(&value, "demo");
    let listed: Vec<[&str; 3]> = demo["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|dep| ["dependency_kind", "name", "kind"].map(|key| dep[key].as_str().unwrap()))
        .collect();
    assert_eq!(
        listed,
        [
            ["normal", "asio", "version"],
            ["normal", "fmt", "version"],
            ["dev", "gtest", "version"],
            ["build", "codegen", "version"],
        ]
    );
}

#[test]
fn resolve_excludes_dev_dependencies() {
    // A manifest with a normal dep plus a dev-only dep that
    // the index does *not* declare.  With dev correctly
    // excluded, resolution succeeds; if the walker leaked the
    // dev requirement, resolution would fail with `package
    // "gtest" not found`.
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10 <11"

[dev-dependencies]
gtest = "^1.14"
"#,
        )
        .unwrap();
    write_index_entry_no_source(&dir.path().join("index"), "fmt", "10.2.1", &"0".repeat(64));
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
        !stdout.contains("gtest"),
        "dev dep gtest must not enter ordinary resolution: {stdout}"
    );
}

/// A version published while Cabin read `system = true` lists the
/// libraries it took from pkg-config, in an index that carries them as
/// the hosted registry's does.  Nothing supplies them now, so a build
/// that selects the version stops, and the package's other versions
/// resolve as before.
#[test]
fn a_version_published_with_system_dependencies_is_refused() {
    let dir = TempDir::new().unwrap();
    let version = |system_dependencies: &str| {
        format!(
            r#"{{
      "license": "MIT",
      "dependencies": {{}},{system_dependencies}
      "yanked": false,
      "revision": "0000000000000000",
      "revisions": {{
        "0000000000000000": {{
          "checksum": "sha256:{}",
          "published-at": "2026-01-01T00:00:00Z",
          "source": {{ "type": "archive", "path": "unfetched.zip", "format": "zip" }}
        }}
      }}
    }}"#,
            "0".repeat(64)
        )
    };
    dir.child("index/fmt.json")
        .write_str(&format!(
            r#"{{
  "schema": 1,
  "name": "fmt",
  "versions": {{
    "10.1.0": {},
    "10.2.0": {}
  }}
}}"#,
            version(""),
            version(
                r#"
      "system-dependencies": { "zlib": { "version": ">=1.2", "dependency_kind": "normal" } },"#
            ),
        ))
        .unwrap();
    let resolve = |requirement: &str| {
        dir.child("cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = "{requirement}"
"#
            ))
            .unwrap();
        let mut cmd = cabin();
        cmd.args(["resolve", "--manifest-path"])
            .arg(dir.path().join("cabin.toml"))
            .arg("--index-path")
            .arg(dir.path().join("index"));
        cmd.assert()
    };

    let refused = stderr_with_wrapping_joined(&resolve(">=10").failure());
    assert!(
        refused.contains("`fmt10.2.0`waspublishedwithsystemdependencies(`zlib`)"),
        "{refused}"
    );
    resolve("=10.1.0")
        .success()
        .stdout(predicate::str::contains("10.1.0"));
}

#[test]
fn package_metadata_round_trips_every_dependency_kind() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(MIXED_KINDS_MANIFEST)
        .unwrap();
    let out = dir.path().join("dist");
    cabin()
        .args(["package", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["--output-dir"])
        .arg(&out)
        .assert()
        .success();
    let metadata_path = out.join("demo-0.1.0.json");
    let metadata: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&metadata_path).unwrap()).unwrap();
    assert_eq!(metadata["dependencies"]["fmt"].as_str().unwrap(), ">=10");
    assert_eq!(
        metadata["dev-dependencies"]["gtest"].as_str().unwrap(),
        "^1.14"
    );
    assert_eq!(metadata["build-dependencies"]["codegen"], "^3");
}
