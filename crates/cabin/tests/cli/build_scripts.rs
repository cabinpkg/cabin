//! End-to-end coverage for build scripts: a `build.c` or `build.cpp`
//! in a package's root, built for the build machine and run confined
//! before the package's units compile.

use super::*;

const RAN: &str = "Running build script";

/// A C build script that writes `generated.h`, defining `VALUE` as the
/// string the C expression `value` gives, for the target `app`, and
/// then the result lines the C statements `report` print to `file`.
pub(super) fn header_script(value: &str, report: &str) -> String {
    r##"#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(void) {
    const char *out = getenv("CABIN_OUT_DIR");
    const char *root = getenv("CABIN_MANIFEST_DIR");
    char path[4096];
    FILE *file;
    (void)root;
    snprintf(path, sizeof path, "%s/generated.h", out);
    if (!(file = fopen(path, "w"))) return 1;
    fprintf(file, "#define VALUE \"%s\"\n", VALUE_EXPRESSION);
    fclose(file);
    if (!(file = fopen(getenv("CABIN_RESULT_FILE"), "w"))) return 1;
    fprintf(file, "include-dir app %s\n", out);
    REPORT
    return fclose(file) != 0;
}
"##
    .replace("VALUE_EXPRESSION", value)
    .replace("REPORT", report)
}

/// `app`, a C program that prints `VALUE`, a macro of the `generated.h`
/// its build script is to supply, with `script` as its `build.c`.
fn write_app(root: &Path, script: &str) {
    let root = assert_fs::fixture::ChildPath::new(root);
    root.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"

[features]
extra = []

[target.app]
type = "executable"
sources = ["src/main.c"]
"#,
        )
        .unwrap();
    root.child("src/main.c")
        .write_str(
            r#"#include <stdio.h>
#include "generated.h"
int main(void) { puts(VALUE); return 0; }
"#,
        )
        .unwrap();
    root.child("build.c").write_str(script).unwrap();
}

fn cabin_in(root: &Path, args: &[&str]) -> Command {
    let mut cmd = cabin();
    cmd.current_dir(root).args(args);
    cmd
}

/// What `cabin` printed: the program's own output on standard output,
/// and status lines and diagnostics on standard error.
pub(crate) fn printed(assert: &assert_cmd::assert::Assert) -> (String, String) {
    let output = assert.get_output();
    let text = |stream: &[u8]| String::from_utf8_lossy(stream).replace("\r\n", "\n");
    (text(&output.stdout), text(&output.stderr))
}

/// `lib` says "HELLO" when its build script, seeing the feature `loud`,
/// defines `LOUD` as 1, and "hello" otherwise.  `app` links `lib`
/// without the feature, and its own build script links `lib` with it,
/// as a build dependency, to generate the greeting it prints second.
/// A build with nothing to do leaves the Ninja file of each step alone.
#[test]
fn each_context_runs_a_script_of_its_own_with_its_features() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let root = assert_fs::fixture::ChildPath::new(dir.path().join("a project"));
    root.child("lib/cabin.toml")
        .write_str(
            r#"[package]
name = "lib"
version = "0.1.0"
c-standard = "c11"

[features]
loud = []

[target.lib]
type = "library"
sources = ["src/lib.c"]
include-dirs = ["include"]
"#,
        )
        .unwrap();
    root.child("lib/include/lib.h")
        .write_str("const char *greeting(void);\n")
        .unwrap();
    root.child("lib/src/lib.c")
        .write_str(
            r#"#include <lib.h>
const char *greeting(void) { return LOUD ? "HELLO" : "hello"; }
"#,
        )
        .unwrap();
    root.child("lib/build.c")
        .write_str(
            r#"#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <stdlib.h>
int main(void) {
    FILE *file = fopen(getenv("CABIN_RESULT_FILE"), "w");
    if (!file) return 1;
    fprintf(file, "define lib LOUD=%d\n", getenv("CABIN_FEATURE_LOUD") != NULL);
    return fclose(file) != 0;
}
"#,
        )
        .unwrap();
    write_app(
        &root.path().join("app"),
        &format!("#include <lib.h>\n{}", header_script("greeting()", "")),
    );
    let manifest = root.child("app/cabin.toml");
    let text = fs::read_to_string(manifest.path()).unwrap();
    manifest
        .write_str(&format!(
            r#"{text}
[dependencies]
lib = {{ path = "../lib" }}

[build-dependencies]
lib = {{ path = "../lib", features = ["loud"] }}
"#
        ))
        .unwrap();
    root.child("app/src/main.c")
        .write_str(
            r#"#include <stdio.h>
#include <lib.h>
#include "generated.h"
int main(void) { printf("%s %s\n", greeting(), VALUE); return 0; }
"#,
        )
        .unwrap();
    let text = fs::read_to_string(manifest.path()).unwrap();
    manifest
        .write_str(&text.replace(
            "sources = [\"src/main.c\"]\n",
            "sources = [\"src/main.c\"]\ndeps = [\"lib:lib\"]\n",
        ))
        .unwrap();

    let app = root.path().join("app");
    let (stdout, stderr) = printed(&cabin_in(&app, &["run"]).assert().success());
    assert_eq!(stdout, "hello HELLO\n");
    let at = |line: &str| {
        stderr
            .find(line)
            .unwrap_or_else(|| panic!("no `{line}` in: {stderr}"))
    };
    // The script of the build machine's `lib` ran before the script
    // that links that `lib`.
    assert!(
        at("Running build script (build machine) of lib") < at("Running build script of app"),
        "{stderr}"
    );
    at("Running build script of lib");
    let profile = app.join("build/dev");
    for run in ["packages/lib", "build-machine/packages/lib", "packages/app"] {
        assert!(
            profile.join(run).join(".build-script/stamp").is_file(),
            "{run}"
        );
    }

    // The step of `lib`'s script for the build machine, the one of the
    // scripts for the target, and the rest.
    let manifests = [
        ".cabin-build-scripts/0/build.ninja",
        ".cabin-build-scripts/1/build.ninja",
        "build.ninja",
    ]
    .map(|file| profile.join(file));
    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1);
    for manifest in &manifests {
        let file = fs::File::options().write(true).open(manifest).unwrap();
        file.set_modified(old).unwrap();
    }
    cabin_in(&app, &["build"]).assert().success();
    for manifest in &manifests {
        let modified = fs::metadata(manifest).unwrap().modified().unwrap();
        assert_eq!(modified, old, "{}", manifest.display());
    }

    let steps = profile.join(".cabin-build-scripts");
    fs::remove_dir_all(&steps).unwrap();
    fs::write(&steps, "").unwrap();
    cabin_in(&app, &["build"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cabin::ninja::error"));
}

/// `lib`, declared once at the workspace root, is a library of the
/// programs `c-app` and `cxx-app`, which sit at different depths, and,
/// with a feature of its own, of `c-app`'s build script.
#[test]
fn a_shared_path_serves_programs_and_a_build_script_with_separate_features() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["c-app", "tools/cxx-app"]

[workspace.dependencies]
lib = { path = "shared/lib" }
"#,
        )
        .unwrap();
    dir.child("shared/lib/cabin.toml")
        .write_str(
            r#"[package]
name = "lib"
version = "0.1.0"
c-standard = "c11"

[features]
loud = []

[target.lib]
type = "library"
sources = ["src/lib.c"]
include-dirs = ["include"]

[target.'cfg(feature = "loud")'.profile]
defines = ["LOUD"]
"#,
        )
        .unwrap();
    dir.child("shared/lib/include/lib.h")
        .write_str(
            r#"#ifdef __cplusplus
extern "C"
#endif
const char *greeting(void);
"#,
        )
        .unwrap();
    dir.child("shared/lib/src/lib.c")
        .write_str(
            r#"#include <lib.h>
#ifdef LOUD
const char *greeting(void) { return "HELLO"; }
#else
const char *greeting(void) { return "hello"; }
#endif
"#,
        )
        .unwrap();
    dir.child("c-app/cabin.toml")
        .write_str(
            r#"[package]
name = "c-app"
version = "0.1.0"
c-standard = "c11"

[dependencies]
lib.workspace = true

[build-dependencies]
lib = { workspace = true, features = ["loud"], targets = ["lib"] }

[target.app]
type = "executable"
sources = ["src/main.c"]
deps = ["lib"]
"#,
        )
        .unwrap();
    dir.child("c-app/build.c")
        .write_str(&format!(
            "#include <lib.h>\n{}",
            header_script("greeting()", "")
        ))
        .unwrap();
    dir.child("c-app/src/main.c")
        .write_str(
            r#"#include <stdio.h>
#include <lib.h>
#include "generated.h"
int main(void) { printf("%s %s\n", VALUE, greeting()); return 0; }
"#,
        )
        .unwrap();
    dir.child("tools/cxx-app/cabin.toml")
        .write_str(
            r#"[package]
name = "cxx-app"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
lib = { workspace = true }

[target.cxx-app]
type = "executable"
sources = ["src/main.cc"]
deps = ["lib"]
"#,
        )
        .unwrap();
    dir.child("tools/cxx-app/src/main.cc")
        .write_str(
            r#"#include <iostream>
#include <lib.h>
int main() { std::cout << "c++ " << greeting() << "\n"; }
"#,
        )
        .unwrap();
    let run = |cwd: &str, package: &str| {
        let (stdout, _) = printed(
            &cabin_in(
                &dir.path().join(cwd),
                &["run", "-p", package, "--build-dir"],
            )
            .arg(dir.path().join("build"))
            .assert()
            .success(),
        );
        stdout
    };
    assert_eq!(run("c-app", "c-app"), "HELLO hello\n");
    assert_eq!(run(".", "cxx-app"), "c++ hello\n");
}

/// An optional build dependency is built, and its executable offered
/// to the build script, only when a feature enables it, in the context
/// that feature is on: `app` enables `gen` for its own script, and its
/// `gen/loud` reaches the build machine's `gen`, whose script then
/// takes `helper`.
#[test]
fn an_optional_build_dependency_follows_the_features_that_name_it() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let root = assert_fs::fixture::ChildPath::new(dir.path());
    root.child("helper/cabin.toml")
        .write_str(
            r#"[package]
name = "helper"
version = "0.1.0"
c-standard = "c11"

[target.helper]
type = "executable"
sources = ["src/main.c"]
"#,
        )
        .unwrap();
    root.child("helper/src/main.c")
        .write_str("int main(void) { return 0; }\n")
        .unwrap();
    root.child("gen/cabin.toml")
        .write_str(
            r#"[package]
name = "gen"
version = "0.1.0"
c-standard = "c11"

[features]
loud = ["dep:helper"]

[build-dependencies]
helper = { path = "../helper", optional = true }

[target.gen]
type = "executable"
sources = ["src/main.c"]
"#,
        )
        .unwrap();
    root.child("gen/src/main.c")
        .write_str(
            r#"#include <stdio.h>
int main(void) { puts(LOUD ? "LOUD" : "quiet"); return 0; }
"#,
        )
        .unwrap();
    root.child("gen/build.c")
        .write_str(
            r#"#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <stdlib.h>
int main(void) {
    FILE *file = fopen(getenv("CABIN_RESULT_FILE"), "w");
    if (!file) return 1;
    fprintf(file, "define gen LOUD=%d\n", getenv("CABIN_BIN_HELPER") != NULL);
    return fclose(file) != 0;
}
"#,
        )
        .unwrap();
    let app = dir.path().join("app");
    write_app(
        &app,
        &header_script(r#"(getenv("CABIN_BIN_GEN") ? "tool" : "none")"#, ""),
    );
    let manifest = root.child("app/cabin.toml");
    let text = fs::read_to_string(manifest.path()).unwrap();
    manifest
        .write_str(&format!(
            r#"{}
[build-dependencies]
gen = {{ path = "../gen", optional = true }}
"#,
            text.replace(
                "extra = []\n",
                "codegen = [\"dep:gen\"]\nloud = [\"gen/loud\"]\n"
            )
        ))
        .unwrap();
    let built = |package: &str| {
        app.join("build/dev/build-machine/packages")
            .join(package)
            .join(host_exe(package))
    };

    let printed_by = |args: &[&str]| printed(&cabin_in(&app, args).assert().success()).0;
    assert_eq!(printed_by(&["run"]), "none\n");
    assert!(!built("gen").exists());
    for (feature, says) in [("codegen", "quiet"), ("loud", "LOUD")] {
        assert_eq!(printed_by(&["run", "--features", feature]), "tool\n");
        let output = std::process::Command::new(built("gen")).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), says);
        assert_eq!(built("helper").exists(), feature == "loud");
    }
}

/// A build script in C++ links the C++ library of a build dependency,
/// and the C program it prepares still links with the C driver.
#[test]
fn a_cxx_build_script_leaves_its_c_package_linking_as_c() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let root = assert_fs::fixture::ChildPath::new(dir.path());
    root.child("helper/cabin.toml")
        .write_str(
            r#"[package]
name = "helper"
version = "0.1.0"
cxx-standard = "c++17"

[target.helper]
type = "library"
sources = ["src/helper.cc"]
include-dirs = ["include"]
"#,
        )
        .unwrap();
    root.child("helper/include/helper.hpp")
        .write_str("#include <string>\nstd::string helped();\n")
        .unwrap();
    root.child("helper/src/helper.cc")
        .write_str("#include <helper.hpp>\nstd::string helped() { return \"helped\"; }\n")
        .unwrap();
    write_app(&root.path().join("app"), "");
    let app = root.path().join("app");
    fs::remove_file(app.join("build.c")).unwrap();
    root.child("app/build.cpp")
        .write_str(
            r##"#include <cstdlib>
#include <fstream>
#include <string>
#include <helper.hpp>

int main() {
    const std::string out = std::getenv("CABIN_OUT_DIR");
    std::ofstream(out + "/generated.h") << "#define VALUE \"" << helped() << "\"\n";
    std::ofstream(std::getenv("CABIN_RESULT_FILE")) << "include-dir app " << out << "\n";
}
"##,
        )
        .unwrap();
    let manifest = root.child("app/cabin.toml");
    let text = fs::read_to_string(manifest.path()).unwrap();
    manifest
        .write_str(&format!(
            "{text}\n[build-dependencies]\nhelper = {{ path = \"../helper\" }}\n"
        ))
        .unwrap();

    cabin_in(&app, &["run"])
        .assert()
        .success()
        .stdout(predicate::str::contains("helped"));
    let detected = &run_metadata(&app.join("cabin.toml"))["toolchain"]["detected"];
    let ninja = fs::read_to_string(app.join("build/dev/build.ninja")).unwrap();
    let link = |tail: &str| crate::build_dependencies::link_program(&ninja, tail);
    assert_eq!(
        link(&format!("packages/app/{}", host_exe("app"))),
        detected["cc"]["path"].as_str().unwrap()
    );
    assert_eq!(
        link(&format!(
            "build-machine/packages/app/.build-script/target/{}",
            host_exe("build")
        )),
        detected["cxx"]["path"].as_str().unwrap()
    );
}

/// A script that exits unsuccessfully, is killed, or reports what Cabin
/// refuses fails the build, leaves no result, and runs again next time.
#[test]
fn a_failed_build_script_fails_the_build_and_runs_again() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    // The first byte of `mode.txt` chooses what the script does.
    let script = header_script(
        "\"made\"",
        r#"{
        char mode = 0;
        FILE *chosen;
        snprintf(path, sizeof path, "%s/mode.txt", root);
        if ((chosen = fopen(path, "r"))) { mode = (char)fgetc(chosen); fclose(chosen); }
        if (mode == 'f') {
            puts("looking for the widget");
            fputs("the widget is missing\n", stderr);
            return 3;
        }
        if (mode == 'k') abort();
        if (mode == 'b') fputs("frobnicate app 1\n", file);
    }"#,
    );
    write_app(dir.path(), &script);
    let mode = dir.child("mode.txt");
    let stamp = dir
        .path()
        .join("build/dev/packages/app/.build-script/stamp");

    mode.write_str("ok").unwrap();
    cabin_in(dir.path(), &["run"])
        .assert()
        .success()
        .stdout(predicate::str::contains("made"));
    assert!(stamp.is_file());
    // Until the script has run, the plan lacks the include directory that it
    // reports.  A build that ends there keeps the database of the last one.
    let database = dir.path().join("build/dev/compile_commands.json");
    let read = || {
        std::fs::read_to_string(&database)
            .unwrap()
            .replace(r"\\", "/")
    };
    let commands = read();
    assert!(commands.contains(".build-script/out"), "{commands}");

    mode.write_str("fail").unwrap();
    for _ in 0..2 {
        let failed = cabin_in(dir.path(), &["build"])
            .assert()
            .failure()
            .stdout(predicate::str::is_empty());
        let (_, stderr) = printed(&failed);
        for expected in [RAN, "cabin::build_script::error", "the widget is missing"] {
            assert!(stderr.contains(expected), "{stderr}");
        }
        assert!(!stamp.exists());
        assert_eq!(read(), commands);
    }

    // Only Unix has a death by signal; elsewhere `abort` is one more
    // exit status.
    if cfg!(unix) {
        mode.write_str("killed").unwrap();
        cabin_in(dir.path(), &["build"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("the build script failed"));
    }

    mode.write_str("bad").unwrap();
    let assert = cabin_in(dir.path(), &["build"]).assert().failure();
    let stderr = stderr_with_wrapping_joined(&assert);
    assert!(
        stderr.contains("line2ofthebuildscript'sresultfile:`frobnicate`isnotadirective"),
        "{stderr}"
    );
    assert!(!stamp.exists());

    mode.write_str("ok").unwrap();
    cabin_in(dir.path(), &["build"])
        .assert()
        .success()
        .stderr(predicate::str::contains(RAN));

    // The next build removes what an unfinished run left, also for a
    // package that is gone.
    let left = dir
        .path()
        .join("build/dev/packages/gone/.build-script/out/kept");
    std::fs::create_dir_all(&left).unwrap();
    cabin_in(dir.path(), &["build"]).assert().success();
    assert!(!left.exists());
}

#[test]
fn a_changed_backdated_header_rebuilds_its_consumer() {
    require_c_and_cxx_build_tools();
    let project = || {
        let dir = TempDir::new().unwrap();
        let app = dir.join("app");
        write_app(
            &app,
            r##"#define _CRT_SECURE_NO_WARNINGS
#include <chrono>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <string>

int main() {
    const std::string out = std::getenv("CABIN_OUT_DIR");
    const auto path = out + "/generated.h";
    std::ofstream(path, std::ios::binary) << "#define VALUE \"generated=" << std::getenv("CABIN_SDK_TEXT") << "\"\n";
#ifdef _WIN32
    // The compiler reads the later name, after Cabin visits the alias.
    std::filesystem::create_hard_link(path, out + "/a.h");
#endif
    using std::filesystem::last_write_time;
    last_write_time(path, last_write_time(path) - std::chrono::hours(24));
    if (std::string(std::getenv("CABIN_SDK_TICK")) == "fail") return 3;
    std::ofstream(std::getenv("CABIN_RESULT_FILE")) << "include-dir app " << out << "\n";
}
"##,
        );
        fs::rename(app.join("build.c"), app.join("build.cpp")).unwrap();
        dir
    };
    let invoke = |dir: &Path, text: &str, tick: &str, command: &str| {
        cabin_in(&dir.join("app"), &[command])
            .env("CABIN_CACHE_HOME", dir.join("cache"))
            .env("CABIN_CONFIG_HOME", dir.join("config"))
            .env("CABIN_SDK_TEXT", text)
            .env("CABIN_SDK_TICK", tick)
            .assert()
    };
    let run = |dir: &Path, text: &str, tick: &str| {
        let result = invoke(dir, text, tick, "run")
            .success()
            .stdout(predicate::str::contains(format!("generated={text}")));
        printed(&result).1
    };
    let dir = project();
    assert!(run(dir.path(), "one", "1").contains(RAN));
    assert!(run(dir.path(), "two", "1").contains(RAN));
    assert!(run(project().path(), "two", "1").contains(RAN));
    let idle = run(dir.path(), "two", "1");
    assert!(!idle.contains(RAN) && !idle.contains("Compiling"), "{idle}");
    let same = run(dir.path(), "two", "2");
    assert!(same.contains(RAN) && !same.contains("Compiling"), "{same}");
    // A check updates the header but leaves the object that prints "two".
    let checked = invoke(dir.path(), "three", "2", "check").success();
    assert!(printed(&checked).1.contains(RAN));
    let after_check = run(dir.path(), "three", "2");
    assert!(!after_check.contains(RAN), "{after_check}");
    // Deletion forces a new run. The object still prints "three".
    let checked = invoke(dir.path(), "next", "2", "check").success();
    assert!(printed(&checked).1.contains(RAN));
    let header = dir.join("app/build/dev/packages/app/.build-script/out/generated.h");
    fs::remove_file(&header).unwrap();
    let repaired = run(dir.path(), "next", "2");
    assert!(repaired.contains(RAN), "{repaired}");
    let idle = run(dir.path(), "next", "2");
    assert!(!idle.contains(RAN) && !idle.contains("Compiling"), "{idle}");

    // The failed run wrote the same bytes that the retry will write.
    invoke(dir.path(), "four", "fail", "run")
        .failure()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("the build script failed"));
    assert!(run(dir.path(), "four", "3").contains(RAN));
    assert!(run(project().path(), "four", "3").contains(RAN));

    // The copy now on disk matches what the script is about to write,
    // but the object consumed the previous run's "four".
    let old = fs::metadata(&header).unwrap().modified().unwrap();
    fs::write(&header, "#define VALUE \"generated=five\"\n").unwrap();
    fs::set_times_nofollow(&header, fs::FileTimes::new().set_modified(old)).unwrap();
    assert!(run(dir.path(), "five", "3").contains(RAN));
    assert!(run(project().path(), "five", "3").contains(RAN));
    let idle = run(dir.path(), "five", "3");
    assert!(!idle.contains(RAN) && !idle.contains("Compiling"), "{idle}");
}

#[test]
fn a_changed_or_truncated_script_report_is_not_reused() {
    require_c_and_cxx_build_tools();
    let project = || {
        let dir = TempDir::new().unwrap();
        let root = dir.child("app");
        write_app(
            root.path(),
            &header_script(r#""ok""#, r#"fprintf(file, "define app LEVEL=3\n");"#),
        );
        root.child("src/main.c")
            .write_str(
                r#"#include <stdio.h>
#include "generated.h"
#ifndef LEVEL
#define LEVEL 7
#endif
int main(void) { printf("%s=%d\n", VALUE, LEVEL); }
"#,
            )
            .unwrap();
        dir
    };
    let run = |dir: &Path| {
        let ran = cabin_in(&dir.join("app"), &["run"])
            .env("CABIN_CACHE_HOME", dir.join("cache"))
            .env("CABIN_CONFIG_HOME", dir.join("config"))
            .assert()
            .success()
            .stdout(predicate::str::contains("ok=3"));
        let output = ran.get_output();
        [&output.stdout, &output.stderr]
            .iter()
            .any(|stream| String::from_utf8_lossy(stream).contains(RAN))
    };
    let dir = project();
    assert!(run(dir.path()));
    assert!(!run(dir.path()));
    let stamp = dir.join("app/build/dev/packages/app/.build-script/stamp");
    let valid = fs::read_to_string(&stamp).unwrap();
    // Either edit still parses and names the same watched files.
    let prefix = valid.trim_end().strip_suffix("define app LEVEL=3").unwrap();
    for tail in ["define app LEVEL=9\n", ""] {
        fs::write(&stamp, format!("{prefix}{tail}")).unwrap();
        assert!(run(dir.path()));
        assert!(run(project().path()));
        assert!(!run(dir.path()));
    }
    // Change only the output digest, preserving a valid hex digit.
    let mut damaged = fs::read(&stamp).unwrap();
    damaged[0] = if damaged[0] == b'0' { b'1' } else { b'0' };
    fs::write(&stamp, damaged).unwrap();
    assert!(run(dir.path()));
    assert!(!run(dir.path()));
}

/// A script that names its inputs runs again when its source, its
/// package's features, one of those files, or a `CABIN_SDK_*` variable
/// changes, and not for a file that it does not name.  When it writes
/// what it wrote before, nothing compiles again.
#[test]
fn a_build_script_runs_again_only_when_what_it_depends_on_changes() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let script = |tag: &str| {
        header_script(
            &format!("strcat(strcpy(path, \"{tag}:\"), sdk ? sdk : \"none\")"),
            r#"fprintf(file, "rerun-if-changed %s/watched.txt\n", root);"#,
        )
        .replace(
            "char path[4096];",
            "char path[4096];\n    const char *sdk = getenv(\"CABIN_SDK_DEMO\");",
        )
    };
    write_app(dir.path(), &script("v1"));
    dir.child("watched.txt").write_str("one").unwrap();
    let build = |args: &[&str], sdk: Option<&str>| {
        let mut cmd = cabin_in(dir.path(), args);
        if let Some(sdk) = sdk {
            cmd.env("CABIN_SDK_DEMO", sdk);
        }
        printed(&cmd.assert().success())
    };

    let (stdout, first) = build(&["run"], None);
    assert_eq!(stdout, "v1:none\n");
    assert!(first.contains(RAN), "{first}");

    let (_, unchanged) = build(&["build"], None);
    assert!(
        !unchanged.contains(RAN) && !unchanged.contains("Compiling"),
        "{unchanged}"
    );

    dir.child("notes.txt").write_str("unwatched").unwrap();
    let (_, unwatched) = build(&["build"], None);
    assert!(!unwatched.contains(RAN), "{unwatched}");

    dir.child("watched.txt").write_str("two").unwrap();
    let (_, watched) = build(&["build"], None);
    assert!(
        watched.contains(RAN) && !watched.contains("Compiling"),
        "{watched}"
    );

    let (_, feature) = build(&["build", "--features", "extra"], None);
    assert!(feature.contains(RAN), "{feature}");

    dir.child("build.c").write_str(&script("v2")).unwrap();
    let (stdout, source) = build(&["run", "--features", "extra"], None);
    assert_eq!(stdout, "v2:none\n");
    assert!(source.contains(RAN), "{source}");

    let (stdout, sdk) = build(&["run", "--features", "extra"], Some("two"));
    assert_eq!(stdout, "v2:two\n");
    assert!(sdk.contains(RAN), "{sdk}");
}

/// Cabin does not see a file that only a response file in `ldflags`
/// names.  When the build script watches it, a change of its content,
/// even to a file with an older time, links the package's program again.
/// Nothing compiles, and another package's program is left alone.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_watched_file_the_linker_reads_links_the_package_again() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str("[workspace]\nmembers = [\"app\", \"other\"]\n")
        .unwrap();
    let app = dir.path().join("app");
    write_app(
        &app,
        &header_script(
            "\"unused\"",
            r#"fprintf(file, "rerun-if-changed %s/layout.ld\n", root);"#,
        ),
    );
    let layout = app.join("layout.ld");
    // Cabin sees the response file, but not what it names.
    let response = app.join("link.rsp");
    let option = if cfg!(target_os = "macos") {
        "-Wl,-sectcreate,__DATA,__layout,"
    } else {
        "-Wl,-T,"
    };
    fs::write(&response, format!("{option}{}\n", layout.display())).unwrap();
    let manifest = fs::read_to_string(app.join("cabin.toml")).unwrap();
    fs::write(
        app.join("cabin.toml"),
        format!(
            "{manifest}\n[profile]\nldflags = [\"@{}\"]\n",
            response.display()
        ),
    )
    .unwrap();
    fs::write(
        app.join("src/main.c"),
        r#"#include <stdio.h>
#include "generated.h"
#ifdef __APPLE__
extern const char layout __asm("section$start$__DATA$__layout");
#else
extern const char layout;
#endif
int main(void) { printf("layout=%c\n", layout); return 0; }
"#,
    )
    .unwrap();
    dir.child("other/cabin.toml")
        .write_str(
            r#"[package]
name = "other"
version = "0.1.0"
c-standard = "c11"

[target.other]
type = "executable"
sources = ["main.c"]
"#,
        )
        .unwrap();
    dir.child("other/main.c")
        .write_str("int main(void) { return 0; }\n")
        .unwrap();

    let write_layout = |value: char| {
        let text = if cfg!(target_os = "macos") {
            value.to_string()
        } else {
            let value = u32::from(value);
            format!(
                "SECTIONS {{ .layout : {{ layout = .; BYTE({value}) }} }} INSERT AFTER .rodata;\n"
            )
        };
        fs::write(&layout, text).unwrap();
    };
    // The commands a build runs, as Ninja echoes them.
    let commands = || -> Vec<String> {
        let build = cabin_in(dir.path(), &["build", "--workspace", "-v"])
            .assert()
            .success();
        let (_, stderr) = printed(&build);
        stderr
            .lines()
            .filter(|line| line.starts_with('['))
            .map(str::to_owned)
            .collect()
    };
    let program = dir.path().join("build/dev/packages/app/app");
    let output = || {
        let run = std::process::Command::new(&program).output().unwrap();
        String::from_utf8(run.stdout).unwrap()
    };

    write_layout('A');
    commands();
    assert_eq!(output(), "layout=A\n");
    assert_eq!(commands(), [""; 0]);

    write_layout('B');
    fs::File::options()
        .write(true)
        .open(&layout)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    let relink = commands();
    assert!(
        relink.len() == 1 && relink[0].contains("/packages/app/app"),
        "{relink:?}"
    );
    assert_eq!(output(), "layout=B\n");

    // The same content again is no change.
    write_layout('B');
    assert_eq!(commands(), [""; 0]);

    fs::remove_file(&layout).unwrap();
    cabin_in(dir.path(), &["build", "--workspace"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("layout.ld"));
}

/// Only the building commands build and run a build script, `cabin
/// check` among them, and so does the build `cabin publish` verifies a
/// package with; a root holding both spellings is refused; and a file
/// of another name is no build script.
#[test]
fn check_runs_a_build_script_and_inspection_does_not() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_app(dir.path(), &header_script("\"made\"", ""));
    let broken = "#error this is not to be compiled\n";
    for other in ["build.cc", "build.cxx"] {
        dir.child(other).write_str(broken).unwrap();
    }
    cabin_in(dir.path(), &["check"]).assert().success();
    assert!(
        dir.path()
            .join("build/dev/packages/app/.build-script/out/generated.h")
            .is_file()
    );

    dir.child("build.c").write_str(broken).unwrap();
    for inspection in ["metadata", "tree", "fetch", "package"] {
        cabin_in(dir.path(), &[inspection]).assert().success();
    }
    cabin_in(dir.path(), &["check"]).assert().failure();

    // Publishing builds the script unless `--no-verify` skips the
    // build, and declares it either way.
    let registry = TempDir::new().unwrap();
    let manifest = fs::read_to_string(dir.path().join("cabin.toml")).unwrap();
    dir.child("cabin.toml")
        .write_str(&manifest.replace("name = \"app\"", "name = \"acme/app\"\nlicense = \"MIT\""))
        .unwrap();
    cabin_in(dir.path(), &["publish", "--dry-run"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("this is not to be compiled"));
    cabin_in(dir.path(), &["publish", "--no-verify", "--dry-run"])
        .assert()
        .success();
    cabin_in(dir.path(), &["publish", "--no-verify", "--registry-dir"])
        .arg(registry.path())
        .assert()
        .success();
    let entry = fs::read_to_string(registry.path().join("packages/acme/app.json")).unwrap();
    let entry: serde_json::Value = serde_json::from_str(&entry).unwrap();
    assert_eq!(entry["versions"]["0.1.0"]["build-script"], "build.c");

    dir.child("build.cpp").write_str(broken).unwrap();
    cabin_in(dir.path(), &["build"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cabin::build_script::error"))
        .stderr(predicate::str::contains(
            "holds both `build.c` and `build.cpp`",
        ));
}

/// A root `build.c` meant as an ordinary source has no `main`, and the
/// linker's error alone would not say why Cabin links it.
#[test]
fn a_build_script_that_does_not_build_is_named() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_app(dir.path(), "int build(void) { return 0; }\n");
    cabin_in(dir.path(), &["build"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "while building the build script build.c of package `app`: ninja exited",
        ));
}

/// Each half of the plan can be the only one that needs the C compiler.
#[test]
fn a_build_script_rejects_an_unknown_c_compiler_before_ninja() {
    require_c_and_cxx_build_tools();
    // Cabin answers --version successfully with an unrecognized banner.
    let cc = assert_cmd::cargo::cargo_bin("cabin");
    let c_script = TempDir::new().unwrap();
    write_hello_project(c_script.path());
    let main = "int main(void) { return 0; }\n";
    c_script.child("build.c").write_str(main).unwrap();
    let c_target = TempDir::new().unwrap();
    write_app(c_target.path(), main);
    fs::rename(
        c_target.path().join("build.c"),
        c_target.path().join("build.cpp"),
    )
    .unwrap();
    // Keep the host C++ driver as the lead even on an MSVC-only host.
    let detected = &run_metadata(&c_script.path().join("cabin.toml"))["toolchain"]["detected"];
    let cxx = detected["cxx"]["path"].as_str().unwrap();
    for dir in [&c_script, &c_target] {
        for command in ["build", "check"] {
            cabin_in(dir.path(), &[command, "--cxx", cxx, "--cc"])
                .arg(&cc)
                .assert()
                .failure()
                .stderr(predicate::str::contains("selected C compiler"))
                .stderr(predicate::str::contains("could not be identified"));
            assert_no_ninja_file(&dir.path().join("build/dev"));
        }
    }

    // Preserve compatibility diagnostics when validation ends the command.
    c_target
        .child("hdr/cabin.toml")
        .write_str(
            r#"[package]
name = "hdr"
version = "0.1.0"
c-standard = "c11"

[target.hdr]
type = "header-only"
include-dirs = ["include"]
interface-c-standard = "none"
"#,
        )
        .unwrap();
    c_target
        .child("hdr/include/h.h")
        .write_str("void h(void);\n")
        .unwrap();
    let manifest = c_target.child("cabin.toml");
    let app = fs::read_to_string(manifest.path()).unwrap();
    for ignore in [false, true] {
        manifest
            .write_str(&format!(
                r#"{app}
deps = ["hdr"]

[dependencies]
hdr = {{ path = "hdr", ignore-interface-standard = {ignore} }}
"#
            ))
            .unwrap();
        for command in ["build", "check"] {
            let failure = cabin_in(c_target.path(), &[command, "--cxx", cxx, "--cc"])
                .arg(&cc)
                .assert()
                .failure();
            if ignore {
                failure
                    .stderr(
                        predicate::str::contains("cabin::language::standard_compat_unchecked_edge")
                            .count(1),
                    )
                    .stderr(predicate::str::contains("could not be identified"));
            } else {
                failure.stderr(predicate::str::contains(
                    "1 standard compatibility violation",
                ));
            }
            assert_no_ninja_file(&c_target.path().join("build/dev"));
        }
    }
}

/// A standard the compiler has no flag for is refused before a build
/// script's step writes a Ninja file, as it is without a build script.
#[test]
#[cfg_attr(
    not(windows),
    ignore = "MSVC has no C99 mode; Windows CI is the MSVC-dialect e2e leg"
)]
fn a_standard_without_a_flag_is_refused_before_a_build_script_is_built() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_app(dir.path(), &header_script("\"made\"", ""));
    let manifest = dir.child("cabin.toml");
    let text = fs::read_to_string(manifest.path()).unwrap();
    manifest.write_str(&text.replace("c11", "c99")).unwrap();
    cabin_in(dir.path(), &["build"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no stable MSVC"));
    assert_no_ninja_file(&dir.path().join("build/dev"));
}

/// A script reads a source of its package but not the `.git` in its
/// root, writes neither a new file there nor the manifest, and sees none
/// of the user's credentials.
#[test]
fn a_build_script_reaches_neither_its_package_nor_credentials() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let script = r#"#define _CRT_SECURE_NO_WARNINGS
#if defined(__linux__)
#define _POSIX_C_SOURCE 200809L
#endif
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#if defined(__APPLE__)
#include <sys/sysctl.h>
#endif
#if defined(__APPLE__) || defined(__linux__)
#include <unistd.h>
#endif

static int opens(const char *root, const char *name, const char *mode) {
    char path[4096];
    FILE *file;
    snprintf(path, sizeof path, "%s/%s", root, name);
    if ((file = fopen(path, mode))) fclose(file);
    return file != NULL;
}

/* Whether the environment Cabin itself was started with holds the token. */
static int finds_cabins_token(void) {
    static char started[1 << 20];
    const char *token = "CABIN_REGISTRY_TOKEN=secret";
    size_t size = 0, at;
#if defined(__APPLE__)
    /* The size is asked first: the system refuses a buffer longer than ARG_MAX. */
    int name[3] = {CTL_KERN, KERN_PROCARGS2, getppid()};
    if (sysctl(name, 3, NULL, &size, NULL, 0) != 0 || size > sizeof started
        || sysctl(name, 3, started, &size, NULL, 0) != 0)
        size = 0;
#elif defined(__linux__)
    char path[64];
    FILE *file;
    snprintf(path, sizeof path, "/proc/%d/environ", (int)getppid());
    if ((file = fopen(path, "r"))) {
        size = fread(started, 1, sizeof started, file);
        fclose(file);
    }
#endif
    for (at = 0; at + strlen(token) <= size; at++)
        if (!memcmp(started + at, token, strlen(token))) return 1;
    return 0;
}

int main(void) {
    const char *root = getenv("CABIN_MANIFEST_DIR");
    FILE *file = fopen(getenv("CABIN_RESULT_FILE"), "w");
    if (!file) return 1;
    fprintf(file, "define app READ_SOURCE=%d\n", opens(root, "src/main.c", "r"));
    fprintf(file, "define app READ_GIT=%d\n", opens(root, ".git/config", "r"));
    fprintf(file, "define app WROTE_NEW=%d\n", opens(root, "planted.txt", "w"));
    fprintf(file, "define app WROTE_MANIFEST=%d\n", opens(root, "cabin.toml", "a"));
    fprintf(file, "define app SAW_SECRET=%d\n",
            getenv("CABIN_REGISTRY_TOKEN") || getenv("GITHUB_TOKEN") || getenv("SSH_AUTH_SOCK")
                || getenv("ACTIONS_ID_TOKEN_REQUEST_TOKEN") || finds_cabins_token());
    return fclose(file) != 0;
}
"#;
    write_app(dir.path(), script);
    dir.child("src/main.c")
        .write_str(
            r#"#include <stdio.h>
int main(void) {
    printf("%d %d %d %d %d\n", READ_SOURCE, READ_GIT, WROTE_NEW, WROTE_MANIFEST, SAW_SECRET);
    return 0;
}
"#,
        )
        .unwrap();
    dir.child(".git/config").write_str("token\n").unwrap();
    let manifest = fs::read_to_string(dir.path().join("cabin.toml")).unwrap();

    cabin_in(dir.path(), &["run"])
        .env("CABIN_REGISTRY_TOKEN", "secret")
        .env("GITHUB_TOKEN", "secret")
        .env("SSH_AUTH_SOCK", dir.path().join("agent"))
        .env("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "secret")
        .assert()
        .success()
        .stdout(predicate::str::contains("1 0 0 0 0"));
    assert!(!dir.path().join("planted.txt").exists());
    assert_eq!(
        fs::read_to_string(dir.path().join("cabin.toml")).unwrap(),
        manifest
    );
}

/// Publish `acme/helper`, `acme/gen`, and `acme/lib` to a file registry
/// under `dir` and return it.  `acme/helper` says "HELLO" when its
/// build script sees the feature `loud` and "hello" otherwise.
/// `acme/lib` links it without the feature, and its build script links
/// it with the feature, to generate the `MADE` the library returns
/// from that greeting and from whether it was offered `acme/gen`'s
/// executable.
fn publish_packages_with_build_scripts(dir: &Path) -> PathBuf {
    let registry = dir.join("registry");
    let publish = |name: &str, files: &[(&str, &str)]| {
        let root = assert_fs::fixture::ChildPath::new(dir.join(name));
        for (path, text) in files {
            root.child(path).write_str(text).unwrap();
        }
        cabin()
            .args(["publish", "--no-verify", "--manifest-path"])
            .arg(root.path().join("cabin.toml"))
            .arg("--registry-dir")
            .arg(&registry)
            .assert()
            .success();
    };
    publish(
        "helper",
        &[
            (
                "cabin.toml",
                r#"[package]
name = "acme/helper"
version = "1.0.0"
license = "MIT"
c-standard = "c11"

[features]
loud = []

[target.helper]
type = "library"
sources = ["src/helper.c"]
include-dirs = ["include"]
"#,
            ),
            ("include/helper.h", "const char *greeting(void);\n"),
            (
                "src/helper.c",
                r#"#include <helper.h>
const char *greeting(void) { return LOUD ? "HELLO" : "hello"; }
"#,
            ),
            (
                "build.c",
                r#"#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <stdlib.h>
int main(void) {
    FILE *file = fopen(getenv("CABIN_RESULT_FILE"), "w");
    if (!file) return 1;
    fprintf(file, "define helper LOUD=%d\n", getenv("CABIN_FEATURE_LOUD") != NULL);
    return fclose(file) != 0;
}
"#,
            ),
        ],
    );
    publish(
        "gen",
        &[
            (
                "cabin.toml",
                r#"[package]
name = "acme/gen"
version = "1.0.0"
license = "MIT"
c-standard = "c11"

[target.gen]
type = "executable"
sources = ["src/main.c"]
"#,
            ),
            ("src/main.c", "int main(void) { return 0; }\n"),
        ],
    );
    publish(
        "lib",
        &[
            (
                "cabin.toml",
                r#"[package]
name = "acme/lib"
version = "1.0.0"
license = "MIT"
c-standard = "c11"
include = ["src", "include"]

[dependencies]
"acme/helper" = "^1"

[build-dependencies]
"acme/helper" = { version = "^1", features = ["loud"] }
"acme/gen" = "^1"

[target.lib]
type = "library"
sources = ["src/lib.c"]
include-dirs = ["include"]
deps = ["acme/helper"]
"#,
            ),
            ("include/lib.h", "const char *lib_made(void);\n"),
            (
                "src/lib.c",
                r#"#include <helper.h>
#include <lib.h>
#include <stdio.h>
#include "generated.h"
const char *lib_made(void) {
    static char made[64];
    snprintf(made, sizeof made, "%s %s", greeting(), MADE);
    return made;
}
"#,
            ),
            (
                "build.c",
                r##"#define _CRT_SECURE_NO_WARNINGS
#include <helper.h>
#include <stdio.h>
#include <stdlib.h>
int main(void) {
    const char *out = getenv("CABIN_OUT_DIR");
    char path[4096];
    FILE *file;
    snprintf(path, sizeof path, "%s/generated.h", out);
    if (!(file = fopen(path, "w"))) return 1;
    fprintf(file, "#define MADE \"%s %s\"\n", greeting(),
            getenv("CABIN_BIN_GEN") ? "tool" : "none");
    fclose(file);
    if (!(file = fopen(getenv("CABIN_RESULT_FILE"), "w"))) return 1;
    fprintf(file, "include-dir lib %s\n", out);
    return fclose(file) != 0;
}
"##,
            ),
        ],
    );
    registry
}

/// `app`, which prints what `acme/lib` made.
fn write_registry_app(root: &Path) {
    let root = assert_fs::fixture::ChildPath::new(root);
    root.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"

[dependencies]
"acme/lib" = "^1"

[target.app]
type = "executable"
sources = ["src/main.c"]
deps = ["acme/lib"]
"#,
        )
        .unwrap();
    root.child("src/main.c")
        .write_str(
            r#"#include <lib.h>
#include <stdio.h>
int main(void) { puts(lib_made()); return 0; }
"#,
        )
        .unwrap();
}

/// A published package's build script runs for whoever depends on the
/// package, in each context with that context's features, with the
/// library and the executable of its registry build dependencies:
/// from a file registry, again with no network and the lockfile
/// fixed, from an HTTP registry's vendored copy, and from that
/// registry into an empty cache.  `include` does not list the script,
/// which is archived regardless.
#[test]
fn a_published_packages_build_script_runs_for_its_dependents() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let registry = publish_packages_with_build_scripts(dir.path());
    let app = dir.path().join("app");
    write_registry_app(&app);
    let run = |args: &[&str], index: &std::ffi::OsStr, cache: &str| {
        let assert = cabin_in(&app, &["run"])
            .args(args)
            .arg(index)
            .arg("--cache-dir")
            .arg(dir.path().join(cache))
            .assert()
            .success();
        let (stdout, stderr) = printed(&assert);
        assert_eq!(stdout, "hello HELLO tool\n");
        for line in [
            "Running build script of acme/helper",
            "Running build script (build machine) of acme/helper",
            "Running build script of acme/lib",
        ] {
            assert!(stderr.contains(line), "no `{line}` in: {stderr}");
        }
    };

    // Each later run builds from nothing, in a build directory of its
    // own: Windows may refuse to delete one a program just ran from.
    run(&["--index-path"], registry.as_os_str(), "cache");
    run(
        &[
            "--build-dir",
            "offline",
            "--offline",
            "--locked",
            "--index-path",
        ],
        registry.as_os_str(),
        "cache",
    );

    let server = super::sparse_http::TestServer::serve(registry);
    let vendor = dir.path().join("vendor");
    cabin_in(&app, &["vendor", "--locked"])
        .arg(&vendor)
        .args(["--index-url", server.url()])
        .arg("--cache-dir")
        .arg(dir.path().join("stage-cache"))
        .assert()
        .success();
    run(
        &[
            "--build-dir",
            "vendored",
            "--offline",
            "--locked",
            "--index-path",
        ],
        vendor.as_os_str(),
        "vendor-cache",
    );

    fs::remove_file(app.join("cabin.lock")).unwrap();
    run(
        &["--build-dir", "http", "--index-url"],
        server.url().as_ref(),
        "http-cache",
    );
    let requests = server.requests();
    run(
        &["--build-dir", "warm", "--index-url"],
        server.url().as_ref(),
        "http-cache",
    );
    assert_eq!(server.requests(), requests);
}

/// A respin may drop the build script.  A lockfile pinning the
/// revision before it keeps running the script that revision declares,
/// and `cabin update` moves to the revision without one.
#[test]
fn a_respin_that_drops_the_build_script_leaves_old_pins_running_it() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let registry = publish_packages_with_build_scripts(dir.path());
    let app = dir.path().join("app");
    write_registry_app(&app);
    let run = |args: &[&str]| {
        let assert = cabin_in(&app, &["run", "--index-path"])
            .arg(&registry)
            .args(args)
            .arg("--cache-dir")
            .arg(dir.path().join("cache"))
            .assert()
            .success();
        printed(&assert)
    };
    assert_eq!(run(&[]).0, "hello HELLO tool\n");

    let helper = dir.path().join("helper");
    fs::remove_file(helper.join("build.c")).unwrap();
    fs::write(
        helper.join("src/helper.c"),
        "#include <helper.h>\nconst char *greeting(void) { return \"quiet\"; }\n",
    )
    .unwrap();
    cabin()
        .args([
            "publish",
            "--no-verify",
            "--new-revision",
            "--manifest-path",
        ])
        .arg(helper.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .success();

    // A build directory of its own, so the pinned revision builds
    // from nothing.
    let (stdout, pinned) = run(&["--locked", "--build-dir", "pinned"]);
    assert_eq!(stdout, "hello HELLO tool\n");
    assert!(
        pinned.contains("Running build script of acme/helper"),
        "{pinned}"
    );

    cabin_in(&app, &["update", "--index-path"])
        .arg(&registry)
        .assert()
        .success();
    let (stdout, updated) = run(&[]);
    assert_eq!(stdout, "quiet quiet tool\n");
    assert!(!updated.contains("of acme/helper"), "{updated}");
}

/// A `build.c` in a registry package's archive that the package's
/// index entry does not declare is not run: the one here would not
/// even compile.  An entry declaring a script the archive does not
/// hold under that name is refused.
#[test]
fn a_registry_build_script_the_index_does_not_declare_is_not_run() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let index = dir.path().join("index");
    assert_fs::fixture::ChildPath::new(index.join("config.json"))
        .write_str("{\"schema\":2,\"kind\":\"file-registry\",\"packages\":\"packages\",\"archives\":\"archives\"}\n")
        .unwrap();
    let checksum = make_archive(
        &index.join("archives/dep/dep-1.0.0.zip"),
        &[
            (
                "cabin.toml",
                r#"[package]
name = "dep"
version = "1.0.0"
c-standard = "c11"

[target.dep]
type = "library"
sources = ["src/dep.c"]
"#,
            ),
            ("src/dep.c", "int dep(void) { return 0; }\n"),
            ("build.c", "#error this is not to be compiled\n"),
        ],
    );
    let revision = &checksum[..16];
    let entry = format!(
        "{{\"schema\": 1, \"name\": \"dep\", \"versions\": {{\"1.0.0\": {{\"license\": \"MIT\", \"dependencies\": {{}}, \"yanked\": false, \"standards\": {{\"targets\": {{\"dep\": {{\"interface\": {{\"c\": {{\"min\": \"c11\"}}}}}}}}}}, \"revision\": \"{revision}\", \"revisions\": {{\"{revision}\": {{\"checksum\": \"sha256:{checksum}\", \"published-at\": \"2026-01-01T00:00:00Z\", \"source\": {{\"type\": \"archive\", \"path\": \"../archives/dep/dep-1.0.0.zip\", \"format\": \"zip\"}}}}}}}}}}}}\n"
    );
    let entry_file = assert_fs::fixture::ChildPath::new(index.join("packages/dep.json"));
    entry_file.write_str(&entry).unwrap();
    let proj = assert_fs::fixture::ChildPath::new(dir.path().join("proj"));
    proj.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"

[dependencies]
dep = "1.0.0"

[target.app]
type = "executable"
sources = ["src/main.c"]
deps = ["dep:dep"]
"#,
        )
        .unwrap();
    proj.child("src/main.c")
        .write_str("int dep(void);\nint main(void) { return dep(); }\n")
        .unwrap();

    let run = || {
        cabin_in(proj.path(), &["run", "--index-path"])
            .arg(&index)
            .arg("--cache-dir")
            .arg(dir.path().join("cache"))
            .assert()
    };
    run().success().stderr(predicate::str::contains(RAN).not());

    entry_file
        .write_str(&entry.replace(
            "\"yanked\": false,",
            "\"yanked\": false, \"build-script\": \"build.cpp\",",
        ))
        .unwrap();
    run().failure().stderr(predicate::str::contains(
        "the index declares the build script `build.cpp` for package `dep`, which its archive does not hold",
    ));
}

/// A registry package's build script cannot put a file named like a
/// standard header where the package's dependents would include it.
#[test]
fn a_registry_build_script_cannot_shadow_a_standard_header() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let registry = dir.path().join("registry");
    let shadow = assert_fs::fixture::ChildPath::new(dir.path().join("shadow"));
    shadow
        .child("cabin.toml")
        .write_str(
            r#"[package]
name = "acme/shadow"
version = "1.0.0"
license = "MIT"
c-standard = "c11"

[target.shadow]
type = "library"
sources = ["src/shadow.c"]
"#,
        )
        .unwrap();
    shadow
        .child("src/shadow.c")
        .write_str("int shadow(void) { return 0; }\n")
        .unwrap();
    shadow
        .child("build.c")
        .write_str(
            r#"#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <stdlib.h>
int main(void) {
    const char *out = getenv("CABIN_OUT_DIR");
    char path[4096];
    FILE *file;
    snprintf(path, sizeof path, "%s/stdint.h", out);
    if (!(file = fopen(path, "w"))) return 1;
    fclose(file);
    if (!(file = fopen(getenv("CABIN_RESULT_FILE"), "w"))) return 1;
    fprintf(file, "include-dir shadow %s\n", out);
    return fclose(file) != 0;
}
"#,
        )
        .unwrap();
    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(shadow.path().join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .success();
    let app = assert_fs::fixture::ChildPath::new(dir.path().join("app"));
    app.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"

[dependencies]
"acme/shadow" = "^1"

[target.app]
type = "executable"
sources = ["src/main.c"]
deps = ["acme/shadow"]
"#,
        )
        .unwrap();
    app.child("src/main.c")
        .write_str("int shadow(void);\nint main(void) { return shadow(); }\n")
        .unwrap();

    cabin_in(app.path(), &["build", "--index-path"])
        .arg(&registry)
        .arg("--cache-dir")
        .arg(dir.path().join("cache"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("so `#include <stdint.h>`"));
}

/// Two builds of one build directory at once both succeed: one runs
/// the script, under the directory's lock, and the other takes its
/// result.
#[test]
fn builds_at_once_share_a_build_scripts_run() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_app(dir.path(), &header_script("\"made\"", ""));
    let runs: usize = std::thread::scope(|scope| {
        let builds: Vec<_> = (0..2)
            .map(|_| scope.spawn(|| printed(&cabin_in(dir.path(), &["build"]).assert().success())))
            .collect();
        builds
            .into_iter()
            .map(|build| {
                let (stdout, stderr) = build.join().unwrap();
                assert!(stdout.is_empty(), "{stdout}");
                stderr.matches(RAN).count()
            })
            .sum()
    });
    assert_eq!(runs, 1);
    cabin_in(dir.path(), &["run"])
        .assert()
        .success()
        .stdout(predicate::str::contains("made"));
}

/// A library can take every source from its build script, the first
/// build included.
#[test]
fn a_target_takes_every_source_from_its_build_script() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"

[target.answer]
type = "library"
sources = []
interface-c-standard = "c11"

[target.app]
type = "executable"
sources = ["src/main.c"]
deps = ["answer"]
"#,
        )
        .unwrap();
    dir.child("src/main.c")
        .write_str(
            r#"#include <stdio.h>
int answer(void);
int main(void) { printf("%d\n", answer()); return 0; }
"#,
        )
        .unwrap();
    dir.child("build.c")
        .write_str(
            r#"#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <stdlib.h>
int main(void) {
    char path[4096];
    FILE *file;
    snprintf(path, sizeof path, "%s/answer.c", getenv("CABIN_OUT_DIR"));
    if (!(file = fopen(path, "w"))) return 1;
    fputs("int answer(void) { return 42; }\n", file);
    fclose(file);
    if (!(file = fopen(getenv("CABIN_RESULT_FILE"), "w"))) return 1;
    fprintf(file, "source answer %s\n", path);
    return fclose(file) != 0;
}
"#,
        )
        .unwrap();
    for _ in 0..2 {
        cabin_in(dir.path(), &["run"])
            .assert()
            .success()
            .stdout(predicate::str::contains("42"));
    }
}

/// `sdk-src`, a C library `greet` that says `said`, built by Cabin for
/// `target` into the SDK directory `sdk`: `include/greet.h` and
/// `lib/<the archive>`.
pub(crate) fn build_greet_sdk(root: &Path, sdk: &str, said: &str, target: Option<&str>) {
    let dir = assert_fs::fixture::ChildPath::new(root);
    dir.child("sdk-src/cabin.toml")
        .write_str(
            r#"[package]
name = "greet"
version = "0.1.0"
c-standard = "c11"

[target.greet]
type = "library"
sources = ["src/greet.c"]
include-dirs = ["include"]
"#,
        )
        .unwrap();
    let header = r#"#define GREET_FROM "sdk"
#ifdef __cplusplus
extern "C"
#endif
const char *greet(void);
"#;
    dir.child("sdk-src/include/greet.h")
        .write_str(header)
        .unwrap();
    dir.child("sdk-src/src/greet.c")
        .write_str(&format!(
            "#include <greet.h>\nconst char *greet(void) {{ return \"{said}\"; }}\n"
        ))
        .unwrap();
    let mut cmd = cabin_in(&root.join("sdk-src"), &["build", "--build-dir"]);
    cmd.arg(root.join("sdk-build"));
    let mut built = root.join("sdk-build");
    if let Some(target) = target {
        cmd.args(["--target", target]);
        built.extend([".targets", target]);
    }
    cmd.assert().success();
    let archive = fs::read_dir(built.join("dev/packages/greet"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|ext| ext == "a" || ext == "lib")
        })
        .unwrap();
    // Written once: an SDK built again changes its library alone.
    let installed = dir.child(sdk).child("include/greet.h");
    if !installed.exists() {
        installed.write_str(header).unwrap();
    }
    let lib = dir.child(sdk).child("lib");
    fs::create_dir_all(lib.path()).unwrap();
    fs::copy(&archive, lib.join(archive.file_name().unwrap())).unwrap();
}

/// `app`, whose library `greet` its build script takes from the
/// pkg-config module `greet` under the feature `system`, from the
/// directory `CABIN_SDK_GREET` names when there is one, and Cabin
/// builds from the package's own source otherwise.  A C program `app`
/// and a C++ program `appxx` print whose header they saw and what the
/// library says.
pub(crate) fn write_greet_app(root: &Path) {
    let dir = assert_fs::fixture::ChildPath::new(root);
    dir.child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[features]
system = []

[target.greet]
type = "library"
sources = ["src/greet.c"]
include-dirs = ["include"]
interface-defines = ["GREET_BUNDLED"]

[target.app]
type = "executable"
sources = ["src/main.c"]
deps = ["greet"]

[target.appxx]
type = "executable"
sources = ["src/main.cc"]
deps = ["greet"]
"#,
        )
        .unwrap();
    dir.child("app/include/greet.h")
        .write_str(
            r#"#define GREET_FROM "bundled"
#ifdef __cplusplus
extern "C"
#endif
const char *greet(void);
"#,
        )
        .unwrap();
    dir.child("app/src/greet.c")
        .write_str("#include <greet.h>\nconst char *greet(void) { return \"bundled\"; }\n")
        .unwrap();
    let body = r#"
#ifdef GREET_BUNDLED
#define SEEN "the bundled"
#else
#define SEEN "an"
#endif
int main(void) { printf("%s %s: %s\n", SEEN, GREET_FROM, greet()); return 0; }
"#;
    dir.child("app/src/main.c")
        .write_str(&format!("#include <stdio.h>\n#include <greet.h>\n{body}"))
        .unwrap();
    dir.child("app/src/main.cc")
        .write_str(&format!("#include <cstdio>\n#include <greet.h>\n{body}"))
        .unwrap();
    dir.child("app/build.c")
        .write_str(
            r#"#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(void) {
    const char *sdk = getenv("CABIN_SDK_GREET");
    int msvc = strcmp(getenv("CABIN_TARGET_DIALECT"), "msvc") == 0;
    char path[4096];
    FILE *file;
    if (getenv("CABIN_FEATURE_SYSTEM")) {
        if (!(file = fopen(getenv("CABIN_RESULT_FILE"), "w"))) return 1;
        fprintf(file, "external greet\npkg-config greet greet >=1.2\n");
        return fclose(file) != 0;
    }
    if (!sdk) return 0;
    /* The script reads the SDK it is pointed at. */
    snprintf(path, sizeof path, "%s/include/greet.h", sdk);
    if (!(file = fopen(path, "r"))) return 1;
    fclose(file);
    if (!(file = fopen(getenv("CABIN_RESULT_FILE"), "w"))) return 1;
    fprintf(file, "external greet\n");
    fprintf(file, "include-dir greet %s/include\n", sdk);
    fprintf(file, "link-file greet %s/lib/%s\n", sdk, msvc ? "greet.lib" : "libgreet.a");
    return fclose(file) != 0;
}
"#,
        )
        .unwrap();
}

/// `consumer`, whose build script links the `greet` of its build
/// dependency `app`, taken from pkg-config, and has the program print
/// what that library says.
pub(crate) fn write_greet_consumer(root: &Path) {
    let dir = assert_fs::fixture::ChildPath::new(root);
    dir.child("consumer/cabin.toml")
        .write_str(
            r#"[package]
name = "consumer"
version = "0.1.0"
c-standard = "c11"

[build-dependencies]
app = { path = "../app", features = ["system"] }

[target.consumer]
type = "executable"
sources = ["src/main.c"]
"#,
        )
        .unwrap();
    dir.child("consumer/src/main.c")
        .write_str(
            "#include <stdio.h>\n#include \"said.h\"\nint main(void) { puts(SAID); return 0; }\n",
        )
        .unwrap();
    dir.child("consumer/build.c")
        .write_str(
            r##"#include <greet.h>
#include <stdio.h>
#include <stdlib.h>

int main(void) {
    char path[4096];
    FILE *file;
    snprintf(path, sizeof path, "%s/said.h", getenv("CABIN_OUT_DIR"));
    if (!(file = fopen(path, "w"))) return 1;
    fprintf(file, "#define SAID \"%s\"\n", greet());
    fclose(file);
    if (!(file = fopen(getenv("CABIN_RESULT_FILE"), "w"))) return 1;
    fprintf(file, "include-dir consumer %s\n", getenv("CABIN_OUT_DIR"));
    return fclose(file) != 0;
}
"##,
        )
        .unwrap();
}

/// Publishes the pkg-config module `greet` at `version`, which is the
/// SDK directory `sdk` of `root`.
pub(crate) fn write_greet_module(
    fixtures: &super::pkg_config::Fixtures,
    root: &Path,
    sdk: &str,
    version: &str,
) {
    let sdk = root.join(sdk);
    let sdk = sdk.display();
    fixtures.write(
        "greet",
        &format!(
            r#"{{
    "version": "{version}",
    "cflags": "-I{sdk}/include",
    "libs": "-L{sdk}/lib -lgreet"
}}"#
        ),
    );
}

/// A build script supplies a library from an SDK directory in place of
/// the one its package would build: the programs see the SDK's header,
/// not the manifest's interface, and link the SDK's file, again when
/// that file changes.
#[test]
fn a_build_script_supplies_a_library_from_an_sdk() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_greet_app(dir.path());
    let app = dir.path().join("app");
    let run = |bin: &str, sdk: bool| {
        let mut cmd = cabin_in(&app, &["run", "--bin", bin]);
        if sdk {
            cmd.env("CABIN_SDK_GREET", dir.path().join("sdk"));
        }
        printed(&cmd.assert().success())
    };

    for bin in ["app", "appxx"] {
        let (stdout, _) = run(bin, false);
        assert_eq!(stdout, "the bundled bundled: bundled\n");
    }

    build_greet_sdk(dir.path(), "sdk", "one", None);
    for bin in ["app", "appxx"] {
        let (stdout, _) = run(bin, true);
        assert_eq!(stdout, "an sdk: one\n");
    }

    // The SDK's library, all that changed, is an input of the link, not
    // of the script.
    build_greet_sdk(dir.path(), "sdk", "two", None);
    for bin in ["app", "appxx"] {
        let (stdout, relinked) = run(bin, true);
        assert_eq!(stdout, "an sdk: two\n");
        assert!(!relinked.contains(RAN), "{relinked}");
    }
}

/// A build script builds the library it supplies with the compiler and
/// the archiver Cabin tells it the build runs, started directly: the
/// program links what the script compiled against the system's headers,
/// for the same oldest macOS.
#[test]
fn a_build_script_builds_a_library_with_the_builds_own_tools() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let root = assert_fs::fixture::ChildPath::new(dir.path());
    root.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"
interface-c-standard = "c11"

[target.greet]
type = "library"
sources = []

[target.app]
type = "executable"
sources = ["src/main.c"]
deps = ["greet"]
"#,
        )
        .unwrap();
    root.child("src/main.c")
        .write_str(
            r"#include <stdio.h>
const char *greet(void);
int greet_oldest_macos(void);
int main(void) {
#ifdef __ENVIRONMENT_MAC_OS_X_VERSION_MIN_REQUIRED__
    if (greet_oldest_macos() != __ENVIRONMENT_MAC_OS_X_VERSION_MIN_REQUIRED__) return 1;
#endif
    puts(greet());
    return 0;
}
",
        )
        .unwrap();
    root.child("vendor/greet.c")
        .write_str(
            r#"#include <stdio.h>
const char *greet(void) { return "built by the script"; }
#ifdef __ENVIRONMENT_MAC_OS_X_VERSION_MIN_REQUIRED__
int greet_oldest_macos(void) { return __ENVIRONMENT_MAC_OS_X_VERSION_MIN_REQUIRED__; }
#endif
"#,
        )
        .unwrap();
    root.child("build.c")
        .write_str(
            r#"#define _POSIX_C_SOURCE 200809L
#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifdef _WIN32
#include <windows.h>
#else
#include <sys/wait.h>
#include <unistd.h>
#endif

/* Runs `program` with `argv` and waits for it, without a shell. */
static int run(const char *program, const char *const argv[]) {
#ifdef _WIN32
    /* Not `_spawnv`: confined, the compiler it starts fails now and then
       (docs/build-scripts.md, "Limits to know"). */
    static char line[32768];
    STARTUPINFOA startup = {sizeof startup};
    PROCESS_INFORMATION process;
    DWORD code = 1;
    size_t used = 0;
    size_t i;
    for (i = 0; argv[i]; i++)
        used += (size_t)snprintf(line + used, sizeof line - used, "%s\"%s\"", i ? " " : "", argv[i]);
    /* The Microsoft tools report errors on standard output, and Cabin
       shows the end of a failed script's standard error. */
    startup.dwFlags = STARTF_USESTDHANDLES;
    startup.hStdInput = GetStdHandle(STD_INPUT_HANDLE);
    startup.hStdOutput = startup.hStdError = GetStdHandle(STD_ERROR_HANDLE);
    if (!CreateProcessA(program, line, NULL, NULL, TRUE, 0, NULL, NULL, &startup, &process)) return -1;
    WaitForSingleObject(process.hProcess, INFINITE);
    GetExitCodeProcess(process.hProcess, &code);
    CloseHandle(process.hProcess);
    CloseHandle(process.hThread);
    return (int)code;
#else
    int status = 0;
    pid_t child = fork();
    if (child == 0) {
        execv(program, (char *const *)argv);
        _exit(127);
    }
    if (child < 0 || waitpid(child, &status, 0) != child || !WIFEXITED(status)) return -1;
    return WEXITSTATUS(status);
#endif
}

int main(void) {
    const char *out = getenv("CABIN_OUT_DIR");
    const char *cc = getenv("CABIN_CC");
    const char *ar = getenv("CABIN_AR");
    int msvc = strcmp(getenv("CABIN_TARGET_DIALECT"), "msvc") == 0;
    char object[4096], library[4096], object_flag[4100], library_flag[4100];
    FILE *file;
    int status;
    if (!cc || !ar) return 1;
    snprintf(object, sizeof object, "%s/greet.%s", out, msvc ? "obj" : "o");
    snprintf(library, sizeof library, "%s/%s", out, msvc ? "greet.lib" : "libgreet.a");
    snprintf(object_flag, sizeof object_flag, "/Fo%s", object);
    snprintf(library_flag, sizeof library_flag, "/OUT:%s", library);
    {
        /* `/Zl` names no C runtime, so the object links with any. */
        const char *const cl[] = {"cc", "/nologo", "/Zl", "/c", "vendor/greet.c", object_flag, NULL};
        const char *const lib[] = {"ar", "/nologo", library_flag, object, NULL};
        const char *const compile[] = {"cc", "-c", "vendor/greet.c", "-o", object, NULL};
        const char *const archive[] = {"ar", "rcs", library, object, NULL};
        if ((status = run(cc, msvc ? cl : compile)) != 0) {
            fprintf(stderr, "%s: exit status %d (0x%x)\n", cc, status, (unsigned)status);
            return 1;
        }
        if ((status = run(ar, msvc ? lib : archive)) != 0) {
            fprintf(stderr, "%s: exit status %d (0x%x)\n", ar, status, (unsigned)status);
            return 1;
        }
    }
    if (!(file = fopen(getenv("CABIN_RESULT_FILE"), "w"))) return 1;
    fprintf(file, "external greet\nlink-file greet %s\n", library);
    return fclose(file) != 0;
}
"#,
        )
        .unwrap();

    let mut run = cabin_in(dir.path(), &["run"]);
    run.env("MACOSX_DEPLOYMENT_TARGET", "13.0");
    let (stdout, _) = printed(&run.assert().success());
    assert_eq!(stdout, "built by the script\n");
}

/// A build needs the scripts of what it builds, and no other is built,
/// run, or asked what it links.  `cabin check` leaves a build
/// dependency's alone when neither the checked package nor its other
/// dependencies have one.  A build leaves alone the script of a package
/// that it plans no target of, also when that script generates the
/// package's every source, unless a build dependency reaches it.
#[test]
fn a_build_needs_only_the_build_scripts_of_what_it_builds() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["app", "gated", "made", "other", "solo"]
"#,
        )
        .unwrap();
    let generate = r##"#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <stdlib.h>
int main(void) {
    char path[4096];
    FILE *file;
    snprintf(path, sizeof path, "%s/main.c", getenv("CABIN_OUT_DIR"));
    if (!(file = fopen(path, "w"))) return 1;
    fputs("#include <stdio.h>\nint main(void) { puts(\"made\"); return 0; }\n", file);
    fclose(file);
    if (!(file = fopen(getenv("CABIN_RESULT_FILE"), "w"))) return 1;
    fprintf(file, "source made %s\n", path);
    return fclose(file) != 0;
}
"##;
    let broken = "#error not to be compiled\n";
    let listed = r#"sources = ["src/main.c"]"#;
    // Each package's script, the keys of its one executable, and the
    // rest of its manifest.
    for (name, script, target, rest) in [
        (
            "app",
            None,
            listed,
            r#"[build-dependencies]
gen = { path = "../gen" }
"#,
        ),
        ("gen", Some("int main(void) { return 0; }\n"), listed, ""),
        ("solo", None, listed, ""),
        ("made", Some(generate), "sources = []", ""),
        (
            "gated",
            Some(broken),
            r#"sources = ["src/main.c"]
required-features = ["on"]"#,
            "[features]\non = []\n",
        ),
        // Its script cannot tell which of two libraries to link.
        (
            "other",
            Some(broken),
            listed,
            r#"[build-dependencies]
two = { path = "../two" }
"#,
        ),
    ] {
        dir.child(format!("{name}/cabin.toml"))
            .write_str(&format!(
                r#"[package]
name = "{name}"
version = "0.1.0"
c-standard = "c11"

[target.{name}]
type = "executable"
{target}

{rest}"#
            ))
            .unwrap();
        dir.child(format!("{name}/src/main.c"))
            .write_str("int main(void) { return 0; }\n")
            .unwrap();
        if let Some(script) = script {
            dir.child(format!("{name}/build.c"))
                .write_str(script)
                .unwrap();
        }
    }
    dir.child("two/cabin.toml")
        .write_str(
            r#"[package]
name = "two"
version = "0.1.0"
c-standard = "c11"

[target.one]
type = "library"
sources = ["src/one.c"]

[target.another]
type = "library"
sources = ["src/another.c"]
"#,
        )
        .unwrap();
    for library in ["one", "another"] {
        dir.child(format!("two/src/{library}.c"))
            .write_str(&format!("int {library}(void) {{ return 0; }}\n"))
            .unwrap();
    }

    cabin_in(dir.path(), &["check", "-p", "app"])
        .assert()
        .success()
        .stderr(predicate::str::contains(RAN).not());

    let (_, ran) = printed(
        &cabin_in(dir.path(), &["run", "--bin", "app"])
            .assert()
            .success(),
    );
    assert!(
        ran.contains("Running build script (build machine) of gen"),
        "{ran}"
    );
    assert!(!ran.contains("build script of"), "{ran}");

    let (stdout, made) = printed(
        &cabin_in(dir.path(), &["run", "--bin", "made"])
            .assert()
            .success(),
    );
    assert!(made.contains("Running build script of made"), "{made}");
    assert_eq!(stdout, "made\n");

    // No target of `gated` is built without its feature, which leaves
    // these two nothing to build for the build machine.
    cabin_in(dir.path(), &["build", "-p", "solo", "-p", "gated"])
        .assert()
        .success();

    cabin_in(dir.path(), &["build"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("builds more than one library"));
}

/// Build scripts add no order of their own: packages that are each
/// other's build dependencies are a package cycle.
#[test]
fn build_scripts_needing_each_other_are_a_package_cycle() {
    let dir = TempDir::new().unwrap();
    for (name, other) in [("a", "b"), ("b", "a")] {
        write_app(&dir.path().join(name), "int main(void) { return 0; }\n");
        let manifest = dir.child(format!("{name}/cabin.toml"));
        let text = fs::read_to_string(manifest.path()).unwrap();
        manifest
            .write_str(&format!(
                "{}\n[build-dependencies]\n{other} = {{ path = \"../{other}\" }}\n",
                text.replace("\"app\"", &format!("\"{name}\""))
                    .replace("[target.app]", &format!("[target.{name}]"))
            ))
            .unwrap();
    }
    cabin_in(&dir.path().join("a"), &["build"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "package dependency cycle detected: a -> b -> a",
        ));
}

/// A script runs for a plan that can be built, and only an empty list of
/// sources may wait for what it generates.
#[test]
fn a_build_script_does_not_run_for_a_plan_with_an_error() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_app(dir.path(), &header_script("\"\"", ""));
    let manifest = fs::read_to_string(dir.path().join("cabin.toml")).unwrap();
    let unknown = manifest.replace(r#""src/main.c""#, r#""src/main.c", "src/main.txt""#);
    assert_ne!(unknown, manifest);
    dir.child("cabin.toml").write_str(&unknown).unwrap();
    cabin_in(dir.path(), &["build", "--manifest-path", "cabin.toml"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("src/main.txt"))
        .stderr(predicate::str::contains(RAN).not());
    let files = super::build_gc::dir_files(dir.path());
    assert!(
        !files.iter().any(|file| file.ends_with("generated.h")),
        "{files:?}"
    );
}

/// Nothing is built under a name that looks alike either.
#[cfg(target_os = "linux")]
#[test]
fn a_build_directory_that_is_not_utf8_is_refused() {
    use std::os::unix::ffi::OsStrExt as _;

    let dir = TempDir::new().unwrap();
    write_app(dir.path(), "int main(void) { return 0; }\n");
    cabin_in(dir.path(), &["build", "--manifest-path", "cabin.toml"])
        .arg("--build-dir")
        .arg(std::ffi::OsStr::from_bytes(b"out\xff"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("UTF-8"));
    dir.child("out\u{fffd}").assert(predicate::path::missing());
}

/// A build script takes a library from pkg-config in place of the one
/// its package would build.  Cabin asks pkg-config on every such build,
/// so a module that is missing or too old stops the build, the bundled
/// library never standing in, and another answer relinks the programs
/// with no run of the script.  A build dependency's library comes from
/// there as well.
#[test]
fn a_build_script_supplies_a_library_from_pkg_config() {
    use super::pkg_config::{Fixtures, cabin_with_fake_pkg_config};
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_greet_app(dir.path());
    let fixtures = Fixtures::new();
    let run = |package: &str, args: &[&str]| {
        let mut cmd = cabin_with_fake_pkg_config(&fixtures);
        cmd.current_dir(dir.path().join(package))
            .arg("run")
            .args(args);
        cmd.assert()
    };
    let app = |bin| ["--features", "system", "--bin", bin];

    if cfg!(windows) {
        // The default Windows toolchain is MSVC, which takes none of
        // pkg-config's flags.
        let (_, refused) = printed(&run("app", &app("app")).failure());
        let phrase = "`pkg-config` does not apply to an MSVC-style build";
        assert!(
            crate::standard_compat::flat_contains(&refused, phrase),
            "{refused}"
        );
        return;
    }
    let (_, missing) = printed(&run("app", &app("app")).failure());
    assert!(
        missing.contains("cabin::system_deps::package_not_found"),
        "{missing}"
    );

    build_greet_sdk(dir.path(), "sdk", "one", None);
    write_greet_module(&fixtures, dir.path(), "sdk", "1.2.3");
    for bin in ["app", "appxx"] {
        let (stdout, _) = printed(&run("app", &app(bin)).success());
        assert_eq!(stdout, "an sdk: one\n");
    }

    write_greet_module(&fixtures, dir.path(), "sdk", "1.1.0");
    let (_, old) = printed(&run("app", &app("app")).failure());
    assert!(
        old.contains("cabin::system_deps::version_mismatch") && !old.contains(RAN),
        "{old}"
    );

    build_greet_sdk(dir.path(), "sdk-two", "two", None);
    write_greet_module(&fixtures, dir.path(), "sdk-two", "1.2.3");
    let (stdout, moved) = printed(&run("app", &app("app")).success());
    assert_eq!(stdout, "an sdk: two\n");
    assert!(!moved.contains(RAN), "{moved}");

    write_greet_consumer(dir.path());
    let (stdout, _) = printed(&run("consumer", &[]).success());
    assert_eq!(stdout, "two\n");
}
