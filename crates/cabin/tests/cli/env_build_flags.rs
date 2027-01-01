use serde_json::json;

use super::*;

/// `metadata`'s JSON view exposes per-package build flags
/// under `toolchain.build_flags_per_package`.  Returns the
/// first package's block; tests in this module declare one
/// primary package.
fn package_build_flags(view: &serde_json::Value) -> &serde_json::Value {
    let per_package = view["toolchain"]["build_flags_per_package"]
        .as_object()
        .expect("toolchain.build_flags_per_package object");
    per_package
        .values()
        .next()
        .expect("at least one package with build flags")
}

/// Read the build-configuration fingerprint of the
/// (sole) primary package via `cabin explain build-config`.
/// `metadata`'s JSON view exposes a package's configuration
/// only when it declares features or a language setting (a
/// standard or `gnu-extensions`); `explain build-config` always
/// renders it.
fn fingerprint_for(dir: &Path, cmd_env: &[(&str, &str)], package: &str) -> String {
    let mut cmd = cabin();
    for (k, v) in cmd_env {
        cmd.env(k, v);
    }
    cmd.current_dir(dir)
        .args(["explain", "build-config", package, "--format", "json"]);
    run_json(&mut cmd)["configuration"]["fingerprint"]
        .as_str()
        .expect("fingerprint string")
        .to_owned()
}

fn metadata_view(cmd_env: &[(&str, &str)], dir: &Path) -> serde_json::Value {
    let mut cmd = cabin();
    for (k, v) in cmd_env {
        cmd.env(k, v);
    }
    run_json(cmd.current_dir(dir).arg("metadata"))
}

#[test]
fn cppflags_appear_in_language_neutral_compile_args() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let view = metadata_view(
        &[("CPPFLAGS", "-DENV_FROM_CPP=1 -I/opt/include")],
        dir.path(),
    );
    let pkg = package_build_flags(&view);
    assert_eq!(
        pkg["extra_compile_args"],
        json!(["-DENV_FROM_CPP=1", "-I/opt/include"])
    );
    assert_eq!(pkg["cflags"], json!([]));
    assert_eq!(pkg["cxxflags"], json!([]));
}

#[test]
fn cflags_only_reach_c_compile_bucket() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let view = metadata_view(&[("CFLAGS", "-std=c11 -Wmissing-prototypes")], dir.path());
    let pkg = package_build_flags(&view);
    assert_eq!(pkg["cflags"], json!(["-std=c11", "-Wmissing-prototypes"]));
    assert_eq!(pkg["cxxflags"], json!([]));
    assert_eq!(pkg["ldflags"], json!([]));
}

#[test]
fn cxxflags_only_reach_cxx_compile_bucket() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let view = metadata_view(&[("CXXFLAGS", "-fno-rtti -fno-exceptions")], dir.path());
    let pkg = package_build_flags(&view);
    assert_eq!(pkg["cxxflags"], json!(["-fno-rtti", "-fno-exceptions"]));
    assert_eq!(pkg["cflags"], json!([]));
}

#[test]
fn ldflags_only_reach_link_bucket() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let view = metadata_view(&[("LDFLAGS", "-L/opt/lib -lextra")], dir.path());
    let pkg = package_build_flags(&view);
    assert_eq!(pkg["ldflags"], json!(["-L/opt/lib", "-lextra"]));
    assert_eq!(pkg["extra_compile_args"], json!([]));
}

#[test]
fn empty_and_whitespace_env_vars_are_ignored() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    // Metadata only emits a per-package build-flags block
    // when the package contributes at least one non-empty
    // bucket.
    let view_empty = metadata_view(
        &[
            ("CPPFLAGS", ""),
            ("CFLAGS", "  \t  "),
            ("CXXFLAGS", "\n"),
            ("LDFLAGS", ""),
        ],
        dir.path(),
    );
    let per_package = view_empty["toolchain"]["build_flags_per_package"]
        .as_object()
        .expect("toolchain.build_flags_per_package object");
    assert!(
        per_package.is_empty(),
        "empty / whitespace env vars must produce no flag contribution: {per_package:?}",
    );

    let base_fp = fingerprint_for(dir.path(), &[], "hello");
    let empty_fp = fingerprint_for(
        dir.path(),
        &[
            ("CPPFLAGS", ""),
            ("CFLAGS", "  \t  "),
            ("CXXFLAGS", "\n"),
            ("LDFLAGS", ""),
        ],
        "hello",
    );
    assert_eq!(base_fp, empty_fp);
}

#[test]
fn quoted_and_escaped_arguments_parse_correctly() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    // POSIX word splitting: the single-quoted run and the
    // backslash-escaped space each stay inside one argv element,
    // and the quoting characters are removed.
    let view = metadata_view(&[("CXXFLAGS", "-DNAME='hello world' -O\\ 2")], dir.path());
    let pkg = package_build_flags(&view);
    assert_eq!(pkg["cxxflags"], json!(["-DNAME=hello world", "-O 2"]));
}

#[test]
fn malformed_quote_or_escape_errors_name_variable() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    for (variable, value) in [("CXXFLAGS", "'oops"), ("LDFLAGS", "-L/lib\\")] {
        let output = cabin()
            .current_dir(dir.path())
            .env(variable, value)
            .arg("metadata")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{variable}={value}: {stderr}");
        for expected in [variable, "shell"] {
            assert!(
                stderr.contains(expected),
                "{variable}={value}: no `{expected}` in {stderr}"
            );
        }
    }
}

#[test]
fn order_preserved_within_a_single_variable() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let view = metadata_view(&[("CPPFLAGS", "-Dfirst -Dsecond -Dthird")], dir.path());
    let pkg = package_build_flags(&view);
    assert_eq!(
        pkg["extra_compile_args"],
        json!(["-Dfirst", "-Dsecond", "-Dthird"])
    );
}

#[test]
fn env_flags_append_after_manifest_layer() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "hello"
version = "0.1.0"
cxx-standard = "c++17"

[target.hello]
type = "executable"
sources = ["src/main.cc"]

[profile]
cxxflags = ["-DFROM_MANIFEST"]
ldflags = ["-Wl,--as-needed"]
"#,
        )
        .unwrap();
    dir.child("src/main.cc").write_str(HELLO_MAIN_CC).unwrap();
    let view = metadata_view(
        &[("CXXFLAGS", "-DFROM_ENV"), ("LDFLAGS", "-L/from/env")],
        dir.path(),
    );
    let pkg = package_build_flags(&view);
    assert_eq!(pkg["cxxflags"], json!(["-DFROM_MANIFEST", "-DFROM_ENV"]));
    assert_eq!(pkg["ldflags"], json!(["-Wl,--as-needed", "-L/from/env"]));
}

#[test]
fn fingerprint_changes_when_env_flag_changes() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());

    let base_fp = fingerprint_for(dir.path(), &[], "hello");

    let cpp_fp = fingerprint_for(dir.path(), &[("CPPFLAGS", "-DENV1=1")], "hello");
    assert_ne!(base_fp, cpp_fp, "CPPFLAGS change must move the fingerprint");

    let cflags_fp = fingerprint_for(dir.path(), &[("CFLAGS", "-std=c11")], "hello");
    assert_ne!(
        base_fp, cflags_fp,
        "CFLAGS change must move the fingerprint"
    );
    assert_ne!(
        cpp_fp, cflags_fp,
        "CFLAGS and CPPFLAGS must hash into different fingerprints because they route to different buckets",
    );

    let cxx_fp = fingerprint_for(dir.path(), &[("CXXFLAGS", "-fno-rtti")], "hello");
    assert_ne!(base_fp, cxx_fp, "CXXFLAGS change must move the fingerprint");

    let ld_fp = fingerprint_for(dir.path(), &[("LDFLAGS", "-L/opt")], "hello");
    assert_ne!(base_fp, ld_fp, "LDFLAGS change must move the fingerprint");
}

#[test]
fn fingerprint_is_deterministic_for_identical_env() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let env: &[(&str, &str)] = &[
        ("CPPFLAGS", "-DSHARED=1"),
        ("CFLAGS", "-std=c11"),
        ("CXXFLAGS", "-std=c++20"),
        ("LDFLAGS", "-L/opt/lib"),
    ];
    assert_eq!(
        fingerprint_for(dir.path(), env, "hello"),
        fingerprint_for(dir.path(), env, "hello"),
    );
}

#[cfg(unix)]
#[test]
fn cabin_build_emits_cppflags_into_compile_commands_for_cxx_sources() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let build_dir = dir.path().join("build");
    cabin()
        .current_dir(dir.path())
        .env("CPPFLAGS", "-DBUILD_FROM_ENV")
        .args(["build", "--build-dir"])
        .arg(&build_dir)
        .assert()
        .success();
    let arguments = compile_arguments(&build_dir.join("dev"), "src/main.cc");
    assert!(
        arguments.iter().any(|a| a == "-DBUILD_FROM_ENV"),
        "CPPFLAGS must appear in compile_commands.json: {arguments:?}",
    );
}

#[cfg(unix)]
#[test]
fn cabin_build_emits_cxxflags_only_for_cxx_translation_units() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "mixed"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.mixed]
type = "executable"
sources = ["src/main.cc", "src/helper.c"]
"#,
        )
        .unwrap();
    dir.child("src/main.cc")
        .write_str("extern \"C\" void helper(void);\nint main() { helper(); return 0; }\n")
        .unwrap();
    dir.child("src/helper.c")
        .write_str("void helper(void) {}\n")
        .unwrap();
    let build_dir = dir.path().join("build");
    cabin()
        .current_dir(dir.path())
        .env("CXXFLAGS", "-DSEEN_BY_CXX_ONLY")
        .env("CFLAGS", "-DSEEN_BY_C_ONLY")
        .args(["build", "--build-dir"])
        .arg(&build_dir)
        .assert()
        .success();
    for (source, flag) in [
        ("src/main.cc", "-DSEEN_BY_CXX_ONLY"),
        ("src/helper.c", "-DSEEN_BY_C_ONLY"),
    ] {
        let mut seen = compile_arguments(&build_dir.join("dev"), source);
        seen.retain(|argument| argument.contains("-DSEEN_BY"));
        assert_eq!(seen, [flag], "{source}");
    }
}

#[cfg(unix)]
#[test]
fn cabin_build_ldflags_appear_in_ninja_link_command() {
    require_cxx_build_tools();
    // Linkers accept `-L` naming a missing directory (Apple ld
    // only warns), so the build succeeds.
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let build_dir = dir.path().join("build");
    let distinctive = "-L/this/path/should/not/exist/very-distinctive";
    cabin()
        .current_dir(dir.path())
        .env("LDFLAGS", distinctive)
        .args(["build", "--build-dir"])
        .arg(&build_dir)
        .assert()
        .success();
    let ninja_text = std::fs::read_to_string(build_dir.join("dev").join("build.ninja")).unwrap();
    assert!(
        ninja_text.contains(distinctive),
        "LDFLAGS must reach the link command in build.ninja: {ninja_text}",
    );
    let cc = std::fs::read_to_string(build_dir.join("dev").join("compile_commands.json")).unwrap();
    assert!(
        !cc.contains(distinctive),
        "LDFLAGS must NOT appear in compile_commands.json: {cc}",
    );
}

#[cfg(unix)]
#[test]
fn ninja_rebuilds_when_cxxflags_change() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let build_dir = dir.path().join("build");
    let build = |flag: &str| {
        let assertion = cabin()
            .current_dir(dir.path())
            .env("CXXFLAGS", flag)
            .args(["-v", "build", "--build-dir"])
            .arg(&build_dir)
            .assert()
            .success();
        let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).into_owned();
        let ninja = std::fs::read_to_string(build_dir.join("dev").join("build.ninja")).unwrap();
        (ninja, stderr)
    };
    let (first, _) = build("-DFIRST_BUILD");
    let (_, unchanged) = build("-DFIRST_BUILD");
    assert!(
        idle(&unchanged),
        "the same flag must not rebuild: {unchanged}"
    );
    let (second, changed) = build("-DSECOND_BUILD");
    // Ninja runs verbosely, so it prints the command it runs.
    assert!(
        changed.contains("-DSECOND_BUILD"),
        "a changed flag must recompile: {changed}",
    );
    assert!(
        first.contains("-DFIRST_BUILD") && !first.contains("-DSECOND_BUILD"),
        "first build.ninja should pin the first flag value",
    );
    assert!(
        second.contains("-DSECOND_BUILD") && !second.contains("-DFIRST_BUILD"),
        "second build.ninja should pin the second flag value",
    );
}

#[cfg(unix)]
#[test]
fn cabin_run_build_phase_uses_env_flags() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let build_dir = dir.path().join("build");
    cabin()
        .current_dir(dir.path())
        .env("CPPFLAGS", "-DRUN_PHASE_FLAG")
        .args(["run", "--build-dir"])
        .arg(&build_dir)
        .assert()
        .success();
    let arguments = compile_arguments(&build_dir.join("dev"), "src/main.cc");
    assert!(
        arguments.iter().any(|a| a == "-DRUN_PHASE_FLAG"),
        "cabin run must propagate CPPFLAGS to the build phase: {arguments:?}",
    );
}

#[cfg(unix)]
#[test]
fn cabin_test_build_phase_uses_env_flags() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "hello"
version = "0.1.0"
cxx-standard = "c++17"

[target.smoke]
type = "test"
sources = ["src/test.cc"]
"#,
        )
        .unwrap();
    dir.child("src/test.cc")
        .write_str("int main() { return 0; }\n")
        .unwrap();
    let build_dir = dir.path().join("build");
    cabin()
        .current_dir(dir.path())
        .env("CXXFLAGS", "-DTEST_PHASE_FLAG")
        .args(["test", "--build-dir"])
        .arg(&build_dir)
        .assert()
        .success();
    let arguments = compile_arguments(&build_dir.join("dev"), "src/test.cc");
    assert!(
        arguments.iter().any(|a| a == "-DTEST_PHASE_FLAG"),
        "cabin test must propagate CXXFLAGS to the build phase: {arguments:?}",
    );
}

/// `cabin tidy` regenerates the compile database from the
/// same build planner the other commands use, so env flags
/// must reach the on-disk `compile_commands.json` it writes.
#[cfg(unix)]
#[test]
fn cabin_tidy_compile_db_sees_env_flags() {
    require_cxx_build_tools();
    // The fake tidy removes the clang-tidy requirement.  `cabin
    // tidy` reads the build directory via `CABIN_BUILD_DIR`.
    let fake_tidy = fake_tidy_path();
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let build_dir = dir.path().join("build");
    cabin()
        .current_dir(dir.path())
        .env("CABIN_TIDY", &fake_tidy)
        .env("CABIN_BUILD_DIR", &build_dir)
        .env("CPPFLAGS", "-DTIDY_DB_SEES_THIS")
        .arg("tidy")
        .assert()
        .success();
    let arguments = compile_arguments(&build_dir.join("dev"), "src/main.cc");
    assert!(
        arguments.iter().any(|a| a == "-DTIDY_DB_SEES_THIS"),
        "cabin tidy compile DB must include CPPFLAGS: {arguments:?}",
    );
}

/// Only the Unix-only `cabin_tidy_compile_db_sees_env_flags`
/// test uses it.
#[cfg(unix)]
fn fake_tidy_path() -> std::path::PathBuf {
    workspace_test_bin("cabin-tidy-fake-tidy")
}

/// The scaffold, clean and format commands do not read the build-flag
/// environment, so a malformed value cannot stop them.
#[test]
fn new_init_clean_and_fmt_ignore_the_build_flag_env() {
    let dir = TempDir::new().unwrap();
    dir.child("fresh").create_dir_all().unwrap();
    for (cwd, args, variable, value) in [
        (
            "",
            &["new", "demo", "--bin"][..],
            "CXXFLAGS",
            "'unterminated",
        ),
        ("fresh", &["init", "--bin"], "CPPFLAGS", "'unterminated"),
        ("demo", &["clean"], "LDFLAGS", "-L/lib\\"),
        ("demo", &["fmt"], "CXXFLAGS", "'never parsed"),
        ("demo", &["fmt", "--check"], "CXXFLAGS", "'never parsed"),
    ] {
        let assertion = cabin()
            .current_dir(dir.path().join(cwd))
            .env("CABIN_FMT", workspace_test_bin("cabin-fmt-fake-formatter"))
            .env(variable, value)
            .args(args)
            .assert()
            .success();
        let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
        assert!(
            !stderr.contains(variable),
            "cabin {args:?} must not parse {variable}: {stderr}",
        );
    }
}

/// `cabin metadata --format json` must stay parseable JSON
/// on stdout even with env flags active and verbose enabled.
#[test]
fn metadata_stdout_stays_clean_with_env_flags_under_verbose() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    run_json(
        cabin()
            .current_dir(dir.path())
            .env("CPPFLAGS", "-DCHATTY=1")
            .env("LDFLAGS", "-L/opt/lib")
            .args(["-v", "metadata"]),
    );
}

#[test]
fn applied_flags_are_reported_in_variable_order() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    for (verbosity, cflags, report) in [
        (
            "-v",
            "-DC",
            &[
                "cabin: applying CPPFLAGS (2 args)",
                "cabin: applying CFLAGS (1 arg)",
                "cabin: applying CXXFLAGS (1 arg)",
                "cabin: applying LDFLAGS (1 arg)",
            ][..],
        ),
        // A variable without a flag is left out.
        (
            "-vv",
            " ",
            &[
                "cabin: CPPFLAGS = -DA -DB",
                "cabin: CXXFLAGS = -DD",
                "cabin: LDFLAGS = -lm",
            ],
        ),
    ] {
        let output = cabin()
            .current_dir(dir.path())
            .env("CPPFLAGS", "-DA -DB")
            .env("CFLAGS", cflags)
            .env("CXXFLAGS", "-DD")
            .env("LDFLAGS", "-lm")
            .args(["metadata", verbosity])
            .assert()
            .success();
        let stderr = String::from_utf8_lossy(&output.get_output().stderr);
        let lines: Vec<&str> = stderr.lines().filter(|it| it.contains("FLAGS")).collect();
        assert_eq!(lines, report, "{stderr}");
    }
}
