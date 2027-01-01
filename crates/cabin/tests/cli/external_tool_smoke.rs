use super::*;

#[test]
fn cabin_fmt_reaches_real_formatter() {
    let dir = TempDir::new().unwrap();
    write_minimal_project(dir.path());
    dir.child(".clang-format")
        .write_str("BasedOnStyle: LLVM\n")
        .unwrap();

    require_external_tool("clang-format");
    cabin()
        .current_dir(dir.path())
        .args(["fmt", "--check"])
        .assert()
        .success();
}

#[test]
#[cfg_attr(windows, ignore = "run-clang-tidy is not available on Windows runners")]
fn cabin_tidy_reaches_real_tidy() {
    let dir = TempDir::new().unwrap();
    write_minimal_project(dir.path());
    dir.child(".clang-tidy")
        .write_str("Checks: '-*,clang-diagnostic-*,clang-analyzer-core.*'\n")
        .unwrap();

    require_external_tool("run-clang-tidy");
    require_cxx_build_tools();
    cabin()
        .current_dir(dir.path())
        .arg("tidy")
        .assert()
        .success();
}
