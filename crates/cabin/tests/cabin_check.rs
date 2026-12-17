//! End-to-end tests for `cabin check`.  They prove that syntax-only mode
//! (`-fsyntax-only` / `/Zs`) is in effect: the generated `build.ninja`
//! carries the flag and uses the check rule, and a successful run produces
//! `.check` stamps but no object files, archives, or binaries.

use std::path::{Path, PathBuf};

use assert_fs::TempDir;
use assert_fs::prelude::*;

mod common;
use common::*;

/// Root of the user-facing `examples/` directory, two levels above the
/// `cabin` crate's manifest dir.
fn examples_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("workspace root should be two levels above crates/cabin")
        .join("examples")
}

/// Copy `examples/<name>/` into a fresh temp dir so checks run against
/// the copy and never accumulate `build/` directories in the source.
fn copy_example(name: &str) -> TempDir {
    let dir = TempDir::new().expect("temp dir");
    dir.copy_from(examples_root().join(name), &["**"])
        .unwrap_or_else(|err| panic!("failed to copy example `{name}`: {err}"));
    dir
}

/// Recursively collect every file under `root` (empty if `root` is
/// absent).
fn collect_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(collect_files(&path));
            } else {
                out.push(path);
            }
        }
    }
    out
}

fn any_with_ext(files: &[PathBuf], ext: &str) -> bool {
    files
        .iter()
        .any(|p| p.extension().is_some_and(|e| e == ext))
}

#[test]
fn check_produces_no_objects_archives_or_binaries() {
    require_cxx_build_tools();
    // `library-and-app` has both a library (would archive) and an
    // executable (would link), so the absence of a `.a` and the app
    // binary is a strong discriminator for syntax-only mode.
    let dir = copy_example("library-and-app");
    cabin()
        .args(["check", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success();

    let files = collect_files(&dir.path().join("build"));
    assert!(
        !any_with_ext(&files, "o"),
        "check must not produce object files: {files:?}"
    );
    assert!(
        !any_with_ext(&files, "a"),
        "check must not produce static archives: {files:?}"
    );
    assert!(
        any_with_ext(&files, "check"),
        "check must produce syntax-check stamps: {files:?}"
    );
    assert!(
        !dir.path()
            .join("build/dev/packages/library-and-app/app")
            .exists(),
        "check must not produce the `app` executable"
    );

    // The actual command Ninja executes carries the compiler's
    // syntax-only flag and uses the check rule - proving the flag
    // reaches the compiler, beyond proving a stamp appeared.  The flag is
    // dialect-specific (`/Zs` for MSVC, `-fsyntax-only` for GCC/Clang),
    // so assert the one the host's default compiler uses.
    let ninja = std::fs::read_to_string(dir.path().join("build/dev/build.ninja"))
        .expect("build.ninja written");
    let syntax_only_flag = if cfg!(windows) {
        "/Zs"
    } else {
        "-fsyntax-only"
    };
    assert!(
        ninja.contains(syntax_only_flag),
        "build.ninja must carry {syntax_only_flag}:\n{ninja}"
    );
    assert!(
        ninja.contains(": cxx_check "),
        "expected a cxx_check edge:\n{ninja}"
    );
    assert!(
        !ninja.contains(": link_executable "),
        "check must emit no link edge:\n{ninja}"
    );
    assert!(
        !ninja.contains(": cxx_archive "),
        "check must emit no archive edge:\n{ninja}"
    );
    assert!(
        !ninja.contains(": cxx_compile "),
        "check must emit no normal compile edge:\n{ninja}"
    );
}

#[test]
fn a_filtered_out_package_does_not_select_a_whole_scope() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let write = |path: &str, contents: &str| dir.child(path).write_str(contents).unwrap();
    write(
        "cabin.toml",
        r#"[workspace]
members = ["app", "tools", "math"]
"#,
    );
    write(
        "app/cabin.toml",
        r#"[package]
name = "app"
version = "1.0.0"
cxx-standard = "c++17"

[dependencies]
"tools/math" = { path = "../math" }

[target.demo]
type = "executable"
sources = ["app.cpp"]
deps = ["tools/math"]
"#,
    );
    write("app/app.cpp", "int main() {}\n");
    for (member, package) in [("tools", "tools"), ("math", "tools/math")] {
        write(
            &format!("{member}/cabin.toml"),
            &format!(
                r#"[package]
name = "{package}"
version = "1.0.0"
c-standard = "c11"

[target.{member}]
type = "library"
sources = ["value.c"]
"#
            ),
        );
        write(
            &format!("{member}/value.c"),
            "int value(void) { return 1; }\n",
        );
    }

    // Only app owns demo. The two selections differ in whether the
    // library reached through demo is itself selected for checking.
    let packages = dir.path().join("build/dev/packages");
    for (selected, check_math) in [("tools", false), ("tools/math", true)] {
        cabin()
            .current_dir(dir.path())
            .args(["check", "--bin", "demo", "-p", "app", "-p", selected])
            .assert()
            .success();
        assert!(any_with_ext(&collect_files(&packages.join("app")), "check"));
        let math = collect_files(&packages.join("tools/math"));
        assert_eq!(any_with_ext(&math, "check"), check_math, "{math:?}");
    }
}

#[test]
fn check_fails_on_semantic_error() {
    require_cxx_build_tools();
    let dir = TempDir::new().expect("temp dir");
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "broken"
version = "0.1.0"
cxx-standard = "c++17"

[target.broken]
type = "executable"
sources = ["src/main.cc"]
"#,
        )
        .unwrap();
    // An undeclared identifier is a front-end error, which syntax-only
    // mode reports; a link error would pass `cabin check`.
    dir.child("src/main.cc")
        .write_str("int main() { return undeclared_symbol(); }\n")
        .unwrap();

    let assert = cabin()
        .args(["check", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .failure();

    // The failure must be the compiler's diagnostic naming the
    // identifier, not a non-zero exit from some unrelated error.
    // Ninja forwards the failed command's output on its stdout, so
    // check both streams.
    let out = assert.get_output();
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        combined.contains("undeclared_symbol"),
        "expected the compiler's semantic diagnostic in the output, got:\n{combined}"
    );

    let files = collect_files(&dir.path().join("build"));
    assert!(
        !any_with_ext(&files, "o"),
        "failed check must not leave object files: {files:?}"
    );
}
