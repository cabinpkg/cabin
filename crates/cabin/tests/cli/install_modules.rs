//! CMake consumers of installed modules, built with LLVM Clang and GCC.
//! A consumer must need only the installed files, so the tests delete the
//! package, and some also move the prefix, before CMake builds.

use super::*;
use crate::cxx_modules::module_compilers;

fn compilers() -> Vec<[&'static str; 2]> {
    require_c_and_cxx_build_tools();
    let cmake = StdCommand::new("cmake")
        .args(["-E", "capabilities"])
        .output();
    let supported = cmake.is_ok_and(|out| {
        let Ok(info) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
            return false;
        };
        let version = &info["version"];
        (version["major"].as_u64(), version["minor"].as_u64()) >= (Some(3), Some(28))
    });
    let compilers = if supported {
        module_compilers()
    } else {
        Vec::new()
    };
    if std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true") {
        if cfg!(target_os = "macos") {
            assert!(
                compilers.iter().any(|[_, cxx]| *cxx == "clang++"),
                "the macOS runner needs CMake 3.28+, LLVM Clang and clang-scan-deps"
            );
        }
        if cfg!(target_os = "linux") {
            assert!(
                compilers.iter().any(|[_, cxx]| cxx.starts_with("g++")),
                "the Linux runner needs CMake 3.28+ and GCC 14 or newer"
            );
        }
    }
    if compilers.is_empty() {
        eprintln!("skipping: CMake 3.28+ with module-capable LLVM Clang or GCC is unavailable");
    } else {
        eprintln!("CMake module consumers: {compilers:?}");
    }
    compilers
}

fn configure(dir: &TempDir, cxx: &str, targets: &str, generator: &str) -> Command {
    dir.child("CMakeLists.txt")
        .write_str(&format!(
            r#"cmake_minimum_required(VERSION 3.28)
project(consumer LANGUAGES CXX)
find_package(numbers CONFIG REQUIRED)
add_executable(app main.cc)
target_link_libraries(app PRIVATE {targets})
"#
        ))
        .unwrap();
    dir.child("main.cc")
        .write_str(
            r#"#include <cstdio>
import math.api;
#ifdef COST
#error Private definition leaked
#endif
int main() { std::printf("%d\n", answer() + boost() + MARK); }
"#,
        )
        .unwrap();
    cmake(dir, cxx, generator, "build")
}

fn cmake(dir: &TempDir, cxx: &str, generator: &str, build: &str) -> Command {
    let prefix = dir.path().join("moved prefix");
    let mut cmd = Command::new("cmake");
    cmd.current_dir(dir.path())
        .args(["-S", ".", "-B", build, "-G", generator])
        .arg(format!("-DCMAKE_PREFIX_PATH={}", prefix.display()))
        // GNU ld leaves the space in the prefix unescaped in its depfile.
        .arg("-DCMAKE_LINK_DEPENDS_USE_LINKER=OFF")
        .env_remove("CXXFLAGS")
        .env_remove("LDFLAGS")
        .env("CXX", which::which(cxx).unwrap());
    cmd
}

fn build(dir: &TempDir, config: &str, expected: &str) -> String {
    let mut command = Command::new("cmake");
    command
        .current_dir(dir.path())
        .args(["--build", "build", "--parallel", "4", "--verbose"]);
    if !config.is_empty() {
        command.args(["--config", config]);
    }
    let run = command.assert().success();
    assert_eq!(
        output_of(&dir.path().join("build").join(config).join("app")),
        expected
    );
    String::from_utf8(run.get_output().stdout.clone()).unwrap()
}

/// Nothing changed since the last build of this configuration.
fn assert_idle(dir: &TempDir, config: &str) {
    let mut command = Command::new("cmake");
    command.current_dir(dir.path()).args(["--build", "build"]);
    if !config.is_empty() {
        command.args(["--config", config]);
    }
    let run = command.args(["--", "-d", "explain"]).assert().success();
    let output = run.get_output();
    let log = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    assert!(log.contains("no work to do"), "{log}");
}

fn write_library(package: &TempDir, kind: &str, adjustment: u32, obsolete: bool) {
    // Reinstall with a different spelling for the same source.
    let interfaces = if obsolete {
        package
            .child("obsolete.cppm")
            .write_str("export module retired;\n")
            .unwrap();
        r#""src//nested/public.cppm", "obsolete.cppm""#
    } else {
        r#""src/nested/public.cppm""#
    };
    package
        .child("cabin.toml")
        .write_str(&format!(
            r#"[package]
name = "acme/numbers"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++20"

[target.plain]
type = "library"
sources = ["plain.c"]

[target.detail]
type = "library"
sources = ["private.cppm"]
deps = ["plain"]

[target.numbers]
type = "{kind}"
sources = [{interfaces}, "implementation.cc"]
deps = ["detail"]
include-dirs = ["include"]
defines = ["COST=2"]
interface-defines = ["MARK=1"]

[target.forward]
type = "header-only"
interface-cxx-standard = "c++20"
deps = [{{ name = "numbers", public = true }}]
"#
        ))
        .unwrap();
    package
        .child("include/a.hpp")
        .write_str("#pragma once\nstruct Unit { static constexpr int value = 1; };\n")
        .unwrap();
    package
        .child("include/b.hpp")
        .write_str("#include \"a.hpp\"\n#define B 2\n")
        .unwrap();
    // Only the Debug consumer reads this header of the Release installation.
    package
        .child("include/debug.hpp")
        .write_str("static_assert(true);\n")
        .unwrap();
    package
        .child("src/nested/public.cppm")
        .write_str(&format!(
            r#"module;
#include <a.hpp>
#include "../../include/b.hpp"
#ifndef __OPTIMIZE__
#include "../../include/debug.hpp"
#endif
#ifdef MARK
#error Consumer definition leaked into the interface
#endif
export module math.api;
export consteval int boost() {{
    int value = Unit::value + B + COST + {adjustment};
#ifndef NDEBUG
    ++value;
#endif
    return value;
}}
export int answer();
"#
        ))
        .unwrap();
    package
        .child("plain.c")
        .write_str("int offset(void) { return 35; }\n")
        .unwrap();
    package
        .child("private.cppm")
        .write_str(
            r#"export module hidden;
extern "C" int offset();
export int secret() { return offset() + 1; }
"#,
        )
        .unwrap();
    package
        .child("implementation.cc")
        .write_str("module math.api;\nimport hidden;\nint answer() { return secret(); }\n")
        .unwrap();
}

fn local(package: &TempDir, root: &Path, [cc, cxx]: [&str; 2]) -> Command {
    let mut cmd = install(package.path(), root);
    cmd.args(["--offline", "--lib", "numbers"])
        .env("TMPDIR", package.path())
        .env("CABIN_CACHE_HOME", package.path().join("cache-home"))
        .env("CABIN_CACHE_DIR", package.path().join("cache"))
        .env("CC", cc)
        .env("CXX", cxx);
    cmd
}

fn metadata(root: &Path, gone: &Path, pkg_config: &str) {
    for file in [
        root.join("lib/cmake/numbers/numbersConfig.cmake"),
        root.join("lib/cmake/numbers/numbersConfigVersion.cmake"),
        root.join("lib/pkgconfig").join(pkg_config),
    ] {
        let text = fs::read_to_string(file).unwrap();
        for forbidden in [
            gone.to_str().unwrap(),
            root.to_str().unwrap(),
            ".pcm",
            ".gcm",
            ".bmi",
            "cabin-install-",
            "modules.json",
            ".modmap",
            ".ddi",
        ] {
            assert!(!text.contains(forbidden), "{text}");
        }
    }
}

fn assert_archive_order(log: &str) {
    let [numbers, detail, plain] = ["libnumbers.a", "libdetail.a", "libplain.a"].map(|name| {
        assert_eq!(log.matches(name).count(), 1, "{log}");
        log.find(name).unwrap()
    });
    assert!(numbers < detail && detail < plain, "{log}");
}

#[test]
fn a_moved_archive_rebuilds_module_interfaces_per_configuration() {
    let available = compilers();
    for pair @ [_, cxx] in available.iter().copied() {
        let dir = TempDir::new().unwrap();
        let prefix = dir.path().join("prefix");
        let root = dir.path().join("moved prefix");
        let package = TempDir::new().unwrap();
        write_library(&package, "library", 0, true);
        local(&package, &prefix, pair).assert().success();
        metadata(&prefix, package.path(), "numbers.pc");
        package.close().unwrap();
        fs::rename(&prefix, &root).unwrap();
        let old = record(&root);
        let installed = root.join("lib/cabin/modules/acme/numbers/numbers/source");
        let obsolete = installed.join("obsolete.cppm");
        let public = installed.join("src/nested/public.cppm");
        assert!(obsolete.is_file() && public.is_file());
        let listing = list(&root);
        assert!(listing.contains("public.cppm"), "{listing}");
        assert!(!listing.contains(".hpp"), "{listing}");
        for private in [
            "private.cppm",
            "implementation.cc",
            ".pcm",
            ".gcm",
            ".bmi",
            ".modmap",
        ] {
            assert!(!old.contains(private), "{old}");
        }
        if command_exists("pkg-config") {
            let flags = Command::new("pkg-config")
                .args(["--static", "--cflags", "--libs", "numbers"])
                .env_remove("PKG_CONFIG_PATH")
                .env("PKG_CONFIG_LIBDIR", root.join("lib/pkgconfig"))
                .assert()
                .success();
            let flags = String::from_utf8_lossy(&flags.get_output().stdout);
            assert!(flags.contains("-DMARK=1"), "{flags}");
            for private in ["COST", ".cppm", ".pcm", ".gcm", ".modmap"] {
                assert!(!flags.contains(private), "{flags}");
            }
            assert_archive_order(&flags);
        }
        configure(&dir, cxx, "numbers::numbers", "Ninja Multi-Config")
            .assert()
            .success();
        let debug = build(&dir, "Debug", "42\n");
        assert_archive_order(&debug);
        let release = build(&dir, "Release", "42\n");
        for log in [debug, release] {
            assert!(log.contains("public.cppm"), "{log}");
        }
        assert_idle(&dir, "Debug");
        assert_idle(&dir, "Release");

        let replacement = TempDir::new().unwrap();
        write_library(&replacement, "library", 2, false);
        local(&replacement, &root, pair).assert().success();
        replacement.close().unwrap();
        assert!(!obsolete.exists());
        build(&dir, "Debug", "44\n");
        build(&dir, "Release", "44\n");
        assert_idle(&dir, "Debug");

        // A Release consumer's flags must not override the installed
        // interface's assertion setting, even when its source is unchanged.
        let dev = TempDir::new().unwrap();
        write_library(&dev, "library", 2, false);
        local(&dev, &root, pair)
            .args(["--profile", "dev"])
            .assert()
            .success();
        dev.close().unwrap();
        build(&dir, "Debug", "45\n");
        build(&dir, "Release", "45\n");
        Command::new("cmake")
            .current_dir(dir.path())
            .args(["-S", ".", "-B", "build", "-DCMAKE_CXX_SCAN_FOR_MODULES=OFF"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("Enable C++ module scanning"));
        if command_exists("make") {
            cmake(&dir, cxx, "Unix Makefiles", "unsupported")
                .assert()
                .failure()
                .stderr(predicate::str::contains("Ninja"));
        }
        if let Some([_, other]) = available
            .iter()
            .find(|[_, other]| other.starts_with("clang") != cxx.starts_with("clang"))
        {
            cmake(&dir, other, "Ninja", "other-compiler")
                .assert()
                .failure()
                .stderr(predicate::str::contains("exports C++ modules"));
        }
        cabin()
            .args(["uninstall", "acme/numbers", "--root"])
            .arg(&root)
            .assert()
            .success();
        assert!(!root.join("lib/cmake/numbers/numbersConfig.cmake").exists());
        assert!(!public.exists());
    }
}

#[test]
fn a_forwarder_and_its_provider_link_each_archive_once() {
    for pair @ [_, cxx] in compilers() {
        let package = TempDir::new().unwrap();
        write_library(&package, "library", 0, false);
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("moved prefix");
        local(&package, &root, pair)
            .args(["--lib", "forward", "--lib", "plain"])
            .assert()
            .success();
        package.close().unwrap();
        for targets in [
            "numbers::forward numbers::numbers numbers::plain",
            "numbers::plain numbers::numbers numbers::forward",
        ] {
            configure(&dir, cxx, targets, "Ninja").assert().success();
            assert_archive_order(&build(&dir, "", "42\n"));
        }
    }
}

/// Another library's interface gets the headers and definitions of an
/// installed target when its own consumer rebuilds it.
#[test]
fn a_cmake_library_on_an_installed_module_can_be_installed_and_imported() {
    for pair @ [_, cxx] in compilers() {
        let package = TempDir::new().unwrap();
        write_library(&package, "library", 0, false);
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("moved prefix");
        // The queried target then forwards to one that owns the archive.
        local(&package, &root, pair)
            .args(["--lib", "forward", "--lib", "plain"])
            .assert()
            .success();
        package.close().unwrap();
        dir.child("CMakeLists.txt")
            .write_str(
                r#"cmake_minimum_required(VERSION 3.28)
project(middle LANGUAGES CXX)
find_package(numbers CONFIG REQUIRED)
add_library(middle STATIC)
target_sources(middle PUBLIC FILE_SET CXX_MODULES FILES middle.cppm)
target_link_libraries(middle PUBLIC numbers::numbers)
install(TARGETS middle EXPORT middle ARCHIVE DESTINATION lib
    FILE_SET CXX_MODULES DESTINATION modules)
install(EXPORT middle NAMESPACE middle:: FILE targets.cmake DESTINATION lib/cmake/middle
    CXX_MODULES_DIRECTORY modules)
install(FILES middleConfig.cmake DESTINATION lib/cmake/middle)
"#,
            )
            .unwrap();
        dir.child("middleConfig.cmake")
            .write_str(
                r#"include(CMakeFindDependencyMacro)
find_dependency(numbers)
include("${CMAKE_CURRENT_LIST_DIR}/targets.cmake")
"#,
            )
            .unwrap();
        let interface = dir.child("middle.cppm");
        interface
            .write_str(
                r#"module;
#include <a.hpp>
#ifndef MARK
#error The definition of a dependency is missing
#endif
export module middle;
import math.api;
export int total() { return answer() + boost() + MARK * Unit::value; }
"#,
            )
            .unwrap();
        cmake(&dir, cxx, "Ninja", "middle").assert().success();
        for step in [
            &["--build", "middle"][..],
            &["--install", "middle", "--prefix", "moved prefix"],
        ] {
            Command::new("cmake")
                .current_dir(dir.path())
                .args(step)
                .assert()
                .success();
        }
        fs::remove_file(interface.path()).unwrap();
        fs::remove_dir_all(dir.path().join("middle")).unwrap();
        dir.child("CMakeLists.txt")
            .write_str(
                r"cmake_minimum_required(VERSION 3.28)
project(consumer LANGUAGES CXX)
find_package(middle CONFIG REQUIRED)
add_executable(app main.cc)
target_link_libraries(app PRIVATE middle::middle)
file(GENERATE OUTPUT query
    CONTENT $<TARGET_PROPERTY:numbers::numbers,INTERFACE_COMPILE_DEFINITIONS>)
",
            )
            .unwrap();
        dir.child("main.cc")
            .write_str("#include <cstdio>\nimport middle;\nint main() { std::printf(\"%d\\n\", total()); }\n")
            .unwrap();
        cmake(&dir, cxx, "Ninja", "build").assert().success();
        dir.child("build/query")
            .assert(predicate::str::contains("MARK"));
        build(&dir, "", "42\n");
        assert_idle(&dir, "");
    }
}

#[test]
fn a_shared_c_archive_leaves_the_cxx_runtime_on_the_target_that_needs_it() {
    for pair @ [cc, cxx] in compilers() {
        let package = TempDir::new().unwrap();
        package
            .child("cabin.toml")
            .write_str(
                r#"[package]
name = "acme/numbers"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++20"

[target.plain]
type = "library"
sources = ["plain.c"]

[target.helper]
type = "library"
sources = ["helper.cc"]

[target.numbers]
type = "shared-library"
sources = ["public.cppm"]
deps = [{ name = "plain", public = true }]

[target.separate]
type = "library"
sources = ["separate.c"]
include-dirs = ["unrelated"]

[target.wrap]
type = "header-only"
interface-c-standard = "c11"
deps = [{ name = "helper", public = true }, { name = "plain", public = true }]
"#,
            )
            .unwrap();
        package
            .child("plain.c")
            .write_str("int plain(void) { return 38; }\n")
            .unwrap();
        package
            .child("separate.c")
            .write_str("int separate(void) { return 0; }\n")
            .unwrap();
        package
            .child("unrelated/m7_optional.hpp")
            .write_str("\n")
            .unwrap();
        let sdk = TempDir::new().unwrap();
        sdk.child("api/sdk.hpp")
            .write_str("#include \"detail/value.h\"\n")
            .unwrap();
        sdk.child("api/detail/value.h")
            .write_str("#pragma once\nstruct Number {};\n#define ANSWER 42\n")
            .unwrap();
        package
            .child("build.c")
            .write_str(
                r#"#include <stdio.h>
#include <stdlib.h>
int main(void) {
    FILE *result = fopen(getenv("CABIN_RESULT_FILE"), "w");
    const char *sdk = getenv("CABIN_SDK_MATH");
    return !result || fprintf(result, "include-dir numbers %s/api/detail\n"
                                     "include-dir numbers %s/api\n", sdk, sdk) < 0
           || fclose(result);
}
"#,
            )
            .unwrap();
        package
            .child("public.cppm")
            .write_str(
                r#"module;
#include <sdk.hpp>
#include <value.h>
#if __has_include(<m7_optional.hpp>)
#error Unrelated header visible to the module
#endif
export module math.api;
export int value() { return ANSWER; }
"#,
            )
            .unwrap();
        package
            .child("helper.cc")
            .write_str(
                r#"extern "C" int helper(int n) {
    try { if (n) throw n; } catch (int i) { return i; }
    return 0;
}
"#,
            )
            .unwrap();
        let dir = TempDir::new().unwrap();
        local(&package, &dir.path().join("moved prefix"), pair)
            .env("CABIN_SDK_MATH", sdk.path())
            .args(["--lib", "wrap", "--lib", "separate"])
            .assert()
            .success();
        metadata(&dir.path().join("moved prefix"), sdk.path(), "numbers.pc");
        sdk.close().unwrap();
        package.close().unwrap();
        dir.child("CMakeLists.txt")
            .write_str(
                r#"cmake_minimum_required(VERSION 3.28)
project(consumer LANGUAGES C CXX)
find_package(numbers CONFIG REQUIRED)
add_executable(app main.c)
target_link_libraries(app PRIVATE numbers::wrap)
add_executable(probe main.cc)
target_link_libraries(probe PRIVATE numbers::separate numbers::numbers)
"#,
            )
            .unwrap();
        dir.child("main.cc")
            .write_str(
                r#"#include <sdk.hpp>
#include <value.h>
import math.api;
extern "C" int separate(void);
int main() { return value() + separate() == 42 ? 0 : 1; }
"#,
            )
            .unwrap();
        dir.child("main.c")
            .write_str(
                r#"#include <stdio.h>
int plain(void);
int helper(int);
int main(void) { printf("%d\n", plain() + helper(4)); }
"#,
            )
            .unwrap();
        cmake(&dir, cxx, "Ninja", "build")
            .args([
                "-DCMAKE_BUILD_TYPE=Debug",
                "-DCMAKE_MAP_IMPORTED_CONFIG_DEBUG=NOCONFIG",
            ])
            .env("CC", which::which(cc).unwrap())
            .env_remove("CFLAGS")
            .assert()
            .success();
        let log = build(&dir, "", "42\n");
        assert_eq!(output_of(&dir.path().join("build/probe")), "");
        assert_eq!(log.matches("libhelper.a").count(), 1, "{log}");
        assert_eq!(log.matches("libplain.a").count(), 2, "{log}");
    }
}

#[test]
fn a_shared_module_keeps_its_private_archive_out_of_the_consumers_link() {
    for pair @ [_, cxx] in compilers() {
        let dir = TempDir::new().unwrap();
        let prefix = dir.path().join("prefix");
        let package = TempDir::new().unwrap();
        write_library(&package, "shared-library", 0, false);
        // The depfile contains a delimiter absent from the scan command.
        package
            .child("include/b.hpp")
            .write_str("#include \"a&b.hpp\"\n")
            .unwrap();
        package
            .child("include/a&b.hpp")
            .write_str("#define B 2\n")
            .unwrap();
        local(&package, &prefix, pair).assert().success();
        metadata(&prefix, package.path(), "numbers.pc");
        package.close().unwrap();
        let root = dir.path().join("moved prefix");
        fs::rename(prefix, &root).unwrap();
        assert!(!root.join("lib/libdetail.a").exists());
        assert!(!root.join("lib/libplain.a").exists());
        configure(&dir, cxx, "numbers::numbers", "Ninja")
            .assert()
            .success();
        let log = build(&dir, "", "42\n");
        assert_eq!(log.matches("libnumbers.").count(), 1, "{log}");
        assert!(!log.contains("libdetail.a"), "{log}");
        assert!(!log.contains("libplain.a"), "{log}");
    }
}

#[test]
fn an_unrebuildable_interface_does_not_replace_an_installation() {
    require_c_and_cxx_build_tools();
    let available = module_compilers();
    if available.is_empty() {
        eprintln!("skipping: no tested compiler supports named modules");
    }
    for pair in available {
        let dir = TempDir::new().unwrap();
        let prefix = dir.path().join("prefix");
        let package = TempDir::new().unwrap();
        write_library(&package, "library", 0, false);
        let installed =
            prefix.join("lib/cabin/modules/acme/numbers/numbers/source/src/nested/public.cppm");
        fs::create_dir_all(installed.parent().unwrap()).unwrap();
        fs::write(&installed, "existing").unwrap();
        local(&package, &prefix, pair)
            .assert()
            .failure()
            .stderr(predicate::str::contains("Cabin did not install it"));
        assert_eq!(fs::read_to_string(&installed).unwrap(), "existing");
        local(&package, &prefix, pair)
            .arg("--force")
            .assert()
            .success();
        let before = record(&prefix);
        let library = prefix.join("lib/libnumbers.a");
        let config = prefix.join("lib/cmake/numbers/numbersConfig.cmake");
        let mapping = fs::read(&config).unwrap();
        let archive = fs::read(&library).unwrap();
        let source = fs::read(&installed).unwrap();
        let unchanged = || {
            assert_eq!(record(&prefix), before);
            assert_eq!(fs::read(&config).unwrap(), mapping);
            assert_eq!(fs::read(&library).unwrap(), archive);
            assert_eq!(fs::read(&installed).unwrap(), source);
        };
        local(&package, &prefix, pair)
            .env("CPPFLAGS", "-DEXTRA=1")
            .arg("--force")
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "`: compile it without a precompiled header, instruction sets or extra \
                 compiler flags (including CPPFLAGS and CXXFLAGS)",
            ));
        unchanged();

        // Rebuilding the interface would expose an implementation partition.
        let divided = TempDir::new().unwrap();
        write_library(&divided, "library", 0, true);
        divided
            .child("obsolete.cppm")
            .write_str("module math.api:hidden;\nint detail() { return 42; }\n")
            .unwrap();
        divided
            .child("src/nested/public.cppm")
            .write_str("export module math.api;\nimport :hidden;\nexport int answer();\n")
            .unwrap();
        local(&divided, &prefix, pair)
            .arg("--force")
            .assert()
            .failure()
            .stderr(predicate::str::contains("cannot install C++ module"))
            .stderr(predicate::str::contains("math.api:hidden"));
        unchanged();

        let interface = package.child("src/nested/public.cppm");
        package
            .child("src/nested/local.hpp")
            .write_str("#define INTERNAL 12\n")
            .unwrap();
        std::os::unix::fs::symlink(
            "../../include/a.hpp",
            package.path().join("src/nested/alias.hpp"),
        )
        .unwrap();
        for (source, message) in [
            (
                "export module math.api;\nimport hidden;\nexport int answer();\n",
                "no public interface",
            ),
            (
                "module;\n#include \"local.hpp\"\nexport module math.api;\nexport int answer();\n",
                "private input",
            ),
            (
                "module;\n#include \"alias.hpp\"\nexport module math.api;\nexport int answer();\n",
                "is a link",
            ),
        ] {
            interface.write_str(source).unwrap();
            local(&package, &prefix, pair)
                .arg("--force")
                .assert()
                .failure()
                .stderr(predicate::str::contains(message));
            unchanged();
        }
        fs::remove_file(interface.path()).unwrap();
        local(&package, &prefix, pair)
            .assert()
            .failure()
            .stderr(predicate::str::contains("public.cppm"));
        unchanged();
        fs::write(package.path().join("src/nested/real.cppm"), &source).unwrap();
        std::os::unix::fs::symlink("real.cppm", interface.path()).unwrap();
        local(&package, &prefix, pair)
            .assert()
            .failure()
            .stderr(predicate::str::contains("is a link"));
        unchanged();

        package
            .child("left.cppm")
            .write_str("export module same;\n")
            .unwrap();
        for setting in [
            r#"defines = ["COST(x)=x"]"#.to_owned(),
            format!(
                r#"interface-defines = ["LOCATION={}"]"#,
                package.path().display()
            ),
        ] {
            package
                .child("cabin.toml")
                .write_str(&format!(
                    r#"[package]
name = "acme/numbers"
version = "0.1.0"
cxx-standard = "c++20"

[target.numbers]
type = "library"
sources = ["left.cppm"]
{setting}
"#,
                ))
                .unwrap();
            local(&package, &prefix, pair)
                .assert()
                .failure()
                .stderr(predicate::str::contains("object-like compile definitions"));
            unchanged();
        }

        // With no source of its own the facade has no scan to catch this.
        package
            .child("cabin.toml")
            .write_str(
                r#"[package]
name = "acme/numbers"
version = "0.1.0"
cxx-standard = "c++20"

[target.left]
type = "library"
sources = ["left.cppm"]

[target.right]
type = "library"
sources = ["right.cppm"]

[target.numbers]
type = "header-only"
interface-cxx-standard = "c++20"
deps = [{ name = "left", public = true }, { name = "right", public = true }]
"#,
            )
            .unwrap();
        package
            .child("right.cppm")
            .write_str("export module same;\n")
            .unwrap();
        local(&package, &prefix, pair)
            .assert()
            .failure()
            .stderr(predicate::str::contains("two public interfaces"));
        unchanged();
    }
}

#[test]
fn a_header_only_registry_target_forwards_a_generated_and_a_shared_module() {
    for [cc, cxx] in compilers() {
        let dir = TempDir::new().unwrap();
        let stage = TempDir::new().unwrap();
        let logic = stage.child("logic");
        logic
            .child("cabin.toml")
            .write_str(
                r#"[package]
name = "acme/logic"
version = "0.1.0"
license = "MIT"
cxx-standard = "c++20"

[target.logic]
type = "shared-library"
sources = ["implementation.cc", "internal.cppm"]
include-dirs = ["api", "detail"]
defines = ["COST=1"]
interface-defines = ["ADJUST=(3>1)"]
"#,
            )
            .unwrap();
        // A header can name a sibling include tree. Its filename never
        // enters the CMake mapping and can contain mapping delimiters.
        logic
            .child("api/logic,v=2.hpp")
            .write_str("#include \"../detail/config.hpp\"\n")
            .unwrap();
        logic
            .child("detail/config.hpp")
            .write_str("#define LOGIC_VERSION 12\n")
            .unwrap();
        let package = stage.child("package");
        package
            .child("cabin.toml")
            .write_str(
                r#"[package]
name = "acme/numbers"
version = "0.1.0"
license = "MIT"
cxx-standard = "c++20"

[dependencies]
"acme/logic" = "=0.1.0"

[target.api]
type = "library"
sources = ["index.cppm", "sub/part.cppm"]
include-dirs = ["include", "common"]
deps = [{ name = "acme/logic", public = true }]

[target.second]
type = "library"
sources = ["second.cppm"]
include-dirs = ["other", "common"]
deps = [{ name = "acme/logic", public = true }]

[target.forward]
type = "header-only"
interface-cxx-standard = "c++20"
interface-defines = ["MARK=1"]
deps = [{ name = "api", public = true }]
"#,
            )
            .unwrap();
        logic
            .child("build.c")
            .write_str(
                r##"#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
static int put(const char *name, const char *text) {
    char path[4096];
    snprintf(path, sizeof path, "%s/%s", getenv("CABIN_OUT_DIR"), name);
    FILE *file = fopen(path, "w");
    return !file || fputs(text, file) < 0 || fclose(file);
}
int main(void) {
    const char *out = getenv("CABIN_OUT_DIR");
    char api[4096], detail[4096];
    snprintf(api, sizeof api, "%s/api", out);
    snprintf(detail, sizeof detail, "%s/detail", out);
    if (mkdir(api, 0777) || mkdir(detail, 0777)
        || put("api/bonus.hpp", "#define BONUS 1\n")
        || put("api/level.hpp", "#include \"../detail/depth.hpp\"\n")
        || put("detail/depth.hpp", "#define DEPTH 3\n")
        || put("generated.cppm",
               "module;\n#include \"api/../detail/depth.hpp\"\n#include <level.hpp>\n"
               "#include <bonus.hpp>\nexport module generated;\nexport int answer();\n"
               "export consteval int cost() { return COST + BONUS + DEPTH - 3; }\n"))
        return 1;
    FILE *file = fopen(getenv("CABIN_RESULT_FILE"), "w");
    return !file || fprintf(file, "include-dir logic %s\ninclude-dir logic %s\n"
                                  "source logic %s/generated.cppm\n", api, detail, out) < 0
           || fclose(file);
}
"##,
            )
            .unwrap();
        logic
            .child("internal.cppm")
            .write_str("module generated:hidden;\nint partial() { return 38; }\n")
            .unwrap();
        logic
            .child("implementation.cc")
            .write_str("module generated;\nimport :hidden;\nint answer() { return partial(); }\n")
            .unwrap();
        // Each interface reads its own copy. They install as one header.
        package
            .child("include/bonus.hpp")
            .write_str("#define BONUS 1\n")
            .unwrap();
        package
            .child("common/one.hpp")
            .write_str("#pragma once\nstruct One {};\n")
            .unwrap();
        for wrapper in ["include/first.hpp", "other/second.hpp"] {
            package
                .child(wrapper)
                .write_str("#include \"../common/one.hpp\"\n")
                .unwrap();
        }
        package
            .child("sub/part.cppm")
            .write_str(
                r#"export module math.api:piece;
export consteval int addend() { return ADJUST; }
"#,
            )
            .unwrap();
        package
            .child("index.cppm")
            .write_str(
                r#"module;
#include <bonus.hpp>
#include <logic,v=2.hpp>
export module math.api;
export import :piece;
export import generated;
static_assert(LOGIC_VERSION == 12);
static_assert(BONUS == 1);
#if defined(COST) || defined(MARK)
#error Definition leaked to a different interface
#endif
export consteval int boost() { return cost() + addend(); }
"#,
            )
            .unwrap();
        package
            .child("second.cppm")
            .write_str(
                r#"export module math.second;
export import generated;
export consteval int twice() { return 2 * cost(); }
"#,
            )
            .unwrap();
        let registry = stage.path().join("registry");
        for producer in [logic, package] {
            cabin()
                .args(["publish", "--registry-dir"])
                .arg(&registry)
                .current_dir(producer.path())
                .env("TMPDIR", stage.path())
                .env("CABIN_NET_OFFLINE", "true")
                .env("CABIN_CACHE_HOME", stage.path().join("publish-home"))
                .env("CABIN_CACHE_DIR", stage.path().join("publish-cache"))
                .env("CC", cc)
                .env("CXX", cxx)
                .assert()
                .success();
            fs::remove_dir_all(producer.path()).unwrap();
        }
        let config = registry_config(
            &stage.path().join("config"),
            &format!("index-path = {}", serde_json::to_string(&registry).unwrap()),
        );
        let prefix = dir.path().join("prefix");
        // The build directory is then named through a link, as macOS does.
        let temporary = stage.path().join("temporary");
        std::os::unix::fs::symlink(stage.path(), &temporary).unwrap();
        cabin_configured(&config, &stage.path().join("install-cache"))
            .env("TMPDIR", &temporary)
            .env("CABIN_CACHE_HOME", stage.path().join("install-home"))
            .args([
                "install",
                "--offline",
                "acme/numbers",
                "--lib",
                "forward",
                "--lib",
                "second",
                "--root",
            ])
            .arg(&prefix)
            .env("CC", cc)
            .env("CXX", cxx)
            .assert()
            .success();
        metadata(&prefix, stage.path(), "numbers-forward.pc");
        let files = record(&prefix);
        assert!(files.contains("sub/part.cppm"), "{files}");
        assert!(!files.contains("internal.cppm"), "{files}");
        assert!(!files.contains("implementation.cc"), "{files}");
        stage.close().unwrap();
        fs::rename(prefix, dir.path().join("moved prefix")).unwrap();
        configure(&dir, cxx, "numbers::forward", "Ninja")
            .args([
                "-DCMAKE_BUILD_TYPE=Debug",
                "-DCMAKE_MAP_IMPORTED_CONFIG_DEBUG=NOCONFIG",
            ])
            .assert()
            .success();
        let log = build(&dir, "", "42\n");
        assert_eq!(log.matches("libapi.a").count(), 1, "{log}");
        assert_eq!(log.matches("liblogic.").count(), 1, "{log}");
        assert_idle(&dir, "");

        // Both imported modules re-export the generated interface. Include
        // its public header directly too, outside the BMI build.
        let header = "#include <logic,v=2.hpp>\n#include <level.hpp>\n\
                      static_assert(LOGIC_VERSION == 12 && DEPTH == 3);\n";
        for targets in [
            "numbers::forward numbers::second",
            "numbers::second numbers::forward",
        ] {
            configure(&dir, cxx, targets, "Ninja").assert().success();
            let app = dir.child("main.cc");
            let main = fs::read_to_string(app.path()).unwrap();
            app.write_str(&format!(
                r#"{header}#include <first.hpp>
#include <second.hpp>
import math.second;
static_assert(twice() == 4);
{main}"#
            ))
            .unwrap();
            let log = build(&dir, "", "42\n");
            for file in ["libapi.a", "libsecond.a", "liblogic."] {
                assert_eq!(log.matches(file).count(), 1, "{log}");
            }
            assert_idle(&dir, "");
        }
        if command_exists("pkg-config") {
            // The freedesktop implementation splits a prefix at spaces.
            let moved = dir.path().join("relocated");
            fs::rename(dir.path().join("moved prefix"), &moved).unwrap();
            let flags = Command::new("pkg-config")
                .args(["--cflags", "numbers-forward"])
                .env_remove("PKG_CONFIG_PATH")
                .env("PKG_CONFIG_LIBDIR", moved.join("lib/pkgconfig"))
                .assert()
                .success();
            let text = std::str::from_utf8(&flags.get_output().stdout).unwrap();
            let source = dir.child("header.cc");
            source.write_str(header).unwrap();
            Command::new(cxx)
                .args(["-std=c++20", "-fsyntax-only"])
                .args(cabin_env::split_flag_text(text).unwrap())
                .arg(source.path())
                .assert()
                .success();
        }
    }
}
