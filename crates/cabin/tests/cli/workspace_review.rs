use super::*;

fn write_three_member_workspace_no_default(root: &Path) {
    assert_fs::fixture::ChildPath::new(root.join("cabin.toml"))
        .write_str(
            r#"[workspace]
members = ["packages/*"]
"#,
        )
        .unwrap();
    for name in ["alpha", "beta", "gamma"] {
        assert_fs::fixture::ChildPath::new(root.join(format!("packages/{name}/cabin.toml")))
            .write_str(&format!(
                r#"[package]
name = "{name}"
version = "0.1.0"
cxx-standard = "c++17"

[target.{name}]
type = "executable"
sources = ["src/main.cc"]
"#
            ))
            .unwrap();
        assert_fs::fixture::ChildPath::new(root.join(format!("packages/{name}/src/main.cc")))
            .write_str(HELLO_MAIN_CC)
            .unwrap();
    }
}

#[test]
fn member_with_parent_dir_rejected_at_cli() {
    let dir = TempDir::new().unwrap();
    let workspace_dir = dir.path().join("ws");
    let outside_dir = dir.path().join("outside");
    assert_fs::fixture::ChildPath::new(&workspace_dir)
        .create_dir_all()
        .unwrap();
    assert_fs::fixture::ChildPath::new(&outside_dir)
        .create_dir_all()
        .unwrap();
    assert_fs::fixture::ChildPath::new(workspace_dir.join("cabin.toml"))
        .write_str(
            r#"[workspace]
members = ["../outside"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(outside_dir.join("cabin.toml"))
        .write_str(
            r#"[package]
name = "sneaky"
version = "0.1.0"
"#,
        )
        .unwrap();
    cabin()
        .args(["metadata", "--manifest-path"])
        .arg(workspace_dir.join("cabin.toml"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("workspace.members"))
        .stderr(predicate::str::contains("../outside"));
}

#[test]
fn exclude_absolute_path_rejected_at_cli() {
    let dir = TempDir::new().unwrap();
    // Absoluteness is platform-specific: `/tmp/outside` is not
    // absolute on Windows (no drive), so use a host-absolute path
    // (with TOML backslash escaping) to exercise the same rejection
    // branch on every host.
    let absolute_exclude = if cfg!(windows) {
        r"C:\\tmp\\outside"
    } else {
        "/tmp/outside"
    };
    dir.child("cabin.toml")
        .write_str(&format!(
            r#"[workspace]
members = ["packages/keep"]
exclude = ["{absolute_exclude}"]
"#
        ))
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
        .stderr(predicate::str::contains("workspace.exclude"));
}

/// Building a package whose dep tree has no C/C++ targets must not
/// build every other package.
#[test]
fn select_package_without_cpp_target_errors_clearly() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/*"]
"#,
        )
        .unwrap();
    // empty: declares no targets at all.
    dir.child("packages/empty/cabin.toml")
        .write_str(
            r#"[package]
name = "empty"
version = "0.1.0"
"#,
        )
        .unwrap();
    dir.child("packages/peer/cabin.toml")
        .write_str(
            r#"[package]
name = "peer"
version = "0.1.0"
cxx-standard = "c++17"

[target.peer]
type = "executable"
sources = ["src/main.cc"]
"#,
        )
        .unwrap();
    dir.child("packages/peer/src/main.cc")
        .write_str(HELLO_MAIN_CC)
        .unwrap();
    let build_dir = dir.path().join("build");
    cabin()
        .args(["build", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["-p", "empty", "--build-dir"])
        .arg(&build_dir)
        .assert()
        .failure()
        .stderr(predicate::str::contains("no C/C++ targets"));
    assert!(
        !build_dir.join("dev/packages/peer/peer").exists(),
        "selecting `empty` must not have built `peer`"
    );
}

/// `cabin fetch -p missing` must fail at the selection-validation
/// step even when the workspace has no versioned dependencies (and
/// thus no fetch happens).
#[test]
fn fetch_unknown_package_errors_without_versioned_deps() {
    let dir = TempDir::new().unwrap();
    write_three_member_workspace_no_default(dir.path());
    cabin()
        .args(["fetch", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["-p", "missing"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not a member"));
}

/// A pure workspace resolves under the synthetic `cabin/workspace`
/// root, so a dependency on that name - direct or from an index
/// package - is refused rather than resolved to an index package
/// the lockfile could not tell apart from the root.
#[test]
fn resolve_pure_workspace_refuses_an_index_naming_the_synthetic_root() {
    // (member dependency, index package, that package's dependencies)
    let cases = [
        ("cabin/workspace", "cabin/workspace", "{}"),
        ("acme/a", "acme/a", r#"{ "cabin/workspace": "*" }"#),
    ];
    for (dependency, indexed, indexed_deps) in cases {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str("[workspace]\nmembers = [\"packages/app\"]\n")
            .unwrap();
        dir.child("packages/app/cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
"{dependency}" = "^1"
"#
            ))
            .unwrap();
        dir.child(format!("index/{indexed}.json"))
            .write_str(&format!(
                r#"{{
                    "schema": 1,
                    "name": "{indexed}",
                    "versions": {{
                        "1.0.0": {{
                            "license": "MIT",
                            "dependencies": {indexed_deps},
                            "yanked": false,
                            "revision": "0000000000000000",
                            "revisions": {{
                                "0000000000000000": {{
                                    "checksum": "sha256:0000000000000000000000000000000000000000000000000000000000000000",
                                    "published-at": "2026-01-01T00:00:00Z",
                                    "source": {{ "type": "archive", "path": "unfetched.zip", "format": "zip" }}
                                }}
                            }}
                        }}
                    }}
                }}"#
            ))
            .unwrap();
        cabin()
            .args(["resolve", "--manifest-path"])
            .arg(dir.path().join("cabin.toml"))
            .arg("--index-path")
            .arg(dir.path().join("index"))
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "a dependency names \"cabin/workspace\", the name Cabin reserves",
            ));
    }
}

/// `cabin resolve` over a pure-workspace root (no `[package]`)
/// collects member versioned deps and writes a lockfile.
#[test]
fn resolve_pure_workspace_root_with_member_versioned_deps() {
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
fmt = ">=10.0.0 <11.0.0"
"#,
        )
        .unwrap();
    // A minimal local index with a single fmt version that
    // satisfies the requirement.
    dir.child("index/fmt.json")

            .write_str(r#"{
                "schema": 1,
                "name": "fmt",
                "versions": {
                    "10.2.1": {
                        "license": "MIT",
                        "dependencies": {},
                        "yanked": false,
                        "revision": "0000000000000000",
                        "revisions": {
                            "0000000000000000": {
                                "checksum": "sha256:0000000000000000000000000000000000000000000000000000000000000000",
                                "published-at": "2026-01-01T00:00:00Z",
                                "source": { "type": "archive", "path": "unfetched.zip", "format": "zip" }
                            }
                        }
                    }
                }
            }"#)

            .unwrap();
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .assert()
        .success();
    let lockfile = fs::read_to_string(dir.path().join("cabin.lock")).unwrap();
    assert!(
        lockfile.contains(r#"name = "fmt""#),
        "lockfile missing fmt: {lockfile}"
    );
}

/// `cabin resolve -p app` selects exactly one member's deps.  With
/// only `app` selected, sibling members' requirements do not
/// contribute.
#[test]
fn resolve_explicit_package_selection() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/app", "packages/sibling"]
"#,
        )
        .unwrap();
    dir.child("packages/app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"
"#,
        )
        .unwrap();
    // `unknown` is absent from the index, so resolution fails if
    // `sibling`'s requirements contribute.
    dir.child("packages/sibling/cabin.toml")
        .write_str(
            r#"[package]
name = "sibling"
version = "0.1.0"

[dependencies]
unknown = ">=1"
"#,
        )
        .unwrap();
    dir.child("index/fmt.json")

            .write_str(r#"{
                "schema": 1,
                "name": "fmt",
                "versions": {
                    "10.2.1": {
                        "license": "MIT",
                        "dependencies": {},
                        "yanked": false,
                        "revision": "0000000000000000",
                        "revisions": {
                            "0000000000000000": {
                                "checksum": "sha256:0000000000000000000000000000000000000000000000000000000000000000",
                                "published-at": "2026-01-01T00:00:00Z",
                                "source": { "type": "archive", "path": "unfetched.zip", "format": "zip" }
                            }
                        }
                    }
                }
            }"#)

            .unwrap();
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["-p", "app", "--index-path"])
        .arg(dir.path().join("index"))
        .assert()
        .success();
    let lockfile = fs::read_to_string(dir.path().join("cabin.lock")).unwrap();
    assert!(lockfile.contains(r#"name = "fmt""#));
    assert!(!lockfile.contains("unknown"));
}

#[test]
fn update_package_flag_takes_a_dependency_not_a_member() {
    // On `cabin update`, `--package <name>` refreshes a direct
    // versioned dependency; member scoping uses `--workspace`,
    // `--default-members`, and `--exclude`, not `-p`.  The
    // workspace here declares no versioned deps, so any
    // `--package` value is rejected as "not a direct versioned
    // dependency" rather than "not a member".
    let dir = TempDir::new().unwrap();
    write_three_member_workspace_no_default(dir.path());
    cabin()
        .args(["update", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["--package", "anything"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "not a direct versioned dependency",
        ));
}

/// Which of the members `cabin tree <args>` shows when it runs in `cwd`.
fn shown_members(root: &Path, cwd: &str, args: &[&str]) -> Vec<&'static str> {
    let output = cabin()
        .current_dir(root.join(cwd))
        .arg("tree")
        .args(args)
        .assert()
        .success();
    let tree = String::from_utf8_lossy(&output.get_output().stdout).into_owned();
    ["alpha", "beta", "delta", "gamma"]
        .into_iter()
        .filter(|name| tree.lines().any(|line| line.starts_with(name)))
        .collect()
}

#[test]
fn a_command_inside_a_member_acts_on_that_member() {
    let dir = TempDir::new().unwrap();
    write_three_member_workspace_no_default(dir.path());
    dir.child("docs").create_dir_all().unwrap();
    let all = ["alpha", "beta", "gamma"];
    for (cwd, args, members) in [
        ("packages/beta", &[][..], &["beta"][..]),
        ("packages/beta/src", &[], &["beta"]),
        (
            ".",
            &["--manifest-path", "packages/beta/cabin.toml"],
            &["beta"],
        ),
        (
            "packages/gamma",
            &["--manifest-path", "../beta/cabin.toml"],
            &["beta"],
        ),
        ("packages/beta", &["-p", "alpha"], &["alpha"]),
        ("packages/beta", &["--workspace"], &all),
        (
            "packages/beta",
            &["--manifest-path", "../../cabin.toml"],
            &all,
        ),
        (".", &[], &all),
        ("docs", &[], &all),
    ] {
        assert_eq!(
            shown_members(dir.path(), cwd, args),
            members,
            "{args:?} in {cwd}"
        );
    }

    // A root that is a package itself is a member like the others, unless
    // it says what a command there acts on.
    let root = |extra: &str| {
        dir.child("cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "delta"
version = "0.1.0"

[workspace]
members = ["packages/*"]
{extra}"#
            ))
            .unwrap();
    };
    root("");
    for (cwd, args, members) in [
        (".", &[][..], &["delta"][..]),
        ("docs", &[], &["delta"]),
        (
            "packages/beta",
            &["--manifest-path", "../../cabin.toml"],
            &["delta"],
        ),
        ("packages/beta", &[], &["beta"]),
        (".", &["--workspace"], &["alpha", "beta", "delta", "gamma"]),
    ] {
        assert_eq!(
            shown_members(dir.path(), cwd, args),
            members,
            "{args:?} in {cwd}"
        );
    }
    let package = || {
        let mut command = cabin();
        command
            .current_dir(dir.path())
            .args(["package", "--output-dir", "dist"]);
        command.assert()
    };
    package().success();
    dir.child("dist/delta-0.1.0.zip")
        .assert(predicate::path::is_file());
    cabin()
        .current_dir(dir.path().join("docs"))
        .args(["add", "example/embed@^1"])
        .assert()
        .success();
    dir.child("cabin.toml")
        .assert(predicate::str::contains("\"example/embed\" = \"^1\""));

    root("default-members = [\"packages/alpha\"]\n");
    assert_eq!(shown_members(dir.path(), ".", &[]), ["alpha"]);
    package()
        .failure()
        .stderr(predicate::str::contains("--package <name>"));
    write_three_member_workspace_no_default(dir.path());

    // The description of the workspace does not depend on where it is
    // asked for.
    let metadata = |args: &[&str]| {
        run_json(
            cabin()
                .current_dir(dir.path().join("packages/beta"))
                .arg("metadata")
                .args(args),
        )
    };
    let from_member = metadata(&[]);
    assert_eq!(from_member, metadata(&["--manifest-path", "cabin.toml"]));
    assert_eq!(
        from_member["workspace"]["selected_packages"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

/// When `--manifest-path` names a member of a workspace that does not
/// load, the command reports why, and does not load the member alone.
#[test]
fn a_named_member_reports_what_is_wrong_with_its_workspace() {
    let dir = TempDir::new().unwrap();
    write_three_member_workspace_no_default(dir.path());
    for (root, problem) in [
        (
            "[workspace]\nmembers = [\"packages/*\"]\nmembrs = 1\n",
            "membrs",
        ),
        (
            "[workspace]\nmembers = [\"packages/*\", \"missing\"]\n",
            "missing",
        ),
    ] {
        dir.child("cabin.toml").write_str(root).unwrap();
        cabin()
            .args(["tree", "--manifest-path"])
            .arg(dir.path().join("packages/beta/cabin.toml"))
            .assert()
            .failure()
            .stderr(predicate::str::contains(problem));
    }
}

/// Discovery refuses a root that does not list the package.  With
/// `--manifest-path`, the package loads alone.
#[test]
fn a_named_package_loads_alone_below_a_root_that_does_not_list_it() {
    let dir = TempDir::new().unwrap();
    write_three_member_workspace_no_default(dir.path());
    dir.child("cabin.toml")
        .write_str("[workspace]\nmembers = [\"packages/alpha\"]\n")
        .unwrap();
    cabin()
        .current_dir(dir.path().join("packages/beta"))
        .arg("tree")
        .assert()
        .failure()
        .stderr(predicate::str::contains("is not a member"));
    assert_eq!(
        shown_members(
            dir.path(),
            "packages/beta",
            &["--manifest-path", "cabin.toml"]
        ),
        ["beta"]
    );
    // In a world-writable directory, another user could have written the
    // root manifest, so it is ignored, whether it parses or not.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o1777)).unwrap();
        for planted in ["[workspace]\nmembers = [\"packages/*\"]\n", "[workspace"] {
            dir.child("cabin.toml").write_str(planted).unwrap();
            assert_eq!(
                shown_members(
                    dir.path(),
                    "packages/beta",
                    &["--manifest-path", "cabin.toml"]
                ),
                ["beta"]
            );
        }
    }
}

#[test]
fn the_default_build_directory_is_in_the_workspace_root() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("hello/cabin.toml")
        .write_str(
            r#"[package]
name = "hello"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.hello-c]
type = "executable"
sources = ["src/main.c"]

[target.hello-cxx]
type = "executable"
sources = ["src/main.cc"]
"#,
        )
        .unwrap();
    dir.child("hello/src/main.c")
        .write_str("int main(void) { return 0; }\n")
        .unwrap();
    dir.child("hello/src/main.cc")
        .write_str(HELLO_MAIN_CC)
        .unwrap();
    let in_src = |command: &str| {
        cabin()
            .current_dir(dir.path().join("hello/src"))
            .arg(command)
            .assert()
            .success();
    };

    // A package alone is its own root.
    in_src("build");
    dir.child("hello/build/dev")
        .assert(predicate::path::is_dir());
    in_src("clean");
    dir.child("hello/build/dev")
        .assert(predicate::path::missing());

    dir.child("cabin.toml")
        .write_str("[workspace]\nmembers = [\"hello\"]\n")
        .unwrap();
    in_src("build");
    dir.child("build/dev").assert(predicate::path::is_dir());
    dir.child("hello/build/dev")
        .assert(predicate::path::missing());
    in_src("clean");
    dir.child("build/dev").assert(predicate::path::missing());

    dir.child("hello/src/build")
        .assert(predicate::path::missing());
}

/// With no `--manifest-path`, root discovery still finds the
/// workspace root from a member directory.
#[test]
fn default_manifest_path_walks_up_to_workspace_root() {
    let dir = TempDir::new().unwrap();
    write_three_member_workspace_no_default(dir.path());
    let json = run_json(
        cabin()
            .current_dir(dir.path().join("packages/beta"))
            .args(["metadata"]),
    );
    assert!(
        !json["workspace"].is_null(),
        "expected workspace section, got: {json}"
    );
}

/// Workspaces with a member that is a symlink within the workspace, and
/// with members and manifests that are symlinks out of it.
#[cfg(unix)]
#[test]
fn writing_commands_leave_members_outside_the_workspace_alone() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    let package = |at: &Path, name: &str| {
        fs::create_dir_all(at.join("src")).unwrap();
        fs::write(
            at.join("cabin.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\ncxx-standard = \"c++17\"\n\n\
                 [target.{name}]\ntype = \"library\"\nsources = [\"src/lib.cc\"]\n"
            ),
        )
        .unwrap();
        fs::write(at.join("src/lib.cc"), "int  f( );\n").unwrap();
    };
    package(&root.join("real/inside"), "inside");
    package(&dir.path().join("outside"), "outside");
    fs::create_dir_all(root.join("members")).unwrap();
    std::os::unix::fs::symlink("../real/inside", root.join("members/inside")).unwrap();
    std::os::unix::fs::symlink("../../outside", root.join("members/outside")).unwrap();
    fs::write(
        root.join("cabin.toml"),
        "[workspace]\nmembers = [\"members/*\"]\n",
    )
    .unwrap();
    let before = fs::read_to_string(dir.path().join("outside/cabin.toml")).unwrap();

    for args in [
        &["add", "-p", "outside", "acme/json@1"][..],
        &["remove", "-p", "outside", "acme/json"],
        &["fmt"],
        &["fmt", "-p", "outside"],
        &["tidy", "--fix", "-p", "outside"],
    ] {
        cabin()
            .args(args)
            .current_dir(&root)
            .assert()
            .failure()
            .stderr(predicate::str::contains("outside the workspace"));
    }
    assert_eq!(
        fs::read_to_string(dir.path().join("outside/cabin.toml")).unwrap(),
        before
    );

    // A member whose manifest is the link, selected by default.
    let manifest_link = dir.path().join("manifest-link");
    fs::create_dir_all(manifest_link.join("member")).unwrap();
    std::os::unix::fs::symlink(
        "../../outside/cabin.toml",
        manifest_link.join("member/cabin.toml"),
    )
    .unwrap();
    fs::write(
        manifest_link.join("cabin.toml"),
        "[workspace]\nmembers = [\"member\"]\ndefault-members = [\"member\"]\n",
    )
    .unwrap();
    cabin()
        .arg("fmt")
        .current_dir(&manifest_link)
        .assert()
        .failure()
        .stderr(predicate::str::contains("outside the workspace"));
    assert_eq!(
        fs::read_to_string(dir.path().join("outside/src/lib.cc")).unwrap(),
        "int  f( );\n"
    );

    // A root manifest that is a link to another directory.
    let linked = dir.path().join("linked");
    fs::create_dir_all(&linked).unwrap();
    std::os::unix::fs::symlink("../outside/cabin.toml", linked.join("cabin.toml")).unwrap();
    cabin()
        .arg("fmt")
        .current_dir(&linked)
        .assert()
        .failure()
        .stderr(predicate::str::contains("outside the workspace"));

    cabin()
        .args(["add", "-p", "inside", "acme/json@1"])
        .current_dir(&root)
        .assert()
        .success();
}
