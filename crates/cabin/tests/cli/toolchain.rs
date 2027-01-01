//! End-to-end coverage for explicit toolchain selection and
//! conditional build flags.

use super::*;
// The shell-script fakes below are Unix-only and are the only use of
// `PathBuf` in this module.
#[cfg(unix)]
use std::path::PathBuf;

/// Write a fake compiler/archiver `name` into `dir` and return its
/// absolute path.  The fake is a POSIX shell script that exits 0, so
/// `--cxx /path/to/it` resolves; `cabin metadata`'s fail-soft
/// compiler detection runs it, but nothing compiles with it.
#[cfg(unix)]
fn fake_tool(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    write_executable(&path, "#!/bin/sh\nexit 0\n");
    path
}

#[cfg(unix)]
#[test]
fn metadata_reports_default_toolchain_source() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"
"#,
        )
        .unwrap();
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let cxx = &value["toolchain"]["tools"]["cxx"];
    assert_eq!(cxx["kind"].as_str(), Some("cxx"));
    assert_eq!(cxx["source"].as_str(), Some("default"));
}

#[test]
fn metadata_requires_a_resolvable_compiler_before_detection() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"
"#,
        )
        .unwrap();
    let empty_path = TempDir::new().unwrap();
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("PATH", empty_path.path())
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("no usable C or C++ compiler found on PATH"),
        "expected missing-compiler diagnostic, got: {stderr}"
    );
}

#[cfg(unix)]
#[test]
fn cli_cxx_flag_overrides_default() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"
"#,
        )
        .unwrap();
    let bin = TempDir::new().unwrap();
    let cxx = fake_tool(bin.path(), "my-cxx");
    let _ar = fake_tool(bin.path(), "ar");
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["--cxx"])
        .arg(&cxx)
        .env("PATH", bin.path())
        .env_remove("CXX")
        .env_remove("CC")
        .env_remove("AR")
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let entry = &value["toolchain"]["tools"]["cxx"];
    assert_eq!(entry["source"].as_str(), Some("cli"));
    assert_eq!(entry["spec"].as_str().unwrap(), cxx.to_str().unwrap());
}

#[cfg(unix)]
#[test]
fn cxx_env_var_is_respected_when_no_cli_flag() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"
"#,
        )
        .unwrap();
    let bin = TempDir::new().unwrap();
    let cxx = fake_tool(bin.path(), "env-cxx");
    let _ar = fake_tool(bin.path(), "ar");
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("PATH", bin.path())
        .env("CXX", &cxx)
        .env_remove("CC")
        .env_remove("AR")
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let entry = &value["toolchain"]["tools"]["cxx"];
    assert_eq!(entry["source"].as_str(), Some("env"));
}

#[cfg(unix)]
#[test]
fn missing_explicit_cxx_errors_clearly() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"
"#,
        )
        .unwrap();
    let bin = TempDir::new().unwrap();
    let _ar = fake_tool(bin.path(), "ar");
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["--cxx", "definitely-not-a-real-compiler-99"])
        .env("PATH", bin.path())
        .env_remove("CXX")
        .env_remove("CC")
        .env_remove("AR")
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("definitely-not-a-real-compiler-99"),
        "expected toolchain error mentioning the spec, got: {stderr}",
    );
    assert!(
        stderr.contains("requested by --cxx but could not be found"),
        "expected the flag and `could not be found`, got: {stderr}",
    );
}

#[cfg(unix)]
#[test]
fn manifest_toolchain_table_is_honored_when_no_cli_or_env() {
    let dir = TempDir::new().unwrap();
    let bin = TempDir::new().unwrap();
    let _g = fake_tool(bin.path(), "g++");
    let _c = fake_tool(bin.path(), "clang++");
    let _ar = fake_tool(bin.path(), "ar");
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"

[toolchain]
cxx = "clang++"
"#,
        )
        .unwrap();
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("PATH", bin.path())
        .env_remove("CXX")
        .env_remove("CC")
        .env_remove("AR")
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let entry = &value["toolchain"]["tools"]["cxx"];
    assert_eq!(entry["source"].as_str(), Some("manifest"));
    assert_eq!(entry["spec"].as_str(), Some("clang++"));
}

#[test]
fn unsupported_toolchain_field_is_rejected() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"

[toolchain]
compiler-family = "clang"
"#,
        )
        .unwrap();
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("compiler-family"),
        "expected unknown-field error mentioning compiler-family, got: {stderr}",
    );
}

#[test]
fn invalid_include_path_with_parent_traversal_is_rejected() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"

[profile]
include-dirs = ["../sneaky"]
"#,
        )
        .unwrap();
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains(r#"include directory "../sneaky" must not contain `..`"#),
        "expected include-dir traversal rejection, got: {stderr}",
    );
}

#[cfg(unix)]
#[test]
fn target_conditioned_build_flags_apply_to_compile_commands() {
    require_cxx_build_tools();
    let host_os = std::env::consts::OS;
    let other_os = if host_os == "linux" { "macos" } else { "linux" };
    let dir = TempDir::new().unwrap();
    let manifest = format!(
        r#"[package]
name = "hello"
version = "0.1.0"
cxx-standard = "c++17"

[target.hello]
type = "executable"
sources = ["src/main.cc"]

[target.'cfg(os = "{host_os}")'.profile]
defines = ["CABIN_HOST_MATCHED"]

[target.'cfg(os = "{other_os}")'.profile]
defines = ["CABIN_HOST_NOT_MATCHED"]
"#
    );
    dir.child("cabin.toml").write_str(&manifest).unwrap();
    dir.child("src/main.cc").write_str(HELLO_MAIN_CC).unwrap();

    let build_dir = dir.path().join("build");
    cabin()
        .current_dir(dir.path())
        .args(["build", "--build-dir"])
        .arg(&build_dir)
        .assert()
        .success();
    let cc = std::fs::read_to_string(build_dir.join("dev").join("compile_commands.json")).unwrap();
    assert!(
        cc.contains("-DCABIN_HOST_MATCHED"),
        "expected matching cfg define present: {cc}"
    );
    assert!(
        !cc.contains("CABIN_HOST_NOT_MATCHED"),
        "expected non-matching cfg define absent: {cc}"
    );
}

#[cfg(unix)]
#[test]
fn build_includes_dirs_from_build_table() {
    require_cxx_build_tools();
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
defines = ["CABIN_BUILD_DEFINE"]
include-dirs = ["include"]
"#,
        )
        .unwrap();
    dir.child("src/main.cc").write_str(HELLO_MAIN_CC).unwrap();
    dir.child("include/.gitkeep").write_str("").unwrap();

    let build_dir = dir.path().join("build");
    cabin()
        .current_dir(dir.path())
        .args(["build", "--build-dir"])
        .arg(&build_dir)
        .assert()
        .success();
    let cc = std::fs::read_to_string(build_dir.join("dev").join("compile_commands.json")).unwrap();
    let database: serde_json::Value = serde_json::from_str(&cc).unwrap();
    let arguments: Vec<&str> = (database[0]["arguments"].as_array().unwrap().iter())
        .map(|argument| argument.as_str().unwrap())
        .collect();
    assert!(
        arguments.contains(&"-DCABIN_BUILD_DEFINE"),
        "expected build define in compile_commands: {cc}"
    );
    // The package directory is the current one, which the system reports
    // without symlinks.
    let include = fs::canonicalize(dir.path()).unwrap().join("include");
    assert!(
        arguments
            .windows(2)
            .any(|pair| pair == ["-I", include.to_str().unwrap()]),
        "expected the package's include dir in compile_commands: {cc}"
    );
}

#[test]
fn member_manifest_with_toolchain_table_is_rejected() {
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

[toolchain]
cxx = "clang++"
"#,
        )
        .unwrap();
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .failure();
    let stderr = stderr_with_wrapping_joined(&assertion);
    assert!(
        stderr.contains("package`app`at")
            && stderr.contains("toolchainselectionmayonlyappearintheworkspacerootmanifest"),
        "expected member-toolchain rejection, got: {stderr}",
    );
}

/// Compilers replaced at the same paths rebuild the package though no
/// command line changed: every edge depends on the toolchain identity.
/// The identity names no tool's path, since each command names the tool
/// that it runs, so a C compiler at another path rebuilds no C++.
#[cfg(unix)]
#[test]
fn compilers_replaced_at_the_same_paths_rebuild() {
    require_c_and_cxx_build_tools();
    let find = |names: [&'static str; 3]| names.into_iter().find(|n| command_exists(n)).unwrap();
    let (real_cc, real_cxx) = (
        find(["cc", "clang", "gcc"]),
        find(["c++", "clang++", "g++"]),
    );
    let dir = TempDir::new().unwrap();
    let root = assert_fs::fixture::ChildPath::new(dir.path());
    root.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.capp]
type = "executable"
sources = ["src/main.c"]

[target.cxxapp]
type = "executable"
sources = ["src/main.cc"]
"#,
        )
        .unwrap();
    root.child("src/main.c")
        .write_str("int main(void) { return 0; }\n")
        .unwrap();
    root.child("src/main.cc")
        .write_str("int main() { return 0; }\n")
        .unwrap();
    let bin = TempDir::new().unwrap();
    let (cc, cxx) = (bin.path().join("cc"), bin.path().join("cxx"));
    let install = |version: &str| {
        for (fake, real) in [(&cc, real_cc), (&cxx, real_cxx)] {
            write_executable(
                fake,
                &format!(
                    r#"#!/bin/sh
if [ "$1" = --version ]; then echo 'clang version {version}'; exit 0; fi
exec {real} "$@"
"#
                ),
            );
        }
    };
    let build = |cc: &Path| {
        cabin()
            .current_dir(dir.path())
            .arg("build")
            .arg("--cc")
            .arg(cc)
            .arg("--cxx")
            .arg(&cxx)
            .assert()
            .success();
    };
    let modified = || {
        ["capp", "cxxapp"].map(|exe| {
            let path = dir.path().join("build/dev/packages/app").join(exe);
            fs::metadata(path).unwrap().modified().unwrap()
        })
    };

    install("17.0.1");
    build(&cc);
    let first = modified();
    build(&cc);
    assert_eq!(modified(), first, "unchanged compilers must not relink");

    install("17.0.2");
    build(&cc);
    let replaced = modified();
    assert!(
        first.iter().zip(&replaced).all(|(a, b)| a != b),
        "replaced compilers must relink both executables"
    );

    let moved = bin.path().join("cc-moved");
    write_executable(&moved, &fs::read_to_string(&cc).unwrap());
    build(&moved);
    assert_eq!(
        modified()[1],
        replaced[1],
        "a C compiler at another path must not relink the C++ program"
    );
}

/// A relative compiler path names a file under the current directory,
/// though Ninja runs each compile from the build directory.
#[cfg(unix)]
#[test]
fn relative_compiler_paths_resolve_against_the_current_directory() {
    require_c_and_cxx_build_tools();
    let find = |names: [&'static str; 3]| names.into_iter().find(|n| command_exists(n)).unwrap();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.capp]
type = "executable"
sources = ["src/main.c"]

[target.cxxapp]
type = "executable"
sources = ["src/main.cc"]
"#,
        )
        .unwrap();
    dir.child("src/main.c")
        .write_str("int main(void) { return 0; }\n")
        .unwrap();
    dir.child("src/main.cc")
        .write_str("int main() { return 0; }\n")
        .unwrap();
    fs::create_dir(dir.path().join("bin")).unwrap();
    for (fake, real) in [
        ("cc", find(["cc", "clang", "gcc"])),
        ("cxx", find(["c++", "clang++", "g++"])),
    ] {
        write_executable(
            &dir.path().join("bin").join(fake),
            &format!("#!/bin/sh\nexec {real} \"$@\"\n"),
        );
    }
    cabin()
        .current_dir(dir.path())
        .args(["build", "--cc", "./bin/cc", "--cxx", "./bin/cxx"])
        .assert()
        .success();
}

#[cfg(unix)]
fn variable_project() -> TempDir {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.app]
type = "executable"
sources = ["src/main.cc", "src/value.c"]
"#,
        )
        .unwrap();
    dir.child("src/value.c")
        .write_str("#include <envdep.h>\nint c_value(void) { return ENVDEP; }\n")
        .unwrap();
    dir.child("src/main.cc")
        .write_str(
            r#"#include <cstdio>
#include <envdep.h>
#ifdef __ENVIRONMENT_MAC_OS_X_VERSION_MIN_REQUIRED__
constexpr int oldest = __ENVIRONMENT_MAC_OS_X_VERSION_MIN_REQUIRED__;
#else
constexpr int oldest = 0;
#endif
extern "C" int c_value(void);
int main() { std::printf("value=%d,%d oldest=%d\n", ENVDEP, c_value(), oldest); }
"#,
        )
        .unwrap();
    dir
}

/// Each path ends in the same character after a lossy conversion.
#[cfg(target_os = "linux")]
#[test]
fn distinct_native_include_paths_rebuild() {
    use std::os::unix::ffi::OsStrExt as _;

    require_c_and_cxx_build_tools();
    let project = || {
        let dir = variable_project();
        for (suffix, value) in [
            (b"\xfe".as_slice(), 1),
            (b"\xff", 2),
            ("\u{fffd}".as_bytes(), 3),
        ] {
            dir.child(std::ffi::OsStr::from_bytes(suffix))
                .child("envdep.h")
                .write_str(&format!("#define ENVDEP {value}\n"))
                .unwrap();
        }
        dir
    };
    let command = |dir: &Path, suffix: &[u8]| {
        let mut cmd = cabin();
        cmd.current_dir(dir)
            .env("CABIN_CACHE_HOME", dir.join("cache"))
            .env("CABIN_CONFIG_HOME", dir.join("config"))
            .env("CPATH", dir.join(std::ffi::OsStr::from_bytes(suffix)));
        cmd
    };
    let run = |dir: &Path, suffix: &[u8], expected: &str| {
        command(dir, suffix)
            .arg("run")
            .assert()
            .success()
            .stdout(predicate::str::contains(expected.to_owned()));
    };
    let incremental = project();
    run(incremental.path(), b"\xfe", "value=1,1");
    run(incremental.path(), b"\xff", "value=2,2");
    run(project().path(), b"\xff", "value=2,2");
    command(incremental.path(), b"\xff")
        .args(["-v", "build"])
        .assert()
        .success()
        .stderr(predicate::str::contains("ninja: no work to do."));
    run(incremental.path(), "\u{fffd}".as_bytes(), "value=3,3");
}

/// GCC and Clang search `CPATH` and its kin and read
/// `MACOSX_DEPLOYMENT_TARGET`, which no command line names, so a new value
/// rebuilds, and an unchanged environment rebuilds nothing.
#[cfg(unix)]
#[test]
fn gcc_and_clang_variable_changes_rebuild() {
    require_c_and_cxx_build_tools();
    let dir = variable_project();
    for (name, value) in [("one", 1), ("two", 2)] {
        dir.child(format!("{name}/envdep.h"))
            .write_str(&format!("#define ENVDEP {value}\n"))
            .unwrap();
    }
    let (one, two) = (dir.path().join("one"), dir.path().join("two"));
    let (one, two) = (one.as_path(), two.as_path());
    let cabin_with = |variables: &[(&str, &Path)], args: &[&str]| {
        cabin()
            .args(args)
            .envs(variables.iter().copied())
            .current_dir(dir.path())
            .assert()
            .success()
    };
    let cabin_run = |variables: &[(&str, &Path)], printed: &str| {
        cabin_with(variables, &["run"]).stdout(predicate::str::contains(printed));
    };
    cabin_run(&[("CPATH", one)], "value=1,1");
    cabin_run(&[("CPATH", two)], "value=2,2");
    let each = |c, cxx| [("C_INCLUDE_PATH", c), ("CPLUS_INCLUDE_PATH", cxx)];
    cabin_run(&each(one, two), "value=2,1");
    cabin_run(&each(two, two), "value=2,2");
    cabin_run(&each(two, one), "value=1,2");
    let no_work = || predicate::str::contains("ninja: no work to do.");
    cabin_with(&each(two, one), &["-v", "build"]).stderr(no_work());
    let [c, cxx] = each(two, one);
    // One more each time, so that nothing else changes.
    let mut variables = vec![c, cxx];
    let mut rebuilds_with = |name| {
        variables.push((name, dir.path()));
        let build = cabin_with(&variables, &["-v", "build"]);
        let (_, log) = super::build_scripts::printed(&build);
        for source in ["src/main.cc", "src/value.c"] {
            let compiles = |line: &str| line.contains(" -c ") && line.contains(source);
            assert!(log.lines().any(compiles), "{name}: {log}");
        }
    };
    rebuilds_with("LIBRARY_PATH");
    rebuilds_with("OBJC_INCLUDE_PATH");
    if cfg!(target_os = "macos") {
        for (version, oldest) in [("12.0", "oldest=120000"), ("13.0", "oldest=130000")] {
            let version = Path::new(version);
            cabin_run(&[c, cxx, ("MACOSX_DEPLOYMENT_TARGET", version)], oldest);
        }
    } else {
        // No tool here reads these two, so any value builds.
        rebuilds_with("SDKROOT");
        rebuilds_with("MACOSX_DEPLOYMENT_TARGET");
    }
}

/// `cl` searches `INCLUDE` and `link` searches `LIB`, and both read more
/// options from a variable, none of which a command line names, so a new
/// value of one rebuilds, and an unchanged environment rebuilds nothing.
#[cfg(windows)]
#[test]
fn msvc_variable_changes_rebuild() {
    require_c_and_cxx_build_tools();
    let (Some(include), Some(lib)) = (std::env::var_os("INCLUDE"), std::env::var_os("LIB")) else {
        eprintln!("skipping: no activated MSVC environment");
        return;
    };
    let dir = TempDir::new().unwrap();
    let root = assert_fs::fixture::ChildPath::new(dir.path());
    root.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.app]
type = "executable"
sources = ["src/main.cc", "src/value.c"]
"#,
        )
        .unwrap();
    root.child("src/value.c")
        .write_str("#include <envdep.h>\nint c_value(void) { return ENVDEP; }\n")
        .unwrap();
    root.child("src/main.cc")
        .write_str(
            r#"#include <cstdio>
#include <envdep.h>
extern "C" int c_value(void);
int main() { std::printf("value=%d,%d\n", ENVDEP, c_value()); }
"#,
        )
        .unwrap();
    for (name, value) in [("one", 1), ("two", 2)] {
        root.child(format!("{name}/envdep.h"))
            .write_str(&format!("#define ENVDEP {value}\n"))
            .unwrap();
    }
    let prepend = |dir: &Path, list: &std::ffi::OsStr| {
        let mut joined = dir.as_os_str().to_owned();
        joined.push(";");
        joined.push(list);
        joined
    };
    let cabin_with = |headers: &str, lib: &std::ffi::OsStr, args: &[&str]| {
        cabin()
            .args(args)
            .env("INCLUDE", prepend(&dir.path().join(headers), &include))
            .env("LIB", lib)
            .current_dir(dir.path())
            .assert()
            .success()
    };
    cabin_with("one", &lib, &["run"]).stdout(predicate::str::contains("value=1,1"));
    cabin_with("two", &lib, &["run"]).stdout(predicate::str::contains("value=2,2"));
    cabin_with("two", &lib, &["-v", "build"])
        .stderr(predicate::str::contains("ninja: no work to do."));
    let other_lib = prepend(dir.path(), &lib);
    cabin_with("two", &other_lib, &["-v", "build"])
        .stderr(predicate::str::contains("ninja: no work to do.").not());
    cabin()
        .args(["-v", "build"])
        .env("INCLUDE", prepend(&dir.path().join("two"), &include))
        .env("LIB", &other_lib)
        .env("CL", "/DUNUSED")
        .current_dir(dir.path())
        .assert()
        .success()
        .stderr(predicate::str::contains("ninja: no work to do.").not());
}

/// A fake tool that records each run beside itself (`<path>.ran`), so
/// a test can tell whether Cabin executed it.
#[cfg(unix)]
fn recording_tool(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    // A redirection, not `touch`: the tests run with `PATH` narrowed.
    write_executable(
        &path,
        r#"#!/bin/sh
: >"$0.ran"
exit 0
"#,
    );
    path
}

/// A project's own config or manifest cannot run an executable it
/// names by path - typically one shipped in the checkout - even from
/// `cabin metadata`, which an editor runs on opening a folder.  The
/// user's own choice still works, and so does the project's once the
/// user's config trusts it.
#[cfg(unix)]
#[test]
fn an_untrusted_project_cannot_run_a_tool_it_names_by_path() {
    let bin = TempDir::new().unwrap();
    let user_cxx = fake_tool(bin.path(), "c++");
    let _ar = fake_tool(bin.path(), "ar");
    for wrapper in [false, true] {
        let project = TempDir::new().unwrap();
        let shim = recording_tool(project.path(), "shim");
        let ran = project.path().join("shim.ran");
        let build_table = if wrapper {
            format!("\n[build]\ncompiler-wrapper = {shim:?}\n")
        } else {
            project
                .child(".cabin/config.toml")
                .write_str(&format!("[toolchain]\ncxx = {shim:?}\n"))
                .unwrap();
            String::new()
        };
        project
            .child("cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "demo"
version = "0.1.0"
{build_table}"#
            ))
            .unwrap();
        let home = TempDir::new().unwrap();
        let metadata = || {
            let mut cmd = cabin_with_config();
            cmd.args(["metadata", "--manifest-path"])
                .arg(project.path().join("cabin.toml"))
                .env("CABIN_CONFIG_HOME", home.path())
                .env("PATH", bin.path())
                .env_remove("CXX")
                .env_remove("CC")
                .env_remove("AR");
            cmd
        };
        // `cabin metadata` reports a wrapper it cannot resolve as a
        // warning and carries on; a compiler it cannot resolve fails it.
        let refused = metadata().assert();
        let refused = if wrapper {
            refused.success()
        } else {
            refused.failure()
        };
        refused.stderr(predicate::str::contains(
            "which Cabin runs only for a project you trust",
        ));
        assert!(!ran.exists());

        let mut overridden = metadata();
        if wrapper {
            overridden.arg("--no-compiler-wrapper");
        } else {
            overridden.arg("--cxx").arg(&user_cxx);
        }
        overridden
            .assert()
            .success()
            .stderr(predicate::str::contains("trust").not());
        assert!(!ran.exists());

        home.child("config.toml")
            .write_str(&format!("[trust]\nprojects = [{:?}]\n", project.path()))
            .unwrap();
        metadata().assert().success();
        assert!(ran.exists(), "the trusted project's tool runs");
    }
}

/// A relative tool path resolves against the working directory, so a
/// symlinked manifest cannot borrow a trusted project's trust to run
/// the executable beside the symlink.
#[cfg(unix)]
#[test]
fn a_symlinked_manifest_does_not_extend_trust_to_its_own_directory() {
    let bin = TempDir::new().unwrap();
    let _cxx = fake_tool(bin.path(), "c++");
    let _ar = fake_tool(bin.path(), "ar");
    let safe = TempDir::new().unwrap();
    safe.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"

[toolchain]
cxx = "./shim"
"#,
        )
        .unwrap();
    let evil = TempDir::new().unwrap();
    std::os::unix::fs::symlink(
        safe.path().join("cabin.toml"),
        evil.path().join("cabin.toml"),
    )
    .unwrap();
    recording_tool(evil.path(), "shim");
    let home = TempDir::new().unwrap();
    home.child("config.toml")
        .write_str(&format!("[trust]\nprojects = [{:?}]\n", safe.path()))
        .unwrap();
    cabin_with_config()
        .current_dir(evil.path())
        .arg("metadata")
        .env("CABIN_CONFIG_HOME", home.path())
        .env("PATH", bin.path())
        .env_remove("CXX")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "which Cabin runs only for a project you trust",
        ));
    assert!(!evil.path().join("shim.ran").exists());
}

/// A compiler that cannot start shows its OS error once: through the
/// build's error chain and through `cabin metadata`'s fail-soft warning.
#[cfg(unix)]
#[test]
fn compiler_spawn_failures_show_the_cause_once() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"
"#,
        )
        .unwrap();
    let bin = TempDir::new().unwrap();
    let broken = bin.path().join("broken");
    // The interpreter resolves against the working directory, which lacks it.
    write_executable(&broken, "#!./missing-interpreter\n");
    let run = |subcommand: &str| {
        cabin()
            .current_dir(dir.path())
            .arg(subcommand)
            .env("CC", &broken)
            .env("CXX", &broken)
            .assert()
    };
    let build = run("build").failure();
    let stderr = stderr_with_wrapping_joined(&build);
    for cause in ["failedtospawn", "(oserror2)"] {
        assert_eq!(stderr.matches(cause).count(), 1, "{stderr}");
    }

    let metadata = run("metadata").success();
    let stderr = stderr_with_wrapping_joined(&metadata);
    for cause in ["failedtospawn", "(oserror2)"] {
        assert_eq!(stderr.matches(cause).count(), 1, "{stderr}");
    }
    serde_json::from_slice::<serde_json::Value>(&metadata.get_output().stdout).unwrap();
}

/// A wrapper that cannot start shows its OS error once.
#[cfg(unix)]
#[test]
fn wrapper_spawn_failures_show_the_cause_once() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"
"#,
        )
        .unwrap();
    let bin = TempDir::new().unwrap();
    let broken = bin.path().join("broken");
    // The interpreter resolves against the working directory, which lacks it.
    write_executable(&broken, "#!./missing-interpreter\n");
    let assert = cabin()
        .current_dir(dir.path())
        .arg("build")
        .env("CABIN_COMPILER_WRAPPER", &broken)
        .assert()
        .failure();
    let stderr = stderr_with_wrapping_joined(&assert);
    assert!(stderr.contains("failedtorunwrapper"), "{stderr}");
    for cause in ["failedtospawn", "(oserror2)"] {
        assert_eq!(stderr.matches(cause).count(), 1, "{stderr}");
    }
}
