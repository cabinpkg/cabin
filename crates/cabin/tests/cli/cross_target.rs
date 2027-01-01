//! End-to-end coverage for `--target <triple>` builds.

use super::*;

#[test]
fn build_target_rejects_a_gcc_that_builds_for_another_machine() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let bin = TempDir::new().unwrap();
    let gcc = bin.path().join("fake-g++");
    write_executable(
        &gcc,
        "#!/bin/sh\nif [ \"$1\" = -dumpmachine ]; then echo x86_64-linux-gnu; else echo 'g++ (GCC) 13.2.0'; fi\n",
    );
    let ar = fake_tool_with_output(bin.path(), "ar", "GNU ar (GNU Binutils) 2.40\n", "", 0);
    cabin()
        .current_dir(dir.path())
        .args(["build", "--target", "aarch64-unknown-linux-gnu", "--cc"])
        .arg(&gcc)
        .arg("--cxx")
        .arg(&gcc)
        .arg("--ar")
        .arg(&ar)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "builds for x86_64-linux-gnu, but `--target` requests aarch64-unknown-linux-gnu",
        ));
}

/// A MinGW GCC chosen by its C++ driver alone brings the C compiler
/// and archiver beside it, and its executables are `<name>.exe`.
#[test]
fn a_mingw_build_takes_the_drivers_siblings_and_names_executables_exe() {
    let dir = TempDir::new().unwrap();
    crate::c_language::write_mixed_library(dir.path());
    let bin = TempDir::new().unwrap();
    for driver in ["g++", "gcc"] {
        write_executable(
            &bin.path().join(format!("x86_64-w64-mingw32-{driver}")),
            "#!/bin/sh\nif [ \"$1\" = -dumpmachine ]; then echo x86_64-w64-mingw32; else echo 'g++ (GCC) 13.2.0'; fi\n",
        );
    }
    fake_tool_with_output(
        bin.path(),
        "x86_64-w64-mingw32-ar",
        "GNU ar (GNU Binutils) 2.40\n",
        "",
        0,
    );
    // The fakes compile nothing, so only the plan is checked.
    cabin()
        .current_dir(dir.path())
        .args(["build", "--target", "x86_64-w64-mingw32", "--cxx"])
        .arg(bin.path().join("x86_64-w64-mingw32-g++"))
        .output()
        .unwrap();
    let out = dir.path().join("build/.targets/x86_64-w64-mingw32/dev");
    let ninja = fs::read_to_string(out.join("build.ninja")).unwrap();
    assert!(ninja.contains("packages/mixed/app.exe"), "{ninja}");
    assert!(ninja.contains("x86_64-w64-mingw32-ar"), "{ninja}");
    let database: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(out.join("compile_commands.json")).unwrap())
            .unwrap();
    let c_part = database
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["file"].as_str().unwrap().ends_with("c_part.c"))
        .unwrap();
    assert!(
        c_part["arguments"][0]
            .as_str()
            .unwrap()
            .contains("x86_64-w64-mingw32-gcc"),
        "{c_part}"
    );
}

/// Fake GCCs in `bin` that compile nothing: a GCC 13 building for
/// `riscv64-linux-gnu`, a GCC 12 for the build machine, and an `ar`.
fn fake_riscv64_cross_toolchain(bin: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let fake_gcc = |name: &str, machine: &str, version: &str| {
        let path = bin.join(name);
        write_executable(
            &path,
            &format!(
                "#!/bin/sh\nif [ \"$1\" = -dumpmachine ]; then echo {machine}; else echo 'g++ (GCC) {version}'; fi\n"
            ),
        );
        path
    };
    // Rust's ARCH combines byte orders that GCC's -dumpmachine distinguishes.
    let arch = match (std::env::consts::ARCH, cfg!(target_endian = "big")) {
        ("powerpc64", false) => "powerpc64le",
        ("mips", false) => "mipsel",
        ("mips64", false) => "mips64el",
        ("arm", true) => "armv7eb",
        ("riscv32", true) => "riscv32be",
        ("riscv64", true) => "riscv64be",
        (arch, _) => arch,
    };
    let os = if cfg!(target_os = "macos") {
        "apple-darwin"
    } else {
        "linux-gnu"
    };
    (
        fake_gcc("fake-g++", "riscv64-linux-gnu", "13.2.0"),
        fake_gcc("host-g++", &format!("{arch}-{os}"), "12.2.0"),
        fake_tool_with_output(bin, "ar", "GNU ar (GNU Binutils) 2.40\n", "", 0),
    )
}

/// Without `--target`, a Clang whose default target is another machine
/// gets a warning and no `--target=` of Cabin's own.
#[test]
fn a_native_build_with_a_foreign_clang_warns_and_passes_no_target() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let bin = TempDir::new().unwrap();
    let foreign = if cfg!(target_arch = "riscv64") {
        "aarch64-unknown-linux-gnu"
    } else {
        "riscv64-unknown-linux-gnu"
    };
    let banner = format!("clang version 17.0.6\nTarget: {foreign}\n");
    let clang = fake_tool_with_output(bin.path(), "fake-clang++", &banner, "", 0);
    let ar = fake_tool_with_output(bin.path(), "ar", "GNU ar (GNU Binutils) 2.40\n", "", 0);
    // The fakes compile nothing, so only the plan is checked.
    cabin()
        .current_dir(dir.path())
        .args(["build", "--cxx"])
        .arg(&clang)
        .arg("--ar")
        .arg(&ar)
        .assert()
        .stderr(predicate::str::contains(format!(
            "builds for {foreign}, not the build machine"
        )));
    dir.child("build/dev/compile_commands.json").assert(
        predicate::str::contains("fake-clang++").and(predicate::str::contains("\"--target").not()),
    );
}

/// A library that a build script supplies is one for the machine of the
/// units that it prepares: the target's, or for a build dependency the
/// build machine.  pkg-config describes one platform, so a build for
/// another one has to be told which, and then knows none for a build
/// dependency.  The other machine is a RISC-V one.
#[cfg(not(target_arch = "riscv64"))]
#[test]
fn a_cross_build_takes_each_library_for_its_own_machine() {
    use super::build_scripts::{build_greet_sdk, write_greet_app, write_greet_consumer};
    use super::pkg_config::{Fixtures, cabin_with_fake_pkg_config, fake_pkg_config_path};
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_greet_app(dir.path());
    write_greet_consumer(dir.path());
    let bin = TempDir::new().unwrap();
    let (gcc, _, ar) = fake_riscv64_cross_toolchain(bin.path());
    let fixtures = Fixtures::new();
    let build = |package: &str| {
        let mut build = cabin_with_fake_pkg_config(&fixtures);
        build.current_dir(dir.path().join(package));
        build.args(["build", "--manifest-path", "cabin.toml"]);
        build.args(["--target", "riscv64-unknown-linux-gnu"]);
        for (option, tool) in [("--cc", &gcc), ("--cxx", &gcc), ("--ar", &ar)] {
            build.arg(option).arg(tool);
        }
        build
    };
    let says = |output: &assert_cmd::assert::Assert, phrase: &str| {
        let stderr = String::from_utf8_lossy(&output.get_output().stderr).into_owned();
        crate::standard_compat::flat_contains(&stderr, phrase)
    };

    // The fake toolchain compiles nothing, but by then the commands are
    // written down.
    let program_commands = |package: &str| {
        let file = "build/.targets/riscv64-unknown-linux-gnu/dev/compile_commands.json";
        let file = dir.path().join(package).join(file);
        let database: serde_json::Value =
            serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        fs::remove_file(file).unwrap();
        let mut commands = database.as_array().unwrap().clone();
        let source = format!("/{package}/src/main.c");
        commands.retain(|command| command["file"].as_str().unwrap().ends_with(&source));
        assert!(!commands.is_empty(), "{database}");
        commands
    };
    // Given as `-I DIR` or `-IDIR`, and relative to where the command runs.
    let include_dirs = |command: &serde_json::Value| {
        let base = Path::new(command["directory"].as_str().unwrap());
        let mut arguments = (command["arguments"].as_array().unwrap().iter())
            .map(|argument| argument.as_str().unwrap());
        let mut dirs = Vec::new();
        while let Some(argument) = arguments.next() {
            match argument.strip_prefix("-I") {
                Some("") => dirs.push(base.join(arguments.next().unwrap())),
                Some(joined) => dirs.push(base.join(joined)),
                None => {}
            }
        }
        dirs
    };

    let flag = "-DFROM_PKG_CONFIG";
    fixtures.write(
        "greet",
        &format!("{{\n\"version\": \"1.2.3\",\n\"cflags\": \"{flag}\"\n}}"),
    );
    let system = || {
        let mut build = build("app");
        build.args(["--features", "system"]);
        build
    };
    // What the user can set.
    let asked = "PKG_CONFIG_LIBDIR";
    for unset in [None, Some("")] {
        let mut refused = system();
        match unset {
            None => refused.env_remove("CABIN_PKG_CONFIG"),
            Some(empty) => refused.env("CABIN_PKG_CONFIG", empty),
        };
        assert!(says(&refused.assert().failure(), asked), "{unset:?}");
    }
    let mut elsewhere = system();
    elsewhere.env_remove("CABIN_PKG_CONFIG");
    elsewhere.env("PKG_CONFIG_LIBDIR", bin.path());
    let found = TempDir::new().unwrap();
    let named = found.path().join("pkg-config");
    std::os::unix::fs::symlink(fake_pkg_config_path(), named).unwrap();
    let path = std::env::var_os("PATH").unwrap();
    let path = std::iter::once(found.path().to_owned()).chain(std::env::split_paths(&path));
    elsewhere.env("PATH", std::env::join_paths(path).unwrap());
    for mut told in [elsewhere, system()] {
        told.output().unwrap();
        for command in program_commands("app") {
            let arguments = command["arguments"].as_array().unwrap();
            assert!(arguments.contains(&flag.into()), "{command}");
        }
    }
    let refused = build("consumer").assert().failure();
    for fact in ["greet", "pkg-config"] {
        assert!(says(&refused, fact), "{fact}");
    }

    // Now from a directory, where the files say what they are built for.
    let consumer = dir.child("consumer/cabin.toml");
    let manifest = fs::read_to_string(consumer.path()).unwrap();
    let plain = manifest.replace(r#", features = ["system"]"#, "");
    assert_ne!(plain, manifest);
    consumer.write_str(&plain).unwrap();
    build_greet_sdk(dir.path(), "native", "native", None);
    build_greet_sdk(dir.path(), "crossed", "crossed", None);
    let mut object = vec![0x7f, b'E', b'L', b'F', 2, 1, 1];
    object.resize(64, 0);
    // Type, machine and version, and the size of this header.
    object[16..21].copy_from_slice(&[1, 0, 243, 0, 1]);
    object[52] = 64;
    dir.child("crossed/lib/libgreet.a")
        .write_binary(&object)
        .unwrap();
    for (package, sdk, refused) in [
        ("app", "crossed", false),
        ("app", "native", true),
        ("consumer", "native", false),
        ("consumer", "crossed", true),
    ] {
        let mut build = build(package);
        let outcome = build.env("CABIN_SDK_GREET", dir.path().join(sdk)).assert();
        let told = says(&outcome, "libgreet.a") && says(&outcome, "built for");
        assert_eq!(told, refused, "{package} {sdk}");
        if refused {
            outcome.failure();
            continue;
        }
        for command in program_commands(package) {
            let accepted = include_dirs(&command).iter().any(|searched| match package {
                "app" => searched.ends_with("crossed/include") && searched.is_dir(),
                // What the consumer's script wrote with the library.
                _ => fs::read_to_string(searched.join("said.h"))
                    .is_ok_and(|said| said.contains("native")),
            });
            assert!(accepted, "{sdk}: {command}");
        }
    }
}

#[test]
fn a_cross_build_checks_the_script_against_the_host_compiler() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    dir.child("build.c")
        .write_str("int main(void) { return 0; }\n")
        .unwrap();
    let bin = TempDir::new().unwrap();
    let (gcc, host, ar) = fake_riscv64_cross_toolchain(bin.path());
    let unknown = fake_tool_with_output(bin.path(), "cc", "Example compiler 99.0\n", "", 0);
    cabin()
        .current_dir(dir.path())
        .args(["build", "--target", "riscv64-unknown-linux-gnu", "--cc"])
        .arg(&gcc)
        .arg("--cxx")
        .arg(&gcc)
        .arg("--ar")
        .arg(&ar)
        .env("HOST_CC", unknown)
        .env("HOST_CXX", host)
        .env("HOST_AR", &ar)
        .assert()
        .failure()
        .stderr(predicate::str::contains("selected C compiler"))
        .stderr(predicate::str::contains("could not be identified"));
    assert_no_ninja_file(
        &dir.path()
            .join("build/.targets/riscv64-unknown-linux-gnu/dev"),
    );
}

/// A GCC builds only its own target, so build dependencies build with
/// the build machine's compilers, chosen by `HOST_CC`, `HOST_CXX`, and
/// `HOST_AR`.  A build-machine compiler of another dialect is refused.
#[test]
fn build_dependencies_under_a_cross_gcc_build_with_the_host_compilers() {
    let dir = TempDir::new().unwrap();
    crate::build_dependencies::write_generator_project(dir.path());
    let bin = TempDir::new().unwrap();
    let (gcc, host, ar) = fake_riscv64_cross_toolchain(bin.path());
    let command = |subcommand: &str, host: &Path| {
        let mut command = cabin();
        command
            .current_dir(dir.path().join("app"))
            .args([subcommand, "--target", "riscv64-unknown-linux-gnu", "--cc"])
            .arg(&gcc)
            .arg("--cxx")
            .arg(&gcc)
            .arg("--ar")
            .arg(&ar)
            .env("HOST_CC", host)
            .env("HOST_CXX", host)
            .env("HOST_AR", &ar);
        command
    };
    // The fakes compile nothing, so only the plan is checked.
    command("build", &host).output().unwrap();
    let database: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(
            dir.path()
                .join("app/build/.targets/riscv64-unknown-linux-gnu/dev/compile_commands.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let entries = database.as_array().unwrap();
    assert!(
        entries
            .iter()
            .any(|entry| entry["output"].as_str().unwrap().contains("build-machine")),
        "{database:#}"
    );
    for entry in entries {
        let compiler = if entry["output"].as_str().unwrap().contains("build-machine") {
            &host
        } else {
            &gcc
        };
        assert!(
            entry["arguments"][0]
                .as_str()
                .unwrap()
                .contains(compiler.to_str().unwrap()),
            "{entry}"
        );
    }

    command("build", &gcc)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "builds for riscv64-linux-gnu, not the build machine",
        ));
    let cl = fake_tool_with_output(
        bin.path(),
        "host-cl",
        "Microsoft (R) C/C++ Optimizing Compiler Version 19.39.0 for x64\n",
        "",
        0,
    );
    command("build", &cl)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "one build cannot mix MSVC-style and GCC-style compilers",
        ));
    // `cabin check` checks only the selected packages' own sources,
    // so it needs no build-machine toolchain, and it keeps the one the
    // toolchain stamp recorded rather than rebuilding every edge.
    command("check", &bin.path().join("no-such-compiler"))
        .assert()
        .success();
    let stamp = fs::read_to_string(
        dir.path()
            .join("app/build/.targets/riscv64-unknown-linux-gnu/dev/cabin-toolchain.json"),
    )
    .unwrap();
    assert!(stamp.contains("\"build_machine\""), "{stamp}");

    // MSVC links read `LIB`, which both contexts would share.
    let arm64_cl = fake_tool_with_output(
        bin.path(),
        "cl-arm64",
        "Microsoft (R) C/C++ Optimizing Compiler Version 19.39.0 for ARM64\n",
        "",
        0,
    );
    let lib = fake_tool_with_output(
        bin.path(),
        "fake-lib",
        "Microsoft (R) Library Manager Version 14.39.33523.0\n",
        "",
        0,
    );
    cabin()
        .current_dir(dir.path().join("app"))
        .args(["build", "--target", "aarch64-pc-windows-msvc", "--cc"])
        .arg(&arm64_cl)
        .arg("--cxx")
        .arg(&arm64_cl)
        .arg("--ar")
        .arg(&lib)
        .assert()
        .failure()
        .stderr(predicate::str::contains("the one `LIB` environment"));
}

/// A `--target` build plans what `cabin metadata` reports active:
/// `app`'s dependencies for the target, its build tool's for the build
/// machine.  `shared` builds in both contexts; metadata reports its
/// target-context answer, and its build-machine unit takes the other.
#[test]
fn a_cross_build_plans_the_dependencies_metadata_reports_active() {
    let dir = TempDir::new().unwrap();
    crate::target_dependencies::write_two_context_project(dir.path());
    let bin = TempDir::new().unwrap();
    let (gcc, host, ar) = fake_riscv64_cross_toolchain(bin.path());
    let app = dir.path().join("app");
    // The fakes compile nothing, so only the plan is checked.
    cabin()
        .current_dir(&app)
        .args(["build", "--target", "riscv64-unknown-linux-gnu", "--cc"])
        .arg(&gcc)
        .arg("--cxx")
        .arg(&gcc)
        .arg("--ar")
        .arg(&ar)
        .env("HOST_CC", &host)
        .env("HOST_CXX", &host)
        .env("HOST_AR", &ar)
        .output()
        .unwrap();
    let database: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(
            app.join("build/.targets/riscv64-unknown-linux-gnu/dev/compile_commands.json"),
        )
        .unwrap(),
    )
    .unwrap();
    // `(context, package)` for each compile; a package's one source is
    // named after it.
    let planned: std::collections::BTreeSet<(&str, String)> = database
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            let context = if entry["output"].as_str().unwrap().contains("build-machine") {
                "build-machine"
            } else {
                "target"
            };
            let file = Path::new(entry["file"].as_str().unwrap());
            (
                context,
                file.file_stem().unwrap().to_str().unwrap().to_owned(),
            )
        })
        .collect();
    // `shared`'s conditional interface defines follow the platform of
    // each consumer's compile: `app` for `--target`, `tool` for the
    // build machine.
    let mut consumers = 0;
    for entry in database.as_array().unwrap() {
        let file = entry["file"].as_str().unwrap();
        let (defined, absent) = if file.ends_with("app.cc") {
            ("SHARED_ON", "SHARED_OFF")
        } else if file.ends_with("tool.cc") {
            ("SHARED_OFF", "SHARED_ON")
        } else {
            continue;
        };
        let arguments = entry["arguments"].as_array().unwrap();
        assert!(
            arguments.contains(&serde_json::json!(format!("-D{defined}"))),
            "{entry}"
        );
        assert!(!entry["arguments"].to_string().contains(absent), "{entry}");
        consumers += 1;
    }
    assert_eq!(consumers, 2, "{database:#}");

    let metadata = run_json(cabin().current_dir(&app).args([
        "metadata",
        "--target",
        "riscv64-unknown-linux-gnu",
    ]));
    let dependencies = |package: &str| {
        package_in(&metadata, package)["dependencies"]
            .as_array()
            .unwrap()
            .clone()
    };
    for package in ["app", "tool"] {
        for dependency in dependencies(package) {
            let context = if package == "app" && dependency["dependency_kind"] == "normal" {
                "target"
            } else {
                "build-machine"
            };
            let name = dependency["name"].as_str().unwrap().to_owned();
            assert_eq!(
                serde_json::Value::Bool(planned.contains(&(context, name))),
                dependency["active"],
                "{package} -> {dependency} in {planned:?}"
            );
        }
    }
    let shared = dependencies("shared");
    for (name, active) in [("shared-gen-on", true), ("shared-gen-off", false)] {
        let dependency = shared.iter().find(|d| d["name"] == name).unwrap();
        assert_eq!(dependency["active"], active, "{dependency}");
        assert!(
            planned.contains(&("build-machine", name.to_owned())),
            "{planned:?}"
        );
    }

    // Some target links every active normal dependency here, so
    // `cabin explain package` finds a path to exactly what the build
    // compiles.
    for package in [
        "app",
        "tool",
        "shared",
        "on-target",
        "off-target",
        "gen-on-target",
        "gen-off-target",
        "tool-host",
        "tool-cross",
        "shared-gen-on",
        "shared-gen-off",
    ] {
        let explained = run_json(cabin().current_dir(&app).args([
            "explain",
            "--format",
            "json",
            "--target",
            "riscv64-unknown-linux-gnu",
            "package",
            package,
        ]));
        assert_eq!(
            !explained["paths"].as_array().unwrap().is_empty(),
            planned.iter().any(|(_, name)| name == package),
            "{package}: {explained} in {planned:?}"
        );
    }
}

/// [`crate::target_dependencies::write_two_context_project`] as a
/// workspace of `app`, its build tool `tool`, and `sibling`, whose
/// feature `std` is on by default.  Under `-p app` only build
/// dependencies reach `tool`, and `sibling` is unselected.
fn write_two_context_workspace(root: &Path) {
    crate::target_dependencies::write_two_context_project(root);
    let root = assert_fs::fixture::ChildPath::new(root);
    root.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["app", "tool", "sibling"]
"#,
        )
        .unwrap();
    root.child("sibling/cabin.toml")
        .write_str(
            r#"[package]
name = "sibling"
version = "0.1.0"
c-standard = "c11"

[features]
default = ["full"]
full = ["std"]
std = []

[target.'cfg(all(feature = "default", feature = "std"))'.profile]
defines = ["SIBLING_STD"]

[target.sibling]
type = "library"
sources = ["src/sibling.c"]
"#,
        )
        .unwrap();
    root.child("sibling/src/sibling.c")
        .write_str("int unused(void) { return 0; }\n")
        .unwrap();
}

/// `cabin metadata` and `cabin explain build-config` report for each
/// package what its compiles receive.  Only build dependencies reach
/// `tool`, so it takes the build context's features, flags, and tools.
/// `shared` compiles in both contexts, and the reports keep its answer
/// for the platform the command builds for.
#[test]
fn inspection_reports_the_configuration_each_package_builds_with() {
    let dir = TempDir::new().unwrap();
    write_two_context_workspace(dir.path());
    let bin = TempDir::new().unwrap();
    let (gcc, host, ar) = fake_riscv64_cross_toolchain(bin.path());
    let sysroot = TempDir::new().unwrap();
    let sysroot_name = sysroot.path().file_name().unwrap().to_str().unwrap();
    let mut tool_host_fingerprints = Vec::new();
    for cross in [true, false] {
        if !cross {
            // Off riscv64 `app` links its other conditional dependency.
            let manifest = dir.path().join("app/cabin.toml");
            let text = fs::read_to_string(&manifest).unwrap();
            fs::write(&manifest, text.replace(r#""on-target""#, r#""off-target""#)).unwrap();
        }
        // `cabin <subcommand> <the selection and toolchain> <rest>`.
        let command = |subcommand: &str, rest: &[&str]| {
            let mut command = cabin();
            command
                .current_dir(dir.path())
                .args([subcommand, "-p", "app", "--sysroot"])
                .arg(sysroot.path())
                .arg("--ar")
                .arg(&ar)
                .env("CPPFLAGS", "-DFROM_ENV")
                .env("HOST_CC", &host)
                .env("HOST_CXX", &host)
                .env("HOST_AR", &ar);
            let compiler = if cross {
                command.args(["--target", "riscv64-unknown-linux-gnu"]);
                &gcc
            } else {
                &host
            };
            command.arg("--cc").arg(compiler).arg("--cxx").arg(compiler);
            command.args(rest);
            command
        };
        // The fakes compile nothing, so only the plan is checked.
        command("build", &[]).output().unwrap();
        let platform_dir = if cross {
            "build/.targets/riscv64-unknown-linux-gnu"
        } else {
            "build"
        };
        let database: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(
                dir.path()
                    .join(platform_dir)
                    .join("dev/compile_commands.json"),
            )
            .unwrap(),
        )
        .unwrap();
        let entries = database.as_array().unwrap();
        let in_build_context =
            |entry: &serde_json::Value| entry["output"].as_str().unwrap().contains("build-machine");
        // A package's one source is named after it.
        let package_of = |entry: &serde_json::Value| {
            let file = Path::new(entry["file"].as_str().unwrap());
            file.file_stem().unwrap().to_str().unwrap().to_owned()
        };
        // The defines a compile receives, less `shared`'s interface defines.
        let planned_defines = |entry: &serde_json::Value| -> Vec<String> {
            let mut defines: Vec<String> = (entry["arguments"].as_array().unwrap().iter())
                .map(|argument| argument.as_str().unwrap().to_owned())
                .filter(|argument| argument.starts_with("-D") && !argument.starts_with("-DSHARED_"))
                .collect();
            defines.sort();
            defines
        };
        let built_for_target: std::collections::BTreeSet<String> = (entries.iter())
            .filter(|entry| !in_build_context(entry))
            .map(package_of)
            .collect();

        let metadata = run_json(&mut command("metadata", &[]));
        let configuration = |package: &str| package_in(&metadata, package)["configuration"].clone();
        // The defines `configuration` gives a source of the language
        // whose flags are under `language_flags`.
        let reported_defines = |configuration: &serde_json::Value, language_flags: &str| {
            let flags = &configuration["build_flags"];
            let mut defines: Vec<String> = (flags["defines"].as_array().unwrap().iter())
                .map(|define| format!("-D{}", define.as_str().unwrap()))
                .collect();
            for key in ["extra_compile_args", language_flags] {
                defines.extend(
                    (flags[key].as_array().unwrap().iter())
                        .map(|argument| argument.as_str().unwrap().to_owned()),
                );
            }
            defines.sort();
            defines
        };
        for entry in entries {
            let package = package_of(entry);
            // The reports hold one answer for a package: its target
            // compile's when it has one.
            if in_build_context(entry) && built_for_target.contains(&package) {
                continue;
            }
            let configuration = configuration(&package);
            let file = Path::new(entry["file"].as_str().unwrap());
            let (tool, language_flags) = if file.extension().is_some_and(|c| c == "c") {
                ("cc", "cflags")
            } else {
                ("cxx", "cxxflags")
            };
            assert_eq!(
                planned_defines(entry),
                reported_defines(&configuration, language_flags),
                "cross={cross}: {entry}"
            );
            assert_eq!(
                entry["arguments"][0], configuration["toolchain"]["tools"][tool],
                "cross={cross}: {entry}"
            );
            // The flag naming the sysroot varies with the platform.
            assert_eq!(
                entry["arguments"].to_string().contains(sysroot_name),
                !configuration["toolchain"]["sysroot"].is_null(),
                "cross={cross}: {entry}"
            );
            assert_eq!(
                metadata["toolchain"]["build_flags_per_package"][&package],
                configuration["build_flags"],
                "cross={cross}: {package}"
            );
        }

        // `tool` builds for the build machine alone: with the feature
        // `app`'s build edge requests, the build machine's compiler,
        // and the environment's flags only when they describe that
        // machine.
        let tool = configuration("tool");
        assert!(!built_for_target.contains("tool"), "{database:#}");
        assert_eq!(tool["features"], serde_json::json!(["fast"]));
        assert_eq!(
            tool["build_flags"]["defines"],
            serde_json::json!(["OFF_RISCV64", "TOOL_CXX_OLD", "TOOL_FAST"])
        );
        assert_eq!(
            tool["build_flags"]["extra_compile_args"],
            if cross {
                serde_json::json!([])
            } else {
                serde_json::json!(["-DFROM_ENV"])
            }
        );
        assert_eq!(tool["toolchain"]["tools"]["cxx"], host.to_str().unwrap());
        assert!(tool["toolchain"]["sysroot"].is_null(), "{tool}");
        tool_host_fingerprints.push(configuration("tool-host")["fingerprint"].clone());
        // `shared` builds in both contexts, differently under
        // `--target`; the reports keep the target's.
        let shared = configuration("shared");
        let for_build_machine = (entries.iter())
            .find(|entry| in_build_context(entry) && package_of(entry) == "shared")
            .unwrap();
        assert_eq!(planned_defines(for_build_machine), ["-DOFF_RISCV64"]);
        assert_eq!(
            shared["build_flags"]["defines"],
            if cross {
                serde_json::json!(["ON_RISCV64"])
            } else {
                serde_json::json!(["OFF_RISCV64"])
            }
        );
        assert!(!shared["toolchain"]["sysroot"].is_null(), "{shared}");
        // `sibling` is unselected: it is not built, and reports its
        // default features and the flags they select.
        assert!(entries.iter().all(|entry| package_of(entry) != "sibling"));
        let sibling = configuration("sibling");
        assert_eq!(sibling["features"], serde_json::json!(["full", "std"]));
        assert_eq!(
            sibling["build_flags"]["defines"],
            serde_json::json!(["SIBLING_STD"])
        );
        assert_eq!(
            metadata["toolchain"]["build_flags_per_package"]["sibling"],
            sibling["build_flags"]
        );

        if !cross {
            // The environment's flags reach both contexts and are
            // announced once.
            for subcommand in ["build", "metadata"] {
                let output = command(subcommand, &["-v"]).output().unwrap();
                let stderr = String::from_utf8(output.stderr).unwrap();
                assert_eq!(stderr.matches("applying CPPFLAGS").count(), 1, "{stderr}");
            }
        }
        if cross {
            // Without the build machine's tools the reports stand, less
            // `tool`'s tools and what their compiler would define.
            let missing = bin.path().join("no-such-compiler");
            let metadata = run_json(command("metadata", &[]).env("HOST_CXX", &missing));
            let tool = &package_in(&metadata, "tool")["configuration"];
            assert_eq!(tool["toolchain"]["tools"], serde_json::json!({}));
            assert_eq!(
                tool["build_flags"]["defines"],
                serde_json::json!(["OFF_RISCV64", "TOOL_FAST"])
            );
            // A package of the target context does not need them at all.
            let output = command("explain", &["build-config", "app"])
                .env("HOST_CXX", &missing)
                .output()
                .unwrap();
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert!(output.status.success(), "{stderr}");
            assert!(!stderr.contains("build machine"), "{stderr}");
        }

        for package in ["app", "tool", "shared", "sibling"] {
            let explained = run_json(&mut command(
                "explain",
                &["--format", "json", "build-config", package],
            ));
            assert_eq!(
                explained["configuration"],
                configuration(package),
                "{package}"
            );
        }
    }
    // `tool-host` builds for the build machine from the same inputs
    // either way: `--target` and its sysroot leave no trace in it.
    assert!(tool_host_fingerprints[0].is_string());
    assert_eq!(tool_host_fingerprints[0], tool_host_fingerprints[1]);
}

/// The build machine's toolchain for a `--target` build is a project
/// choice too: a root manifest cannot run an executable it names by
/// path through it, and `HOST_CXX`, not `--cxx`, overrides it.
#[test]
fn an_untrusted_project_cannot_run_a_build_machine_tool_it_names_by_path() {
    let dir = TempDir::new().unwrap();
    crate::build_dependencies::write_generator_project(dir.path());
    let shim = dir.path().join("app/shim");
    write_executable(&shim, "#!/bin/sh\n: >\"$0.ran\"\n");
    let manifest = dir.path().join("app/cabin.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(
        &manifest,
        format!(
            r"{text}
[toolchain]
cxx = {shim:?}
"
        ),
    )
    .unwrap();
    let bin = TempDir::new().unwrap();
    let fake_gcc = |name: &str, machine: &str| {
        let path = bin.path().join(name);
        write_executable(
            &path,
            &format!(
                "#!/bin/sh\nif [ \"$1\" = -dumpmachine ]; then echo {machine}; else echo 'g++ (GCC) 13.2.0'; fi\n"
            ),
        );
        path
    };
    let gcc = fake_gcc("fake-g++", "riscv64-linux-gnu");
    let ar = fake_tool_with_output(bin.path(), "ar", "GNU ar (GNU Binutils) 2.40\n", "", 0);
    let mut command = cabin();
    command
        .current_dir(dir.path().join("app"))
        .env("CABIN_CONFIG_HOME", bin.path())
        .args(["build", "--target", "riscv64-unknown-linux-gnu", "--cc"])
        .arg(&gcc)
        .arg("--cxx")
        .arg(&gcc)
        .arg("--ar")
        .arg(&ar)
        .env_remove("HOST_CC")
        .env_remove("HOST_CXX")
        .env_remove("HOST_AR");
    command
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "which Cabin runs only for a project you trust",
        ))
        .stderr(predicate::str::contains("`HOST_CXX`"));
    assert!(!dir.path().join("app/shim.ran").exists());
}

/// Apple Clang builds either macOS architecture on any Mac, so these
/// tests cross-build for the architecture the build machine is not.
#[cfg(target_os = "macos")]
mod apple_clang {
    use super::*;

    /// The other macOS architecture: its triple, its `cfg(arch)` name,
    /// and its Mach-O CPU type.
    fn cross() -> (&'static str, &'static str, u32) {
        if std::env::consts::ARCH == "aarch64" {
            ("x86_64-apple-macos13", "x86_64", 0x0100_0007)
        } else {
            ("arm64-apple-macos13", "aarch64", 0x0100_000c)
        }
    }

    fn mach_o_cpu_type(path: &Path) -> u32 {
        let bytes = fs::read(path).unwrap();
        assert_eq!(bytes[..4], [0xcf, 0xfa, 0xed, 0xfe], "{}", path.display());
        u32::from_le_bytes(bytes[4..8].try_into().unwrap())
    }

    /// A C and a C++ executable whose `picked()` comes from a source
    /// the target's architecture selects, plus a C test.
    fn write_project(root: &Path) {
        let root = assert_fs::fixture::ChildPath::new(root);
        root.child("cabin.toml")
            .write_str(
                r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.capp]
type = "executable"
sources = ["src/main.c"]

[target.cxxapp]
type = "executable"
sources = ["src/main.cc"]

[target.smoke]
type = "test"
sources = ["tests/smoke.c"]

[target.'cfg(arch = "x86_64")'.sources]
capp = ["src/x86_64.c"]
cxxapp = ["src/x86_64.c"]

[target.'cfg(arch = "aarch64")'.sources]
capp = ["src/aarch64.c"]
cxxapp = ["src/aarch64.c"]
"#,
            )
            .unwrap();
        root.child("src/main.c")
            .write_str(
                r"#include <stdio.h>
const char *picked(void);
int main(void) { puts(picked()); return 0; }
",
            )
            .unwrap();
        root.child("src/main.cc")
            .write_str(
                r#"#include <cstdio>
extern "C" const char *picked(void);
int main() { std::puts(picked()); }
"#,
            )
            .unwrap();
        for arch in ["x86_64", "aarch64"] {
            root.child(format!("src/{arch}.c"))
                .write_str(&format!(
                    "const char *picked(void) {{ return \"picked-{arch}\"; }}\n"
                ))
                .unwrap();
        }
        root.child("tests/smoke.c")
            .write_str("int main(void) { return 0; }\n")
            .unwrap();
    }

    #[test]
    fn build_target_cross_compiles_c_and_cxx_beside_the_native_build() {
        require_c_and_cxx_build_tools();
        let dir = TempDir::new().unwrap();
        write_project(dir.path());
        let (triple, arch, cpu_type) = cross();
        let host_arch = std::env::consts::ARCH;

        cabin()
            .current_dir(dir.path())
            .args(["build", "--target", triple])
            .assert()
            .success();
        cabin()
            .current_dir(dir.path())
            .arg("build")
            .assert()
            .success();

        let build = dir.path().join("build");
        for exe in ["capp", "cxxapp"] {
            let cross_exe = build
                .join(".targets")
                .join(triple)
                .join("dev/packages/app")
                .join(exe);
            assert_eq!(mach_o_cpu_type(&cross_exe), cpu_type, "{exe}");
            let body = fs::read(&cross_exe).unwrap();
            let picked = format!("picked-{arch}");
            assert!(
                body.windows(picked.len()).any(|w| w == picked.as_bytes()),
                "{exe} must link the {arch} source"
            );

            let native = std::process::Command::new(build.join("dev/packages/app").join(exe))
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&native.stdout).trim(),
                format!("picked-{host_arch}")
            );
        }
    }

    /// The build context's C generator is built for and run on the
    /// build machine, and its output is compiled into a C++ program for
    /// the other architecture.
    #[test]
    fn a_build_machine_generator_feeds_a_cross_build() {
        use crate::build_dependencies::{run_generator, write_generator_project};
        require_c_and_cxx_build_tools();
        let dir = TempDir::new().unwrap();
        write_generator_project(dir.path());
        let app = dir.path().join("app");
        let (triple, _, cpu_type) = cross();

        cabin()
            .current_dir(&app)
            .args(["build", "--target", triple])
            .assert()
            .success();
        let build_root = app.join("build/.targets").join(triple).join("dev");
        let generator = build_root.join("build-machine/packages/gen/gen");
        assert_ne!(mach_o_cpu_type(&generator), cpu_type);
        run_generator(&build_root, dir.path());

        cabin()
            .current_dir(&app)
            .args(["build", "--target", triple, "--features", "generated"])
            .assert()
            .success();
        let program = build_root.join("packages/app/app-generated");
        assert_eq!(mach_o_cpu_type(&program), cpu_type);
        let body = fs::read(&program).unwrap();
        assert!(body.windows(5).any(|w| w == b"HELLO"));
    }

    /// A build script is built for and run on the build machine, is told
    /// the platform it prepares its package for, and what it generates
    /// is compiled for that platform, apart from the native build's.
    #[test]
    fn a_build_script_runs_on_the_build_machine_for_the_target() {
        require_c_and_cxx_build_tools();
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"

[target.app]
type = "executable"
sources = ["src/main.c"]
"#,
            )
            .unwrap();
        dir.child("src/main.c")
            .write_str(
                r#"#include <stdio.h>
#include "arch.h"
int main(void) { puts(PREPARED_FOR); return 0; }
"#,
            )
            .unwrap();
        dir.child("build.c")
            .write_str(
                r##"#include <stdio.h>
#include <stdlib.h>
int main(void) {
    const char *out = getenv("CABIN_OUT_DIR");
    char path[4096];
    FILE *file;
    snprintf(path, sizeof path, "%s/arch.h", out);
    if (!(file = fopen(path, "w"))) return 1;
    fprintf(file, "#define PREPARED_FOR \"prepared-for-%s\"\n", getenv("CABIN_TARGET_ARCH"));
    fclose(file);
    if (!(file = fopen(getenv("CABIN_RESULT_FILE"), "w"))) return 1;
    fprintf(file, "include-dir app %s\n", out);
    return fclose(file) != 0;
}
"##,
            )
            .unwrap();
        let (triple, arch, cpu_type) = cross();

        cabin()
            .current_dir(dir.path())
            .args(["build", "--target", triple])
            .assert()
            .success();
        let profile = dir.path().join("build/.targets").join(triple).join("dev");
        let script = profile.join("build-machine/packages/app/.build-script/target/build");
        assert_ne!(mach_o_cpu_type(&script), cpu_type);
        let program = profile.join("packages/app/app");
        assert_eq!(mach_o_cpu_type(&program), cpu_type);
        let prepared = format!("prepared-for-{arch}");
        let body = fs::read(&program).unwrap();
        assert!(
            body.windows(prepared.len())
                .any(|w| w == prepared.as_bytes())
        );

        cabin()
            .current_dir(dir.path())
            .arg("run")
            .assert()
            .success()
            .stdout(predicate::str::contains(format!(
                "prepared-for-{}",
                std::env::consts::ARCH
            )));
    }

    /// A library a build script supplies is one for the machine the
    /// build is for: the target's under `--target`, the build machine's
    /// without, and the other's is refused before any link.
    #[test]
    fn a_build_script_supplies_a_library_for_the_machine_the_build_is_for() {
        use crate::build_scripts::{build_greet_sdk, write_greet_app};
        require_c_and_cxx_build_tools();
        let dir = TempDir::new().unwrap();
        write_greet_app(dir.path());
        let (triple, arch, cpu_type) = cross();
        build_greet_sdk(dir.path(), "sdk-native", "native", None);
        build_greet_sdk(dir.path(), "sdk-cross", "cross", Some(triple));
        let app = dir.path().join("app");
        let cabin_build = |sdk: &str, target: bool| {
            let mut command = cabin();
            command
                .current_dir(&app)
                .arg("build")
                .env("CABIN_SDK_GREET", dir.path().join(sdk));
            if target {
                command.args(["--target", triple]);
            }
            command.assert()
        };
        let host_arch = std::env::consts::ARCH;

        cabin_build("sdk-cross", true).success();
        let profile = app.join("build/.targets").join(triple).join("dev");
        for program in ["app", "appxx"] {
            let program = profile.join("packages/app").join(program);
            assert_eq!(mach_o_cpu_type(&program), cpu_type);
        }
        for (sdk, target, built, machine) in [
            ("sdk-native", true, host_arch, arch),
            ("sdk-cross", false, arch, host_arch),
        ] {
            let refused = cabin_build(sdk, target).failure();
            let stderr = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
            let phrase =
                format!("libgreet.a` is built for {built}, and this build is for {machine}");
            assert!(
                crate::standard_compat::flat_contains(&stderr, &phrase),
                "{stderr}"
            );
        }
        cabin_build("sdk-native", false).success();
    }

    /// The `build-script-sdk` example in a `--target` build.  The zlib
    /// the program links is the target's: the package's sources compiled
    /// for it, or a system zlib built for it, and one built for the build
    /// machine is refused.  The zlib `app`'s build script links is the
    /// build machine's, and the script runs.
    #[test]
    fn the_sdk_example_links_the_targets_zlib_and_runs_the_build_machines() {
        use crate::sdk_package::{build_sdk, example};
        require_c_and_cxx_build_tools();
        let dir = example();
        let scratch = TempDir::new().unwrap();
        let (triple, arch, cpu_type) = cross();
        let native = build_sdk(scratch.path(), "native", "1.3.1-sdk", None);
        let crossed = build_sdk(scratch.path(), "crossed", "1.3.1-sdk", Some(triple));
        let build = |sdk: Option<&Path>| {
            let mut command = cabin();
            command
                .current_dir(dir.path())
                .args(["build", "-p", "app", "--target", triple]);
            match sdk {
                Some(sdk) => command.env("CABIN_SDK_ZLIB_DIR", sdk),
                None => command.args(["--features", "vendored"]),
            };
            command.assert()
        };
        let profile = dir.path().join("build/.targets").join(triple).join("dev");
        let program = profile.join("packages/app/app");

        // A program holds the version string of the zlib it links, and
        // that of the header it compiled against: the SDK's header
        // names another, so the string searched for is the library's.
        let header = crossed.join("include/zlib.h");
        let text = fs::read_to_string(&header).unwrap();
        assert!(text.contains("1.3.1-sdk"));
        fs::write(&header, text.replace("1.3.1-sdk", "1.3.1-hdr")).unwrap();

        // The system's zlib first, while the build holds no other for
        // the target.
        for (sdk, system) in [(Some(crossed.as_path()), true), (None, false)] {
            build(sdk).success();
            assert_eq!(mach_o_cpu_type(&program), cpu_type);
            let linked = fs::read(&program).unwrap();
            assert_eq!(linked.windows(9).any(|bytes| bytes == b"1.3.1-sdk"), system);
        }
        assert!(profile.join("build-machine/packages/zlib/libz.a").is_file());

        let refused = build(Some(&native)).failure();
        let stderr = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
        let host_arch = std::env::consts::ARCH;
        let phrase = format!("libz.a` is built for {host_arch}, and this build is for {arch}");
        assert!(
            crate::standard_compat::flat_contains(&stderr, &phrase),
            "{stderr}"
        );
    }

    /// A `--target` build asks the pkg-config it is given, the target's,
    /// for a library a build script supplies, and stops when it is given
    /// none: the build machine's knows the build machine's libraries.  A
    /// build dependency's script cannot ask it: its library is the build
    /// machine's.
    #[test]
    fn a_build_script_takes_a_library_from_the_targets_pkg_config() {
        use crate::build_scripts::{
            build_greet_sdk, write_greet_app, write_greet_consumer, write_greet_module,
        };
        use crate::pkg_config::{Fixtures, cabin_with_fake_pkg_config};
        require_c_and_cxx_build_tools();
        let dir = TempDir::new().unwrap();
        write_greet_app(dir.path());
        write_greet_consumer(dir.path());
        let (triple, _, cpu_type) = cross();
        build_greet_sdk(dir.path(), "sdk", "cross", Some(triple));
        let fixtures = Fixtures::new();
        write_greet_module(&fixtures, dir.path(), "sdk", "1.2.3");
        let cabin_build = |package: &str, args: &[&str]| {
            let mut command = cabin_with_fake_pkg_config(&fixtures);
            command
                .current_dir(dir.path().join(package))
                .args(["build", "--target", triple])
                .args(args);
            command.assert()
        };

        let ungiven = |given: Option<(&str, &std::ffi::OsStr)>| {
            let mut command = cabin();
            command.current_dir(dir.path().join("app")).args([
                "build",
                "--target",
                triple,
                "--features",
                "system",
            ]);
            if let Some((key, value)) = given {
                command.env(key, value);
            }
            let refused = command.assert().failure();
            let stderr = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
            crate::standard_compat::flat_contains(&stderr, "need a pkg-config for that platform")
        };
        assert!(ungiven(None));
        // Cabin takes a redirected search path, or a named executable, even
        // one of the default name, for a pkg-config of the target. It does
        // not check that the answers are for the target.
        assert!(!ungiven(Some((
            "PKG_CONFIG_LIBDIR",
            dir.path().as_os_str()
        ))));
        assert!(!ungiven(Some(("CABIN_PKG_CONFIG", "pkg-config".as_ref()))));

        cabin_build("app", &["--features", "system"]).success();
        let built = dir.path().join("app/build/.targets").join(triple);
        assert_eq!(
            mach_o_cpu_type(&built.join("dev/packages/app/app")),
            cpu_type
        );

        let refused = cabin_build("consumer", &[]).failure();
        let stderr = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
        let phrase = "`greet` cannot come from pkg-config for a build dependency";
        assert!(
            crate::standard_compat::flat_contains(&stderr, phrase),
            "{stderr}"
        );
    }

    #[test]
    fn run_target_naming_the_build_machine_runs() {
        require_c_and_cxx_build_tools();
        let dir = TempDir::new().unwrap();
        write_project(dir.path());
        let arch = std::env::consts::ARCH;
        let native = if arch == "aarch64" {
            "arm64-apple-macos13"
        } else {
            "x86_64-apple-macos13"
        };
        cabin()
            .current_dir(dir.path())
            .args(["run", "--target", native, "--bin", "capp"])
            .assert()
            .success()
            .stdout(predicate::str::contains(format!("picked-{arch}")));
    }

    #[test]
    fn run_and_test_build_for_the_target_but_execute_nothing() {
        require_c_and_cxx_build_tools();
        let dir = TempDir::new().unwrap();
        write_project(dir.path());
        let (triple, ..) = cross();

        cabin()
            .current_dir(dir.path())
            .args(["run", "--target", triple, "--bin", "capp"])
            .assert()
            .failure()
            .stdout(predicate::str::contains("picked-").not())
            .stderr(predicate::str::contains(format!(
                "for {triple}, but did not run it"
            )));
        assert!(
            dir.path()
                .join("build/.targets")
                .join(triple)
                .join("dev/packages/app/capp")
                .is_file()
        );

        cabin()
            .current_dir(dir.path())
            .args(["test", "--target", triple])
            .assert()
            .failure()
            .stderr(predicate::str::contains(format!(
                "for {triple}, but ran none"
            )));
    }

    #[test]
    fn run_and_test_hand_target_executables_to_the_configured_runner() {
        require_c_and_cxx_build_tools();
        let dir = TempDir::new().unwrap();
        write_project(dir.path());
        let (triple, ..) = cross();
        // Records its arguments instead of running anything.  It is
        // named relative to `tools/`, where both commands start, while
        // `cabin test` runs each test from the package directory.
        let tools = dir.path().join("tools");
        fs::create_dir(&tools).unwrap();
        let runner = tools.join("runner.sh");
        write_executable(&runner, "#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"$0.log\"\n");
        fs::create_dir(dir.path().join(".cabin")).unwrap();
        fs::write(
            dir.path().join(".cabin/config.toml"),
            format!("[runner]\n\"{triple}\" = [\"./runner.sh\", \"--emulate\"]\n"),
        )
        .unwrap();

        cabin_with_config()
            .current_dir(&tools)
            .args([
                "run",
                "--manifest-path",
                "../cabin.toml",
                "--target",
                triple,
            ])
            .args(["--bin", "capp", "--", "arg"])
            .assert()
            .success()
            .stderr(predicate::str::contains("/tools/runner.sh --emulate /"))
            .stderr(predicate::str::contains(format!(
                "/build/.targets/{triple}/dev/packages/app/capp`"
            )));
        cabin_with_config()
            .current_dir(&tools)
            .args([
                "test",
                "--manifest-path",
                "../cabin.toml",
                "--target",
                triple,
            ])
            .assert()
            .success();

        let log = fs::read_to_string(tools.join("runner.sh.log")).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        let built = format!("/build/.targets/{triple}/dev/packages/app/");
        assert_eq!(lines.len(), 5, "{log}");
        assert_eq!(
            [lines[0], lines[2], lines[3]],
            ["--emulate", "arg", "--emulate"]
        );
        assert!(lines[1].ends_with(&format!("{built}capp")), "{log}");
        assert!(lines[4].ends_with(&format!("{built}smoke")), "{log}");
    }

    #[test]
    fn run_reports_the_signal_that_ended_the_runner() {
        require_c_and_cxx_build_tools();
        let dir = TempDir::new().unwrap();
        write_project(dir.path());
        let (triple, ..) = cross();
        write_executable(&dir.path().join("runner.sh"), "#!/bin/sh\nkill -TERM $$\n");
        fs::create_dir(dir.path().join(".cabin")).unwrap();
        fs::write(
            dir.path().join(".cabin/config.toml"),
            format!("[runner]\n\"{triple}\" = [\"./runner.sh\"]\n"),
        )
        .unwrap();

        // Cabin waited on the runner, so that is the process it names.
        cabin_with_config()
            .current_dir(dir.path())
            .args(["run", "--target", triple, "--bin", "capp"])
            .assert()
            .code(1)
            .stderr(predicate::str::contains(
                "/runner.sh` did not exit normally",
            ))
            .stderr(predicate::str::contains("SIGTERM"));
    }
}

#[cfg(target_os = "linux")]
mod linux_clang {
    use super::*;

    /// ELF `e_machine` of `path` (both machines are little-endian).
    fn elf_machine(path: &Path) -> u16 {
        let bytes = fs::read(path).unwrap();
        assert_eq!(&bytes[..4], b"\x7fELF", "{}", path.display());
        u16::from_le_bytes([bytes[18], bytes[19]])
    }

    fn objects_under(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                objects_under(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "o") {
                out.push(path);
            }
        }
    }

    /// Clang builds a C and C++ library for the other Linux architecture while
    /// the build dependency's generator is built for the build machine.
    #[test]
    fn a_clang_cross_build_keeps_the_build_machine_tool_native() {
        require_c_and_cxx_build_tools();
        require_external_tool("clang");
        require_external_tool("clang++");
        // EM_X86_64 = 62, EM_AARCH64 = 183.
        let (triple, native, foreign) = match std::env::consts::ARCH {
            "x86_64" => ("aarch64-unknown-linux-gnu", 62, 183),
            "aarch64" => ("x86_64-unknown-linux-gnu", 183, 62),
            other => panic!("no cross triple for {other}"),
        };
        let dir = TempDir::new().unwrap();
        let root = assert_fs::fixture::ChildPath::new(dir.path());
        root.child("tools/cabin.toml")
            .write_str(
                r#"[package]
name = "tools"
version = "0.1.0"
c-standard = "c11"

[target.gen]
type = "executable"
sources = ["src/gen.c"]
"#,
            )
            .unwrap();
        root.child("tools/src/gen.c")
            .write_str("int main(void) { return 0; }\n")
            .unwrap();
        root.child("app/cabin.toml")
            .write_str(
                r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[build-dependencies]
tools = { path = "../tools" }

[target.applib]
type = "library"
sources = ["src/lib.c", "src/lib.cc"]
"#,
            )
            .unwrap();
        root.child("app/src/lib.c")
            .write_str("int applib(void) { return 42; }\n")
            .unwrap();
        root.child("app/src/lib.cc")
            .write_str("int applib_cxx() { return 42; }\n")
            .unwrap();
        let app = dir.path().join("app");
        cabin()
            .current_dir(&app)
            .env("CC", "clang")
            .env("CXX", "clang++")
            .args(["build", "--target", triple])
            .assert()
            .success();

        let build_root = app.join("build/.targets").join(triple).join("dev");
        assert_eq!(
            elf_machine(&build_root.join("build-machine/packages/tools/gen")),
            native
        );
        let mut objects = Vec::new();
        objects_under(&build_root.join("packages/app"), &mut objects);
        assert_eq!(objects.len(), 2, "{objects:?}");
        for object in &objects {
            assert_eq!(elf_machine(object), foreign, "{}", object.display());
        }
    }
}
