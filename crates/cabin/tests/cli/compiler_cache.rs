//! End-to-end coverage for the compiler-cache wrapper feature
//! (`ccache` / `sccache`).  The tests put fake compilers, archivers and
//! wrappers on `PATH` and inspect the metadata JSON or the error.

use super::*;

/// The package `demo`, with `tables` at the end of its manifest.
fn demo_package(tables: &str) -> TempDir {
    let dir = TempDir::new().unwrap();
    let manifest = format!(
        r#"[package]
name = "demo"
version = "0.1.0"
{tables}"#
    );
    write(dir.path(), "cabin.toml", &manifest);
    dir
}

/// A directory with a fake Clang as `c++` and a fake GNU `ar`, but no
/// wrapper.
fn fake_toolchain() -> TempDir {
    let bin = TempDir::new().unwrap();
    fake_tool_with_output(bin.path(), "c++", "clang version 17.0.6\n", "", 0);
    fake_tool_with_output(bin.path(), "ar", "GNU ar 2.40\n", "", 0);
    bin
}

/// `cabin <command>` on the package in `dir`, with `bin` as the whole
/// `PATH`.
fn cabin_on(dir: &TempDir, command: &str, bin: &TempDir) -> Command {
    let mut cmd = cabin();
    cmd.args([command, "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("PATH", bin.path());
    cmd
}

#[test]
fn metadata_reports_no_wrapper_by_default() {
    let dir = demo_package("");
    let bin = fake_toolchain();
    let value = run_json(&mut cabin_on(&dir, "metadata", &bin));
    assert!(
        value["toolchain"]["compiler_wrapper"].is_null(),
        "expected null compiler_wrapper, got: {}",
        value["toolchain"]["compiler_wrapper"],
    );
}

#[test]
fn metadata_reports_cli_selected_ccache() {
    let dir = demo_package("");
    let bin = fake_toolchain();
    fake_tool_with_output(
        bin.path(),
        "ccache",
        "ccache version 4.10.2\nFeatures: file-storage http-storage\n",
        "",
        0,
    );
    let value = run_json(cabin_on(&dir, "metadata", &bin).args(["--compiler-wrapper", "ccache"]));
    let wrapper = &value["toolchain"]["compiler_wrapper"];
    assert_eq!(wrapper["kind"].as_str(), Some("ccache"));
    assert_eq!(wrapper["source"].as_str(), Some("cli"));
    assert_eq!(wrapper["version"].as_str(), Some("4.10.2"));
}

#[test]
fn no_compiler_wrapper_overrides_manifest_selection() {
    let dir = TempDir::new().unwrap();
    // Manifest selects ccache, but `--no-compiler-wrapper`
    // wins.  The wrapper executable is intentionally absent, so
    // a regression that ignored the override would fail wrapper
    // resolution, which `metadata` reports as a warning.
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"

[build]
compiler-wrapper = "ccache"
"#,
        )
        .unwrap();
    let bin = TempDir::new().unwrap();
    let _cxx = fake_tool_with_output(bin.path(), "c++", "clang version 17.0.6\n", "", 0);
    let _ar = fake_tool_with_output(bin.path(), "ar", "GNU ar 2.40\n", "", 0);
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["--no-compiler-wrapper"])
        .env("PATH", bin.path())
        .env_remove("CXX")
        .env_remove("CC")
        .env_remove("AR")
        .env_remove("CABIN_COMPILER_WRAPPER")
        .assert()
        .success()
        .stderr(predicate::str::contains("compiler-wrapper resolution failed").not());
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert!(value["toolchain"]["compiler_wrapper"].is_null());
}

#[test]
fn manifest_build_selects_wrapper_when_no_override() {
    let dir = demo_package(
        r#"
[build]
compiler-wrapper = "sccache"
"#,
    );
    let bin = fake_toolchain();
    fake_tool_with_output(bin.path(), "sccache", "sccache 0.7.7\n", "", 0);
    let value = run_json(&mut cabin_on(&dir, "metadata", &bin));
    let wrapper = &value["toolchain"]["compiler_wrapper"];
    assert_eq!(wrapper["kind"].as_str(), Some("sccache"));
    assert_eq!(wrapper["source"].as_str(), Some("manifest"));
    assert_eq!(wrapper["version"].as_str(), Some("0.7.7"));
}

#[test]
fn env_overrides_manifest_compiler_wrapper() {
    let dir = demo_package(
        r#"
[build]
compiler-wrapper = "sccache"
"#,
    );
    let bin = fake_toolchain();
    fake_tool_with_output(bin.path(), "ccache", "ccache version 4.10.2\n", "", 0);
    fake_tool_with_output(bin.path(), "sccache", "sccache 0.7.7\n", "", 0);
    let value = run_json(cabin_on(&dir, "metadata", &bin).env("CABIN_COMPILER_WRAPPER", "ccache"));
    let wrapper = &value["toolchain"]["compiler_wrapper"];
    assert_eq!(wrapper["kind"].as_str(), Some("ccache"));
    assert_eq!(wrapper["source"].as_str(), Some("env"));
}

#[test]
fn missing_wrapper_executable_yields_clear_build_error() {
    // The command line asks for ccache, but PATH has no `ccache`:
    // the build must fail and name it rather than run without the
    // wrapper.  The fake `ninja` keeps the build from failing
    // earlier because Ninja is missing.
    let dir = TempDir::new().unwrap();
    write(
        dir.path(),
        "cabin.toml",
        r#"[package]
name = "demo"
version = "0.1.0"
cxx-standard = "c++17"

[target.demo]
type = "library"
sources = ["src/lib.cc"]
"#,
    );
    write(dir.path(), "src/lib.cc", "int demo() { return 0; }\n");
    let bin = fake_toolchain();
    fake_tool_with_output(bin.path(), "ninja", "1.11.1\n", "", 0);
    let assertion = cabin_on(&dir, "build", &bin)
        .args(["--compiler-wrapper", "ccache"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("ccache") && stderr.contains("could not be found"),
        "expected NotFound message naming ccache, got: {stderr}"
    );
}

/// The read-only commands share their toolchain preamble but not the
/// wrapper policy: `cabin metadata` reports a missing wrapper and keeps
/// going, `cabin explain build-config` refuses like a build.
#[test]
fn missing_wrapper_executable_warns_in_metadata_and_fails_explain() {
    let dir = demo_package("");
    // No ccache staged.
    let bin = fake_toolchain();

    let metadata = cabin_on(&dir, "metadata", &bin)
        .args(["--compiler-wrapper", "ccache"])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&metadata.get_output().stderr);
    assert!(
        stderr.contains("compiler-wrapper resolution failed") && stderr.contains("ccache"),
        "expected a wrapper warning, got: {stderr}"
    );
    let value: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&metadata.get_output().stdout)).unwrap();
    assert!(value["toolchain"]["compiler_wrapper"].is_null());

    let explain = cabin_on(&dir, "explain", &bin)
        .args(["--compiler-wrapper", "ccache", "build-config", "demo"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&explain.get_output().stderr);
    assert!(
        stderr.contains("ccache") && stderr.contains("could not be found"),
        "expected NotFound message naming ccache, got: {stderr}"
    );
}

#[test]
fn arbitrary_cli_executable_is_accepted() {
    let dir = demo_package("");
    let bin = fake_toolchain();
    fake_tool_with_output(bin.path(), "fastcache", "fastcache 1.2.3\n", "", 0);
    let value =
        run_json(cabin_on(&dir, "metadata", &bin).args(["--compiler-wrapper", "fastcache"]));
    assert_eq!(
        value["toolchain"]["compiler_wrapper"]["kind"].as_str(),
        Some("fastcache")
    );
}

#[test]
fn cli_flags_are_mutually_exclusive() {
    let dir = demo_package("");
    // Clap rejects the combination before Cabin looks for a tool, so
    // the test needs no fakes.
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["--compiler-wrapper", "ccache", "--no-compiler-wrapper"])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("cannot be used with '--no-compiler-wrapper'"),
        "expected mutually-exclusive error, got: {stderr}"
    );
}

#[test]
fn build_fingerprint_changes_when_wrapper_changes() {
    // The wrapper is part of the build configuration, so two
    // `cabin metadata` runs that differ only in the wrapper must
    // produce different `fingerprint` values.
    let dir = demo_package(
        r"
[features]
default = []
fast = []
",
    );
    let bin = fake_toolchain();
    fake_tool_with_output(bin.path(), "ccache", "ccache version 4.10.2\n", "", 0);
    let fingerprint = |wrapper: &[&str]| {
        let value = run_json(cabin_on(&dir, "metadata", &bin).args(wrapper));
        value["packages"][0]["configuration"]["fingerprint"]
            .as_str()
            .expect("the configuration has a fingerprint")
            .to_owned()
    };
    assert_ne!(
        fingerprint(&[]),
        fingerprint(&["--compiler-wrapper", "ccache"]),
        "fingerprint must differ when a wrapper is selected"
    );
}

#[test]
fn member_manifest_with_compiler_wrapper_is_rejected() {
    // Of the manifests, only the workspace root's may set a wrapper, so
    // a member that declares `[build] compiler-wrapper` is an error.
    let dir = TempDir::new().unwrap();
    write(
        dir.path(),
        "cabin.toml",
        r#"[workspace]
members = ["member"]

[package]
name = "root"
version = "0.1.0"
"#,
    );
    write(
        dir.path(),
        "member/cabin.toml",
        r#"[package]
name = "member"
version = "0.1.0"

[build]
compiler-wrapper = "ccache"
"#,
    );
    let bin = fake_toolchain();
    let assertion = cabin_on(&dir, "metadata", &bin).assert().failure();
    let stderr = stderr_with_wrapping_joined(&assertion);
    assert!(
        stderr.contains("package`member`at")
            && stderr.contains("compiler-wrappersettingsmayonlyappearintheworkspacerootmanifest"),
        "expected member-rejection error, got: {stderr}"
    );
}
