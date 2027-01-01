//! Programs that a real cross toolchain builds and that then run: on
//! 32-bit x86, on a big-endian machine, and on Android.  Ignored by
//! default, since they need those toolchains and a way to run what
//! they build; each test names what it uses.

#![cfg(target_os = "linux")]

use std::fs;
use std::path::Path;

use assert_fs::TempDir;
use assert_fs::prelude::*;
use predicates::prelude::*;

mod common;
use common::*;

/// A C and C++ library, a program that prints what it finds on the
/// machine it runs on, a test in C, and a build script, which runs on
/// the build machine and tells the program what Cabin told it.
///
/// `lost` returns 0 when the sum it stores in a variable is rounded to
/// `double`, and 1 when the variable keeps excess precision.
#[allow(clippy::too_many_lines)] // the files of one package
fn write_probe(dir: &Path) {
    require_c_and_cxx_build_tools();
    let write = |path: &str, body: &str| {
        assert_fs::fixture::ChildPath::new(dir.join(path))
            .write_str(body)
            .unwrap();
    };
    write(
        "cabin.toml",
        r#"[package]
name = "probe"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"
gnu-extensions = true

[target.sums]
type = "library"
sources = ["src/lost.c", "src/lost.cc"]
include-dirs = ["include"]
float-store = true

[target.probe]
type = "executable"
sources = ["src/main.cc"]
deps = ["sums"]

[target.sums_test]
type = "test"
sources = ["tests/sums_test.c"]
deps = ["sums"]

[target.'cfg(arch = "x86")'.profile]
defines = ["CFG_ARCH=\"x86\""]

[target.'cfg(arch = "x86_64")'.profile]
defines = ["CFG_ARCH=\"x86_64\""]

[target.'cfg(arch = "s390x")'.profile]
defines = ["CFG_ARCH=\"s390x\""]

[target.'cfg(endian = "big")'.profile]
defines = ["CFG_ENDIAN=\"big\""]

[target.'cfg(endian = "little")'.profile]
defines = ["CFG_ENDIAN=\"little\""]

# So that no runner has to find the target's libraries.
[target.'cfg(os = "linux")'.profile]
defines = ["CFG_OS=\"linux\""]
ldflags = ["-static"]

[target.'cfg(os = "android")'.profile]
defines = ["CFG_OS=\"android\""]
ldflags = ["-static-libstdc++"]
"#,
    );
    write(
        "build.c",
        r##"#include <stdio.h>
#include <stdlib.h>

int main(void) {
    const int one = 1;
    const char *order = *(const char *)&one == 1 ? "little" : "big";
    const char *out = getenv("CABIN_OUT_DIR");
    char path[4096];
    snprintf(path, sizeof path, "%s/script.h", out);
    FILE *header = fopen(path, "w");
    FILE *result = fopen(getenv("CABIN_RESULT_FILE"), "w");
    if (!header || !result) {
        return 1;
    }
    fprintf(header, "#define SCRIPT_POINTER %d\n", (int)sizeof(void *));
    fprintf(header, "#define SCRIPT_ENDIAN \"%s\"\n", order);
    fprintf(header, "#define SCRIPT_TARGET \"%s\"\n", getenv("CABIN_TARGET_ARCH"));
    fprintf(result, "include-dir probe %s\n", out);
    return fclose(header) != 0 || fclose(result) != 0;
}
"##,
    );
    write(
        "include/lost.h",
        r#"#ifdef __cplusplus
extern "C" {
#endif
int lost_in_c(double big, double small);
int lost_in_cxx(double big, double small);
#ifdef __cplusplus
}
#endif
"#,
    );
    let lost = |name: &str| {
        format!(
            r#"#include "lost.h"

int {name}(double big, double small) {{
    double sum = big + small;
    return sum - big != 0;
}}
"#
        )
    };
    write("src/lost.c", &lost("lost_in_c"));
    write("src/lost.cc", &lost("lost_in_cxx"));
    write(
        "src/main.cc",
        r#"#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <stdexcept>
#include <string>

#include "lost.h"
#include "script.h"

#if defined(__ANDROID__)
#define COMPILED_OS "android"
#else
#define COMPILED_OS "linux"
#endif

int main(int argc, char **argv) {
    const int one = 1;
    char first;
    std::memcpy(&first, &one, 1);
    std::printf("cfg %s %s %s\n", CFG_ARCH, CFG_OS, CFG_ENDIAN);
    std::printf("run %s pointer=%d %s\n", COMPILED_OS, static_cast<int>(sizeof(void *)),
                first == 1 ? "little" : "big");
    std::printf("script %s pointer=%d %s\n", SCRIPT_TARGET, SCRIPT_POINTER, SCRIPT_ENDIAN);
    std::printf("lost c=%d cxx=%d\n", lost_in_c(1e16, 1), lost_in_cxx(1e16, 1));
    try {
        throw std::runtime_error("thrown");
    } catch (const std::exception &error) {
        std::printf("caught %s\n", error.what());
    }
    return argc > 1 ? std::atoi(argv[1]) : 0;
}
"#,
    );
    write(
        "tests/sums_test.c",
        r#"#include "lost.h"

int main(void) { return lost_in_c(1e16, 1) + lost_in_cxx(1e16, 1); }
"#,
    );
}

/// A toolchain for `triple`, whose programs `runner` runs.
struct Toolchain<'a> {
    triple: &'a str,
    cc: &'a str,
    cxx: &'a str,
    ar: &'a str,
    runner: &'a [&'a str],
}

impl Toolchain<'_> {
    /// `cabin <subcommand>` on `dir`'s package with this toolchain.
    fn cabin(&self, dir: &Path, subcommand: &str) -> assert_cmd::Command {
        let config = dir.join(".cabin/config.toml");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(
            config,
            format!("[runner]\n\"{}\" = {:?}\n", self.triple, self.runner),
        )
        .unwrap();
        let mut command = cabin();
        command
            .env_remove("CABIN_NO_CONFIG")
            .current_dir(dir)
            .args([subcommand, "--release", "--target", self.triple])
            .args(["--cc", self.cc, "--cxx", self.cxx, "--ar", self.ar]);
        command
    }

    /// Runs the probe's program and its test, and expects the program
    /// to find each line of `found`, and its exit status to come back.
    fn finds(&self, dir: &Path, found: &[&str]) {
        let mut run = self.cabin(dir, "run").assert().success();
        for line in found {
            run = run.stdout(predicate::str::contains(format!("{line}\n")));
        }
        self.cabin(dir, "run").args(["--", "3"]).assert().code(3);
        self.cabin(dir, "test").assert().success();
    }
}

/// What the build script finds on the build machine for `arch`.
fn script(arch: &str) -> String {
    let (pointer, order) = (
        size_of::<usize>(),
        if cfg!(target_endian = "big") {
            "big"
        } else {
            "little"
        },
    );
    format!("script {arch} pointer={pointer} {order}")
}

/// `g++-i686-linux-gnu`; an x86-64 kernel runs its programs itself.
/// The runs without `float-store` show that it is what rounds the sums:
/// GCC computes them on the x87 and otherwise keeps the excess precision.
#[test]
#[ignore = "needs GCC for i686-linux-gnu on an x86-64 machine"]
fn gcc_programs_run_on_32_bit_x86() {
    let dir = TempDir::new().unwrap();
    write_probe(dir.path());
    let toolchain = Toolchain {
        triple: "i686-unknown-linux-gnu",
        cc: "i686-linux-gnu-gcc",
        cxx: "i686-linux-gnu-g++",
        ar: "i686-linux-gnu-ar",
        runner: &["env"],
    };
    toolchain.finds(
        dir.path(),
        &[
            "cfg x86 linux little",
            "run linux pointer=4 little",
            &script("x86"),
            "lost c=0 cxx=0",
            "caught thrown",
        ],
    );

    let manifest = dir.path().join("cabin.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, text.replace("float-store = true\n", "")).unwrap();
    toolchain
        .cabin(dir.path(), "run")
        .assert()
        .success()
        .stdout(predicate::str::contains("lost c=1 cxx=1\n"));
    toolchain
        .cabin(dir.path(), "test")
        .assert()
        .failure()
        .stdout(predicate::str::contains(
            "test probe:sums_test ... FAILED (exit 2)",
        ));
}

/// `g++-s390x-linux-gnu` and `qemu-user`.
#[test]
#[ignore = "needs GCC for s390x-linux-gnu and qemu-s390x"]
fn gcc_programs_run_on_a_big_endian_machine() {
    let dir = TempDir::new().unwrap();
    write_probe(dir.path());
    Toolchain {
        triple: "s390x-unknown-linux-gnu",
        cc: "s390x-linux-gnu-gcc",
        cxx: "s390x-linux-gnu-g++",
        ar: "s390x-linux-gnu-ar",
        runner: &["qemu-s390x"],
    }
    .finds(
        dir.path(),
        &[
            "cfg s390x linux big",
            "run linux pointer=8 big",
            &script("s390x"),
            "lost c=0 cxx=0",
            "caught thrown",
        ],
    );
}

/// The Android NDK that `ANDROID_NDK_HOME` names, and an x86-64 device
/// or emulator that `adb` reaches.
#[test]
#[ignore = "needs the Android NDK and an x86-64 Android device"]
fn ndk_programs_run_on_android() {
    let dir = TempDir::new().unwrap();
    write_probe(dir.path());
    let ndk = std::env::var("ANDROID_NDK_HOME").unwrap();
    let tool = |name: &str| format!("{ndk}/toolchains/llvm/prebuilt/linux-x86_64/bin/{name}");
    let runner = r#"adb push "$0" /data/local/tmp/probe >&2 &&
adb shell chmod 755 /data/local/tmp/probe && adb shell /data/local/tmp/probe "$@""#;
    Toolchain {
        triple: "x86_64-linux-android24",
        cc: &tool("clang"),
        cxx: &tool("clang++"),
        ar: &tool("llvm-ar"),
        runner: &["sh", "-c", runner],
    }
    .finds(
        dir.path(),
        &[
            "cfg x86_64 android little",
            "run android pointer=8 little",
            &script("x86_64"),
            "lost c=0 cxx=0",
            "caught thrown",
        ],
    );
}
