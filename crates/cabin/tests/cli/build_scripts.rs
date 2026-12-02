//! End-to-end coverage for build scripts: a `build.c` or `build.cpp`
//! in a package's root, built for the build machine and run confined
//! before the package's units compile.

use super::*;

const RAN: &str = "Running build script";

/// A C build script that writes `generated.h`, defining `VALUE` as the
/// string the C expression `value` gives, for the target `app`, and
/// then the result lines the C statements `report` print to `file`.
fn header_script(value: &str, report: &str) -> String {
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

/// What `cabin` printed: status lines and the program's own output on
/// standard output, then diagnostics on standard error.
pub(crate) fn printed(assert: &assert_cmd::assert::Assert) -> String {
    let output = assert.get_output();
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
    .replace("\r\n", "\n")
}

/// `lib` says "HELLO" when its build script, seeing the feature `loud`,
/// defines `LOUD` as 1, and "hello" otherwise.  `app` links `lib`
/// without the feature, and its own build script links `lib` with it,
/// as a build dependency, to generate the greeting it prints second.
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
    let printed = printed(&cabin_in(&app, &["run"]).assert().success());
    let at = |line: &str| {
        printed
            .find(line)
            .unwrap_or_else(|| panic!("no `{line}` in: {printed}"))
    };
    at("\nhello HELLO\n");
    // The script of the build machine's `lib` ran before the script
    // that links that `lib`.
    assert!(
        at("Running build script (build machine) of lib") < at("Running build script of app"),
        "{printed}"
    );
    at("Running build script of lib");
    let profile = app.join("build/dev");
    for run in ["packages/lib", "build-machine/packages/lib", "packages/app"] {
        assert!(
            profile.join(run).join(".build-script/stamp").is_file(),
            "{run}"
        );
    }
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

    let printed_by = |args: &[&str]| printed(&cabin_in(&app, args).assert().success());
    assert!(printed_by(&["run"]).contains("\nnone\n"));
    assert!(!built("gen").exists());
    for (feature, says) in [("codegen", "quiet"), ("loud", "LOUD")] {
        let printed = printed_by(&["run", "--features", feature]);
        assert!(printed.contains("\ntool\n"), "{printed}");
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
        if (mode == 'f') { fputs("the widget is missing\n", stderr); return 3; }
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

    mode.write_str("fail").unwrap();
    for _ in 0..2 {
        let printed = printed(&cabin_in(dir.path(), &["build"]).assert().failure());
        for expected in [RAN, "cabin::build_script::error", "the widget is missing"] {
            assert!(printed.contains(expected), "{printed}");
        }
        assert!(!stamp.exists());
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
    let assert = cabin_in(dir.path(), &["build"]).assert().success();
    assert!(printed(&assert).contains(RAN));
}

/// A script runs again when its source, its package's features, a file
/// it named, or a `CABIN_SDK_*` variable changes, and not otherwise;
/// when it writes what it wrote before, nothing compiles again.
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

    let first = build(&["run"], None);
    assert!(
        first.contains(RAN) && first.contains("\nv1:none\n"),
        "{first}"
    );

    let unchanged = build(&["build"], None);
    assert!(
        !unchanged.contains(RAN) && !unchanged.contains("Compiling"),
        "{unchanged}"
    );

    dir.child("notes.txt").write_str("unwatched").unwrap();
    let unwatched = build(&["build"], None);
    assert!(!unwatched.contains(RAN), "{unwatched}");

    dir.child("watched.txt").write_str("two").unwrap();
    let watched = build(&["build"], None);
    assert!(
        watched.contains(RAN) && !watched.contains("Compiling"),
        "{watched}"
    );

    let feature = build(&["build", "--features", "extra"], None);
    assert!(feature.contains(RAN), "{feature}");

    dir.child("build.c").write_str(&script("v2")).unwrap();
    let source = build(&["run", "--features", "extra"], None);
    assert!(
        source.contains(RAN) && source.contains("\nv2:none\n"),
        "{source}"
    );

    let sdk = build(&["run", "--features", "extra"], Some("two"));
    assert!(sdk.contains(RAN) && sdk.contains("\nv2:two\n"), "{sdk}");
}

/// Only the building commands build and run a build script, `cabin
/// check` among them, and publishing is not one; a root holding both
/// spellings is refused; and a file of another name is no build script.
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

    // Publishing declares the script without building it either.
    let registry = TempDir::new().unwrap();
    let manifest = fs::read_to_string(dir.path().join("cabin.toml")).unwrap();
    dir.child("cabin.toml")
        .write_str(&manifest.replace("name = \"app\"", "name = \"acme/app\"\nlicense = \"MIT\""))
        .unwrap();
    cabin_in(dir.path(), &["publish", "--dry-run"])
        .assert()
        .success();
    cabin_in(dir.path(), &["publish", "--registry-dir"])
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
    assert!(!dir.path().join("build/dev/build.ninja").exists());
}

/// A script reads its package but for what an archive of it leaves
/// out, writes nowhere in it, and sees none of the user's credentials.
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
            .args(["publish", "--manifest-path"])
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
/// fixed, from a vendored copy, and from an HTTP registry into an
/// empty cache.  `include` does not list the script, which is archived
/// regardless.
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
        let printed = printed(&assert);
        for line in [
            "\nhello HELLO tool\n",
            "Running build script of acme/helper",
            "Running build script (build machine) of acme/helper",
            "Running build script of acme/lib",
        ] {
            assert!(printed.contains(line), "no `{line}` in: {printed}");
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

    let vendor = dir.path().join("vendor");
    cabin_in(&app, &["vendor", "--vendor-dir"])
        .arg(&vendor)
        .arg("--index-path")
        .arg(&registry)
        .arg("--cache-dir")
        .arg(dir.path().join("cache"))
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
    let server = super::sparse_http::TestServer::serve(registry);
    run(
        &["--build-dir", "http", "--index-url"],
        server.url().as_ref(),
        "http-cache",
    );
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
    assert!(run(&[]).contains("\nhello HELLO tool\n"));

    let helper = dir.path().join("helper");
    fs::remove_file(helper.join("build.c")).unwrap();
    fs::write(
        helper.join("src/helper.c"),
        "#include <helper.h>\nconst char *greeting(void) { return \"quiet\"; }\n",
    )
    .unwrap();
    cabin()
        .args(["publish", "--new-revision", "--manifest-path"])
        .arg(helper.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .success();

    // A build directory of its own, so the pinned revision builds
    // from nothing.
    let pinned = run(&["--locked", "--build-dir", "pinned"]);
    assert!(pinned.contains("\nhello HELLO tool\n"), "{pinned}");
    assert!(
        pinned.contains("Running build script of acme/helper"),
        "{pinned}"
    );

    cabin_in(&app, &["update", "--index-path"])
        .arg(&registry)
        .assert()
        .success();
    let updated = run(&[]);
    assert!(updated.contains("\nquiet quiet tool\n"), "{updated}");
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
        "{{\"schema\": 1, \"name\": \"dep\", \"versions\": {{\"1.0.0\": {{\"dependencies\": {{}}, \"yanked\": false, \"standards\": {{\"targets\": {{\"dep\": {{\"interface\": {{\"c\": {{\"min\": \"c11\"}}}}}}}}}}, \"revision\": \"{revision}\", \"revisions\": {{\"{revision}\": {{\"checksum\": \"sha256:{checksum}\", \"published-at\": \"2026-01-01T00:00:00Z\", \"source\": {{\"type\": \"archive\", \"path\": \"../archives/dep/dep-1.0.0.zip\", \"format\": \"zip\"}}}}}}}}}}}}\n"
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
    assert!(!printed(&run().success()).contains(RAN));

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
        .args(["publish", "--manifest-path"])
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
            .map(|build| usize::from(build.join().unwrap().contains(RAN)))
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
        let bundled = run(bin, false);
        assert!(
            bundled.contains("\nthe bundled bundled: bundled\n"),
            "{bundled}"
        );
    }

    build_greet_sdk(dir.path(), "sdk", "one", None);
    for bin in ["app", "appxx"] {
        let supplied = run(bin, true);
        assert!(supplied.contains("\nan sdk: one\n"), "{supplied}");
    }

    // The SDK's library, all that changed, is an input of the link, not
    // of the script.
    build_greet_sdk(dir.path(), "sdk", "two", None);
    for bin in ["app", "appxx"] {
        let relinked = run(bin, true);
        assert!(
            relinked.contains("\nan sdk: two\n") && !relinked.contains(RAN),
            "{relinked}"
        );
    }
}

/// PROBE (never merge): the package of the tools test, with `build_c`
/// as its build script.
fn write_tools_package(root: &Path, build_c: &str) {
    let root = assert_fs::fixture::ChildPath::new(root);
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
int main(void) { puts(greet()); return 0; }
",
        )
        .unwrap();
    root.child("vendor/greet.c")
        .write_str(
            r#"#include <stdio.h>
const char *greet(void) { return "built by the script"; }
"#,
        )
        .unwrap();
    root.child("build.c").write_str(build_c).unwrap();
}

/// PROBE (never merge): the tools test's script.  `PROBE_SPAWN`, defined
/// ahead of it, picks `_spawnv` (1) or `CreateProcess` (0) on Windows.
const TOOLS_SCRIPT: &str = r#"#define _POSIX_C_SOURCE 200809L
#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifdef _WIN32
#include <windows.h>
#include <process.h>
#else
#include <sys/wait.h>
#include <unistd.h>
#endif

/* Runs `program` with `argv` and waits for it, without a shell. */
static int run(const char *program, const char *const argv[]) {
#ifdef _WIN32
#if PROBE_SPAWN
    /* `_spawnv` passes the arguments on unquoted. */
    char quoted[8][4200];
    const char *args[8];
    size_t count = 0;
    for (; argv[count]; count++) {
        snprintf(quoted[count], sizeof quoted[count], "\"%s\"", argv[count]);
        args[count] = quoted[count];
    }
    args[count] = NULL;
    return (int)_spawnv(_P_WAIT, program, args);
#else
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
#endif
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
            fprintf(stderr, "PROBE-TOOL %s: exit status %d (0x%x)\n", cc, status, (unsigned)status);
            return 1;
        }
        if ((status = run(ar, msvc ? lib : archive)) != 0) {
            fprintf(stderr, "PROBE-TOOL %s: exit status %d (0x%x)\n", ar, status, (unsigned)status);
            return 1;
        }
    }
    if (!(file = fopen(getenv("CABIN_RESULT_FILE"), "w"))) return 1;
    fprintf(file, "external greet\nlink-file greet %s\n", library);
    return fclose(file) != 0;
}
"#;

fn tools_test(spawn: &str) {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_tools_package(
        dir.path(),
        &["#define PROBE_SPAWN ", spawn, "\n", TOOLS_SCRIPT].concat(),
    );
    let ran = printed(&cabin_in(dir.path(), &["run"]).assert().success());
    assert!(ran.contains("\nbuilt by the script\n"), "{ran}");
}

/// A build script builds the library it supplies with the compiler and
/// the archiver Cabin tells it the build runs, started directly: the
/// program links what the script compiled against the system's headers.
#[test]
fn a_build_script_builds_a_library_with_the_builds_own_tools() {
    tools_test("0");
}

/// PROBE (never merge): the same, starting the tools with `_spawnv`.
#[test]
fn probe_control_spawnv_tools() {
    tools_test("1");
}

/// PROBE (never merge): starts the compiler 40 times each way in one
/// confined run, and reports the starts that failed.
#[cfg(windows)]
const PROBE_AB_SCRIPT: &str = r#"#define _CRT_SECURE_NO_WARNINGS
#include <windows.h>
#include <io.h>
#include <process.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define RUNS 40
#define KEPT 6
#define METHODS 4

/* `table`: the file-handle table `_spawnv` hands a program, passed by
   hand.  `lax`: strict handle checks turned off for the program. */
static const char *const METHOD[METHODS] = {"spawnv", "create", "create+table", "create+table+lax"};

struct tally {
    int failed;
    unsigned long long passed_ms;
    long strict;
    char detail[KEPT][72];
};

/* What the C runtime passes in `lpReserved2` for a program whose first
   three descriptors are its only open ones. */
#pragma pack(push, 1)
struct inherited {
    int count;
    unsigned char flags[3];
    HANDLE handles[3];
};
#pragma pack(pop)

static struct inherited table;

static unsigned start(int method, const char *program, const char *const argv[], long *strict) {
    if (method == 0) {
        char quoted[8][4200];
        const char *args[8];
        size_t count = 0;
        for (; argv[count]; count++) {
            snprintf(quoted[count], sizeof quoted[count], "\"%s\"", argv[count]);
            args[count] = quoted[count];
        }
        args[count] = NULL;
        return (unsigned)_spawnv(_P_WAIT, program, args);
    } else {
        static char line[32768];
        static void *attributes[32];
        STARTUPINFOEXA startup;
        PROCESS_INFORMATION process;
        PROCESS_MITIGATION_STRICT_HANDLE_CHECK_POLICY policy;
        DWORD64 lax = PROCESS_CREATION_MITIGATION_POLICY_STRICT_HANDLE_CHECKS_ALWAYS_OFF;
        DWORD flags = 0;
        DWORD code = 0xfffffffd;
        SIZE_T size = sizeof attributes;
        size_t used = 0;
        size_t i;
        memset(&startup, 0, sizeof startup);
        startup.StartupInfo.cb = sizeof startup.StartupInfo;
        for (i = 0; argv[i]; i++)
            used += (size_t)snprintf(line + used, sizeof line - used, "%s\"%s\"", i ? " " : "", argv[i]);
        if (method >= 2) {
            /* As the runtime fills it: open, text, and a device or a pipe. */
            table.count = 3;
            for (i = 0; i < 3; i++) {
                HANDLE handle = (HANDLE)_get_osfhandle((int)i);
                DWORD type = FILE_TYPE_CHAR;
                if (handle != INVALID_HANDLE_VALUE && handle != (HANDLE)(intptr_t)-2)
                    type = GetFileType(handle) & 0xff;
                table.flags[i] = (unsigned char)(0x81 | (type == FILE_TYPE_CHAR ? 0x40 : 0) |
                                                 (type == FILE_TYPE_PIPE ? 0x08 : 0));
                table.handles[i] = handle;
            }
            startup.StartupInfo.cbReserved2 = (WORD)sizeof table;
            startup.StartupInfo.lpReserved2 = (LPBYTE)&table;
        }
        if (method == 3) {
            startup.StartupInfo.cb = sizeof startup;
            startup.lpAttributeList = (LPPROC_THREAD_ATTRIBUTE_LIST)attributes;
            flags = EXTENDED_STARTUPINFO_PRESENT;
            if (!InitializeProcThreadAttributeList(startup.lpAttributeList, 1, 0, &size) ||
                !UpdateProcThreadAttribute(startup.lpAttributeList, 0,
                                           PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, &lax,
                                           sizeof lax, NULL, NULL))
                return 0xfffffffc;
        }
        if (!CreateProcessA(program, line, NULL, NULL, TRUE, flags, NULL, NULL,
                            &startup.StartupInfo, &process))
            return 0xfffffffe;
        memset(&policy, 0, sizeof policy);
        if (GetProcessMitigationPolicy(process.hProcess, ProcessStrictHandleCheckPolicy, &policy,
                                       sizeof policy))
            *strict = (long)policy.Flags;
        WaitForSingleObject(process.hProcess, INFINITE);
        GetExitCodeProcess(process.hProcess, &code);
        CloseHandle(process.hProcess);
        CloseHandle(process.hThread);
        if (method == 3) DeleteProcThreadAttributeList(startup.lpAttributeList);
        return code;
    }
}

int main(void) {
    const char *out = getenv("CABIN_OUT_DIR");
    const char *cc = getenv("CABIN_CC");
    static struct tally tallies[METHODS];
    char object[4096], object_flag[4100];
    int run, turn, method, kept;
    snprintf(object, sizeof object, "%s/greet.obj", out);
    snprintf(object_flag, sizeof object_flag, "/Fo%s", object);
    for (method = 0; method < METHODS; method++) tallies[method].strict = -1;
    {
        const char *const cl[] = {"cc", "/nologo", "/Zl", "/c", "vendor/greet.c", object_flag, NULL};
        /* The ways take turns at going first. */
        for (run = 0; run < RUNS; run++) {
            for (turn = 0; turn < METHODS; turn++) {
                struct tally *tally;
                ULONGLONG began, took;
                unsigned status;
                int made;
                method = (run + turn) % METHODS;
                tally = &tallies[method];
                DeleteFileA(object);
                began = GetTickCount64();
                status = start(method, cc, cl, &tally->strict);
                took = GetTickCount64() - began;
                made = GetFileAttributesA(object) != INVALID_FILE_ATTRIBUTES;
                if (status == 0 && made) {
                    tally->passed_ms += took;
                    continue;
                }
                if (tally->failed < KEPT)
                    snprintf(tally->detail[tally->failed], sizeof tally->detail[0],
                             " [run=%d status=0x%x ms=%llu made=%d]", run, status, took, made);
                tally->failed++;
            }
        }
    }
    fprintf(stderr, "\nPROBE-AB tmp=%s table=[%02x:%p %02x:%p %02x:%p] std=[%p %p %p]\n",
            getenv("TMP"), table.flags[0], (void *)table.handles[0], table.flags[1],
            (void *)table.handles[1], table.flags[2], (void *)table.handles[2],
            (void *)GetStdHandle(STD_INPUT_HANDLE), (void *)GetStdHandle(STD_OUTPUT_HANDLE),
            (void *)GetStdHandle(STD_ERROR_HANDLE));
    for (method = 0; method < METHODS; method++) {
        const struct tally *tally = &tallies[method];
        int passed = RUNS - tally->failed;
        fprintf(stderr, "PROBE-AB cl %s runs=%d failed=%d strict=%ld passed-ms=%llu", METHOD[method],
                RUNS, tally->failed, tally->strict, passed ? tally->passed_ms / passed : 0);
        for (kept = 0; kept < tally->failed && kept < KEPT; kept++) fputs(tally->detail[kept], stderr);
        fputc('\n', stderr);
    }
    return 1;
}
"#;

/// PROBE (never merge): runs [`PROBE_AB_SCRIPT`] again and again for 36
/// minutes, printing each run's report.
#[cfg(windows)]
fn probe_ab() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_tools_package(dir.path(), PROBE_AB_SCRIPT);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(36 * 60);
    let mut round = 0;
    while std::time::Instant::now() < deadline {
        round += 1;
        let output = cabin_in(dir.path(), &["build"]).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        let lines: Vec<_> = stderr
            .lines()
            .filter(|line| line.contains("PROBE-AB"))
            .collect();
        if lines.is_empty() {
            println!(
                "PROBE-AB round {round} NO SUMMARY {:?}\n{stderr}",
                output.status
            );
        }
        for line in lines {
            println!("round {round}: {}", line.trim_start_matches([' ', '│']));
        }
    }
}

#[cfg(windows)]
#[test]
#[ignore = "probe"]
fn probe_ab_1() {
    probe_ab();
}

#[cfg(windows)]
#[test]
#[ignore = "probe"]
fn probe_ab_2() {
    probe_ab();
}

#[cfg(windows)]
#[test]
#[ignore = "probe"]
fn probe_ab_3() {
    probe_ab();
}

#[cfg(windows)]
#[test]
#[ignore = "probe"]
fn probe_ab_4() {
    probe_ab();
}

/// A build needs the scripts of what it builds, and no other is built,
/// run, or asked what it links: `cabin check` leaves a build
/// dependency's alone when no script links it, and a build leaves alone
/// the script of a package it plans no target of, also when its own
/// script generates its every source.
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

    let checked = printed(
        &cabin_in(dir.path(), &["check", "-p", "app"])
            .assert()
            .success(),
    );
    assert!(!checked.contains(RAN), "{checked}");

    let ran = printed(
        &cabin_in(dir.path(), &["run", "--bin", "app"])
            .assert()
            .success(),
    );
    assert!(
        ran.contains("Running build script (build machine) of gen"),
        "{ran}"
    );
    assert!(!ran.contains("build script of"), "{ran}");

    let made = printed(
        &cabin_in(dir.path(), &["run", "--bin", "made"])
            .assert()
            .success(),
    );
    assert!(made.contains("Running build script of made"), "{made}");
    assert!(made.contains("\nmade\n"), "{made}");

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

/// A build script takes a library from pkg-config in place of the one
/// its package would build.  Cabin asks pkg-config on every command, so
/// a module that is missing or too old stops the build, the bundled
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
        let refused = printed(&run("app", &app("app")).failure());
        let phrase = "`pkg-config` does not apply to an MSVC-style build";
        assert!(
            crate::standard_compat::flat_contains(&refused, phrase),
            "{refused}"
        );
        return;
    }
    let missing = printed(&run("app", &app("app")).failure());
    assert!(
        missing.contains("cabin::system_deps::package_not_found"),
        "{missing}"
    );

    build_greet_sdk(dir.path(), "sdk", "one", None);
    write_greet_module(&fixtures, dir.path(), "sdk", "1.2.3");
    for bin in ["app", "appxx"] {
        let supplied = printed(&run("app", &app(bin)).success());
        assert!(supplied.contains("\nan sdk: one\n"), "{supplied}");
    }

    write_greet_module(&fixtures, dir.path(), "sdk", "1.1.0");
    let old = printed(&run("app", &app("app")).failure());
    assert!(
        old.contains("cabin::system_deps::version_mismatch") && !old.contains(RAN),
        "{old}"
    );

    build_greet_sdk(dir.path(), "sdk-two", "two", None);
    write_greet_module(&fixtures, dir.path(), "sdk-two", "1.2.3");
    let moved = printed(&run("app", &app("app")).success());
    assert!(
        moved.contains("\nan sdk: two\n") && !moved.contains(RAN),
        "{moved}"
    );

    write_greet_consumer(dir.path());
    let said = printed(&run("consumer", &[]).success());
    assert!(said.contains("\ntwo\n"), "{said}");
}
