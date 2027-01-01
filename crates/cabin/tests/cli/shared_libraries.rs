//! `shared-library` targets, built and run with the host toolchain: a
//! program that Cabin runs or installs finds the shared libraries it
//! links without help from the caller's environment.

use std::process::Command as StdCommand;

use super::*;

/// `greet` is a C++ shared library with a C interface, a private
/// static library and a private shared one; `app` holds a C program,
/// a C++ program and a C test that link it.  Returns the app's
/// directory.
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
c-standard = "c11"
cxx-standard = "c++17"
interface-c-standard = "c99"

[target.detail]
type = "library"
sources = ["src/detail.cc"]

[target.base]
type = "shared-library"
sources = ["src/base.c"]

[target.greet]
type = "shared-library"
sources = ["src/greet.cc"]
include-dirs = ["include"]
defines = ["GREET_BUILD"]
deps = ["detail", "base"]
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
    file(
        "greet/src/base.c",
        r"#ifdef _WIN32
__declspec(dllexport)
#endif
int base_value(void) { return 2; }
",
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
extern "C" int base_value(void);
int greet_answer(void) { return detail_value() + base_value(); }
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

/// Runs `program`, which loads `greet` from the installation at
/// `root`.  Windows has no run path: a DLL that is not beside the
/// program is found on `PATH`.
fn assert_answers(program: &Path, root: &Path) {
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let path = std::iter::once(root.join("bin")).chain(std::env::split_paths(&inherited));
    let output = StdCommand::new(program)
        .env("PATH", std::env::join_paths(path).unwrap())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("answer=42"), "{output:?}");
}

/// `cabin install` copies the shared libraries a program loads with
/// it, and the program finds them from wherever the root is moved.
#[test]
fn installed_programs_find_their_shared_library_where_the_root_is_moved() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let app = write_packages(dir.path());
    cabin()
        .args(["install", "--path"])
        .arg(&app)
        .arg("--root")
        .arg(dir.path().join("root"))
        .assert()
        .success();
    let root = dir.path().join("moved");
    fs::rename(dir.path().join("root"), &root).unwrap();
    for bin in ["capp", "cxxapp"] {
        let program = root.join("bin").join(host_exe(bin));
        let output = StdCommand::new(&program).output().unwrap();
        assert!(output.status.success(), "{bin}: {output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("answer=42"), "{bin}: {output:?}");
    }
}

/// `--lib` installs a shared library for a build that does not use
/// Cabin: a CMake project and a pkg-config user link it and load it
/// from wherever the root is moved, without the static library it has
/// linked into itself and without the C++ runtime it is written with.
#[test]
fn an_installed_shared_library_is_linked_through_cmake_and_pkg_config() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let app = write_packages(dir.path());
    cabin()
        .args(["install", "--lib", "greet", "--path"])
        .arg(dir.path().join("greet"))
        .arg("--root")
        .arg(dir.path().join("root"))
        .assert()
        .success();
    let root = dir.path().join("moved");
    fs::rename(dir.path().join("root"), &root).unwrap();
    let main = app.join("src/main.c");

    if command_exists("cmake") && (cfg!(not(windows)) || command_exists("cl")) {
        let consumer = dir.child("consumer");
        consumer
            .child("CMakeLists.txt")
            .write_str(
                r#"cmake_minimum_required(VERSION 3.16)
project(consumer C)
find_package(greet 0.1 REQUIRED)
add_executable(app main.c)
target_link_libraries(app PRIVATE greet::greet)
"#,
            )
            .unwrap();
        fs::copy(&main, consumer.path().join("main.c")).unwrap();
        let build = dir.path().join("cmake-build");
        let mut configure = StdCommand::new("cmake");
        configure.args(["-G", "Ninja", "-DCMAKE_BUILD_TYPE=Release", "-S"]);
        configure.arg(consumer.path()).arg("-B").arg(&build);
        configure.arg(format!("-DCMAKE_PREFIX_PATH={}", root.display()));
        let configured = configure.output().unwrap();
        assert!(configured.status.success(), "{configured:?}");
        let compiled = StdCommand::new("cmake")
            .arg("--build")
            .arg(&build)
            .output()
            .unwrap();
        assert!(compiled.status.success(), "{compiled:?}");
        assert_answers(&build.join(host_exe("app")), &root);
    } else {
        eprintln!("skipping the CMake consumer: cmake, or its compiler, is not on PATH");
    }

    #[cfg(unix)]
    if command_exists("pkg-config") && command_exists("cc") {
        let flags = StdCommand::new("pkg-config")
            .args(["--cflags", "--libs", "greet"])
            .env("PKG_CONFIG_PATH", root.join("lib/pkgconfig"))
            .output()
            .unwrap();
        assert!(flags.status.success(), "{flags:?}");
        let program = dir.path().join("pc-app");
        // The file says what to link; where the program looks for the
        // library when it runs is its builder's to say.
        let compiled = StdCommand::new("sh")
            .arg("-c")
            .arg(format!(
                "cc \"$MAIN\" {} -Wl,-rpath,\"$LIB\" -o \"$APP\"",
                String::from_utf8(flags.stdout).unwrap().trim()
            ))
            .env("MAIN", &main)
            .env("LIB", root.join("lib"))
            .env("APP", &program)
            .output()
            .unwrap();
        assert!(compiled.status.success(), "{compiled:?}");
        assert_answers(&program, &root);
    } else {
        eprintln!("skipping the pkg-config consumer: pkg-config is not on PATH");
    }
}
