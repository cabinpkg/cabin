//! C++ named modules against real compilers.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use super::*;

/// The C and C++ compilers on this machine that build C++ modules,
/// under the names CI's images and Homebrew install them by.  An LLVM
/// Clang has `clang-scan-deps` beside it, which Apple's has not, and
/// one without its version in its name may be older than Clang 16.
pub(super) fn module_compilers() -> Vec<[&'static str; 2]> {
    const KNOWN: [[&str; 3]; 5] = [
        ["clang", "clang++", "clang-scan-deps"],
        ["clang-18", "clang++-18", "clang-scan-deps-18"],
        ["gcc-14", "g++-14", "g++-14"],
        ["gcc-15", "g++-15", "g++-15"],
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
    let mut compilers: Vec<_> = found.map(|[cc, cxx, _]| [cc, cxx]).collect();
    if cfg!(windows) && msvc_modules(34) {
        compilers.insert(0, ["cl", "cl"]);
    }
    eprintln!("named module compilers: {compilers:?}");
    compilers
}

pub(super) fn native_msvc_required() -> bool {
    std::env::var("REQUIRE_NATIVE_MSVC_MODULES").as_deref() == Ok("true")
}

/// Whether to run what needs `cl.exe` 19 with this minor version.
pub(super) fn msvc_modules(minor: u32) -> bool {
    // The required run must build with Cabin's discovery even when the
    // developer shell has a different cl on PATH.
    native_msvc_required() || msvc_at_least(minor)
}

/// Whether `cl.exe` is at least version 19 with this minor version.
pub(super) fn msvc_at_least(minor: u32) -> bool {
    which::which("cl")
        .ok()
        .or_else(|| cabin_toolchain::msvc_tool_path("cl"))
        .as_deref()
        .is_some_and(|cl| msvc_module_toolset(cl, minor))
}

fn msvc_module_toolset(cl: &Path, minor: u32) -> bool {
    let output = Command::new(cl).arg("--version").output().unwrap();
    let banner = String::from_utf8_lossy(&output.stderr);
    eprintln!("{banner}");
    let compiler = cabin_core::parse_cxx_version_output(&banner);
    compiler.kind == cabin_core::CompilerKind::Msvc
        && compiler
            .version
            .is_some_and(|v| (v.major, v.minor) >= (19, Some(minor)))
}

pub(super) fn module_cabin(cxx: &str) -> Command {
    let mut cmd = cabin();
    // An activated developer shell can target x64 even on ARM64.
    if matches!(cxx, "cl" | "clang-cl") && native_msvc_required() {
        let path = std::env::var_os("PATH").unwrap();
        let dirs = std::env::split_paths(&path).filter(|p| !p.join("cl.exe").is_file());
        cmd.env("PATH", std::env::join_paths(dirs).unwrap())
            .env_remove("INCLUDE")
            .env_remove("LIB")
            .env_remove("VCINSTALLDIR")
            .env_remove("VSCMD_ARG_TGT_ARCH");
    }
    cmd
}

pub(super) fn compile_commands(build: &Path) -> Vec<serde_json::Value> {
    let db = fs::read(build.join("dev/compile_commands.json")).unwrap();
    serde_json::from_slice(&db).unwrap()
}

/// Package `base` with the module `base`, and package `greet` with a
/// library of the module `greet`, a partition of it, a unit that
/// implements it and imports `base`, and a source without modules,
/// beside the program `app` that imports `greet`.
pub(super) fn write_packages(dir: &Path) {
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
    write(dir, "greet/src/plain.cc", "int plain() { return 0; }\n");
}

fn write_project(dir: &Path) {
    write_packages(dir);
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
        "export module greet:part;\nexport consteval int part() { return 2; }\n",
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
        eprintln!("skipping: no compiler with named module support");
        return;
    }
    for [cc, cxx] in compilers {
        let tmp = TempDir::new().unwrap();
        // Module maps and response files quote their paths.
        let dir = tmp.path().join("mod ules");
        write_project(&dir);
        let cabin_in = |build_dir: &str, args: &[&str]| {
            module_cabin(cxx)
                .args(args)
                .args(["--build-dir", build_dir])
                .env("CC", cc)
                .env("CXX", cxx)
                .current_dir(dir.join("greet"))
                .assert()
        };

        cabin_in("build", &["run", "-j", "4"])
            .success()
            .stdout(predicate::str::diff("42 2\n").normalize());
        let commands = compile_commands(&dir.join("greet/build"));
        let compiler = &commands[0]["arguments"][0];
        eprintln!("cross-package module compiler: {compiler}");
        if cxx == "cl" {
            assert!(msvc_module_toolset(
                Path::new(compiler.as_str().unwrap()),
                34
            ));
        }
        cabin_in("build", &["-v", "build"])
            .success()
            .stderr(predicate::function(idle));

        // Both callers evaluate `part` at compile time. Relinking with
        // a new object alone cannot make either result change.
        write(
            &dir,
            "greet/src/part.cppm",
            "export module greet:part;\nexport consteval int part() { return 3; }\n",
        );
        cabin_in("build", &["run"])
            .success()
            .stdout(predicate::str::diff("43 3\n").normalize());

        if cxx.starts_with("g++") {
            // GCC compiles the source it saves in a second step, with most
            // options of the first.
            module_cabin(cxx)
                .args(["run", "--build-dir", "saved"])
                .env("CC", cc)
                .env("CXX", cxx)
                .env("CXXFLAGS", "-save-temps=obj")
                .current_dir(dir.join("greet"))
                .assert()
                .success()
                .stdout(predicate::str::diff("43 3\n").normalize());
        }

        cabin_in("checked", &["check"]).success();
        write(
            &dir,
            "greet/src/main.cc",
            &MAIN.replace("part()", "undeclared_symbol"),
        );
        cabin_in("checked", &["check"])
            .failure()
            .stderr(predicate::str::contains("undeclared_symbol"));
    }
}

/// A header alone can change the required IFC. Force a command longer
/// than CreateProcess accepts so a nested response file loses the map.
#[cfg(windows)]
#[test]
fn msvc_rescans_imports_and_builds_internal_partitions() {
    if !msvc_modules(34) {
        eprintln!("skipping: no supported MSVC toolset");
        return;
    }
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let padding = "x".repeat(100);
    let mut defines = vec![r#"CABIN_LABEL="my build\\app""#.to_owned()];
    defines.extend((1..640).map(|i| format!("PAD{i}={padding}")));
    let manifest = |defines: &[String]| {
        format!(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c17"
cxx-standard = "c++20"

[target.app]
type = "executable"
sources = [
    "src/choice.ixx", "src/api.ixx", "src/detail.cppm",
    "src/choice.ixx.obj+.rsp/café.cppm", "src/café.cc", "src/main.cc", "src/value.c",
]
cxx-pch = "src/pch.h"
defines = {defines:?}
"#
        )
    };
    write(dir, "cabin.toml", &manifest(&defines));
    write(dir, "src/pch.h", "#pragma once\n#include <cstdio>\n");
    write(dir, "src/value.c", "int offset(void) { return 10; }\n");
    write(
        dir,
        "src/choice.ixx",
        "export module choice;\nexport import :api;\n",
    );
    write(
        dir,
        "src/api.ixx",
        "export module choice:api;\nimport :detail;\nexport int answer() { return value(); }\n",
    );
    write(
        dir,
        "src/detail.cppm",
        "module choice:detail;\nint value() { return 1; }\n",
    );
    // Appending +.rsp to the first object's path would overwrite a directory.
    write(
        dir,
        "src/choice.ixx.obj+.rsp/café.cppm",
        "export module other;\nexport int answer();\n",
    );
    write(
        dir,
        "src/café.cc",
        "module other;\nint answer() { return 2; }\n",
    );
    write(
        dir,
        "src/main.cc",
        r#"#include "select.h"
#if SELECT == 1 && defined(PAD639)
import choice;
#elif SELECT == 2
import other;
#else
import missing;
#endif
extern "C" int offset(void);
int main() { std::printf("%s %d\n", CABIN_LABEL, answer() + offset()); }
"#,
    );
    let app = |args: &[&str]| {
        module_cabin("cl")
            .current_dir(dir)
            .args(args)
            .args(["--build-dir", "my build"])
            .assert()
    };
    write(dir, "src/select.h", "#define SELECT 1\n");
    let tidy = app(&["tidy"]).failure();
    let stderr = stderr_with_wrapping_joined(&tidy);
    let reason = "clang-tidy cannot read MSVC compiled module interfaces";
    assert!(
        stderr.contains("`app:app`") && stderr.contains(&reason.replace(' ', "")),
        "{stderr}"
    );
    assert!(!dir.join("my build/dev/compile_commands.json").exists());

    app(&["check"]).success();
    app(&["run", "-j", "4"])
        .success()
        .stdout(predicate::str::diff("my build\\app 11\n").normalize());
    let commands = compile_commands(&dir.join("my build"));
    assert_eq!(commands.len(), 7);
    for command in &commands {
        let object = command["output"].as_str().unwrap();
        let args = command["arguments"].as_array().unwrap();
        assert!(Path::new(object).is_file() && object.ends_with(".obj"));
        let source = command["file"].as_str().unwrap();
        if source.ends_with("value.c") {
            assert!(!Path::new(&format!("{object}.ddi")).exists());
            assert!(!Path::new(&format!("{object}.modmap")).exists());
            continue;
        }
        let map = format!("@{object}.modmap");
        assert!(args.iter().any(|arg| arg == map.as_str()));
        let report = fs::read(format!("{object}.ddi")).unwrap();
        let report: serde_json::Value = serde_json::from_slice(&report).unwrap();
        eprintln!("{} {} {report}", std::env::consts::ARCH, args[0]);
        let provides = &report["rules"][0]["provides"][0];
        if source.ends_with("choice.ixx") {
            assert_eq!(provides["logical-name"], "choice");
            assert_eq!(
                report["rules"][0]["requires"][0]["logical-name"],
                "choice:api"
            );
        } else if source.ends_with("api.ixx") {
            assert_eq!(provides["logical-name"], "choice:api");
            assert_eq!(provides["is-interface"], true);
            assert_eq!(
                report["rules"][0]["requires"][0]["logical-name"],
                "choice:detail"
            );
        } else if source.ends_with("detail.cppm") {
            assert_eq!(provides["logical-name"], "choice:detail");
            assert_eq!(provides["is-interface"], false);
        } else if source.ends_with("café.cc") {
            assert_eq!(report["rules"][0]["requires"][0]["logical-name"], "other");
        } else if source.ends_with("main.cc") {
            assert_eq!(report["rules"][0]["requires"][0]["logical-name"], "choice");
        }
        assert_eq!(
            Path::new(&format!("{object}.ifc")).is_file(),
            !source.ends_with(".cc")
        );
    }
    app(&["-v", "build"])
        .success()
        .stderr(predicate::function(idle));
    write(dir, "src/select.h", "#define SELECT 2\n");
    app(&["run"])
        .success()
        .stdout(predicate::str::diff("my build\\app 12\n").normalize());
    app(&["check"]).success();
    write(dir, "src/select.h", "#define SELECT 3\n");
    app(&["build"])
        .failure()
        .stderr(predicate::str::contains("imports the module `missing`"));

    // Between Cabin's 24 KiB threshold and the Windows limit, keep the
    // user's response file inline. Both scan and compile need PAD639.
    write(dir, "my options.rsp", "/DPAD639\n");
    let flags = format!("@{}", dir.join("my options.rsp").display());
    let shorter = manifest(&defines[..230]);
    write(
        dir,
        "cabin.toml",
        &format!("{shorter}\n[profile]\ncxxflags = [{flags:?}]\n"),
    );
    write(dir, "src/select.h", "#define SELECT 1\n");
    app(&["run"])
        .success()
        .stdout(predicate::str::diff("my build\\app 11\n").normalize());
    // The compiler need not report the user's response file as an input.
    write(dir, "my options.rsp", "/DPAD318_EXTRA\n");
    app(&["clean"]).success();
    for command in commands {
        let object = command["output"].as_str().unwrap();
        assert!(!Path::new(&format!("{object}.ifc")).exists());
    }
    app(&["build"])
        .failure()
        .stderr(predicate::str::contains("imports the module `missing`"));
}

/// What `cabin new --modules` writes builds as it is: a program that
/// imports its module, and a library that is one.
#[test]
fn module_scaffolds_build() {
    require_cxx_build_tools();
    let compilers = module_compilers();
    if compilers.is_empty() {
        eprintln!("skipping: no compiler with named module support");
        return;
    }
    for [cc, cxx] in compilers {
        let dir = TempDir::new().unwrap();
        let cabin_in = |package: &str, args: &[&str]| {
            let mut cmd = module_cabin(cxx);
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

#[test]
fn init_and_new_write_the_same_module_package() {
    let dir = TempDir::new().unwrap();
    let created = dir.child("new");
    let existing = dir.child("init/hello");
    created.create_dir_all().unwrap();
    existing.create_dir_all().unwrap();
    for (cwd, args) in [
        (&created, &["new", "--modules", "hello"][..]),
        (&existing, &["init", "--modules"]),
    ] {
        cabin()
            .current_dir(cwd.path())
            .args(args)
            .assert()
            .success();
    }
    for file in ["cabin.toml", "src/hello.cppm", "src/main.cc"] {
        let read = |package: &Path| fs::read_to_string(package.join(file)).unwrap();
        assert_eq!(
            read(&created.path().join("hello")),
            read(existing.path()),
            "{file}"
        );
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
        module_cabin(cxx)
            .arg("build")
            .env("CC", cc)
            .env("CXX", cxx)
            .current_dir(tmp.path().join("greet"))
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "imports the module `base` of `base:base`, which `greet:app` reaches only through another target's private dependency or a library that C++ cannot use; name `base:base` in the `deps` of `greet:app`",
            ));
    }
}

/// Publish builds the archive. With the original sources gone, a
/// fresh consumer imports the library's module and one its build
/// script writes, and a second build finds nothing to do.
#[test]
fn modules_of_a_registry_package_and_a_build_script_are_imported() {
    require_c_and_cxx_build_tools();
    let compilers = module_compilers();
    if compilers.is_empty() {
        eprintln!("skipping: no compiler with named module support");
        return;
    }
    for [cc, cxx] in compilers {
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
        let registry = dir.join("registry");
        let isolated = |home: &str| {
            let mut cmd = module_cabin(cxx);
            cmd.env("CC", cc)
                .env("CXX", cxx)
                .env("CABIN_NET_OFFLINE", "true")
                .env("CABIN_CACHE_HOME", dir.join(home));
            cmd
        };
        let publish = || {
            isolated("publish-home")
                .args(["publish", "--registry-dir"])
                .arg(&registry)
                .current_dir(dir.join("greet"))
                .assert()
        };
        // An unbuildable implementation must fail archive verification.
        let implementation = "greet/src/impl.cc";
        write(
            dir,
            implementation,
            "module greet;\nint answer() { return missing(); }\n",
        );
        let failed = publish().failure();
        let stderr = String::from_utf8_lossy(&failed.get_output().stderr);
        assert!(
            crate::standard_compat::flat_contains(
                &stderr,
                "failed to verify `acme/greet 0.1.0` by building its packaged archive"
            ),
            "{stderr}"
        );
        assert!(!registry.exists());
        write(
            dir,
            implementation,
            "module greet;\nint answer() { return 40; }\n",
        );
        publish()
            .success()
            .stderr(predicate::str::contains("Verifying acme/greet 0.1.0"));
        fs::remove_dir_all(dir.join("greet")).unwrap();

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
            isolated("consumer-home")
                .args(args)
                .arg("--index-path")
                .arg(&registry)
                .arg("--cache-dir")
                .arg(dir.join("cache"))
                .current_dir(dir.join("app"))
                .assert()
                .success()
        };
        cabin_app(&["run"]).stdout(predicate::str::diff("43\n").normalize());
        // The build script's program is a run of Ninja of its own, and
        // the script runs outside of both.
        let unchanged = cabin_app(&["-v", "build"]);
        let unchanged = String::from_utf8_lossy(&unchanged.get_output().stderr);
        assert!(
            idle(&unchanged) && !unchanged.contains("Running build script"),
            "{cc}: {unchanged}"
        );
        // Check without reusing the interfaces from the run.
        cabin_app(&["check", "--build-dir", "checked"]);
        cabin_app(&["build", "--build-dir", "checked"]);
    }
}

/// The forced header must select the same import in the scan and
/// compile. GCC and `--no-pch` both leave the header out.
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
sources = ["src/answer.cppm", "src/prefixed.cppm", "src/main.cc"]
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
            "src/prefixed.cppm",
            "export module prefixed;\nexport int answer() { return 43; }\n",
        );
        write(
            dir,
            "src/main.cc",
            r#"#include <cstdio>
#ifdef PCH_FIRST
import prefixed;
#else
import answer;
#endif
int main() { std::printf("%d\n", answer()); }
"#,
        );
        let gcc = cc.starts_with("gcc");
        let run = |args: &[&str]| {
            module_cabin(cxx)
                .arg("run")
                .args(args)
                .args(["--build-dir", "build"])
                .env("CC", cc)
                .env("CXX", cxx)
                .current_dir(dir)
                .assert()
                .success()
        };
        let expected = if gcc { "42\n" } else { "43\n" };
        let output = run(&[]).stdout(predicate::str::diff(expected).normalize());
        let stderr = String::from_utf8_lossy(&output.get_output().stderr).into_owned();
        assert_eq!(
            stderr.contains("which no compile reads"),
            gcc,
            "{cc}: {stderr}"
        );
        run(&["--no-pch"]).stdout(predicate::str::diff("42\n").normalize());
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

/// GCC writes the compiled interface before it finds this error, for which it
/// has to generate code.
#[test]
fn an_interface_of_a_failed_compile_is_not_kept() {
    require_cxx_build_tools();
    for [cc, cxx] in module_compilers() {
        if cxx == "cl" {
            continue;
        }
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        write(
            dir,
            "src/answer.cppm",
            r#"export module answer;
export inline int answer() { return ANSWER; }
#if ANSWER == 2
[[gnu::error("found late")]] void late();
void fails() { late(); }
#endif
"#,
        );
        write(
            dir,
            "src/main.cc",
            r#"#include <cstdio>
import answer;
int main() { std::printf("%d\n", answer()); }
"#,
        );
        let run = |answer: u32| {
            write(
                dir,
                "cabin.toml",
                &format!(
                    r#"[package]
name = "demo"
version = "0.1.0"
cxx-standard = "c++20"

[target.demo]
type = "executable"
sources = ["src/answer.cppm", "src/main.cc"]
defines = ["ANSWER={answer}"]
"#
                ),
            );
            let mut run = module_cabin(cxx);
            run.current_dir(dir).env("CC", cc).env("CXX", cxx);
            run.args(["run"]).assert()
        };
        let one = || predicate::str::diff("1\n").normalize();
        run(1).success().stdout(one());
        let late = predicate::str::contains("found late");
        run(2).failure().stderr(late);
        run(1).success().stdout(one());
    }
}

/// Ninja sometimes drops the dependency records of the steps that its build
/// file lacks, as that of `check` lacks the compiles of a build.
#[test]
fn a_build_sees_a_changed_header_after_a_check_dropped_its_record() {
    require_cxx_build_tools();
    for [cc, cxx] in module_compilers() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        write(
            dir,
            "cabin.toml",
            r#"[package]
name = "demo"
version = "0.1.0"
cxx-standard = "c++20"

[target.demo]
type = "executable"
sources = ["src/answer.cppm", "src/main.cc"]
"#,
        );
        write(
            dir,
            "src/answer.cppm",
            "export module answer;\nexport int answer() { return 1; }\n",
        );
        write(
            dir,
            "src/main.cc",
            r#"#include "more.h"
import answer;
int main() { return answer() + MORE; }
"#,
        );
        write(dir, "src/more.h", "#define MORE 1\n");
        let cabin = |command: &str| {
            let mut cabin = module_cabin(cxx);
            cabin.current_dir(dir).env("CC", cc).env("CXX", cxx);
            cabin.arg(command).assert()
        };
        cabin("run").code(2);
        cabin("check").success();
        Command::new("ninja")
            .args(["-C", "build/dev", "-t", "recompact"])
            .current_dir(dir)
            .assert()
            .success();
        write(dir, "src/more.h", "#define MORE 2\n");
        cabin("run").code(3);
    }
}

/// Ninja builds the script's program without the rest of the graph, whose
/// module reads a header that only the script writes.
#[test]
fn a_build_script_sees_a_changed_module() {
    require_cxx_build_tools();
    for [cc, cxx] in module_compilers() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        write(
            dir,
            "gen/cabin.toml",
            r#"[package]
name = "gen"
version = "0.1.0"
cxx-standard = "c++20"

[target.gen]
type = "library"
sources = ["src/gen.cppm"]
"#,
        );
        write(
            dir,
            "app/cabin.toml",
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++20"

[build-dependencies]
gen = { path = "../gen" }

[target.app]
type = "executable"
sources = ["src/answer.cppm", "src/main.cc"]
"#,
        );
        write(
            dir,
            "app/build.cpp",
            r##"#include <cstdlib>
#include <fstream>
#include <string>
import gen;

int main() {
    const std::string out = std::getenv("CABIN_OUT_DIR");
    std::ofstream(out + "/generated.h") << "#define GENERATED " << generated() << "\n";
    std::ofstream(std::getenv("CABIN_RESULT_FILE")) << "include-dir app " << out << "\n";
}
"##,
        );
        write(
            dir,
            "app/src/answer.cppm",
            r#"module;
#include "generated.h"
export module answer;
export int answer() { return GENERATED; }
"#,
        );
        write(
            dir,
            "app/src/main.cc",
            "import answer;\nint main() { return answer(); }\n",
        );
        for value in [2, 3] {
            let module = format!(
                "export module gen;\nexport constexpr int generated() {{ return {value}; }}\n"
            );
            write(dir, "gen/src/gen.cppm", &module);
            module_cabin(cxx)
                .arg("run")
                .current_dir(dir.join("app"))
                .env("CC", cc)
                .env("CXX", cxx)
                .assert()
                .code(value);
        }
    }
}

/// Cabin asks Ninja first for the module tables that the build reaches, then,
/// if the build names only some targets, for the interfaces of those tables,
/// and last for the build itself (`cabin_build::module_tables` says why).  Not
/// every wrong order fails with every Ninja, so this checks the order itself.
#[test]
fn module_tables_and_then_interfaces_come_before_a_build() {
    require_cxx_build_tools();
    let Some([cc, cxx]) = module_compilers().pop() else {
        return;
    };
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    // `write_and_run` names at most 50 in one command, so the last library
    // imports from the command before its own.  Sorted by name, `m9` would
    // come after it.
    let mut generator = String::from(
        r#"[package]
name = "gen"
version = "0.1.0"
cxx-standard = "c++20"
"#,
    );
    let mut deps = Vec::new();
    for n in 0..=50 {
        let (import, declared) = match n {
            50 => ("import m0;\nimport m9;\n", &deps[..]),
            _ => ("", &[][..]),
        };
        write!(
            generator,
            r#"
[target.m{n}]
type = "library"
sources = ["src/m{n}.cppm"]
deps = {declared:?}
"#
        )
        .unwrap();
        write(
            dir,
            &format!("gen/src/m{n}.cppm"),
            &format!("export module m{n};\n{import}export int f{n}() {{ return {n}; }}\n"),
        );
        deps.push(format!("m{n}"));
    }
    write(dir, "gen/cabin.toml", &generator);
    write(
        dir,
        "app/cabin.toml",
        r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++20"

[build-dependencies]
gen = { path = "../gen", targets = ["m50"] }

[target.app]
type = "executable"
sources = ["src/main.cc"]
"#,
    );
    write(
        dir,
        "app/build.cpp",
        r#"#include <cstdlib>
#include <fstream>
import m50;

int main() {
    std::ofstream(std::getenv("CABIN_RESULT_FILE")) << "define app ANSWER=" << f50() << "\n";
}
"#,
    );
    write(dir, "app/src/main.cc", "int main() { return ANSWER; }\n");
    let output = module_cabin(cxx)
        .args(["-v", "run"])
        .current_dir(dir.join("app"))
        .env("CC", cc)
        .env("CXX", cxx)
        .assert()
        .code(50);

    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    // Adjacent runs that name the same kinds of targets are one step.
    let mut steps = Vec::<(String, Vec<usize>, BTreeSet<&str>)>::new();
    for run in stderr
        .lines()
        .filter(|line| line.starts_with("cabin: invoking "))
    {
        // Each target that a run names lies there; the build itself names none.
        let targets = run.split("build-machine").skip(1);
        let targets = targets.map(|target| target.split(' ').next().unwrap());
        let targets = targets.collect::<Vec<_>>();
        let kind = |target: &&str| match Path::new(target).extension() {
            Some(extension) if extension == "dd" => "tables",
            Some(extension) if extension == "o" || extension == "obj" => "interfaces",
            _ => "script",
        };
        let kinds = targets.iter().map(kind).collect::<BTreeSet<_>>();
        let kinds = Vec::from_iter(kinds).join(" and ");
        match steps.last_mut() {
            Some((last, runs, all)) if *last == kinds => {
                runs.push(targets.len());
                all.extend(targets);
            }
            _ => steps.push((kinds, vec![targets.len()], BTreeSet::from_iter(targets))),
        }
    }
    let steps = steps
        .iter()
        .map(|(kinds, runs, targets)| (kinds.as_str(), &runs[..], targets.len()))
        .collect::<Vec<_>>();
    // The script's program has a table of its own.
    let tables = ("tables", &[50, 2][..], 52);
    assert_eq!(
        steps,
        [
            tables,
            ("interfaces", &[50, 1], 51),
            ("script", &[1], 1),
            tables,
            ("", &[0], 0)
        ],
        "{stderr}"
    );
}
