//! Real C++ header units, including a program without named modules.

use cabin_core::{CompilerKind, parse_cxx_version_output};

use super::clang_cl_modules::clang_tidy;
use super::cxx_modules::{compile_commands, module_cabin, msvc_modules};
use super::standard_compat::flat_contains;
use super::*;

fn required(variable: &str) -> bool {
    std::env::var(variable).as_deref() == Ok("true")
}

/// The MSVC that Cabin finds by itself.
const MSVC: &str = "cl";

fn is_msvc(driver: &Path) -> bool {
    driver == Path::new(MSVC)
}

fn banner(driver: &Path) -> String {
    if is_msvc(driver) {
        return "MSVC".to_owned();
    }
    let version = Command::new(driver).arg("--version").output().unwrap();
    String::from_utf8(version.stdout).unwrap()
}

fn is_gcc(driver: &Path) -> bool {
    parse_cxx_version_output(&banner(driver)).kind == CompilerKind::Gcc
}

fn is_clang(driver: &Path) -> bool {
    parse_cxx_version_output(&banner(driver)).kind == CompilerKind::Clang
}

/// Its banner is that of `clang++`.
fn is_clang_cl(driver: &Path) -> bool {
    driver.file_stem().is_some_and(|name| name == "clang-cl")
}

/// The Microsoft STL of the Windows runners needs a newer `clang-cl` than
/// header units do.
fn reads_the_cxx_library(driver: &Path) -> bool {
    let version = parse_cxx_version_output(&banner(driver)).version;
    let reads = !is_clang_cl(driver) || version.is_some_and(|version| version.major >= 22);
    if !reads {
        eprintln!(
            "skipping units of the C++ library, which refuses {}",
            driver.display()
        );
    }
    reads
}

fn same_file(one: &Path, other: &Path) -> bool {
    one.canonicalize().unwrap() == other.canonicalize().unwrap()
}

fn compilers() -> Vec<PathBuf> {
    let mut drivers = Vec::new();
    let clang: &[&str] = if cfg!(windows) {
        &["clang-cl"]
    } else {
        &["clang++", "clang++-18", "clang-scan-deps"]
    };
    for &name in clang {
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
    // Apple calls its Clang `g++` too.
    for name in ["g++", "g++-15", "g++-16"] {
        if let Ok(path) = which::which(name)
            && is_gcc(&path)
            && !drivers.iter().any(|driver| same_file(driver, &path))
        {
            drivers.push(path);
        }
    }
    drivers.retain(|driver| {
        let compiler = parse_cxx_version_output(&banner(driver));
        let major = compiler.version.map_or(0, |version| version.major);
        let oldest = if is_clang_cl(driver) { 20 } else { 18 };
        matches!(compiler.kind, CompilerKind::Clang if major >= oldest)
            || matches!(compiler.kind, CompilerKind::AppleClang if major >= 21)
            || matches!(compiler.kind, CompilerKind::Gcc if major >= 15)
    });
    let found = |kind| {
        drivers
            .iter()
            .any(|driver| parse_cxx_version_output(&banner(driver)).kind == kind)
    };
    if required("REQUIRE_GCC_HEADER_UNITS") {
        assert!(found(CompilerKind::Gcc), "this job requires GCC 15+");
    }
    if required("REQUIRE_CLANG_CL_MODULES") {
        assert!(
            drivers.iter().any(|driver| is_clang_cl(driver)),
            "this job requires clang-cl 20+"
        );
    }
    if required("REQUIRE_CLANG_HEADER_UNITS") {
        assert!(
            found(CompilerKind::Clang),
            "this job requires LLVM Clang 18+"
        );
        #[cfg(target_os = "macos")]
        assert!(
            found(CompilerKind::AppleClang),
            "this job requires Apple Clang 21+"
        );
    }
    if cfg!(windows) && msvc_modules(44) {
        drivers.push(MSVC.into());
    }
    if drivers.is_empty() {
        eprintln!(
            "skipping header units without GCC 15+, LLVM Clang 18+, Apple Clang 21+, clang-cl 20+ or MSVC 19.44+"
        );
    }
    drivers
}

/// GCC on Windows does not build for the default target there.
const MINGW: &str = "x86_64-w64-mingw32";

/// The directory `run` builds in, which holds that of the profile.
fn build_dir(dir: &Path, driver: &Path) -> PathBuf {
    let build = dir.join("build");
    if cfg!(windows) && is_gcc(driver) {
        build.join(".targets").join(MINGW)
    } else {
        build
    }
}

fn run(dir: &Path, driver: &Path, args: &[&str]) -> assert_cmd::assert::Assert {
    let mut cabin = if is_msvc(driver) {
        let mut cabin = module_cabin(MSVC);
        cabin.env("CXXFLAGS", "/W4 /WX");
        cabin
    } else if is_clang_cl(driver) {
        let mut cabin = module_cabin("clang-cl");
        cabin.env("CC", driver).env("CXX", driver).env(
            "CXXFLAGS",
            "/WX -Wno-experimental-header-units -Wno-pragma-system-header-outside-header",
        );
        if args[0] == "tidy" {
            cabin.env("CABIN_TIDY", workspace_test_bin("cabin-tidy-fake-tidy"));
        }
        cabin
    } else {
        let mut cabin = cabin();
        cabin.env("CXX", driver).env(
            "CXXFLAGS",
            "-Werror -Wno-experimental-header-units -Wno-pragma-system-header-outside-header",
        );
        cabin
    };
    // Started through Homebrew's `opt` link, clang-tidy 20 misses the
    // configuration file that names the SDK, and without an SDK it sets a
    // module option that the compiler left off.
    #[cfg(target_os = "macos")]
    if args[0] == "tidy" {
        let sdk = Command::new("xcrun").arg("--show-sdk-path").output();
        let sdk = String::from_utf8(sdk.unwrap().stdout).unwrap();
        cabin.env("SDKROOT", sdk.trim());
    }
    // One build cannot mix it with the MSVC that Cabin takes for scripts.
    let mingw = cfg!(windows) && is_gcc(driver);
    if mingw {
        cabin
            .env("HOST_CXX", driver)
            .env("HOST_CC", driver.with_file_name("gcc.exe"))
            .env("HOST_AR", driver.with_file_name("ar.exe"));
    }
    cabin
        .current_dir(dir)
        .args(args)
        .args(["--build-dir", "build"])
        .args(if mingw && !args.contains(&"clean") {
            &["--target", MINGW][..]
        } else {
            &[]
        })
        .assert()
}

/// Run the program, which prints `line` alone.
fn prints(dir: &Path, driver: &Path, args: &[&str], line: &str) {
    let run = run(dir, driver, args).success();
    let output = String::from_utf8_lossy(&run.get_output().stdout).replace("\r\n", "\n");
    assert_eq!(output, format!("{line}\n"));
}

const MANIFEST: &str = r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++20"

[target.app]
type = "executable"
sources = ["one/main.cc", "./two/value.cc", "one/text.cc", "plain.c"]
include-dirs = ["first", "second"]
defines = ["OFFSET=6"]

[target.'cfg(os = "freebsd")'.sources]
app = ["other.cc"]

[target.app.header-units]
"other.cc" = ["other_only.h"]
"one/main.cc" = ["one/local.hpp", "first/angle.hpp"]
"./two/value.cc" = ["two/local.hpp", "first/angle.hpp"]
"first/angle.hpp" = ["first/nested.hpp"]
"#;

fn project(dir: &Path, driver: &Path) {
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
    #[cfg(unix)]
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
    let main = r#"#include <stdio.h>
#define CUSTOM
import "local.hpp";
import "../two/alias.hpp";
import <angle.hpp>;
extern "C" int plain();
int two();
int text();
int main() { printf("%d\n", VALUE + angle() + two() + text() + plain()); }
"#;
    // Clang alone finds a unit by the file of its header, not by the path.
    let alias = "import \"../two/alias.hpp\";\n";
    assert!(main.contains(alias));
    let main = if cfg!(windows) || is_gcc(driver) {
        main.replace(alias, "")
    } else {
        main.to_owned()
    };
    write(dir, "one/main.cc", &main);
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
        let (gcc, msvc) = (is_gcc(&driver), is_msvc(&driver));
        let dir = &tmp
            .path()
            .join(if gcc { "header-units" } else { "header units" });
        project(dir, &driver);
        let cabin_in = |args: &[&str]| run(dir, &driver, args).success();
        let program = |expected: &str| prints(dir, &driver, &["run", "-j", "4"], expected);
        program("42");
        cabin_in(&["-v", "build"]).stderr(predicate::function(idle));

        let db = compile_commands(&build_dir(dir, &driver));
        let modules = |source: &str| {
            let entry = db
                .iter()
                .find(|entry| entry["file"].as_str().unwrap().ends_with(source))
                .unwrap();
            let words = entry["arguments"].as_array().unwrap().iter();
            let words = words.map(|word| word.as_str().unwrap());
            let mut units = Vec::new();
            for word in words {
                if let Some(unit) = word.strip_prefix("-fmodule-file=") {
                    units.push(PathBuf::from(unit));
                } else if let Some(map) = word.strip_prefix("-fmodule-mapper=") {
                    let map = fs::read_to_string(map).unwrap();
                    units.extend(map.lines().map(|row| row.split_once(' ').unwrap().1.into()));
                } else if msvc && let Some(map) = word.strip_prefix('@') {
                    let map = fs::read_to_string(map).unwrap();
                    let row =
                        |row: &str| row.trim_end_matches('"').split_once('=').unwrap().1.into();
                    units.extend(map.lines().map(row));
                }
            }
            // A header can have a row for more than one spelling.
            units.dedup();
            units
        };
        let one = modules("main.cc");
        let two = modules("value.cc");
        // A map also has the unit that `angle.hpp` imports.
        let count = if gcc || msvc { 3 } else { 2 };
        assert_eq!((one.len(), two.len()), (count, count));
        let unit = |units: &[PathBuf], header: &str| {
            let named = |unit: &&PathBuf| unit.to_str().unwrap().contains(header);
            units.iter().find(named).unwrap().clone()
        };
        assert_ne!(unit(&one, "local.hpp"), unit(&two, "local.hpp"));
        assert_eq!(unit(&one, "angle.hpp"), unit(&two, "angle.hpp"));
        assert!(one.iter().chain(&two).all(|path| path.is_file()));
        assert!(modules("text.cc").is_empty() && modules("plain.c").is_empty());

        let compiler = parse_cxx_version_output(&banner(&driver));
        if is_clang_cl(&driver) {
            let tidy = || {
                cabin_in(&["tidy"]);
            };
            if driver.with_file_name("clang-tidy.exe").is_file()
                || required("REQUIRE_CLANG_CL_MODULES")
            {
                clang_tidy(&driver, dir, tidy, &["one/main.cc", "two/value.cc"]);
                eprintln!("checked header imports with clang-tidy.exe");
            } else {
                eprintln!("skipping clang-tidy.exe, which is not beside {driver:?}");
            }
        } else if compiler.kind == CompilerKind::Clang
            && let Ok(tidy) = which::which("clang-tidy")
            && command_exists("run-clang-tidy")
            && banner(&tidy).contains(&compiler.version.unwrap().raw)
        {
            write(dir, ".clang-tidy", "Checks: '-*,clang-analyzer-core.*'\n");
            cabin_in(&["tidy", "-j", "2"]);
            eprintln!("checked header imports with {tidy:?}");
        }

        write(dir, "one/base.h", "#define BASE 8\n");
        program("43");
        write(
            dir,
            "first/nested.hpp",
            "inline int nested() { return 13; }\n",
        );
        program("47");
        build_gc::pass_active_days(dir, 3);
        write(dir, "cabin.toml", &MANIFEST.replace("OFFSET=6", "OFFSET=7"));
        program("48");
        cabin_in(&["clean", "--gc", "--max-age", "2"]);
        assert!(one.iter().all(|path| !path.exists()));
        cabin_in(&["-v", "build"]).stderr(predicate::function(idle));
        cabin_in(&["check", "-j", "4"]);
        program("48");
        cabin_in(&["clean"]);
        cabin_in(&["check"]);
        program("48");
        eprintln!("header unit compiler {driver:?} {}", banner(&driver));
    }
}

#[test]
fn system_header_search_uses_the_compiler_and_tracks_its_result() {
    require_cxx_build_tools();
    // `=` in a source does not affect the paths of the units it reads.
    // Ninja can split a path at `'`, so there `clang-cl` prints includes
    // where a depfile is not needed.
    let compilers = compilers().into_iter().flat_map(|driver| {
        let quoted = is_clang_cl(&driver).then(|| (driver.clone(), "it's"));
        [(driver, "search")].into_iter().chain(quoted)
    });
    for (driver, name) in compilers {
        let tmp = TempDir::new().unwrap();
        let dir = &tmp.path().join(name);
        let manifest = r#"[package]
name = "search"
version = "0.1.0"
cxx-standard = "c++20"

[profile]
cxxflags = ['-isystemROOT/c', '-fstack-usage', '-w']

[target.search]
type = "executable"
sources = ["main=1.cc"]
include-dirs = ["a", "b"]

[target.search.header-units]
"main=1.cc" = ["@system/vector", "@system/offset.h", "@system/raw.h"]
"#
        .replace("ROOT", tmp.path().to_str().unwrap());
        let library = reads_the_cxx_library(&driver);
        let manifest = if library {
            manifest
        } else {
            manifest.replace("@system/vector", "@system/stddef.h")
        };
        let manifest = if is_msvc(&driver) || is_clang_cl(&driver) {
            let gnu = "'-isystem";
            assert!(manifest.contains(gnu));
            manifest
                .replace(gnu, "'/external:W0', '/external:I")
                .replace(", '-fstack-usage', '-w'", "")
        } else {
            manifest
        };
        write(dir, "cabin.toml", &manifest);
        // The importer's warning options do not apply to a system header.
        write(
            tmp.path(),
            "c/raw.h",
            "#define RAW 100\ninline void raw() { int unused; }\n",
        );
        write(tmp.path(), "c/offset.h", "#error wrong search order\n");
        write(dir, "a/base.h", "#define OFFSET 42\n");
        // An importer can read a macro's text from the header, but a
        // function only from the compiled unit.
        let offset = "#define OFFSET offset()\ninline int offset() { return 50; }\n";
        write(dir, "b/offset.h", offset);
        let main = r#"#include <stdio.h>
import <vector>;
import <offset.h>;
import <raw.h>;
int main() { printf("%d\n", std::vector<int>{OFFSET + RAW}.front()); }
"#;
        let main = if library {
            main.to_owned()
        } else {
            main.replace("<vector>", "<stddef.h>")
                .replace("std::vector<int>{OFFSET + RAW}.front()", "OFFSET + RAW")
        };
        write(dir, "main=1.cc", &main);
        let program = |expected: &str| prints(dir, &driver, &["run", "-j", "4"], expected);
        program("150");
        write(dir, "b/offset.h", &offset.replace("50", "51"));
        program("151");
        // A depfile cannot name a shadowing file which did not exist.
        write(dir, "a/offset.h", "#include \"base.h\"\n");
        program("142");
        // In `it's`, a unit that reads a header of the SDK reruns every time.
        if name == "search" {
            run(dir, &driver, &["-v", "build"])
                .success()
                .stderr(predicate::function(idle));
        }
        write(dir, "a/base.h", "#define OFFSET 49\n");
        program("149");
        write(
            dir,
            "cabin.toml",
            &manifest.replace(r#""a", "b""#, r#""b", "a""#),
        );
        program("151");
        run(dir, &driver, &["clean"]).success();
        run(dir, &driver, &["check"]).success();
        program("151");
        // Asking GCC where it searches leaves nothing behind.
        assert!(!dir.join("a--.su").exists());
        eprintln!("system header compiler {driver:?} {}", banner(&driver));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn gcc_finds_system_headers_without_the_directory_of_tmpdir() {
    require_cxx_build_tools();
    // Only without it do the directories of this test show that the default
    // one can be used.
    if std::env::var_os("TMPDIR").is_some() {
        eprintln!("skipping: TMPDIR is set");
        return;
    }
    for driver in compilers().into_iter().filter(|driver| is_gcc(driver)) {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let manifest = r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++20"

[target.app]
type = "executable"
sources = ["main.cc"]

[target.app.header-units]
"main.cc" = ["@system/cstdio"]
"#;
        write(dir, "cabin.toml", manifest);
        let main = "import <cstdio>;\nint main() { std::puts(\"found\"); }\n";
        write(dir, "main.cc", main);
        cabin()
            .current_dir(dir)
            .args(["run", "--build-dir", "build"])
            .env("CXX", &driver)
            .env("TMPDIR", dir.join("missing"))
            .assert()
            .success()
            .stdout("found\n");
    }
}

#[test]
fn header_import_does_not_change_the_prefix_of_other_sources() {
    require_c_and_cxx_build_tools();
    for driver in compilers() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        project(dir, &driver);
        write(
            dir,
            "cabin.toml",
            &MANIFEST.replace(
                "[target.app]",
                r#"[target.app]
cxx-pch = "prefix.h"
pch-exclude = ["one/main.cc", "./two/value.cc", "other.cc"]"#,
            ),
        );
        write(dir, "prefix.h", "#define PREFIX 1\n");
        prints(dir, &driver, &["run"], "43");
        run(dir, &driver, &["check"]).success();
        prints(dir, &driver, &["run", "--no-pch"], "42");
    }
}

#[test]
fn the_compiler_checks_the_selected_file_and_cabin_the_import_edges() {
    require_c_and_cxx_build_tools();
    for driver in compilers() {
        let gcc = is_gcc(&driver);
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        project(dir, &driver);
        let fail = |manifest: &str| {
            write(dir, "cabin.toml", manifest);
            build_scripts::printed(&run(dir, &driver, &["build", "-j", "4"]).failure()).1
        };
        let missing = fail(&MANIFEST.replace("first/nested.hpp", "first/missing.hpp"));
        assert!(missing.contains("missing.hpp"), "{missing}");
        let shadowed = fail(&MANIFEST.replace(r#""first", "second""#, r#""second", "first""#));
        let reason = if gcc {
            "compiled module"
        } else {
            "header unit"
        };
        assert!(
            shadowed.contains("angle.hpp") && shadowed.contains(reason),
            "{shadowed}"
        );
        write(dir, "first/nested.hpp", "import \"angle.hpp\";\n");
        let cycle = fail(&format!(
            "{MANIFEST}\"first/nested.hpp\" = [\"first/angle.hpp\"]\n"
        ));
        assert!(
            flat_contains(&cycle, "dependency cycle")
                && flat_contains(
                    &cycle,
                    "first/angle.hpp -> first/nested.hpp -> first/angle.hpp"
                ),
            "{cycle}"
        );
        let (headers, reason): (&[&str], _) = if gcc {
            (&["a b.hpp", "é.hpp"], "only ASCII characters")
        } else {
            (&["a=b.hpp"], "`=` separates")
        };
        for header in headers {
            let refused = fail(&MANIFEST.replace("nested.hpp", header));
            assert!(
                flat_contains(&refused, header) && flat_contains(&refused, reason),
                "{refused}"
            );
        }
        let standard = fail(&MANIFEST.replace("c++20", "c++17"));
        assert!(
            standard.contains("c++20") && flat_contains(&standard, "header units"),
            "{standard}"
        );
    }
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
    let mut drivers = compilers();
    drivers.retain(|driver| {
        let scanner = if driver.ends_with("clang++-18") {
            "clang-scan-deps-18"
        } else {
            "clang-scan-deps"
        };
        let scanner = format!("{scanner}{}", std::env::consts::EXE_SUFFIX);
        is_gcc(driver)
            || is_msvc(driver)
            || (is_clang(driver) && driver.with_file_name(scanner).is_file())
    });
    assert!(
        !required("REQUIRE_CLANG_HEADER_UNITS") || drivers.iter().any(|driver| is_clang(driver)),
        "this job requires LLVM Clang 18+ with clang-scan-deps"
    );
    if drivers.is_empty() {
        eprintln!(
            "skipping generated header unit in a named module without GCC, MSVC, or LLVM Clang and its scanner"
        );
    }
    for driver in drivers {
        generated_unit_and_named_module(&driver);
    }
}

/// The plan that builds a script lacks what this script and later ones will
/// report.
#[test]
fn units_that_build_scripts_make_are_built_once() {
    require_cxx_build_tools();
    for driver in compilers().into_iter().filter(|driver| is_gcc(driver)) {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        write(
            dir,
            "tool/cabin.toml",
            r#"[package]
name = "tool"
version = "0.1.0"
cxx-standard = "c++20"

[target.tool]
type = "library"
sources = ["tool.cc"]

[target.tool.header-units]
"tool.cc" = ["@out/made.h"]
"#,
        );
        write(
            dir,
            "tool/build.cpp",
            r##"#include <cstdlib>
#include <fstream>
#include <string>
int main() {
    std::string out = std::getenv("CABIN_OUT_DIR");
    std::ofstream(out + "/made.h") << "#define MADE 41\n";
    std::ofstream(std::getenv("CABIN_RESULT_FILE")) << "include-dir tool " << out << "\n";
}
"##,
        );
        write(
            dir,
            "tool/tool.cc",
            r#"import "made.h";
int tool() { return MADE; }
"#,
        );
        write(
            dir,
            "cabin.toml",
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++20"

[build-dependencies]
tool = { path = "tool" }

[target.app]
type = "executable"
sources = ["app.cc"]

[target.app.header-units]
"app.cc" = ["@out/made.h"]
"#,
        );
        write(
            dir,
            "build.cpp",
            r##"#include <cstdlib>
#include <fstream>
#include <string>
int tool();
int main() {
    std::string out = std::getenv("CABIN_OUT_DIR");
    std::ofstream(out + "/made.h") << "#define MADE " << tool() + 1 << "\n";
    std::ofstream(std::getenv("CABIN_RESULT_FILE")) << "include-dir app " << out << "\n";
}
"##,
        );
        write(
            dir,
            "app.cc",
            r#"#include <cstdio>
import "made.h";
int main() { std::printf("%d\n", MADE); }
"#,
        );
        prints(dir, &driver, &["run"], "42");
        // Once for each script, then for the program.
        run(dir, &driver, &["-v", "build"])
            .success()
            .stderr(predicate::str::contains("ninja: no work to do.").count(3));
    }
}

fn generated_unit_and_named_module(driver: &Path) {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let library = reads_the_cxx_library(driver);
    let write = |dir: &Path, path: &str, text: &str| {
        if library {
            write(dir, path, text);
        } else {
            let text = text.replace("cstddef", "stddef.h");
            write(dir, path, &text.replace("std::size_t", "size_t"));
        }
    };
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
        prints(dir, driver, &["run", "-j", "4"], value);
    }
    run(dir, driver, &["clean"]).success();
    // A check still needs the interface, but skips the dependency's implementation.
    write(dir, "lib/only.h", "#error should not be checked\n");
    run(dir, driver, &["check", "-j", "4"]).success();
    run(dir, driver, &["build"])
        .failure()
        .stderr(predicate::str::contains("should not be checked"));
    eprintln!(
        "generated header unit and named importer {} {}",
        driver.display(),
        banner(driver)
    );
}
