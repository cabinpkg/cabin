//! `float-store` on the compile lines of a registry dependency built by
//! GCC and Clang for 32-bit and 64-bit x86.  The compilers are fakes
//! that compile nothing, so only the plan is checked.

use super::*;

fn write(dir: &Path, path: &str, body: &str) {
    assert_fs::fixture::ChildPath::new(dir.join(path))
        .write_str(body)
        .unwrap();
}

/// The arguments the compile database of the `triple` build in `build`
/// gives the source whose path ends with `source`.
fn database(build: &Path, triple: &str, source: &str) -> Vec<String> {
    let path = build
        .join(".targets")
        .join(triple)
        .join("dev/compile_commands.json");
    let database: Vec<serde_json::Value> =
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    let entry = database
        .iter()
        .find(|entry| entry["file"].as_str().unwrap().ends_with(source))
        .unwrap_or_else(|| panic!("{source}"));
    entry["arguments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_owned())
        .collect()
}

/// A registry package's `float-store` rides in its archive and reaches
/// its own C and C++ compiles when GCC builds them for 32-bit x86, and
/// never its consumer's; GCC for x86-64 and Clang for 32-bit x86 take
/// no flag.
#[test]
fn a_registry_dependency_keeps_float_store_to_its_own_x86_gcc_compiles() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let geo = dir.join("geo");
    write(
        &geo,
        "cabin.toml",
        r#"[package]
name = "acme/geo"
version = "1.0.0"
license = "MIT"
c-standard = "c11"
cxx-standard = "c++17"

[target.geo]
type = "library"
sources = ["src/dd.c", "src/orient.cc"]
include-dirs = ["include"]
float-store = true
"#,
    );
    write(&geo, "include/geo.h", "double geo_orient(double);\n");
    write(
        &geo,
        "src/dd.c",
        "double geo_dd(double v) { return v * 3.0; }\n",
    );
    write(
        &geo,
        "src/orient.cc",
        "extern \"C\" double geo_orient(double v) { return v + 1.0; }\n",
    );
    let registry = dir.join("registry");
    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(geo.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .success();
    let app = dir.join("app");
    write(
        &app,
        "cabin.toml",
        r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[dependencies]
"acme/geo" = "1.0.0"

[target.app]
type = "executable"
sources = ["src/main.cc", "src/half.c"]
deps = ["acme/geo"]
"#,
    );
    write(&app, "src/main.cc", "int main() {}\n");
    write(
        &app,
        "src/half.c",
        "double half(double v) { return v / 2.0; }\n",
    );

    let bin = TempDir::new().unwrap();
    let gcc = |machine: &str| {
        let path = bin.path().join(format!("{machine}-gcc"));
        write_executable(
            &path,
            &format!(
                "#!/bin/sh\nif [ \"$1\" = -dumpmachine ]; then echo {machine}; else echo 'gcc (GCC) 13.2.0'; fi\n"
            ),
        );
        path
    };
    let clang = fake_tool_with_output(bin.path(), "clang", "clang version 17.0.6\n", "", 0);
    let ar = fake_tool_with_output(bin.path(), "ar", "GNU ar (GNU Binutils) 2.40\n", "", 0);
    for (case, triple, compiler, float_store) in [
        (
            "gcc-x86",
            "i686-unknown-linux-gnu",
            gcc("i686-linux-gnu"),
            true,
        ),
        (
            "gcc-x86_64",
            "x86_64-unknown-linux-gnu",
            gcc("x86_64-linux-gnu"),
            false,
        ),
        ("clang-x86", "i686-unknown-linux-gnu", clang.clone(), false),
    ] {
        let build = dir.join(case);
        cabin()
            .args(["build", "--target", triple, "--manifest-path"])
            .arg(app.join("cabin.toml"))
            .arg("--index-path")
            .arg(&registry)
            .arg("--cache-dir")
            .arg(dir.join("cache"))
            .arg("--build-dir")
            .arg(&build)
            .arg("--cc")
            .arg(&compiler)
            .arg("--cxx")
            .arg(&compiler)
            .arg("--ar")
            .arg(&ar)
            .output()
            .unwrap();
        for source in ["src/dd.c", "src/orient.cc"] {
            let arguments = database(&build, triple, source);
            assert_eq!(
                arguments.iter().any(|a| a == "-ffloat-store"),
                float_store,
                "{case}: {arguments:?}"
            );
        }
        for source in ["app/src/main.cc", "app/src/half.c"] {
            let arguments = database(&build, triple, source);
            assert!(
                !arguments.iter().any(|a| a.contains("float-store")),
                "{case}: {arguments:?}"
            );
        }
    }
}
