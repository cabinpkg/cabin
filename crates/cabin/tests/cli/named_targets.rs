//! Choosing targets on the command line: `cabin run --example`, and
//! `--lib` / `--bin` / `--test` / `--example`, `--bins` / `--tests` /
//! `--examples`, and `--all-targets` on `cabin build` and `cabin check`.
//! A selected test or example gets the selected packages'
//! dev-dependencies.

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

    cabin_in(&dir, "build", &manifest)
        .args(["--bins", "--tests"])
        .assert()
        .success();
    assert!(built("other"));
}

#[test]
fn a_plural_flag_that_selects_no_target_is_an_error() {
    let dir = TempDir::new().unwrap();
    write_twin_members(dir.path());
    cabin()
        .current_dir(dir.path())
        .args(["build", "--bins"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "the selected packages have no target for `--bins`",
        ));
}

#[test]
fn check_checks_selected_examples() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let manifest = write_app(dir.path());
    // The default selection leaves examples out.
    cabin_in(&dir, "check", &manifest).assert().success();
    // `demo` plans only with the dev-dependency.
    for selected in [&["--example", "broken"][..], &["--examples"]] {
        cabin_in(&dir, "check", &manifest)
            .args(selected)
            .assert()
            .failure()
            // Ninja prints a failed command's output on its stdout.
            .stdout(predicate::str::contains("broken.c"));
    }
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

/// `left`, in C and the workspace's default member, and `right`, in
/// C++, name their targets alike.  Each source is named for its
/// package and its target.
fn write_twin_members(root: &Path) {
    let file = |path: &str, text: &str| {
        assert_fs::fixture::ChildPath::new(root.join(path))
            .write_str(text)
            .unwrap();
    };
    file(
        "cabin.toml",
        r#"[workspace]
members = ["left", "right"]
default-members = ["left"]
"#,
    );
    for (package, ext) in [("left", "c"), ("right", "cc")] {
        file(
            &format!("{package}/cabin.toml"),
            &format!(
                r#"[package]
name = "{package}"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[features]
extra = []

[target.core]
type = "library"
sources = ["{package}_core.{ext}"]

[target.unit]
type = "test"
sources = ["{package}_unit.{ext}"]
deps = ["core"]

[target.demo]
type = "example"
sources = ["{package}_demo.{ext}"]
deps = ["core"]

[target.gated]
type = "test"
sources = ["{package}_gated.{ext}"]
required-features = ["extra"]
"#
            ),
        );
        file(
            &format!("{package}/{package}_core.{ext}"),
            "int core_answer(void) { return 42; }\n",
        );
        for target in ["unit", "demo", "gated"] {
            file(
                &format!("{package}/{package}_{target}.{ext}"),
                "int main(void) { return 0; }\n",
            );
        }
    }
}

/// The file names in the compilation database the command wrote.
fn database_sources(build_dir: &Path) -> Vec<String> {
    let text = fs::read_to_string(build_dir.join("dev/compile_commands.json")).unwrap();
    let database: serde_json::Value = serde_json::from_str(&text).unwrap();
    let mut names: Vec<String> = database
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            let file = Path::new(entry["file"].as_str().unwrap());
            file.file_name().unwrap().to_str().unwrap().to_owned()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn plural_flags_cover_the_enabled_targets_of_the_selected_packages() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_twin_members(dir.path());
    let left: &[&str] = &["left_core.c", "left_demo.c", "left_unit.c"];
    let right: &[&str] = &["right_core.cc", "right_demo.cc", "right_unit.cc"];
    let both = &[left, right].concat();
    for (args, expected) in [
        (&[][..], &["left_core.c"][..]),
        (&["--all-targets"], left),
        (&["--all-targets", "--workspace"], both),
        (&["--all-targets", "-p", "right"], right),
        (
            &["--all-targets", "--workspace", "--exclude", "left"],
            right,
        ),
        (
            &["--all-targets", "--all-features"],
            &["left_core.c", "left_demo.c", "left_gated.c", "left_unit.c"],
        ),
        (&["--tests"], &["left_core.c", "left_unit.c"]),
        (&["--examples"], &["left_core.c", "left_demo.c"]),
        (&["--tests", "--examples", "--test", "unit"], left),
        (
            &["--tests", "--lib", "core", "-p", "right"],
            &["right_core.cc", "right_unit.cc"],
        ),
        (&["--tests", "--workspace", "--example", "demo"], both),
        (
            &["--tests", "--all-features"],
            &["left_core.c", "left_gated.c", "left_unit.c"],
        ),
    ] {
        let build_dir = dir.path().join("build-ide");
        cabin()
            .current_dir(dir.path())
            .arg("check")
            .args(args)
            .arg("--build-dir")
            .arg(&build_dir)
            .assert()
            .success();
        assert_eq!(database_sources(&build_dir), expected, "{args:?}");
    }
    // `--tests` alone skips the target, and naming it still asks for it.
    cabin()
        .current_dir(dir.path())
        .args(["check", "--tests", "--test", "gated"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("gated").and(predicate::str::contains("extra")));
}

/// `--all-targets` wins over a named target, as in Cargo.
#[test]
fn all_targets_builds_tests_and_examples_with_dev_dependencies() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let manifest = write_app(dir.path());
    cabin_in(&dir, "check", &manifest)
        .arg("--all-targets")
        .assert()
        .failure()
        .stdout(predicate::str::contains("broken.c"));

    fs::write(
        dir.path().join("app/src/broken.c"),
        "int main(void) { return 0; }\n",
    )
    .unwrap();
    cabin_in(&dir, "build", &manifest)
        .args(["--all-targets", "--bin", "tool"])
        .assert()
        .success();
    for target in ["tool", "other", "app_test", "demo", "broken"] {
        let built = dir.path().join("build/dev/packages/app");
        assert!(built.join(host_exe(target)).exists(), "`{target}`");
    }
}

#[test]
fn all_targets_with_every_target_gated_names_the_missing_features() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"
c-standard = "c11"

[features]
tls = []

[target.tls]
type = "library"
sources = ["tls.c"]
required-features = ["tls"]

[target.tls_test]
type = "test"
sources = ["tls.c"]
required-features = ["tls"]
"#,
        )
        .unwrap();
    let test_gate = r#"`demo:tls_test` requires ["tls"]"#;
    cabin_in(&dir, "check", &dir.path().join("cabin.toml"))
        .arg("--all-targets")
        .assert()
        .failure()
        .stderr(predicate::str::contains(r#"`demo:tls` requires ["tls"]"#))
        .stderr(predicate::str::contains(test_gate))
        .stderr(predicate::str::contains("--features"));
    cabin_in(&dir, "check", &dir.path().join("cabin.toml"))
        .arg("--tests")
        .assert()
        .failure()
        .stderr(predicate::str::contains(r"`demo:tls` requires").not())
        .stderr(predicate::str::contains(test_gate));
}
