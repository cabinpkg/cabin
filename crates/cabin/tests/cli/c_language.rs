//! End-to-end coverage for first-class C support.
//!
//! The tests cover C sources, alone and beside C++, in the manifest,
//! the build plan, the Ninja file, and `cabin test`.  Each test works
//! in a directory of its own.

use super::*;

fn write_c_only_library(dir: &Path) {
    assert_fs::fixture::ChildPath::new(dir.join("cabin.toml"))
        .write_str(
            r#"[package]
name = "cdemo"
version = "0.1.0"
c-standard = "c11"

[target.cdemo]
type = "library"
sources = ["src/lib.c"]
include-dirs = ["include"]

[target.runner]
type = "executable"
sources = ["src/main.c"]
deps = ["cdemo"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.join("include/cdemo.h"))
        .write_str("#pragma once\nint cdemo(void);\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.join("src/lib.c"))
        .write_str("#include \"cdemo.h\"\nint cdemo(void) { return 7; }\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.join("src/main.c"))
        .write_str("#include \"cdemo.h\"\nint main(void) { return cdemo() == 7 ? 0 : 1; }\n")
        .unwrap();
}

pub(crate) fn write_mixed_library(dir: &Path) {
    assert_fs::fixture::ChildPath::new(dir.join("cabin.toml"))
        .write_str(
            r#"[package]
name = "mixed"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.mixedlib]
type = "library"
sources = ["src/c_part.c", "src/cpp_part.cc"]
include-dirs = ["include"]

[target.app]
type = "executable"
sources = ["src/main.cc"]
deps = ["mixedlib"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.join("include/mixed.h"))
        .write_str(
            r#"#pragma once
#ifdef __cplusplus
extern "C" {
#endif
int c_value(void);
#ifdef __cplusplus
}
#endif
int cpp_value();
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.join("src/c_part.c"))
        .write_str("#include \"mixed.h\"\nint c_value(void) { return 21; }\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.join("src/cpp_part.cc"))
        .write_str("#include \"mixed.h\"\nint cpp_value() { return 21; }\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.join("src/main.cc"))
            .write_str("#include \"mixed.h\"\nint main() { return (c_value() + cpp_value()) == 42 ? 0 : 1; }\n")
            .unwrap();
}

#[test]
fn metadata_reports_target_kinds_for_c_only_project() {
    let dir = TempDir::new().unwrap();
    write_c_only_library(dir.path());
    let value = run_metadata(&dir.path().join("cabin.toml"));
    let pkg = package_in(&value, "cdemo");
    let target_kinds: std::collections::BTreeMap<String, String> = pkg["targets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            (
                t["name"].as_str().unwrap().to_owned(),
                t["kind"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        target_kinds.get("cdemo").map(String::as_str),
        Some("library")
    );
    assert_eq!(
        target_kinds.get("runner").map(String::as_str),
        Some("executable")
    );
}

#[test]
fn build_c_only_project_emits_c_compile_rule_and_c_link_driver() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_c_only_library(dir.path());
    cabin()
        .args(["build", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success();
    let ninja = fs::read_to_string(dir.path().join("build/dev/build.ninja")).unwrap();
    // Only the C compile rule is exercised on a pure-C package.
    // The link line must use the C compiler driver - never `c++`
    // - so the binary stays off the C++ runtime.
    assert!(
        ninja.contains("c_compile"),
        "expected c_compile rule to be referenced: {ninja}"
    );
    assert!(
        !ninja
            .lines()
            .any(|l| l.contains("cxx_compile") && l.starts_with("build ")),
        "no cxx_compile build edges expected for pure-C package: {ninja}"
    );
    let runner_target = host_path("/runner");
    let link_line = ninja
        .lines()
        .find(|l| l.contains("link_executable") && l.contains(&runner_target))
        .expect("link edge for runner");
    let next = ninja
        .lines()
        .skip_while(|l| *l != link_line)
        .nth(1)
        .expect("link edge has a command line");
    assert!(
        !next.contains("c++") && !next.contains("g++") && !next.contains("clang++"),
        "C-only link must not use a C++ driver, got: {next}"
    );
}

/// A directory to use as `PATH` that holds no C++ compiler: only the C
/// compiler, the archiver, Ninja, and the tools the C driver itself
/// invokes.
#[cfg(unix)]
pub(crate) fn c_only_path() -> TempDir {
    let bin = TempDir::new().unwrap();
    let cc = ["cc", "clang", "gcc"]
        .into_iter()
        .find_map(|name| which::which(name).ok())
        .unwrap();
    std::os::unix::fs::symlink(cc, bin.path().join("cc")).unwrap();
    // `as`/`ld`: GNU drivers look them up on PATH; `xcrun`: Apple SDK lookup.
    for tool in ["ar", "ninja", "as", "ld", "xcrun"] {
        if let Ok(path) = which::which(tool) {
            std::os::unix::fs::symlink(path, bin.path().join(tool)).unwrap();
        }
    }
    bin
}

#[test]
fn scaffold_c17_binary_and_library_run_with_a_c_compiler() {
    use cabin_core::{CStandard, StandardDeclaration};

    require_c_and_cxx_build_tools();
    let root = TempDir::new().unwrap();
    let app = root.child("hello");
    cabin()
        .current_dir(root.path())
        .args(["new", "--c", "hello"])
        .assert()
        .success();
    let lib = root.child("atomic-fetch");
    lib.create_dir_all().unwrap();
    cabin()
        .current_dir(lib.path())
        .args(["init", "--c", "--lib"])
        .assert()
        .success();

    for dir in [&app, &lib] {
        let manifest = fs::read_to_string(dir.child("cabin.toml")).unwrap();
        let pkg = cabin_manifest::parse_manifest_str(&manifest)
            .unwrap()
            .package
            .unwrap();
        assert_eq!(
            pkg.language.c_standard,
            Some(StandardDeclaration::Declared(CStandard::C17))
        );
        assert_eq!(pkg.language.cxx_standard, None);
    }
    #[cfg(unix)]
    let bin = c_only_path();
    let run = |dir: &Path| {
        let mut cmd = cabin();
        #[cfg(unix)]
        cmd.env("PATH", bin.path());
        cmd.current_dir(dir).arg("run").assert().success()
    };
    app.child("src/main.c").assert(predicate::path::is_file());
    run(app.path()).stdout(predicate::str::contains("Hello from Cabin"));

    // Require the generated public header and the definition in the archive.
    let manifest = lib.child("cabin.toml");
    let mut body = fs::read_to_string(&manifest).unwrap();
    body.push_str(
        r#"
[target.consumer]
type = "executable"
sources = ["consumer.c"]
deps = ["atomic-fetch"]
"#,
    );
    manifest.write_str(&body).unwrap();
    lib.child("consumer.c")
        .write_str(
            r#"#ifndef __STDC_NO_ATOMICS__
#include <stdatomic.h>
#endif
#include <atomic-fetch/atomic-fetch.h>
int main(void) { return cabin_add_atomic_fetch(1, 2) == 3 ? 0 : 1; }
"#,
        )
        .unwrap();
    run(lib.path());
}

#[test]
fn scaffold_c_library_links_from_cpp() {
    require_c_and_cxx_build_tools();
    let root = TempDir::new().unwrap();
    cabin()
        .current_dir(root.path())
        .args(["new", "--c", "--lib", "calc"])
        .assert()
        .success()
        .stderr(predicate::str::contains("library").and(predicate::str::contains("calc")));
    root.child("cabin.toml")
        .write_str(
            r#"[package]
name = "consumer"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
calc = { path = "calc" }

[target.consumer]
type = "executable"
sources = ["main.cc"]
deps = ["calc"]
"#,
        )
        .unwrap();
    root.child("main.cc")
        .write_str(
            r#"#include <calc/calc.h>
int main() { return cabin_add_calc(1, 2) == 3 ? 0 : 1; }
"#,
        )
        .unwrap();
    cabin()
        .current_dir(root.path())
        .arg("run")
        .assert()
        .success();
}

#[test]
fn scaffold_c_rejects_modules_before_writing() {
    let dir = TempDir::new().unwrap();
    for args in [
        &["new", "hello", "--c", "--modules"][..],
        &["init", "--modules", "--c", "--lib"],
    ] {
        cabin()
            .current_dir(dir.path())
            .args(args)
            .assert()
            .failure()
            .stderr(predicate::str::contains("--c").and(predicate::str::contains("--modules")));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}

#[test]
fn scaffold_c_preserves_user_files() {
    for (kind, files) in [
        ("--bin", &["src/main.c", ".gitignore"][..]),
        ("--lib", &["include/demo/demo.h", "src/demo.c"]),
    ] {
        let dir = TempDir::new().unwrap();
        for path in files {
            dir.child(path).write_str("keep me").unwrap();
        }
        cabin()
            .current_dir(dir.path())
            .args(["init", "--c", kind, "--name", "demo"])
            .assert()
            .success();
        for path in files {
            dir.child(path).assert("keep me");
        }
    }
}

/// A C-only project builds and runs on the `PATH` of [`c_only_path`],
/// which holds no C++ compiler.
#[cfg(unix)]
#[test]
fn c_only_project_builds_and_runs_without_a_cxx_compiler() {
    assert!(
        ninja_available() && c_compiler_available(),
        "ninja and a C compiler are required for this test"
    );
    let bin = c_only_path();
    let dir = TempDir::new().unwrap();
    write_c_only_library(dir.path());
    cabin()
        .args(["run", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .env("PATH", bin.path())
        .assert()
        .success();
}

/// A define whose value has a space, embedded quotes, and backslashes
/// reaches a C and a C++ compile intact: through POSIX shell quoting
/// on other hosts, and through `windows_quote_arg` into the compiler a
/// Windows host selects, where two backslashes precede a quote inside
/// the argument (the 2N+1 case).
#[test]
fn a_define_with_spaces_quotes_and_backslashes_reaches_c_and_cxx_compiles_intact() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "quoting"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.c_app]
type = "executable"
sources = ["src/main.c"]
defines = ['SPACED="a b"', 'TRAILING="a b\\"', 'MIDDLE="c:\\x y"']

[target.cxx_app]
type = "executable"
sources = ["src/main.cc"]
defines = ['SPACED="a b"', 'TRAILING="a b\\"', 'MIDDLE="c:\\x y"']
"#,
        )
        .unwrap();
    let main = r#"#include <stdio.h>
int main(void) {
    printf("%s|%s|%s\n", SPACED, TRAILING, MIDDLE);
    return 0;
}
"#;
    dir.child("src/main.c").write_str(main).unwrap();
    dir.child("src/main.cc").write_str(main).unwrap();
    for bin in ["c_app", "cxx_app"] {
        cabin()
            .args(["run", "--bin", bin, "--manifest-path"])
            .arg(dir.path().join("cabin.toml"))
            .arg("--build-dir")
            .arg(dir.path().join("build"))
            .assert()
            .success()
            .stdout(predicate::str::contains("a b|a b\\|c:\\x y"));
    }
}

/// `cl` ends an argument in a response file at more spaces than on a
/// command line.
#[test]
fn directories_with_unicode_spaces_reach_a_long_compile() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let spaces = "\u{a0}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\
                  \u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}";
    let (mut include_dirs, mut includes) = (Vec::new(), Vec::new());
    for (i, space) in spaces.chars().enumerate() {
        let header = dir.child(format!("a{space}b/{i}.h"));
        header.write_str("\n").unwrap();
        include_dirs.push(format!("'a{space}b'"));
        includes.push(format!("#include \"{i}.h\"\n"));
    }
    // More than the 24 KiB from which `cl` gets a response file.
    let defines: Vec<String> = (0..500)
        .map(|i| format!("'A_DEFINE_THAT_MAKES_THE_COMMAND_LONG_ENOUGH_{i}=1'"))
        .collect();
    dir.child("cabin.toml")
        .write_str(&format!(
            r#"[package]
name = "spaces"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.spaces]
type = "library"
sources = ["one.c", "two.cc"]
include-dirs = [{}]
defines = [{}]
"#,
            include_dirs.join(","),
            defines.join(","),
        ))
        .unwrap();
    for source in ["one.c", "two.cc"] {
        dir.child(source).write_str(&includes.concat()).unwrap();
    }
    cabin()
        .args(["build", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success();
}

#[test]
fn build_mixed_project_uses_cxx_link_driver_when_any_object_is_cxx() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_mixed_library(dir.path());
    // Resolved C++ compiler path from metadata; the link edge's
    // program must equal it, which decouples the assertion from
    // how the host names its C++ driver (`c++` / `clang++` on
    // GNU hosts, `cl.exe` on MSVC where C and C++ share a
    // driver).
    let metadata = run_metadata(&dir.path().join("cabin.toml"));
    let cxx_path = metadata["toolchain"]["detected"]["cxx"]["path"]
        .as_str()
        .expect("metadata must report a resolved cxx path on this host");
    cabin()
        .args(["build", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success();
    let ninja = fs::read_to_string(dir.path().join("build/dev/build.ninja")).unwrap();
    assert!(
        ninja.contains("c_compile"),
        "expected a C compile edge for mixed package: {ninja}"
    );
    assert!(
        ninja.contains("cxx_compile"),
        "expected a C++ compile edge for mixed package: {ninja}"
    );
    let link_cmds = compile_command_lines_for_rule(&ninja, "link_executable");
    assert_eq!(link_cmds.len(), 1, "expected one link edge");
    assert_eq!(
        program_from_command(&link_cmds[0]),
        cxx_path,
        "mixed link must use the resolved C++ driver, got: {}",
        link_cmds[0]
    );
}

#[test]
fn link_driver_path_matches_resolved_cc_path_for_pure_c_target() {
    // Stricter than
    // `build_c_only_project_emits_c_compile_rule_and_c_link_driver`:
    // the link command's program must equal the resolved CC path
    // from `cabin metadata`, whatever the host names its C compiler.
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_c_only_library(dir.path());
    let metadata = run_metadata(&dir.path().join("cabin.toml"));
    // The resolved CC path lives under
    // `toolchain.detected.cc.path` - `toolchain.tools.cc`
    // carries the user-visible spec / source / kind, while
    // `toolchain.detected.cc.path` is the absolute path the
    // planner threads into the build graph.
    let cc_path = metadata["toolchain"]["detected"]["cc"]["path"]
        .as_str()
        .expect("metadata must report a resolved cc path on this host");
    cabin()
        .args(["build", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success();
    let ninja = fs::read_to_string(dir.path().join("build/dev/build.ninja")).unwrap();
    let link_cmds = compile_command_lines_for_rule(&ninja, "link_executable");
    assert_eq!(link_cmds.len(), 1, "expected one link edge");
    assert_eq!(
        program_from_command(&link_cmds[0]),
        cc_path,
        "pure-C target must link with the resolved C compiler, got: {}",
        link_cmds[0]
    );
}

#[cfg(target_os = "macos")]
#[test]
fn mixed_c_and_objective_c_and_cxx_call_foundation() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[profile]
frameworks = ["Foundation"]

[target.app]
type = "executable"
sources = ["main.c", "text.m", "text_cxx.mm"]
deps = ["counted"]

[target.counted]
type = "library"
sources = ["counted.c", "counted.m", "counted_cxx.mm"]
objc-arc = true
"#,
        )
        .unwrap();
    dir.child("main.c")
        .write_str(
            r"int length(void);
int cxx_length(void);
int counted(void);
int main(void) { return length() != 5 || cxx_length() != 5 || counted() != 3; }
",
        )
        .unwrap();
    dir.child("text.m")
        .write_str(
            r#"#import <Foundation/Foundation.h>
#if __has_feature(objc_arc)
#error "this target counts references by hand"
#endif
int length(void) { return (int)[@"Cabin" length]; }
"#,
        )
        .unwrap();
    dir.child("counted.c")
        .write_str(
            "int counted_objc(void);\nint counted_cxx(void);\n\
             int counted(void) { return counted_objc() + counted_cxx(); }\n",
        )
        .unwrap();
    for (file, function) in [
        ("counted.m", "int counted_objc(void) { return 1; }"),
        (
            "counted_cxx.mm",
            "extern \"C\" int counted_cxx(void) { return 2; }",
        ),
    ] {
        dir.child(file)
            .write_str(&format!(
                "#if !__has_feature(objc_arc)\n#error \"no reference counting\"\n#endif\n{function}\n"
            ))
            .unwrap();
    }
    dir.child("text_cxx.mm")
        .write_str(
            r#"#import <Foundation/Foundation.h>
#include <string>
extern "C" int cxx_length() { return (int)std::string([@"Cabin" UTF8String]).size(); }
"#,
        )
        .unwrap();
    for command in ["check", "run"] {
        cabin()
            .current_dir(dir.path())
            .arg(command)
            .assert()
            .success();
    }
}

/// Nothing refers to a category by symbol, so a program finds the methods
/// of one in a static library only if its link loads the object that holds
/// it: here in a program two archives away, and in a shared library.
#[cfg(target_os = "macos")]
#[test]
fn categories_in_a_static_library_reach_the_program() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    for (path, text) in [
        (
            "cabin.toml",
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"

[profile]
frameworks = ["Foundation"]

[target.words]
type = "library"
sources = ["category.m"]

[target.count]
type = "library"
sources = ["count.m"]
deps = ["words"]

[target.shared]
type = "shared-library"
sources = ["shared.c"]
deps = ["count"]

[target.app]
type = "executable"
sources = ["main.c"]
deps = ["count"]

[target.through-shared]
type = "executable"
sources = ["through_shared.c"]
deps = ["shared"]
"#,
        ),
        (
            "category.m",
            r#"#import <Foundation/Foundation.h>
@interface NSString (Words)
- (int)countWords;
@end
@implementation NSString (Words)
- (int)countWords { return (int)[[self componentsSeparatedByString:@" "] count]; }
@end
"#,
        ),
        (
            "count.m",
            r#"#import <Foundation/Foundation.h>
@interface NSString (Words)
- (int)countWords;
@end
int count(void) { return [@"one two three" countWords]; }
"#,
        ),
        (
            "main.c",
            "int count(void);\nint main(void) { return count() != 3; }\n",
        ),
        (
            "shared.c",
            "int count(void);\nint shared_count(void) { return count(); }\n",
        ),
        (
            "through_shared.c",
            "int shared_count(void);\nint main(void) { return shared_count() != 3; }\n",
        ),
    ] {
        dir.child(path).write_str(text).unwrap();
    }
    for program in ["app", "through-shared"] {
        cabin()
            .current_dir(dir.path())
            .args(["run", "--bin", program])
            .assert()
            .success();
    }
}

/// Without the framework, a program that names it in `weak-frameworks`
/// starts and one that names it in `frameworks` does not.  Only that key
/// differs between the builds, so each has to link again.
#[cfg(target_os = "macos")]
#[test]
fn a_program_starts_without_its_weak_frameworks() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let framework = dir.child("Extra.framework");
    let library = framework.child("Extra");
    dir.child("extra.c")
        .write_str("int extra(void) { return 7; }\n")
        .unwrap();
    framework.create_dir_all().unwrap();
    let compiled = std::process::Command::new("cc")
        .args(["-dynamiclib", "extra.c", "-install_name"])
        .arg(library.path())
        .arg("-o")
        .arg(library.path())
        .current_dir(dir.path())
        .status();
    assert!(compiled.unwrap().success());
    dir.child("main.c")
        .write_str(
            r"int extra(void);
int main(int argc, char **argv) {
    (void)argv;
    return argc > 1 ? extra() : 0;
}
",
        )
        .unwrap();

    for (key, starts) in [
        ("frameworks", false),
        ("weak-frameworks", true),
        ("frameworks", false),
    ] {
        dir.child("cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"

[profile]
{key} = ["Extra"]
ldflags = ["-F{}"]

[target.app]
type = "executable"
sources = ["main.c"]
"#,
                dir.path().display()
            ))
            .unwrap();
        cabin()
            .current_dir(dir.path())
            .args(["build", "--build-dir", "build"])
            .assert()
            .success();
        let program = dir.child("build/dev/packages/app/app");
        let run = |arguments: &[&str]| {
            let mut command = std::process::Command::new(program.path());
            command.args(arguments).output().unwrap().status
        };
        assert_eq!(run(&["call"]).code(), Some(7), "{key}");
        let away = dir.path().join("away");
        fs::rename(framework.path(), &away).unwrap();
        assert_eq!(run(&[]).success(), starts, "{key}");
        fs::rename(&away, framework.path()).unwrap();
    }
}

#[test]
fn cabin_test_runs_pure_c_test_executable() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "cdemo"
version = "0.1.0"
c-standard = "c11"

[target.cdemo]
type = "library"
sources = ["src/lib.c"]
include-dirs = ["include"]

[target.cdemo_test]
type = "test"
sources = ["tests/lib_test.c"]
deps = ["cdemo"]
"#,
        )
        .unwrap();
    dir.child("include/cdemo.h")
        .write_str("#pragma once\nint cdemo(void);\n")
        .unwrap();
    dir.child("src/lib.c")
        .write_str("#include \"cdemo.h\"\nint cdemo(void) { return 9; }\n")
        .unwrap();
    dir.child("tests/lib_test.c")
        .write_str("#include \"cdemo.h\"\nint main(void) { return cdemo() == 9 ? 0 : 1; }\n")
        .unwrap();
    let assertion = cabin()
        .args(["test", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    assert!(
        stdout.contains("test cdemo:cdemo_test ... ok"),
        "expected passing C test, got: {stdout}"
    );
}

#[test]
fn unrecognized_source_extension_is_rejected() {
    // Cabin rejects an unrecognized source extension during
    // build planning, before any compile is invoked.
    // Toolchain validation does run before the planner,
    // though, so a C++ compiler must be present on PATH.
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "broken"
version = "0.1.0"

[target.broken]
type = "library"
sources = ["src/file.txt"]
"#,
        )
        .unwrap();
    dir.child("src/file.txt")
        .write_str("not a source\n")
        .unwrap();
    let assertion = cabin()
        .args(["build", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("unrecognized extension"),
        "expected explicit extension diagnostic, got: {stderr}"
    );
    assert!(
        stderr.contains(".c") && stderr.contains(".cc"),
        "diagnostic should list supported extensions, got: {stderr}"
    );
}

#[test]
fn cflags_and_cxxflags_do_not_leak_across_languages() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "splitflags"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[profile]
cflags = ["-DCABIN_TEST_C_FLAG=1"]
cxxflags = ["-DCABIN_TEST_CXX_FLAG=1"]

[target.splitflags]
type = "library"
sources = ["src/c_part.c", "src/cpp_part.cc"]
"#,
        )
        .unwrap();
    dir.child("src/c_part.c")
        .write_str("int c_part_value(void) { return 0; }\n")
        .unwrap();
    dir.child("src/cpp_part.cc")
        .write_str("int cpp_part_value() { return 0; }\n")
        .unwrap();
    cabin()
        .args(["build", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success();
    let ninja = fs::read_to_string(dir.path().join("build/dev/build.ninja")).unwrap();
    let c_compile_lines = compile_command_lines_for_rule(&ninja, "c_compile");
    let cxx_compile_lines = compile_command_lines_for_rule(&ninja, "cxx_compile");
    assert!(
        !c_compile_lines.is_empty(),
        "expected at least one c_compile edge: {ninja}"
    );
    assert!(
        !cxx_compile_lines.is_empty(),
        "expected at least one cxx_compile edge: {ninja}"
    );
    for line in &c_compile_lines {
        assert!(
            line.contains("-DCABIN_TEST_C_FLAG=1"),
            "C compile must include the C-only define, got: {line}"
        );
        assert!(
            !line.contains("-DCABIN_TEST_CXX_FLAG=1"),
            "C-only define must NOT leak into the C++ compile, got: {line}"
        );
    }
    for line in &cxx_compile_lines {
        assert!(
            line.contains("-DCABIN_TEST_CXX_FLAG=1"),
            "C++ compile must include the C++-only define, got: {line}"
        );
        assert!(
            !line.contains("-DCABIN_TEST_C_FLAG=1"),
            "C++-only define must NOT leak into the C compile, got: {line}"
        );
    }
}

#[test]
fn cabin_test_runs_cpp_test_depending_on_c_library() {
    // A C++ test target consumes a pure-C library through the
    // ordinary `[target.X].deps` mechanism.  The build planner
    // must compile each source through its language-appropriate
    // driver and link the test executable through the C++
    // driver.
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "interop"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.clib]
type = "library"
sources = ["src/clib.c"]
include-dirs = ["include"]

[target.cpp_test]
type = "test"
sources = ["tests/clib_test.cc"]
deps = ["clib"]
"#,
        )
        .unwrap();
    dir.child("include/clib.h")
        .write_str(
            r#"#pragma once
#ifdef __cplusplus
extern "C" {
#endif
int c_value(void);
#ifdef __cplusplus
}
#endif
"#,
        )
        .unwrap();
    dir.child("src/clib.c")
        .write_str("#include \"clib.h\"\nint c_value(void) { return 99; }\n")
        .unwrap();
    dir.child("tests/clib_test.cc")
        .write_str("#include \"clib.h\"\nint main() { return c_value() == 99 ? 0 : 1; }\n")
        .unwrap();
    // Resolved C++ compiler path; the link edge's program must
    // equal it.  Decouples the assertion from the host's C++
    // driver naming (`c++` / `clang++` on GNU, `cl.exe` on
    // MSVC).
    let metadata = run_metadata(&dir.path().join("cabin.toml"));
    let cxx_path = metadata["toolchain"]["detected"]["cxx"]["path"]
        .as_str()
        .expect("metadata must report a resolved cxx path on this host")
        .to_owned();
    let assertion = cabin()
        .args(["test", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    assert!(
        stdout.contains("test interop:cpp_test ... ok"),
        "expected passing C++ test that consumes a C library, got: {stdout}"
    );
    let ninja = fs::read_to_string(dir.path().join("build/dev/build.ninja")).unwrap();
    let c_compile_lines = compile_command_lines_for_rule(&ninja, "c_compile");
    let cxx_compile_lines = compile_command_lines_for_rule(&ninja, "cxx_compile");
    assert!(!c_compile_lines.is_empty(), "expected C compile edge");
    assert!(!cxx_compile_lines.is_empty(), "expected C++ compile edge");
    let link_cmds = compile_command_lines_for_rule(&ninja, "link_executable");
    assert_eq!(link_cmds.len(), 1, "expected one link edge");
    assert_eq!(
        program_from_command(&link_cmds[0]),
        cxx_path,
        "C++ test target must link with the resolved C++ driver, got: {}",
        link_cmds[0]
    );
}

#[test]
fn executable_takes_main_from_a_c_library() {
    // link.exe infers the subsystem before it searches archives, and
    // nothing else pulls in the member defining `main`, so on MSVC this
    // link fails with LNK1561 unless the link names `/SUBSYSTEM:CONSOLE`.
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "entry"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.entry]
type = "library"
sources = ["src/entry.c"]

[target.app]
type = "executable"
sources = ["src/app.cc"]
deps = ["entry"]
"#,
        )
        .unwrap();
    dir.child("src/entry.c")
        .write_str(
            r#"#include <stdio.h>
int app_value(void);
int main(void) { printf("app %d\n", app_value()); return 0; }
"#,
        )
        .unwrap();
    dir.child("src/app.cc")
        .write_str("extern \"C\" int app_value() { return 42; }\n")
        .unwrap();
    let assertion = cabin()
        .args(["run", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    assert!(stdout.contains("app 42"), "stdout = {stdout}");
}

#[test]
fn cabin_test_runs_mixed_c_and_cpp_tests_in_deterministic_order() {
    // `zz_cpp_test` is declared first; results must follow
    // `(package, target)` ascending order, not declaration order.
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "mixedtests"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.zz_cpp_test]
type = "test"
sources = ["tests/zz_cpp.cc"]

[target.aa_c_test]
type = "test"
sources = ["tests/aa_c.c"]
"#,
        )
        .unwrap();
    dir.child("tests/zz_cpp.cc")
        .write_str("int main() { return 0; }\n")
        .unwrap();
    dir.child("tests/aa_c.c")
        .write_str("int main(void) { return 0; }\n")
        .unwrap();
    let assertion = cabin()
        .args(["test", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let aa_pos = stdout
        .find("test mixedtests:aa_c_test ... ok")
        .expect("aa_c_test result must be present");
    let zz_pos = stdout
        .find("test mixedtests:zz_cpp_test ... ok")
        .expect("zz_cpp_test result must be present");
    assert!(
        aa_pos < zz_pos,
        "tests must run in (package, target) ascending order regardless of language; got: {stdout}"
    );
}

#[test]
fn missing_c_compiler_yields_actionable_diagnostic() {
    // This test points `--cc` at a path that does not exist so
    // we can observe the user-visible diagnostic without
    // depending on the host's `cc` / `clang` / `gcc` PATH state.
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "needscc"
version = "0.1.0"
c-standard = "c11"

[target.needscc]
type = "library"
sources = ["src/lib.c"]
"#,
        )
        .unwrap();
    dir.child("src/lib.c")
        .write_str("int needscc_value(void) { return 0; }\n")
        .unwrap();
    let missing_cc = dir.path().join("missing-cc");
    let assertion = cabin()
        .args(["build", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .arg("--cc")
        .arg(&missing_cc)
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("C compiler") || stderr.contains("`cc`"),
        "expected error to mention the C compiler, got: {stderr}"
    );
}

/// Return the `command = ...` lines for every Ninja edge
/// whose rule equals `rule_name`.  Anchoring on the rule
/// name decouples assertions from incidental command-line
/// content (standard flag, optimization level, etc.).
fn compile_command_lines_for_rule(ninja: &str, rule_name: &str) -> Vec<String> {
    let needle = format!(": {rule_name} ");
    let mut out: Vec<String> = Vec::new();
    let mut lines = ninja.lines();
    while let Some(line) = lines.next() {
        if !line.starts_with("build ") || !line.contains(&needle) {
            continue;
        }
        // Scan the edge's indented variable lines for `command`; a
        // blank line ends the edge, so a command is never taken from
        // a later edge.
        for inner in lines.by_ref() {
            if inner.is_empty() {
                break;
            }
            if let Some(rest) = inner.strip_prefix("  command = ") {
                out.push(rest.to_owned());
                break;
            }
        }
    }
    out
}

#[test]
fn c_registry_dep_headers_are_system_includes() {
    // The C counterpart of `build_links_against_registry_package` in
    // `artifact_fetch.rs`: on the `c_compile` edge of a C app, the
    // extracted include dir of a C registry library is a system include
    // dir, and the library's own compile keeps it as a plain one.
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"

[dependencies]
cgreet = ">=1.0.0 <2.0.0"

[target.app]
type = "executable"
sources = ["src/main.c"]
deps = ["cgreet"]
"#,
        )
        .unwrap();
    dir.child("app/src/main.c")
        .write_str("#include \"cgreet.h\"\nint main(void) { return cgreet() == 7 ? 0 : 1; }\n")
        .unwrap();

    let archive = dir.path().join("index/archives/cgreet-1.0.0.zip");
    let hex = make_archive(
        &archive,
        &[
            (
                "cabin.toml",
                r#"[package]
name = "cgreet"
version = "1.0.0"
c-standard = "c11"

[target.cgreet]
type = "library"
sources = ["src/cgreet.c"]
include-dirs = ["include"]
"#,
            ),
            ("include/cgreet.h", "#pragma once\nint cgreet(void);\n"),
            (
                "src/cgreet.c",
                "#include \"cgreet.h\"\nint cgreet(void) { return 7; }\n",
            ),
        ],
    );
    write_index_entry(
        &dir.path().join("index"),
        "cgreet",
        "1.0.0",
        "{}",
        &hex,
        "archives/cgreet-1.0.0.zip",
    );

    let build_dir = dir.path().join("build");
    cabin()
        .args(["build", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .arg("--cache-dir")
        .arg(dir.path().join("cache"))
        .arg("--build-dir")
        .arg(&build_dir)
        .assert()
        .success();

    let ninja = fs::read_to_string(build_dir.join("dev/build.ninja")).unwrap();
    let c_compile_lines = compile_command_lines_for_rule(&ninja, "c_compile");
    // The Windows runner builds through the MSVC dialect, which
    // spells the system bucket `/external:I` instead of `-isystem`.
    let system_flag = if cfg!(windows) {
        "/external:I"
    } else {
        "-isystem"
    };
    let app_line = c_compile_lines
        .iter()
        .find(|l| l.replace('\\', "/").contains("/app/"))
        .expect("app c_compile edge present");
    assert!(
        app_line.contains(system_flag),
        "C consumer compile must mark the registry include dir as a system include: {app_line}"
    );
    let dep_line = c_compile_lines
        .iter()
        .find(|l| l.replace('\\', "/").contains("/cgreet/"))
        .expect("cgreet c_compile edge present");
    assert!(
        !dep_line.contains(system_flag),
        "the registry package's own compile keeps plain user includes: {dep_line}"
    );
}
