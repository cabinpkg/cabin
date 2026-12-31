//! A file that a flag names is an input of the commands that read it.

use super::build_scripts::printed;
use super::cxx_modules::{module_cabin, module_compilers};
use super::*;

fn write(dir: &Path, path: &str, body: &str) {
    assert_fs::fixture::ChildPath::new(dir.join(path))
        .write_str(body)
        .unwrap();
}

/// As [`write()`], but last modified `seconds` after 1970: before any build.
fn write_old(dir: &Path, path: &str, body: &str, seconds: u64) {
    write(dir, path, body);
    let file = fs::File::options().write(true).open(dir.join(path));
    file.unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
        .unwrap();
}

/// A program of a C and a C++ source, each with a response file of its own,
/// whose link reads `link.txt`.  Returns another content for `link.txt`.
fn write_project(dir: &Path) -> &'static str {
    // A linker flag that reads `link.txt`, one that writes a file, and
    // two contents of `link.txt`.
    let (reads, writes, link, other_link) = if cfg!(windows) {
        (
            "/DEF:../../link.txt",
            "/MAP:demo.map",
            "VERSION 1.0\n",
            "VERSION 2.0\n",
        )
    } else if cfg!(target_os = "macos") {
        (
            "-Wl,-order_file,../../link.txt",
            "-Wl,-map,demo.map",
            "_main\n",
            "_main\n_cxx_answer\n",
        )
    } else {
        (
            "-Wl,--dynamic-list,../../link.txt",
            "-Wl,-Map,demo.map",
            "{ main; };\n",
            "{ main; cxx_answer; };\n",
        )
    };
    write(
        dir,
        "cabin.toml",
        &format!(
            r#"[package]
name = "demo"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.demo]
type = "executable"
sources = ["src/main.c", "src/answer.cc"]

[profile]
cflags = ["@../../c.txt"]
cxxflags = ["@../../cxx.txt"]
ldflags = ["{reads}", "{writes}"]
"#
        ),
    );
    write(
        dir,
        "src/main.c",
        r#"#include <stdio.h>
int cxx_answer(void);
int main(void) {
  printf("C %d, C++ %d\n", ANSWER, cxx_answer());
  return 0;
}
"#,
    );
    write(
        dir,
        "src/answer.cc",
        "extern \"C\" int cxx_answer(void) { return ANSWER; }\n",
    );
    write(dir, "c.txt", "-DANSWER=1\n");
    write(dir, "cxx.txt", "-DANSWER=1\n");
    write(dir, "link.txt", link);
    other_link
}

#[test]
fn an_edited_file_that_a_flag_names_builds_again() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let other_link = write_project(dir);

    let cabin_in = |args: &[&str]| printed(&cabin().current_dir(dir).args(args).assert().success());
    let (ran, _) = cabin_in(&["run"]);
    assert_eq!(ran, "C 1, C++ 1\n");
    let idle = "ninja: no work to do.";
    for (file, text) in [
        ("c.txt", "-DANSWER=2\n"),
        ("cxx.txt", "-DANSWER=3\n"),
        ("link.txt", other_link),
    ] {
        let (_, unchanged) = cabin_in(&["-v", "build"]);
        assert!(unchanged.contains(idle), "before {file}: {unchanged}");
        write(dir, file, text);
        let (_, edited) = cabin_in(&["-v", "build"]);
        assert!(!edited.contains(idle), "{file}: {edited}");
    }
    let (ran, _) = cabin_in(&["run"]);
    assert_eq!(ran, "C 2, C++ 3\n");

    // Ninja started by hand sees the edit too.  On Windows it would need
    // the compiler's environment, which Cabin finds by itself.
    if cfg!(unix) {
        write(dir, "c.txt", "-DANSWER=4\n");
        Command::new("ninja")
            .arg("-C")
            .arg(dir.join("build/dev"))
            .assert()
            .success()
            .stdout(predicate::str::contains(idle).not());
        let (ran, _) = cabin_in(&["run"]);
        assert_eq!(ran, "C 4, C++ 3\n");
    }
}

/// Ninja compares modification times, so it cannot see by itself that a
/// name leads to an older file now, or to none.
#[test]
fn a_flag_file_that_is_older_or_gone_builds_again() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    write_project(dir);
    let cabin_in = |args: &[&str]| cabin().current_dir(dir).args(args).assert();
    let prints = |text: &str| assert_eq!(printed(&cabin_in(&["run"]).success()).0, text);
    let compiles = |ran: &str, source: &str| {
        ran.split_whitespace()
            .any(|word| word.trim_matches(['"', '\'']).ends_with(source))
    };
    prints("C 1, C++ 1\n");

    write_old(dir, "c.txt", "-DANSWER=2\n", 1_000_000_000);
    let (_, ran) = printed(&cabin_in(&["-v", "build"]).success());
    assert!(compiles(&ran, "main.c"), "{ran}");
    assert!(!compiles(&ran, "answer.cc"), "{ran}");
    prints("C 2, C++ 1\n");
    let (_, idle) = printed(&cabin_in(&["-v", "build"]).success());
    assert!(idle.contains("ninja: no work to do."), "{idle}");

    // Every run fails until the file is back, and then none is stale.
    for file in ["c.txt", "cxx.txt", "link.txt"] {
        let kept = fs::read_to_string(dir.join(file)).unwrap();
        fs::remove_file(dir.join(file)).unwrap();
        if cfg!(target_os = "macos") && file == "link.txt" {
            // Apple's linker warns that it cannot open an order file.
            let (_, ran) = printed(&cabin_in(&["-v", "build"]).success());
            assert!(!ran.contains("ninja: no work to do."), "{ran}");
        } else {
            cabin_in(&["build"]).failure();
            cabin_in(&["run"]).failure();
        }
        write_old(dir, file, &kept, 1_000_000_000);
        prints("C 2, C++ 1\n");
    }

    // A check links nothing, so what it finds is no reason to link again.
    let kept = fs::read_to_string(dir.join("link.txt")).unwrap();
    write_old(dir, "link.txt", "", 1_000_000_001);
    cabin_in(&["check"]).success();
    write_old(dir, "link.txt", &kept, 1_000_000_000);
    let (_, idle) = printed(&cabin_in(&["-v", "build"]).success());
    assert!(idle.contains("ninja: no work to do."), "{idle}");
}

/// The driver here links and then fails, as one does whose linker the system
/// ended.  The program that it wrote is newer than all that it is made of.
#[cfg(unix)]
#[test]
fn a_program_that_a_failed_link_left_is_linked_again() {
    require_c_and_cxx_build_tools();
    let cc = ["cc", "clang", "gcc"]
        .into_iter()
        .find(|name| command_exists(name));
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let (driver, broken) = (dir.join("driver"), dir.join("broken"));
    write_executable(
        &driver,
        &format!(
            r#"#!/bin/sh
{} "$@" || exit
case "$*" in *answer.c*) test ! -e "${{0%driver}}broken" ;; esac
"#,
            cc.unwrap()
        ),
    );
    write(
        dir,
        "cabin.toml",
        "[workspace]\nmembers = [\"app\", \"other\"]\n",
    );
    write(dir, "other/src/main.cc", "int main() { return 0; }\n");
    write(
        dir,
        "other/cabin.toml",
        r#"[package]
name = "other"
version = "0.1.0"
cxx-standard = "c++17"

[target.other]
type = "executable"
sources = ["src/main.cc"]
"#,
    );
    write(dir, "answer.c", "int answer(void) { return ANSWER; }\n");
    write(
        dir,
        "app/src/main.c",
        r#"#include <stdio.h>
int answer(void);
int main(void) {
    printf("%d\n", answer());
    return 0;
}
"#,
    );
    // Only the link has the answer, so only it runs again for another one.
    let answer = |value: u32| {
        write(
            dir,
            "app/cabin.toml",
            &format!(
                r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"

[target.app]
type = "executable"
sources = ["src/main.c"]

[profile]
ldflags = ["-DANSWER={value}", "../../answer.c"]
"#
            ),
        );
    };
    let build = || {
        let mut build = cabin();
        build.current_dir(dir).env("CC", &driver);
        build.args(["-v", "build"]).assert()
    };
    let program = dir.join("build/dev/packages/app/app");
    let prints = |text: &str| assert_eq!(printed(&Command::new(&program).assert()).0, text);
    answer(1);
    build().success();
    prints("1\n");

    answer(2);
    fs::write(&broken, "").unwrap();
    for _ in 0..2 {
        build().failure();
        assert!(!program.exists());
    }

    answer(1);
    fs::remove_file(&broken).unwrap();
    let (_, ran) = printed(&build().success());
    prints("1\n");
    assert!(!ran.contains("other/other"), "{ran}");
    let (_, idle) = printed(&build().success());
    assert!(idle.contains("ninja: no work to do."), "{idle}");
}

/// GNU linkers take such a script from the first directory that has it.  The
/// last one here has the program, which is called like the script.
#[cfg(target_os = "linux")]
#[test]
fn a_linker_script_that_a_search_finds_links_again() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    write(
        dir,
        "cabin.toml",
        r#"[package]
name = "demo"
version = "0.1.0"
c-standard = "c11"

[target.demo]
type = "executable"
sources = ["main.c"]

[profile]
ldflags = [
  "-L../../first",
  "-L../../second",
  "-Lpackages/demo",
  "-Wl,--version-script=demo",
]
"#,
    );
    write(dir, "main.c", "int main(void) { return 0; }\n");
    let build = || cabin().current_dir(dir).args(["-v", "build"]).assert();
    let builds_once = || {
        build().success();
        let (_, idle) = printed(&build().success());
        assert!(idle.contains("ninja: no work to do."), "{idle}");
    };
    let write_old = |path, body| write_old(dir, path, body, 1_000_000_000);
    let (valid, invalid) = ("{ main; };\n", "{\n");

    write_old("second/demo", valid);
    builds_once();
    write_old("second/demo", invalid);
    build().failure();
    write_old("second/demo", valid);
    builds_once();
    write_old("first/demo", invalid);
    build().failure();
    write_old("first/demo", valid);
    builds_once();
    write_old("second/demo", invalid);
    builds_once();
    fs::remove_file(dir.join("first/demo")).unwrap();
    build().failure();
    write_old("second/demo", valid);
    builds_once();

    write(dir, "second/demo", invalid);
    Command::new("ninja")
        .arg("-C")
        .arg(dir.join("build/dev"))
        .assert()
        .failure();
}

/// `cabin check` compiles a module interface to its object, as `cabin
/// build` does, so each has to see what the other built it from.
#[test]
fn checking_and_building_share_a_module_and_its_flag_files() {
    require_cxx_build_tools();
    let compilers = module_compilers();
    if compilers.is_empty() {
        eprintln!("skipping: no compiler with named module support");
        return;
    }
    for [cc, cxx] in compilers {
        // `cl` has no `-imacros`, and the scanner of Clang 18 cannot read a
        // response file.
        let (flags, define) = if cxx == "cl" {
            (r#""@../../options.txt""#, "-DCHOICE=")
        } else {
            (r#""-imacros", "../../options.txt""#, "#define CHOICE ")
        };
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let manifest = format!(
            r#"[package]
name = "demo"
version = "0.1.0"
cxx-standard = "c++20"

[target.choice]
type = "library"
sources = ["src/choice.cppm"]

[target.demo]
type = "executable"
sources = ["src/main.cc"]
deps = ["choice"]

[profile]
cxxflags = [{flags}]
"#
        );
        write(dir, "cabin.toml", &manifest);
        write(
            dir,
            "src/choice.cppm",
            "export module choice;\nexport int choice() { return CHOICE; }\n",
        );
        write(
            dir,
            "src/main.cc",
            r#"#include <cstdio>
import choice;
int main() { std::printf("%d\n", choice()); }
"#,
        );
        let cabin_in = |choice: &str, age: u64, command: &str| {
            let options = format!("{define}{choice}\n");
            write_old(dir, "options.txt", &options, 1_000_000_000 - 1000 * age);
            let mut cabin = module_cabin(cxx);
            cabin.current_dir(dir).env("CC", cc).env("CXX", cxx);
            cabin.args(["-v", command]).assert()
        };
        let prints = |choice: &str, age: u64| {
            let (stdout, _) = printed(&cabin_in(choice, age, "run").success());
            assert_eq!(stdout, format!("{choice}\n"), "{cxx}");
        };
        // The first file comes back with its time, as only a stamp that both
        // commands share can tell.
        prints("1", 1);
        cabin_in("2", 2, "check").success();
        prints("1", 1);
        cabin_in("undeclared", 3, "check").failure();
        cabin_in("undeclared", 3, "build").failure();
        prints("2", 4);
        let (_, idle) = printed(&cabin_in("2", 4, "build").success());
        assert!(idle.contains("ninja: no work to do."), "{cxx}: {idle}");
    }
}

/// The first word in the response names an output. The second one
/// affects the program, even though the command line stays the same.
#[cfg(target_os = "linux")]
#[test]
fn a_response_after_an_output_option_is_an_input() {
    require_c_and_cxx_build_tools();
    for (cc, cxx, option) in [("gcc", "g++", "-aux-info"), ("clang", "clang++", "-MJ")] {
        if !command_exists(cc) || !command_exists(cxx) {
            eprintln!("skipping: needs {cc} and {cxx}");
            continue;
        }
        let project = || {
            let tmp = TempDir::new().unwrap();
            write(
                tmp.path(),
                "cabin.toml",
                r#"[package]
name = "demo"
version = "0.1.0"
c-standard = "c11"

[target.demo]
type = "executable"
sources = ["src/main.c"]
"#,
            );
            write(
                tmp.path(),
                "src/main.c",
                r#"#include <stdio.h>
int main(void) { printf("value=%d\n", VALUE); }
"#,
            );
            tmp
        };
        let run = |dir: &Path, value| {
            write(dir, "args.rsp", &format!("side.txt -DVALUE={value}\n"));
            cabin()
                .current_dir(dir)
                .env("CABIN_CACHE_HOME", dir.join("cache"))
                .env("CABIN_CONFIG_HOME", dir.join("config"))
                .env("CC", cc)
                .env("CXX", cxx)
                .env("CFLAGS", format!("{option} @../../args.rsp"))
                .arg("run")
                .assert()
                .success()
                .stdout(format!("value={value}\n"));
        };
        let tmp = project();
        run(tmp.path(), 7);
        run(tmp.path(), 9);
        run(project().path(), 9);
    }
}
