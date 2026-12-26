//! Integration tests for `cabin remove`.
//!
//! `cabin remove <name>` deletes a `[dependencies]` (or, with `--dev`,
//! `[dev-dependencies]`) entry, preserving the rest of the manifest.
//! Status output mirrors `cargo remove`'s `Removing <name> from
//! <table>` line.

use super::*;

const MANIFEST_WITH_DEPS: &str = r#"[package]
name = "demo"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
"cabin-ports/zlib" = "=1.3.1"
# xxhash stays pinned
"cabin-ports/xxhash" = "=0.8.3"

[target.demo]
type = "executable"
sources = ["src/main.cc"]
"#;

fn manifest_with(body: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new().expect("tempdir");
    dir.child("cabin.toml").write_str(body).unwrap();
    let path = dir.path().join("cabin.toml");
    (dir, path)
}

#[test]
fn remove_deletes_entry_and_reports_status() {
    let (_dir, manifest) = manifest_with(MANIFEST_WITH_DEPS);
    cabin()
        .args(["remove", "cabin-ports/zlib", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Removing cabin-ports/zlib from dependencies",
        ));

    let body = std::fs::read_to_string(&manifest).unwrap();
    assert!(!body.contains("zlib"), "zlib should be gone:\n{body}");
    assert!(
        body.contains("xxhash"),
        "sibling dep should remain:\n{body}"
    );
    assert!(body.contains("[target.demo]"), "target lost:\n{body}");
    assert!(
        body.contains("# xxhash stays pinned"),
        "comment on surviving dep lost:\n{body}"
    );
}

#[test]
fn remove_last_dependency_drops_empty_table() {
    let body = r#"# License

# Libraries
[dependencies]
"cabin-ports/zlib" = "=1.3.1"

[[target.demo.deps]]
name = "cabin-ports/zlib"

[package]
name = "demo"
version = "0.1.0"
c-standard = "c11"

[target.demo]
type = "executable"
sources = ["main.c"]
"#;
    let (_dir, manifest) = manifest_with(body);
    cabin()
        .args(["remove", "cabin-ports/zlib", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .success();

    let after = std::fs::read_to_string(&manifest).unwrap();
    assert_eq!(
        after,
        r#"# License

[package]
name = "demo"
version = "0.1.0"
c-standard = "c11"

[target.demo]
type = "executable"
sources = ["main.c"]
"#
    );
}

#[test]
fn remove_from_dev_dependencies() {
    let body = r#"[package]
name = "demo"
version = "0.1.0"

[dev-dependencies]
"cabin-ports/tinyxml2" = "=11.0.0"
"#;
    let (_dir, manifest) = manifest_with(body);
    cabin()
        .args(["remove", "cabin-ports/tinyxml2", "--dev", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Removing cabin-ports/tinyxml2 from dev-dependencies",
        ));

    let after = std::fs::read_to_string(&manifest).unwrap();
    assert!(
        !after.contains("tinyxml2"),
        "dev dep should be gone:\n{after}"
    );
}

#[test]
fn remove_from_build_dependencies() {
    let package = r#"[package]
name = "demo"
version = "0.1.0"

[dependencies]
"example/embed" = "^1"
"#;
    let (_dir, manifest) = manifest_with(&format!(
        r#"{package}
[build-dependencies]
"example/embed" = {{ version = "^1", targets = ["embed"] }}
"#
    ));
    cabin()
        .args(["remove", "example/embed", "--build", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Removing example/embed from build-dependencies",
        ));
    assert_eq!(std::fs::read_to_string(&manifest).unwrap(), package);
}

#[test]
fn remove_missing_dependency_fails_with_cargo_wording() {
    let (_dir, manifest) = manifest_with(MANIFEST_WITH_DEPS);
    cabin()
        .args(["remove", "nonexistent", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "the dependency `nonexistent` could not be found in `dependencies`",
        ));

    let after = std::fs::read_to_string(&manifest).unwrap();
    assert!(
        after.contains("zlib"),
        "manifest should be unchanged:\n{after}"
    );
}

#[test]
fn remove_names_where_a_missing_dependency_is() {
    let body = r#"[package]
name = "demo"
version = "0.1.0"

[dev-dependencies]
"example/check" = "^1"

[build-dependencies]
"example/embed" = "^1"

[target.'cfg(family = "unix")'.dependencies]
"example/poll" = "^1"

[target.'cfg(family = "unix")'.build-dependencies]
"example/gen" = "^1"
"#;
    let (_dir, manifest) = manifest_with(body);
    for (dep, help) in [
        (
            "example/gen",
            r#"help: pass `--build --platform 'cfg(family = "unix")'` to remove `example/gen` from `target.'cfg(family = "unix")'.build-dependencies`"#,
        ),
        (
            "example/check",
            "help: pass `--dev` to remove `example/check` from `dev-dependencies`",
        ),
        (
            "example/embed",
            "help: pass `--build` to remove `example/embed` from `build-dependencies`",
        ),
        (
            "example/poll",
            r#"help: pass `--platform 'cfg(family = "unix")'` to remove `example/poll` from `target.'cfg(family = "unix")'.dependencies`"#,
        ),
        (
            "check",
            "help: a dependency with a similar name exists: `example/check`",
        ),
    ] {
        cabin()
            .args(["remove", dep, "--manifest-path"])
            .arg(&manifest)
            .assert()
            .failure()
            .stderr(predicate::str::contains(help));
    }
    assert_eq!(std::fs::read_to_string(&manifest).unwrap(), body);
}

/// With the last declaration gone, nothing in the manifest keeps
/// naming the dependency.  Names that mean something else stay.
#[test]
fn remove_drops_the_uses_that_no_longer_work() {
    let (dir, manifest) = manifest_with(
        r#"[package]
name = "demo"
version = "0.1.0"
c-standard = "c11"

[features]
default = ["simd"]
simd = ["dep:example/fast", "example/fast/avx", "trace"]
trace = []

[dependencies]
"example/fast" = { version = "^1", optional = true }
log = { path = "log" }
"example/faster" = "^1"

[dev-dependencies]
"example/fast" = "^1"

[target.demo]
type = "executable"
sources = ["main.c"]
deps = ["log", "example/fast", "example/fast:simd", "example/faster"]

[target.shape]
type = "library"
sources = ["shape.c"]
deps = [
    # the plain kernels
    { name = "example/fast", public = true },
    "demo:log", # ours
]

[target.log]
type = "library"
sources = ["log.c"]

[target.check]
type = "test"
sources = ["check.c"]
deps = ["example/fast"]
"#,
    );
    dir.child("log/cabin.toml")
        .write_str(
            r#"[package]
name = "log"
version = "0.1.0"
"#,
        )
        .unwrap();
    let remove = |args: &[&str]| {
        cabin()
            .arg("remove")
            .args(args)
            .arg("--manifest-path")
            .arg(&manifest)
            .assert()
    };
    let read = || std::fs::read_to_string(&manifest).unwrap();

    // What is left is for tests, so only a test can name it.
    remove(&["example/fast"]).success().stdout(
        predicate::str::contains("Removing example/fast from dependencies")
            .and(predicate::str::contains(
                "Removing example/fast from features.simd",
            ))
            .and(predicate::str::contains(
                "Removing example/fast from target.demo.deps",
            ))
            .and(predicate::str::contains(
                "Removing example/fast from target.shape.deps",
            ))
            .and(predicate::str::contains("target.check.deps").not()),
    );
    assert!(read().contains(r#"deps = ["example/fast"]"#));
    remove(&["example/fast", "--dev"])
        .success()
        .stdout(predicate::str::contains(
            "Removing example/fast from target.check.deps",
        ));
    // `log` is a target of this package too, which is what `deps` means.
    remove(&["log"]).success();
    assert_eq!(
        read(),
        r#"[package]
name = "demo"
version = "0.1.0"
c-standard = "c11"

[features]
default = ["simd"]
simd = ["trace"]
trace = []

[dependencies]
"example/faster" = "^1"

[target.demo]
type = "executable"
sources = ["main.c"]
deps = ["log", "example/faster"]

[target.shape]
type = "library"
sources = ["shape.c"]
deps = [
    "demo:log", # ours
]

[target.log]
type = "library"
sources = ["log.c"]

[target.check]
type = "test"
sources = ["check.c"]
deps = []
"#
    );
}

#[test]
fn remove_takes_several_dependencies_or_none() {
    let (_dir, manifest) = manifest_with(MANIFEST_WITH_DEPS);
    let remove = |deps: [&str; 2]| {
        cabin()
            .arg("remove")
            .args(deps)
            .arg("--manifest-path")
            .arg(&manifest)
            .assert()
    };
    remove(["cabin-ports/zlib", "cabin-ports/nope"]).failure();
    assert_eq!(
        std::fs::read_to_string(&manifest).unwrap(),
        MANIFEST_WITH_DEPS
    );
    remove(["cabin-ports/zlib", "cabin-ports/xxhash"]).success();
    let after = std::fs::read_to_string(&manifest).unwrap();
    assert!(!after.contains("[dependencies]"), "got:\n{after}");
}

#[test]
fn remove_normal_dependency_does_not_match_dev_table() {
    // `cabin-ports/zlib` lives in [dependencies]; removing it with
    // `--dev` must report it missing from [dev-dependencies] rather
    // than deleting it.
    let (_dir, manifest) = manifest_with(MANIFEST_WITH_DEPS);
    cabin()
        .args(["remove", "cabin-ports/zlib", "--dev", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "could not be found in `dev-dependencies`",
        ));

    let after = std::fs::read_to_string(&manifest).unwrap();
    assert!(
        after.contains("zlib"),
        "normal dep must be untouched:\n{after}"
    );
}

#[test]
fn remove_targets_selected_workspace_member() {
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

[dependencies]
"cabin-ports/zlib" = "=1.3.1"
"#,
        )
        .unwrap();

    cabin()
        .args([
            "remove",
            "cabin-ports/zlib",
            "--package",
            "app",
            "--manifest-path",
        ])
        .arg(&root)
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Removing cabin-ports/zlib from dependencies",
        ));

    let member = std::fs::read_to_string(dir.path().join("packages/app/cabin.toml")).unwrap();
    assert!(
        !member.contains("zlib"),
        "member dep should be gone:\n{member}"
    );
}
