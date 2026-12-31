#![allow(
    clippy::needless_raw_string_hashes,
    clippy::uninlined_format_args,
    clippy::too_many_lines,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::doc_markdown,
    clippy::items_after_statements
)]

//! End-to-end tests for the user-facing example projects under
//! `examples/`.  Each test copies one example into a temp dir and
//! drives `cabin build` / `cabin run` / `cabin test` against it through
//! the compiled `cabin` binary, so CI checks the examples against the
//! Cabin of the same commit.

use assert_cmd::Command;
use assert_fs::TempDir;
use assert_fs::prelude::*;

mod common;
use common::*;

/// `cabin <args>` on the copy `dir` of an example.
fn cabin_on(dir: &TempDir, args: &[&str]) -> Command {
    let mut command = cabin();
    command
        .args(args)
        .arg("--manifest-path")
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"));
    command
}

/// [`cabin_on`] with the pinned catalog's packages as the registry, and
/// a cache of the copy's own: tests that fetch one package at the same
/// time must not share its source tree.
fn cabin_with_ports(dir: &TempDir, args: &[&str]) -> Command {
    let mut command = cabin_on(dir, args);
    command
        .arg("--cache-dir")
        .arg(dir.path().join("cache"))
        .arg("--index-path")
        .arg(pinned_ports_registry());
    command
}

/// Runs `command`, which must succeed and print each of `expected`, and
/// returns what it prints.
fn prints(command: &mut Command, expected: &[&str]) -> String {
    let output = command.assert().success().get_output().clone();
    let stdout = String::from_utf8(output.stdout).expect("stdout is utf-8");
    for needle in expected {
        assert!(
            stdout.contains(needle),
            "missing `{needle}`; stdout = {stdout}"
        );
    }
    stdout
}

/// Builds the copy `dir` of an example of the pinned catalog's packages,
/// then runs it, as [`prints`] does.
fn builds_and_prints(dir: &TempDir, expected: &[&str]) -> String {
    cabin_with_ports(dir, &["build"]).assert().success();
    prints(&mut cabin_with_ports(dir, &["run"]), expected)
}

#[test]
fn hello_c_builds_and_runs() {
    require_c_and_cxx_build_tools();
    let dir = copy_example("hello-c");
    cabin_on(&dir, &["build"]).assert().success();
    let artifact = dir.path().join(format!(
        "build/dev/packages/hello-c/hello-c{}",
        std::env::consts::EXE_SUFFIX
    ));
    prints(&mut Command::new(artifact), &["Hello from Cabin (C)"]);
}

#[test]
fn hello_cpp_builds_and_runs() {
    require_cxx_build_tools();
    let dir = copy_example("hello-cpp");
    prints(&mut cabin_on(&dir, &["run"]), &["Hello from Cabin (C++)"]);
}

#[test]
fn assembly_builds_and_runs() {
    require_c_and_cxx_build_tools();
    let dir = copy_example("assembly");
    // GNU `.S` on Linux and macOS, MASM through `ml64.exe` on
    // Windows; the program exits non-zero unless the assembly
    // returned the target's `ANSWER_VALUE` define.
    prints(&mut cabin_on(&dir, &["run"]), &["Assembled answer: 42"]);
}

#[test]
fn simd_dispatch_builds_and_runs() {
    require_c_and_cxx_build_tools();
    let dir = copy_example("simd-dispatch");
    // GCC and Clang reject the SSE4.1 source without `-msse4.1`; `cl.exe`
    // takes it without a flag.  An x86 host with SSE4.1 runs that
    // variant, and other hosts never compile it.
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    let variant = if std::arch::is_x86_feature_detected!("sse4.1") {
        "sse4.1"
    } else {
        "generic"
    };
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    let variant = "generic";
    let expected = format!("max = 42 ({variant})");
    prints(&mut cabin_on(&dir, &["run"]), &[&expected]);
}

#[test]
fn precompiled_headers_builds_and_runs_with_and_without_them() {
    require_c_and_cxx_build_tools();
    let dir = copy_example("precompiled-headers");
    for options in [&[][..], &["--no-pch"]] {
        let stdout = prints(cabin_on(&dir, &["run"]).args(options), &[]);
        assert_eq!(
            stdout.replace("\r\n", "\n"),
            "word counts:\nbuild 1\nfast 1\npch 2\nchecksum 844\n",
            "{options:?}"
        );
    }
}

#[test]
fn platform_cfg_builds_and_runs() {
    require_c_and_cxx_build_tools();
    let dir = copy_example("platform-cfg");
    // The `[target.'cfg(...)']` conditions resolve against the host
    // platform, so each OS compiles its own define and its own C
    // source and prints both - exercising the per-platform define
    // path (MSVC `/D` on Windows, GCC/Clang `-D` elsewhere) and source
    // selection end to end.  The two C sources define one symbol, so
    // compiling the other platform's too would fail the link.
    let expected = if cfg!(windows) {
        [
            "Hello from Cabin on Windows",
            "Compiled src/platform_windows.c",
        ]
    } else {
        ["Hello from Cabin on Unix", "Compiled src/platform_unix.c"]
    };
    prints(&mut cabin_on(&dir, &["run"]), &expected);
}

#[test]
fn library_and_app_builds_and_runs() {
    require_cxx_build_tools();
    let dir = copy_example("library-and-app");
    prints(&mut cabin_on(&dir, &["run"]), &["Hello, Cabin!"]);
}

#[test]
fn header_only_lib_builds_and_runs() {
    require_cxx_build_tools();
    let dir = copy_example("header-only-lib");
    // Both lines require code compiled against the `header-only`
    // target's include dir; the target itself contributes no archive
    // to the link, so a passing run proves the graph-only edge.
    prints(
        &mut cabin_on(&dir, &["run"]),
        &[
            "circle area (r = 2): 12.57",
            "rectangle area (3 x 4): 12.00",
        ],
    );
}

#[test]
fn build_script_header_builds_and_runs() {
    require_c_and_cxx_build_tools();
    let dir = copy_example("build-script-header");
    prints(
        &mut cabin_on(&dir, &["run"]),
        &[&format!(
            "built with the dev profile for {}",
            std::env::consts::OS
        )],
    );
}

/// The example is C only, its build script included: it builds on a
/// `PATH` that holds no C++ compiler.
#[cfg(unix)]
#[test]
fn build_script_header_builds_without_a_cxx_compiler() {
    require_c_and_cxx_build_tools();
    let bin = TempDir::new().unwrap();
    let cc = ["cc", "clang", "gcc"]
        .into_iter()
        .find_map(|name| which::which(name).ok())
        .unwrap();
    std::os::unix::fs::symlink(cc, bin.path().join("cc")).unwrap();
    // `as`/`ld`: GNU drivers look them up on PATH; `xcrun`: Apple SDK lookup.
    for tool in ["ar", "ninja", "as", "ld", "xcrun"] {
        if let Ok(path) = which::which(tool) {
            std::os::unix::fs::symlink(path, bin.path().join(tool)).unwrap();
        }
    }
    let dir = copy_example("build-script-header");
    prints(
        cabin_on(&dir, &["run"]).env("PATH", bin.path()),
        &["built with the dev profile"],
    );
}

#[test]
fn build_script_helper_lib_builds_and_runs() {
    require_c_and_cxx_build_tools();
    let dir = copy_example("build-script-helper-lib");
    prints(
        &mut cabin_on(&dir, &["run"]),
        &["crc32(\"cabin\") = ce4ce919"],
    );
}

/// The build script runs the `embed` Cabin built, by the path Cabin
/// gave it: a failing program of that name first on `PATH` changes
/// nothing.
#[test]
fn build_script_generator_builds_and_runs() {
    require_c_and_cxx_build_tools();
    let dir = copy_example("build-script-generator");
    let decoys = TempDir::new().unwrap();
    let decoy = decoys.child(if cfg!(windows) { "embed.bat" } else { "embed" });
    decoy
        .write_str(if cfg!(windows) {
            "@exit /b 1\r\n"
        } else {
            "#!/bin/sh\nexit 1\n"
        })
        .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(decoy.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::join_paths(
        std::iter::once(decoys.path().to_owned())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    prints(
        cabin_on(&dir, &["run"]).env("PATH", path),
        &["Hello from an embedded file"],
    );
}

/// With `vendored`, the example needs no system zlib.  Its other ways
/// to supply the library are covered in `cli/sdk_package.rs`.
#[test]
fn build_script_sdk_builds_and_runs_with_the_vendored_zlib() {
    require_c_and_cxx_build_tools();
    let dir = copy_example("build-script-sdk");
    prints(
        cabin_on(&dir, &["run"]).args(["--features", "vendored"]),
        &["packed by zlib 1.3.1, unpacked by zlib 1.3.1 (header 1.3.1)"],
    );
}

#[test]
fn workspace_basic_builds_workspace() {
    require_cxx_build_tools();
    let dir = copy_example("workspace-basic");
    cabin_on(&dir, &["build", "--workspace"]).assert().success();
}

#[test]
fn workspace_basic_runs_selected_package() {
    require_cxx_build_tools();
    let dir = copy_example("workspace-basic");
    prints(
        &mut cabin_on(&dir, &["run", "-p", "cli"]),
        &["doubled(21) = 42"],
    );
}

// The website demo (`demo.tape`) shows this tree.
#[test]
fn workspace_basic_tree_shows_the_path_dependency() {
    let dir = copy_example("workspace-basic");
    cabin()
        .args(["tree", "-p", "cli", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .success()
        .stdout(predicates::str::contains(
            "└── util v0.1.0 [normal] (workspace)",
        ));
}

// Real-upstream registry examples are external-network smoke tests:
// they consume the `cabin-ports/*` packages of the pinned catalog
// (`FOUNDATION_PORTS_DIR`), published as recipes into a local file
// registry (once per test process, downloading the pinned upstream
// archives).  They do not run in default PR CI; the required CI
// exercises the same consumption path hermetically via
// `cli/registry_ports.rs`.
#[test]
#[ignore = "requires external network"]
fn zlib_usage_builds_and_runs() {
    // The zlib package compiles `.c` sources, so this gate
    // includes the C compiler and the C++ one used to build
    // `src/main.cc`.
    require_c_and_cxx_build_tools();
    let dir = copy_example("zlib-usage");
    let stdout = builds_and_prints(&dir, &[]);
    assert_zlib_1_4_0(&dir, &stdout);
}

/// The example linked and resolved zlib 1.4.0, whose `zlibVersion()`
/// says `1.4`.
fn assert_zlib_1_4_0(dir: &TempDir, stdout: &str) {
    assert!(
        stdout.lines().any(|line| line == "zlib version: 1.4"),
        "{stdout}"
    );
    let lockfile = std::fs::read_to_string(dir.path().join("cabin.lock")).unwrap();
    assert!(
        lockfile.contains("name = \"cabin-ports/zlib\"\nversion = \"1.4.0\"\n"),
        "{lockfile}"
    );
}

#[test]
#[ignore = "requires external network"]
fn cjson_usage_builds_and_runs() {
    // The cJSON package compiles a `.c` source and the
    // consumer is also C, so this gate needs the C compiler.
    require_c_and_cxx_build_tools();
    let dir = copy_example("cjson-usage");
    builds_and_prints(&dir, &["cJSON parsed name: Cabin", "cJSON version: 1.7"]);
}

#[test]
#[ignore = "requires external network"]
fn xxhash_usage_builds_and_runs() {
    require_c_and_cxx_build_tools();
    let dir = copy_example("xxhash-usage");
    // `XXH64("Cabin", seed=0)` is a stable, well-defined digest, so
    // pinning it proves the linked library computed the
    // canonical xxHash result rather than linking an arbitrary symbol.
    builds_and_prints(
        &dir,
        &["xxHash version: 803", "XXH64(\"Cabin\") = 002d85a6f376e171"],
    );
}

#[test]
#[ignore = "requires external network"]
fn tinyxml2_usage_builds_and_runs() {
    require_cxx_build_tools();
    let dir = copy_example("tinyxml2-usage");
    builds_and_prints(
        &dir,
        &["tinyxml2 parsed to: Cabin", "tinyxml2 version: 11.0.0"],
    );
}

#[test]
#[ignore = "requires external network"]
fn sqlite3_usage_builds_and_runs() {
    require_c_and_cxx_build_tools();
    let dir = copy_example("sqlite3-usage");
    // The default build is threadsafe; the in-memory query proves the
    // amalgamation linked (incl. the propagated -lpthread/-ldl/-lm on
    // Unix) and runs.
    builds_and_prints(
        &dir,
        &[
            "sqlite version: 3.53",
            "sqlite threadsafe: 1",
            "sqlite query result: 42",
        ],
    );
}

/// End-to-end proof that the `single-threaded` feature flows all the
/// way to the compiled object: enabling it on the registry dependency
/// must compile SQLite with `SQLITE_THREADSAFE=0`, which
/// `sqlite3_threadsafe()` reports as `0` at run time.
#[test]
#[ignore = "requires external network"]
fn sqlite3_single_threaded_feature_disables_threadsafety() {
    require_c_and_cxx_build_tools();
    let dir = copy_example("sqlite3-usage");
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "sqlite3-usage"
version = "0.1.0"
c-standard = "c11"

[dependencies]
"cabin-ports/sqlite3" = { version = "=3.53.2", features = ["single-threaded"] }

[target.sqlite3-usage]
type = "executable"
sources = ["src/main.c"]
deps = ["cabin-ports/sqlite3"]
"#,
        )
        .unwrap();
    builds_and_prints(&dir, &["sqlite threadsafe: 0"]);
}

/// libpng depends on zlib, so this example exercises a transitive
/// registry edge end to end: the libpng archive needs zlib's on the
/// final link line.  libpng's edge onto zlib is private, so the example
/// declares zlib itself for its own `zlibVersion()` call; both edges
/// resolve to one zlib version.  The hermetic counterpart is
/// `transitive_scoped_dep_builds_and_links_both_archives` in
/// `cli/registry_ports.rs`.
#[test]
#[ignore = "requires external network"]
fn libpng_usage_builds_and_runs() {
    // libpng and zlib are both C; the consumer is C too.
    require_c_and_cxx_build_tools();
    let dir = copy_example("libpng-usage");
    let stdout = builds_and_prints(&dir, &["libpng version: 1.6.59"]);
    assert_zlib_1_4_0(&dir, &stdout);
}

#[test]
#[ignore = "requires external network"]
fn fmt_usage_builds_and_runs() {
    require_cxx_build_tools();
    let dir = copy_example("fmt-usage");
    // `FMT_VERSION` is a compile-time constant of the pinned release,
    // and the formatted greeting proves `fmt::format` linked from the
    // compiled library rather than an arbitrary symbol.
    builds_and_prints(&dir, &["fmt version: 120200", "Hello, Cabin!"]);
}

#[test]
#[ignore = "requires external network"]
fn spdlog_usage_builds_and_runs() {
    require_cxx_build_tools();
    let dir = copy_example("spdlog-usage");
    // The `[info]` log line proves the header-only sink machinery
    // works (its timestamp prefix stays unasserted); the version line
    // is a compile-time constant of the pinned release.
    builds_and_prints(
        &dir,
        &["[info] Hello from spdlog!", "spdlog version: 1.17.0"],
    );
}

#[test]
#[ignore = "requires external network"]
fn googletest_usage_runs_tests() {
    require_cxx_build_tools();
    let dir = copy_example("googletest-usage");
    // `cabin test` fetches the package, builds the test target
    // against it, and runs the produced binary; the package ships no
    // gtest_main, so the passing run also proves the example's own
    // `main` linked against the published archive.
    prints(
        &mut cabin_with_ports(&dir, &["test"]),
        &[
            "test googletest-usage:calc_gtest ... ok",
            "test result: ok. 1 passed; 0 failed;",
        ],
    );
}

#[test]
#[ignore = "requires external network"]
fn catch2_usage_runs_tests() {
    require_cxx_build_tools();
    let dir = copy_example("catch2-usage");
    // `cabin test` fetches the package, builds the test target, and
    // runs it; the passing run proves the amalgamated TU's default
    // main() drove the TEST_CASEs (the test source defines no main).
    prints(
        &mut cabin_with_ports(&dir, &["test"]),
        &[
            "test catch2-usage:calc_catch2 ... ok",
            "test result: ok. 1 passed; 0 failed;",
        ],
    );
}

#[test]
#[ignore = "requires external network"]
fn nlohmann_json_usage_builds_and_runs() {
    require_cxx_build_tools();
    let dir = copy_example("nlohmann-json-usage");
    builds_and_prints(
        &dir,
        &[
            "json parsed name: Cabin",
            "json parsed answer: 42",
            "nlohmann_json version: 3.12.0",
        ],
    );
}

#[test]
#[ignore = "requires external network"]
fn cli11_usage_builds_and_runs() {
    require_cxx_build_tools();
    let dir = copy_example("cli11-usage");
    // `cabin run` passes no arguments, so the printed count is the
    // declared default - proving CLI11's parser ran and left it be.
    builds_and_prints(&dir, &["CLI11 parsed count: 3", "CLI11 version: 2.6.2"]);
}

#[test]
#[ignore = "requires external network"]
fn miniz_usage_builds_and_runs() {
    require_c_and_cxx_build_tools();
    let dir = copy_example("miniz-usage");
    // The compress/uncompress roundtrip proves real DEFLATE code
    // linked from the zip-sourced amalgamation, not just a symbol.
    // (`mz_version()` reports miniz's internal zlib-style version,
    // which intentionally differs from the 3.1.2 release number.)
    builds_and_prints(
        &dir,
        &[
            "miniz roundtrip: Cabin compresses with miniz",
            "miniz version: 11.3.2",
        ],
    );
}

#[test]
#[ignore = "requires external network"]
fn stb_usage_builds_and_runs() {
    require_c_and_cxx_build_tools();
    let dir = copy_example("stb-usage");
    // The formatted string proves the STB_SPRINTF_IMPLEMENTATION
    // pattern compiled the function bodies into the consumer TU.
    builds_and_prints(&dir, &["stb_sprintf formatted: Cabin scores 42"]);
}

#[test]
#[ignore = "requires external network"]
fn uthash_usage_builds_and_runs() {
    require_c_and_cxx_build_tools();
    let dir = copy_example("uthash-usage");
    // The passing run proves the real uthash tarball - whose root
    // carries an `include -> src` symlink entry - staged cleanly
    // under the skip-symlinks port extraction policy before
    // publishing, and the published package builds.
    builds_and_prints(
        &dir,
        &["uthash lookup: cabin = 42", "uthash version: 2.4.0"],
    );
}

#[test]
#[ignore = "requires external network"]
fn inih_usage_builds_and_runs() {
    require_c_and_cxx_build_tools();
    let dir = copy_example("inih-usage");
    // The two parsed values prove ini.c's handler dispatch linked
    // and ran from the published archive.
    builds_and_prints(&dir, &["inih parsed name: Cabin", "inih parsed port: 8080"]);
}

#[test]
#[ignore = "requires external network"]
fn picohttpparser_usage_builds_and_runs() {
    require_c_and_cxx_build_tools();
    let dir = copy_example("picohttpparser-usage");
    // The parsed method/path/header-count triple proves
    // phr_parse_request linked from the published archive and ran.
    builds_and_prints(
        &dir,
        &[
            "picohttpparser method: GET",
            "picohttpparser path: /hello",
            "picohttpparser headers: 1",
        ],
    );
}

/// End-to-end proof that the `custom-main` feature flows to the
/// package's translation unit: with CATCH_AMALGAMATED_CUSTOM_MAIN the
/// amalgamation compiles out its default main(), so the consumer's
/// own entry point links without a duplicate-symbol error and drives
/// the TEST_CASEs through Catch::Session.
#[test]
#[ignore = "requires external network"]
fn catch2_custom_main_feature_links_consumer_main() {
    require_cxx_build_tools();
    let dir = copy_example("catch2-usage");
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "catch2-usage"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
"cabin-ports/catch2" = { version = "=3.15.1", features = ["custom-main"] }

[target.calc]
type = "library"
sources = ["src/calc.cc"]
include-dirs = ["include"]

[target.calc_catch2]
type = "test"
sources = ["tests/calc_catch2.cc"]
deps = ["calc", "cabin-ports/catch2"]
"#,
        )
        .unwrap();
    dir.child("tests/calc_catch2.cc")
        .write_str(
            r#"#include <catch_amalgamated.hpp>

#include "calc.h"

TEST_CASE("triple scales integers") { REQUIRE(triple(2) == 6); }

int main(int argc, char* argv[]) {
    return Catch::Session().run(argc, argv);
}
"#,
        )
        .unwrap();
    prints(
        &mut cabin_with_ports(&dir, &["test"]),
        &["test result: ok. 1 passed; 0 failed;"],
    );
}

#[test]
#[ignore = "requires external network"]
fn cli_with_spdlog_builds_and_runs() {
    require_cxx_build_tools();
    let dir = copy_example("cli-with-spdlog");
    // `cabin run` passes no flags, so the printed lines are the CLI11
    // defaults; the `[info]` line proves spdlog's sink ran, and the
    // external-fmt version line proves SPDLOG_FMT_EXTERNAL compiled
    // spdlog against the external fmt package instead of its
    // bundled copy.
    builds_and_prints(
        &dir,
        &[
            "[info] preparing 2 greeting(s) for Cabin",
            "1/2: Hello, Cabin!",
            "2/2: Hello, Cabin!",
            "spdlog version: 1.17.0",
            "fmt version (external): 120200",
        ],
    );
}

#[test]
#[ignore = "requires external network"]
fn unit_test_gtest_runs_tests() {
    require_cxx_build_tools();
    let dir = copy_example("unit-test-gtest");
    // `cabin test` fetches the package, builds the `stats` library
    // and the gtest target against it, and runs the produced binary; the
    // TEST_F/TEST cases (fixture, value, and exception assertions)
    // all pass inside the single target run.
    prints(
        &mut cabin_with_ports(&dir, &["test"]),
        &[
            "test unit-test-gtest:stats_gtest ... ok",
            "test result: ok. 1 passed; 0 failed;",
        ],
    );
}

#[test]
#[ignore = "requires external network"]
fn json_cli_builds_and_runs() {
    require_cxx_build_tools();
    let dir = copy_example("json-cli");
    // The summary line proves the full round trip: parse, typed
    // reads, and re-serialization (nlohmann::json keeps object keys
    // sorted, so the dump is deterministic).
    builds_and_prints(
        &dir,
        &[
            "package: json-cli v0.1.0",
            "dependency count: 3",
            r#"summary: {"deps":["fmt","spdlog","sqlite3"],"name":"json-cli"}"#,
        ],
    );
}

#[test]
#[ignore = "requires external network"]
fn sqlite_todo_builds_and_runs() {
    require_c_and_cxx_build_tools();
    let dir = copy_example("sqlite-todo");
    // The listing proves the whole in-memory session ran: DDL and
    // DML through sqlite3_exec (including the UPDATE that checks off
    // todo #1), then a prepare/step/finalize SELECT loop.
    builds_and_prints(
        &dir,
        &[
            "[x] #1 write the manifest",
            "[ ] #2 add a lockfile",
            "[ ] #3 ship v0.1.0",
            "open todos: 2",
        ],
    );
}

#[test]
#[ignore = "requires external network"]
fn png_info_builds_and_runs() {
    require_c_and_cxx_build_tools();
    let dir = copy_example("png-info");
    // The matching roundtrip proves real DEFLATE data flowed through
    // the transitive libpng -> zlib registry edge in both directions;
    // the encoded byte count varies with zlib, so it stays
    // unasserted.
    builds_and_prints(
        &dir,
        &[
            "png-info: 2x2, 4 channel(s)",
            "roundtrip pixels match: yes",
            "libpng version: 1.6.59",
        ],
    );
}

#[test]
#[ignore = "requires external network"]
fn workspace_app_and_lib_builds_and_runs() {
    require_cxx_build_tools();
    let dir = copy_example("workspace-app-and-lib");
    cabin_with_ports(&dir, &["build", "--workspace"])
        .assert()
        .success();
    // `default-members = ["packages/app"]` selects the app without
    // `-p`. The fmt-formatted greeting proves the fmt archive reached
    // `app`'s link transitively through the internal `greeter` path
    // dependency.
    prints(
        &mut cabin_with_ports(&dir, &["run"]),
        &["Hello, Cabin! (formatted by fmt 120200)"],
    );
}

#[test]
fn feature_gated_targets_builds_and_runs() {
    require_cxx_build_tools();
    let dir = copy_example("feature-gated-targets");
    // `--workspace` builds netlib too; the `tls` feature enabled on
    // app's dependency edge makes the gated `netlib:tls` target
    // buildable, and app's explicit `deps` entries link it.
    cabin_on(&dir, &["build", "--workspace"]).assert().success();
    prints(&mut cabin_on(&dir, &["run"]), &["TLS GET example.org"]);
    // With only netlib's default (empty) feature set, the gated
    // target is skipped rather than built.
    cabin()
        .args(["build", "-p", "netlib", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build2"))
        .assert()
        .success();
    // Archive naming is dialect-specific (`libtls.a` vs `tls.lib`);
    // assert on both spellings so the check holds on MSVC too.
    for name in ["libtls.a", "tls.lib"] {
        let gated_lib = dir.path().join("build2/dev/packages/netlib").join(name);
        assert!(
            !gated_lib.exists(),
            "gated target must not build without its required feature: {}",
            gated_lib.display()
        );
    }
}

#[test]
fn library_with_tests_runs_tests() {
    require_cxx_build_tools();
    let dir = copy_example("library-with-tests");
    // `cabin test` builds every `type = "test"` target and runs each,
    // so this single command exercises the whole example.
    prints(
        &mut cabin_on(&dir, &["test"]),
        &[
            "test library-with-tests:calc_test ... ok",
            "test library-with-tests:parity_test ... ok",
            "test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in",
        ],
    );
}
