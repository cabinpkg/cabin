//! CMake consumers of installed modules, built with `cl` and `clang-cl`.

use std::fmt::Write as _;

use super::*;
use crate::cxx_modules::{msvc_modules, native_msvc_required, write};

/// The compilers on `PATH` whose modules this CMake can scan. Cabin finds
/// Visual Studio by itself, CMake only in a developer shell. `clang-cl`
/// only on x64: a native ARM64 one builds for ARM64, which an x64 MSVC
/// environment cannot link.
fn compilers() -> Vec<&'static str> {
    let capabilities = StdCommand::new("cmake")
        .args(["-E", "capabilities"])
        .output();
    let Ok(output) = capabilities else {
        assert!(!native_msvc_required());
        eprintln!("skipping: CMake is not on PATH");
        return Vec::new();
    };
    let info: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let version = |part: &str| info["version"][part].as_u64().unwrap();
    let cmake = (version("major"), version("minor"));
    let mut found = Vec::new();
    if command_exists("cl") && cmake >= (3, 28) && msvc_modules(34) {
        found.push("cl");
    }
    let builds_modules = |driver: PathBuf| {
        let output = StdCommand::new(&driver).arg("--version").output().unwrap();
        let banner = String::from_utf8(output.stdout).unwrap();
        let version = cabin_core::parse_cxx_version_output(&banner).version;
        driver.with_file_name("clang-scan-deps.exe").is_file()
            && version.is_some_and(|version| version.major >= 20)
    };
    if cfg!(target_arch = "x86_64")
        && cmake >= (4, 4)
        && which::which("clang-cl").is_ok_and(builds_modules)
        && command_exists("cl")
    {
        found.push("clang-cl");
    }
    eprintln!("CMake {cmake:?} module consumers: {found:?}");
    assert!(found.contains(&"cl") || !native_msvc_required());
    found
}

fn run(dir: &Path, program: &str, args: &[&str]) -> String {
    let output = StdCommand::new(program)
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{program} {args:?}\n{log}");
    log.into_owned()
}

#[test]
fn a_moved_library_rebuilds_its_module_interfaces_for_each_configuration() {
    let compilers = compilers();
    for &cxx in &compilers {
        let dir = TempDir::new().unwrap();
        let temp = TempDir::new().unwrap();
        // Ninja takes headers below the first name for the system's, and
        // Cabin translates a depfile that holds a quotation mark.
        let package = temp.path().join("Program Files/it's");
        fs::create_dir_all(&package).unwrap();
        let package = package.as_path();
        let manifest = r#"[package]
name = "acme/numbers"
version = "0.1.0"
cxx-standard = "c++20"

[target.detail]
type = "library"
sources = ["private.cppm"]

[target.numbers]
type = "library"
sources = ["src/public.cppm", "src/piece.cppm", "implementation.cc"]
deps = ["detail"]
include-dirs = ["include"]
defines = ["COST=2"]
interface-defines = ["MARK=1"]

[target.forward]
type = "header-only"
interface-cxx-standard = "c++20"
deps = [{ name = "numbers", public = true }]
"#;
        write(package, "cabin.toml", manifest);
        write(
            package,
            "include/unit.hpp",
            "#pragma once\n#define UNIT 1\n",
        );
        write(package, "include/debug.hpp", "#define EXTRA 100\n");
        let interface = r#"module;
#include <stdio.h>
#include <unit.hpp>
#ifdef _DEBUG
#include "../include/debug.hpp"
#else
#define EXTRA 0
#endif
#ifdef MARK
#error The definition of a consumer reached the interface
#endif
export module math.api;
export import :piece;
#ifdef NDEBUG
export consteval int boost() { return UNIT + COST + EXTRA; }
#endif
export int answer();
"#;
        write(package, "src/public.cppm", interface);
        write(
            package,
            "src/piece.cppm",
            "export module math.api:piece;\nexport consteval int piece() { return 2; }\n",
        );
        write(
            package,
            "private.cppm",
            "export module hidden;\nexport int secret() { return 36; }\n",
        );
        write(
            package,
            "implementation.cc",
            "module math.api;\nimport hidden;\nint answer() { return secret(); }\n",
        );
        let prefix = dir.path().join("prefix");
        let install = || {
            let mut cmd = install(package, &prefix);
            cmd.args(["--offline", "--lib", "numbers", "--lib", "forward"])
                .args(["--force"])
                .env("CC", cxx)
                .env("CXX", cxx);
            cmd
        };
        install().assert().success();
        // The compiler reports this header, which no consumer would have,
        // also with a command longer than Windows allows.
        let mut long = "COST=2".to_owned();
        for i in 0..400 {
            let _ = write!(long, "\", \"D{i}={}", "x".repeat(100));
        }
        write(package, "cabin.toml", &manifest.replace("COST=2", &long));
        write(package, "src/local.hpp", "#define UNIT 1\n");
        write(
            package,
            "src/public.cppm",
            &interface.replace("<unit.hpp>", "\"local.hpp\""),
        );
        let refused = install().assert().failure();
        refused.stderr(predicate::str::contains("local.hpp` is a private input"));
        // It also reports a header behind a link that leads out of the
        // package. For `cl`, Cabin gives back only the root's spelling.
        let outside = temp.path().join("Outside");
        write(&outside, "Away.hpp", "#define UNIT 1\n");
        run(
            package,
            "cmd",
            &["/C", "mklink", "/J", r"src\Link", outside.to_str().unwrap()],
        );
        write(
            package,
            "src/public.cppm",
            &interface.replace("<unit.hpp>", "\"Link/Away.hpp\""),
        );
        let named = if cxx == "cl" { "away.hpp" } else { "Away.hpp" };
        let refused = install().assert().failure();
        refused.stderr(predicate::str::contains(format!(
            "{named}` is a private input"
        )));
        temp.close().unwrap();
        fs::rename(prefix, dir.path().join("moved")).unwrap();

        // As Cabin compiled the library: with the static C runtime.
        write(
            dir.path(),
            "CMakeLists.txt",
            r#"cmake_minimum_required(VERSION 3.28)
project(consumer LANGUAGES CXX)
set(CMAKE_MSVC_RUNTIME_LIBRARY "MultiThreaded")
find_package(numbers CONFIG REQUIRED)
add_executable(app main.cc)
target_link_libraries(app PRIVATE numbers::forward)
"#,
        );
        write(
            dir.path(),
            "main.cc",
            r#"#include <stdio.h>
import math.api;
#ifdef COST
#error A private definition reached the consumer
#endif
int main() { printf("%d\n", answer() + boost() + piece() + MARK); }
"#,
        );
        let compiler = format!("-DCMAKE_CXX_COMPILER={cxx}");
        for (build, generator, configs) in [
            ("multi", "Ninja Multi-Config", &["Debug", "Release"][..]),
            ("single", "Ninja", &[""]),
        ] {
            run(
                dir.path(),
                "cmake",
                &[
                    "-S",
                    ".",
                    "-B",
                    build,
                    "-G",
                    generator,
                    "-DCMAKE_PREFIX_PATH=moved",
                    &compiler,
                ],
            );
            for config in configs {
                let args = ["--build", build, "--config", config, "--verbose"];
                let args = &args[..if config.is_empty() { 2 } else { 5 }];
                let log = run(dir.path(), "cmake", args);
                eprintln!("{log}");
                let app = dir.path().join(build).join(config).join("app.exe");
                assert_eq!(output_of(&app), "42\n");
                let log = run(dir.path(), "cmake", args);
                assert!(log.contains("no work to do"), "{log}");
            }
        }
        let Some(other) = compilers.iter().find(|other| **other != cxx) else {
            continue;
        };
        let refused = StdCommand::new("cmake")
            .current_dir(dir.path())
            .args([
                "-S",
                ".",
                "-B",
                "other",
                "-G",
                "Ninja",
                "-DCMAKE_PREFIX_PATH=moved",
            ])
            .arg(format!("-DCMAKE_CXX_COMPILER={other}"))
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&refused.stderr);
        assert!(
            !refused.status.success() && error.contains("exports C++ modules"),
            "{error}"
        );
    }
}
