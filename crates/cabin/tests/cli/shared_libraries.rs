//! `shared-library` targets, built and run with the host toolchain: a
//! program finds the shared libraries it links without help from the
//! caller's environment.

use super::*;

/// `greet` is a C++ shared library with a C interface and a private
/// static library; `app` holds a C program, a C++ program and a C
/// test that link it.  Returns the app's directory.
fn write_packages(root: &Path) -> PathBuf {
    let file = |path: &str, text: &str| {
        assert_fs::fixture::ChildPath::new(root.join(path))
            .write_str(text)
            .unwrap();
    };
    file(
        "greet/cabin.toml",
        r#"[package]
name = "greet"
version = "0.1.0"
cxx-standard = "c++17"
interface-c-standard = "c99"

[target.detail]
type = "library"
sources = ["src/detail.cc"]

[target.greet]
type = "shared-library"
sources = ["src/greet.cc"]
include-dirs = ["include"]
defines = ["GREET_BUILD"]
deps = ["detail"]
"#,
    );
    file(
        "greet/include/greet.h",
        r#"#pragma once
#if !defined(_WIN32)
#  define GREET_API __attribute__((visibility("default")))
#elif defined(GREET_BUILD)
#  define GREET_API __declspec(dllexport)
#else
#  define GREET_API __declspec(dllimport)
#endif
#ifdef __cplusplus
extern "C" {
#endif
GREET_API int greet_answer(void);
#ifdef __cplusplus
}
#endif
"#,
    );
    file("greet/src/detail.h", "int detail_value();\n");
    file(
        "greet/src/detail.cc",
        "#include \"detail.h\"\nint detail_value() { return 40; }\n",
    );
    file(
        "greet/src/greet.cc",
        r#"#include "greet.h"
#include "detail.h"
int greet_answer(void) { return detail_value() + 2; }
"#,
    );
    file(
        "app/cabin.toml",
        r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[dependencies]
greet = { path = "../greet" }

[target.capp]
type = "executable"
sources = ["src/main.c"]
deps = ["greet:greet"]

[target.cxxapp]
type = "executable"
sources = ["src/main.cc"]
deps = ["greet:greet"]

[target.answer]
type = "test"
sources = ["src/test.c"]
deps = ["greet:greet"]
"#,
    );
    let main = r#"#include <stdio.h>
#include "greet.h"
int main(void) {
    printf("answer=%d\n", greet_answer());
    return 0;
}
"#;
    file("app/src/main.c", main);
    file("app/src/main.cc", main);
    file(
        "app/src/test.c",
        "#include \"greet.h\"\nint main(void) { return greet_answer() == 42 ? 0 : 1; }\n",
    );
    root.join("app")
}

fn cabin_in(dir: &TempDir, command: &str, app: &Path) -> Command {
    let mut cmd = cabin();
    cmd.args([command, "--manifest-path"])
        .arg(app.join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"));
    cmd
}

#[test]
fn programs_and_tests_run_with_the_shared_library_they_link() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let app = write_packages(dir.path());
    for bin in ["capp", "cxxapp"] {
        cabin_in(&dir, "run", &app)
            .args(["--bin", bin])
            .assert()
            .success()
            .stdout(predicate::str::contains("answer=42"));
    }
    cabin_in(&dir, "test", &app).assert().success();
}

/// `cabin install` copies the programs alone, so it refuses one that
/// would look for its shared library in the build directory.
#[test]
fn install_refuses_a_program_that_links_a_shared_library_target() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let app = write_packages(dir.path());
    cabin()
        .args(["install", "--path"])
        .arg(&app)
        .arg("--root")
        .arg(dir.path().join("root"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("shared librar"));
}
