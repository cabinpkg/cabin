//! Real C++ header units, including a program without named modules.

use cabin_core::{CompilerKind, parse_cxx_version_output};

use super::build_gc::write;
use super::cxx_modules::compile_commands;
use super::*;

fn required() -> bool {
    std::env::var("REQUIRE_CLANG_HEADER_UNITS").as_deref() == Ok("true")
}

fn banner(driver: &Path) -> String {
    let version = Command::new(driver).arg("--version").output().unwrap();
    String::from_utf8(version.stdout).unwrap()
}

fn compilers() -> Vec<PathBuf> {
    let mut drivers = Vec::new();
    for name in ["clang++", "clang++-18", "clang-scan-deps"] {
        let Ok(mut path) = which::which(name) else {
            continue;
        };
        if name == "clang-scan-deps" {
            path.set_file_name("clang++");
        }
        if path.is_file() && !drivers.contains(&path) {
            drivers.push(path);
        }
    }
    #[cfg(target_os = "macos")]
    if let Ok(found) = Command::new("xcrun").args(["--find", "clang++"]).output()
        && found.status.success()
    {
        let apple = PathBuf::from(String::from_utf8(found.stdout).unwrap().trim());
        if !drivers.iter().any(|d| banner(d) == banner(&apple)) {
            drivers.push(apple);
        }
    }
    drivers.retain(|driver| {
        let compiler = parse_cxx_version_output(&banner(driver));
        let major = compiler.version.map_or(0, |version| version.major);
        matches!(compiler.kind, CompilerKind::Clang if major >= 18)
            || matches!(compiler.kind, CompilerKind::AppleClang if major >= 21)
    });
    if required() {
        let found = |kind| {
            drivers
                .iter()
                .any(|driver| parse_cxx_version_output(&banner(driver)).kind == kind)
        };
        assert!(
            found(CompilerKind::Clang),
            "this job requires LLVM Clang 18+"
        );
        #[cfg(target_os = "macos")]
        assert!(
            found(CompilerKind::AppleClang),
            "this job requires Apple Clang 21+"
        );
    } else if drivers.is_empty() {
        eprintln!("skipping header units without LLVM Clang 18+ or Apple Clang 21+");
    }
    drivers
}

fn run(dir: &Path, driver: &Path, args: &[&str]) -> assert_cmd::assert::Assert {
    let mut cabin = cabin();
    // Started through Homebrew's `opt` link, clang-tidy 20 misses the
    // configuration file that names the SDK, and without an SDK it sets a
    // module option that the compiler left off.
    #[cfg(target_os = "macos")]
    if args[0] == "tidy" {
        let sdk = Command::new("xcrun").arg("--show-sdk-path").output();
        let sdk = String::from_utf8(sdk.unwrap().stdout).unwrap();
        cabin.env("SDKROOT", sdk.trim());
    }
    cabin
        .current_dir(dir)
        .env("CXX", driver)
        .env(
            "CXXFLAGS",
            "-Werror -Wno-experimental-header-units -Wno-pragma-system-header-outside-header",
        )
        .args(args)
        .args(["--build-dir", "build"])
        .assert()
}

const MANIFEST: &str = r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++20"

[target.app]
type = "executable"
sources = ["one/main.cc", "two/value.cc", "one/text.cc", "plain.c"]
include-dirs = ["first", "second"]
defines = ["OFFSET=6"]

[target.'cfg(family = "windows")'.sources]
app = ["win.cc"]

[target.app.header-units]
"win.cc" = ["windows_only.h"]
"one/main.cc" = ["one/local.hpp", "first/angle.hpp"]
"two/value.cc" = ["two/local.hpp", "first/angle.hpp"]
"first/angle.hpp" = ["first/nested.hpp"]
"#;

fn project(dir: &Path) {
    write(dir, "cabin.toml", MANIFEST);
    write(dir, "one/base.h", "#define BASE 7\n");
    write(
        dir,
        "one/local.hpp",
        r#"#include "base.h"
#ifdef CUSTOM
#define VALUE 3
#else
#define VALUE (BASE + OFFSET)
#endif
"#,
    );
    write(dir, "two/local.hpp", "#define VALUE 19\n");
    write(dir, "two/base.h", "#error searched beside the alias\n");
    std::os::unix::fs::symlink("../one/local.hpp", dir.join("two/alias.hpp")).unwrap();
    write(
        dir,
        "first/nested.hpp",
        "inline int nested() { return 11; }\n",
    );
    write(
        dir,
        "first/angle.hpp",
        r#"import "nested.hpp";
inline int angle() { return nested() + 1; }
"#,
    );
    write(dir, "second/angle.hpp", "#error wrong search order\n");
    write(
        dir,
        "one/main.cc",
        r#"#define CUSTOM
import "local.hpp";
import "../two/alias.hpp";
import <angle.hpp>;
extern "C" int printf(const char*, ...);
extern "C" int plain();
int two();
int text();
int main() { printf("%d\n", VALUE + angle() + two() + text() + plain()); }
"#,
    );
    write(
        dir,
        "two/value.cc",
        r#"import "local.hpp";
import <angle.hpp>;
#ifndef PREFIX
#define PREFIX 0
#endif
int two() { return VALUE + angle() - 18 + PREFIX; }
"#,
    );
    write(
        dir,
        "one/text.cc",
        r#"#define CUSTOM
#include "local.hpp"
#ifndef PREFIX
#define PREFIX 0
#endif
int text() { return VALUE + PREFIX; }
"#,
    );
    write(dir, "plain.c", "int plain(void) { return 1; }\n");
}

#[test]
fn quote_and_angle_imports_share_only_the_same_header_and_configuration() {
    require_c_and_cxx_build_tools();
    for driver in compilers() {
        let tmp = TempDir::new().unwrap();
        let dir = &tmp.path().join("header units");
        project(dir);
        let cabin_in = |args: &[&str]| run(dir, &driver, args).success();
        let program = |expected: &str| {
            cabin_in(&["run", "-j", "4"]).stdout(predicate::str::ends_with(expected.to_owned()));
        };
        program("\n42\n");
        cabin_in(&["-v", "build"]).stdout(predicate::str::contains("ninja: no work to do."));

        let db = compile_commands(&dir.join("build"));
        let modules = |source: &str| {
            let entry = db
                .iter()
                .find(|entry| entry["file"].as_str().unwrap().ends_with(source))
                .unwrap();
            entry["arguments"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|arg| arg.as_str()?.strip_prefix("-fmodule-file="))
                .map(PathBuf::from)
                .collect::<Vec<_>>()
        };
        let one = modules("main.cc");
        let two = modules("value.cc");
        assert_eq!((one.len(), two.len()), (2, 2));
        assert_ne!(one[0], two[0]);
        assert_eq!(one[1], two[1]);
        assert!(one.iter().chain(&two).all(|path| path.is_file()));
        assert!(modules("text.cc").is_empty() && modules("plain.c").is_empty());

        let compiler = parse_cxx_version_output(&banner(&driver));
        if compiler.kind == CompilerKind::Clang
            && let Ok(tidy) = which::which("clang-tidy")
            && command_exists("run-clang-tidy")
            && banner(&tidy).contains(&compiler.version.unwrap().raw)
        {
            write(dir, ".clang-tidy", "Checks: '-*,clang-analyzer-core.*'\n");
            cabin_in(&["tidy", "-j", "2"]);
            eprintln!("checked header imports with {tidy:?}");
        }

        write(dir, "one/base.h", "#define BASE 8\n");
        program("\n43\n");
        write(
            dir,
            "first/nested.hpp",
            "inline int nested() { return 13; }\n",
        );
        program("\n47\n");
        build_gc::pass_active_days(dir, 3);
        write(dir, "cabin.toml", &MANIFEST.replace("OFFSET=6", "OFFSET=7"));
        program("\n48\n");
        cabin_in(&["clean", "--gc", "--max-age", "2"]);
        assert!(one.iter().all(|path| !path.exists()));
        cabin_in(&["-v", "build"]).stdout(predicate::str::contains("ninja: no work to do."));
        cabin_in(&["check", "-j", "4"]);
        program("\n48\n");
        cabin_in(&["clean"]);
        cabin_in(&["check"]);
        program("\n48\n");
        eprintln!("header unit compiler {driver:?} {}", banner(&driver));
    }
}

#[test]
fn system_header_search_uses_the_compiler_and_tracks_its_result() {
    require_cxx_build_tools();
    for driver in compilers() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let manifest = r#"[package]
name = "search"
version = "0.1.0"
cxx-standard = "c++20"

[target.search]
type = "executable"
sources = ["main.cc"]
include-dirs = ["a", "b"]

[target.search.header-units]
"main.cc" = ["@system/vector", "@system/offset.h"]
"#;
        write(dir, "cabin.toml", manifest);
        write(dir, "a/base.h", "#define OFFSET 42\n");
        write(dir, "b/offset.h", "#define OFFSET 51\n");
        write(
            dir,
            "main.cc",
            r#"import <vector>;
import <offset.h>;
extern "C" int printf(const char*, ...);
int main() { printf("%d\n", std::vector<int>{OFFSET}.front()); }
"#,
        );
        let program = |expected: &str| {
            run(dir, &driver, &["run", "-j", "4"])
                .success()
                .stdout(predicate::str::ends_with(expected.to_owned()));
        };
        program("\n51\n");
        // A depfile cannot name a shadowing file which did not exist.
        write(dir, "a/offset.h", "#include \"base.h\"\n");
        program("\n42\n");
        run(dir, &driver, &["-v", "build"])
            .success()
            .stdout(predicate::str::contains("ninja: no work to do."));
        write(dir, "a/base.h", "#define OFFSET 49\n");
        program("\n49\n");
        write(
            dir,
            "cabin.toml",
            &manifest.replace(r#""a", "b""#, r#""b", "a""#),
        );
        program("\n51\n");
        run(dir, &driver, &["clean"]).success();
        run(dir, &driver, &["check"]).success();
        program("\n51\n");
        eprintln!("system header compiler {driver:?} {}", banner(&driver));
    }
}

#[test]
fn header_import_does_not_change_the_prefix_of_other_sources() {
    require_c_and_cxx_build_tools();
    for driver in compilers() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        project(dir);
        write(
            dir,
            "cabin.toml",
            &MANIFEST.replace(
                "[target.app]",
                r#"[target.app]
cxx-pch = "prefix.h"
pch-exclude = ["one/main.cc", "two/value.cc", "win.cc"]"#,
            ),
        );
        write(dir, "prefix.h", "#define PREFIX 1\n");
        run(dir, &driver, &["run"])
            .success()
            .stdout(predicate::str::ends_with("\n43\n"));
        run(dir, &driver, &["check"]).success();
        run(dir, &driver, &["run", "--no-pch"])
            .success()
            .stdout(predicate::str::ends_with("\n42\n"));
    }
}

#[test]
fn clang_checks_the_selected_file_and_cabin_checks_the_import_edges() {
    require_c_and_cxx_build_tools();
    let Some(driver) = compilers().into_iter().next() else {
        return;
    };
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    project(dir);
    let fail = |manifest: &str| {
        write(dir, "cabin.toml", manifest);
        build_scripts::printed(&run(dir, &driver, &["build", "-j", "4"]).failure())
    };
    let missing = fail(&MANIFEST.replace("first/nested.hpp", "first/missing.hpp"));
    assert!(missing.contains("missing.hpp"), "{missing}");
    let shadowed = fail(&MANIFEST.replace(r#""first", "second""#, r#""second", "first""#));
    assert!(
        shadowed.contains("angle.hpp") && shadowed.contains("header unit"),
        "{shadowed}"
    );
    write(dir, "first/nested.hpp", "import \"angle.hpp\";\n");
    let cycle = fail(&format!(
        "{MANIFEST}\"first/nested.hpp\" = [\"first/angle.hpp\"]\n"
    ));
    assert!(
        cycle.contains("dependency cycle")
            && cycle.contains("first/angle.hpp -> first/nested.hpp -> first/angle.hpp"),
        "{cycle}"
    );
    let ambiguous = fail(&MANIFEST.replace("first/nested.hpp", "first/a=b.hpp"));
    assert!(
        ambiguous.contains("a=b.hpp") && ambiguous.contains("module name"),
        "{ambiguous}"
    );
    let standard = fail(&MANIFEST.replace("c++20", "c++17"));
    assert!(
        standard.contains("c++20") && standard.contains("header units"),
        "{standard}"
    );
}

#[test]
fn check_skips_private_header_units_in_dependencies() {
    require_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    write(
        dir,
        "dep/cabin.toml",
        r#"[package]
name = "dep"
version = "0.1.0"

[target.dep]
type = "library"
sources = ["detail.cc"]
cxx-standard = "c++20"
interface-cxx-standard = "c++17"

[target.dep.header-units]
"detail.cc" = ["only.h"]
"#,
    );
    write(dir, "dep/detail.cc", "import \"only.h\";\n");
    write(dir, "dep/only.h", "#error private implementation\n");
    write(dir, "include/client.h", "struct Client {};\n");
    write(dir, "main.cc", "int main() {}\n");
    write(
        dir,
        "cabin.toml",
        r#"[package]
name = "client"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
dep = { path = "dep" }

[target.client]
type = "header-only"
include-dirs = ["include"]
interface-cxx-standard = "c++17"
deps = ["dep:dep"]

[target.app]
type = "executable"
sources = ["main.cc"]
deps = ["dep:dep"]
"#,
    );
    // The header-only selection has no default compile. Ninja would
    // run a leftover PCM edge as a root even without an importer.
    for selector in [["--lib", "client"], ["--bin", "app"]] {
        cabin()
            .current_dir(dir)
            .arg("check")
            .args(selector)
            .args(["--build-dir", "build"])
            .assert()
            .success();
    }
    let commands = compile_commands(&dir.join("build"));
    assert_eq!(commands.len(), 1);
    assert!(commands[0]["file"].as_str().unwrap().ends_with("main.cc"));
}

#[test]
fn generated_unit_precedes_named_module_scan() {
    require_c_and_cxx_build_tools();
    let compiler = compilers().into_iter().find(|driver| {
        let scanner = if driver.ends_with("clang++-18") {
            "clang-scan-deps-18"
        } else {
            "clang-scan-deps"
        };
        driver.with_file_name(scanner).is_file()
            && parse_cxx_version_output(&banner(driver)).kind == CompilerKind::Clang
    });
    let Some(driver) = compiler else {
        assert!(
            !required(),
            "this job requires LLVM Clang 18+ with clang-scan-deps"
        );
        eprintln!(
            "skipping generated header unit in a named module without LLVM Clang and its scanner"
        );
        return;
    };
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    write(
        dir,
        "lib/cabin.toml",
        r#"[package]
name = "answer"
version = "0.1.0"
cxx-standard = "c++20"

[target.answer]
type = "library"
sources = ["answer.cppm", "detail.cc"]

[target.answer.header-units]
"detail.cc" = ["only.h"]
"#,
    );
    write(dir, "lib/detail.cc", "import \"only.h\";\n");
    write(dir, "lib/only.h", "struct Private {};\n");
    // The interface reads as text a header its importer imports.
    write(
        dir,
        "lib/answer.cppm",
        r#"module;
#include <cstddef>
export module answer;
export constexpr std::size_t answer() { return 0; }
"#,
    );
    write(
        dir,
        "cabin.toml",
        r#"[package]
name = "client"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++20"

[dependencies]
answer = { path = "lib" }

[target.app]
type = "executable"
sources = ["main.cc"]
deps = ["answer:answer"]

[target.app.header-units]
"main.cc" = ["@out/generated.h", "@system/cstddef"]
"#,
    );
    write(
        dir,
        "main.cc",
        r#"import answer;
import <cstddef>;
import <generated.h>;
extern "C" int puts(const char *);
int main() { std::size_t skip = answer(); puts(&VALUE[skip]); }
"#,
    );
    for value in ["first", "second"] {
        write(
            dir,
            "build.c",
            &build_scripts::header_script(&format!("\"{value}\""), ""),
        );
        run(dir, &driver, &["run", "-j", "4"])
            .success()
            .stdout(predicate::str::ends_with(format!("\n{value}\n")));
    }
    run(dir, &driver, &["clean"]).success();
    // A check still needs the interface, but skips the dependency's implementation.
    write(dir, "lib/only.h", "#error should not be checked\n");
    run(dir, &driver, &["check", "-j", "4"]).success();
    let output = build_scripts::printed(&run(dir, &driver, &["build"]).failure());
    assert!(output.contains("should not be checked"), "{output}");
    eprintln!(
        "generated header unit and named importer {driver:?} {}",
        banner(&driver)
    );
}
