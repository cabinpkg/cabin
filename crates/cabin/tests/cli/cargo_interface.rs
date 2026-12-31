use super::*;
use std::path::{Path, PathBuf};

/// `main.cc` that prints argv (one arg per line), the injected
/// `CABIN_PACKAGE_NAME` / `CABIN_PROFILE`, and whether either
/// credential env var reached it, so one run checks `--` arg
/// forwarding, the `CABIN_*` overlay, and credential scrubbing.
const ARGV_AND_ENV_MAIN_CC: &str = r#"
#include <cstdio>
#include <cstdlib>
int main(int argc, char** argv) {
    for (int i = 1; i < argc; ++i) {
        std::printf("ARG %d %s\n", i, argv[i]);
    }
    if (const char* p = std::getenv("CABIN_PACKAGE_NAME")) {
        std::printf("PKG %s\n", p);
    }
    if (const char* p = std::getenv("CABIN_PROFILE")) {
        std::printf("PROFILE %s\n", p);
    }
    if (std::getenv("CABIN_REGISTRY_TOKEN") != nullptr) {
        std::printf("LEAK CABIN_REGISTRY_TOKEN\n");
    } else {
        std::printf("ABSENT CABIN_REGISTRY_TOKEN\n");
    }
    if (std::getenv("ACTIONS_ID_TOKEN_REQUEST_TOKEN") != nullptr) {
        std::printf("LEAK ACTIONS_ID_TOKEN_REQUEST_TOKEN\n");
    } else {
        std::printf("ABSENT ACTIONS_ID_TOKEN_REQUEST_TOKEN\n");
    }
    return 0;
}
"#;

fn write_run_fixture(root: &Path, package: &str, target: &str) {
    assert_fs::fixture::ChildPath::new(root.join("cabin.toml"))
        .write_str(&format!(
            r#"[package]
name = "{package}"
version = "0.1.0"
cxx-standard = "c++17"

[target.{target}]
type = "executable"
sources = ["src/main.cc"]
"#
        ))
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join("src/main.cc"))
        .write_str(ARGV_AND_ENV_MAIN_CC)
        .unwrap();
}

#[test]
fn run_executes_default_binary_and_forwards_trailing_args() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_run_fixture(dir.path(), "demo", "demo_app");
    let output = cabin()
        .args(["run", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        // The credentials must be scrubbed from the spawned
        // program's environment even when the invocation carries
        // them.
        .env("CABIN_REGISTRY_TOKEN", "cabin_secretToken1234")
        .env("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "runner-oidc-secret")
        .args(["--", "--version", "second"])
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        [
            "ARG 1 --version",
            "ARG 2 second",
            "PKG demo",
            "PROFILE dev",
            "ABSENT CABIN_REGISTRY_TOKEN",
            "ABSENT ACTIONS_ID_TOKEN_REQUEST_TOKEN",
        ]
    );
}

#[test]
fn run_gives_the_program_the_package_environment() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_run_fixture(dir.path(), "demo", "demo_app");
    dir.child("src/main.cc")
        .write_str(
            r#"#include <cstdio>
#include <cstdlib>
int main() {
    const char* names[] = {"CABIN_PACKAGE_NAME", "CABIN_PACKAGE_VERSION", "CABIN_PROFILE",
                           "CABIN_MANIFEST_DIR", "CABIN_MANIFEST_PATH", "CABIN_BUILD_DIR",
                           "CABIN_BUILD_DIRS_IN_USE", "CABIN_PROFILE_DIR"};
    for (const char* name : names) {
        const char* value = std::getenv(name);
        std::printf("%s\n", value != nullptr ? value : "");
    }
    return 0;
}
"#,
        )
        .unwrap();
    let output = cabin()
        .args(["run", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .env_remove("CABIN_BUILD_DIRS_IN_USE")
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 8, "got: {stdout}");
    assert_eq!(lines[..3], ["demo", "0.1.0", "dev"]);
    let canonical = |path: &Path| std::fs::canonicalize(path).unwrap();
    let build = canonical(&dir.path().join("build"));
    for (line, expected) in [
        (lines[3], dir.path().to_path_buf()),
        (lines[4], dir.path().join("cabin.toml")),
        (lines[5], build.clone()),
        (lines[6], build.clone()),
    ] {
        assert_eq!(canonical(Path::new(line)), canonical(&expected));
    }
    let profile_dir = canonical(Path::new(lines[7]));
    assert!(profile_dir.starts_with(&build), "got: {stdout}");
    assert!(profile_dir.ends_with("dev"), "got: {stdout}");
    assert!(profile_dir.join("build.ninja").is_file(), "got: {stdout}");
}

#[test]
fn run_does_not_materialize_dev_dependencies() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"
cxx-standard = "c++17"

[dev-dependencies]
test_only = "1.0.0"

[target.demo]
type = "executable"
sources = ["src/main.cc"]
"#,
        )
        .unwrap();
    dir.child("src/main.cc")
        .write_str(ARGV_AND_ENV_MAIN_CC)
        .unwrap();

    let output = cabin()
        .args(["run", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("PKG demo"), "got: {stdout}");
}

#[test]
fn run_with_bin_flag_picks_named_target() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "two-bins"
version = "0.1.0"
cxx-standard = "c++17"

[target.alpha]
type = "executable"
sources = ["src/alpha.cc"]

[target.beta]
type = "executable"
sources = ["src/beta.cc"]
"#,
        )
        .unwrap();
    dir.child("src/alpha.cc")
        .write_str("#include <cstdio>\nint main() { std::printf(\"WHICH alpha\\n\"); return 0; }\n")
        .unwrap();
    dir.child("src/beta.cc")
        .write_str("#include <cstdio>\nint main() { std::printf(\"WHICH beta\\n\"); return 0; }\n")
        .unwrap();
    let output = cabin()
        .args(["run", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .args(["--bin", "beta"])
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("WHICH beta"), "got: {stdout}");
}

#[test]
fn run_in_pure_workspace_runs_selected_package() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/app"]
"#,
        )
        .unwrap();
    dir.child("packages/app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[features]
default = []
fast = []

[target.app]
type = "executable"
sources = ["src/main.cc"]
"#,
        )
        .unwrap();
    dir.child("packages/app/src/main.cc")
        .write_str(ARGV_AND_ENV_MAIN_CC)
        .unwrap();
    let output = cabin()
        .args(["run", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .args(["--package", "app", "--features", "fast"])
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.contains("PKG app"),
        "the selected package's binary should have run: {stdout}"
    );
}

#[test]
fn run_without_bin_when_multiple_executables_errors() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "ambiguous"
version = "0.1.0"
cxx-standard = "c++17"

[target.alpha]
type = "executable"
sources = ["src/main.cc"]

[target.beta]
type = "executable"
sources = ["src/main.cc"]
"#,
        )
        .unwrap();
    dir.child("src/main.cc").write_str(HELLO_MAIN_CC).unwrap();
    let assertion = cabin()
        .args(["run", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("multiple `executable` targets"),
        "expected ambiguous-executable error, got: {stderr}"
    );
}

#[test]
fn run_unknown_bin_returns_actionable_error() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_run_fixture(dir.path(), "demo", "demo_app");
    let assertion = cabin()
        .args(["run", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .args(["--bin", "missing"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("`missing`") && stderr.contains("not found"),
        "expected --bin missing error, got: {stderr}"
    );
}

#[test]
fn run_for_c_executable_target() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "c-app"
version = "0.1.0"
c-standard = "c11"

[target.c_app]
type = "executable"
sources = ["src/main.c"]
"#,
        )
        .unwrap();
    dir.child("src/main.c")

            .write_str("#include <stdio.h>\nint main(int argc, char** argv) { (void)argc; (void)argv; puts(\"c-ok\"); return 0; }\n")

            .unwrap();
    let output = cabin()
        .args(["run", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("c-ok"), "got: {stdout}");
}

#[test]
fn run_for_mixed_c_and_cpp_executable_target() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "mixed-app"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.mixed_app]
type = "executable"
sources = ["src/main.cc", "src/util.c"]
"#,
        )
        .unwrap();
    dir.child("src/util.c")
        .write_str("int util_value(void) { return 42; }\n")
        .unwrap();
    dir.child("src/main.cc")
        .write_str(
            r#"#include <cstdio>
extern "C" int util_value();
int main() { std::printf("util=%d\n", util_value()); return 0; }
"#,
        )
        .unwrap();
    let output = cabin()
        .args(["run", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("util=42"), "got: {stdout}");
}

#[test]
fn cabin_build_dir_env_var_overrides_default_directory() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_run_fixture(dir.path(), "envbin", "envbin");
    let custom_dir: PathBuf = dir.path().join("custom-build");
    cabin()
        .env("CABIN_BUILD_DIR", &custom_dir)
        .args(["build", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .success();
    assert!(
        custom_dir.join("dev/build.ninja").is_file(),
        "expected build.ninja under {}",
        custom_dir.display()
    );
    assert!(
        !dir.path().join("build/dev/build.ninja").is_file(),
        "default `build/` should not have been created"
    );
}

/// `--target-dir` is not a Cargo compatibility alias: `--target`
/// selects the platform triple and `--build-dir` the output directory.
#[test]
fn target_dir_is_not_a_cabin_alias() {
    let assertion = cabin()
        .args(["build", "--target-dir", "out"])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("--target-dir"),
        "reserved flag was not diagnosed: {stderr}"
    );
}

#[test]
fn cli_build_dir_flag_wins_over_cabin_build_dir_env() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_run_fixture(dir.path(), "winflag", "winflag");
    let env_dir = dir.path().join("env-build");
    let cli_dir = dir.path().join("cli-build");
    cabin()
        .env("CABIN_BUILD_DIR", &env_dir)
        .args(["build", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(&cli_dir)
        .assert()
        .success();
    assert!(
        cli_dir.join("dev/build.ninja").is_file(),
        "CLI flag must win — expected build.ninja under {}",
        cli_dir.display()
    );
    assert!(
        !env_dir.exists(),
        "env-supplied build dir should not have been used"
    );
}

/// An explicit `--build-dir build`, which spells the built-in
/// default, must still beat `CABIN_BUILD_DIR`.  Precedence keys on
/// whether the flag was passed (`resolve_build_dir_with_env`); a
/// clap default would make the two indistinguishable.
#[test]
fn cli_build_dir_default_literal_wins_over_cabin_build_dir_env() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_run_fixture(dir.path(), "explicit_default", "explicit_default");
    let env_dir = dir.path().join("env-build");
    cabin()
        .current_dir(dir.path())
        .env("CABIN_BUILD_DIR", &env_dir)
        .args(["build", "--build-dir", "build"])
        .assert()
        .success();
    assert!(
        dir.path().join("build/dev/build.ninja").is_file(),
        "explicit `--build-dir build` must win — expected build.ninja under build/dev/"
    );
    assert!(
        !env_dir.exists(),
        "env-supplied build dir should not have been used"
    );
}

#[test]
fn cabin_net_offline_env_var_blocks_url_index() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "needs-fmt"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"
"#,
        )
        .unwrap();
    let assertion = cabin()
        .env("CABIN_NET_OFFLINE", "1")
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--index-url")
        .arg("https://example.com/index")
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("may not use the network"),
        "expected offline diagnostic, got: {stderr}"
    );
}

#[test]
fn invalid_cabin_net_offline_env_value_is_rejected() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "needs-fmt"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"
"#,
        )
        .unwrap();
    dir.child("index/fmt.json").write_str(FMT_INDEX).unwrap();
    let assertion = cabin()
        .env("CABIN_NET_OFFLINE", "nope")
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("CABIN_NET_OFFLINE") && stderr.contains("nope"),
        "invalid offline env diagnostic should name the variable and value: {stderr}"
    );
}

#[test]
fn cabin_run_exits_with_program_status_code() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "exit-code"
version = "0.1.0"
cxx-standard = "c++17"

[target.exit_code]
type = "executable"
sources = ["src/main.cc"]
"#,
        )
        .unwrap();
    dir.child("src/main.cc")
        .write_str("int main() { return 42; }\n")
        .unwrap();
    let output = cabin()
        .args(["run", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .failure()
        .get_output()
        .clone();
    assert_eq!(output.status.code(), Some(42));
}

#[cfg(unix)]
#[test]
fn cabin_run_reports_the_signal_that_ended_the_program() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "killed"
version = "0.1.0"
cxx-standard = "c++17"

[target.killed]
type = "executable"
sources = ["src/main.cc"]
"#,
        )
        .unwrap();
    dir.child("src/main.cc")
        .write_str(
            r#"#include <csignal>
#include <cstdio>
int main() {
    std::puts("before-signal");
    std::fflush(stdout);
    std::raise(SIGTERM);
}
"#,
        )
        .unwrap();
    cabin()
        .args(["run", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .code(1)
        .stdout(predicate::str::contains("before-signal"))
        .stderr(predicate::str::contains(
            "packages/killed/killed` did not exit normally",
        ))
        .stderr(predicate::str::contains("SIGTERM"));
}
