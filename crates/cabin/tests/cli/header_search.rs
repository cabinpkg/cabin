//! A header that comes first now is read, though no file changed that the
//! last compile read.

use super::build_scripts::printed;
use super::*;

fn write(dir: &Path, path: &str, body: &str) {
    assert_fs::fixture::ChildPath::new(dir.join(path))
        .write_str(body)
        .unwrap();
}

/// A C and a C++ source each print the value of a header that both take
/// from `last/`.
fn write_project(dir: &Path) {
    write(
        dir,
        "cabin.toml",
        r#"[package]
name = "demo"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.demo]
type = "executable"
sources = ["c/main.c", "cxx/answer.cc"]
include-dirs = ["first", "last"]
"#,
    );
    write(
        dir,
        "c/main.c",
        r#"#include <stdio.h>
#include "deep/value.h"
int cxx_value(void);
int main(void) {
  printf("C %d, C++ %d\n", VALUE, cxx_value());
  return 0;
}
"#,
    );
    write(
        dir,
        "cxx/answer.cc",
        "#include \"deep/value.h\"\nextern \"C\" int cxx_value() { return VALUE; }\n",
    );
    write(dir, "last/deep/value.h", "#define VALUE 1\n");
    write(dir, "first/deep/other.h", "");
}

#[test]
fn a_header_that_comes_first_now_is_compiled() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    write_project(dir);
    let cabin_in = |args: &[&str]| {
        let mut cabin = cabin();
        // `cc` can be a link to ccache, which would find the old object.
        cabin.env("CCACHE_DISABLE", "1").current_dir(dir).args(args);
        printed(&cabin.assert().success())
    };
    let idles = || {
        let (_, idle) = cabin_in(&["-v", "build"]);
        assert!(idle.contains("ninja: no work to do."), "{idle}");
    };
    let runs = |text: &str| {
        assert_eq!(cabin_in(&["run"]).0, text);
        idles();
    };
    runs("C 1, C++ 1\n");
    write(dir, "first/deep/unrelated.h", "");
    idles();

    write(dir, "first/deep/value.h", "#define VALUE 2\n");
    runs("C 2, C++ 2\n");
    // Beside the source, where only a quoted include looks.
    write(dir, "cxx/deep/value.h", "#define VALUE 3\n");
    runs("C 2, C++ 3\n");

    fs::remove_file(dir.join("first/deep/value.h")).unwrap();
    runs("C 1, C++ 3\n");
    write(dir, "first/deep/value.h", "#define VALUE 2\n");
    runs("C 2, C++ 3\n");
    fs::remove_file(dir.join("cxx/deep/value.h")).unwrap();
    runs("C 2, C++ 2\n");

    // An older Cabin compiles without the first header and says nothing of
    // it.  On Windows, Ninja would need the compiler's environment.
    if cfg!(unix) {
        fs::remove_file(dir.join("first/deep/value.h")).unwrap();
        let profile_dir = dir.join("build/dev");
        let file = profile_dir.join("cabin-toolchain.json");
        let mut toolchain: serde_json::Value =
            serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        toolchain.as_object_mut().unwrap().remove("stamps");
        fs::write(&file, serde_json::to_string_pretty(&toolchain).unwrap()).unwrap();
        Command::new("ninja")
            .arg("-C")
            .arg(profile_dir)
            .env("CCACHE_DISABLE", "1")
            .assert()
            .success();
        write(dir, "first/deep/value.h", "#define VALUE 2\n");
        runs("C 2, C++ 2\n");
    }
}
