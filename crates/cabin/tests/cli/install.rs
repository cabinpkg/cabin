use std::io::{BufRead as _, BufReader};
use std::process::{Command as StdCommand, Stdio};

use super::*;

#[cfg(unix)]
#[path = "install_modules.rs"]
mod modules;
#[cfg(windows)]
#[path = "install_msvc_modules.rs"]
mod msvc_modules;

/// `cabin install --path <package> --root <root>`.
fn install(package: &Path, root: &Path) -> Command {
    let mut cmd = cabin();
    cmd.args(["install", "--path"])
        .arg(package)
        .arg("--root")
        .arg(root);
    cmd
}

fn installed(root: &Path, name: &str) -> PathBuf {
    root.join("bin").join(host_exe(name))
}

/// What the program at `path` prints.
fn output_of(path: &Path) -> String {
    let output = StdCommand::new(path).output().unwrap();
    assert!(output.status.success(), "{}: {output:?}", path.display());
    String::from_utf8(output.stdout)
        .unwrap()
        .replace("\r\n", "\n")
}

fn list(root: &Path) -> String {
    let assert = cabin()
        .args(["install", "--list", "--root"])
        .arg(root)
        .assert()
        .success();
    String::from_utf8(assert.get_output().stdout.clone()).unwrap()
}

fn record(root: &Path) -> String {
    fs::read_to_string(root.join(".cabin-install/installs.json")).unwrap()
}

/// A package `name` at `dir`: a C program `one` and a C++ program
/// `two`, each printing its name and `greeting`, and a library.
fn write_tools(dir: &Path, name: &str, version: &str, greeting: &str) {
    let dir = assert_fs::fixture::ChildPath::new(dir);
    dir.child("cabin.toml")
        .write_str(&format!(
            r#"[package]
name = "{name}"
version = "{version}"
c-standard = "c11"
cxx-standard = "c++17"

[target.helper]
type = "library"
sources = ["src/helper.c"]

[target.one]
type = "executable"
sources = ["src/one.c"]

[target.two]
type = "executable"
sources = ["src/two.cc"]
"#
        ))
        .unwrap();
    dir.child("src/helper.c")
        .write_str("int helper(void) { return 0; }\n")
        .unwrap();
    dir.child("src/one.c")
        .write_str(&format!(
            r#"#include <stdio.h>
int main(void) {{
    puts("one {greeting}");
    return 0;
}}
"#
        ))
        .unwrap();
    dir.child("src/two.cc")
        .write_str(&format!(
            r#"#include <cstdio>
int main() {{
    std::puts("two {greeting}");
    return 0;
}}
"#
        ))
        .unwrap();
}

/// Only the user's configuration applies, the package's directory
/// gains nothing, and the programs run once the build is gone: from a
/// root whose path has a space and a non-ASCII letter.
#[test]
fn installed_programs_run_without_their_build() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let tools = dir.child("tools");
    write_tools(tools.path(), "tools", "0.1.0", "v1");
    // Read as configuration, either file fails the command.
    tools.child(".cabin/config.toml").write_str("[").unwrap();
    let caller = dir.child("caller");
    caller.child(".cabin/config.toml").write_str("[").unwrap();
    caller
        .child("cabin.toml")
        .write_str(VALID_MANIFEST)
        .unwrap();
    caller
        .child("cabin.lock")
        .write_str("the caller's\n")
        .unwrap();
    let before = [tools.path(), caller.path()].map(dir_listing);
    let temp = dir.child("temp");
    temp.create_dir_all().unwrap();
    let root = dir.path().join("my tools \u{e9}");

    cabin_with_config()
        .current_dir(caller.path())
        .args(["install", "--path", "../tools", "--root"])
        .arg(&root)
        .env("TMPDIR", temp.path())
        .env("TMP", temp.path())
        .env("TEMP", temp.path())
        .assert()
        .success();

    let left: Vec<String> = dir_listing(temp.path())
        .into_iter()
        .filter(|name| name.starts_with("cabin-install-"))
        .collect();
    assert_eq!(left, Vec::<String>::new(), "the build directory stayed");
    assert_eq!([tools.path(), caller.path()].map(dir_listing), before);
    caller.child("cabin.toml").assert(VALID_MANIFEST);
    caller.child("cabin.lock").assert("the caller's\n");
    assert_eq!(output_of(&installed(&root, "one")), "one v1\n");
    assert_eq!(output_of(&installed(&root, "two")), "two v1\n");
    let listed = list(&root);
    assert!(listed.starts_with("tools v0.1.0 ("), "{listed}");
    let binaries = format!("):\n    {}\n    {}\n", host_exe("one"), host_exe("two"));
    assert!(listed.ends_with(&binaries), "{listed}");
}

/// The `PATH` warning: none while `<root>/bin` is on `PATH`; otherwise
/// what to add, for `--root` and for the default root, as the platform
/// has it.  Cabin itself writes no startup file.
#[test]
fn a_bin_directory_missing_from_path_gets_what_to_add() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let tools = dir.child("tools");
    write_tools(tools.path(), "tools", "0.1.0", "v1");
    let home = dir.child("home");
    home.child(".zshrc").write_str("# mine\n").unwrap();
    home.child(".bashrc").write_str("# mine\n").unwrap();
    let stderr_of = |cmd: &mut Command| {
        let assert = cmd
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env_remove("ZDOTDIR")
            .env_remove("XDG_CONFIG_HOME")
            .assert()
            .success();
        String::from_utf8(assert.get_output().stderr.clone()).unwrap()
    };

    let root = dir.path().join("root");
    let bin = root.join("bin");
    let path_with = |first: &Path| {
        let path = std::env::var_os("PATH").unwrap();
        std::env::join_paths(std::iter::once(first.to_owned()).chain(std::env::split_paths(&path)))
            .unwrap()
    };
    for root in [&root, &tools.path().join("..").join("root")] {
        let on_path = stderr_of(install(tools.path(), root).env("PATH", path_with(&bin)));
        assert!(!on_path.contains("is not in your PATH"), "{on_path}");
    }

    // A relative entry is `bin` only from this directory.
    let custom = stderr_of(
        install(tools.path(), &root)
            .current_dir(&root)
            .env("PATH", path_with(Path::new("bin")))
            .env("SHELL", "bash"),
    );
    let warning = format!("cabin: warning: {} is not in your PATH.\n", bin.display());
    assert!(custom.contains(&warning), "{custom}");
    let default = stderr_of(
        cabin()
            .args(["install", "--path"])
            .arg(tools.path())
            .env("SHELL", "zsh"),
    );
    if cfg!(windows) {
        for stderr in [&custom, &default] {
            assert!(stderr.contains("add it to your user Path"), "{stderr}");
            assert!(!stderr.contains("export"), "{stderr}");
        }
        let default_bin = home.path().join(".cabin").join("bin");
        assert!(
            default.contains(&format!("\n    {}\n", default_bin.display())),
            "{default}"
        );
    } else {
        // How the directory is quoted follows where the temporary
        // directory is; the unit tests pin that.
        assert!(custom.contains("line to ~/.bash"), "{custom}");
        assert!(custom.contains("\n    export PATH=\""), "{custom}");
        assert!(
            default.contains(
                r#"cabin: warning: ~/.cabin/bin is not in your PATH.

To run installed programs from anywhere, add the following
line to ~/.zshrc:

    export PATH="$HOME/.cabin/bin:$PATH"

Then restart your shell.
"#
            ),
            "{default}"
        );
    }

    // Each shell has a variable of its own that moves its file.
    #[cfg(unix)]
    for (shell, variable, moves) in [
        ("zsh", "ZDOTDIR", true),
        ("zsh", "XDG_CONFIG_HOME", false),
        ("fish", "XDG_CONFIG_HOME", true),
        ("fish", "ZDOTDIR", false),
    ] {
        let dots = dir.path().join("dots");
        let file = match (shell, moves) {
            ("zsh", true) => dots.join(".zshrc").display().to_string(),
            ("zsh", false) => "~/.zshrc".to_owned(),
            (_, true) => dots.join("fish/config.fish").display().to_string(),
            (_, false) => "~/.config/fish/config.fish".to_owned(),
        };
        let mut cmd = install(tools.path(), &root);
        cmd.env("HOME", home.path())
            .env("SHELL", shell)
            .env_remove("ZDOTDIR")
            .env_remove("XDG_CONFIG_HOME");
        cmd.env(variable, &dots)
            .assert()
            .success()
            .stderr(predicate::str::contains(file));
        assert!(!dots.exists(), "only the user changes these files");
    }

    home.child(".zshrc").assert("# mine\n");
    home.child(".bashrc").assert("# mine\n");
    for startup_file in [".bash_profile", ".profile", ".zprofile", ".config/fish"] {
        home.child(startup_file).assert(predicate::path::missing());
    }
}

/// Both directories start where the command runs, and the record holds an
/// absolute path of the package.
#[test]
fn relative_directories_start_where_the_command_runs() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let tools = dir.child("\u{fc}ber/tools");
    write_tools(tools.path(), "tools", "0.1.0", "v1");
    let before = dir_listing(tools.path());
    let caller = dir.child("caller");
    caller.create_dir_all().unwrap();
    cabin()
        .current_dir(caller.path())
        .args(["install", "--path", "../\u{fc}ber/tools", "--root", "here"])
        .assert()
        .success();
    let root = caller.path().join("here");
    assert_eq!(output_of(&installed(&root, "one")), "one v1\n");
    assert_eq!(dir_listing(tools.path()), before);
    let packages = cabin_install::Root::new(root).packages().unwrap();
    let cabin_install::Source::Path(source) = &packages[0].source else {
        panic!("{packages:?}");
    };
    assert!(source.is_absolute(), "{source}");
    assert_eq!(
        cabin_fs::canonicalize(source.as_std_path()).unwrap(),
        cabin_fs::canonicalize(tools.path()).unwrap()
    );
}

/// The installed program says where its build script was told to write.
#[cfg(unix)]
#[test]
fn an_install_removes_the_directory_that_it_builds_in() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let package = dir.child("package");
    package
        .child("cabin.toml")
        .write_str(
            r#"[package]
name = "where"
version = "0.1.0"
c-standard = "c11"

[target.where]
type = "executable"
sources = ["main.c"]
"#,
        )
        .unwrap();
    package
        .child("main.c")
        .write_str(
            r#"#include <stdio.h>
extern const char where[];
int main(void) {
    puts(where);
    return 0;
}
"#,
        )
        .unwrap();
    package
        .child("build.c")
        .write_str(
            r#"#include <stdio.h>
#include <stdlib.h>
int main(void) {
    const char *out = getenv("CABIN_OUT_DIR");
    char path[4096];
    FILE *file;
    snprintf(path, sizeof path, "%s/where.c", out);
    if (!(file = fopen(path, "w"))) return 1;
    fputs("extern const char where[];\nconst char where[] = {", file);
    for (const char *c = out; *c; c++) fprintf(file, "(char)%d, ", *c);
    fputs("0};\n", file);
    if (fclose(file) != 0) return 1;
    if (!(file = fopen(getenv("CABIN_RESULT_FILE"), "w"))) return 1;
    fprintf(file, "source where %s\n", path);
    return fclose(file) != 0;
}
"#,
        )
        .unwrap();
    let root = dir.path().join("root");
    install(package.path(), &root).assert().success();
    let built = output_of(&installed(&root, "where"));
    // `<build-dir>/<profile>/packages/where/`, and there what the script
    // writes.
    let mut above = Path::new(built.trim_end()).ancestors();
    let of_package = above.find(|dir| dir.ends_with("packages/where")).unwrap();
    let build_dir = of_package.ancestors().nth(3).unwrap();
    assert!(!build_dir.exists(), "{}", build_dir.display());
}

/// Whoever waits learns for which directory.
#[test]
fn an_install_says_that_it_waits_for_another_one() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let tools = dir.path().join("tools");
    write_tools(&tools, "tools", "0.1.0", "v1");
    let root = dir.path().join("root");
    fs::create_dir_all(root.join(".cabin-install")).unwrap();
    let lock = cabin_fs::open_lock_file(&root.join(".cabin-install/lock")).unwrap();
    lock.lock().unwrap();

    let mut waiting = super::build_gc::std_command(&cabin())
        .args(["install", "--path"])
        .arg(&tools)
        .arg("--root")
        .arg(&root)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = BufReader::new(waiting.stderr.take().unwrap());
    let (line, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for said in stderr.lines().map_while(Result::ok) {
            let _ = line.send(said);
        }
    });
    let shown = root.to_string_lossy();
    let mut said = Vec::new();
    while !said.iter().any(|line: &String| line.contains(&*shown)) {
        // Far more than the build takes.
        let Ok(line) = lines.recv_timeout(std::time::Duration::from_mins(3)) else {
            let _ = waiting.kill();
            panic!("the command does not say what it waits for: {said:?}");
        };
        said.push(line);
    }
    assert!(!root.join("bin").exists());
    assert_eq!(waiting.try_wait().unwrap(), None);

    drop(lock);
    assert!(waiting.wait().unwrap().success());
    assert_eq!(output_of(&installed(&root, "one")), "one v1\n");
}

/// What the record holds is listed with its control characters escaped.
#[test]
fn list_escapes_what_the_record_holds() {
    let root = TempDir::new().unwrap();
    root.child(".cabin-install/installs.json")
        .write_str(
            r#"{
  "version": 1,
  "packages": [
    {
      "name": "tools",
      "version": "0.1.0",
      "source": { "path": "/src/\u001b[2Jtools" },
      "features": [],
      "profile": "release",
      "toolchain": { "compiler": "clang", "version": null },
      "dependencies": [],
      "binaries": [{ "name": "one", "sha256": "" }]
    }
  ]
}
"#,
        )
        .unwrap();
    let listed = list(root.path());
    assert!(!listed.contains('\u{1b}'), "{listed:?}");
    assert!(listed.ends_with("[2Jtools):\n    one\n"), "{listed:?}");
}

fn dir_listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn bin_selects_the_executables_to_install() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let tools = dir.path().join("tools");
    write_tools(&tools, "tools", "0.1.0", "v1");
    let root = dir.path().join("root");

    install(&tools, &root)
        .args(["--bin", "missing"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--bin `missing` was not found in package `tools`",
        ));
    install(&tools, &root)
        .args(["--bin", "helper"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--bin `helper` is a `library` target of package `tools`",
        ));
    let library = dir.child("library");
    library
        .child("cabin.toml")
        .write_str(
            r#"[package]
name = "library"
version = "0.1.0"
c-standard = "c11"

[target.library]
type = "library"
sources = ["src/library.c"]
"#,
        )
        .unwrap();
    library
        .child("src/library.c")
        .write_str("int library(void) { return 0; }\n")
        .unwrap();
    install(library.path(), &root)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "package `library` has no `executable` target to install",
        ));
    cabin()
        .args(["uninstall", "tools", "--root"])
        .arg(&root)
        .assert()
        .failure()
        .stderr(predicate::str::contains("package `tools` is not installed"));
    assert!(!root.exists(), "a refused command made the root");

    install(&tools, &root)
        .args(["--bin", "two", "--bin", "two"])
        .assert()
        .success();
    assert_eq!(dir_listing(&root.join("bin")), [host_exe("two")]);
    cabin()
        .args(["uninstall", "tools", "--root"])
        .arg(&root)
        .assert()
        .success();
    assert_eq!(dir_listing(&root.join("bin")), Vec::<String>::new());
}

/// Without `--bin`, an executable that needs a feature which is not enabled
/// is left out.  Where that leaves none, the error says how to get one.
#[test]
fn only_executables_that_the_enabled_features_allow_are_installed() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let tools = dir.child("tools");
    write_tools(tools.path(), "tools", "0.1.0", "v1");
    let manifest = fs::read_to_string(tools.path().join("cabin.toml")).unwrap();
    let gate = |manifest: &str, target: &str| {
        let table = format!("[target.{target}]\n");
        assert!(manifest.contains(&table));
        manifest.replace(
            &table,
            &format!("{table}required-features = [\"extra-{target}\"]\n"),
        )
    };
    let gated = gate(&manifest, "two") + "\n[features]\nextra-one = []\nextra-two = []\n";
    tools.child("cabin.toml").write_str(&gated).unwrap();
    let root = dir.path().join("root");
    install(tools.path(), &root).assert().success();
    assert_eq!(dir_listing(&root.join("bin")), [host_exe("one")]);
    install(tools.path(), &root)
        .args(["--features", "extra-two"])
        .assert()
        .success();
    let both = ["one", "two"].map(host_exe);
    assert_eq!(dir_listing(&root.join("bin")), both);

    tools
        .child("cabin.toml")
        .write_str(&gate(&gated, "one"))
        .unwrap();
    install(tools.path(), &root).assert().failure().stderr(
        predicate::str::contains("--features extra-one")
            .or(predicate::str::contains("--features extra-two")),
    );
    assert_eq!(dir_listing(&root.join("bin")), both);
}

/// A workspace member installs as its workspace builds it, with the C
/// standard it takes from the workspace root, whatever workspace the
/// command runs from.  The record names the packages the build used:
/// not a dependency no enabled feature asks for.
#[test]
fn a_workspace_member_installs_as_its_workspace_builds_it() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let workspace = dir.child("workspace");
    let library = |name: &str, body: &str| {
        workspace
            .child(format!("{name}/cabin.toml"))
            .write_str(&format!(
                r#"[package]
name = "{name}"
version = "0.1.0"
c-standard = {{ workspace = true }}

[target.{name}]
type = "library"
sources = ["src/{name}.c"]
include-dirs = ["include"]
"#
            ))
            .unwrap();
        workspace
            .child(format!("{name}/include/{name}.h"))
            .write_str(&format!("const char *{name}(void);\n"))
            .unwrap();
        workspace
            .child(format!("{name}/src/{name}.c"))
            .write_str(&format!(
                r#"#include "{name}.h"
const char *{name}(void) {{ return "{body}"; }}
"#
            ))
            .unwrap();
    };
    library("greet", "a member");
    library("unused", "never");
    workspace
        .child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["app", "greet", "unused"]
c-standard = "c11"
"#,
        )
        .unwrap();
    workspace
        .child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = { workspace = true }

[dependencies]
greet = { path = "../greet" }
unused = { path = "../unused", optional = true }

[features]
extra = ["dep:unused"]

[target.app]
type = "executable"
sources = ["src/main.c"]
deps = ["greet"]
"#,
        )
        .unwrap();
    workspace
        .child("app/src/main.c")
        .write_str(
            r#"#include <stdio.h>
#include "greet.h"
int main(void) {
    puts(greet());
    return 0;
}
"#,
        )
        .unwrap();
    let caller = dir.child("caller");
    caller
        .child("cabin.toml")
        .write_str("[workspace]\nmembers = []\n")
        .unwrap();
    let before = dir_listing(workspace.path());
    let root = dir.path().join("root");

    cabin()
        .current_dir(caller.path())
        .args(["install", "--path", "../workspace/app", "--root"])
        .arg(&root)
        .assert()
        .success();
    assert_eq!(output_of(&installed(&root, "app")), "a member\n");
    assert_eq!(dir_listing(workspace.path()), before);
    let record = record(&root);
    assert!(record.contains(r#""name": "greet""#), "{record}");
    assert!(!record.contains("unused"), "{record}");
}

/// The program is built with a source its build script generates, by
/// the generator the package declares: an installed program of the
/// generator's name, first on `PATH`, plays no part.
#[test]
fn a_program_a_build_script_generates_for_installs() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let example = dir.child("example");
    example
        .copy_from(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/build-script-generator"),
            &["**"],
        )
        .unwrap();
    let root = dir.path().join("root");
    let other = dir.child("other-embed");
    other
        .child("cabin.toml")
        .write_str(
            r#"[package]
name = "embed"
version = "9.0.0"
c-standard = "c11"

[target.embed]
type = "executable"
sources = ["src/main.c"]
"#,
        )
        .unwrap();
    other
        .child("src/main.c")
        .write_str("int main(void) { return 1; }\n")
        .unwrap();
    install(other.path(), &root).assert().success();
    let path = std::env::join_paths(
        std::iter::once(root.join("bin"))
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();

    install(&example.path().join("packages/app"), &root)
        .env("PATH", path)
        .assert()
        .success();
    // The embedded file's own line ending is its checkout's.
    assert_eq!(
        output_of(&installed(&root, "app")).trim_end(),
        "Hello from an embedded file"
    );
}

/// An installed program outlives its build directory, so one that
/// would load a shared library its build script made there is not
/// installed, whether it links that library itself or loads a
/// `shared-library` target that does.  A shared library from elsewhere
/// is the system's to find: the program installs, and the record
/// names the library.
#[cfg(unix)]
#[test]
fn a_program_that_loads_a_library_of_its_build_is_not_installed() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    // A shared library, which Cabin links as a program with no `main`.
    dir.child("greet/cabin.toml")
        .write_str(
            r#"[package]
name = "greet"
version = "0.1.0"
c-standard = "c11"

[target.greet]
type = "executable"
sources = ["greet.c"]

[profile]
cflags = ["-fPIC"]
ldflags = ["-shared"]
"#,
        )
        .unwrap();
    dir.child("greet/greet.c")
        .write_str("const char *greet(void) { return \"shared\"; }\n")
        .unwrap();
    cabin()
        .current_dir(dir.path().join("greet"))
        .args(["build", "--build-dir"])
        .arg(dir.path().join("greet-build"))
        .assert()
        .success();
    let sdk = dir.child("sdk");
    fs::create_dir_all(sdk.path().join("lib")).unwrap();
    fs::copy(
        dir.path().join("greet-build/dev/packages/greet/greet"),
        sdk.path().join("lib/libgreet.so"),
    )
    .unwrap();

    let tool = dir.child("tool");
    tool.child("cabin.toml")
        .write_str(
            r#"[package]
name = "tool"
version = "0.1.0"
c-standard = "c11"

[features]
copied = []

[target.greet]
type = "library"
sources = ["greet.c"]

[target.wrap]
type = "shared-library"
sources = ["wrap.c"]
deps = ["greet"]

[target.tool]
type = "executable"
sources = ["main.c"]
deps = ["greet"]

[target.wrapped]
type = "executable"
sources = ["wrapped.c"]
deps = ["wrap"]
"#,
        )
        .unwrap();
    tool.child("greet.c")
        .write_str("const char *greet(void) { return \"bundled\"; }\n")
        .unwrap();
    tool.child("wrap.c")
        .write_str("const char *greet(void);\nconst char *wrap(void) { return greet(); }\n")
        .unwrap();
    tool.child("wrapped.c")
        .write_str(
            r#"#include <stdio.h>
const char *wrap(void);
int main(void) {
    puts(wrap());
    return 0;
}
"#,
        )
        .unwrap();
    tool.child("main.c")
        .write_str(
            r#"#include <stdio.h>
const char *greet(void);
int main(void) {
    puts(greet());
    return 0;
}
"#,
        )
        .unwrap();
    tool.child("build.c")
        .write_str(
            r#"#include <stdio.h>
#include <stdlib.h>

int main(void) {
    char from[4096], to[4096], buffer[4096];
    size_t length;
    FILE *in, *out, *result;
    snprintf(from, sizeof from, "%s/lib/libgreet.so", getenv("CABIN_SDK_GREET"));
    snprintf(to, sizeof to, "%s", from);
    if (getenv("CABIN_FEATURE_COPIED")) {
        /* The library the program links is then one of its build. */
        snprintf(to, sizeof to, "%s/libgreet.so", getenv("CABIN_OUT_DIR"));
        if (!(in = fopen(from, "rb")) || !(out = fopen(to, "wb"))) return 1;
        while ((length = fread(buffer, 1, sizeof buffer, in)) > 0) fwrite(buffer, 1, length, out);
        fclose(in);
        if (fclose(out) != 0) return 1;
    }
    if (!(result = fopen(getenv("CABIN_RESULT_FILE"), "w"))) return 1;
    fprintf(result, "external greet\nlink-file greet %s\n", to);
    return fclose(result) != 0;
}
"#,
        )
        .unwrap();
    let root = dir.path().join("root");
    let install = |features: &[&str]| {
        let mut cmd = install(tool.path(), &root);
        cmd.env("CABIN_SDK_GREET", sdk.path()).args(features);
        cmd.assert()
    };

    for (bin, linked) in [("tool", "`tool` links"), ("wrapped", "`libwrap.")] {
        let refused = install(&["--features", "copied", "--bin", bin]).failure();
        let stderr = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
        assert!(
            crate::standard_compat::flat_contains(&stderr, linked)
                && crate::standard_compat::flat_contains(&stderr, "links the shared library"),
            "{stderr}"
        );
    }
    assert!(!root.join("bin").exists() && !root.join(".cabin-install/installs.json").exists());

    install(&[]).success();
    assert_eq!(output_of(&installed(&root, "tool")), "shared\n");
    assert_eq!(output_of(&installed(&root, "wrapped")), "shared\n");
    let record: serde_json::Value = serde_json::from_str(&record(&root)).unwrap();
    let libraries = record["packages"][0]["runtime-libraries"]
        .as_array()
        .unwrap();
    assert_eq!(libraries.len(), 1, "{record}");
    assert!(
        Path::new(libraries[0].as_str().unwrap()).ends_with("sdk/lib/libgreet.so"),
        "{record}"
    );
}

#[test]
fn installing_again_replaces_and_uninstall_removes() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let tools = dir.path().join("tools");
    let root = dir.path().join("root");
    write_tools(&tools, "tools", "0.1.0", "v1");
    install(&tools, &root).assert().success();

    write_tools(&tools, "tools", "0.2.0", "v2");
    install(&tools, &root)
        .assert()
        .success()
        .stderr(predicate::str::contains("Replacing"));
    assert_eq!(output_of(&installed(&root, "one")), "one v2\n");
    assert!(list(&root).starts_with("tools v0.2.0 ("));

    cabin()
        .args(["uninstall", "tools", "--bin", "one", "--root"])
        .arg(&root)
        .assert()
        .success();
    assert_eq!(dir_listing(&root.join("bin")), [host_exe("two")]);
    cabin()
        .args(["uninstall", "tools", "--root"])
        .arg(&root)
        .assert()
        .success();
    assert_eq!(dir_listing(&root.join("bin")), Vec::<String>::new());
    assert_eq!(list(&root), "");
}

#[test]
fn a_file_in_the_way_stays_unless_forced() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let root = dir.path().join("root");
    let theirs = installed(&root, "hello");
    assert_fs::fixture::ChildPath::new(&theirs)
        .write_str("the user's")
        .unwrap();

    install(dir.path(), &root)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "exists and Cabin did not install it",
        ))
        .stderr(predicate::str::contains("--force"));
    assert_eq!(fs::read_to_string(&theirs).unwrap(), "the user's");

    install(dir.path(), &root).arg("--force").assert().success();
    assert_eq!(output_of(&theirs), "Hello from Cabin\n");
}

#[test]
fn a_failed_build_leaves_the_installation_alone() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let root = dir.path().join("root");
    install(dir.path(), &root).assert().success();
    let before = record(&root);

    dir.child("src/main.cc").write_str("int main( {\n").unwrap();
    install(dir.path(), &root).assert().failure();
    assert_eq!(output_of(&installed(&root, "hello")), "Hello from Cabin\n");
    assert_eq!(record(&root), before);
}

/// `--locked` takes the versions `cabin.lock` names or fails, and no
/// install writes that file.
#[test]
fn locked_needs_a_lockfile_that_still_holds() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let app = dir.path().join("app");
    let index = dir.path().join("index");
    let root = dir.path().join("root");
    write_app_using_fmt(
        dir.path(),
        Some("#include \"fmt.h\"\nint main() { say_hello(); return 0; }\n"),
    );
    // Each entry is one version of `fmt` and its archive's checksum.
    let write_index = |versions: &[(&str, String)]| {
        let entries: Vec<String> = versions
            .iter()
            .map(|(version, hex)| {
                format!(
                    r#""{version}": {{
      "license": "MIT",
      "dependencies": {{}},
      "yanked": false,
      "revision": "{revision}",
      "revisions": {{
        "{revision}": {{
          "checksum": "sha256:{hex}",
          "published-at": "2026-01-01T00:00:00Z",
          "source": {{ "type": "archive", "path": "archives/fmt-{version}.zip", "format": "zip" }}
        }}
      }}
    }}"#,
                    revision = &hex[..16]
                )
            })
            .collect();
        assert_fs::fixture::ChildPath::new(index.join("fmt.json"))
            .write_str(&format!(
                r#"{{ "schema": 1, "name": "fmt", "versions": {{ {} }} }}"#,
                entries.join(",\n")
            ))
            .unwrap();
    };
    let archive_fmt = |version: &str| {
        let manifest = format!(
            r#"[package]
name = "fmt"
version = "{version}"
cxx-standard = "c++17"

[target.fmt]
type = "library"
sources = ["src/fmt.cc"]
include-dirs = ["include"]
"#
        );
        let source = format!(
            r#"#include <iostream>
#include "fmt.h"
void say_hello() {{ std::cout << "fmt {version}\n"; }}
"#
        );
        make_archive(
            &index.join(format!("archives/fmt-{version}.zip")),
            &[
                ("cabin.toml", &manifest),
                ("include/fmt.h", "#pragma once\nvoid say_hello();\n"),
                ("src/fmt.cc", &source),
            ],
        )
    };
    let old = ("10.2.1", archive_fmt("10.2.1"));
    write_index(std::slice::from_ref(&old));
    // The index is the user's configuration: `cabin install` takes no
    // index flag.
    let config = dir.child("config");
    config
        .child("config.toml")
        .write_str(&format!(
            "[registry]\nindex-path = {}\n",
            serde_json::to_string(index.to_str().unwrap()).unwrap()
        ))
        .unwrap();
    let install = || {
        let mut cmd = cabin_with_config();
        cmd.env("CABIN_CONFIG_HOME", config.path())
            .env("CABIN_CACHE_DIR", dir.path().join("cache"))
            .args(["install", "--path"])
            .arg(&app)
            .arg("--root")
            .arg(&root);
        cmd
    };
    let lockfile = app.join("cabin.lock");

    install()
        .arg("--locked")
        .assert()
        .failure()
        .stderr(predicate::str::contains("cabin.lock"));
    install()
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "registry dependencies: 1, without a lockfile",
        ));
    assert!(!lockfile.exists(), "an install wrote the lockfile");
    assert_eq!(output_of(&installed(&root, "app")), "fmt 10.2.1\n");
    assert!(record(&root).contains(r#""locked": false"#));

    let resolve = || {
        cabin_with_config()
            .env("CABIN_CONFIG_HOME", config.path())
            .args(["resolve", "--manifest-path"])
            .arg(app.join("cabin.toml"))
            .assert()
            .success();
    };
    resolve();
    let locked = fs::read_to_string(&lockfile).unwrap();

    // A successful unlocked install still cannot record a missing pin.
    let mut missing = cabin_lockfile::read_lockfile(&lockfile).unwrap();
    missing.packages[0].checksum = None;
    cabin_lockfile::write_lockfile(&lockfile, &missing).unwrap();
    install().assert().success();
    assert_eq!(cabin_lockfile::read_lockfile(&lockfile).unwrap(), missing);
    install()
        .arg("--locked")
        .assert()
        .failure()
        .stderr(predicate::str::contains("no checksum"))
        .stderr(predicate::str::contains("cabin resolve"));
    resolve();
    assert_eq!(fs::read_to_string(&lockfile).unwrap(), locked);

    // A newer version is not taken while the lockfile names an older
    // one, with or without `--locked`.
    write_index(&[old, ("10.9.0", archive_fmt("10.9.0"))]);
    for flags in [&["--locked"][..], &[]] {
        install()
            .args(flags)
            .assert()
            .success()
            .stderr(predicate::str::contains(
                "registry dependencies: 1, 1 at the versions",
            ));
        assert_eq!(output_of(&installed(&root, "app")), "fmt 10.2.1\n");
        assert!(record(&root).contains(r#""locked": true"#));
    }

    // The manifest moves past what the lockfile holds.
    let manifest = fs::read_to_string(app.join("cabin.toml")).unwrap();
    fs::write(
        app.join("cabin.toml"),
        manifest.replace(">=10.0.0 <11.0.0", ">=10.9.0 <11.0.0"),
    )
    .unwrap();
    install().arg("--locked").assert().failure();
    assert_eq!(output_of(&installed(&root, "app")), "fmt 10.2.1\n");
    install().assert().success();
    assert_eq!(output_of(&installed(&root, "app")), "fmt 10.9.0\n");
    assert!(record(&root).contains(r#""locked": false"#));
    assert_eq!(fs::read_to_string(&lockfile).unwrap(), locked);
}

/// A user configuration under `dir` whose registry is `registry`:
/// `index-path = ...` or `index-url = ...`.
fn registry_config(dir: &Path, registry: &str) -> PathBuf {
    assert_fs::fixture::ChildPath::new(dir.join("config.toml"))
        .write_str(&format!("[registry]\n{registry}\n"))
        .unwrap();
    dir.to_owned()
}

/// `cabin` reading the user configuration in `config`, with `cache`
/// as its cache.
fn cabin_configured(config: &Path, cache: &Path) -> Command {
    let mut cmd = cabin_with_config();
    cmd.env("CABIN_CONFIG_HOME", config)
        .env("CABIN_CACHE_DIR", cache);
    cmd
}

/// A published program installs by its name in the registry, and a
/// project builds with the same package as its `[build-dependencies]`
/// generator.  Neither needs the other: the project builds before
/// anything is installed, and each fills a cache of its own.
/// `@<req>` installs the newest version the requirement allows, a
/// request the registry cannot satisfy changes nothing, and an HTTP
/// registry serves as a directory does.
#[test]
fn a_registry_package_installs_by_name_and_generates_for_a_project() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let packages = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/build-script-generator/packages");
    let embed = dir.child("embed");
    embed.copy_from(packages.join("embed"), &["**"]).unwrap();
    let app = dir.child("app");
    app.copy_from(packages.join("app"), &["**"]).unwrap();
    let rewrite = |file: PathBuf, from: &str, to: &str| {
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.contains(from), "{from}");
        fs::write(file, text.replace(from, to)).unwrap();
    };
    rewrite(
        embed.path().join("cabin.toml"),
        r#"name = "embed""#,
        "name = \"acme/embed\"\nlicense = \"MIT\"",
    );
    rewrite(
        app.path().join("cabin.toml"),
        r#"embed = { path = "../embed" }"#,
        r#""acme/embed" = "0.1.0""#,
    );
    let registry = dir.path().join("registry");
    let publish = || {
        cabin()
            .args(["publish", "--no-verify", "--manifest-path"])
            .arg(embed.path().join("cabin.toml"))
            .arg("--registry-dir")
            .arg(&registry)
            .assert()
            .success();
    };
    publish();
    let config = registry_config(
        &dir.path().join("config"),
        &format!(
            "index-path = {}",
            serde_json::to_string(registry.to_str().unwrap()).unwrap()
        ),
    );
    let root = dir.path().join("root");

    cabin_configured(&config, &dir.path().join("project-cache"))
        .current_dir(app.path())
        .arg("run")
        .assert()
        .success()
        .stdout(predicate::str::contains("Hello from an embedded file"));

    let install = |spec: &str| {
        let mut cmd = cabin_configured(&config, &dir.path().join("install-cache"));
        cmd.args(["install", spec, "--root"]).arg(&root);
        cmd
    };
    // What the installed generator makes of the project's file.
    let generated = |root: &Path| {
        let output = StdCommand::new(installed(root, "embed"))
            .arg(app.path().join("assets/banner.txt"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    install("acme/embed").assert().success();
    assert!(generated(&root).starts_with("static const unsigned char embedded[]"));
    assert!(!generated(&root).contains("0.2.0"));

    rewrite(embed.path().join("cabin.toml"), "0.1.0", "0.2.0");
    rewrite(
        embed.path().join("src/main.c"),
        r#"puts("0};");"#,
        r#"puts("0}; // 0.2.0");"#,
    );
    publish();
    install("acme/embed").assert().success();
    assert!(generated(&root).contains("0.2.0"));
    let listed = list(&root);
    assert!(listed.starts_with("acme/embed v0.2.0 (sha256:"), "{listed}");

    install("acme/embed@0.1")
        .arg("--offline")
        .assert()
        .success();
    for (spec, message) in [
        ("acme/embed@0.3", r#"no version of "acme/embed" satisfies"#),
        ("acme/none", r#"package "acme/none" was not found"#),
        ("acme/embed@new", "invalid version requirement `new`"),
        ("embed", "`embed` is a bare name"),
    ] {
        install(spec)
            .assert()
            .failure()
            .stderr(predicate::str::contains(message));
    }
    assert!(!generated(&root).contains("0.2.0"));
    let listed = list(&root);
    assert!(listed.starts_with("acme/embed v0.1.0 (sha256:"), "{listed}");
    let record = record(&root);
    assert!(record.contains(r#""registry""#), "{record}");

    // A package's own profiles have no effect when it is a dependency, so
    // the project still builds.  An install refuses the package, since
    // ignoring the profiles would drop them silently.
    rewrite(embed.path().join("cabin.toml"), "0.2.0", "0.3.0");
    rewrite(
        embed.path().join("cabin.toml"),
        "[target.embed]",
        "[profile.release]\nopt-level = 1\n\n[target.embed]",
    );
    publish();
    rewrite(
        app.path().join("cabin.toml"),
        r#""acme/embed" = "0.1.0""#,
        r#""acme/embed" = "0.3.0""#,
    );
    cabin_configured(&config, &dir.path().join("project-cache"))
        .current_dir(app.path())
        .arg("run")
        .assert()
        .success()
        .stdout(predicate::str::contains("Hello from an embedded file"));
    install("acme/embed@0.3")
        .assert()
        .failure()
        .stderr(predicate::str::contains("`[profile.*]`"));

    let server = super::sparse_http::TestServer::serve(registry);
    let config = registry_config(
        &dir.path().join("http-config"),
        &format!("index-url = \"{}\"", server.url()),
    );
    let root = dir.path().join("http-root");
    cabin_configured(&config, &dir.path().join("http-cache"))
        .args(["install", "acme/embed@0.3", "--profile", "fast", "--root"])
        .arg(&root)
        .assert()
        .failure()
        .stderr(predicate::str::contains("the profile `dev` or `release`"));
    assert!(server.requests().is_empty());
    cabin_configured(&config, &dir.path().join("http-cache"))
        .args(["install", "acme/embed@0.2", "--root"])
        .arg(&root)
        .assert()
        .success();
    assert!(generated(&root).contains("0.2.0"));
}

/// A registry package is built with the features asked for, by the
/// build script its index entry declares: only the script defines what
/// the program prints.
#[test]
fn a_registry_packages_features_and_build_script_apply() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let say = dir.child("say");
    say.child("cabin.toml")
        .write_str(
            r#"[package]
name = "acme/say"
version = "1.0.0"
license = "MIT"
c-standard = "c11"

[features]
default = ["loud"]
loud = []
twice = []

[target.say]
type = "executable"
sources = ["src/main.c"]
"#,
        )
        .unwrap();
    say.child("build.c")
        .write_str(
            r#"#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <stdlib.h>
int main(void) {
    FILE *file = fopen(getenv("CABIN_RESULT_FILE"), "w");
    if (!file) return 1;
    fprintf(file, "define say LOUD=%d\n", getenv("CABIN_FEATURE_LOUD") != NULL);
    fprintf(file, "define say TWICE=%d\n", getenv("CABIN_FEATURE_TWICE") != NULL);
    return fclose(file) != 0;
}
"#,
        )
        .unwrap();
    say.child("src/main.c")
        .write_str(
            r#"#include <stdio.h>
int main(void) {
    printf("%s%s\n", LOUD ? "HELLO" : "hello", TWICE ? " again" : "");
    return 0;
}
"#,
        )
        .unwrap();
    let registry = dir.path().join("registry");
    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(say.path().join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .success();
    let config = registry_config(
        &dir.path().join("config"),
        &format!(
            "index-path = {}",
            serde_json::to_string(registry.to_str().unwrap()).unwrap()
        ),
    );
    let root = dir.path().join("root");
    let install = |flags: &[&str]| {
        cabin_configured(&config, &dir.path().join("cache"))
            .args(["install", "acme/say", "--root"])
            .arg(&root)
            .args(flags)
            .assert()
            .success();
        output_of(&installed(&root, "say"))
    };

    assert_eq!(install(&[]), "HELLO\n");
    assert_eq!(install(&["--no-default-features"]), "hello\n");
    assert_eq!(
        install(&["--no-default-features", "--features", "twice"]),
        "hello again\n"
    );
    let record = record(&root);
    assert!(record.contains(r#""twice""#), "{record}");
    assert!(!record.contains(r#""loud""#), "{record}");

    cabin()
        .args(["uninstall", "acme/say", "--root"])
        .arg(&root)
        .assert()
        .success();
    assert!(!installed(&root, "say").exists());
}

#[test]
fn two_installs_at_once_both_land() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("root");
    let commands: Vec<Command> = [("first", "one"), ("second", "two")]
        .into_iter()
        .map(|(name, bin)| {
            let package = dir.path().join(name);
            write_tools(&package, name, "0.1.0", name);
            let mut cmd = install(&package, &root);
            cmd.args(["--bin", bin]);
            cmd
        })
        .collect();
    std::thread::scope(|scope| {
        for mut cmd in commands {
            scope.spawn(move || cmd.assert().success());
        }
    });
    let listed = list(&root);
    assert!(listed.contains("first v0.1.0 ("), "{listed}");
    assert!(listed.contains("second v0.1.0 ("), "{listed}");
}

/// Windows refuses to overwrite or delete a running program's file;
/// Cabin moves it aside.
#[test]
fn a_running_program_is_replaced() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("root");
    let write = |greeting: &str| {
        dir.child("cabin.toml")
            .write_str(
                r#"[package]
name = "waiter"
version = "0.1.0"
c-standard = "c11"

[target.waiter]
type = "executable"
sources = ["src/main.c"]
"#,
            )
            .unwrap();
        dir.child("src/main.c")
            .write_str(&format!(
                r#"#include <stdio.h>
int main(void) {{
    puts("{greeting}");
    fflush(stdout);
    return getchar() == EOF ? 0 : 1;
}}
"#
            ))
            .unwrap();
    };
    // Start the installed program and wait for its first line.
    let start = || {
        let mut child = StdCommand::new(installed(&root, "waiter"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        (child, line)
    };
    write("first");
    install(dir.path(), &root).assert().success();
    let (mut running, line) = start();
    assert_eq!(line.trim_end(), "first");

    write("second");
    install(dir.path(), &root).assert().success();
    let (mut replaced, line) = start();
    assert_eq!(line.trim_end(), "second");
    for child in [&mut running, &mut replaced] {
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
    }

    // Windows may hold an exited program's file a moment longer, so
    // when the file moved aside is deleted is not this test's to say.
    cabin()
        .args(["uninstall", "waiter", "--root"])
        .arg(&root)
        .assert()
        .success();
    assert_eq!(dir_listing(&root.join("bin")), Vec::<String>::new());
}

/// The file a `library` target named `name` builds.
fn host_archive(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.lib")
    } else {
        format!("lib{name}.a")
    }
}

/// Packages `base` and `greet` in `dir`: the library `greet:greet`
/// with a private dependency, `greet:detail`, written in C++, and a
/// public one, `base:base`; the header-only `greet:wrap` over it; and
/// the program `greet:tool`.
fn write_greet(dir: &TempDir) -> assert_fs::fixture::ChildPath {
    let base = dir.child("base");
    base.child("cabin.toml")
        .write_str(
            r#"[package]
name = "base"
version = "0.1.0"
c-standard = "c11"

[target.base]
type = "library"
sources = ["src/base.c"]
include-dirs = ["include"]
"#,
        )
        .unwrap();
    base.child("include/base/base.h")
        .write_str("int base(void);\n")
        .unwrap();
    base.child("src/base.c")
        .write_str("#include <base/base.h>\nint base(void) { return 40; }\n")
        .unwrap();
    let greet = dir.child("greet");
    greet
        .child("cabin.toml")
        .write_str(
            r#"[package]
name = "greet"
version = "0.2.0"
c-standard = "c11"
cxx-standard = "c++17"

[dependencies]
base = { path = "../base" }

[target.detail]
type = "library"
sources = ["detail/detail.cc"]
include-dirs = ["detail"]
interface-c-standard = "c99"

[target.greet]
type = "library"
sources = ["greet.c"]
include-dirs = ["api"]
interface-cxx-standard = "c++20"
interface-defines = ["GREET_OFFSET=2", "GREET_NAME=\"gr eet\""]
deps = ["detail", { name = "base:base", public = true }]

[target.wrap]
type = "header-only"
include-dirs = ["api"]
interface-c-standard = "c99"
deps = [{ name = "greet", public = true }]

[target.tool]
type = "executable"
sources = ["tool.c"]
deps = ["greet"]
"#,
        )
        .unwrap();
    greet
        .child("detail/detail.h")
        .write_str("#ifdef __cplusplus\nextern \"C\"\n#endif\nint detail(void);\n")
        .unwrap();
    greet
        .child("detail/detail.cc")
        .write_str(
            // A throw needs the C++ runtime at the link of a program.
            r#"#include <detail.h>
#include <stdexcept>
#include <string>
int detail(void) {
  try {
    throw std::runtime_error("ab");
  } catch (const std::exception& e) {
    return static_cast<int>(std::string(e.what()).size());
  }
}
"#,
        )
        .unwrap();
    greet
        .child("api/greet.h")
        .write_str("#include <base/base.h>\nint greet(void);\n")
        .unwrap();
    greet
        .child("greet.c")
        .write_str("#include <detail.h>\n#include <greet.h>\nint greet(void) { return base() - detail(); }\n")
        .unwrap();
    greet
        .child("tool.c")
        .write_str(
            "#include <greet.h>\nint main(void) { return greet() + GREET_OFFSET == 40 ? 0 : 1; }\n",
        )
        .unwrap();
    greet
}

/// `--lib` installs what a build outside Cabin needs to use the
/// library: its archive and those of every library it links, and the
/// headers its dependents see, which a private dependency's are not.
#[test]
fn a_library_installs_with_its_headers_and_the_libraries_it_links() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let greet = write_greet(&dir);
    let root = dir.path().join("root");

    install(greet.path(), &root)
        .args(["--lib", "tool"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--lib `tool` is a `executable` target of package `greet`",
        ));
    install(greet.path(), &root)
        .args(["--lib", "missing"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("missing"))
        .stderr(predicate::str::contains("greet"));
    // Its dependency is no package of a registry.
    install(greet.path(), &root)
        .args(["--lib", "greet"])
        .assert()
        .success()
        .stderr(
            predicate::str::contains("registry dependencies: 0")
                .or(predicate::str::contains("registry dependencies").not()),
        );
    let mut lib = [
        host_archive("base"),
        host_archive("detail"),
        host_archive("greet"),
        "cmake".to_owned(),
        "pkgconfig".to_owned(),
    ];
    lib.sort();
    assert_eq!(dir_listing(&root.join("lib")), lib);
    assert_eq!(dir_listing(&root.join("include")), ["base", "greet.h"]);
    assert_eq!(dir_listing(&root.join("include/base")), ["base.h"]);
    assert!(!root.join("bin").exists(), "no `--bin` named the program");
    let listed = list(&root);
    assert!(
        listed.contains(&format!("    lib/{}\n", host_archive("greet"))),
        "{listed}"
    );
    assert!(!listed.contains("greet.h"), "{listed}");

    // With `--bin`, the program as well; then nothing is left.
    install(greet.path(), &root)
        .args(["--lib", "greet", "--bin", "tool"])
        .assert()
        .success();
    assert_eq!(dir_listing(&root.join("bin")), [host_exe("tool")]);
    cabin()
        .args(["uninstall", "greet", "--root"])
        .arg(&root)
        .assert()
        .success();
    // The root keeps its own directories, and no other.
    for kept in ["bin", "include", "lib"] {
        assert_eq!(dir_listing(&root.join(kept)), Vec::<String>::new());
    }
}

/// The exports of both may be written in another order.
#[test]
fn the_order_and_repetition_of_libraries_do_not_change_what_is_installed() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let greet = write_greet(&dir);
    let [one, other] = [&["greet", "wrap"][..], &["wrap", "greet", "wrap"]].map(|libraries| {
        let root = dir.path().join(format!("root{}", libraries.len()));
        let mut cmd = install(greet.path(), &root);
        for library in libraries {
            cmd.args(["--lib", library]);
        }
        cmd.assert().success();
        let mut files = super::registry_revisions::tree(&root);
        files.retain(|file, _| !file.starts_with(".cabin-install"));
        let files = files.into_iter().map(|(file, bytes)| {
            let export = file
                .extension()
                .is_some_and(|ext| ext == "cmake" || ext == "pc");
            let text = String::from_utf8_lossy(&bytes);
            let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
            lines.sort();
            (file, export.then_some(lines))
        });
        files.collect::<std::collections::BTreeMap<_, _>>()
    });
    for name in ["greet.h", "greet.pc", "greet-wrap.pc"] {
        assert!(
            one.keys().any(|file| file.ends_with(name)),
            "{name}: {one:?}"
        );
    }
    assert_eq!(one, other);
}

/// CMake takes an installed pre-release for older than the release of
/// its numbers, as Cabin does, at either end of a requested range.
#[test]
fn cmake_finds_a_pre_release_below_the_release_it_names() {
    require_c_and_cxx_build_tools();
    if !command_exists("cmake") {
        eprintln!("skipping: cmake is not on PATH");
        return;
    }
    let dir = TempDir::new().unwrap();
    let pre = dir.child("pre");
    pre.child("cabin.toml")
        .write_str(
            r#"[package]
name = "pre"
version = "1.2.3-rc.1"

[target.pre]
type = "header-only"
include-dirs = ["include"]
interface-c-standard = "c99"
"#,
        )
        .unwrap();
    pre.child("include/pre.h")
        .write_str("#define PRE 1\n")
        .unwrap();
    let root = dir.path().join("root");
    install(pre.path(), &root)
        .args(["--lib", "pre"])
        .assert()
        .success();
    let version = root.join("lib/cmake/pre/preConfigVersion.cmake");
    let found = |installed: &Path, requested: &str| {
        let (min, max, range_max) = match requested.split_once("...") {
            Some((min, max)) => match max.strip_prefix('<') {
                Some(max) => (min, max, "EXCLUDE"),
                None => (min, max, "INCLUDE"),
            },
            None => (requested, "", ""),
        };
        let script = dir.path().join("find.cmake");
        fs::write(
            &script,
            format!(
                r#"set(PACKAGE_FIND_VERSION {min})
string(REGEX MATCH "^[0-9]+" PACKAGE_FIND_VERSION_MAJOR {min})
set(PACKAGE_FIND_VERSION_RANGE "{range}")
set(PACKAGE_FIND_VERSION_MAX "{max}")
set(PACKAGE_FIND_VERSION_RANGE_MAX "{range_max}")
include("{}")
message("${{PACKAGE_VERSION_COMPATIBLE}}")
"#,
                installed.display().to_string().replace('\\', "/"),
                range = if max.is_empty() { "" } else { requested },
            ),
        )
        .unwrap();
        let out = StdCommand::new("cmake")
            .arg("-P")
            .arg(&script)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stderr).unwrap().trim() == "TRUE"
    };
    assert!(found(&version, "1.0...<1.2.3"));
    assert!(found(&version, "1.0...1.2.3"));
    assert!(!found(&version, "1.0...<1.2.2"));
    assert!(!found(&version, "1.2.3"));
}

/// A build that does not use Cabin finds an installed library through
/// the CMake package and the pkg-config file written with it, from
/// wherever the root was moved, and gets its headers, its defines,
/// and every library a link with it needs.
#[test]
fn an_installed_library_is_found_by_cmake_and_pkg_config_where_it_is_moved() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let greet = write_greet(&dir);
    install(greet.path(), &dir.path().join("root"))
        .args(["--lib", "greet", "--lib", "wrap"])
        .assert()
        .success();
    let root = dir.path().join("moved");
    fs::rename(dir.path().join("root"), &root).unwrap();
    fs::remove_dir_all(greet.path()).unwrap();
    let consumer = dir.child("consumer");
    consumer
        .child("main.c")
        .write_str(
            "#include <greet.h>\n#include <stdio.h>\nint main(void) { printf(\"%d %s\\n\", greet() + GREET_OFFSET, GREET_NAME); return 0; }\n",
        )
        .unwrap();

    if command_exists("cmake") && (cfg!(not(windows)) || command_exists("cl")) {
        consumer
            .child("main.cc")
            .write_str(
                r#"extern "C" {
#include <greet.h>
}
#ifdef _MSVC_LANG
static_assert(_MSVC_LANG > 201703L);
#else
static_assert(__cplusplus > 201703L);
#endif
int main() { return greet() + GREET_OFFSET != 40; }
"#,
            )
            .unwrap();
        // As Cabin compiled the library: with the static C runtime.
        consumer
            .child("CMakeLists.txt")
            .write_str(
                r#"cmake_minimum_required(VERSION 3.19)
project(consumer C CXX)
set(CMAKE_MSVC_RUNTIME_LIBRARY "MultiThreaded")
find_package(greet 0.1...0.1.9 QUIET)
if(greet_FOUND)
  message(FATAL_ERROR "0.2.0 is past 0.1...0.1.9")
endif()
find_package(greet 0.2 CONFIG REQUIRED)
add_executable(app main.c)
target_link_libraries(app PRIVATE greet::greet)
add_executable(wrapped main.c)
target_link_libraries(wrapped PRIVATE greet::wrap)
add_executable(cxx main.cc)
set_target_properties(cxx PROPERTIES CXX_STANDARD 17 CXX_STANDARD_REQUIRED YES)
target_link_libraries(cxx PRIVATE greet::greet)
# A compiler defaulting to C++20 could otherwise hide a missing requirement.
get_target_property(features greet::greet INTERFACE_COMPILE_FEATURES)
if(NOT "cxx_std_20" IN_LIST features)
  message(FATAL_ERROR "greet::greet does not require C++20")
endif()
"#,
            )
            .unwrap();
        let configure = |source: &Path, build: &Path| {
            StdCommand::new("cmake")
                .args(["-G", "Ninja", "-DCMAKE_BUILD_TYPE=Release", "-S"])
                .arg(source)
                .arg("-B")
                .arg(build)
                .arg(format!("-DCMAKE_PREFIX_PATH={}", root.display()))
                .output()
                .unwrap()
        };
        let build = dir.path().join("cmake-build");
        let configured = configure(consumer.path(), &build);
        assert!(configured.status.success(), "{configured:?}");
        let compiled = StdCommand::new("cmake")
            .arg("--build")
            .arg(&build)
            .output()
            .unwrap();
        assert!(compiled.status.success(), "{compiled:?}");
        assert_eq!(output_of(&build.join(host_exe("app"))), "40 gr eet\n");
        assert_eq!(output_of(&build.join(host_exe("wrapped"))), "40 gr eet\n");
        assert_eq!(output_of(&build.join(host_exe("cxx"))), "");

        let c_only = dir.child("c-only");
        c_only
            .child("CMakeLists.txt")
            .write_str(
                r"cmake_minimum_required(VERSION 3.19)
project(consumer C)
find_package(greet 0.2 CONFIG REQUIRED)
",
            )
            .unwrap();
        let refused = configure(c_only.path(), &dir.path().join("c-only-build"));
        assert!(!refused.status.success(), "{refused:?}");
        let error = String::from_utf8_lossy(&refused.stderr)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            error.contains(
                "greet links C++ code: name CXX in project() or call enable_language(CXX)"
            ),
            "{error}"
        );
    } else {
        eprintln!("skipping the CMake consumer: cmake, or its compiler, is not on PATH");
    }

    #[cfg(unix)]
    if command_exists("pkg-config") && command_exists("c++") {
        // What a static link needs, which every link with an archive is.
        let flags = StdCommand::new("pkg-config")
            .args(["--static", "--cflags", "--libs", "greet"])
            .env("PKG_CONFIG_PATH", root.join("lib/pkgconfig"))
            .output()
            .unwrap();
        assert!(flags.status.success(), "{flags:?}");
        let app = dir.path().join("pc-app");
        // The flags are written for a shell, and a C++ library is
        // among them.
        let compiled = StdCommand::new("sh")
            .arg("-c")
            .arg(format!(
                "c++ -x c main.c -x none {} -o \"$APP\"",
                String::from_utf8(flags.stdout).unwrap().trim()
            ))
            .env("APP", &app)
            .current_dir(consumer.path())
            .output()
            .unwrap();
        assert!(compiled.status.success(), "{compiled:?}");
        assert_eq!(output_of(&app), "40 gr eet\n");
    } else {
        eprintln!("skipping the pkg-config consumer: pkg-config or c++ is not on PATH");
    }
}

/// `cabin_install::Error::Io` shows the OS error once, not once in the
/// wrapper and again as its source.
#[test]
fn install_io_errors_show_each_cause_once() {
    let root = TempDir::new().unwrap();
    // A directory where the record belongs fails its read on every platform.
    fs::create_dir_all(root.path().join(".cabin-install/installs.json")).unwrap();
    let assertion = cabin()
        .args(["install", "--list", "--root"])
        .arg(root.path())
        .assert()
        .failure()
        .stdout("");
    let stderr = stderr_with_wrapping_joined(&assertion);
    assert_eq!(stderr.matches("(oserror").count(), 1, "{stderr}");
}
