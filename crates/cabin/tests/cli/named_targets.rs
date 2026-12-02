//! Naming targets on the command line: `cabin run --example`, and
//! `--lib` / `--bin` / `--test` / `--example` on `cabin build` and
//! `cabin check`.  A named test or example gets the selected
//! packages' dev-dependencies.

use super::*;

/// `app` holds one target of every buildable kind, its library and
/// executables in C++, its test and examples in C.  The test and the
/// `demo` example link `harness`, a C path dev-dependency, and the
/// `broken` example does not compile.  Returns the app manifest
/// path.
fn write_app(root: &Path) -> PathBuf {
    let file = |path: &str, text: &str| {
        assert_fs::fixture::ChildPath::new(root.join(path))
            .write_str(text)
            .unwrap();
    };
    file(
        "harness/cabin.toml",
        r#"[package]
name = "harness"
version = "0.1.0"
c-standard = "c11"

[target.harness]
type = "library"
sources = ["src/harness.c"]
include-dirs = ["include"]
"#,
    );
    file(
        "harness/include/harness.h",
        "#pragma once\nint harness_answer(void);\n",
    );
    file(
        "harness/src/harness.c",
        "#include \"harness.h\"\nint harness_answer(void) { return 42; }\n",
    );
    file(
        "app/cabin.toml",
        r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[dev-dependencies]
harness = { path = "../harness" }

[target.applib]
type = "library"
sources = ["src/applib.cc"]

[target.tool]
type = "executable"
sources = ["src/main.cc"]

[target.other]
type = "executable"
sources = ["src/main.cc"]

[target.app_test]
type = "test"
sources = ["src/uses_harness.c"]
deps = ["harness"]

[target.demo]
type = "example"
sources = ["src/uses_harness.c"]
deps = ["harness"]

[target.broken]
type = "example"
sources = ["src/broken.c"]
"#,
    );
    file("app/src/applib.cc", "int applib_answer() { return 42; }\n");
    file("app/src/main.cc", "int main() { return 0; }\n");
    file(
        "app/src/uses_harness.c",
        r#"#include <stdio.h>
#include "harness.h"
int main(int argc, char** argv) {
    printf("answer=%d arg=%s\n", harness_answer(), argc > 1 ? argv[1] : "");
    return 0;
}
"#,
    );
    file("app/src/broken.c", "int main(void) { return missing; }\n");
    root.join("app/cabin.toml")
}

fn cabin_in(dir: &TempDir, command: &str, manifest: &Path) -> Command {
    let mut cmd = cabin();
    cmd.args([command, "--manifest-path"])
        .arg(manifest)
        .arg("--build-dir")
        .arg(dir.path().join("build"));
    cmd
}

#[test]
fn run_example_runs_it_with_dev_dependencies() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let manifest = write_app(dir.path());
    let assertion = cabin_in(&dir, "run", &manifest)
        .args(["--example", "demo", "--", "forwarded"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    assert!(stdout.contains("answer=42 arg=forwarded"), "got: {stdout}");
}

#[test]
fn run_example_refuses_a_target_of_another_kind() {
    let dir = TempDir::new().unwrap();
    let manifest = write_app(dir.path());
    cabin_in(&dir, "run", &manifest)
        .args(["--example", "tool"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--example `tool` matched a target of kind `executable`; expected `example`",
        ));
}

#[test]
fn build_builds_only_the_named_targets() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let manifest = write_app(dir.path());
    let built = |target: &str| {
        dir.path()
            .join("build/dev/packages/app")
            .join(host_exe(target))
            .exists()
    };

    cabin_in(&dir, "build", &manifest)
        .args(["--bin", "tool"])
        .assert()
        .success();
    assert!(built("tool"));
    assert!(!built("other"), "`other` was not named");

    // The test and the example need the dev-dependency.
    cabin_in(&dir, "build", &manifest)
        .args(["--lib", "applib", "--test", "app_test", "--example", "demo"])
        .assert()
        .success();
    assert!(built("app_test") && built("demo"));
    assert!(!built("other"), "`other` was not named");
}

#[test]
fn check_checks_a_named_example() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let manifest = write_app(dir.path());
    // The default selection leaves examples out.
    cabin_in(&dir, "check", &manifest).assert().success();
    cabin_in(&dir, "check", &manifest)
        .args(["--example", "broken"])
        .assert()
        .failure()
        // Ninja prints a failed command's output on its stdout.
        .stdout(predicate::str::contains("broken.c"));
}

#[test]
fn build_refuses_a_name_of_another_kind() {
    let dir = TempDir::new().unwrap();
    let manifest = write_app(dir.path());
    cabin_in(&dir, "build", &manifest)
        .args(["--lib", "tool"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--lib `tool` matched a target of kind `executable`; expected `library` or `shared-library` or `plugin` or `header-only`",
        ));
}
