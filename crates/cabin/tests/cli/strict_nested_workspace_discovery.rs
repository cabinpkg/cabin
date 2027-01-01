use super::*;

/// Discovery from inside a `[workspace]` root nested in another
/// errors, whether or not the outer root lists the nested
/// directory as a member.  The error names both roots so the user
/// can pick one with `--manifest-path`.
#[test]
fn metadata_inside_nested_workspace_errors() {
    for outer_members in ["", r#""nested""#] {
        let dir = TempDir::new().unwrap();
        dir.child("outer/cabin.toml")
            .write_str(&format!("[workspace]\nmembers = [{outer_members}]\n"))
            .unwrap();
        dir.child("outer/nested/cabin.toml")
            .write_str("[workspace]\nmembers = []\n")
            .unwrap();
        let assertion = cabin()
            .current_dir(dir.path().join("outer/nested"))
            .args(["metadata"])
            .assert()
            .failure();
        let stderr = stderr_with_wrapping_joined(&assertion);
        let nearest = host_path("outer/nested/cabin.toml");
        let (before, outer) = stderr
            .split_once(&format!("{nearest}butouterworkspaceis"))
            .unwrap_or_else(|| panic!("members = [{outer_members}]: {stderr}"));
        assert!(
            before.contains("nestedworkspacedetected:nearestworkspaceis")
                && outer.contains(&host_path("/outer/cabin.toml")),
            "members = [{outer_members}]: {stderr}"
        );
    }
}

/// `cabin update --package <name>` only refreshes direct
/// versioned deps.  Even though `spdlog` is locked as `fmt`'s
/// transitive dependency, the CLI rejects it explicitly.
#[test]
fn update_package_rejects_transitive() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"
"#,
        )
        .unwrap();
    dir.child("index/fmt.json")

            .write_str(r#"{
                "schema": 1,
                "name": "fmt",
                "versions": {
                    "10.2.1": { "license": "MIT", "dependencies": { "spdlog": "^1" }, "yanked": false, "revision": "0000000000000000", "revisions": { "0000000000000000": { "checksum": "sha256:0000000000000000000000000000000000000000000000000000000000000000", "published-at": "2026-01-01T00:00:00Z", "source": { "type": "archive", "path": "unfetched.zip", "format": "zip" } } } }
                }
            }"#)

            .unwrap();
    dir.child("index/spdlog.json")
        .write_str(
            r#"{ "schema": 1, "name": "spdlog", "versions": { "1.0.0": { "license": "MIT", "dependencies": {} } } }"#,
        )
        .unwrap();
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .assert()
        .success();
    dir.child("cabin.lock")
        .assert(predicate::str::contains("name = \"spdlog\""));
    cabin()
        .args(["update", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["--package", "spdlog", "--index-path"])
        .arg(dir.path().join("index"))
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "only refreshes direct dependencies",
        ));
}
