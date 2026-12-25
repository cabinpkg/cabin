//! Build the installed standard library module through Cabin and Ninja.

use std::path::{Path, PathBuf};

use assert_cmd::Command;
use assert_fs::TempDir;
use assert_fs::prelude::*;
use predicates::prelude::*;

mod common;
use common::{cabin, host_exe, host_static_lib, require_cxx_build_tools};

const MANIFEST: &str = r#"[package]
name = "answer"
version = "0.1.0"
cxx-standard = "c++23"

[target.answer]
type = "executable"
sources = ["main.cc"]
import-std = true
"#;

const MAIN: &str = r#"import std;
int main() {
    std::vector<int> values{40, 2};
    std::printf("%d\n", std::accumulate(values.begin(), values.end(), 0));
}
"#;

#[test]
fn ordinary_builds_stay_scan_free_and_older_modes_explain_the_opt_in() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let manifest = dir.child("cabin.toml");
    let old = MANIFEST.replace("c++23", "c++17");
    manifest
        .write_str(&old.replace("import-std = true", ""))
        .unwrap();
    dir.child("main.cc").write_str("int main() {}\n").unwrap();
    cabin().current_dir(&dir).arg("build").assert().success();
    let ninja = std::fs::read_to_string(dir.child("build/dev/build.ninja")).unwrap();
    assert!(!ninja.contains(": cxx_scan "));
    dir.child("build/dev/.std")
        .assert(predicate::path::missing());
    manifest.write_str(&old).unwrap();
    cabin()
        .current_dir(&dir)
        .arg("build")
        .assert()
        .failure()
        .stderr(predicate::str::contains("C++20"));
}

#[test]
fn a_manifest_conflict_reaches_the_provider_even_when_check_drops_the_user() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let conflicting = |cmd: &str| {
        cabin()
            .current_dir(&dir)
            .arg(cmd)
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "cabin::language::standard_flag_conflict",
            ));
    };
    let manifest = dir.child("cabin.toml");
    let supported = MANIFEST.replace("c++23", "c++20");
    manifest
        .write_str(&format!(
            r#"{supported}
[profile]
cxxflags = ["-std=c++20"]
"#
        ))
        .unwrap();
    dir.child("main.cc").write_str(MAIN).unwrap();
    conflicting("build");

    manifest
        .write_str(&supported.replace(
            "import-std = true",
            r#"deps = ["lib:lib"]

[dependencies]
lib = { path = "lib" }"#,
        ))
        .unwrap();
    dir.child("main.cc").write_str("int main() {}").unwrap();
    dir.child("lib/cabin.toml")
        .write_str(
            r#"[package]
name = "lib"
version = "0.1.0"
cxx-standard = "c++20"

[profile]
cxxflags = ["-std=c++20"]

[target.lib]
type = "library"
sources = ["lib.cc"]
import-std = true
"#,
        )
        .unwrap();
    dir.child("lib/lib.cc").write_str("import std;\n").unwrap();
    conflicting("check");
}

// Check for the vendor installation independently of Cabin. Once the
// driver reports metadata, failure to use it must fail the test.
fn installed(cxx: &Path, name: &str) -> bool {
    let output = Command::new(cxx)
        .args(["-std=c++23", "-stdlib=libc++"])
        .arg(format!("-print-file-name={name}"))
        .output()
        .unwrap();
    output.status.success()
        && Path::new(String::from_utf8_lossy(&output.stdout).trim()).is_absolute()
}

fn matching_headers(cxx: &Path) -> bool {
    Command::new(cxx)
        .args(["-std=c++23", "-stdlib=libc++", "-x", "c++", "-E", "-"])
        .write_stdin(r"#include <version>
#if defined(__apple_build_version__) || defined(_GLIBCXX_RELEASE) || _LIBCPP_VERSION / 10000 != __clang_major__
#error Need matching libc++ headers
#endif
#if __clang_major__ * 10000 + __clang_minor__ * 100 + __clang_patchlevel__ < 180102
#error Need LLVM Clang 18.1.2 or later
#endif
")
        .output().unwrap().status.success()
}

/// A compiler and the library whose `std` it builds.
struct Toolchain {
    cc: PathBuf,
    cxx: PathBuf,
    /// Selects the library where another could be the default.
    library: &'static str,
    /// Selects another library, which no link with `std` may do.
    other: &'static str,
    metadata: &'static str,
}

impl Toolchain {
    fn project(&self, dir: &TempDir, flags: &str) -> Command {
        let mut command = cabin();
        command
            .current_dir(dir)
            .env("CC", &self.cc)
            .env("CXX", &self.cxx)
            .env("CXXFLAGS", format!("{} {flags}", self.library));
        command
    }

    /// The value of a manifest's `cxxflags`.
    fn manifest_flags(&self, more: &[&str]) -> String {
        let flags: Vec<_> = self
            .library
            .split_whitespace()
            .chain(more.iter().copied())
            .collect();
        serde_json::to_string(&flags).unwrap()
    }
}

fn clang_with(available: impl Fn(&Path) -> bool) -> Option<Toolchain> {
    for suffix in ["", "-18", "-19", "-20", "-21", "-22", "-23"] {
        let Ok(cxx) = which::which(format!("clang++{suffix}")) else {
            continue;
        };
        let cc = cxx.with_file_name(format!("clang{suffix}"));
        let scanner = cxx
            .with_file_name(format!("clang-scan-deps{suffix}"))
            .is_file()
            || cxx
                .canonicalize()
                .is_ok_and(|path| path.with_file_name("clang-scan-deps").is_file());
        if cc.is_file() && scanner && matching_headers(&cxx) && available(&cxx) {
            return Some(Toolchain {
                cc,
                cxx,
                library: "-stdlib=libc++",
                other: "-stdlib=libstdc++",
                metadata: "libc++.modules.json",
            });
        }
    }
    None
}

fn gcc() -> Option<Toolchain> {
    for suffix in ["", "-15", "-16"] {
        let Ok(cxx) = which::which(format!("g++{suffix}")) else {
            continue;
        };
        let cc = cxx.with_file_name(host_exe(&format!("gcc{suffix}")));
        // Apple's g++ is Clang. The thread headers of MinGW-w64 13 declare
        // `static` functions, which GCC lets no module expose.
        let release = Command::new(&cxx)
            .args(["-x", "c++", "-E", "-"])
            .write_stdin(
                r"#include <cstdlib>
#if defined(__clang__) || _GLIBCXX_RELEASE < 15 || __MINGW64_VERSION_MAJOR == 13
#error
#endif
",
            )
            .output()
            .unwrap();
        if cc.is_file() && release.status.success() {
            return Some(Toolchain {
                cc,
                cxx,
                library: "",
                other: "-stdlib=libc++",
                metadata: "libstdc++.modules.json",
            });
        }
    }
    // CI sets this where it provides GCC 15, so that the tests cannot
    // pass by skipping.
    assert!(
        std::env::var("REQUIRE_GCC_IMPORT_STD").as_deref() != Ok("true"),
        "no GCC 15 or later that can build `std` on PATH"
    );
    eprintln!("skipping: no GCC 15 or later that can build `std` on PATH");
    None
}

#[test]
fn clang_libcxx() {
    require_cxx_build_tools();
    let Some(clang) = clang_with(|cxx| {
        installed(cxx, "libc++.modules.json") || installed(cxx, "c++/libc++.modules.json")
    }) else {
        eprintln!("skipping: no LLVM Clang with clang-scan-deps and libc++.modules.json on PATH");
        return;
    };
    // The vendor's own source does not pass every warning a user may enable.
    exercise(&clang, "-Werror -Wreserved-identifier");
    header_unit(&clang);
}

#[test]
fn clang_with_private_module_sources() {
    require_cxx_build_tools();
    let Some(clang) = clang_with(|_| true) else {
        eprintln!("skipping: no LLVM Clang with scanner and matching libc++ headers on PATH");
        return;
    };
    changed_installation(&clang);
}

#[test]
fn gcc_libstdcxx() {
    require_cxx_build_tools();
    let Some(gcc) = gcc() else { return };
    if cfg!(windows) {
        mingw(&gcc);
    } else {
        exercise(&gcc, "-Werror -Wsystem-headers -Wundef");
        header_unit(&gcc);
    }
}

// On Windows, GCC builds for a platform other than Cabin's default.
fn mingw(gcc: &Toolchain) {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml").write_str(MANIFEST).unwrap();
    let main = MAIN
        .replace("import std;", "import std.compat;")
        .replace("std::printf", "::printf");
    dir.child("main.cc").write_str(&main).unwrap();
    cabin()
        .current_dir(&dir)
        .args(["run", "--target", "x86_64-w64-mingw32", "--cxx"])
        .arg(&gcc.cxx)
        .assert()
        .success()
        .stdout(predicate::str::ends_with("42\n").or(predicate::str::ends_with("42\r\n")));
}

#[test]
#[cfg(unix)]
fn gcc_with_private_module_sources() {
    require_cxx_build_tools();
    if let Some(gcc) = gcc() {
        changed_installation(&gcc);
    }
}

fn exercise(toolchain: &Toolchain, flags: &str) {
    let cxx = &toolchain.cxx;
    let version = Command::new(cxx).arg("--version").output().unwrap();
    let banner = String::from_utf8_lossy(&version.stdout);
    eprintln!("using {}\n{banner}", cxx.display());
    let dir = TempDir::new().unwrap();
    dir.child("version")
        .write_str("#error project version is not the C++ header\n")
        .unwrap();
    let run = |build: &str, args: &[&str]| {
        toolchain
            .project(&dir, flags)
            .args(args)
            .args(["--build-dir", build, "-j", "4"])
            .assert()
    };
    let manifest = dir.child("cabin.toml");
    let main = dir.child("main.cc");
    let extension = MANIFEST.replace("c++23", "c++20");
    for (gnu, override_flag) in [(false, "-std=gnu++20"), (true, "-std=c++20")] {
        manifest
            .write_str(&format!("{extension}gnu-extensions = {gnu}\n"))
            .unwrap();
        main.write_str(&format!(
            r"{MAIN}static_assert(__cplusplus == 202002L);
#if defined(__STRICT_ANSI__) == {}
#error Wrong C++ dialect
#endif
",
            u8::from(gnu)
        ))
        .unwrap();
        run("extension", &["run"])
            .success()
            .stdout(predicate::str::ends_with("\n42\n"));
        toolchain
            .project(&dir, &format!("{flags} {override_flag}"))
            .arg("build")
            .assert()
            .failure()
            .stderr(predicate::str::contains("target's language mode"));
    }
    manifest.write_str(MANIFEST).unwrap();
    main.write_str(MAIN).unwrap();
    run("build", &["run"])
        .success()
        .stdout(predicate::str::ends_with("\n42\n"));
    run("build", &["-v", "build"])
        .success()
        .stdout(predicate::str::contains("ninja: no work to do."));
    toolchain
        .project(&dir, &format!("{flags} -std=c++20"))
        .arg("build")
        .assert()
        .failure()
        .stderr(predicate::str::contains("target's language mode"));
    toolchain
        .project(&dir, flags)
        .env("LDFLAGS", toolchain.other)
        .arg("build")
        .assert()
        .failure()
        .stderr(predicate::str::contains("at link time"));
    toolchain
        .project(&dir, flags)
        .env("LDFLAGS", toolchain.other)
        .arg("check")
        .assert()
        .success();
    #[cfg(unix)]
    toolchain
        .project(&dir, flags)
        .env("LDFLAGS", toolchain.other)
        .env("CABIN_TIDY", "true")
        .arg("tidy")
        .assert()
        .success();
    main.write_str(&MAIN.replace("40, 2", "41, 2")).unwrap();
    run("build", &["run"])
        .success()
        .stdout(predicate::str::ends_with("\n43\n"));
    run("checked", &["check"]).success();
    run("checked", &["-v", "check"])
        .success()
        .stdout(predicate::str::contains("ninja: no work to do."));
    main.write_str("import std;\nstd::vector<int> v = 42;\n")
        .unwrap();
    run("checked", &["check"])
        .failure()
        .stdout(predicate::str::contains("main.cc"));

    two_users(&dir, |command| run("both", &[command]));
}

// Keep standard headers out of the unit: Clang 20 and older can refuse
// such a unit beside `std`. The flag disables warnings because Clang
// calls header units experimental.
fn header_unit(toolchain: &Toolchain) {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(&format!(
            r#"{MANIFEST}
[target.answer.header-units]
"main.cc" = ["two.hpp"]
"#
        ))
        .unwrap();
    dir.child("two.hpp")
        .write_str("#pragma once\ninline int two() { return 2; }\n")
        .unwrap();
    let main = MAIN.replace("40, 2", "40, two()");
    dir.child("main.cc")
        .write_str(&format!("import \"two.hpp\";\n{main}"))
        .unwrap();
    toolchain
        .project(&dir, "-w")
        .arg("run")
        .assert()
        .success()
        .stdout(predicate::str::ends_with("\n42\n"));
}

fn two_users(dir: &TempDir, run: impl Fn(&str) -> assert_cmd::assert::Assert) {
    let manifest = dir.child("cabin.toml");
    let main = dir.child("main.cc");
    // Both targets import std, each with its own include directories and
    // macros. The reader of numbers also needs the transitive mapping,
    // even though it doesn't name std directly.
    let both = format!(
        r#"{MANIFEST}deps = ["numbers"]

[target.numbers]
type = "library"
sources = ["numbers.cppm", "reader.cc"]
include-dirs = ["include"]
defines = ["NUMBERS=21"]
import-std = true
"#
    );
    manifest.write_str(&both).unwrap();
    dir.child("include/numbers.h")
        .write_str("inline int stored() { return NUMBERS; }\n")
        .unwrap();
    dir.child("numbers.cppm")
        .write_str(
            r#"module;
#include "numbers.h"
export module numbers;
import std;
export int number() { return std::vector<int>{stored()}.front(); }
"#,
        )
        .unwrap();
    dir.child("reader.cc")
        .write_str("import numbers;\nint read_number() { return number(); }\n")
        .unwrap();
    // Only `std.compat` has the global names of the C library.
    main.write_str(
        r#"import std.compat;
import numbers;
int read_number();
int main() { ::printf("%d\n", std::max(0, number() + read_number())); }
"#,
    )
    .unwrap();
    run("run")
        .success()
        .stdout(predicate::str::ends_with("\n42\n"));
    let ninja = std::fs::read_to_string(dir.child("both/dev/build.ninja")).unwrap();
    assert_eq!(ninja.matches("/std.o: cxx_compile ").count(), 1);
    let link = ninja
        .lines()
        .find(|line| line.contains(": link_executable "))
        .unwrap();
    assert_eq!(link.matches("/std.o ").count(), 1, "{link}");

    manifest
        .write_str(&both.replace("deps =", "defines = ['_DIFFERENT']\ndeps ="))
        .unwrap();
    run("build")
        .failure()
        .stderr(predicate::str::contains("incompatible `std` modules"));

    // A downstream import of numbers still brings in its private BMI
    // dependency. It needs no second opt-in or second link input.
    manifest
        .write_str(&both.replacen("import-std = true", "", 1))
        .unwrap();
    main.write_str("import numbers;\nint main() { return number() != 21; }\n")
        .unwrap();
    run("run").success();
}

const PRIVATE_METADATA: &str = r#"{
    "version": 1, "revision": 1,
    "modules": [{
        "logical-name": "std", "is-std-library": true, "source-path": "mock.cppm",
        "local-arguments": {"system-include-directories": ["first"]}
    }, {
        "logical-name": "std.compat", "is-std-library": true, "source-path": "compat.cppm"
    }]
}"#;

// -B makes the driver report a private installation. Nothing here
// touches the installed metadata, headers or module source.
fn changed_installation(toolchain: &Toolchain) {
    let dir = TempDir::new().unwrap();
    let vendor = dir.child("private vendor");
    let metadata = vendor.child(toolchain.metadata);
    let json = PRIVATE_METADATA;
    metadata.write_str(json).unwrap();
    dir.child("cabin.toml").write_str(MANIFEST).unwrap();
    dir.child("main.cc")
        .write_str(
            r#"#include <vector>
#ifdef VENDOR_VECTOR
#error module-only header leaked into the consumer
#endif
import std;
extern "C" int printf(const char*, ...);
int main() { printf("%d\n", base + offset()); }
"#,
        )
        .unwrap();
    let selected = format!("-Werror -B\"{}\"", vendor.display());
    let configured = || toolchain.project(&dir, &selected);
    let run = || configured().arg("run").assert();
    run()
        .failure()
        .stderr(predicate::str::contains("mock.cppm"));
    // A changed header must reach the importer through the BMI, while
    // the out-of-line function requires the provider object at link time.
    // Matching <version> macros do not imply matching public headers.
    let source = r"module;
#include <vector>
export module std;
export constexpr int base = VALUE;
export int offset() { return 2; }
";
    vendor
        .child("compat.cppm")
        .write_str("export module std.compat;\nexport import std;\n")
        .unwrap();
    let module = vendor.child("mock.cppm");
    let header = vendor.child("first/vector");
    header
        .write_str("#define VENDOR_VECTOR\n#define VALUE 40\n")
        .unwrap();
    module.write_str("export module another;\n").unwrap();
    run().failure().stdout(predicate::str::contains(
        "declares `another`, expected `std`",
    ));
    module.write_str(source).unwrap();
    run().success().stdout(predicate::str::ends_with("\n42\n"));
    let provider = std::fs::read_dir(dir.child("build/dev/.std"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|directory| directory.join("std.o").is_file())
        .expect("the successful compile wrote a provider object");
    // A header that appears earlier in the search path must rebuild the
    // module, although the header it used before did not change.
    let user = dir.child("user");
    user.create_dir_all().unwrap();
    let priority_flags = format!("{selected} -isystem ../../user");
    let priority = |answer| {
        toolchain
            .project(&dir, &priority_flags)
            .args(["run", "--build-dir", "priority"])
            .assert()
            .success()
            .stdout(predicate::str::ends_with(format!("\n{answer}\n")));
    };
    priority(42);
    user.child("vector")
        .write_str("#define VALUE 10\n")
        .unwrap();
    priority(12);
    let different = vendor.child("first/version");
    different.write_str("#define OTHER_LIBRARY 1\n").unwrap();
    run().failure().stderr(predicate::str::contains(
        "select different <version> headers",
    ));
    std::fs::remove_file(different.path()).unwrap();
    header.write_str("#define VALUE 41\n").unwrap();
    run().success().stdout(predicate::str::ends_with("\n43\n"));
    module
        .write_str(&source.replace("return 2", "return 3"))
        .unwrap();
    run().success().stdout(predicate::str::ends_with("\n44\n"));
    vendor
        .child("second/vector")
        .write_str("#define VALUE 42\n")
        .unwrap();
    metadata
        .write_str(&json.replace("first", "second"))
        .unwrap();
    run().success().stdout(predicate::str::ends_with("\n45\n"));

    shared_user(&dir, configured);
    shared_dependency(&dir, toolchain);
    ordinary_dependency(&dir, toolchain, configured);
    archive_user(&dir, configured);
    link_installed_archives(&dir, toolchain);
    collect_unused(&dir, &provider);
    run().success();
    cabin().current_dir(&dir).arg("clean").assert().success();
    dir.child("build/dev").assert(predicate::path::missing());
    module.assert(predicate::path::is_file());
}

fn collect_unused(dir: &TempDir, provider: &Path) {
    // Age the old provider out of the catalog, including its BMI and
    // scan products, without changing the machine's clock.
    let build = dir.join("build");
    let lock = cabin_build::gc::BuildDirLock::shared(&build, || {}).unwrap();
    for day in 1..=3 {
        cabin_build::gc::record_use(&build, [], cabin_build::gc::today() + day).unwrap();
    }
    drop(lock);
    cabin()
        .current_dir(dir)
        .args(["clean", "--gc", "--max-age", "2"])
        .assert()
        .success();
    assert!(
        !provider.exists(),
        "uncollected files in {}",
        provider.display()
    );
}

// A shared library already linked the provider. Its public interface
// can still require the same std in the importing program.
fn shared_user(dir: &TempDir, configured: impl Fn() -> Command) {
    let manifest = dir.child("cabin.toml");
    let package = format!(
        r#"{MANIFEST}deps = ["numbers"]

[target.numbers]
type = "shared-library"
sources = ["numbers.cppm"]
import-std = true
"#
    );
    manifest.write_str(&package).unwrap();
    dir.child("numbers.cppm")
        .write_str(
            r"export module numbers;
import std;
export int number() { return base; }
",
        )
        .unwrap();
    let main = dir.child("main.cc");
    main.write_str(
        r"import std;
import numbers;
int main() { return base != number(); }
",
    )
    .unwrap();
    configured().arg("run").assert().success();
    manifest
        .write_str(&format!("{package}defines = ['_DIFFERENT']\n"))
        .unwrap();
    configured()
        .arg("build")
        .assert()
        .failure()
        .stderr(predicate::str::contains("incompatible `std` modules"));

    let indirect = package.replacen("import-std = true", "", 1);
    manifest.write_str(&indirect).unwrap();
    main.write_str("import numbers;\nint main() { return number() != 42; }\n")
        .unwrap();
    configured().arg("run").assert().success();
    let ninja = std::fs::read_to_string(dir.child("build/dev/build.ninja")).unwrap();
    let program = ninja
        .lines()
        .find(|line| line.contains(": link_executable ") && line.contains("main.cc"))
        .unwrap();
    assert!(!program.contains("/std.o "), "{program}");

    let mixed = indirect.replace(r#"["numbers"]"#, r#"["numbers", "extra"]"#);
    manifest
        .write_str(&format!(
            r#"{mixed}
[target.extra]
type = "library"
sources = ["extra.cc"]
defines = ["_DIFFERENT"]
import-std = true
"#
        ))
        .unwrap();
    dir.child("extra.cc").write_str("import std;\n").unwrap();
    configured().arg("check").assert().success();
    configured()
        .arg("build")
        .assert()
        .failure()
        .stderr(predicate::str::contains("incompatible `std` modules"));
}

// A shared library can serve C++17 clients through its C API while
// C++23 clients can also import the module.
fn shared_dependency(dir: &TempDir, toolchain: &Toolchain) {
    let prefix = format!("-B{}", dir.child("private vendor").display());
    dir.child("shim/cabin.toml")
        .write_str(&format!(
            r#"[package]
name = "shim"
version = "0.1.0"
cxx-standard = "c++23"

[profile]
cxxflags = {}

[target.numbers]
type = "shared-library"
sources = ["numbers.cppm", "api.cc"]
interface-cxx-standard = "c++17"
import-std = true
"#,
            toolchain.manifest_flags(&[&prefix])
        ))
        .unwrap();
    dir.child("shim/numbers.cppm")
        .write_str("export module numbers;\nimport std;\nexport int number() { return base; }\n")
        .unwrap();
    dir.child("shim/api.cc")
        .write_str("import numbers;\nextern \"C\" int answer() { return number(); }\n")
        .unwrap();
    let client = MANIFEST.replace(
        "import-std = true",
        r#"deps = ["shim:numbers"]

[dependencies]
shim = { path = "shim" }"#,
    );
    let manifest = dir.child("cabin.toml");
    let main = dir.child("main.cc");
    main.write_str("extern \"C\" int answer();\nint main() { return answer() != 42; }\n")
        .unwrap();
    for level in ["c++17", "c++20"] {
        manifest.write_str(&client.replace("c++23", level)).unwrap();
        // They choose their own library, unlike a client of the module.
        let mut run = toolchain.project(dir, "");
        run.env_remove("CXXFLAGS");
        if !toolchain.library.is_empty() {
            run.env("LDFLAGS", "-stdlib=platform");
        }
        run.arg("run").assert().success();
    }
    manifest.write_str(&client).unwrap();
    main.write_str("import numbers;\nint main() { return number() != 42; }\n")
        .unwrap();
    toolchain
        .project(dir, "")
        .env("LDFLAGS", toolchain.other)
        .arg("build")
        .assert()
        .failure()
        .stderr(predicate::str::contains("at link time"));
    toolchain.project(dir, "").arg("run").assert().success();
}

// Environment flags only reach the primary package. Even a static
// dependency that imports no modules can need C++ runtime symbols.
fn ordinary_dependency(dir: &TempDir, toolchain: &Toolchain, configured: impl Fn() -> Command) {
    let root = MANIFEST.replace(
        "sources = [\"main.cc\"]",
        r#"sources = ["main.cc"]
deps = ["ordinary:ordinary"]"#,
    );
    let root = format!(
        r#"{root}
[dependencies]
ordinary = {{ path = "ordinary" }}
"#
    );
    let manifest = dir.child("cabin.toml");
    manifest.write_str(&root).unwrap();
    dir.child("main.cc")
        .write_str("import std;\nvoid print(int);\nint main() { print(base); }\n")
        .unwrap();
    let dep = dir.child("ordinary/cabin.toml");
    let library = r#"[package]
name = "ordinary"
version = "0.1.0"
cxx-standard = "c++17"

[target.ordinary]
type = "library"
sources = ["print.cc"]
"#;
    dir.child("ordinary/print.cc")
        .write_str("#include <iostream>\nvoid print(int x) { std::cout << x << std::endl; }\n")
        .unwrap();
    dep.write_str(&format!(
        "{library}\n[profile]\ncxxflags = [{:?}]\n",
        toolchain.other
    ))
    .unwrap();
    configured()
        .arg("build")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "all C++ objects linked with `std`",
        ));
    dep.write_str(library).unwrap();
    manifest
        .write_str(&format!(
            "{root}\n[profile.dev]\ncxxflags = {}\n",
            toolchain.manifest_flags(&[])
        ))
        .unwrap();
    configured()
        .arg("run")
        .assert()
        .success()
        .stdout(predicate::str::ends_with("\n42\n"));
}

// The client uses an ordinary library. Both Cabin's link and the
// installed archive need the private std object.
fn archive_user(dir: &TempDir, configured: impl Fn() -> Command) {
    let package = MANIFEST.replace(
        "import-std = true",
        r#"deps = ["values"]

[target.values]
type = "library"
sources = ["values.cc"]
deps = ["inner"]
import-std = true

[target.inner]
type = "library"
sources = ["inner.cc"]
import-std = true"#,
    );
    let manifest = dir.child("cabin.toml");
    manifest.write_str(&package).unwrap();
    dir.child("inner.cc")
        .write_str("import std.compat;\nint inner() { return offset(); }\n")
        .unwrap();
    dir.child("values.cc")
        .write_str("import std;\nint inner();\nint value() { return base + inner(); }\n")
        .unwrap();
    dir.child("main.cc")
        .write_str("int value();\nint main() { return value() != 45; }\n")
        .unwrap();
    configured().arg("run").assert().success();
    let ninja = std::fs::read_to_string(dir.child("build/dev/build.ninja")).unwrap();
    assert!(
        !ninja
            .lines()
            .any(|line| line.contains(": cxx_scan ") && line.contains("main.cc"))
    );
    let install = |prefix: &str| {
        let mut command = configured();
        command.args(["install", "--offline", "--path", ".", "--root", prefix]);
        command
    };
    let library = || {
        install("prefix")
            .args(["--lib", "values", "--lib", "inner"])
            .assert()
    };
    manifest
        .write_str(&format!("{package}\ndefines = ['_DIFFERENT']\n"))
        .unwrap();
    library()
        .failure()
        .stderr(predicate::str::contains("incompatible `std` modules"));
    manifest.write_str(&package).unwrap();
    for (prefix, libs) in [("binary", &[][..]), ("combined", &["--lib", "values"][..])] {
        let mut command = install(prefix);
        if cfg!(target_os = "macos") {
            command.env("LDFLAGS", "-Wl,-all_load");
        }
        command
            .args(["--bin", "answer"])
            .args(libs)
            .assert()
            .success();
        Command::new(dir.join(prefix).join("bin").join(host_exe("answer")))
            .assert()
            .success();
    }
    library().success();
}

fn link_installed_archives(dir: &TempDir, toolchain: &Toolchain) {
    let executable = dir.child(host_exe("external"));
    let lib = dir.join("prefix/lib");
    let companions: Vec<_> = std::fs::read_dir(&lib)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name.to_string_lossy().contains("+std"))
        .collect();
    assert_eq!(companions.len(), 1, "{companions:?}");
    let companion = companions[0].to_str().unwrap();
    for name in ["values", "inner"] {
        dir.child(format!("prefix/lib/pkgconfig/answer-{name}.pc"))
            .assert(predicate::str::contains(companion).count(1));
    }
    let mut link = Command::new(&toolchain.cxx);
    link.args(toolchain.library.split_whitespace())
        .arg(dir.child("main.cc").path());
    if cfg!(target_os = "macos") {
        link.arg("-Wl,-all_load");
    } else if cfg!(target_os = "linux") {
        link.arg("-Wl,--whole-archive");
    }
    if cfg!(unix) && common::command_exists("pkg-config") {
        let flags = Command::new("pkg-config")
            .env_remove("PKG_CONFIG_PATH")
            .env("PKG_CONFIG_LIBDIR", lib.join("pkgconfig"))
            .args(["--static", "--libs", "answer-values"])
            .assert()
            .success();
        let output = std::str::from_utf8(&flags.get_output().stdout).unwrap();
        assert_eq!(output.matches(companion).count(), 1, "{output}");
        link.args(cabin_env::split_flag_text(output).unwrap());
    } else {
        eprintln!("skipping pkg-config consumer, linking the installed archives directly");
        link.arg(lib.join(host_static_lib("values")))
            .arg(lib.join(host_static_lib("inner")))
            .arg(lib.join(companion));
    }
    if cfg!(target_os = "linux") {
        link.arg("-Wl,--no-whole-archive");
    }
    link.arg("-o").arg(executable.path()).assert().success();
    Command::new(executable.path()).assert().success();
}
