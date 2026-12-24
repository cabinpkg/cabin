//! Integration tests for `cabin add`.
//!
//! Covers registry dependencies (`<scope>/<name>@<REQ>`) and local
//! path dependencies (`--path`); bare registry names are rejected
//! with the scoped-name explanation.
//! Status output mirrors `cargo add`'s visible lines.

use super::*;

const PACKAGE_MANIFEST: &str = r#"[package]
name = "demo"
version = "0.1.0"
cxx-standard = "c++17"

[target.demo]
type = "executable"
sources = ["src/main.cc"]
"#;

fn package_dir() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    dir.child("cabin.toml").write_str(PACKAGE_MANIFEST).unwrap();
    dir
}

#[test]
fn add_hints_to_link_the_dep_in_a_target() {
    // `[dependencies]` only declares a dep; cabin requires a target's
    // `deps` list to link it.
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    cabin()
        .args(["add", "fmtlib/fmt@^10", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .success()
        .stdout(predicate::str::contains("to link it"))
        .stdout(predicate::str::contains("deps = [\"fmtlib/fmt\"]"));
}

#[test]
fn add_dev_targets_dev_dependencies() {
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    cabin()
        .args(["add", "fmtlib/fmt@^10", "--dev", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Adding fmtlib/fmt@^10 to dev-dependencies",
        ));

    let body = fs::read_to_string(&manifest).unwrap();
    assert!(
        body.contains("[dev-dependencies]"),
        "expected a [dev-dependencies] table:\n{body}"
    );
}

/// `--build` edits only `[build-dependencies]`, keeps the `targets` an
/// entry builds, and does not suggest linking the dependency.
#[test]
fn add_build_targets_build_dependencies() {
    let dir = package_dir();
    dir.child("cabin.toml")
        .write_str(&format!(
            r#"{PACKAGE_MANIFEST}
[dependencies]
gen = {{ path = "gen" }}

[build-dependencies]
gen = {{ path = "old", targets = ["gen"] }} # writes the tables
"#
        ))
        .unwrap();
    dir.child("gen/cabin.toml")
        .write_str(
            r#"[package]
name = "gen"
version = "0.1.0"
"#,
        )
        .unwrap();
    let manifest = dir.path().join("cabin.toml");
    for _ in 0..2 {
        for (args, added) in [
            (["add", "--build", "--path", "gen"], "gen (local)"),
            (
                [
                    "add",
                    "--build",
                    "example/embed@^1",
                    "--no-default-features",
                ],
                "example/embed@^1",
            ),
        ] {
            cabin()
                .current_dir(dir.path())
                .args(args)
                .assert()
                .success()
                .stdout(format!("      Adding {added} to build-dependencies\n"));
        }
        assert_eq!(
            fs::read_to_string(&manifest).unwrap(),
            format!(
                r#"{PACKAGE_MANIFEST}
[dependencies]
gen = {{ path = "gen" }}

[build-dependencies]
"example/embed" = {{ version = "^1", default-features = false }}
gen = {{ path = "gen", targets = ["gen"] }} # writes the tables
"#
            )
        );
    }
}

#[test]
fn add_and_remove_take_one_dependency_kind() {
    for args in [&["add", "example/embed@^1"], &["remove", "example/embed"]] {
        cabin()
            .args(args)
            .args(["--dev", "--build"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("cannot be used with '--build'"));
    }
}

#[test]
fn add_with_features_and_no_default_features() {
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    cabin()
        .args([
            "add",
            "fmtlib/fmt@^10",
            "--features",
            "single-threaded",
            "--no-default-features",
            "--manifest-path",
        ])
        .arg(&manifest)
        .assert()
        .success();

    let body = fs::read_to_string(&manifest).unwrap();
    assert!(
        body.contains("features = [\"single-threaded\"]"),
        "expected features list:\n{body}"
    );
    assert!(
        body.contains("default-features = false"),
        "expected default-features = false:\n{body}"
    );
}

#[test]
fn add_and_remove_take_the_short_flags() {
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    let before = fs::read_to_string(&manifest).unwrap();
    let run = |args: &[&str]| {
        cabin()
            .args(args)
            .arg("-m")
            .arg(&manifest)
            .assert()
            .success();
        fs::read_to_string(&manifest).unwrap()
    };

    let added = run(&["add", "example/mathlib@^1", "-F", "simd"]);
    assert!(added.contains(r#"features = ["simd"]"#), "{added}");
    assert_eq!(run(&["remove", "example/mathlib"]), before);
}

#[test]
fn add_features_splits_commas_and_repeats() {
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    cabin()
        .args([
            "add",
            "fmtlib/fmt@^10",
            "--features",
            "a,b",
            "--features",
            "c",
            "--manifest-path",
        ])
        .arg(&manifest)
        .assert()
        .success();

    let body = fs::read_to_string(&manifest).unwrap();
    assert!(
        body.contains("features = [\"a\", \"b\", \"c\"]"),
        "expected comma-split and repeated --features merged in order:\n{body}"
    );
}

#[test]
fn add_path_dependency_writes_path_entry_and_local_status() {
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    dir.child("mylib/cabin.toml")
        .write_str(
            r#"[package]
name = "mylib"
version = "0.2.0"
"#,
        )
        .unwrap();

    cabin()
        .current_dir(dir.path())
        .args(["add", "--path", "./mylib/"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Adding mylib (local) to dependencies",
        ));

    let body = fs::read_to_string(&manifest).unwrap();
    assert!(
        body.contains("mylib = { path = \"mylib\" }"),
        "expected the path from the manifest:\n{body}"
    );
}

/// `--path` is read from the current directory, and written relative to
/// the manifest `-p` selects.
#[test]
fn add_path_is_relative_to_the_current_directory() {
    let dir = TempDir::new().expect("tempdir");
    dir.child("cabin.toml")
        .write_str("[workspace]\nmembers = [\"packages/*\"]\n")
        .unwrap();
    for (path, name) in [("packages/app", "app"), ("packages/greet", "greet")] {
        dir.child(path)
            .child("cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "{name}"
version = "0.1.0"
"#
            ))
            .unwrap();
    }
    dir.child("packages/app/src").create_dir_all().unwrap();
    let manifest = dir.path().join("packages/app/cabin.toml");
    let before = fs::read_to_string(&manifest).unwrap();

    let cases = [
        (".", "packages/greet", "../greet"),
        ("packages/app", "../greet", "../greet"),
        ("packages/app/src", "../../greet/.", "../greet"),
    ];
    // A link in the tree keeps its name wherever it leads.  One above the
    // tree is not part of what the entry says.
    #[cfg(unix)]
    let elsewhere = TempDir::new().expect("tempdir");
    #[cfg(unix)]
    let absolute = elsewhere.path().join("ws/packages/greet");
    #[cfg(unix)]
    let cases = {
        use std::os::unix::fs::symlink;
        symlink(dir.path(), elsewhere.path().join("ws")).unwrap();
        symlink(
            dir.path().join("packages/greet"),
            elsewhere.path().join("greet"),
        )
        .unwrap();
        symlink(elsewhere.path(), dir.path().join("vendor")).unwrap();
        let links = [
            (".", "vendor/greet", "../../vendor/greet"),
            (".", absolute.to_str().unwrap(), "../greet"),
        ];
        [&cases[..], &links].concat()
    };
    for (cwd, path, written) in cases {
        fs::write(&manifest, &before).unwrap();
        cabin()
            .current_dir(dir.path().join(cwd))
            .args(["add", "--path", path, "-p", "app"])
            .assert()
            .success();
        assert_eq!(
            fs::read_to_string(&manifest).unwrap(),
            format!(
                r#"{before}
[dependencies]
greet = {{ path = "{written}" }}
"#
            ),
            "--path {path} from {cwd}"
        );
    }
}

#[test]
fn add_refuses_the_package_itself() {
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    // Another way to spell the directory, where links need no privilege.
    #[cfg(unix)]
    std::os::unix::fs::symlink(".", dir.path().join("link")).unwrap();
    let link = if cfg!(unix) { "link" } else { "." };
    for args in [&["--path", "."][..], &["--path", link, "--dev"]] {
        cabin()
            .current_dir(dir.path())
            .arg("add")
            .args(args)
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "cannot add `demo` as a dependency to itself",
            ));
    }
    assert_eq!(fs::read_to_string(&manifest).unwrap(), PACKAGE_MANIFEST);
}

#[test]
fn add_path_rejects_an_explicit_name() {
    // Cabin keys path deps by the target's own package name, so passing
    // a name with --path is rejected rather than silently aliased.
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    dir.child("mylib/cabin.toml")
        .write_str(
            r#"[package]
name = "mylib"
version = "0.2.0"
"#,
        )
        .unwrap();

    cabin()
        .args(["add", "renamed", "--path", "mylib", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "do not pass a dependency name with `--path`",
        ));
}

#[test]
fn add_path_to_missing_target_fails() {
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    cabin()
        .args(["add", "--path", "nope", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .failure()
        // The missing target manifest is surfaced by the manifest loader,
        // naming the path it tried to read.
        .stderr(predicate::str::contains("nope"));

    let body = fs::read_to_string(&manifest).unwrap();
    assert!(
        !body.contains("[dependencies]"),
        "manifest changed:\n{body}"
    );
}

#[test]
fn add_scoped_registry_dependency_writes_a_quoted_key() {
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    cabin()
        .args(["add", "fmtlib/fmt@^10", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Adding fmtlib/fmt@^10 to dependencies",
        ));

    let body = fs::read_to_string(&manifest).unwrap();
    assert!(
        body.contains("\"fmtlib/fmt\" = \"^10\""),
        "expected a quoted scoped dependency key:\n{body}"
    );
}

/// Registry packages are always `<scope>/<name>`; a bare name is
/// explained, never guessed or searched for.
#[test]
fn add_bare_registry_name_is_rejected_with_the_scoped_explanation() {
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    cabin()
        .args(["add", "fmt", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "registry packages are named `<scope>/<name>`",
        ));

    let body = fs::read_to_string(&manifest).unwrap();
    assert!(
        !body.contains("[dependencies]"),
        "manifest changed:\n{body}"
    );
}

/// `cabin add` never queries the registry, so a scoped dependency
/// without `@<REQ>` has no version to write and fails with that
/// explanation.
#[test]
fn add_scoped_registry_dependency_requires_a_requirement() {
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    cabin()
        .args(["add", "fmtlib/fmt", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .failure()
        .stderr(predicate::str::contains("specify a version requirement"));

    let body = fs::read_to_string(&manifest).unwrap();
    assert!(!body.contains("fmtlib"), "manifest changed:\n{body}");
}

/// The requirement is validated the same lenient way the manifest
/// parser reads it, so a spec `cabin add` accepts also resolves.
#[test]
fn add_scoped_registry_dependency_rejects_invalid_requirements() {
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    cabin()
        .args(["add", "fmtlib/fmt@banana", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "invalid version requirement `banana`",
        ));

    let body = fs::read_to_string(&manifest).unwrap();
    assert!(!body.contains("fmtlib"), "manifest changed:\n{body}");
}

#[test]
fn add_into_workspace_without_package_selection_fails() {
    let dir = TempDir::new().expect("tempdir");
    let manifest = dir.path().join("cabin.toml");
    dir.child("cabin.toml")
        .write_str("[workspace]\nmembers = [\"packages/*\"]\n")
        .unwrap();
    dir.child("packages/app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
"#,
        )
        .unwrap();

    cabin()
        .args(["add", "fmtlib/fmt@^10", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .failure()
        .stderr(predicate::str::contains("--package"));
}

/// Without a selection, `cabin add` and `cabin remove` edit the package
/// the current directory is in, which may be the root's own.
#[test]
fn add_and_remove_edit_the_current_workspace_package() {
    let dir = TempDir::new().expect("tempdir");
    let package = |name: &str| {
        format!(
            r#"[package]
name = "{name}"
version = "0.1.0"
"#
        )
    };
    let workspace = "\n[workspace]\nmembers = [\"packages/*\"]\n";
    let root = package("root") + workspace;
    dir.child("cabin.toml").write_str(&root).unwrap();
    dir.child("docs").create_dir_all().unwrap();
    for name in ["app", "util"] {
        dir.child(format!("packages/{name}/cabin.toml"))
            .write_str(&package(name))
            .unwrap();
        dir.child(format!("packages/{name}/src"))
            .create_dir_all()
            .unwrap();
    }
    let read = |path: &str| fs::read_to_string(dir.path().join(path)).unwrap();
    let run = |cwd: &str, args: &[&str]| {
        cabin()
            .current_dir(dir.path().join(cwd))
            .args(args)
            .assert()
    };
    let added = "\n[dependencies]\n\"example/mathlib\" = \"^1\"\n";
    for (cwd, manifest, before) in [
        ("packages/app", "packages/app/cabin.toml", package("app")),
        (
            "packages/app/src",
            "packages/app/cabin.toml",
            package("app"),
        ),
        (".", "cabin.toml", root.clone()),
        ("docs", "cabin.toml", root.clone()),
    ] {
        run(cwd, &["add", "example/mathlib@^1"]).success();
        assert_eq!(read(manifest), format!("{before}{added}"), "add in {cwd}");
        assert_eq!(read("packages/util/cabin.toml"), package("util"));
        run(cwd, &["remove", "example/mathlib"]).success();
        assert_eq!(read(manifest), before, "remove in {cwd}");
    }

    let named = ["add", "example/mathlib@^1", "--manifest-path"];
    run(
        "packages/app",
        &[&named[..], &["../../cabin.toml"]].concat(),
    )
    .success();
    assert_eq!(read("cabin.toml"), format!("{root}{added}"));

    // A manifest that does not load is left alone.
    let invalid = package("app").replace("0.1.0", "nope");
    dir.child("invalid.toml").write_str(&invalid).unwrap();
    run("docs", &[&named[..], &["../invalid.toml"]].concat())
        .failure()
        .stderr(predicate::str::contains("invalid version"));
    assert_eq!(read("invalid.toml"), invalid);

    // `--package` still picks another member, and a root without a
    // package has no current one.
    run("packages/app", &["add", "example/mathlib@^1", "-p", "util"]).success();
    assert_eq!(
        read("packages/util/cabin.toml"),
        format!("{}{added}", package("util"))
    );
    dir.child("cabin.toml").write_str(workspace).unwrap();
    run("docs", &["add", "example/mathlib@^1"])
        .failure()
        .stderr(predicate::str::contains("--package"));
}

#[test]
fn add_targets_selected_workspace_member() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().join("cabin.toml");
    dir.child("cabin.toml")
        .write_str("[workspace]\nmembers = [\"packages/*\"]\n")
        .unwrap();
    dir.child("packages/app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
"#,
        )
        .unwrap();

    cabin()
        .args([
            "add",
            "fmtlib/fmt@^10",
            "--package",
            "app",
            "--manifest-path",
        ])
        .arg(&root)
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Adding fmtlib/fmt@^10 to dependencies",
        ));

    let member = fs::read_to_string(dir.path().join("packages/app/cabin.toml")).unwrap();
    assert!(
        member.contains("\"fmtlib/fmt\" = \"^10\""),
        "member not edited:\n{member}"
    );
    let root_body = fs::read_to_string(&root).unwrap();
    assert!(
        !root_body.contains("fmtlib/fmt"),
        "root must be untouched:\n{root_body}"
    );
}

#[test]
fn add_preserves_existing_comments() {
    let dir = TempDir::new().expect("tempdir");
    let manifest = dir.path().join("cabin.toml");
    dir.child("cabin.toml")
        .write_str(&format!(
            r#"{PACKAGE_MANIFEST}
[dependencies]
# keep this note
"cabin-ports/xxhash" = "=0.8.3"
"#
        ))
        .unwrap();

    cabin()
        .args(["add", "cabin-ports/zlib@=1.3.1", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .success();

    let body = fs::read_to_string(&manifest).unwrap();
    assert!(body.contains("# keep this note"), "comment lost:\n{body}");
    assert!(body.contains("xxhash"), "existing dep lost:\n{body}");
    assert!(body.contains("zlib"), "new dep missing:\n{body}");
}

#[test]
fn add_default_features_removes_default_features_false() {
    let dir = TempDir::new().expect("tempdir");
    let manifest = dir.path().join("cabin.toml");
    dir.child("cabin.toml")
        .write_str(&format!(
            r#"{PACKAGE_MANIFEST}
[dependencies]
# keep this note
"cabin-ports/zlib" = {{ version = "=1.3.0", features = ["a"], default-features = false }} # trailing
"#
        ))
        .unwrap();

    cabin()
        .args([
            "add",
            "cabin-ports/zlib@=1.3.1",
            "--default-features",
            "--manifest-path",
        ])
        .arg(&manifest)
        .assert()
        .success();

    assert_eq!(
        fs::read_to_string(&manifest).unwrap(),
        format!(
            r#"{PACKAGE_MANIFEST}
[dependencies]
# keep this note
"cabin-ports/zlib" = {{ version = "=1.3.1", features = ["a"] }} # trailing
"#
        )
    );
}

#[test]
fn add_default_features_conflicts_with_no_default_features() {
    let dir = package_dir();
    cabin()
        .args([
            "add",
            "cabin-ports/zlib@=1.3.1",
            "--default-features",
            "--no-default-features",
            "--manifest-path",
        ])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot be used with"));
}
