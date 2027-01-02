//! End-to-end coverage for compiler / tool capability
//! detection.  Each test stages a fake compiler / archiver in
//! a `TempDir`, points `--cxx` / `--ar` at it, and inspects
//! either the metadata JSON or the build error message.

use super::*;

#[test]
fn build_with_msvc_compiler_errors_clearly() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let bin = TempDir::new().unwrap();
    let cxx = fake_tool_with_output(
        bin.path(),
        "fake-cl",
        "Microsoft (R) C/C++ Optimizing Compiler Version 19.39.0 for x64\n",
        "",
        0,
    );
    fake_tool_with_output(bin.path(), "ar", "GNU ar (GNU Binutils) 2.40\n", "", 0);
    let assertion = cabin()
        .current_dir(dir.path())
        .args(["build", "--cxx"])
        .arg(&cxx)
        .env("PATH", bin.path())
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("MSVC"),
        "expected MSVC error, got: {stderr}"
    );
}

#[test]
fn build_with_unknown_compiler_errors_clearly() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let bin = TempDir::new().unwrap();
    let cxx = fake_tool_with_output(
        bin.path(),
        "fake-funky-cxx",
        "my funky compiler 0.1\n",
        "",
        0,
    );
    fake_tool_with_output(bin.path(), "ar", "GNU ar (GNU Binutils) 2.40\n", "", 0);
    let assertion = cabin()
        .current_dir(dir.path())
        .args(["build", "--cxx"])
        .arg(&cxx)
        .env("PATH", bin.path())
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("could not be identified"),
        "expected unknown-compiler error, got: {stderr}"
    );
}

#[test]
fn package_metadata_does_not_serialize_local_detection() {
    let dir = TempDir::new().unwrap();
    write(
        dir.path(),
        "cabin.toml",
        r#"[package]
name = "demo"
version = "0.1.0"
cxx-standard = "c++17"

[target.demo]
type = "library"
sources = ["src/lib.cc"]
"#,
    );
    write(dir.path(), "src/lib.cc", "int demo() { return 0; }\n");
    let out = dir.path().join("dist");
    cabin()
        .args(["package", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["--output-dir"])
        .arg(&out)
        .assert()
        .success();
    let body = fs::read_to_string(out.join("demo-0.1.0.json")).unwrap();
    assert!(!body.contains("\"detected\""), "{body}");
    assert!(!body.contains("clang version"), "{body}");
    assert!(!body.contains("Apple clang"), "{body}");
}

#[test]
fn metadata_toolchain_block_is_a_stable_golden_for_a_fixed_toolchain() {
    let dir = TempDir::new().unwrap();
    write(
        dir.path(),
        "cabin.toml",
        r#"[package]
name = "demo"
version = "0.1.0"
"#,
    );
    let bin = TempDir::new().unwrap();
    let cxx = fake_tool_with_output(
        bin.path(),
        "fake-clang++",
        r"clang version 17.0.6
Target: x86_64-unknown-linux-gnu
Thread model: posix
",
        "",
        0,
    );
    let expected = r#"{
  "cxx": {
    "path": "<CXX>",
    "identity": {
      "kind": "clang",
      "version": "17.0.6",
      "target": "x86_64-unknown-linux-gnu",
      "raw_version_line": "clang version 17.0.6"
    },
    "capabilities": {
      "depfile_mmd_mf": {
        "supported": true,
        "source": "version"
      },
      "external_include_dirs": {
        "supported": true,
        "source": "version"
      },
      "gcc_style_flags": {
        "supported": true,
        "source": "version"
      },
      "msvc_style_flags": {
        "supported": false,
        "source": "assumed-default"
      }
    }
  },
  "ar": {
    "path": "<AR>",
    "identity": {
      "kind": "ar",
      "version": "2.40",
      "raw_version_line": "GNU ar (GNU Binutils) 2.40"
    },
    "capabilities": {
      "ar_crs": {
        "supported": true,
        "source": "version"
      },
      "static_library_output": {
        "supported": true,
        "source": "version"
      }
    }
  }
}"#;

    // The archiver is the one that `--ar` names, whose banner and not
    // its file name says what it is, or the one on `PATH`.  The first
    // case has no `ar` on `PATH` that could be asked instead.
    for (name, source) in [("my-archiver", "cli"), ("ar", "default")] {
        let ar = fake_tool_with_output(bin.path(), name, "GNU ar (GNU Binutils) 2.40\n", "", 0);
        let mut cmd = cabin();
        cmd.args(["metadata", "--manifest-path"])
            .arg(dir.path().join("cabin.toml"))
            .arg("--cxx")
            .arg(&cxx)
            .env("PATH", bin.path());
        if source == "cli" {
            cmd.arg("--ar").arg(&ar);
        }
        let value = run_json(&mut cmd);
        let detected = serde_json::to_string_pretty(&value["toolchain"]["detected"]).unwrap();
        let detected = detected
            .replace(cxx.to_str().unwrap(), "<CXX>")
            .replace(ar.to_str().unwrap(), "<AR>");
        assert_eq!(detected, expected, "the archiver is {name}");
        assert_eq!(value["toolchain"]["tools"]["ar"]["source"], source);
    }
}
