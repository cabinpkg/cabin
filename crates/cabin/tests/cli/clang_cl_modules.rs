//! The LLVM driver in cl mode produces PCMs and native objects.
use super::cxx_modules::{compile_commands, module_cabin, msvc_at_least, write, write_packages};
use super::*;

#[cfg(unix)]
#[test]
fn mismatched_scanner_is_diagnosed_before_the_first_scan() {
    for (compiler, scanner) in [("20.1.8", "20.1.7"), ("20.1.8-rc1", "20.1.8-rc2")] {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        write_packages(root);
        let driver = fake_tool_with_output(
            root,
            "clang-cl",
            &format!("clang version {compiler}\nTarget: x86_64-pc-windows-msvc\n"),
            "",
            0,
        );
        let lib = fake_tool_with_output(root, "llvm-lib", "", "", 0);
        fake_tool_with_output(
            root,
            "clang-scan-deps",
            &format!("LLVM version {scanner}\n"),
            "",
            0,
        );
        for command in ["build", "check"] {
            cabin()
                .current_dir(root.join("base"))
                .env("CC", &driver)
                .env("CXX", &driver)
                .env("AR", &lib)
                .args([command, "--target", "x86_64-pc-windows-msvc"])
                .assert()
                .failure()
                .stderr(predicate::str::contains(format!(
                    "clang-cl {compiler} needs a matching clang-scan-deps"
                )))
                .stderr(predicate::str::contains(format!("reported {scanner}")));
        }
    }
}

fn tools() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let driver = which::which("clang-cl.exe").ok()?;
    let scanner = driver.with_file_name("clang-scan-deps.exe");
    if !scanner.is_file() || !driver.with_file_name("clang-tidy.exe").is_file() {
        return None;
    }
    let banner = Command::new(&driver).arg("--version").output().ok()?;
    let text = String::from_utf8(banner.stdout).ok()?;
    let compiler = cabin_core::parse_cxx_version_output(&text);
    let target = cabin_core::TargetPlatform::from_triple(compiler.target.as_deref()?).ok()?;
    if compiler.version?.major < 20 || !target.runs_on_build_machine() {
        return None;
    }
    let found = Command::new(&scanner).arg("--version").output().unwrap();
    eprintln!(
        "{} {text}{} {}",
        driver.display(),
        scanner.display(),
        String::from_utf8_lossy(&found.stdout)
    );
    Some(driver)
}

fn required_tools() -> Option<PathBuf> {
    let driver = tools();
    if driver.is_none() {
        assert_ne!(
            std::env::var("REQUIRE_CLANG_CL_MODULES").as_deref(),
            Ok("true"),
            "this job requires clang-cl 20+ with clang-scan-deps and clang-tidy"
        );
        eprintln!("skipping without clang-cl 20+, clang-scan-deps and clang-tidy");
    }
    driver
}

/// Windows cannot start the script `run-clang-tidy` by name. Read the
/// database that `cabin_tidy` writes with the real clang-tidy instead. With
/// `/WX`, it refuses unused arguments.
pub(super) fn clang_tidy(driver: &Path, dir: &Path, cabin_tidy: impl Fn(), sources: &[&str]) {
    let _ = fs::remove_file(dir.join("build/dev/compile_commands.json"));
    cabin_tidy();
    Command::new(driver.with_file_name("clang-tidy.exe"))
        .current_dir(dir)
        .args(["-p", "build/dev", "--checks=-*,clang-analyzer-core.*"])
        .args(sources)
        .assert()
        .success()
        // clang-tidy also succeeds when it skips a source.
        .stderr(predicate::str::contains("Compile command not found").not());
}

/// Clang ignores the `/std:c++23` of `cl.exe`. The database has an older
/// name of that flag, which Clang reads.
#[test]
fn clang_tidy_reads_the_cxx23_commands_of_cl() {
    let Some(driver) = required_tools() else {
        return;
    };
    if !msvc_at_least(52) {
        eprintln!("skipping: C++23 needs cl.exe 19.52+");
        return;
    }
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    write(
        dir,
        "cabin.toml",
        r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++23"

[target.app]
type = "executable"
sources = ["main.cc"]
"#,
    );
    // No header, because the Microsoft library can refuse an older Clang.
    write(
        dir,
        "main.cc",
        "static_assert(__cplusplus == 202302L);\nint main() { return 0; }\n",
    );
    let tidy = || {
        module_cabin("cl")
            .current_dir(dir)
            .env("CXXFLAGS", "/WX")
            .env("CABIN_TIDY", workspace_test_bin("cabin-tidy-fake-tidy"))
            .args(["tidy", "--build-dir", "build"])
            .assert()
            .success();
    };
    clang_tidy(&driver, dir, tidy, &["main.cc"]);
    let db = compile_commands(&dir.join("build"));
    let compiler = Path::new(db[0]["arguments"][0].as_str().unwrap());
    assert!(compiler.ends_with("cl.exe"), "{compiler:?}");
}

#[test]
fn cross_package_clang_cl_modules_and_depfiles() {
    let Some(driver) = required_tools() else {
        return;
    };
    require_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("two packages");
    write_packages(&root);
    let dir = root.join("greet");
    let build = dir.join("build");
    // Use the C runtime alone. Some Windows images pair clang-cl with
    // a Microsoft C++ library that requires a newer LLVM.
    write(
        &dir,
        "src/greet.cppm",
        "export module greet;\nexport import :part;\nexport int greet();\n",
    );
    write(
        &dir,
        "src/greet_impl.cc",
        "module greet;\nimport base;\nint greet() { return base() + part(); }\n",
    );
    write(
        &dir,
        "src/part.ixx",
        r#"module;
#include "choice.h"
export module greet:part;
export consteval int part() { return VALUE; }
"#,
    );
    let main = r#"#include <stdio.h>
#include "choice.h"
#if VALUE == 4
import base;
#elif defined(PAD639)
import greet;
#else
import missing;
#endif
int main() { printf("%d %d\n", greet(), part()); }
"#;
    write(&dir, "src/main.cc", main);
    write(&dir, "src/choice.h", "#define VALUE 2\n");

    // Force both scan and compile past CreateProcessW's command-line limit.
    let padding = "x".repeat(64);
    let defines: Vec<_> = (0..640).map(|i| format!("PAD{i}={padding}")).collect();
    let manifest = fs::read_to_string(dir.join("cabin.toml")).unwrap();
    let manifest = manifest
        .replace("part.cppm", "part.ixx")
        .replace("sources = ", &format!("defines = {defines:?}\nsources = "));
    write(&dir, "cabin.toml", &manifest);
    let app = |args: &[&str]| {
        module_cabin("clang-cl")
            .current_dir(&dir)
            .env("CC", &driver)
            .env("CXX", &driver)
            .env("CXXFLAGS", "/WX")
            .env("CABIN_TIDY", workspace_test_bin("cabin-tidy-fake-tidy"))
            .args(args)
            .args(["--build-dir", "build"])
            .assert()
    };
    app(&["run", "-j", "4"])
        .success()
        .stdout(predicate::str::diff("42 2\n").normalize());

    let mut providers = Vec::new();
    let mut partition = None;
    for command in compile_commands(&build) {
        let args = command["arguments"].as_array().unwrap();
        let compiler = Path::new(args[0].as_str().unwrap());
        assert!(compiler.ends_with("clang-cl.exe"), "{compiler:?}");
        let object = command["output"].as_str().unwrap();
        assert_eq!(Path::new(object).extension(), Some("obj".as_ref()));
        assert!(Path::new(object).is_file());
        let map = format!("{object}.modmap");
        let response = format!("@{map}");
        assert!(args.iter().any(|arg| arg == response.as_str()));
        let map = fs::read_to_string(map).unwrap();
        let report = fs::read(format!("{object}.ddi")).unwrap();
        let report: serde_json::Value = serde_json::from_slice(&report).unwrap();
        eprintln!("{compiler:?} {report}");
        let rule = &report["rules"][0];
        let module = rule["provides"][0]["logical-name"].as_str();
        assert_eq!(
            Path::new(&format!("{object}.pcm")).is_file(),
            module.is_some()
        );
        if let Some(name) = module {
            assert!(map.contains("-fmodule-output="), "{map}");
            if name == "greet:part" {
                partition = Some(PathBuf::from(format!("{object}.pcm")));
            }
            providers.push(name.to_owned());
        }
        if rule["requires"][0].is_object() {
            assert!(map.contains("-fmodule-file="), "{map}");
        }
    }
    providers.sort();
    assert_eq!(providers, ["base", "greet", "greet:part"]);
    app(&["-v", "build"])
        .success()
        .stderr(predicate::str::contains("ninja: no work to do."));
    let tidy = || {
        app(&["tidy"]).success();
    };
    clang_tidy(&driver, &dir, tidy, &["src/main.cc"]);
    write(&dir, "src/choice.h", "#define VALUE 3\n");
    app(&["run", "-j", "4"])
        .success()
        .stdout(predicate::str::diff("43 3\n").normalize());
    app(&["check"]).success();
    // The changed include must also invalidate the scan. Only collation
    // knows that base is a private dependency of the library.
    write(&dir, "src/choice.h", "#define VALUE 4\n");
    app(&["build"])
        .failure()
        .stderr(predicate::str::contains("private dependency"));
    write(&dir, "src/choice.h", "#define VALUE 2\n");
    build_gc::pass_active_days(&dir, 3);
    fs::rename(dir.join("src/part.ixx"), dir.join("src/part.cppm")).unwrap();
    write(
        &dir,
        "cabin.toml",
        &manifest.replace("part.ixx", "part.cppm"),
    );
    app(&["run", "-j", "4"])
        .success()
        .stdout(predicate::str::diff("42 2\n").normalize());
    app(&["clean", "--gc", "--max-age", "2"]).success();
    assert!(!partition.unwrap().exists());
    app(&["-v", "build"])
        .success()
        .stderr(predicate::str::contains("ninja: no work to do."));
    app(&["clean"]).success();
    app(&["check", "-j", "4"]).success();
}
