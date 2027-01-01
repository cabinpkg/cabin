use serde_json::json;

use super::*;

/// A workspace with the members `alpha`, `beta` and `gamma`, each with one
/// executable.
pub(crate) fn write_three_member_workspace(root: &Path) {
    write(
        root,
        "cabin.toml",
        "[workspace]\nmembers = [\"packages/*\"]\n",
    );
    for name in ["alpha", "beta", "gamma"] {
        write(
            root,
            &format!("packages/{name}/cabin.toml"),
            &format!(
                r#"[package]
name = "{name}"
version = "0.1.0"
cxx-standard = "c++17"

[target.{name}]
type = "executable"
sources = ["src/main.cc"]
"#
            ),
        );
        write(root, &format!("packages/{name}/src/main.cc"), HELLO_MAIN_CC);
    }
}

/// `cabin <args>` on the root manifest in `dir`.
pub(crate) fn cabin_on_root(dir: &TempDir, args: &[&str]) -> Command {
    let mut command = cabin();
    command
        .args(args)
        .arg("--manifest-path")
        .arg(dir.path().join("cabin.toml"));
    command
}

#[test]
fn metadata_reports_workspace_members_default_excluded_selected() {
    let dir = TempDir::new().unwrap();
    write_three_member_workspace(dir.path());
    write(
        dir.path(),
        "cabin.toml",
        r#"[workspace]
members = ["packages/*"]
default-members = ["packages/alpha"]
exclude = ["packages/gamma"]
"#,
    );
    let value = run_metadata(&dir.path().join("cabin.toml"));
    let ws = &value["workspace"];
    assert_eq!(ws["members"], json!(["alpha", "beta"]));
    assert_eq!(ws["default_members"], json!(["alpha"]));
    assert_eq!(ws["excluded_members"], json!([host_path("packages/gamma")]));
    // No CLI selection flags + default-members declared = the
    // current-package fallback selects default-members.
    assert_eq!(ws["selected_packages"], json!(["alpha"]));
}

#[test]
fn metadata_inside_member_directory_finds_root() {
    let dir = TempDir::new().unwrap();
    write_three_member_workspace(dir.path());
    let json = run_json(
        cabin()
            .current_dir(dir.path().join("packages/beta"))
            .args(["metadata"]),
    );
    let ws = &json["workspace"];
    assert!(
        !ws.is_null(),
        "workspace section missing — root discovery failed"
    );
    assert!(ws.get("default_members").is_none());
    assert!(ws.get("excluded_members").is_none());
    let root = ws["root"].as_str().unwrap();
    assert!(
        root.ends_with(dir.path().file_name().unwrap().to_str().unwrap()),
        "root mismatch: {root}"
    );
}

#[test]
fn metadata_workspace_flag_selects_all_members_minus_exclude() {
    let dir = TempDir::new().unwrap();
    write_three_member_workspace(dir.path());
    let json = run_json(&mut cabin_on_root(
        &dir,
        &["metadata", "--workspace", "--exclude", "beta"],
    ));
    assert_eq!(
        json["workspace"]["selected_packages"],
        json!(["alpha", "gamma"])
    );
}

#[test]
fn metadata_explicit_packages_selects_named_members() {
    let dir = TempDir::new().unwrap();
    write_three_member_workspace(dir.path());
    let json = run_json(&mut cabin_on_root(
        &dir,
        &["metadata", "-p", "alpha", "-p", "gamma"],
    ));
    assert_eq!(
        json["workspace"]["selected_packages"],
        json!(["alpha", "gamma"])
    );
}

/// `cabin fetch` refuses the name too, although no member here has a
/// versioned dependency and there is nothing to fetch.
#[test]
fn an_unknown_package_is_refused() {
    let dir = TempDir::new().unwrap();
    write_three_member_workspace(dir.path());
    for command in ["metadata", "build", "fetch"] {
        cabin_on_root(&dir, &[command, "-p", "nope"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("not a member"));
    }
}

/// Selection matches names exactly, so a spelling outside the package
/// grammar is refused up front with the lowercase suggestion rather
/// than folded onto the `alpha` member.
#[test]
fn metadata_mixed_case_package_selection_is_refused() {
    let dir = TempDir::new().unwrap();
    write_three_member_workspace(dir.path());
    for selection in [&["-p", "Alpha"][..], &["--workspace", "--exclude", "Alpha"]] {
        cabin_on_root(&dir, &["metadata"])
            .args(selection)
            .assert()
            .failure()
            .stderr(predicate::str::contains(r#"did you mean "alpha"?"#));
    }
}

#[test]
fn metadata_default_members_mode_errors_when_undeclared() {
    let dir = TempDir::new().unwrap();
    write_three_member_workspace(dir.path());
    cabin_on_root(&dir, &["metadata", "--default-members"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--default-members requires a non-empty `default-members` array",
        ));
}

#[test]
fn exclude_needs_workspace_or_default_members() {
    let dir = TempDir::new().unwrap();
    write_three_member_workspace(dir.path());
    for selection in [
        &["-p", "alpha", "--exclude", "beta"][..],
        &["--exclude", "beta"],
    ] {
        cabin_on_root(&dir, &["metadata"])
            .args(selection)
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "--exclude requires --workspace or --default-members",
            ));
    }
}

#[test]
fn workspace_default_member_missing_member_errors() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/*"]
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
    cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "workspace default member `packages/missing` is not a workspace member",
        ));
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
    cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("packages/missing"));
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
        .write_str("[workspace]\nmembers = []\n")
        .unwrap();
    cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("nested workspace"));
}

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

#[test]
fn workspace_dependency_inheritance_resolves_in_metadata() {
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
    let json = run_metadata(&dir.path().join("cabin.toml"));
    let deps = package_in(&json, "app")["dependencies"].as_array().unwrap();
    assert_eq!(deps.len(), 1);
    // The Workspace marker has been resolved into a Version
    // source by the workspace loader.
    assert_eq!(deps[0]["kind"], "version");
}

#[test]
fn workspace_dependency_unresolved_errors() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/app"]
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
    cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "dependency `fmt` uses workspace = true under [dependencies] in package `app`, but \
             [workspace.dependencies] of",
        ));
}

/// Which of the three members `cabin build <args>` builds.
fn built_members(args: &[&str]) -> Vec<&'static str> {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_three_member_workspace(dir.path());
    let build_dir = dir.path().join("build");
    cabin_on_root(&dir, &["build"])
        .args(args)
        .arg("--build-dir")
        .arg(&build_dir)
        .assert()
        .success();
    let packages = build_dir.join("dev/packages");
    ["alpha", "beta", "gamma"]
        .into_iter()
        .filter(|name| {
            let program = packages.join(name).join(host_exe(name));
            assert_eq!(program.exists(), program.is_file(), "{name}");
            program.exists()
        })
        .collect()
}

#[test]
fn build_workspace_flag_builds_every_member() {
    assert_eq!(built_members(&["--workspace"]), ["alpha", "beta", "gamma"]);
}

#[test]
fn build_with_explicit_packages_builds_only_those() {
    assert_eq!(built_members(&["-p", "beta"]), ["beta"]);
}

#[test]
fn build_workspace_with_exclude_skips_member() {
    assert_eq!(
        built_members(&["--workspace", "--exclude", "gamma"]),
        ["alpha", "beta"]
    );
}

#[test]
fn publish_in_workspace_requires_explicit_selection() {
    let dir = TempDir::new().unwrap();
    write_three_member_workspace(dir.path());
    // The registry rejects bare names, so the published member must be
    // scoped; its bare siblings stay local-only.
    assert_fs::fixture::ChildPath::new(dir.path().join("packages/alpha/cabin.toml"))
        .write_str(
            r#"[package]
name = "acme/alpha"
version = "0.1.0"
license = "MIT"
cxx-standard = "c++17"

[target.alpha]
type = "executable"
sources = ["src/main.cc"]
"#,
        )
        .unwrap();
    let registry = dir.path().join("registry");

    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .failure()
        .stderr(predicate::str::contains("--package <name>"));

    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["-p", "acme/alpha", "--registry-dir"])
        .arg(&registry)
        .assert()
        .success();
    assert!(registry.join("packages/acme/alpha.json").is_file());
}
