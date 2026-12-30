//! Sources of one file name under `-save-temps`, whose kept files a
//! compiler can name alike.

use super::build_gc::{dir_files, write};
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

/// GCC takes names for those files from version 11 on.  Another compiler
/// gets one job if two of its compiles would name them alike.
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

/// A header precompiled with the flag has lost its macros, and no
/// compiler says so.  A check reads the header itself.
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
        // Nothing compiles, and Ninja finds no stamp to go by.
        assert_eq!(record.exists(), !refused, "{case}");
        if refused {
            let named = predicate::str::contains(format!("with `{flag}`"));
            assert.stderr(named.and(predicate::str::contains("prefix.h")));
        }
    }
}

/// A check builds the tools of a build script, and refuses such a header
/// of theirs before it compiles the script.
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

[profile]
cflags = ["-save-temps"]
"#;
    write(dir.path(), "tool/cabin.toml", tool);
    write(dir.path(), "tool/tool.c", "int main(void) { return 0; }\n");
    write(dir.path(), "tool/prefix.h", "#define PREFIX\n");
    let (mut cabin, record) = planning(&dir, "gcc (GCC) 15.2.0");
    let refused = cabin.arg("check").assert().failure();
    refused.stderr(predicate::str::contains("prefix.h"));
    assert!(!record.exists());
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

/// Sources of one name used to have one kept file, whichever compile
/// wrote it last.  With a file each, no compile can read another's
/// source, so an invalid one fails its check and leaves no stamp.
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
    for flag in ["-save-temps", "-save-temps=cwd", "-save-temps=obj"] {
        let dir = project(&sources);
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

/// What Clang compiles from a module interface or a header unit refers to
/// the text it was compiled from.  With one kept file for two of them, a
/// source of the first could get lines of the second.
#[test]
fn clang_importers_read_the_text_of_their_own_interface() {
    require_cxx_build_tools();
    let is_clang = |[_, cxx]: &[&str; 2]| cxx.starts_with("clang");
    for [_, cxx] in module_compilers().into_iter().filter(is_clang) {
        let banner = Command::new(cxx).arg("--version").output().unwrap();
        let banner = String::from_utf8_lossy(&banner.stdout).into_owned();
        // An earlier Clang does not take the import of a header unit from
        // the text that it keeps of the importer.
        let units = parse_cxx_version_output(&banner)
            .version
            .is_some_and(|version| version.major >= 20);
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
