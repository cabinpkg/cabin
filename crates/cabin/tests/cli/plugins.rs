//! `plugin` targets, built and loaded with the host toolchain.

use super::*;

/// A C program and a C test load a C++ plugin from the path that Cabin
/// gives them in `CABIN_PLUGIN_MY_ANSWER`.  The plugin links a static
/// library that neither of them links.
#[test]
fn a_program_and_a_test_load_the_plugin_they_name() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "host"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.base]
type = "library"
sources = ["src/base.c"]
include-dirs = ["src"]

[target.my-answer]
type = "plugin"
sources = ["src/answer.cc"]
deps = ["base"]

[target.host]
type = "executable"
sources = ["src/host.c"]
deps = ["my-answer"]

[target.loads]
type = "test"
sources = ["src/host.c"]
deps = ["my-answer"]
"#,
        )
        .unwrap();
    dir.child("src/base.h")
        .write_str("int base(void);\n")
        .unwrap();
    dir.child("src/base.c")
        .write_str("#include \"base.h\"\nint base(void) { return 40; }\n")
        .unwrap();
    dir.child("src/answer.cc")
        .write_str(
            r#"#include <string>
extern "C" {
#include "base.h"
#ifdef _WIN32
__declspec(dllexport)
#endif
int answer(void) { return base() + static_cast<int>(std::string("ab").size()); }
}
"#,
        )
        .unwrap();
    dir.child("src/host.c")
        .write_str(
            r#"#include <stdio.h>
#include <stdlib.h>
typedef int (*answer_fn)(void);
#ifdef _WIN32
#include <windows.h>
static answer_fn find(const char *file) {
    HMODULE plugin = LoadLibraryA(file);
    return plugin ? (answer_fn)(void (*)(void))GetProcAddress(plugin, "answer") : NULL;
}
#else
#include <dlfcn.h>
static answer_fn find(const char *file) {
    void *plugin = dlopen(file, RTLD_NOW);
    return plugin ? (answer_fn)dlsym(plugin, "answer") : NULL;
}
#endif
int main(void) {
    const char *file = getenv("CABIN_PLUGIN_MY_ANSWER");
    answer_fn answer = file ? find(file) : NULL;
    if (!answer) {
        return 1;
    }
    printf("answer=%d\n", answer());
    return answer() == 42 ? 0 : 2;
}
"#,
        )
        .unwrap();
    let cabin_in = |command: &str| {
        let mut cmd = cabin();
        cmd.current_dir(dir.path()).arg(command);
        cmd
    };
    // Building `host` alone builds the plugin it names.
    cabin_in("run")
        .args(["--bin", "host"])
        .assert()
        .success()
        .stdout(predicate::str::contains("answer=42"));
    cabin_in("test").assert().success();
}
