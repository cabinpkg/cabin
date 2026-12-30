//! End-to-end coverage for `[patch]` overrides and
//! `[source-replacement]`.  A patched fork is a sibling directory
//! holding a real `cabin.toml`.  No test performs network access.

use super::standard_compat::flat_contains;
use super::*;
use std::path::PathBuf;

fn write_workspace_config(workspace_root: &Path, body: &str) -> PathBuf {
    let dir = workspace_root.join(".cabin");
    assert_fs::fixture::ChildPath::new(&dir)
        .create_dir_all()
        .unwrap();
    let path = dir.join("config.toml");
    assert_fs::fixture::ChildPath::new(&path)
        .write_str(body)
        .unwrap();
    path
}

fn write_root_manifest(root: &Path, body: &str) {
    assert_fs::fixture::ChildPath::new(root.join("cabin.toml"))
        .write_str(body)
        .unwrap();
}

fn write_patched_fork(parent: &Path, dir_name: &str, body: &str) -> PathBuf {
    let path = parent.join(dir_name);
    assert_fs::fixture::ChildPath::new(path.join("cabin.toml"))
        .write_str(body)
        .unwrap();
    path
}

#[test]
fn metadata_reports_active_manifest_patch() {
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("app");
    write_root_manifest(
        &root,
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"

[patch]
fmt = { path = "../fmt" }
"#,
    );
    write_patched_fork(
        parent.path(),
        "fmt",
        r#"[package]
name = "fmt"
version = "10.2.1"
"#,
    );
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(root.join("cabin.toml"))
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let patches = value["patches"].as_array().expect("patches array");
    assert_eq!(patches.len(), 1);
    assert_eq!(patches[0]["package"].as_str(), Some("fmt"));
    assert_eq!(patches[0]["version"].as_str(), Some("10.2.1"));
    assert_eq!(patches[0]["kind"].as_str(), Some("path"));
    assert_eq!(patches[0]["provenance"].as_str(), Some("manifest"));
    let pkg_names: Vec<&str> = value["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert!(pkg_names.contains(&"fmt"));
}

#[test]
fn inspection_commands_load_chained_patched_forks() {
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("app");
    write_root_manifest(
        &root,
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = "^10"

[patch]
fmt = { path = "../fmt" }
base = { path = "../base" }
"#,
    );
    write_patched_fork(
        parent.path(),
        "fmt",
        r#"[package]
name = "fmt"
version = "10.2.1"

[dependencies]
base = "^1"
"#,
    );
    write_patched_fork(
        parent.path(),
        "base",
        r#"[package]
name = "base"
version = "1.0.0"
"#,
    );
    let manifest = root.join("cabin.toml");
    cabin()
        .args(["tree", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "base v1.0.0 [normal] (patched via manifest)",
        ));
    cabin()
        .args(["explain", "--manifest-path"])
        .arg(&manifest)
        .args(["package", "base"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "app v0.1.0 -> fmt v10.2.1 [normal] -> base v1.0.0 [normal]",
        ));
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .success();
    let value: serde_json::Value = serde_json::from_slice(&assertion.get_output().stdout).unwrap();
    assert!(
        value["packages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "base")
    );
}

#[test]
fn metadata_reports_config_supplied_patch_overriding_manifest() {
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("app");
    write_root_manifest(
        &root,
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"

[patch]
fmt = { path = "../fmt-manifest" }
"#,
    );
    write_patched_fork(
        parent.path(),
        "fmt-manifest",
        r#"[package]
name = "fmt"
version = "10.0.0"
"#,
    );
    // Config-supplied patches resolve relative to the
    // *config file's* directory (`<root>/.cabin`), so the
    // fixture lives at `<root>/fmt-config` and the path is
    // written as `../fmt-config`.
    write_patched_fork(
        &root,
        "fmt-config",
        r#"[package]
name = "fmt"
version = "10.5.0"
"#,
    );
    write_workspace_config(
        &root,
        r#"[patch]
fmt = { path = "../fmt-config" }
"#,
    );
    let user_home = TempDir::new().unwrap();
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(root.join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let patches = value["patches"].as_array().expect("patches array");
    assert_eq!(patches.len(), 1);
    assert_eq!(patches[0]["version"].as_str(), Some("10.5.0"));
    assert_eq!(patches[0]["provenance"].as_str(), Some("package-config"));
}

#[test]
fn no_patches_flag_disables_active_patches() {
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("app");
    write_root_manifest(
        &root,
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"

[patch]
fmt = { path = "../fmt" }
"#,
    );
    write_patched_fork(
        parent.path(),
        "fmt",
        r#"[package]
name = "fmt"
version = "10.2.1"
"#,
    );
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(root.join("cabin.toml"))
        .arg("--no-patches")
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert!(value["patches"].as_array().unwrap().is_empty());
}

#[test]
fn malformed_patch_manifest_shows_the_failing_field_once() {
    let root = TempDir::new().unwrap();
    write_root_manifest(
        root.path(),
        r#"[package]
name = "app"
version = "1.0.0"

[patch]
fmt = { path = "fork" }
"#,
    );
    write_patched_fork(
        root.path(),
        "fork",
        r#"[package]
name = "fmt"
version = "10.2.1"
required = true
"#,
    );
    let failed = cabin()
        .current_dir(root.path())
        .args(["metadata", "--format", "json"])
        .assert()
        .failure()
        .stdout("");
    let stderr = stderr_with_wrapping_joined(&failed).replace('\\', "/");
    assert!(stderr.contains("`fmt`"), "{stderr}");
    assert!(stderr.contains("fork/cabin.toml"), "{stderr}");
    for part in [
        "unknownfield`required`",
        "cabin::manifest::parse_error",
        "required=true",
        "help:checkthatthemanifestisvalidTOML",
    ] {
        assert_eq!(stderr.matches(part).count(), 1, "{stderr}");
    }
}

#[test]
fn missing_patch_path_yields_clear_error() {
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("app");
    write_root_manifest(
        &root,
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"

[patch]
fmt = { path = "../fmt" }
"#,
    );
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(root.join("cabin.toml"))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("does not contain a cabin.toml"),
        "expected missing-manifest error, got: {stderr}"
    );
}

#[test]
fn patch_package_name_mismatch_yields_clear_error() {
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("app");
    write_root_manifest(
        &root,
        r#"[package]
name = "app"
version = "0.1.0"

[patch]
fmt = { path = "../fmt-fork" }
"#,
    );
    write_patched_fork(
        parent.path(),
        "fmt-fork",
        r#"[package]
name = "wrong-name"
version = "10.2.1"
"#,
    );
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(root.join("cabin.toml"))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("patch package name must match `fmt`"),
        "expected name mismatch, got: {stderr}"
    );
}

#[test]
fn resolve_checks_an_optional_patch_requirement_only_when_enabled() {
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("app");
    write_root_manifest(
        &root,
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = { version = "^10", optional = true }

[features]
format = ["dep:fmt"]

[patch]
fmt = { path = "../fmt" }
"#,
    );
    write_patched_fork(
        parent.path(),
        "fmt",
        r#"[package]
name = "fmt"
version = "9.1.0"
"#,
    );

    let resolve = || {
        let mut cmd = cabin();
        cmd.current_dir(&root)
            .args(["resolve", "--offline", "--format", "json"]);
        cmd
    };
    resolve().assert().success();
    let failed = resolve()
        .args(["--features", "format"])
        .assert()
        .failure()
        .stdout("");
    let stderr = stderr_with_wrapping_joined(&failed);
    assert!(stderr.contains("dependencyof`app`"), "{stderr}");
    assert_eq!(
        stderr.matches("patchpackage`fmt`hasversion`9.1.0`").count(),
        1,
        "{stderr}"
    );
    assert!(
        stderr.contains("doesnotsatisfydependencyrequirement`^10`"),
        "{stderr}"
    );
}

#[test]
fn patch_requirements_follow_the_selected_packages_in_both_build_contexts() {
    let root = TempDir::new().unwrap();
    write_root_manifest(
        root.path(),
        r#"[workspace]
members = ["app", "tool"]

[patch]
fmt = { path = "fmt" }
"#,
    );
    write_root_manifest(
        &root.path().join("app"),
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = "^1"

[build-dependencies]
tool = { path = "../tool", optional = true }

[features]
generate = ["dep:tool"]
"#,
    );
    write_root_manifest(
        &root.path().join("tool"),
        r#"[package]
name = "tool"
version = "0.1.0"

[dependencies]
fmt = "^2"
"#,
    );
    write_patched_fork(
        root.path(),
        "fmt",
        r#"[package]
name = "fmt"
version = "1.0.0"
"#,
    );

    for command in ["resolve", "metadata", "tree", "explain"] {
        let run = |selection: &[&str]| {
            let mut cmd = cabin();
            cmd.current_dir(root.path())
                .env("CABIN_NET_OFFLINE", "true")
                .args([command, "--format", "json"])
                .args(selection);
            if command == "explain" {
                cmd.args(["package", "app"]);
            }
            cmd
        };
        run_json(&mut run(&["-p", "app"]));
        for selection in [
            &["-p", "app", "--features", "generate"][..],
            &["--workspace"],
        ] {
            let failed = run(selection).assert().failure().stdout("");
            let stderr = stderr_with_wrapping_joined(&failed);
            assert_eq!(
                stderr
                    .matches("doesnotsatisfydependencyrequirement`^2`")
                    .count(),
                1,
                "{stderr}"
            );
        }
    }
}

#[test]
fn patch_version_mismatch_yields_clear_error() {
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("app");
    write_root_manifest(
        &root,
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=11.0.0 <12.0.0"

[patch]
fmt = { path = "../fmt" }
"#,
    );
    write_patched_fork(
        parent.path(),
        "fmt",
        r#"[package]
name = "fmt"
version = "10.0.0"
"#,
    );
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(root.join("cabin.toml"))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("does not satisfy dependency requirement"),
        "expected version mismatch, got: {stderr}"
    );
}

#[test]
fn package_rejects_manifest_with_patch_table() {
    let parent = TempDir::new().unwrap();
    let dir = parent.path().join("app");
    write_root_manifest(
        &dir,
        r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[target.app]
type = "library"
sources = ["src/lib.cc"]

[patch]
fmt = { path = "../fmt" }
"#,
    );
    assert_fs::fixture::ChildPath::new(dir.join("src/lib.cc"))
        .write_str("int app() { return 0; }\n")
        .unwrap();
    let assertion = cabin()
        .args(["package", "--manifest-path"])
        .arg(dir.join("cabin.toml"))
        .args(["--output-dir"])
        .arg(dir.join("dist"))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("declares a `[patch]` table"),
        "expected patch-rejection error, got: {stderr}"
    );
}

#[test]
fn member_manifest_with_patch_table_is_rejected() {
    let dir = TempDir::new().unwrap();
    write_root_manifest(
        dir.path(),
        r#"[workspace]
members = ["member"]
"#,
    );
    dir.child("member/cabin.toml")
        .write_str(
            r#"[package]
name = "member"
version = "0.1.0"

[patch]
fmt = { path = "../fmt" }
"#,
        )
        .unwrap();
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        flat_contains(
            &stderr,
            "patch declarations may only appear in the workspace root manifest"
        ),
        "expected member-rejection, got: {stderr}"
    );
}

#[test]
fn metadata_reports_active_source_replacement() {
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("app");
    write_root_manifest(
        &root,
        r#"[package]
name = "app"
version = "0.1.0"
"#,
    );
    write_workspace_config(
        &root,
        r#"[source-replacement]
"https://example.com/index" = { index-path = "../mirror" }
"#,
    );
    let user_home = TempDir::new().unwrap();
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(root.join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let entries = value["source_replacements"]
        .as_array()
        .expect("source_replacements array");
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0]["original"].as_str(),
        Some("https://example.com/index")
    );
    assert_eq!(entries[0]["replacement_kind"].as_str(), Some("index-path"));
}

#[test]
fn explain_source_no_patches_still_reports_configured_source_replacements() {
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("app");
    write_root_manifest(
        &root,
        r#"[package]
name = "app"
version = "0.1.0"
"#,
    );
    write_workspace_config(
        &root,
        r#"[source-replacement]
"https://example.com/index" = { index-path = "../mirror" }
"#,
    );
    let user_home = TempDir::new().unwrap();
    let assertion = cabin_with_config()
        .args(["explain", "--manifest-path"])
        .arg(root.join("cabin.toml"))
        .args(["--format", "json", "--no-patches", "source", "app"])
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let entries = value["source_replacements"]
        .as_array()
        .expect("source_replacements array");
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].as_str(),
        Some("https://example.com/index -> ../mirror (package-config)")
    );
}

#[test]
fn credentials_in_a_config_url_are_refused_and_not_shown() {
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("app");
    write_root_manifest(
        &root,
        r#"[package]
name = "app"
version = "0.1.0"
"#,
    );
    let user_home = TempDir::new().unwrap();
    // `url` reads one slash like two, and `DOMAIN` as the host.
    for url in [
        "https://user:pw@example.com/index",
        "https:/user:pw@example.com/index",
        r"https://DOMAIN\\user:pw@example.com/index",
    ] {
        for config in [
            format!(r#"source-replacement."{url}" = {{ index-path = "../mirror" }}"#),
            format!(
                r#"source-replacement."https://example.com/index" = {{ index-url = "{url}" }}"#
            ),
            format!(r#"registry.index-url = "{url}""#),
        ] {
            write_workspace_config(&root, &config);
            let assertion = cabin_with_config()
                .args(["metadata", "--manifest-path"])
                .arg(root.join("cabin.toml"))
                .env("CABIN_CONFIG_HOME", user_home.path())
                .assert()
                .failure();
            let stderr = stderr_with_wrapping_joined(&assertion);
            assert!(
                stderr.contains("mustnotcontaincredentials"),
                "{config}: {stderr}"
            );
            assert!(!stderr.contains("user:pw"), "{config}: {stderr}");
        }
    }
}

/// Lock `app` (depending on `fmt`) once with no patches, then add a
/// `[patch]` whose fork supplies `fmt` at the locked version.  The
/// package set is unchanged and nothing is left to resolve; only
/// the recorded patch state differs from the active policy.
/// Returns the root and index directories.
fn lockfile_then_add_covering_patch(parent: &Path) -> (PathBuf, PathBuf) {
    let root = parent.join("app");
    write_root_manifest(
        &root,
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"
"#,
    );
    let index = parent.join("index");
    assert_fs::fixture::ChildPath::new(index.join("fmt.json"))
        .write_str(FMT_INDEX_TWO_VERSIONS)
        .unwrap();

    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(root.join("cabin.toml"))
        .arg("--index-path")
        .arg(&index)
        .assert()
        .success();

    write_root_manifest(
        &root,
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"

[patch]
fmt = { path = "../fmt" }
"#,
    );
    write_patched_fork(
        parent,
        "fmt",
        r#"[package]
name = "fmt"
version = "10.2.0"
"#,
    );
    (root, index)
}

#[test]
fn locked_fails_when_patch_policy_changed_after_lockfile() {
    let parent = TempDir::new().unwrap();
    let (root, index) = lockfile_then_add_covering_patch(parent.path());
    for flag in ["--locked", "--frozen"] {
        cabin()
            .args(["resolve", flag, "--manifest-path"])
            .arg(root.join("cabin.toml"))
            .arg("--index-path")
            .arg(&index)
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "patch / source-replacement policy differs",
            ))
            .stderr(predicate::str::contains(format!("{flag} cannot be used")))
            .stderr(predicate::str::contains(format!("without {flag}")));
    }
}

#[test]
fn locked_install_points_to_a_command_that_can_refresh_patch_policy() {
    let parent = TempDir::new().unwrap();
    let (root, _) = lockfile_then_add_covering_patch(parent.path());
    cabin()
        .args(["install", "--locked", "--path"])
        .arg(&root)
        .arg("--root")
        .arg(parent.path().join("installed"))
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "patch / source-replacement policy differs",
        ))
        .stderr(predicate::str::contains("required packages and features"))
        .stderr(predicate::str::contains(
            "versioned dependencies to resolve",
        ))
        .stderr(predicate::str::contains(
            "cabin resolve for regular dependencies",
        ))
        .stderr(predicate::str::contains("cabin test for test dependencies"))
        .stderr(predicate::str::contains("cabin build --example <name>"))
        .stderr(predicate::str::contains("default features"))
        .stderr(predicate::str::contains("cabin update"))
        .stderr(predicate::str::contains("may change locked versions"));
}

fn parse_lock(path: &Path) -> cabin_lockfile::Lockfile {
    cabin_lockfile::read_lockfile(path).unwrap()
}

/// Without `--locked`, a run with nothing to resolve leaves the
/// lockfile alone, and the artifact commands never read it.
#[test]
fn unlocked_commands_leave_the_lockfile_alone_with_nothing_to_resolve() {
    let parent = TempDir::new().unwrap();
    let (root, index) = lockfile_then_add_covering_patch(parent.path());
    let lockfile = root.join("cabin.lock");
    let cache_dir = parent.path().join("cache");
    let stamp = pin_mtime(&lockfile);
    // `build` shares `enforce_locked_patch_state` with `fetch` and
    // `vendor` and is pinned by the locked test below; the fixture's
    // `app` has no target for it to build.
    for command in ["resolve", "fetch", "vendor"] {
        let mut cmd = cabin();
        cmd.args([command, "--manifest-path"])
            .arg(root.join("cabin.toml"))
            .arg("--index-path")
            .arg(&index);
        if command != "resolve" {
            cmd.arg("--cache-dir").arg(&cache_dir);
        }
        cmd.assert().success();
        assert_eq!(
            fs::metadata(&lockfile).unwrap().modified().unwrap(),
            stamp,
            "{command} rewrote the lockfile"
        );
    }
    fs::write(&lockfile, "not a lockfile").unwrap();
    for command in ["fetch", "vendor"] {
        cabin()
            .args([command, "--manifest-path"])
            .arg(root.join("cabin.toml"))
            .arg("--index-path")
            .arg(&index)
            .arg("--cache-dir")
            .arg(&cache_dir)
            .assert()
            .success();
    }
}

/// The remedy the `--locked` error names must work: `cabin update`
/// with nothing to resolve reconciles the stale patch record and
/// keeps every `[[package]]` entry it cannot judge; a matching
/// record is left untouched, as is a missing lockfile.
#[test]
fn update_refreshes_a_stale_patch_record_with_nothing_to_resolve() {
    let parent = TempDir::new().unwrap();
    let (root, index) = lockfile_then_add_covering_patch(parent.path());
    let lockfile = root.join("cabin.lock");
    let tree = || {
        let mut cmd = cabin();
        cmd.current_dir(&root)
            .args(["tree", "--resolved", "--index-path"])
            .arg(&index);
        cmd
    };
    let update = || {
        cabin()
            .args(["update", "--manifest-path"])
            .arg(root.join("cabin.toml"))
            .arg("--index-path")
            .arg(&index)
            .assert()
            .success();
    };
    let before = parse_lock(&lockfile);
    tree()
        .assert()
        .failure()
        .stdout("")
        .stderr(predicate::str::contains("cabin update"));
    assert_eq!(parse_lock(&lockfile), before);
    update();
    tree()
        .assert()
        .success()
        .stdout(predicate::str::contains("patched"));
    let refreshed = parse_lock(&lockfile);
    assert_eq!(
        refreshed.packages, before.packages,
        "entries must be kept verbatim"
    );
    assert_eq!(
        refreshed.patches.len(),
        1,
        "expected the patch record:\n{refreshed:?}"
    );

    let stamp = pin_mtime(&lockfile);
    update();
    for command in ["resolve", "fetch"] {
        let mut cmd = cabin();
        cmd.args([command, "--locked", "--manifest-path"])
            .arg(root.join("cabin.toml"))
            .arg("--index-path")
            .arg(&index);
        if command != "resolve" {
            cmd.arg("--cache-dir").arg(parent.path().join("cache"));
        }
        cmd.assert().success();
    }
    assert_eq!(
        fs::metadata(&lockfile).unwrap().modified().unwrap(),
        stamp,
        "a matching record must not be rewritten"
    );

    fs::remove_file(&lockfile).unwrap();
    update();
    assert!(!lockfile.exists(), "update must not create a lockfile here");
}

const FMT_INDEX_WITH_HELPER: &str = r#"{
  "schema": 1,
  "name": "fmt",
  "versions": {
    "10.2.0": { "license": "MIT", "dependencies": { "helper": "^1" }, "yanked": false, "revision": "bbbbbbbbbbbbbbbb", "revisions": { "bbbbbbbbbbbbbbbb": { "checksum": "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "published-at": "2026-01-01T00:00:00Z", "source": { "type": "archive", "path": "unfetched.zip", "format": "zip" } } } }
  }
}"#;

fn locked_names(lockfile: &Path) -> Vec<String> {
    parse_lock(lockfile)
        .packages
        .iter()
        .map(|locked| locked.name.to_string())
        .collect()
}

/// The lockfile is workspace-wide.  A member-scoped `cabin update`
/// with nothing to resolve reconciles the patch record only: every
/// entry survives, the other member's pins included, and nothing
/// promises a canonical workspace-wide lockfile - the selected
/// member passes `--locked`, a whole-workspace `resolve --locked`
/// still refuses.  `cabin update --workspace` resolves for real and
/// writes the canonical lockfile; once patches cover every
/// dependency of the workspace it, too, only reconciles the record.
#[test]
fn workspace_update_after_a_patch_covers_a_members_dependencies() {
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("ws");
    let workspace = r#"[workspace]
members = ["app", "other"]
default-members = ["app"]
"#;
    let write_workspace_manifest = |patches: &str| {
        assert_fs::fixture::ChildPath::new(root.join("cabin.toml"))
            .write_str(&format!("{workspace}{patches}"))
            .unwrap();
    };
    write_workspace_manifest("");
    write_root_manifest(
        &root.join("app"),
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"
"#,
    );
    write_root_manifest(
        &root.join("other"),
        r#"[package]
name = "other"
version = "0.1.0"

[dependencies]
spdlog = "^1"
"#,
    );
    let index = parent.path().join("index");
    assert_fs::fixture::ChildPath::new(index.join("fmt.json"))
        .write_str(FMT_INDEX_WITH_HELPER)
        .unwrap();
    write_index_entry_no_source(&index, "helper", "1.0.0", &"d".repeat(64));
    write_index_entry_no_source(&index, "spdlog", "1.13.0", &"1".repeat(64));
    let run = |args: &[&str]| {
        let mut cmd = cabin();
        cmd.args(args)
            .arg("--manifest-path")
            .arg(root.join("cabin.toml"))
            .arg("--index-path")
            .arg(&index);
        cmd.assert()
    };
    let lockfile = root.join("cabin.lock");

    run(&["resolve", "--workspace"]).success();
    let original = parse_lock(&lockfile);
    assert_eq!(locked_names(&lockfile), ["fmt", "helper", "spdlog"]);

    // The fork drops fmt's registry dependency, so helper is now
    // needed by nothing.
    write_workspace_manifest("\n[patch]\nfmt = { path = \"../fmt\" }\n");
    write_patched_fork(
        parent.path(),
        "fmt",
        r#"[package]
name = "fmt"
version = "10.2.0"
"#,
    );
    run(&["update", "--default-members"]).success();
    let scoped = parse_lock(&lockfile);
    assert_eq!(
        scoped.packages, original.packages,
        "scoped update must keep every entry"
    );
    assert_eq!(scoped.patches.len(), 1, "{scoped:?}");
    run(&["resolve", "--locked", "--default-members"]).success();
    let stale = run(&["resolve", "--locked", "--workspace"]).failure();
    assert!(
        String::from_utf8_lossy(&stale.get_output().stderr).contains("is stale"),
        "a whole-workspace --locked resolve must refuse the non-canonical lockfile"
    );
    assert_eq!(
        scoped,
        parse_lock(&lockfile),
        "--locked must not modify the lockfile"
    );

    run(&["update", "--workspace"]).success();
    assert_eq!(
        locked_names(&lockfile),
        ["spdlog"],
        "obsolete entries must go"
    );
    assert_eq!(
        parse_lock(&lockfile).packages[0],
        original.packages[2],
        "spdlog must stay pinned as before"
    );
    run(&["resolve", "--locked", "--workspace"]).success();

    // Patches now cover every dependency of the workspace: a
    // whole-workspace update has nothing to resolve either and
    // reconciles the record only.
    write_workspace_manifest(
        r#"
[patch]
fmt = { path = "../fmt" }
spdlog = { path = "../spdlog" }
"#,
    );
    write_patched_fork(
        parent.path(),
        "spdlog",
        r#"[package]
name = "spdlog"
version = "1.13.0"
"#,
    );
    run(&["update", "--workspace"]).success();
    let all_patched = parse_lock(&lockfile);
    assert_eq!(
        locked_names(&lockfile),
        ["spdlog"],
        "nothing resolved, so nothing pruned"
    );
    assert_eq!(all_patched.patches.len(), 2, "{all_patched:?}");
    run(&["resolve", "--locked", "--workspace"]).success();
    assert_eq!(
        all_patched,
        parse_lock(&lockfile),
        "--locked must not modify the lockfile"
    );
}

/// The patch-staleness check does not depend on the resolver
/// running: the patch covers the only versioned dependency, so the
/// artifact commands have nothing to resolve or fetch, yet `--locked`
/// must still refuse - and leave the lockfile bytes alone.
#[test]
fn locked_artifact_commands_refuse_a_patch_policy_change_with_nothing_to_resolve() {
    let parent = TempDir::new().unwrap();
    let (root, index) = lockfile_then_add_covering_patch(parent.path());
    let lockfile = root.join("cabin.lock");
    let before = fs::read(&lockfile).unwrap();
    for command in ["fetch", "build", "vendor"] {
        let assertion = cabin()
            .args([command, "--locked", "--manifest-path"])
            .arg(root.join("cabin.toml"))
            .arg("--index-path")
            .arg(&index)
            .arg("--cache-dir")
            .arg(parent.path().join("cache"))
            .assert()
            .failure();
        let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
        assert!(
            stderr.contains("patch / source-replacement policy differs")
                && stderr.contains("run cabin update"),
            "{command} --locked: expected patch staleness error, got: {stderr}"
        );
        assert_eq!(
            fs::read(&lockfile).unwrap(),
            before,
            "{command} --locked must not rewrite the lockfile"
        );
    }
}

#[test]
fn source_replacement_self_loop_yields_clear_cycle_error() {
    // A source-replacement entry mapping its original to itself is a
    // cycle, detected when a command that needs versioned deps
    // resolves the index source.  `cabin metadata` never walks the
    // replacement chain, so this drives `resolve`.
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("app");
    write_root_manifest(
        &root,
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0"
"#,
    );
    write_workspace_config(
        &root,
        r#"[registry]
index-url = "https://example.com/index"

[source-replacement]
"https://example.com/index" = { index-url = "https://example.com/index" }
"#,
    );
    let user_home = TempDir::new().unwrap();
    let assertion = cabin_with_config()
        .args(["resolve", "--manifest-path"])
        .arg(root.join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("source replacement cycle detected"),
        "expected source-replacement cycle error, got: {stderr}"
    );
}

/// A `[source-replacement]` key that names the index in use in another
/// spelling gets a warning, and so do a project's keys if none matches the
/// index that the project or Cabin chose.  Keys that a chain used, that a
/// user's config keeps for other projects, or that the user overrode get
/// none.  A warning shows of a URL only the origin.
#[test]
fn keys_that_match_no_source_are_warned_about() {
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("app");
    write_root_manifest(
        &root,
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = "10.2.1"
"#,
    );
    let user_home = TempDir::new().unwrap();
    let check = |project: &str, user: &str, args: &[&str], expected: &str| {
        write_workspace_config(&root, project);
        assert_fs::fixture::ChildPath::new(user_home.path().join("config.toml"))
            .write_str(&format!("{user}\n{}", trust_table(&root)))
            .unwrap();
        // Offline, every case fails at the missing index, past the warning.
        let assertion = cabin_with_config()
            .args(["resolve", "--offline", "--manifest-path"])
            .arg(root.join("cabin.toml"))
            .args(args)
            .env("CABIN_CONFIG_HOME", user_home.path())
            .assert()
            .failure()
            .stdout("");
        let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
        let warnings: Vec<&str> = stderr
            .lines()
            .filter(|line| line.starts_with("cabin: warning: "))
            .collect();
        let case = format!("{project}{user}{args:?}: {stderr}");
        assert_eq!(warnings.len(), usize::from(!expected.is_empty()), "{case}");
        for warning in warnings {
            assert!(warning.contains(expected), "{case}");
            assert!(!warning.contains("s3cret"), "{case}");
        }
    };
    let to = |key: &str, url: &str| {
        format!("source-replacement.\"{key}\" = {{ index-url = \"{url}\" }}\n")
    };
    let index = "https://example.com/s3cret";
    let choose = ["--index-url", index];
    let default = "https://registry.cabinpkg.com";
    let mirror = "https://mirror.example.com";
    let slash = to("https://example.com/s3cret/", mirror);
    let other = to("https://other.example.com", mirror);
    let vendor = "registry.index-path = \"../vendor\"\n".to_owned();

    // `..` cancels what precedes it only when the URL is parsed.
    let hidden = to("https://registry.cabinpkg.com/s3cret/..", mirror);
    check(
        "",
        &hidden,
        &[],
        "names the index `https://registry.cabinpkg.com`",
    );

    // The same index in another spelling, in either config.
    check(
        &slash,
        "",
        &choose,
        "not written exactly as the command line or the config file gives it",
    );
    check(
        "",
        &slash,
        &choose,
        "not written exactly as the command line or the config file gives it",
    );
    let query = to("https://example.com:8443/?s3cret", mirror);
    let args = ["--index-url", "https://example.com:8443?s3cret"];
    let expected = "names the index `https://example.com:8443/...` but is not written exactly as";
    check(&query, "", &args, expected);
    let relative = vendor.clone() + &to("../vendor", mirror);
    check(&relative, "", &[], "not written exactly like that");
    let two_lines = vendor.clone() + &to(r"../old\nline/../vendor", mirror);
    check(&two_lines, "", &[], r"key `../old\nline/../vendor` of");
    let default_slash = to("https://registry.cabinpkg.com/", mirror);
    let default_slash_back = to("https://registry.cabinpkg.com/", default);
    for project in [&default_slash, &(default_slash.clone() + &other)] {
        check(project, "", &[], "not written exactly like that");
    }
    for key in [
        "https://registry.cabinpkg.com/",
        "https://Registry.cabinpkg.com",
        "htps://registry.cabinpkg.com",
    ] {
        let expected = format!("key `{key}` of the config file in");
        check("", &to(key, mirror), &[], &expected);
    }
    let chain_end = to(index, mirror) + &to("https://mirror.example.com/", default);
    let expected = "not written as in the replacement that leads there";
    check("", &chain_end, &choose, expected);
    // The user's key applies in place of the project's.
    let expected = "names the index `https://registry.cabinpkg.com` but";
    check(&default_slash, &to(default, index), &[], expected);

    // Only unrelated keys: the project's are for the index that it or
    // Cabin chose, the user's may be for other projects.
    let expected = ".cabin` matches the index";
    check(&other, "", &[], expected);
    check(&(vendor.clone() + &other), "", &[], expected);
    // The mistake is an invalid URL, or a URL given as a path.
    for mistaken in [
        "index-url = \"https://exa mple",
        "index-url = \"data:example.com",
        "index-path = \"HTTPS://example.com",
        "index-path = \"https:example.com",
        "index-path = \"ftp://example.com",
    ] {
        let mistaken = format!("registry.{mistaken}/s3cret\"\n");
        let relative = to("./https:example.com/s3cret", mirror);
        check(&(mistaken + &relative + &other), "", &[], "");
    }
    check(&other, "", &choose, "");
    check(
        &other,
        &format!("registry.index-url = \"{index}\"\n"),
        &[],
        "",
    );
    check("", &other, &[], "");

    // A key that leads to the index already does not vouch for another,
    // and a loop leads nowhere.
    let [one, two] = ["https://one.example.com", "https://two.example.com"];
    let expected = ".cabin` matches the index";
    check(&(to(one, default) + &other), "", &[], expected);
    check(&(to(one, two) + &to(two, one)), "", &[], expected);

    // One of the project's keys names the index, though it would lead into
    // a loop, or leads to it already.
    let around = to("https://registry.cabinpkg.com/", mirror) + &to(mirror, mirror);
    check(&around, "", &[], "");
    let vendored =
        "source-replacement.\"https://other.example.com\" = { index-path = \"../vendor\" }\n";
    check(&(vendor.clone() + vendored), "", &[], "");

    // A key that applied or was shadowed, one that leads back to the
    // index or into the chain, a cycle, and no replacements.
    check(&default_slash_back, "", &[], "");
    for back in [mirror, index] {
        let alias = to(index, mirror) + &to("http://mirror.example.com", back);
        check("", &alias, &choose, "");
    }
    let chain = to(index, default) + &to(default, mirror) + &slash + &other;
    check(&chain, "", &choose, "");
    check(&to(default, mirror), &to(default, index), &[], "");
    check(&to(default, mirror), &default_slash, &[], "");
    check(&(to(index, index) + &slash), "", &choose, "");
    check(&slash, "", &[&choose[..], &["--no-patches"]].concat(), "");
}

/// The run that warns about a misspelled key succeeds with the same
/// packages.  The lockfile records the key as written, like every one.
#[test]
fn a_misspelled_key_changes_nothing_but_the_warnings() {
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("app");
    write_root_manifest(
        &root,
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = "10.2.1"
"#,
    );
    for index in ["index", "mirror"] {
        write_index_entry_no_source(&root.join(index), "fmt", "10.2.1", &"a".repeat(64));
    }
    let chain = r#"source-replacement."https://example.com/index" = { index-path = "../mirror" }"#;
    let misspelled = r#"source-replacement."../index" = { index-path = "../unused" }"#;
    let run = |config: String, args: &[&str]| {
        write_workspace_config(&root, &config);
        let _ = fs::remove_file(root.join("cabin.lock"));
        let assertion = cabin_with_config()
            .args(["resolve", "--format", "json", "--manifest-path"])
            .arg(root.join("cabin.toml"))
            .args(args)
            .assert()
            .success();
        let output = assertion.get_output();
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(json["packages"][0]["name"], "fmt", "{json}");
        let lock = fs::read_to_string(root.join("cabin.lock")).unwrap();
        let (packages, replacements) = lock
            .split_once("[[source-replacement]]")
            .unwrap_or((&lock, ""));
        let stderr = String::from_utf8_lossy(&output.stderr);
        let warnings = stderr.matches("cabin: warning: ").count();
        (
            (json, packages.to_owned()),
            replacements.to_owned(),
            warnings,
        )
    };
    let index = "registry.index-path = \"../index\"\n";
    let url = ["--index-url", "https://example.com/index"];
    let end = r#"source-replacement."./../mirror" = { index-path = "../unused" }"#;
    for (config, key, original, args) in [
        (index, misspelled, "../index", &[][..]),
        (chain, end, "./../mirror", &url),
    ] {
        let (packages, _, warnings) = run(config.to_owned(), args);
        assert_eq!(warnings, 0, "{config}");
        let (same, replacements, warnings) = run(format!("{config}\n{key}"), args);
        assert_eq!((same, warnings), (packages, 1), "{key}");
        let recorded = format!("original = \"{original}\"");
        assert!(replacements.contains(&recorded), "{replacements}");
    }
}

/// `cabin publish` picks the index anew for each package of a batch, here
/// one that no key of the workspace's config is for.
#[test]
fn a_batch_warns_about_a_key_once() {
    let root = TempDir::new().unwrap();
    write_root_manifest(root.path(), "[workspace]\nmembers = [\"a\", \"b\"]\n");
    write_workspace_config(
        root.path(),
        r#"[source-replacement]
"https://other.example.com" = { index-path = "../mirror" }
"#,
    );
    let mut command = cabin_with_config();
    command.args(["publish", "--dry-run"]);
    for name in ["a", "b"] {
        let member = root.path().join(name);
        write_root_manifest(
            &member,
            &format!(
                r#"[package]
name = "acme/{name}"
version = "0.1.0"
license = "MIT"
"#
            ),
        );
        command
            .arg("--manifest-path")
            .arg(member.join("cabin.toml"));
    }
    // Neither has a target to verify, so this needs no compiler.
    let assertion = command.current_dir(root.path()).assert().failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    let warning = "cabin: warning: no `[source-replacement]` key of the config file in";
    assert_eq!(stderr.matches(warning).count(), 1, "{stderr}");
}

/// A project's own config cannot choose the package index for the
/// user it does not trust: not with `[registry]` (with `--no-patches`
/// too, which drops only replacements), and not with a
/// `[source-replacement]` hop rewriting the index the user named.  The
/// refusal comes before any connection to the loopback port.
#[test]
fn a_project_config_cannot_choose_an_index_outside_an_untrusted_project() {
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("app");
    write_root_manifest(
        &root,
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = "10.2.1"
"#,
    );
    let chosen = "http://127.0.0.1:1";
    let user_home = TempDir::new().unwrap();
    let resolve = |args: &[&str]| {
        cabin_with_config()
            .arg("resolve")
            .args(args)
            .arg("--manifest-path")
            .arg(root.join("cabin.toml"))
            .env("CABIN_CONFIG_HOME", user_home.path())
            .assert()
            .failure()
            .stderr(predicate::str::contains(format!(
                "points the package index at `{chosen}`"
            )))
            .stderr(predicate::str::contains("`[trust]`"));
    };

    write_workspace_config(&root, &format!("[registry]\nindex-url = \"{chosen}\"\n"));
    resolve(&[]);
    resolve(&["--no-patches"]);

    write_workspace_config(
        &root,
        &format!(
            "[source-replacement]\n\"https://example.com/index\" = {{ index-url = \"{chosen}\" }}\n"
        ),
    );
    resolve(&["--index-url", "https://example.com/index"]);
}

#[test]
fn offline_reads_the_saved_copy_of_a_url_that_replaces_an_index_path() {
    // A `[source-replacement]` entry can turn the path given with
    // `--index-path` into a URL.  Under `--offline` that is the saved
    // copy, and the error names the URL that has none.
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("app");
    write_root_manifest(
        &root,
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = "10.2.1"
"#,
    );
    write_workspace_config(
        &root,
        r#"[source-replacement]
"./mirror" = { index-url = "https://example.com/index" }
"#,
    );
    let user_home = TempDir::new().unwrap();
    assert_fs::fixture::ChildPath::new(user_home.path().join("config.toml"))
        .write_str(&trust_table(&root))
        .unwrap();
    let assertion = cabin_with_config()
        .args(["build", "--offline", "--manifest-path"])
        .arg(root.join("cabin.toml"))
        .args(["--index-path", "./mirror"])
        .arg("--build-dir")
        .arg(root.join("build"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("`https://example.com/index/` was not saved"),
        "diagnostic should name the offending URL, got: {stderr}"
    );
}

#[test]
fn metadata_succeeds_when_only_inactive_dep_mismatches_patch_version() {
    // The only `fmt` edge is a dev dependency (`>=99`) the 0.1.0
    // fork cannot satisfy.  Dev dependencies are inactive for a
    // default invocation, so patch validation must skip the edge.
    // End-to-end counterpart to the cabin-workspace patch-gating
    // tests.
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("app");
    write_root_manifest(
        &root,
        r#"[package]
name = "app"
version = "0.1.0"

[dev-dependencies]
fmt = ">=99"

[patch]
fmt = { path = "../fmt" }
"#,
    );
    write_patched_fork(
        parent.path(),
        "fmt",
        r#"[package]
name = "fmt"
version = "0.1.0"
"#,
    );
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(root.join("cabin.toml"))
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let patches = value["patches"].as_array().expect("patches array");
    assert_eq!(patches.len(), 1);
    assert_eq!(patches[0]["package"].as_str(), Some("fmt"));
    assert_eq!(patches[0]["version"].as_str(), Some("0.1.0"));
}

#[test]
fn resolve_includes_versioned_deps_introduced_by_patched_manifest() {
    // Regression: a patched fork's own `[dependencies]` were dropped
    // from the resolver input.  The root declares only the patched
    // `fmt`; the fork depends on registry-only `spdlog`, which
    // `cabin resolve` must include.
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("app");
    write_root_manifest(
        &root,
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"

[patch]
fmt = { path = "../fmt-fork" }
"#,
    );
    write_patched_fork(
        parent.path(),
        "fmt-fork",
        r#"[package]
name = "fmt"
version = "10.2.1"

[dependencies]
spdlog = ">=1.13.0 <2.0.0"
"#,
    );
    parent
        .child("index/spdlog.json")
        .write_str(SPDLOG_INDEX)
        .unwrap();
    parent.child("index/fmt.json").write_str(FMT_INDEX).unwrap();
    let value = run_json(
        cabin()
            .args(["resolve", "--manifest-path"])
            .arg(root.join("cabin.toml"))
            .arg("--index-path")
            .arg(parent.path().join("index"))
            .args(["--format", "json"]),
    );
    let names: Vec<&str> = value["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"spdlog"),
        "spdlog must enter resolution through the patched fmt manifest, got: {names:?}"
    );
}

#[test]
fn vendor_requires_index_for_versioned_deps_introduced_by_patched_manifest() {
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("app");
    write_root_manifest(
        &root,
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"

[patch]
fmt = { path = "../fmt-fork" }
"#,
    );
    write_patched_fork(
        parent.path(),
        "fmt-fork",
        r#"[package]
name = "fmt"
version = "10.2.1"

[dependencies]
spdlog = ">=1.13.0 <2.0.0"
"#,
    );
    let assertion = cabin()
        .args(["vendor", "--offline", "--manifest-path"])
        .arg(root.join("cabin.toml"))
        .arg(parent.path().join("vendor"))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("https://registry.cabinpkg.com/"),
        "patched manifest's registry deps should require an index: {stderr}"
    );
}

#[test]
fn source_replacement_does_not_leak_into_package_metadata() {
    for (standard, source) in [
        (r#"c-standard = "c17""#, "src/lib.c"),
        (r#"cxx-standard = "c++17""#, "src/lib.cc"),
    ] {
        let dir = TempDir::new().unwrap();
        write_root_manifest(
            dir.path(),
            &format!(
                r#"[package]
name = "demo"
version = "0.1.0"
{standard}

[target.demo]
type = "library"
sources = ["{source}"]
"#
            ),
        );
        dir.child(source)
            .write_str("int demo(void) { return 0; }\n")
            .unwrap();
        write_workspace_config(
            dir.path(),
            r#"[source-replacement]
"https://example.com/index" = { index-path = "../mirror" }
"#,
        );
        let manifest = dir.path().join("cabin.toml");
        let metadata = cabin_with_config()
            .args(["metadata", "--manifest-path"])
            .arg(&manifest)
            .assert()
            .success();
        let value: serde_json::Value =
            serde_json::from_slice(&metadata.get_output().stdout).unwrap();
        assert_eq!(
            value["source_replacements"][0]["original"],
            "https://example.com/index"
        );

        let (body, _) = super::config::package_ignoring_config(&manifest);
        assert!(!body.contains("source-replacement"), "{body}");
        assert!(!body.contains("https://example.com/index"), "{body}");
    }
}

/// A dormant patch - nothing in the invocation depends on its name -
/// must not fail the build over its fork's own versioned deps: they
/// are deliberately never resolved, so the strict workspace reload
/// cannot require them.
#[test]
fn build_tolerates_dormant_patch_with_versioned_deps() {
    require_cxx_build_tools();
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("app");
    write_root_manifest(
        &root,
        r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[patch]
ghost = { path = "../ghost-fork" }

[target.app]
type = "executable"
sources = ["src/main.cc"]
"#,
    );
    assert_fs::fixture::ChildPath::new(root.join("src/main.cc"))
        .write_str("int main() { return 0; }\n")
        .unwrap();
    write_patched_fork(
        parent.path(),
        "ghost-fork",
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
    );
    assert_fs::fixture::ChildPath::new(parent.path().join("ghost-fork/src/ghost.cc"))
        .write_str("void g() {}\n")
        .unwrap();
    cabin()
        .args(["build", "--manifest-path"])
        .arg(root.join("cabin.toml"))
        .arg("--build-dir")
        .arg(root.join("build"))
        .assert()
        .success();
}

/// An index-discovered fork's *path dependency* declaring registry
/// dependencies is invisible to both the fork-manifest fold and the
/// pre-resolve closure pass (the fork was not reachable yet), so
/// those dependencies must be folded from the fork's island - and a
/// path dependency naming another patched package chains that patch,
/// whose own island then contributes deps of its own (fixed point).
/// Both registry deps must land in the resolution: dropping them was
/// silent (nothing errored; the edges just vanished).
#[test]
fn activated_fork_path_deps_fold_registry_and_chained_patch_deps() {
    require_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    for (dir_name, manifest) in [
        (
            "aaa",
            r#"[package]
name = "acme/aaa"
version = "1.0.0"
license = "MIT"
cxx-standard = "c++17"

[dependencies]
"acme/bbb" = ">=1"

[target.aaa]
type = "library"
sources = ["src/lib.cc"]
"#,
        ),
        (
            "bbb",
            r#"[package]
name = "acme/bbb"
version = "1.0.0"
license = "MIT"
cxx-standard = "c++17"

[target.bbb]
type = "library"
sources = ["src/lib.cc"]
"#,
        ),
        (
            "ccc",
            r#"[package]
name = "acme/ccc"
version = "1.0.0"
license = "MIT"
cxx-standard = "c++17"

[target.ccc]
type = "library"
sources = ["src/lib.cc"]
"#,
        ),
        (
            "ddd",
            r#"[package]
name = "acme/ddd"
version = "1.0.0"
license = "MIT"
cxx-standard = "c++17"

[target.ddd]
type = "library"
sources = ["src/lib.cc"]
"#,
        ),
    ] {
        let pkg_root = tmp.path().join(format!("src-{dir_name}"));
        assert_fs::fixture::ChildPath::new(pkg_root.join("cabin.toml"))
            .write_str(manifest)
            .unwrap();
        assert_fs::fixture::ChildPath::new(pkg_root.join("src/lib.cc"))
            .write_str("int x() { return 0; }\n")
            .unwrap();
        cabin()
            .args(["publish", "--no-verify", "--manifest-path"])
            .arg(pkg_root.join("cabin.toml"))
            .arg("--registry-dir")
            .arg(tmp.path().join("registry"))
            .assert()
            .success();
    }

    // The fork of bbb pulls in local xxx, which declares a registry
    // dep (ccc) and a dep on the patched ppp; ppp's fork declares a
    // registry dep of its own (ddd).
    for (dir, manifest) in [
        (
            "bbb-fork",
            r#"[package]
name = "acme/bbb"
version = "1.0.0"
license = "MIT"
cxx-standard = "c++17"

[dependencies]
xxx = { path = "../xxx" }

[target.bbb]
type = "library"
sources = ["src/lib.cc"]
"#,
        ),
        (
            "xxx",
            r#"[package]
name = "xxx"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
"acme/ccc" = ">=1"
"acme/ppp" = ">=1"

[target.xxx]
type = "library"
sources = ["src/lib.cc"]
"#,
        ),
        (
            "ppp-fork",
            r#"[package]
name = "acme/ppp"
version = "1.0.0"
license = "MIT"
cxx-standard = "c++17"

[dependencies]
"acme/ddd" = ">=1"

[target.ppp]
type = "library"
sources = ["src/lib.cc"]
"#,
        ),
    ] {
        assert_fs::fixture::ChildPath::new(tmp.path().join(dir).join("cabin.toml"))
            .write_str(manifest)
            .unwrap();
        assert_fs::fixture::ChildPath::new(tmp.path().join(dir).join("src/lib.cc"))
            .write_str("int y() { return 0; }\n")
            .unwrap();
    }
    assert_fs::fixture::ChildPath::new(tmp.path().join("app/cabin.toml"))
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
"acme/aaa" = ">=1"

[patch]
"acme/bbb" = { path = "../bbb-fork" }
"acme/ppp" = { path = "../ppp-fork" }

[target.app]
type = "executable"
sources = ["src/main.cc"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(tmp.path().join("app/src/main.cc"))
        .write_str("int main() { return 0; }\n")
        .unwrap();

    cabin()
        .args(["build", "--offline", "--manifest-path"])
        .arg(tmp.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(tmp.path().join("registry"))
        .arg("--cache-dir")
        .arg(tmp.path().join("cache"))
        .arg("--build-dir")
        .arg(tmp.path().join("build"))
        .assert()
        .success();

    let lockfile = std::fs::read_to_string(tmp.path().join("app/cabin.lock")).unwrap();
    for name in ["acme/ccc", "acme/ddd"] {
        assert!(
            lockfile.contains(&format!("name = \"{name}\"")),
            "expected {name} in the lockfile; a dropped fork-island dep is silent: {lockfile}"
        );
    }
}

/// A patched name selected only through a replaced upstream's dead
/// index edges stays dormant: `app -> aaa -> ppp` activates ppp's
/// fork through a live edge, but upstream ppp's `bbb` edge dies with
/// the replacement (the fork drops it), so bbb's patch must not
/// activate.  Its fork declares a dependency that exists nowhere -
/// if activation leaks through the dead edge, resolution fails on
/// that name and this build breaks.
#[test]
fn dead_upstream_edges_of_activated_forks_do_not_activate_patches() {
    require_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    for (dir_name, manifest) in [
        (
            "aaa",
            r#"[package]
name = "acme/aaa"
version = "1.0.0"
license = "MIT"
cxx-standard = "c++17"

[dependencies]
"acme/ppp" = ">=1"

[target.aaa]
type = "library"
sources = ["src/lib.cc"]
"#,
        ),
        (
            "ppp",
            r#"[package]
name = "acme/ppp"
version = "1.0.0"
license = "MIT"
cxx-standard = "c++17"

[dependencies]
"acme/bbb" = ">=1"

[target.ppp]
type = "library"
sources = ["src/lib.cc"]
"#,
        ),
        (
            "bbb",
            r#"[package]
name = "acme/bbb"
version = "1.0.0"
license = "MIT"
cxx-standard = "c++17"

[target.bbb]
type = "library"
sources = ["src/lib.cc"]
"#,
        ),
    ] {
        let pkg_root = tmp.path().join(format!("src-{dir_name}"));
        assert_fs::fixture::ChildPath::new(pkg_root.join("cabin.toml"))
            .write_str(manifest)
            .unwrap();
        assert_fs::fixture::ChildPath::new(pkg_root.join("src/lib.cc"))
            .write_str("int x() { return 0; }\n")
            .unwrap();
        cabin()
            .args(["publish", "--no-verify", "--manifest-path"])
            .arg(pkg_root.join("cabin.toml"))
            .arg("--registry-dir")
            .arg(tmp.path().join("registry"))
            .assert()
            .success();
    }
    for (dir, manifest) in [
        (
            "ppp-fork",
            r#"[package]
name = "acme/ppp"
version = "1.0.0"
license = "MIT"
cxx-standard = "c++17"

[target.ppp]
type = "library"
sources = ["src/lib.cc"]
"#,
        ),
        (
            "bbb-fork",
            r#"[package]
name = "acme/bbb"
version = "1.0.0"
license = "MIT"
cxx-standard = "c++17"

[dependencies]
"acme/never-published" = ">=1"

[target.bbb]
type = "library"
sources = ["src/lib.cc"]
"#,
        ),
    ] {
        assert_fs::fixture::ChildPath::new(tmp.path().join(dir).join("cabin.toml"))
            .write_str(manifest)
            .unwrap();
        assert_fs::fixture::ChildPath::new(tmp.path().join(dir).join("src/lib.cc"))
            .write_str("int y() { return 0; }\n")
            .unwrap();
    }
    assert_fs::fixture::ChildPath::new(tmp.path().join("app/cabin.toml"))
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
"acme/aaa" = ">=1"

[patch]
"acme/ppp" = { path = "../ppp-fork" }
"acme/bbb" = { path = "../bbb-fork" }

[target.app]
type = "executable"
sources = ["src/main.cc"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(tmp.path().join("app/src/main.cc"))
        .write_str("int main() { return 0; }\n")
        .unwrap();

    cabin()
        .args(["build", "--offline", "--manifest-path"])
        .arg(tmp.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(tmp.path().join("registry"))
        .arg("--cache-dir")
        .arg(tmp.path().join("cache"))
        .arg("--build-dir")
        .arg(tmp.path().join("build"))
        .assert()
        .success();
}

/// A patch discovered only through an index edge is validated
/// against that edge's requirement: the local graph never
/// saw `aaa`'s `bbb >= 2` (aaa is index-only), so resolution, which
/// offers the fork as the only `bbb`, refuses the mismatch and names
/// the local supply.
#[test]
fn transitive_activation_validates_fork_version() {
    let dir = TempDir::new().unwrap();
    let index = dir.path().join("index");
    assert_fs::fixture::ChildPath::new(index.join("aaa.json"))
        .write_str(
            r#"{
  "schema": 1,
  "name": "aaa",
  "versions": {
    "1.0.0": { "license": "MIT", "dependencies": { "bbb": ">=2" }, "yanked": false }
  }
}"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(index.join("bbb.json"))
        .write_str(
            r#"{
  "schema": 1,
  "name": "bbb",
  "versions": { "2.0.0": { "license": "MIT", "dependencies": {}, "yanked": false } }
}"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("bbb-fork/cabin.toml"))
        .write_str(
            r#"[package]
name = "bbb"
version = "1.0.0"

[target.bbb]
type = "library"
sources = ["src/bbb.c"]
c-standard = "c11"
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("bbb-fork/src/bbb.c"))
        .write_str("void b(void) {}\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/cabin.toml"))
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
aaa = ">=1"

[patch]
bbb = { path = "../bbb-fork" }

[target.app]
type = "executable"
sources = ["src/main.c"]
c-standard = "c11"
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/src/main.c"))
        .write_str("int main(void) { return 0; }\n")
        .unwrap();

    let output = cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(&index)
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    for needle in [
        "depends on bbb >=2.0.0",
        "so no other version can be selected: bbb 1.0.0",
    ] {
        assert!(stderr.contains(needle), "expected {needle:?} in: {stderr}");
    }
}

fn write_registry_patch_chain(root: &Path, base: &str) {
    write_root_manifest(
        root,
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
via = "^1"

[target.app]
type = "executable"
sources = ["main.c"]
c-standard = "c11"

[patch]
source = { path = "source" }
base = { path = "base" }
"#,
    );
    assert_fs::fixture::ChildPath::new(root.join("main.c"))
        .write_str("int main(void) { return 0; }\n")
        .unwrap();
    write_patched_fork(
        root,
        "source",
        r#"[package]
name = "source"
version = "1.0.0"

[dependencies]
base = "^1"

[build-dependencies]
base = { path = "../base" }
"#,
    );
    write_patched_fork(
        root,
        "base",
        &format!(
            r#"[package]
name = "base"
version = "{base}"

[target.base]
type = "library"
sources = ["base.c"]
c-standard = "c11"
"#
        ),
    );
    assert_fs::fixture::ChildPath::new(root.join("base/base.c"))
        .write_str("int base(void) { return 42; }\n")
        .unwrap();
}

#[test]
fn registry_selection_can_backtrack_past_an_incompatible_patch_requirement() {
    for (base, expected) in [("1.2.0-beta.1", "1.0.0"), ("1.2.0", "1.1.0")] {
        let dir = TempDir::new().unwrap();
        dir.child("index/via.json")
            .write_str(
                r#"{"schema": 1, "name": "via", "versions": {
  "1.0.0": {"license": "MIT", "dependencies": {}, "yanked": false},
  "1.1.0": {"license": "MIT", "dependencies": {"source": "^1"}, "yanked": false}
}}"#,
            )
            .unwrap();
        write_registry_patch_chain(dir.path(), base);
        let resolved = run_json(cabin().current_dir(dir.path()).args([
            "resolve",
            "--offline",
            "--index-path",
            "index",
            "--format",
            "json",
        ]));
        let via = resolved["packages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|pkg| pkg["name"] == "via")
            .unwrap();
        assert_eq!(via["version"], expected, "{resolved}");
    }
}

#[test]
fn build_checks_a_patch_requirement_reached_only_after_fetching() {
    require_c_and_cxx_build_tools();
    let build = |base: &str| {
        let dir = TempDir::new().unwrap();
        write_registry_patch_chain(dir.path(), base);
        let index = dir.path().join("index");
        let archive = make_archive(
            &index.join("via.zip"),
            &[(
                "cabin.toml",
                r#"[package]
name = "via"
version = "1.0.0"

[dependencies]
source = "^1"
"#,
            )],
        );
        // Only the fetched manifest names the patched dependency.
        write_index_entry(&index, "via", "1.0.0", "{}", &archive, "via.zip");
        cabin()
            .current_dir(dir.path())
            .args(["build", "--offline", "--index-path", "index"])
            .assert()
    };
    build("1.2.0").success();
    let failed = build("1.2.0-beta.1")
        .failure()
        .stdout("")
        .stderr(predicate::str::contains("Compiling").not());
    let stderr = stderr_with_wrapping_joined(&failed);
    assert_eq!(
        stderr
            .matches("doesnotsatisfydependencyrequirement`^1`")
            .count(),
        1,
        "{stderr}"
    );
}

/// A registry-reached fork's feature may enable a path dependency gated
/// to another platform: resolution covers every platform, so the
/// dependency loads and resolves rather than reading as undeclared.
#[test]
fn registry_reached_fork_feature_naming_a_gated_off_path_dep_resolves() {
    let other_os = if std::env::consts::OS == "linux" {
        "macos"
    } else {
        "linux"
    };
    let dir = TempDir::new().unwrap();
    dir.child("index/aaa.json")
        .write_str(
            r#"{"schema": 1, "name": "aaa",
  "versions": {"1.0.0": { "license": "MIT","dependencies": {"bbb": ">=1"}, "yanked": false}}}"#,
        )
        .unwrap();
    dir.child("index/bbb.json")
        .write_str(
            r#"{"schema": 1, "name": "bbb",
  "versions": {"1.0.0": { "license": "MIT","dependencies": {}, "yanked": false}}}"#,
        )
        .unwrap();
    dir.child("bbb-fork/cabin.toml")
        .write_str(&format!(
            r#"[package]
name = "bbb"
version = "1.0.0"

[features]
default = ["w"]
w = ["dep:wdep"]

[target.'cfg(os = "{other_os}")'.dependencies]
wdep = {{ path = "../wdep", optional = true }}
"#
        ))
        .unwrap();
    dir.child("wdep/cabin.toml")
        .write_str(
            r#"[package]
name = "wdep"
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
aaa = ">=1"

[patch]
bbb = { path = "../bbb-fork" }
"#,
        )
        .unwrap();

    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .assert()
        .success();
}

#[test]
fn build_explains_why_a_versioned_dependency_cannot_use_an_unpatched_member() {
    let root = TempDir::new().unwrap();
    root.child("index").create_dir_all().unwrap();
    write_root_manifest(
        root.path(),
        r#"[workspace]
members = ["app", "fmt"]
"#,
    );
    write_root_manifest(
        &root.path().join("app"),
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = { version = "^1", optional = true }

[features]
default = ["with-fmt"]
with-fmt = ["dep:fmt"]
"#,
    );
    write_root_manifest(
        &root.path().join("fmt"),
        r#"[package]
name = "fmt"
version = "1.0.0"
"#,
    );

    let run = |command: &str| {
        cabin()
            .current_dir(root.path())
            .args([command, "-p", "app", "--offline", "--index-path", "index"])
            .assert()
    };
    run("resolve").success();
    let failed = run("build").failure().stdout("");
    let stderr = stderr_with_wrapping_joined(&failed);
    assert_eq!(
        stderr.matches("cabin::feature::error").count(),
        1,
        "{stderr}"
    );
    assert!(stderr.contains("versioneddependency`fmt`"), "{stderr}");
    assert!(stderr.contains("localpackage"), "{stderr}");
    assert_eq!(stderr.matches("`[patch]`").count(), 1, "{stderr}");
    assert!(!stderr.contains("didnotselect"), "{stderr}");
}

/// A registry package's edge onto a name the workspace supplies only
/// as a path dependency cannot link, so resolution refuses it and
/// names the `[patch]` that would.
#[test]
fn registry_edge_onto_an_unpatched_local_package_is_refused() {
    let dir = TempDir::new().unwrap();
    dir.child("index/png.json")
        .write_str(
            r#"{"schema": 1, "name": "png",
  "versions": {"1.0.0": { "license": "MIT","dependencies": {"zlib": "^1"}, "yanked": false}}}"#,
        )
        .unwrap();
    dir.child("zlib/cabin.toml")
        .write_str(
            r#"[package]
name = "zlib"
version = "1.2.11"
"#,
        )
        .unwrap();
    dir.child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
png = "^1"
zlib = { path = "../zlib" }
"#,
        )
        .unwrap();

    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "registry package `png` 1.0.0 depends on `zlib`, which this workspace supplies locally without a `[patch]` entry",
        ));
}
