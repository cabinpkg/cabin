//! C++ named modules against real compilers.

use super::*;

/// The C and C++ compilers on this machine that build C++ modules,
/// under the names CI's images and Homebrew install them by.  An LLVM
/// Clang has `clang-scan-deps` beside it, which Apple's has not, and
/// one without its version in its name may be older than Clang 16.
fn module_compilers() -> Vec<[&'static str; 2]> {
    const KNOWN: [[&str; 3]; 4] = [
        ["clang", "clang++", "clang-scan-deps"],
        ["clang-18", "clang++-18", "clang-scan-deps-18"],
        ["gcc-14", "g++-14", "g++-14"],
        ["gcc-16", "g++-16", "g++-16"],
    ];
    let usable = |[cc, cxx, beside]: &[&str; 3]| {
        let beside_cxx = |cxx: PathBuf| cxx.with_file_name(beside).exists();
        let new_enough = || {
            let version = std::process::Command::new(cxx).arg("-dumpversion").output();
            let version = String::from_utf8(version.unwrap().stdout).unwrap();
            let major = version.split('.').next().unwrap().trim();
            *cxx != "clang++" || major.parse::<u32>().unwrap() >= 16
        };
        command_exists(cc) && which::which(cxx).is_ok_and(beside_cxx) && new_enough()
    };
    let found = KNOWN.into_iter().filter(usable);
    found.map(|[cc, cxx, _]| [cc, cxx]).collect()
}

fn write(dir: &Path, path: &str, body: &str) {
    assert_fs::fixture::ChildPath::new(dir.join(path))
        .write_str(body)
        .unwrap();
}

/// Package `base` with the module `base`, and package `greet` with a
/// library of the module `greet`, a partition of it, a unit that
/// implements it and imports `base`, and a source without modules,
/// beside the program `app` that imports `greet`.
fn write_project(dir: &Path) {
    write(
        dir,
        "base/cabin.toml",
        r#"[package]
name = "base"
version = "0.1.0"
cxx-standard = "c++20"

[target.base]
type = "library"
sources = ["src/base.cppm"]
"#,
    );
    write(
        dir,
        "base/src/base.cppm",
        "export module base;\nexport int base() { return 40; }\n",
    );
    write(
        dir,
        "greet/cabin.toml",
        r#"[package]
name = "greet"
version = "0.1.0"
cxx-standard = "c++20"

[dependencies]
base = { path = "../base" }

[target.greet]
type = "library"
sources = ["src/greet.cppm", "src/part.cppm", "src/greet_impl.cc", "src/plain.cc"]
deps = ["base:base"]

[target.app]
type = "executable"
sources = ["src/main.cc"]
deps = ["greet"]
"#,
    );
    write(
        dir,
        "greet/src/greet.cppm",
        r"module;
#include <string>
export module greet;
export import :part;
export std::string greet();
",
    );
    write(
        dir,
        "greet/src/part.cppm",
        "export module greet:part;\nexport inline int part() { return 2; }\n",
    );
    write(
        dir,
        "greet/src/greet_impl.cc",
        r"module;
#include <string>
module greet;
import base;
std::string greet() { return std::to_string(base() + part()); }
",
    );
    write(dir, "greet/src/plain.cc", "int plain() { return 0; }\n");
    write(dir, "greet/src/main.cc", MAIN);
}

const MAIN: &str = r#"#include <cstdio>
import greet;
int main() { std::printf("%s %d\n", greet().c_str(), part()); }
"#;

/// A program builds from modules of its own package and of a
/// dependency, and a change to a module interface rebuilds what
/// imports it; a check, which links nothing, still compiles the
/// interfaces it reads.
#[test]
fn modules_build_rebuild_and_check_across_packages() {
    require_cxx_build_tools();
    let compilers = module_compilers();
    if compilers.is_empty() {
        eprintln!("skipping: no LLVM Clang with clang-scan-deps and no GCC 14 or later on PATH");
        return;
    }
    for [cc, cxx] in compilers {
        let tmp = TempDir::new().unwrap();
        // Module maps and response files quote their paths.
        let dir = tmp.path().join("mod ules");
        write_project(&dir);
        let cabin_in = |build_dir: &str, args: &[&str]| {
            cabin()
                .args(args)
                .args(["--build-dir", build_dir])
                .env("CC", cc)
                .env("CXX", cxx)
                .current_dir(dir.join("greet"))
                .assert()
        };

        cabin_in("build", &["run"])
            .success()
            .stdout(predicate::str::ends_with("\n42 2\n"));
        cabin_in("build", &["-v", "build"])
            .success()
            .stdout(predicate::str::contains("ninja: no work to do."));

        // `part` is inline, so only a recompile of what imports it
        // changes what the program prints.
        write(
            &dir,
            "greet/src/part.cppm",
            "export module greet:part;\nexport inline int part() { return 3; }\n",
        );
        cabin_in("build", &["run"])
            .success()
            .stdout(predicate::str::ends_with("\n43 3\n"));

        cabin_in("checked", &["check"]).success();
        write(
            &dir,
            "greet/src/main.cc",
            &MAIN.replace("part()", "part(1)"),
        );
        // Ninja prints what a failed command wrote to either stream.
        cabin_in("checked", &["check"])
            .failure()
            .stdout(predicate::str::contains("main.cc"));
    }
}

/// What `cabin new --modules` writes builds as it is: a program that
/// imports its module, and a library that is one.
#[test]
fn module_scaffolds_build() {
    require_cxx_build_tools();
    let compilers = module_compilers();
    if compilers.is_empty() {
        eprintln!("skipping: no LLVM Clang with clang-scan-deps and no GCC 14 or later on PATH");
        return;
    }
    for [cc, cxx] in compilers {
        let dir = TempDir::new().unwrap();
        let cabin_in = |package: &str, args: &[&str]| {
            let mut cmd = cabin();
            cmd.args(args).env("CC", cc).env("CXX", cxx);
            cmd.current_dir(dir.path().join(package)).assert()
        };
        // Names the templates cannot use as they are: a program
        // defines `main`, and no module is named `import`.
        cabin_in("", &["new", "--modules", "main"]).success();
        cabin_in("main", &["run"]).success();
        cabin_in("", &["new", "--lib", "--modules", "import"]).success();
        cabin_in("import", &["build"]).success();
    }
}

/// A module is imported across the same boundary a header is included
/// across: one of a target's private dependency is not its
/// dependents' to import.
#[test]
fn a_module_of_a_private_dependency_is_not_importable() {
    require_cxx_build_tools();
    for [cc, cxx] in module_compilers() {
        let tmp = TempDir::new().unwrap();
        write_project(tmp.path());
        write(
            tmp.path(),
            "greet/src/main.cc",
            &MAIN.replace("import greet;", "import greet;\nimport base;"),
        );
        cabin()
            .arg("build")
            .env("CC", cc)
            .env("CXX", cxx)
            .current_dir(tmp.path().join("greet"))
            .assert()
            .failure()
            .stdout(predicate::str::contains(
                "imports the module `base` of `base:base`, which `greet:app` reaches only through another target's private dependency; name `base:base` in the `deps` of `greet:app`",
            ));
    }
}

/// A program imports a module of a library it gets from a registry
/// and one whose interface its build script writes, and a second
/// build finds nothing to do.
#[test]
fn modules_of_a_registry_package_and_a_build_script_are_imported() {
    require_c_and_cxx_build_tools();
    for [cc, cxx] in module_compilers() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        write(
            dir,
            "greet/cabin.toml",
            r#"[package]
name = "acme/greet"
version = "0.1.0"
license = "MIT"
cxx-standard = "c++20"

[target.greet]
type = "library"
sources = ["src/greet.cppm", "src/part.cppm", "src/impl.cc"]
"#,
        );
        write(
            dir,
            "greet/src/greet.cppm",
            "export module greet;\nexport import :part;\nexport int answer();\n",
        );
        write(
            dir,
            "greet/src/part.cppm",
            "export module greet:part;\nexport inline int part() { return 2; }\n",
        );
        write(
            dir,
            "greet/src/impl.cc",
            "module greet;\nint answer() { return 40; }\n",
        );
        let registry = dir.join("registry");
        cabin()
            .args(["publish", "--no-verify", "--registry-dir"])
            .arg(&registry)
            .current_dir(dir.join("greet"))
            .assert()
            .success();

        write(
            dir,
            "app/cabin.toml",
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++20"

[dependencies]
"acme/greet" = "0.1.0"

[target.app]
type = "executable"
sources = ["src/main.cc"]
deps = ["acme/greet"]
"#,
        );
        write(
            dir,
            "app/src/main.cc",
            r#"#include <cstdio>
import greet;
import gen;
int main() { std::printf("%d\n", answer() + part() + gen()); }
"#,
        );
        write(
            dir,
            "app/build.c",
            r#"#include <stdio.h>
#include <stdlib.h>

static int put(const char *path, const char *text) {
    FILE *file = fopen(path, "w");
    return file && fputs(text, file) >= 0 && fclose(file) == 0;
}

int main(void) {
    char interface[4096], lines[8192];
    snprintf(interface, sizeof interface, "%s/gen.cppm", getenv("CABIN_OUT_DIR"));
    snprintf(lines, sizeof lines, "source app %s\n", interface);
    return !(put(interface, "export module gen;\nexport int gen() { return 1; }\n")
        && put(getenv("CABIN_RESULT_FILE"), lines));
}
"#,
        );
        let cabin_app = |args: &[&str]| {
            cabin()
                .args(args)
                .arg("--index-path")
                .arg(&registry)
                .arg("--cache-dir")
                .arg(dir.join("cache"))
                .env("CC", cc)
                .env("CXX", cxx)
                .current_dir(dir.join("app"))
                .assert()
                .success()
        };
        cabin_app(&["run"]).stdout(predicate::str::ends_with("\n43\n"));
        // The build script's program is a run of Ninja of its own, and
        // the script runs outside of both.
        let unchanged = cabin_app(&["-v", "build"]);
        let unchanged = String::from_utf8_lossy(&unchanged.get_output().stdout);
        let runs = unchanged.matches("ninja: Entering directory").count();
        assert!(
            runs > 0
                && unchanged.matches("ninja: no work to do.").count() == runs
                && !unchanged.contains("Running build script"),
            "{cc}: {unchanged}"
        );
    }
}

/// A precompiled header serves a source that imports a module with
/// Clang, and none with GCC, which reads none in a compile that uses
/// modules and which Cabin reports; neither falls back to the header
/// as text, and the program runs the same with `--no-pch`.
#[test]
fn a_precompiled_header_serves_module_importers_where_the_compiler_can() {
    require_cxx_build_tools();
    for [cc, cxx] in module_compilers() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        write(
            dir,
            "cabin.toml",
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++20"

[target.app]
type = "executable"
sources = ["src/answer.cppm", "src/main.cc"]
cxx-pch = "src/pch.h"
"#,
        );
        write(
            dir,
            "src/pch.h",
            "#pragma once\n#include <cstdio>\n#define PCH_FIRST 1\n",
        );
        write(
            dir,
            "src/answer.cppm",
            "export module answer;\nexport int answer() { return 42; }\n",
        );
        write(
            dir,
            "src/main.cc",
            r#"#include <cstdio>
import answer;
#ifdef PCH_FIRST
const int prefixed = 1;
#else
const int prefixed = 0;
#endif
int main() { std::printf("%d %d\n", answer(), prefixed); }
"#,
        );
        let gcc = cc.starts_with("gcc");
        let run = |args: &[&str]| {
            cabin()
                .arg("run")
                .args(args)
                .args(["--build-dir", "build"])
                .env("CC", cc)
                .env("CXX", cxx)
                .current_dir(dir)
                .assert()
                .success()
        };
        let expected = if gcc { "42 0\n" } else { "42 1\n" };
        let output = run(&[]).stdout(predicate::str::ends_with(expected));
        let stderr = String::from_utf8_lossy(&output.get_output().stderr).into_owned();
        assert_eq!(
            stderr.contains("which no compile reads"),
            gcc,
            "{cc}: {stderr}"
        );
        run(&["--no-pch"]).stdout(predicate::str::ends_with("42 0\n"));
    }
}

/// `cabin collate-modules` shows the cause of a bad request file once.
#[test]
fn collate_modules_shows_each_cause_once() {
    let tmp = TempDir::new().unwrap();
    let bad = tmp.path().join("bad.json");
    fs::write(&bad, "{bad").unwrap();
    let not_json = serde_json::from_str::<serde_json::Value>("{bad").unwrap_err();
    for (request, cause) in [
        (tmp.path().join("missing.json"), "(os error".to_owned()),
        (bad, not_json.to_string()),
    ] {
        let assert = cabin()
            .arg("collate-modules")
            .arg(&request)
            .assert()
            .failure();
        let stderr = stderr_with_wrapping_joined(&assert);
        assert_eq!(
            stderr.matches(&cause.replace(' ', "")).count(),
            1,
            "{stderr}"
        );
    }
}

/// Exercise the two packages in `examples/named-modules` with each module compiler.
#[test]
fn named_modules_example() {
    require_cxx_build_tools();
    let compilers = module_compilers();
    if compilers.is_empty() {
        eprintln!("skipping: no tested compiler supports named modules");
        return;
    }
    for [cc, cxx] in compilers {
        let dir = TempDir::new().unwrap();
        dir.copy_from(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/named-modules"),
            &["**"],
        )
        .unwrap();
        let exec = |verb: &str| {
            cabin()
                .current_dir(dir.path())
                .env("CC", cc)
                .env("CXX", cxx)
                .arg(verb)
                .assert()
                .success()
        };
        exec("check");
        exec("build");
        exec("run").stdout(predicate::str::contains("Hello, Cabin!"));
        eprintln!("checked, built and ran the named module example with {cxx}");
    }
}
