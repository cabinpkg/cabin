//! Precompiled headers against real compilers.

use super::*;

/// The default compilers, then the others on this machine under the
/// names CI's images and Homebrew install them by.  `clang-cl` only
/// on x64: a native ARM64 one builds for ARM64, which an x64 MSVC
/// environment cannot link.
fn compilers() -> Vec<Option<[&'static str; 2]>> {
    let known: &[[&'static str; 2]] = if cfg!(unix) {
        &[
            ["clang", "clang++"],
            ["gcc-14", "g++-14"],
            ["gcc-15", "g++-15"],
            ["gcc-16", "g++-16"],
        ]
    } else if cfg!(target_arch = "x86_64") {
        &[["clang-cl", "clang-cl"]]
    } else {
        &[]
    };
    let found = known
        .iter()
        .filter(|[cc, cxx]| command_exists(cc) && command_exists(cxx));
    std::iter::once(None)
        .chain(found.copied().map(Some))
        .collect()
}

#[cfg(unix)]
fn gcc_compilers() -> Vec<[&'static str; 2]> {
    let gcc: Vec<_> = compilers()
        .into_iter()
        .flatten()
        .filter(|[cc, _]| cc.starts_with("gcc"))
        .collect();
    if gcc.is_empty() {
        eprintln!("skipping .gch check without a supported GCC and G++ pair");
    }
    gcc
}

const MANIFEST: &str = r#"[package]
name = "words"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.util]
type = "library"
sources = ["src/util.cc", "src/util.c"]
cxx-pch = "src/pch.h"
c-pch = "src/c_pch.h"

[target.app]
type = "executable"
sources = ["src/main.cc", "src/excluded.cc"]
deps = ["util"]
cxx-pch = "src/pch.h"
pch-exclude = ["src/excluded.cc"]
"#;

/// The C and C++ library `util` reads a precompiled header per
/// language; the program `app` reads the C++ one in `main.cc` and not
/// in the source it excludes.  It prints a sum of what `inner.h`
/// defines, and whether each language's header came first.  Only C
/// library headers: CI's `clang-cl` is older than the Clang its MSVC
/// C++ library accepts.
fn write_project(dir: &Path) {
    write(dir, "cabin.toml", MANIFEST);
    write(dir, "src/inner.h", "#pragma once\n#define INNER 40\n");
    write(
        dir,
        "src/pch.h",
        "#pragma once\n#include <string.h>\n#include \"inner.h\"\n#define CXX_PCH_FIRST 1\n",
    );
    write(
        dir,
        "src/c_pch.h",
        "#pragma once\n#include \"inner.h\"\n#define C_PCH_FIRST 1\n",
    );
    write(
        dir,
        "src/util.c",
        r#"#include "inner.h"
int util_c(void) { return INNER - 38; }
#ifdef C_PCH_FIRST
int c_prefixed(void) { return 1; }
#else
int c_prefixed(void) { return 0; }
#endif
"#,
    );
    write(
        dir,
        "src/util.cc",
        r#"#include <string.h>
#include "inner.h"
#ifdef EXTRA
int util_cxx() { return static_cast<int>(strlen("ab")) + INNER - 39; }
#else
int util_cxx() { return static_cast<int>(strlen("ab")) + INNER - 40; }
#endif
"#,
    );
    write(
        dir,
        "src/excluded.cc",
        r#"#include "inner.h"
#ifdef CXX_PCH_FIRST
#error "excluded.cc read the precompiled header"
#endif
int excluded() { return INNER - 40; }
"#,
    );
    write(
        dir,
        "src/main.cc",
        r#"#include <stdio.h>
#include <string.h>
#include "inner.h"
extern "C" int util_c(void);
extern "C" int c_prefixed(void);
int util_cxx();
int excluded();
#ifdef CXX_PCH_FIRST
const int cxx_prefixed = 1;
#else
const int cxx_prefixed = 0;
#endif
int main() {
  printf("%d %d %d\n", util_c() + util_cxx() + excluded() + INNER - 2, cxx_prefixed, c_prefixed());
}
"#,
    );
}

/// The arguments `compile_commands.json` gives `source`.
fn database(build: &Path, source: &str) -> Vec<String> {
    let database = fs::read_to_string(build.join("dev/compile_commands.json")).unwrap();
    let database: Vec<serde_json::Value> = serde_json::from_str(&database).unwrap();
    let entry = database
        .iter()
        .find(|entry| entry["file"].as_str().unwrap().ends_with(source));
    let arguments = entry.unwrap()["arguments"].as_array().unwrap();
    arguments
        .iter()
        .map(|a| a.as_str().unwrap().to_owned())
        .collect()
}

fn forces_header(arguments: &[String]) -> bool {
    arguments.iter().any(|arg| {
        matches!(arg.as_str(), "-include" | "-include-pch")
            || ((arg.starts_with("/FI") || arg.starts_with("/Yu")) && arg.ends_with("pch.h"))
    })
}

fn files_named(dir: &Path, names: &[&str]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files_named(&path, names));
        } else if names
            .iter()
            .any(|name| path.file_name() == Some(name.as_ref()))
        {
            found.push(path);
        }
    }
    found
}

/// Each compiler builds and runs the program with its precompiled
/// headers and without them, in one build directory: after an edit to
/// a header one of them includes, settings added to the manifest, and
/// the loss of the precompiled files.  A check of a clean checkout and
/// the compile database read each header as text.
#[test]
fn each_compiler_builds_with_and_without_the_precompiled_headers() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("words-pch");
    for (n, compilers) in compilers().into_iter().enumerate() {
        write_project(&dir);
        let build = tmp.path().join(format!("build-{n}"));
        let cabin_with = |args: &[&str]| {
            let mut cmd = cabin();
            cmd.args(args)
                .arg("--build-dir")
                .arg(&build)
                .current_dir(&dir);
            if let Some([cc, cxx]) = compilers {
                cmd.env("CC", cc).env("CXX", cxx);
            }
            // GCC before 15 warns of the headers' `#pragma once` where
            // a header is the file it compiles.
            if cfg!(unix) {
                cmd.env("CFLAGS", "-Werror").env("CXXFLAGS", "-Werror");
            }
            let output = cmd.output().unwrap();
            let stdout = String::from_utf8(output.stdout)
                .unwrap()
                .replace("\r\n", "\n");
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            assert!(output.status.success(), "{compilers:?} {args:?}: {stderr}");
            (stdout, stderr)
        };
        let run = |args: &[&str], expected: &str| {
            let (stdout, _) = cabin_with(&[&["run"][..], args].concat());
            assert_eq!(stdout, expected, "{compilers:?} {args:?}");
        };

        cabin_with(&["check"]);
        cabin_with(&["check", "--no-pch"]);
        let main = database(&build, "main.cc");
        assert!(!forces_header(&main), "{main:?}");
        run(&[], "42 1 1\n");
        let (_, no_op) = cabin_with(&["-v", "build"]);
        assert!(
            no_op.contains("ninja: no work to do."),
            "{compilers:?}: {no_op}"
        );

        write(&dir, "src/inner.h", "#pragma once\n#define INNER 41\n");
        run(&[], "46 1 1\n");
        run(&["--no-pch"], "46 0 0\n");
        run(&[], "46 1 1\n");

        let precompiled = files_named(&build, &["pch.h.gch", "pch.pch"]);
        assert_eq!(precompiled.len(), 3, "{compilers:?}: {precompiled:?}");
        for file in precompiled {
            fs::remove_file(file).unwrap();
        }
        run(&[], "46 1 1\n");

        let manifest = MANIFEST.replace(
            "c-pch = \"src/c_pch.h\"",
            "c-pch = \"src/c_pch.h\"\ndefines = [\"EXTRA=1\"]",
        );
        // GCC handles a header differently when warnings are off.
        let quiet = "[profile]\ncflags = [\"-w\"]\ncxxflags = [\"-w\"]\n";
        write(&dir, "cabin.toml", &format!("{manifest}\n{quiet}"));
        run(&[], "47 1 1\n");

        cabin_with(&["check"]);
        let main = database(&build, "main.cc");
        assert!(forces_header(&main), "{main:?}");
        assert!(main.iter().any(|a| a.ends_with("pch.h")), "{main:?}");
        assert!(
            !main.iter().any(|a| Path::new(a)
                .extension()
                .is_some_and(|e| e == "gch" || e == "pch")),
            "{main:?}"
        );
        let excluded = database(&build, "excluded.cc");
        assert!(!forces_header(&excluded), "{excluded:?}");
    }
}

/// GCC takes the header beside a `.gch` that it cannot use.  The one there is
/// Cabin's and stops the compile, which would go on without the declared one.
#[cfg(unix)]
#[test]
fn a_gch_that_gcc_cannot_use_stops_the_build() {
    require_c_and_cxx_build_tools();
    for [cc, cxx] in gcc_compilers() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        write_project(dir);
        let build = || {
            let mut cabin = cabin();
            cabin.current_dir(dir).env("CC", cc).env("CXX", cxx);
            cabin.arg("build").assert()
        };
        build().success();
        let precompiled = files_named(&dir.join("build"), &["pch.h.gch"]);
        assert!(!precompiled.is_empty(), "{cc}");
        for file in precompiled {
            // Of the same size and time, so that nothing builds it again.
            let before = fs::metadata(&file).unwrap();
            let time = before.modified().unwrap();
            fs::write(&file, vec![b'x'; before.len().try_into().unwrap()]).unwrap();
            let file = fs::File::options().write(true).open(&file).unwrap();
            file.set_modified(time).unwrap();
        }
        let compile = database(&dir.join("build"), "main.cc");
        let object = compile.iter().position(|a| a == "-o").unwrap() + 1;
        fs::remove_file(dir.join("build/dev").join(&compile[object])).unwrap();
        build().failure().stderr(predicate::str::contains("#error"));
    }
}

/// By default ccache finds a `.gch` by the text that GCC preprocesses.
/// That text does not show an edit of a comment, but GCC reads a
/// `#pragma once` header again if the `.gch` was compiled from another
/// state of it.
/// ccache can compare the headers instead, if the depfile names them all.
#[cfg(unix)]
#[test]
fn a_cache_does_not_restore_a_gch_by_its_preprocessed_text() {
    require_c_and_cxx_build_tools();
    for [cc, cxx] in gcc_compilers() {
        let dir = TempDir::new().unwrap();
        let dir = dir.path();
        write(
            dir,
            "cabin.toml",
            r#"[package]
name = "comments"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.comments]
type = "executable"
sources = ["main.cc", "more.c"]
c-pch = "pch.h"
cxx-pch = "pch.h"
"#,
        );
        write(dir, "main.cc", "#include \"pch.h\"\nint main() {}\n");
        write(dir, "more.c", "#include \"pch.h\"\n");
        let ccache = dir.join("ccache");
        write_executable(
            &ccache,
            r#"#!/bin/sh
case "$*" in *-header\ *) ;; *) exec "$@" ;; esac
case "$CCACHE_NODISABLE$CCACHE_DISABLE" in 1) exec "$@" ;; esac
case "$* $CCACHE_NODEPEND$CCACHE_DEPEND" in *\ -MMD\ *) ;; *\ 1) exec "$@" ;; esac
for gch; do :; done
"$@" -E || exit
kept=$0-$(cksum <"$gch" | tr ' ' -)
test -f "$kept" || { "$@" && cp "$gch" "$kept"; } && cp "$kept" "$gch"
"#,
        );
        for (comment, flags) in [
            ("one", ""),
            ("two", ""),
            ("three", "-MMD"),
            ("four", "-MMD"),
        ] {
            let header = format!("#pragma once\nstruct word {{ int size; }}; // {comment}\n");
            write(dir, "pch.h", &header);
            let mut cabin = cabin();
            cabin.arg("build").current_dir(dir);
            cabin.env("CC", cc).env("CXX", cxx);
            cabin.env("CABIN_COMPILER_WRAPPER", &ccache);
            cabin.env("CPPFLAGS", flags);
            cabin
                .env("CCACHE_NODEPEND", "yes")
                .env("CCACHE_NODISABLE", "yes");
            cabin.assert().success();
        }
    }
}

/// A precompiled header may include what a build script generates,
/// and a source the script adds reads it as the target's own do.
#[test]
fn a_precompiled_header_includes_a_generated_header() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let dir = dir.path();
    write(
        dir,
        "cabin.toml",
        r#"[package]
name = "gen"
version = "0.1.0"
cxx-standard = "c++17"

[target.gen]
type = "executable"
sources = ["src/main.cc"]
cxx-pch = "src/pch.h"
"#,
    );
    write(
        dir,
        "src/pch.h",
        "#pragma once\n#include \"generated.h\"\n#define PCH_FIRST 1\n",
    );
    write(
        dir,
        "src/main.cc",
        "#include <cstdio>\n#include \"generated.h\"\nint added();\nint main() { std::printf(\"%d\\n\", GENERATED + added()); }\n",
    );
    write(
        dir,
        "build.c",
        r##"#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <stdlib.h>

static int put(const char *path, const char *text) {
    FILE *file = fopen(path, "w");
    return file && fputs(text, file) >= 0 && fclose(file) == 0;
}

int main(void) {
    const char *out = getenv("CABIN_OUT_DIR");
    char header[4096], source[4096], lines[8192];
    snprintf(header, sizeof header, "%s/generated.h", out);
    snprintf(source, sizeof source, "%s/added.cc", out);
    snprintf(lines, sizeof lines, "include-dir gen %s\nsource gen %s\n", out, source);
    return !(put(header, "#pragma once\n#define GENERATED 40\n")
        && put(source, "#include \"generated.h\"\n#ifdef PCH_FIRST\nint added() { return GENERATED - 38; }\n#else\nint added() { return 0; }\n#endif\n")
        && put(getenv("CABIN_RESULT_FILE"), lines));
}
"##,
    );
    let output = cabin()
        .args(["run", "--build-dir"])
        .arg(dir.join("build"))
        .current_dir(dir)
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout)
        .unwrap()
        .replace("\r\n", "\n");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // 40 alone if `added.cc` compiled without the header.
    assert_eq!(stdout, "42\n");
}

/// A flag with which the compiler loses the macros of a header it
/// precompiles is refused in a response file too, also ahead of the
/// first build and in a file that another one names.
#[test]
fn a_flag_in_a_response_file_counts_as_one_that_cabin_sees() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("words-pch");
    write_project(&dir);
    write(tmp.path(), "outer.rsp", "-DOUTER @../../inner.rsp\n");
    for (n, compilers) in compilers().into_iter().enumerate() {
        let losing = match compilers {
            // With the flag, `/std:c++17` is unused in the last step.
            Some(["clang-cl", _]) => "/WX -Wno-unused-command-line-argument /clang:-save-temps",
            // Clang lists it in this spelling.
            Some(["clang", _]) => "--save-temps=obj",
            Some(_) => "-no-integrated-cpp",
            None if cfg!(windows) => continue,
            None => "-save-temps",
        };
        let losing = format!("-DEXTRA {losing}");
        for variable in ["CFLAGS", "CXXFLAGS"] {
            let build = tmp.path().join(format!("build-{n}-{variable}"));
            let cabin_with = |inner: &str, args: &[&str]| {
                write(tmp.path(), "inner.rsp", inner);
                let mut cmd = cabin();
                cmd.args(args)
                    .arg("--build-dir")
                    .arg(&build)
                    .env(variable, "@../../outer.rsp")
                    .current_dir(&dir);
                if let Some([cc, cxx]) = compilers {
                    cmd.env("CC", cc).env("CXX", cxx);
                }
                cmd.assert()
            };
            let refused = || {
                cabin_with(&losing, &["build"])
                    .failure()
                    .stderr(predicate::str::contains(
                        "the compiler loses the macros that the precompiled header",
                    ));
            };
            refused();
            // Only a C++ source reads `EXTRA`.
            let harmless = if variable == "CFLAGS" { "42" } else { "43" };
            cabin_with("-DEXTRA", &["run"])
                .success()
                .stdout(predicate::str::starts_with(format!("{harmless} 1 1")));
            refused();
            cabin_with(&losing, &["run", "--no-pch"])
                .success()
                .stdout(predicate::str::starts_with(format!("{harmless} 0 0")));
        }
    }
}

/// A header that a flag forces beside the precompiled one is refused if
/// the flag is in a response file too, or passed on by another flag.
/// Another flag there, or no precompiled header, builds.
#[cfg(unix)]
#[test]
fn a_header_that_a_hidden_flag_forces_is_refused_beside_a_precompiled_one() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("words-pch");
    write_project(&dir);
    write(tmp.path(), "early.h", "#define EARLY\n");
    write(tmp.path(), "outer.rsp", "@../../inner.rsp\n");
    let in_file = "@../../outer.rsp";
    for (n, compilers) in compilers().into_iter().enumerate() {
        for variable in ["CFLAGS", "CXXFLAGS"] {
            let build = tmp.path().join(format!("build-{n}-{variable}"));
            let cabin_with = |flag: &str, args: &[&str]| {
                let mut cmd = cabin();
                cmd.args(args)
                    .arg("--build-dir")
                    .arg(&build)
                    .env(variable, flag)
                    .current_dir(&dir);
                if let Some([cc, cxx]) = compilers {
                    cmd.env("CC", cc).env("CXX", cxx);
                }
                cmd.assert()
            };
            write(tmp.path(), "inner.rsp", "-DUNUSED");
            cabin_with(in_file, &["build"]).success();
            for forced in [
                "-include ../../early.h",
                "-include../../early.h",
                "-imacros ../../early.h",
            ] {
                write(tmp.path(), "inner.rsp", forced);
                cabin_with(in_file, &["build"])
                    .failure()
                    .stderr(predicate::str::contains("beside the precompiled header"));
            }
            cabin_with(in_file, &["build", "--no-pch"]).success();
            cabin_with(in_file, &["check"]).success();
            cabin_with("-Wp,-DUNUSED,-include,../../early.h", &["build"])
                .failure()
                .stderr(predicate::str::contains("declares a precompiled header"));
        }
    }
}

/// GCC reads `c.h.gch` in place of `c.h` when that is the first file a
/// compile reads.  A compile of Cabin's reads an empty header of its
/// own first, so it reads the text.  GCC only: Clang looks for no
/// `.gch` this way.
#[cfg(unix)]
#[test]
fn a_hand_made_gch_beside_a_header_is_not_used() {
    require_c_and_cxx_build_tools();
    for [cc, cxx] in gcc_compilers() {
        let dir = TempDir::new().unwrap();
        write(
            dir.path(),
            "cabin.toml",
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.in-c]
type = "executable"
sources = ["src/main.c"]
include-dirs = ["include"]

[target.in-cxx]
type = "executable"
sources = ["src/main.cc"]
include-dirs = ["include"]
"#,
        );
        write(
            dir.path(),
            "src/main.c",
            r#"#include "c.h"
#include <stdio.h>
int main(void) { printf("%d\n", VALUE); return 0; }
"#,
        );
        write(
            dir.path(),
            "src/main.cc",
            r#"#include "cxx.h"
#include <cstdio>
int main() { std::printf("%d\n", VALUE); return 0; }
"#,
        );
        // The `.gch` says 2, and the header beside it then says 1.
        for (compiler, std, language, header) in [
            (cc, "-std=c11", "c-header", "include/c.h"),
            (cxx, "-std=c++17", "c++-header", "include/cxx.h"),
        ] {
            write(dir.path(), header, "#define VALUE 2\n");
            let status = std::process::Command::new(compiler)
                .args(["-g", "-O0", std, "-x", language, header, "-o"])
                .arg(format!("{header}.gch"))
                .current_dir(dir.path())
                .status()
                .unwrap();
            assert!(status.success(), "{compiler}");
            write(dir.path(), header, "#define VALUE 1\n");
        }
        for target in ["in-c", "in-cxx"] {
            cabin()
                .args(["run", "--bin", target])
                .env("CC", cc)
                .env("CXX", cxx)
                .current_dir(dir.path())
                .assert()
                .success()
                .stdout("1\n");
        }
    }
}

/// The query for GCC's search directories reads no `.gch` either.
/// `-H` names each one that GCC considers.
#[cfg(unix)]
#[test]
fn the_search_directory_query_reads_no_gch() {
    use cabin_toolchain::{ProbeRunner, ProcessRunner, RunError, RunOutput};

    struct Recorder(std::cell::RefCell<String>);
    impl ProbeRunner for Recorder {
        fn run_in(
            &self,
            argv: &[String],
            env: &[(std::ffi::OsString, std::ffi::OsString)],
            dir: &Path,
        ) -> Result<RunOutput, RunError> {
            let output = ProcessRunner.run_in(argv, env, dir)?;
            assert_eq!(output.status, 0, "{argv:?}: {}", output.stderr);
            self.0.borrow_mut().push_str(&output.stderr);
            Ok(output)
        }
    }

    for [_, cxx] in gcc_compilers() {
        let dir = TempDir::new().unwrap();
        write(dir.path(), "include/first.h", "#define VALUE 1\n");
        let include = dir.path().join("include").to_str().unwrap().to_owned();
        let status = std::process::Command::new(cxx)
            .args(["-x", "c++-header", "first.h", "-o", "first.h.gch"])
            .current_dir(&include)
            .status()
            .unwrap();
        assert!(status.success(), "{cxx}");

        let command =
            [cxx, "-H", "-I", &include, "-include", "first.h"].map(|word: &str| word.to_owned());
        let recorder = Recorder(std::cell::RefCell::default());
        let dirs = cabin_toolchain::gcc_include_dirs(&command, dir.path(), &recorder);
        assert!(dirs.iter().any(|dir| *dir == include), "{dirs:?}");
        let said = recorder.0.into_inner();
        assert!(!said.contains(".gch"), "{cxx}: {said}");
    }
}
