//! A file that a flag names is an input of the commands that read it.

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

    let cabin_in = |args: &[&str]| {
        let output = cabin().current_dir(dir).args(args).assert().success();
        String::from_utf8_lossy(&output.get_output().stdout).into_owned()
    };
    let ran = cabin_in(&["run"]);
    assert!(ran.contains("C 1, C++ 1"), "{ran}");
    let idle = "ninja: no work to do.";
    for (file, text) in [
        ("c.txt", "-DANSWER=2\n"),
        ("cxx.txt", "-DANSWER=3\n"),
        ("link.txt", other_link),
    ] {
        let unchanged = cabin_in(&["-v", "build"]);
        assert!(unchanged.contains(idle), "before {file}: {unchanged}");
        write(dir, file, text);
        let edited = cabin_in(&["-v", "build"]);
        assert!(!edited.contains(idle), "{file}: {edited}");
    }
    let ran = cabin_in(&["run"]);
    assert!(ran.contains("C 2, C++ 3"), "{ran}");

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
        let ran = cabin_in(&["run"]);
        assert!(ran.contains("C 4, C++ 3"), "{ran}");
    }
}
