//! Builds whose paths stress Ninja's manifest and depfile syntax,
//! checked against real tools: the generated `build.ninja` must parse, a
//! header edit must rebuild exactly its dependents, and an unchanged
//! rebuild must do no work.

use super::*;

fn ninja(build_root: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("ninja")
        .arg("-C")
        .arg(build_root)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

/// A C and C++ library whose sources share a header through another
/// header, one source that includes nothing, and an executable.
fn write_project(dir: &Path) {
    write(
        dir,
        "cabin.toml",
        r#"[package]
name = "fx"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.fx]
type = "library"
sources = ["src/a.cc", "src/b.c", "src/plain.cc"]
include-dirs = ["include"]

[target.app]
type = "executable"
sources = ["app/main.cc"]
deps = ["fx"]
"#,
    );
    write(dir, "include/fx/inner.h", "#define FX_INNER 1\n");
    write(
        dir,
        "include/fx/a.hpp",
        r#"#include "fx/inner.h"
int fx_a();
extern "C" int fx_b(void);
"#,
    );
    write(
        dir,
        "src/a.cc",
        "#include \"fx/a.hpp\"\nint fx_a() { return FX_INNER; }\n",
    );
    write(
        dir,
        "src/b.c",
        "#include \"fx/inner.h\"\nint fx_b(void) { return FX_INNER; }\n",
    );
    write(dir, "src/plain.cc", "int fx_plain() { return 0; }\n");
    write(
        dir,
        "app/main.cc",
        "#include \"fx/a.hpp\"\nint main() { return fx_a() == fx_b() ? 0 : 1; }\n",
    );
}

/// The registry credentials are Cabin's own, so Ninja, and with it every
/// tool of the build, starts without them.
#[cfg(unix)]
#[test]
fn ninja_starts_without_the_registry_credentials() {
    let dir = TempDir::new().unwrap();
    write_project(dir.path());
    let ninja = dir.path().join("ninja");
    write_executable(
        &ninja,
        r#"#!/bin/sh
echo "${CABIN_REGISTRY_TOKEN-none} ${ACTIONS_ID_TOKEN_REQUEST_TOKEN-none}" >"$0.saw"
"#,
    );
    cabin()
        .arg("build")
        .current_dir(dir.path())
        .env("NINJA", &ninja)
        .env("CABIN_REGISTRY_TOKEN", "cabin_secretToken1234")
        .env("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "runner-oidc-secret")
        .assert()
        .success();
    let saw = fs::read_to_string(dir.path().join("ninja.saw")).unwrap();
    assert_eq!(saw, "none none\n");
}

/// Cabin runs the compiler to identify it, and that run starts without
/// the registry credentials too.  The fake Ninja runs nothing, so every
/// run the compiler records is one of Cabin's own.
#[cfg(unix)]
#[test]
fn compiler_probes_start_without_the_registry_credentials() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_project(dir.path());
    let ninja = dir.path().join("ninja");
    write_executable(&ninja, "#!/bin/sh\n");
    let real = ["c++", "clang++", "g++"]
        .into_iter()
        .find_map(|name| which::which(name).ok())
        .expect("a C++ compiler");
    let compiler = dir.path().join("c++");
    write_executable(
        &compiler,
        r#"#!/bin/sh
echo "${CABIN_REGISTRY_TOKEN-none} ${ACTIONS_ID_TOKEN_REQUEST_TOKEN-none}" >>"$0.saw"
exec "$REAL_CXX" "$@"
"#,
    );
    cabin()
        .arg("build")
        .current_dir(dir.path())
        .env("NINJA", &ninja)
        .env("CXX", &compiler)
        .env("REAL_CXX", &real)
        .env("CABIN_REGISTRY_TOKEN", "cabin_secretToken1234")
        .env("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "runner-oidc-secret")
        .assert()
        .success();
    let saw = fs::read_to_string(dir.path().join("c++.saw")).unwrap();
    assert!(!saw.is_empty());
    assert!(saw.lines().all(|line| line == "none none"), "{saw}");
}

#[test]
fn a_cache_hit_without_a_depfile_discards_stale_prerequisites() {
    let dir = TempDir::new().unwrap();
    let hit = |verb: &str| {
        write(dir.path(), "stale.d", "out: old.h\n");
        cabin()
            .current_dir(dir.path())
            .args([verb, "stale.d", "--"])
            .arg(assert_cmd::cargo::cargo_bin("cabin"))
            .arg("--version")
            .assert()
            .success()
    };
    hit("gcc-depfile");
    assert_eq!(
        std::fs::read(dir.path().join("stale.d")).unwrap(),
        b"cabin: cabin-untracked-dependency\n"
    );
    hit("depfile")
        .stdout(predicate::str::contains(
            "cabin-depfile: cabin-untracked-dependency",
        ))
        .stdout(predicate::str::contains("old.h").not());
}

#[test]
fn header_edit_rebuilds_even_when_the_split_name_exists() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    write_project(dir);
    // Only the compiler sees the semicolon. Ninja would track the
    // existing file named "value" and discard the trailing delimiter.
    write(dir, "include/fx/inner.h", "#include \"value;\"\n");
    write(dir, "include/fx/value", "");
    write(dir, "include/fx/value;", "#define FX_INNER 1\n");
    cabin().arg("build").current_dir(dir).assert().success();

    write(dir, "include/fx/value;", "#define FX_INNER 2\n");
    let root = dir.canonicalize().unwrap().join("build").join("dev");
    let plan = ninja(&root, &["-n"]);
    for object in ["a.cc.o", "b.c.o", "main.cc.o"] {
        assert!(plan.contains(object), "{object} is not rebuilt: {plan}");
    }
    assert!(!plan.contains("plain.cc.o"), "{plan}");
}

#[cfg(unix)]
#[test]
fn header_edit_rebuilds_when_ninja_would_strip_a_colon() {
    require_c_and_cxx_build_tools();
    check_header_edit("native", "value:", "include/fx/value:", |dir| {
        write(dir, "include/fx/value", "#define FX_INNER 9\n");
    });
}

#[cfg(unix)]
#[test]
fn header_edit_rebuilds_when_parent_traversal_crosses_a_symlink() {
    require_c_and_cxx_build_tools();
    // The compiler walks up from real/sub/in. Ninja would cancel
    // link/in/../.. and track the existing header next to the link.
    for name in ["native", "translated;"] {
        check_header_edit(
            name,
            "link/in/../../choice.h",
            "include/real/choice.h",
            |dir| {
                write(dir, "include/fx/choice.h", "#define FX_INNER 9\n");
                std::fs::create_dir_all(dir.join("include/real/sub/in")).unwrap();
                std::os::unix::fs::symlink("../real/sub", dir.join("include/fx/link")).unwrap();
            },
        );
    }
}

#[cfg(unix)]
fn check_header_edit(name: &str, header: &str, actual: &str, setup: impl Fn(&Path)) {
    let tmp = TempDir::new().unwrap();
    let project = |leg: &str| {
        let path = tmp.path().join(leg).join(name);
        let dir = path.as_path();
        write_project(dir);
        write(
            dir,
            "include/fx/inner.h",
            &format!("#include \"{header}\"\n"),
        );
        setup(dir);
        write(
            dir,
            "app/main.cc",
            r#"#include "fx/a.hpp"
#include <stdio.h>
int main() { printf("read=%d,%d\n", fx_a(), fx_b()); }
"#,
        );
        path
    };
    let run = |dir: &Path| {
        let mut cmd = cabin();
        cmd.current_dir(dir)
            .env("CABIN_CACHE_HOME", dir.join("cache"))
            .env("CABIN_CONFIG_HOME", dir.join("config"))
            .args(["-v", "run"]);
        cmd
    };
    let check = |dir: &Path, value: i32| {
        write(dir, actual, &format!("#define FX_INNER {value}\n"));
        let result = run(dir)
            .assert()
            .success()
            .stdout(predicate::str::contains(format!("read={value},{value}")));
        super::build_scripts::printed(&result).1
    };
    let incremental = project("incremental");
    check(&incremental, 1);
    let compiled = |log: &str, name: &str| {
        log.lines()
            .any(|line| line.contains(" -c ") && line.contains(name))
    };
    let check_edit = |value| {
        let log = check(&incremental, value);
        for object in ["a.cc.o", "b.c.o", "main.cc.o"] {
            assert!(compiled(&log, object), "{log}");
        }
        assert!(!compiled(&log, "plain.cc.o"), "{log}");
    };
    check_edit(2);
    check(&project("fresh"), 2);

    std::fs::remove_file(incremental.join(actual)).unwrap();
    let missing = project("missing");
    for dir in [&incremental, &missing] {
        let (stdout, failure) = super::build_scripts::printed(&run(dir).assert().failure());
        assert!(failure.contains(header), "{failure}");
        assert!(
            !stdout.lines().any(|line| line.starts_with("read=")),
            "{stdout}"
        );
    }
    check_edit(3);
    check(&project("restored"), 3);

    // Only `plain.cc` is checked. Without translation, a header name that
    // ends in a colon makes its readers rebuild on every run. Whether
    // Cabin translates the depfile also depends on the characters in the
    // temporary directory's name, so this project can go either way.
    let repeat = run(&incremental)
        .assert()
        .success()
        .stdout(predicate::str::contains("read=3,3"));
    let (_, log) = super::build_scripts::printed(&repeat);
    assert!(!compiled(&log, "plain.cc.o"), "{log}");
}

#[test]
fn special_character_paths_rebuild_only_what_changed() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    // `;` and the others Ninja's depfile parser splits on, `|` that ends a
    // manifest path, and what both escape.  Windows file names cannot
    // hold `|`, `"`, `:`, `*`, `?`, `<`, or `>`.  There, characters outside
    // the active code page reach Ninja through `/showIncludes` as UTF-8,
    // and `Program Files` above the build directory does not get the
    // headers dropped as system headers.
    let names: &[&str] = if cfg!(windows) {
        &[
            "semi;colon",
            "single'quote",
            "sp ace$dollar#hash&amp^caret`tick",
            "Program Files ✓é日本語",
        ]
    } else {
        &[
            "semi;colon",
            "single'quote",
            "pi|pe",
            "sp ace$dollar:colon#hash\"dq&amp?q*star<lt>gt^caret`tick✓",
        ]
    };
    // Canonical: Cabin spells the build directory from the working
    // directory and the headers from the canonical workspace, and below a
    // temporary directory named with an 8.3 short name the two share too
    // little for Ninja to make `Program Files` relative away.
    let base = cabin_fs::canonicalize(tmp.path()).unwrap();
    for name in names {
        let dir = base.join(name);
        write_project(&dir);
        cabin().arg("build").current_dir(&dir).assert().success();
        let root = dir.canonicalize().unwrap().join("build").join("dev");
        assert!(
            ninja(&root, &["-n"]).contains("no work to do"),
            "[{name}] an unchanged rebuild has work"
        );
        // MSVC dependencies come from `/showIncludes`, which Ninja records
        // relative to the build root.
        if !cfg!(windows) {
            let object = root.join("packages/fx/obj/fx/src/a.cc.o");
            let header = dir.canonicalize().unwrap().join("include/fx/inner.h");
            let deps = ninja(&root, &["-t", "deps", object.to_str().unwrap()]);
            assert!(deps.contains(header.to_str().unwrap()), "[{name}] {deps}");
        }

        write(&dir, "include/fx/inner.h", "#define FX_INNER 2\n");
        let plan = ninja(&root, &["-n"]);
        for object in ["a.cc.o", "b.c.o", "main.cc.o"] {
            assert!(
                plan.contains(object),
                "[{name}] {object} is not rebuilt: {plan}"
            );
        }
        assert!(!plan.contains("plain.cc.o"), "[{name}] {plan}");
        cabin().arg("build").current_dir(&dir).assert().success();
        assert!(ninja(&root, &["-n"]).contains("no work to do"), "[{name}]");
    }

    // GCC escapes a tab in a depfile and Clang writes it as is.  Ninja's
    // log separates its fields with tabs, so the outputs live elsewhere.
    if !cfg!(windows) {
        let dir = tmp.path().join("ta\tb");
        write_project(&dir);
        let build = tmp.path().join("tab-build");
        let build_tab = || {
            cabin()
                .arg("build")
                .arg("--build-dir")
                .arg(&build)
                .current_dir(&dir)
                .assert()
                .success();
        };
        build_tab();
        let root = build.canonicalize().unwrap().join("dev");
        assert!(ninja(&root, &["-n"]).contains("no work to do"));
        write(&dir, "include/fx/inner.h", "#define FX_INNER 2\n");
        assert!(ninja(&root, &["-n"]).contains("a.cc.o"));
        build_tab();
        assert!(ninja(&root, &["-n"]).contains("no work to do"));
    }

    // A syntax check runs `cabin stamp`, then `cabin depfile`, then the
    // compiler, and keeps the same dependencies.
    let dir = tmp.path().join(names[0]);
    cabin().arg("check").current_dir(&dir).assert().success();
    cabin()
        .args(["-v", "check"])
        .current_dir(&dir)
        .assert()
        .success()
        .stderr(predicate::str::contains("ninja: no work to do."));

    // A failing compile through `cabin depfile` fails the build and
    // recovers once fixed.
    write(&dir, "src/plain.cc", "int fx_plain() { return }\n");
    cabin().arg("build").current_dir(&dir).assert().failure();
    write(&dir, "src/plain.cc", "int fx_plain() { return 0; }\n");
    cabin().arg("build").current_dir(&dir).assert().success();
    cabin()
        .args(["-v", "build"])
        .current_dir(&dir)
        .assert()
        .success()
        .stderr(predicate::str::contains("ninja: no work to do."));
}

/// `clang-cl` writes its own depfile, so its objects depend on headers
/// whose paths name `Program Files`, as the Windows SDK's do, which Ninja
/// drops from `/showIncludes` output.  Only on x64: a native ARM64
/// `clang-cl` builds for ARM64, which an x64 MSVC environment cannot link.
#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn clang_cl_tracks_headers_ninja_takes_for_system_headers() {
    if !command_exists("clang-cl") {
        eprintln!("skipping: clang-cl is not on PATH");
        return;
    }
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let base = cabin_fs::canonicalize(tmp.path()).unwrap();
    // A build directory outside the workspace leaves `Program Files` in
    // the header paths Ninja makes relative to it.
    let dir = base.join("Program Files");
    let build = base.join("out");
    write_project(&dir);
    let set_header = |value| {
        write(
            &dir,
            "include/fx/inner.h",
            &format!(
                r#"#ifndef MSG
#error Missing CPPFLAGS macro
#endif
#define FX_INNER {value}
"#
            ),
        );
    };
    set_header(1);
    let cabin_clang_cl = |args: &[&str]| {
        cabin()
            .args(args)
            .arg("--build-dir")
            .arg(&build)
            .env("CC", "clang-cl")
            .env("CXX", "clang-cl")
            // A delimiter in a macro value cannot split a depfile path.
            .env("CPPFLAGS", "/DMSG=a;b")
            .current_dir(&dir)
            .assert()
            .success()
    };
    cabin_clang_cl(&["build"]);
    let root = build.join("dev");
    let plan = ninja(&root, &["-n"]);
    assert!(plan.contains("no work to do"), "{plan}");

    set_header(2);
    let plan = ninja(&root, &["-n"]);
    for object in ["a.cc.o", "b.c.o", "main.cc.o"] {
        assert!(plan.contains(object), "{object} is not rebuilt: {plan}");
    }
    assert!(!plan.contains("plain.cc.o"), "{plan}");
    cabin_clang_cl(&["build"]);
    assert!(ninja(&root, &["-n"]).contains("no work to do"));

    cabin_clang_cl(&["check"]);
    cabin_clang_cl(&["-v", "check"]).stderr(predicate::str::contains("ninja: no work to do."));
    set_header(3);
    cabin_clang_cl(&["-v", "check"])
        .stderr(predicate::str::contains("a.cc.o"))
        .stderr(predicate::str::contains("b.c.o"))
        .stderr(predicate::str::contains("plain.cc.o").not());
}

#[cfg(unix)]
fn cabin_for_ninja() -> String {
    let cabin = assert_cmd::cargo::cargo_bin("cabin");
    cabin
        .to_str()
        .unwrap()
        .replace('\'', "'\\''")
        .replace('$', "$$")
}

#[cfg(unix)]
#[test]
fn an_unterminated_message_cannot_hide_a_missing_depfile_from_ninja() {
    let tmp = TempDir::new().unwrap();
    write(
        tmp.path(),
        "build.ninja",
        &format!(
            r"rule hit
  command = '{}' depfile $out.d -- sh -c 'printf hit >&2' && touch $out
  deps = msvc
  msvc_deps_prefix = cabin-depfile:
build obj: hit
",
            cabin_for_ninja()
        ),
    );
    for _ in 0..2 {
        let log = ninja(tmp.path(), &[]);
        assert!(log.lines().any(|line| line == "hit"), "{log}");
    }
    let deps = ninja(tmp.path(), &["-t", "deps", "obj"]);
    assert!(deps.contains("    cabin-untracked-dependency"), "{deps}");
}

/// Where Ninja's own depfile parser reads a depfile right - names made
/// of the bytes every Ninja since 1.10 takes as plain text, with the
/// escapes compilers write - Ninja records the same dependencies through
/// `cabin depfile` and `deps = msvc` as through `deps = gcc`.
#[cfg(unix)]
#[test]
fn cabin_depfile_reads_what_ninja_reads() {
    use std::collections::{BTreeMap, BTreeSet};
    use std::fmt::Write as _;

    const PLAIN: &[&str] = &[
        "a", "Z", "0", "+", ",", "_", ".", "~", "(", ")", "{", "}", "%", "=", "@", "[", "]", "!",
        "-", "é", "✓",
    ];
    const ESCAPED: &[&str] = &["\\ ", "\\\\\\ ", "\\#", "\\\\#", "$$", "\\x"];
    const SEPARATORS: &[&str] = &[" ", "  ", " \\\n ", " \\\r\n  "];

    // Seeded xorshift, so a failure reproduces.
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = move |bound: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        usize::try_from(state % u64::try_from(bound).unwrap()).unwrap()
    };

    let tmp = TempDir::new().unwrap();
    let mut manifest = format!(
        r"rule gcc
  command = cp $out.data $out.d && touch $out
  depfile = $out.d
  deps = gcc
rule cabin
  command = '{}' depfile $out.d -- cp $out.data $out.d && touch $out
  deps = msvc
  msvc_deps_prefix = cabin-depfile:
",
        cabin_for_ninja(),
    );
    for edge in 0..100 {
        let mut prerequisites = String::new();
        for _ in 0..=next(8) {
            prerequisites += SEPARATORS[next(SEPARATORS.len())];
            // A leading letter keeps a name from being `.` or `..`.
            prerequisites.push('w');
            for _ in 0..next(6) {
                prerequisites += if next(3) == 0 {
                    ESCAPED[next(ESCAPED.len())]
                } else {
                    PLAIN[next(PLAIN.len())]
                };
            }
        }
        for out in [format!("gcc{edge}"), format!("cabin{edge}")] {
            write(
                tmp.path(),
                &format!("{out}.data"),
                &format!("{out}:{prerequisites}\n"),
            );
        }
        writeln!(manifest, "build gcc{edge}: gcc\nbuild cabin{edge}: cabin").unwrap();
    }
    write(tmp.path(), "build.ninja", &manifest);
    ninja(tmp.path(), &[]);

    let deps = ninja(tmp.path(), &["-t", "deps"]);
    let mut recorded: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let mut target = "";
    for line in deps.lines() {
        if let Some(dep) = line.strip_prefix("    ") {
            recorded.entry(target).or_default().insert(dep);
        } else if let Some((name, _)) = line.split_once(": #deps") {
            target = name;
        }
    }
    for edge in 0..100 {
        let gcc = &recorded[format!("gcc{edge}").as_str()];
        assert!(!gcc.is_empty(), "{deps}");
        assert_eq!(gcc, &recorded[format!("cabin{edge}").as_str()], "{edge}");
    }
}

/// Ninja's `deps = msvc` drops every dependency under a `program files`
/// path, so a project there reruns the compiles `cabin depfile` reports
/// instead of going stale.
#[cfg(unix)]
#[test]
fn compiles_whose_dependencies_ninja_drops_rerun() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("Program Files/semi;colon");
    write_project(&dir);
    cabin().arg("build").current_dir(&dir).assert().success();
    let root = dir.canonicalize().unwrap().join("build").join("dev");
    let plan = ninja(&root, &["-n"]);
    assert!(plan.contains("a.cc.o"), "{plan}");
}

/// Archive and link commands past the host's command-line limit pass
/// their arguments through response files.  Other hosts cap only the
/// total argument size and keep them inline.
#[cfg(any(target_os = "linux", windows))]
#[test]
fn long_archive_and_link_commands_use_response_files() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("long paths");
    // On Linux, 150 objects of ~900 bytes each pass the 128 KiB a single
    // `/bin/sh -c` argument may hold.  Windows keeps each path under
    // `MAX_PATH`, so 900 objects of ~200 bytes pass both `CreateProcess`'s
    // 32,767 characters and the 128 KiB line MSVC tools read from a
    // response file.  The quote in each path, like the space in the
    // directory's name, is what a response file has to escape for the
    // archiver and the linker.
    let segment = format!("s p'{}", "s".repeat(if cfg!(windows) { 96 } else { 196 }));
    let nested = [segment.as_str(); if cfg!(windows) { 1 } else { 4 }].join("/");
    let count = if cfg!(windows) { 900 } else { 150 };
    let sources = |prefix: &str| {
        (0..count)
            .map(|i| format!("\"{prefix}/{nested}/u{i}.c\""))
            .collect::<Vec<_>>()
            .join(", ")
    };
    write(
        &dir,
        "cabin.toml",
        &format!(
            r#"[package]
name = "big"
version = "0.1.0"
c-standard = "c11"

[target.big]
type = "library"
sources = [{}]

[target.app]
type = "executable"
sources = ["app/main.c", {}]
deps = ["big"]
"#,
            sources("lib"),
            sources("app"),
        ),
    );
    for i in 0..count {
        write(
            &dir,
            &format!("lib/{nested}/u{i}.c"),
            &format!("int lib_{i}(void) {{ return {i}; }}\n"),
        );
        write(
            &dir,
            &format!("app/{nested}/u{i}.c"),
            &format!("int app_{i}(void) {{ return {i}; }}\n"),
        );
    }
    let last = count - 1;
    write(
        &dir,
        "app/main.c",
        &format!(
            r#"#include <stdio.h>
int lib_{last}(void);
int app_{last}(void);
int main(void) {{ printf("value=%d\n", lib_{last}() + app_{last}()); return 0; }}
"#
        ),
    );
    cabin()
        .arg("run")
        .current_dir(&dir)
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("value={}", 2 * last)));
    let manifest = fs::read_to_string(dir.join("build/dev/build.ninja")).unwrap();
    assert_eq!(manifest.matches("\n  rspfile = ").count(), 2, "{manifest}");
    if cfg!(windows) {
        assert_eq!(manifest.matches("\n  rsp_head = ").count(), 2, "{manifest}");
    }
    cabin()
        .args(["-v", "build"])
        .current_dir(&dir)
        .assert()
        .success()
        .stderr(predicate::str::contains("ninja: no work to do."));
}

/// The fake Ninja does not say how it reads its files, like one older
/// than 1.11, so Cabin must not run it on a path outside ASCII.
#[cfg(windows)]
#[test]
fn a_ninja_that_may_misread_a_non_ascii_build_file_is_not_run() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let record = tmp.path().join("ninja.log");
    let build = |name: &str| {
        let dir = tmp.path().join(name);
        write_project(&dir);
        cabin()
            .arg("build")
            .current_dir(&dir)
            .env("NINJA", workspace_test_bin("cabin-ninja-fake-ninja"))
            .env("CABIN_FAKE_NINJA_RECORD", &record)
            .assert()
    };
    build("ascii").success();
    let invocations = std::fs::read_to_string(&record).unwrap();
    assert!(!invocations.contains("wincodepage"), "{invocations}");

    std::fs::remove_file(&record).unwrap();
    build("日本語")
        .failure()
        .stderr(predicate::str::contains("does not read as UTF-8"));
    // Asked, and then not run.
    assert_eq!(
        std::fs::read_to_string(&record).unwrap(),
        "-t\u{1f}wincodepage\n"
    );
}
