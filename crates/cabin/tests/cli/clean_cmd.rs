use super::*;

/// Set up a single-package project at `dir` with a lockfile, a
/// `vendor/` directory, and native `dev` and `release` outputs under
/// `build/`.
fn populate_project(dir: &Path) {
    write_hello_project(dir);
    claim_build_dir(&dir.join("build"), dir);
    assert_fs::fixture::ChildPath::new(dir.join("cabin.lock"))
        .write_str("# lock\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.join("vendor/.keep"))
        .write_str("")
        .unwrap();
    assert_fs::fixture::ChildPath::new(
        dir.join("build")
            .join("dev")
            .join("packages")
            .join("hello")
            .join("hello"),
    )
    .write_str("obj")
    .unwrap();
    assert_fs::fixture::ChildPath::new(dir.join("build").join("dev").join("build.ninja"))
        .write_str("ninja")
        .unwrap();
    assert_fs::fixture::ChildPath::new(
        dir.join("build")
            .join("release")
            .join("packages")
            .join("hello")
            .join("hello"),
    )
    .write_str("obj")
    .unwrap();
}

#[test]
fn clean_removes_build_dir() {
    let dir = TempDir::new().unwrap();
    populate_project(dir.path());

    cabin()
        .current_dir(dir.path())
        .args(["clean"])
        .assert()
        .success()
        .stderr(predicate::str::contains("Removed"));

    assert_eq!(
        dir_entries(&dir.path().join("build")),
        [".cabin-build.lock", ".cabin-workspace"],
        "everything but the lock file and the owner record is gone"
    );
    assert!(dir.path().join("cabin.toml").exists(), "manifest preserved");
    assert!(
        dir.path().join("src").join("main.cc").exists(),
        "src preserved"
    );
    assert!(dir.path().join("cabin.lock").exists(), "lockfile preserved");
    assert!(dir.path().join("vendor").exists(), "vendor preserved");
}

fn dir_entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn clean_succeeds_when_build_dir_missing() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());

    cabin()
        .current_dir(dir.path())
        .args(["clean"])
        .assert()
        .success()
        .stderr(predicate::str::contains("does not exist"));
}

#[test]
fn clean_dry_run_lists_paths_and_keeps_files() {
    let dir = TempDir::new().unwrap();
    populate_project(dir.path());

    let output = cabin()
        .current_dir(dir.path())
        .args(["clean", "--dry-run"])
        .assert()
        .success()
        .stderr(
            predicate::str::contains("Removed 2 paths").and(predicate::str::contains("(dry-run")),
        )
        .get_output()
        .clone();
    cabin()
        .current_dir(dir.path())
        .args(["clean", "--dry-run", "--quiet"])
        .assert()
        .success()
        .stdout(output.stdout.clone())
        .stderr("");
    // The paths are what the command was asked for, and all stdout holds.
    let stdout = String::from_utf8(output.stdout).unwrap();
    let paths: Vec<&str> = stdout.lines().collect();
    assert_eq!(paths.len(), 2, "{stdout}");
    assert!(paths[0].ends_with(&host_path("/build/dev")), "{stdout}");
    assert!(paths[1].ends_with(&host_path("/build/release")), "{stdout}");
    for (path, profile) in paths.iter().zip(["dev", "release"]) {
        let path = dir.path().join(path.trim_start());
        let asked = dir.path().join("build").join(profile);
        assert_eq!(path.canonicalize().unwrap(), asked.canonicalize().unwrap());
    }

    for file in [
        "build/dev/build.ninja",
        "build/dev/packages/hello/hello",
        "build/release/packages/hello/hello",
    ] {
        assert!(dir.path().join(file).exists(), "a dry run deleted {file}");
    }
}

/// A name can hold what would end the line or move the cursor.
#[cfg(unix)]
#[test]
fn clean_dry_run_takes_one_line_for_each_path() {
    let dir = TempDir::new().unwrap();
    populate_project(dir.path());
    let name = "a\n\u{1b}[2Jb";
    fs::rename(dir.path().join("build"), dir.path().join(name)).unwrap();
    let listed = cabin()
        .current_dir(dir.path())
        .args(["clean", "--manifest-path", "cabin.toml", "--dry-run"])
        .args(["--build-dir", name])
        .assert()
        .success();
    let listed = String::from_utf8_lossy(&listed.get_output().stdout).into_owned();
    let lines = listed.lines();
    let mut below: Vec<&str> = lines
        .map(|line| line.rsplit_once("[2Jb").unwrap().1)
        .collect();
    below.sort_unstable();
    assert_eq!(below, ["/dev", "/release"], "{listed}");
    assert!(!listed.contains('\u{1b}'), "{listed}");
}

#[test]
fn clean_profile_narrows_to_one_profile_dir() {
    let dir = TempDir::new().unwrap();
    populate_project(dir.path());

    cabin()
        .current_dir(dir.path())
        .args(["clean", "--profile", "release"])
        .assert()
        .success();

    assert!(
        !dir.path().join("build").join("release").exists(),
        "release tree should be gone"
    );
    assert!(
        dir.path().join("build").join("dev").exists(),
        "dev tree must remain"
    );
}

#[test]
fn clean_target_narrows_to_that_triples_outputs() {
    let dir = TempDir::new().unwrap();
    populate_project(dir.path());
    let cross = dir.path().join("build/.targets/aarch64-unknown-linux-gnu");
    for profile in ["dev", "release"] {
        assert_fs::fixture::ChildPath::new(cross.join(profile).join("build.ninja"))
            .write_str("ninja")
            .unwrap();
    }

    cabin()
        .current_dir(dir.path())
        .args([
            "clean",
            "--target",
            "aarch64-unknown-linux-gnu",
            "--profile",
            "release",
        ])
        .assert()
        .success();

    assert!(!cross.join("release").exists());
    assert!(cross.join("dev").exists());
    assert!(dir.path().join("build/release").exists());
}

#[test]
fn clean_release_alias_matches_profile_release() {
    let dir = TempDir::new().unwrap();
    populate_project(dir.path());

    cabin()
        .current_dir(dir.path())
        .args(["clean", "--release"])
        .assert()
        .success();
    assert!(!dir.path().join("build").join("release").exists());
    assert!(dir.path().join("build").join("dev").exists());
}

#[test]
fn clean_package_covers_a_profile_that_the_manifest_declares() {
    let dir = TempDir::new().unwrap();
    populate_project(dir.path());
    let manifest = fs::read_to_string(dir.path().join("cabin.toml")).unwrap();
    dir.child("cabin.toml")
        .write_str(&format!(
            "{manifest}\n[profile.fast]\ninherits = \"release\"\n"
        ))
        .unwrap();
    let outputs = dir.child("build/fast/packages/hello");
    outputs.child("hello").write_str("obj").unwrap();
    let other = dir.child("build/fast/packages/other/other");
    other.write_str("obj").unwrap();
    cabin()
        .current_dir(dir.path())
        .args(["clean", "--manifest-path", "cabin.toml", "-p", "hello"])
        .assert()
        .success();
    outputs.assert(predicate::path::missing());
    other.assert(predicate::path::is_file());
}

#[test]
fn clean_package_targets_per_package_paths_across_profiles() {
    let dir = TempDir::new().unwrap();
    populate_project(dir.path());
    // Add a sibling package output that must survive a -p
    // selection that names only `hello`.
    assert_fs::fixture::ChildPath::new(
        dir.path()
            .join("build")
            .join("dev")
            .join("packages")
            .join("other")
            .join("libother.a"),
    )
    .write_str("obj")
    .unwrap();

    cabin()
        .current_dir(dir.path())
        .args(["clean", "-p", "hello"])
        .assert()
        .success();

    assert!(
        !dir.path()
            .join("build")
            .join("dev")
            .join("packages")
            .join("hello")
            .exists()
    );
    assert!(
        !dir.path()
            .join("build")
            .join("release")
            .join("packages")
            .join("hello")
            .exists()
    );
    assert!(
        dir.path()
            .join("build")
            .join("dev")
            .join("packages")
            .join("other")
            .exists(),
        "non-selected package output must remain"
    );
    assert!(
        dir.path()
            .join("build")
            .join("dev")
            .join("build.ninja")
            .exists(),
        "profile-level files must remain"
    );
}

#[test]
fn clean_profile_and_package_combine() {
    let dir = TempDir::new().unwrap();
    populate_project(dir.path());

    cabin()
        .current_dir(dir.path())
        .args(["clean", "--profile", "dev", "-p", "hello"])
        .assert()
        .success();

    assert!(
        !dir.path()
            .join("build")
            .join("dev")
            .join("packages")
            .join("hello")
            .exists()
    );
    assert!(
        dir.path()
            .join("build")
            .join("release")
            .join("packages")
            .join("hello")
            .exists(),
        "release tree untouched when profile narrowed to dev"
    );
}

#[test]
fn clean_respects_custom_build_dir() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let custom = dir.path().join("custom-build-dir");
    claim_build_dir(&custom, dir.path());
    assert_fs::fixture::ChildPath::new(custom.join("dev").join("build.ninja"))
        .write_str("x")
        .unwrap();

    cabin()
        .current_dir(dir.path())
        .args(["clean", "--build-dir"])
        .arg(&custom)
        .assert()
        .success();

    assert_eq!(
        dir_entries(&custom),
        [".cabin-build.lock", ".cabin-workspace"]
    );
    // Default `build/` was never created and must remain absent.
    assert!(!dir.path().join("build").exists());
}

#[test]
fn clean_rejects_build_dir_that_contains_source_files() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());

    cabin()
        .current_dir(dir.path())
        .args(["clean", "--build-dir", "src"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("source file"));

    assert!(
        dir.path().join("src").join("main.cc").exists(),
        "source file must not be removed"
    );
}

#[test]
fn clean_protects_nested_header_units_outside_include_dirs() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let manifest = VALID_MANIFEST.replace("c++17", "c++20");
    dir.child("cabin.toml")
        .write_str(&format!(
            r#"{manifest}
[target.hello.header-units]
"src/main.cc" = ["src/value.h"]
"src/value.h" = ["build/dev/input.h"]
"#
        ))
        .unwrap();
    claim_build_dir(&dir.path().join("build"), dir.path());
    let header = dir.child("build/dev/input.h");
    header.write_str("#define VALUE 42\n").unwrap();
    for args in [&["clean"][..], &["clean", "--gc"]] {
        cabin()
            .current_dir(dir.path())
            .args(args)
            .assert()
            .failure()
            .stderr(predicate::str::contains("input.h"));
        header.assert("#define VALUE 42\n");
    }
}

#[test]
fn clean_rejects_workspace_root_as_build_dir() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());

    cabin()
        .current_dir(dir.path())
        .args(["clean", "--build-dir"])
        .arg(dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("refusing to clean"));
    assert!(dir.path().join("cabin.toml").exists());
    assert!(dir.path().join("src").join("main.cc").exists());
}

/// Set up a two-member workspace at `dir` with build-tree
/// fixtures for both members under `dev/` and `release/`.
fn populate_workspace(dir: &Path) {
    assert_fs::fixture::ChildPath::new(dir.join("cabin.toml"))
        .write_str("[workspace]\nmembers = [\"hello\", \"util\"]\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.join("hello").join("cabin.toml"))
        .write_str(
            r#"[package]
name = "hello"
version = "0.1.0"
cxx-standard = "c++17"

[target.hello]
type = "executable"
sources = ["src/main.cc"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.join("hello").join("src").join("main.cc"))
        .write_str(HELLO_MAIN_CC)
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.join("util").join("cabin.toml"))
        .write_str(
            r#"[package]
name = "util"
version = "0.1.0"
cxx-standard = "c++17"

[target.util]
type = "library"
sources = ["src/util.cc"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.join("util").join("src").join("util.cc"))
        .write_str("void util(){}\n")
        .unwrap();
    claim_build_dir(&dir.join("build"), dir);
    for profile in ["dev", "release"] {
        for pkg in ["hello", "util"] {
            assert_fs::fixture::ChildPath::new(
                dir.join("build")
                    .join(profile)
                    .join("packages")
                    .join(pkg)
                    .join("artifact"),
            )
            .write_str("x")
            .unwrap();
        }
    }
}

#[test]
fn clean_limits_explicit_workspace_selections_to_member_outputs() {
    let dir = TempDir::new().unwrap();
    populate_workspace(dir.path());
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["hello", "util"]
default-members = ["hello"]
"#,
        )
        .unwrap();
    let dev = dir.child("build/dev/packages");
    let release = dir.child("build/release/packages");
    let dependency = dev.child("dependency/artifact");
    dependency.write_str("dependency").unwrap();

    cabin()
        .current_dir(dir.path())
        .args(["clean", "--default-members", "--release"])
        .assert()
        .success();
    assert!(!release.child("hello").exists());
    assert!(release.child("util/artifact").exists());
    assert!(dev.child("hello/artifact").exists());

    cabin()
        .current_dir(dir.path())
        .args(["clean", "--workspace"])
        .assert()
        .success();
    assert!(!dev.child("hello").exists());
    assert!(!dev.child("util").exists());
    assert!(!release.child("util").exists());
    assert!(dependency.exists());

    cabin()
        .current_dir(dir.path())
        .arg("clean")
        .assert()
        .success();
    assert!(!dependency.exists());
}

#[test]
fn clean_workspace_with_exclude_skips_excluded_package() {
    let dir = TempDir::new().unwrap();
    populate_workspace(dir.path());

    cabin()
        .current_dir(dir.path())
        .args(["clean", "--workspace", "--exclude", "hello"])
        .assert()
        .success();

    for profile in ["dev", "release"] {
        assert!(
            dir.path()
                .join("build")
                .join(profile)
                .join("packages")
                .join("hello")
                .exists(),
            "excluded `hello` output must remain ({profile})"
        );
        assert!(
            !dir.path()
                .join("build")
                .join(profile)
                .join("packages")
                .join("util")
                .exists(),
            "non-excluded `util` output should be removed ({profile})"
        );
    }
}

#[test]
fn clean_rejects_root_path() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());

    cabin()
        .current_dir(dir.path())
        .args(["clean", "--build-dir", "/"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("root path"));
}

#[cfg(unix)]
#[test]
fn clean_rejects_symlink_build_dir() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let real = dir.path().join("real-build");
    let link = dir.path().join("build");
    claim_build_dir(&real, dir.path());
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert_fs::fixture::ChildPath::new(real.join("dev").join("build.ninja"))
        .write_str("x")
        .unwrap();

    cabin()
        .current_dir(dir.path())
        .args(["clean"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("symlink"));

    assert!(real.exists(), "real build dir untouched");
    assert!(link.exists(), "symlink itself untouched");
    // Collection reaches only recorded outputs, so it works through a
    // linked build directory.
    for args in [&["clean", "--gc", "--dry-run"][..], &["clean", "--gc"]] {
        cabin()
            .current_dir(dir.path())
            .args(args)
            .assert()
            .success();
    }
}

#[test]
fn clean_refuses_a_scoped_member_sharing_a_bare_package_object_directory() {
    let dir = TempDir::new().unwrap();
    populate_workspace(dir.path());
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["hello", "util"]
default-members = ["util"]
"#,
        )
        .unwrap();
    dir.child("util/cabin.toml")
        .write_str(
            r#"[package]
name = "hello/obj"
version = "0.1.0"
c-standard = "c11"

[target.util]
type = "library"
sources = ["src/util.c"]
"#,
        )
        .unwrap();
    dir.child("util/src/util.c")
        .write_str("void util(void) {}")
        .unwrap();
    let object = dir.child("build/dev/packages/hello/obj/hello/main.cc.o");
    object.write_str("hello").unwrap();

    for args in [
        &["clean", "--default-members", "--dry-run"][..],
        &["clean", "-p", "hello/obj"][..],
    ] {
        cabin()
            .current_dir(dir.path())
            .args(args)
            .assert()
            .failure()
            .stderr(predicate::str::contains("cannot clean package `hello/obj`"))
            .stderr(predicate::str::contains("package `hello`"));
        assert!(object.exists());
    }
}

#[test]
fn clean_protects_a_dependency_scope_declared_by_an_unselected_member() {
    let dir = TempDir::new().unwrap();
    populate_workspace(dir.path());
    fs::write(
        dir.path().join("util/cabin.toml"),
        r#"[package]
name = "util"
version = "0.1.0"
c-standard = "c11"

[dependencies]
"hello/support" = "=1.0.0"

[target.util]
type = "library"
sources = ["src/util.c"]
deps = ["hello/support"]
"#,
    )
    .unwrap();
    fs::write(dir.path().join("util/src/util.c"), "void util(void) {}").unwrap();
    let scoped = dir.path().join("build/dev/packages/hello/support/artifact");
    assert_fs::fixture::ChildPath::new(scoped.clone())
        .write_str("dependency")
        .unwrap();

    for args in [
        &["clean", "-p", "hello", "--dry-run"][..],
        &["clean", "--workspace", "--exclude", "util"][..],
    ] {
        cabin()
            .current_dir(dir.path())
            .args(args)
            .assert()
            .failure()
            .stderr(predicate::str::contains("cannot clean package `hello`"))
            .stderr(predicate::str::contains("hello/support"));
        assert_eq!(fs::read_to_string(&scoped).unwrap(), "dependency");
    }
}

/// A bare `-p` selection whose name is also a scope in the workspace
/// is refused; cleaning the scoped package itself is allowed.
#[test]
fn clean_refuses_bare_package_named_like_a_workspace_scope() {
    let dir = TempDir::new().unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("cabin.toml"))
        .write_str("[workspace]\nmembers = [\"fmtlib\", \"fmt\"]\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("fmtlib/cabin.toml"))
        .write_str(
            r#"[package]
name = "fmtlib"
version = "0.1.0"
cxx-standard = "c++17"

[target.fmtlib]
type = "library"
sources = ["src/lib.cc"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("fmtlib/src/lib.cc"))
        .write_str("int x() { return 0; }\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("fmt/cabin.toml"))
        .write_str(
            r#"[package]
name = "fmtlib/fmt"
version = "1.0.0"
cxx-standard = "c++17"

[target.fmt]
type = "library"
sources = ["src/fmt.cc"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("fmt/src/fmt.cc"))
        .write_str("int f() { return 0; }\n")
        .unwrap();
    claim_build_dir(&dir.path().join("build"), dir.path());
    // A scoped output that a recursive `packages/fmtlib` removal
    // would take with it.
    let scoped_output = dir.path().join("build/dev/packages/fmtlib/fmt/libfmt.a");
    assert_fs::fixture::ChildPath::new(scoped_output.clone())
        .write_str("archive")
        .unwrap();

    cabin()
        .current_dir(dir.path())
        .args(["clean", "-p", "fmtlib"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot clean package `fmtlib`"))
        .stderr(predicate::str::contains("fmtlib/fmt"));
    assert!(
        scoped_output.exists(),
        "the scoped package's output must survive the refused clean"
    );

    cabin()
        .current_dir(dir.path())
        .args(["clean", "-p", "fmtlib/fmt"])
        .assert()
        .success();
    assert!(!scoped_output.exists());
}
