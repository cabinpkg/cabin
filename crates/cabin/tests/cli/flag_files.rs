//! A file that a flag names is an input of the commands that read it.

use super::build_scripts::printed;
use super::*;

fn write(dir: &Path, path: &str, body: &str) {
    assert_fs::fixture::ChildPath::new(dir.join(path))
        .write_str(body)
        .unwrap();
}

#[test]
fn an_edited_file_that_a_flag_names_builds_again() {
    require_c_and_cxx_build_tools();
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
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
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
