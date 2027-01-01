//! Sources of one file name under `-save-temps`, whose kept files a
//! compiler can name alike.

use super::build_gc::dir_files;
use super::cxx_modules::{module_cabin, module_compilers};
use super::*;
use cabin_core::{CompilerKind, parse_cxx_version_output};

/// What only the source at `path` declares.
fn declaration(path: &str) -> String {
    format!("int {};\n", path.replace(['/', '.'], "_"))
}

fn project(sources: &[&str]) -> TempDir {
    let dir = TempDir::new().unwrap();
    let manifest = format!(
        r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.app]
type = "library"
sources = {sources:?}
"#
    );
    write(dir.path(), "cabin.toml", &manifest);
    for path in sources {
        write(dir.path(), path, &declaration(path));
    }
    dir
}

/// `cabin` in `dir` with a compiler whose version is `version` and a
/// Ninja that only writes its arguments to the file.
#[cfg(unix)]
fn planning(dir: &TempDir, version: &str) -> (Command, PathBuf) {
    let compiler = fake_tool_with_output(dir.path(), "compiler", version, "", 0);
    let record = dir.path().join("ninja.log");
    let mut cabin = cabin();
    cabin
        .current_dir(dir.path())
        .env("NINJA", workspace_test_bin("cabin-ninja-fake-ninja"))
        .env("CABIN_FAKE_NINJA_RECORD", &record)
        .env("CC", &compiler)
        .env("CXX", &compiler);
    (cabin, record)
}

/// From version 11 on, GCC takes names for the kept files.  Another
/// compiler gets one job if two of its compiles would name them alike.
#[cfg(unix)]
#[test]
fn only_compiles_that_share_kept_files_run_one_at_a_time() {
    let clang = "clang version 17.0.6";
    let (gcc10, gcc11) = ("g++ (GCC) 10.2.1", "g++ (GCC) 11.1.0");
    let one_name = &["one/foo.c", "two/Foo.cc"][..];
    let one_place = &["one/foo.c", "one/foo.cc"][..];
    let no_clash = &["one/foo.c", "one/bar.c", "two/baz.cc"][..];
    for (version, command, flag, sources, jobs) in [
        (gcc11, "check", "-save-temps", one_place, "-j4"),
        (gcc11, "build", "-save-temps=cwd", one_name, "-j4"),
        (gcc10, "check", "-save-temps", one_name, "-j1"),
        (gcc10, "build", "-save-temps=obj", one_name, "-j4"),
        (clang, "check", "--save-temps=obj", one_name, "-j1"),
        (clang, "build", "--save-temps", one_name, "-j1"),
        (clang, "build", "-save-temps=obj", one_name, "-j4"),
        (clang, "build", "-save-temps=obj", one_place, "-j1"),
        (clang, "build", "-save-temps", no_clash, "-j4"),
        (clang, "build", "-I/x-save-temps/y", one_name, "-j4"),
    ] {
        let dir = project(sources);
        let (mut cabin, record) = planning(&dir, version);
        cabin
            .env("CPPFLAGS", flag)
            .args([command, "-j", "4"])
            .assert()
            .success();
        let case = format!("{command} {sources:?} with {version} and {flag}");
        let argv = fs::read_to_string(&record).unwrap();
        assert_eq!(argv.lines().count(), 1, "{case}");
        assert_eq!(argv.split('\u{001f}').next(), Some(jobs), "{case}");
        let output = dir.path().join("build/dev");
        let ninja = fs::read_to_string(output.join("build.ninja")).unwrap();
        assert_eq!(ninja.contains("-dumpbase"), version == gcc11, "{case}");
        // Clang's tools read the database, and Clang refuses the option.
        let database = fs::read_to_string(output.join("compile_commands.json")).unwrap();
        assert!(!database.contains("-dumpbase"), "{case}");
    }
}

/// A flag that only the compiler sees counts for the job count too.
#[cfg(unix)]
#[test]
fn a_flag_in_a_response_file_keeps_parallel_compiles_apart() {
    let gcc = ("g++ (GCC) 10.2.1", "COLLECT_GCC_OPTIONS='-save-temps'");
    let clang = (
        "clang version 17.0.6",
        r#" "clang" "-cc1" "-save-temps=cwd""#,
    );
    for ((version, options), file) in [
        (gcc, "@flags.rsp"),
        (clang, "@flags.rsp"),
        (clang, "--config=flags.cfg"),
    ] {
        let dir = project(&["one/foo.c", "two/Foo.cc"]);
        let (mut cabin, record) = planning(&dir, version);
        fake_tool_with_output(dir.path(), "compiler", version, options, 0);
        cabin
            .env("CPPFLAGS", file)
            .args(["check", "-j", "4"])
            .assert()
            .success();
        let argv = fs::read_to_string(&record).unwrap();
        assert_eq!(
            argv.split('\u{001f}').next(),
            Some("-j1"),
            "{version} {file}"
        );
    }
}

/// Clang has no assembler for an object with these flags, but checks the
/// two sources, whose kept files share a name.
#[cfg(unix)]
#[test]
fn a_flag_in_a_response_file_counts_for_a_check_that_could_not_be_built() {
    if !command_exists("clang") {
        return;
    }
    let dir = project(&["one/foo.c", "two/foo.c"]);
    let options = "--target=x86_64-pc-windows-msvc -fno-integrated-as -save-temps";
    write(dir.path(), "flags.rsp", options);
    let (mut cabin, record) = planning(&dir, "");
    cabin
        .env("CC", "clang")
        .env("CXX", "clang")
        .env("CFLAGS", "@../../flags.rsp")
        .args(["check", "-j", "4"])
        .assert()
        .success();
    let argv = fs::read_to_string(&record).unwrap();
    assert_eq!(argv.split('\u{001f}').next(), Some("-j1"));
}

/// A compiler that answers `--version` and then cannot be started, like
/// one whose command is too long for the system once it has the flags.
#[cfg(unix)]
#[test]
fn flags_in_a_file_that_the_compiler_cannot_list_end_the_command() {
    let dir = project(&["foo.c"]);
    let (mut cabin, record) = planning(&dir, "");
    for (variable, name) in [("CC", "cc-once"), ("CXX", "cxx-once")] {
        let once = dir.path().join(name);
        write_executable(
            &once,
            r#"#!/bin/sh
echo "clang version 21.1.8"
rm -f "$0"
"#,
        );
        cabin.env(variable, once);
    }
    cabin
        .env("CFLAGS", "@flags.rsp")
        .arg("check")
        .assert()
        .failure()
        .stderr(predicate::str::contains("move them into that file"));
    assert!(!record.exists());
}

/// Clang replaces or deletes the file that some options name even when it
/// only lists what it would run.  A build with nothing to do must leave it.
#[cfg(unix)]
#[test]
fn asking_clang_for_its_options_changes_no_file() {
    require_c_and_cxx_build_tools();
    if !command_exists("clang") {
        return;
    }
    let dir = project(&["foo.c"]);
    let options = "-MJ ../../commands.json --serialize-diagnostics ../../foo.dia";
    write(dir.path(), "flags.rsp", options);
    let build = || {
        let mut build = cabin();
        build
            .arg("build")
            .env("CC", "clang")
            .env("CFLAGS", "@../../flags.rsp")
            .current_dir(&dir);
        build.assert().success();
    };
    build();
    let files = ["commands.json", "foo.dia"].map(|file| dir.path().join(file));
    for file in &files {
        assert!(file.exists(), "{}", file.display());
        fs::write(file, "kept").unwrap();
    }
    build();
    for file in &files {
        assert_eq!(fs::read_to_string(file).unwrap(), "kept");
    }
}

/// A header precompiled with the flag has lost its macros, and the
/// compiler may not say so.  A check reads the header itself.
#[cfg(unix)]
#[test]
fn no_header_is_precompiled_without_its_macros() {
    let (gcc, clang) = ("g++ (GCC) 15.2.0", "clang version 21.1.8");
    for (version, language, flag, args, refused) in [
        (gcc, "c", "-save-temps", &["build"][..], true),
        (gcc, "cxx", "-save-temps=obj", &["build"], true),
        (clang, "c", "-save-temps=cwd", &["build"], true),
        (clang, "cxx", "-save-temps", &["build"], true),
        (clang, "cxx", "-save-temps", &["check"], false),
        (clang, "cxx", "-save-temps", &["build", "--no-pch"], false),
        (clang, "cxx", "-g", &["build"], false),
    ] {
        let dir = project(&["foo.c", "bar.cc"]);
        let manifest = fs::read_to_string(dir.path().join("cabin.toml")).unwrap();
        let manifest = format!("{manifest}{language}-pch = \"prefix.h\"\n");
        write(dir.path(), "cabin.toml", &manifest);
        write(dir.path(), "prefix.h", "#define PREFIX\n");
        let (mut cabin, record) = planning(&dir, version);
        let assert = cabin.env("CPPFLAGS", flag).args(args).assert();
        let case = format!("{args:?} of {language} with {version} and {flag}");
        assert_eq!(assert.get_output().status.success(), !refused, "{case}");
        // A refused command does not start Ninja, so nothing compiles.
        assert_eq!(record.exists(), !refused, "{case}");
        if refused {
            let named = predicate::str::contains(format!("with `{flag}`"));
            assert.stderr(named.and(predicate::str::contains("prefix.h")));
        }
    }
}

/// A check builds the tools of a build script.  Before it compiles the
/// script, it refuses a precompiled header of a tool that would lose its
/// macros, or that stands beside a header that a flag forces.  It also
/// sees a flag that only the build machine's compiler reads from a file.
#[cfg(unix)]
#[test]
fn no_tool_of_a_build_script_is_compiled_without_its_macros() {
    let dir = project(&["foo.c"]);
    let manifest = fs::read_to_string(dir.path().join("cabin.toml")).unwrap();
    let manifest = format!("{manifest}\n[build-dependencies]\ntool = {{ path = \"tool\" }}\n");
    write(dir.path(), "cabin.toml", &manifest);
    write(dir.path(), "build.c", "int main(void) { return 0; }\n");
    let tool = r#"[package]
name = "tool"
version = "0.1.0"
c-standard = "c11"

[target.tool]
type = "executable"
sources = ["tool.c"]
c-pch = "prefix.h"

[PROFILE]
cflags = ["FLAG"]
"#;
    let other = if cfg!(target_arch = "riscv64") {
        "aarch64"
    } else {
        "riscv64"
    };
    let not_other = format!(r#"target.'cfg(not(arch = "{other}"))'.profile"#);
    write(dir.path(), "tool/tool.c", "int main(void) { return 0; }\n");
    write(dir.path(), "tool/prefix.h", "#define PREFIX\n");
    let (gcc, clang) = ("gcc (GCC) 15.2.0", "clang version 21.1.8");
    let triple = format!("{other}-unknown-linux-gnu");
    let cross = &["--target", &triple][..];
    for (version, profile, flag, options, args) in [
        (gcc, "profile", "-save-temps", "", &[][..]),
        (
            clang,
            &*not_other,
            "@tool.rsp",
            r#" "clang" "-cc1" "-save-temps=cwd""#,
            cross,
        ),
        (
            clang,
            &*not_other,
            "@tool.rsp",
            r#" "clang" "-cc1" "-include" "early.h""#,
            cross,
        ),
    ] {
        let tool = tool.replace("PROFILE", profile).replace("FLAG", flag);
        write(dir.path(), "tool/cabin.toml", &tool);
        let (mut cabin, record) = planning(&dir, version);
        let host = fake_tool_with_output(dir.path(), "host", version, options, 0);
        cabin.env("HOST_CC", &host).env("HOST_CXX", &host);
        let refused = cabin.arg("check").args(args).assert().failure();
        refused.stderr(predicate::str::contains("prefix.h"));
        assert!(!record.exists(), "{flag}");
    }
}

/// Text of each kept file below `dir`.
fn kept(dir: &Path) -> Vec<String> {
    let kept = |path: &PathBuf| {
        path.extension()
            .is_some_and(|ext| ext == "i" || ext == "ii")
    };
    let files = dir_files(dir).into_iter().filter(kept);
    files
        .map(|path| fs::read_to_string(path).unwrap())
        .collect()
}

/// If sources of one name shared a kept file, a compile could read back
/// the source of another.  An invalid source could then pass its check
/// and leave a stamp.
#[test]
fn each_gcc_compile_keeps_its_own_files() {
    require_c_and_cxx_build_tools();
    for driver in ["gcc", "g++"] {
        let banner = Command::new(driver).arg("--version").output();
        let banner = banner.map_or_else(|_| Vec::new(), |output| output.stdout);
        let compiler = parse_cxx_version_output(&String::from_utf8_lossy(&banner));
        if compiler.kind != CompilerKind::Gcc || compiler.version.is_none_or(|v| v.major < 11) {
            eprintln!("skipping: {driver} is not GCC 11+");
            return;
        }
    }
    let sources = ["one/foo.c", "two/foo.c", "one/foo.cc", "two/foo.cc"];
    // The build directory for a `--target` is two levels deeper.
    let in_file = if cfg!(windows) {
        "@../../../../flags.rsp"
    } else {
        "@../../flags.rsp"
    };
    for flag in ["-save-temps", "-save-temps=cwd", "-save-temps=obj", in_file] {
        let dir = project(&sources);
        write(dir.path(), "flags.rsp", "-save-temps");
        let app = |command: &str| {
            let mut cabin = cabin();
            cabin.current_dir(dir.path()).args([command, "-j", "4"]);
            if cfg!(windows) {
                cabin.args(["--target", "x86_64-w64-mingw32"]);
            }
            let cabin = cabin.env("CC", "gcc").env("CXX", "g++");
            cabin.env("CPPFLAGS", flag).assert()
        };
        // The check leaves what the build kept as it is.
        for (command, files) in [("build", 1), ("check", 2)] {
            app(command).success();
            let texts = kept(&dir.path().join("build"));
            for path in sources {
                let line = declaration(path);
                let holders = texts.iter().filter(|text| text.contains(line.trim_end()));
                assert_eq!(holders.count(), files, "{command} {flag}: files of {path}");
            }
        }
        for language in ["c", "cc"] {
            // Both compile again, and the error is in what they read back.
            write(dir.path(), &format!("one/foo.{language}"), "int valid;\n");
            let invalid = format!("two/foo.{language}");
            write(dir.path(), &invalid, "int invalid = ;\n");
            for _ in 0..2 {
                let failed = app("check").failure();
                failed.stderr(predicate::str::contains("int invalid = ;"));
            }
            write(dir.path(), &invalid, "int fixed;\n");
            app("check").success();
        }
    }
}

/// From this version on, Clang takes the import of a header unit from the
/// text that it keeps of the importer.
const UNITS_FROM_KEPT_TEXT: u32 = 20;

fn clang_major(clang: &str) -> u32 {
    let banner = Command::new(clang).arg("--version").output().unwrap();
    let compiler = parse_cxx_version_output(&String::from_utf8_lossy(&banner.stdout));
    compiler.version.map_or(0, |version| version.major)
}

/// Cabin leaves `-save-temps` out when it compiles a header unit with
/// Clang, but cannot take it out of a file that Clang reads.  The same
/// holds for a program that a build script gets as a tool.
#[test]
fn a_header_unit_is_refused_only_with_the_flag_in_a_file() {
    require_cxx_build_tools();
    let is_clang = |[_, cxx]: &[&str; 2]| cxx.starts_with("clang");
    for [_, cxx] in module_compilers().into_iter().filter(is_clang) {
        if clang_major(cxx) < 18 {
            eprintln!("skipping: Cabin builds no header units with this {cxx}");
            continue;
        }
        let dir = TempDir::new().unwrap();
        let manifest = r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++20"

[target.app]
type = "executable"
sources = ["main.cc"]
header-units = { "main.cc" = ["unit.h"] }

[profile]
cxxflags = ["@../../flags.rsp"]
"#;
        write(dir.path(), "cabin.toml", manifest);
        let unit = r"#pragma once
inline int zero() { return 0; }
";
        write(dir.path(), "unit.h", unit);
        let main = r#"import "unit.h";
#include "unit.h"
int main() { return zero(); }
"#;
        write(dir.path(), "main.cc", main);
        let user = r#"[package]
name = "user"
version = "0.1.0"
cxx-standard = "c++20"

[build-dependencies]
app = { path = ".." }

[target.user]
type = "library"
sources = ["user.cc"]
"#;
        write(dir.path(), "user/cabin.toml", user);
        write(dir.path(), "user/user.cc", "int user() { return 0; }\n");
        write(dir.path(), "user/build.cpp", "int main() { return 0; }\n");
        let cabin = |package: &str, command: &str, flags: &str, in_file: &str| {
            let package = dir.path().join(package);
            write(&package, "flags.rsp", in_file);
            let mut cabin = module_cabin(cxx);
            cabin.current_dir(package).arg(command).env("CXX", cxx);
            cabin.env("CXXFLAGS", flags).assert()
        };
        for (package, command, flags, in_file) in [
            (".", "run", "", "-save-temps"),
            (".", "run", "-save-temps", "-save-temps=obj"),
            ("user", "check", "", "-save-temps"),
        ] {
            let refusal = predicate::str::contains("Clang reads `-save-temps` from a file");
            let refused = cabin(package, command, flags, in_file).failure();
            refused.stderr(refusal);
        }
        cabin(".", "run", "", "-DHIDDEN").success();
        cabin("user", "check", "", "-DHIDDEN").success();
        if clang_major(cxx) >= UNITS_FROM_KEPT_TEXT {
            cabin(".", "run", "-save-temps", "-DHIDDEN").success();
        }
    }
}

/// What Clang compiles from a module interface or a header unit refers to
/// the text it was compiled from.  With one kept file for two of them, a
/// source of the first could get lines of the second.
#[test]
fn clang_importers_read_the_text_of_their_own_interface() {
    require_cxx_build_tools();
    let is_clang = |[_, cxx]: &[&str; 2]| cxx.starts_with("clang");
    for [_, cxx] in module_compilers().into_iter().filter(is_clang) {
        let units = clang_major(cxx) >= UNITS_FROM_KEPT_TEXT;
        let dir = TempDir::new().unwrap();
        let targets = [("one", 1), ("two", 4)].map(|(name, blank)| {
            let (before, after) = ("\n".repeat(blank), "\n".repeat(8 - blank));
            let line = format!("line_{name}(T) {{ return __builtin_LINE(); }}");
            let module = format!(
                "export module {name};\n{before}export template <class T> int {line}\n{after}"
            );
            write(dir.path(), &format!("{name}/calc.cppm"), &module);
            let unit = format!("#pragma once\n{before}template <class T> int unit_{line}\n{after}");
            write(dir.path(), &format!("{name}/unit.h"), &unit);
            // The text kept of a header has lost its `#pragma once`.
            let (import, call, table) = if units {
                (
                    "import \"unit.h\";\n#include \"unit.h\"",
                    format!("unit_line_{name}(0)"),
                    format!(r#"header-units = {{ "{name}/main.cc" = ["{name}/unit.h"] }}"#),
                )
            } else {
                ("", format!("line_{name}(0)"), String::new())
            };
            let main = format!(
                r#"import {name};
{import}
extern "C" int printf(const char *, ...);
int main() {{ printf("%d %d", line_{name}(0), {call}); }}
"#
            );
            write(dir.path(), &format!("{name}/main.cc"), &main);
            format!(
                r#"
[target.{name}]
type = "executable"
sources = ["{name}/main.cc", "{name}/calc.cppm"]
{table}
"#
            )
        });
        let package = r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++20"
"#;
        let manifest = format!("{package}{}", targets.concat());
        write(dir.path(), "cabin.toml", &manifest);
        let app = |args: &[&str]| {
            let mut cabin = module_cabin(cxx);
            cabin.current_dir(dir.path()).args(args).env("CXX", cxx);
            cabin.env("CXXFLAGS", "-save-temps").assert().success()
        };
        let note = predicate::str::contains("header units without `-save-temps`");
        let built = app(&["build", "--bin", "one"]);
        built.stderr(note.count(usize::from(units)));
        app(&["build", "--bin", "two"]);
        // Only the importer compiles again.
        let main = fs::read_to_string(dir.path().join("one/main.cc")).unwrap();
        assert!(main.contains("%d %d"));
        write(dir.path(), "one/main.cc", &main.replace("%d %d", "%d, %d"));
        app(&["run", "--bin", "one"]).stdout("3, 3");
    }
}
