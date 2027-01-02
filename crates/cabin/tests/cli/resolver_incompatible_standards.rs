//! End-to-end coverage for standard-aware version preference
//! (`[resolver] incompatible-standards`).
//!
//! A local index carries two versions of `dep`: `2.0.0` declares
//! `interface-cxx-standard = "c++20"` and `1.0.0` declares `"c++17"`.
//! The consumer compiles C++17.  Under `fallback` (the default) the
//! resolver prefers the older compatible `1.0.0` and reports the
//! hold-back naming the newer version and its requirement; under
//! `allow` (config or env) it takes the newest `2.0.0` and reports
//! nothing.  Resolving never builds, so these tests need no toolchain.

use super::*;

/// A consumer `app` that compiles C++17, and an index with the two
/// versions of its dependency `dep`.  No version has a `source`:
/// `cabin update` only resolves and writes the lockfile.
fn cxx17_app() -> TempDir {
    let dir = TempDir::new().unwrap();
    write(
        dir.path(),
        "index/dep.json",
        r#"{
  "schema": 1,
  "name": "dep",
  "versions": {
    "2.0.0": {
      "license": "MIT",
      "dependencies": {},
      "yanked": false,
      "standards": { "targets": { "dep": { "interface": { "c++": { "min": "c++20" } } } } }
    },
    "1.0.0": {
      "license": "MIT",
      "dependencies": {},
      "yanked": false,
      "standards": { "targets": { "dep": { "interface": { "c++": { "min": "c++17" } } } } }
    }
  }
}"#,
    );
    write(
        dir.path(),
        "app/cabin.toml",
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
dep = ">=1.0.0"

[target.app]
type = "executable"
sources = ["src/main.cc"]
cxx-standard = "c++17"
"#,
    );
    write(dir.path(), "app/src/main.cc", "int main() { return 0; }\n");
    dir
}

const UPDATE: &[&str] = &["update", "--format", "json"];

/// The default (`fallback`) prefers the older compatible version and
/// reports the hold-back naming the selected version, the newest
/// available, and the requirement that held it back.
#[test]
fn fallback_default_holds_back_incompatible_newer_version() {
    let dir = cxx17_app();
    let value = run_json(&mut cabin_on_app(&dir, UPDATE));
    assert_eq!(package_in(&value, "dep")["version"], "1.0.0");
    assert_eq!(
        value["held_back"][0]["message"],
        "dep v1.0.0 (available: v2.0.0, requires interface c++20 or newer)"
    );
}

/// The human format renders the hold-back under a dedicated heading.
#[test]
fn fallback_human_output_renders_held_back_section() {
    cabin_on_app(&cxx17_app(), &["update"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("Held back for standard compatibility:").and(
                predicate::str::contains(
                    "dep v1.0.0 (available: v2.0.0, requires interface c++20 or newer)",
                ),
            ),
        );
}

/// `[resolver] incompatible-standards = "allow"` disables the
/// preference: the newest version is selected and nothing is held back.
#[test]
fn allow_via_config_selects_newest() {
    let dir = cxx17_app();
    write_workspace_config(
        &dir.path().join("app"),
        "[resolver]\nincompatible-standards = \"allow\"\n",
    );
    let value = run_json(
        cabin_with_config()
            .args(UPDATE)
            .arg("--manifest-path")
            .arg(dir.path().join("app/cabin.toml"))
            .arg("--index-path")
            .arg(dir.path().join("index")),
    );
    assert_eq!(package_in(&value, "dep")["version"], "2.0.0");
    assert!(value["held_back"].as_array().unwrap().is_empty());
}

/// `CABIN_RESOLVER_INCOMPATIBLE_STANDARDS=allow` overrides the config
/// default the same way, and its vocabulary is validated.
#[test]
fn allow_via_env_selects_newest_and_rejects_bad_value() {
    let dir = cxx17_app();
    let mode = "CABIN_RESOLVER_INCOMPATIBLE_STANDARDS";
    let value = run_json(cabin_on_app(&dir, UPDATE).env(mode, "allow"));
    assert_eq!(package_in(&value, "dep")["version"], "2.0.0");
    assert!(value["held_back"].as_array().unwrap().is_empty());

    cabin_on_app(&dir, &["update"])
        .env(mode, "warn")
        .assert()
        .failure()
        .stderr(predicate::str::contains("expected one of: allow, fallback"));
}
