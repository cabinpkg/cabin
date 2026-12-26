//! `import std;` with `cl.exe` and Microsoft's STL.
use std::fmt::Write as _;

use super::cxx_modules::{module_cabin, msvc_at_least, msvc_modules, write};
use super::*;

// The warning flags also turn the compiler's report of a module built with
// incompatible settings into an error.
const MANIFEST: &str = r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++20"

[profile]
cxxflags = ["/W4", "/WX"]

[target.app]
type = "executable"
sources = ["main.cc", "wide.cc"]
deps = ["numbers", "older"]
import-std = true

[target.app.instruction-sets]
"wide.cc" = ["avx2"]

[target.numbers]
type = "library"
sources = ["numbers.ixx", "reader.cc"]
include-dirs = ["include"]
defines = ["NUMBERS=21"]
import-std = true

[target.older]
type = "library"
sources = ["older.cc"]
cxx-standard = "c++17"
"#;

const MAIN: &str = r#"import std;
import numbers;
int read_number();
int wide();
std::string older();
int main() {
    std::vector<int> values{number(), read_number(), wide()};
    std::cout << older() << std::accumulate(values.begin(), values.end(), 0) << '\n';
}
"#;

#[test]
fn msvc_builds_the_installed_standard_module() {
    if !msvc_modules(38) {
        eprintln!("skipping: no MSVC toolset of Visual Studio 2022 17.8 or later");
        return;
    }
    require_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    // Too long for a Windows command line. The module's own compile gets
    // the macros with reserved names too.
    let mut long = String::new();
    for i in 0..400 {
        let _ = write!(long, ", \"/D_LONG_{i}={}\"", "x".repeat(90));
    }
    let manifest = MANIFEST.replace(", \"/WX\"", &format!(", \"/WX\"{long}"));
    assert_ne!(manifest, MANIFEST);
    write(dir, "cabin.toml", &manifest);
    write(dir, "main.cc", MAIN);
    write(
        dir,
        "wide.cc",
        "import std.compat;\nint wide() { return std::max(::abs(0), 0); }\n",
    );
    write(
        dir,
        "older.cc",
        "#include <string>\nstd::string older() { return \"sum \"; }\n",
    );
    write(
        dir,
        "include/numbers.h",
        "inline int stored() { return NUMBERS; }\n",
    );
    let numbers = r#"module;
#include "numbers.h"
export module numbers;
import std;
export API int number() { return std::vector<int>{stored()}.front(); }
"#;
    let reader = "import numbers;\nAPI int read_number() { return number(); }\n";
    write(dir, "numbers.ixx", &numbers.replace("API ", ""));
    write(dir, "reader.cc", &reader.replace("API ", ""));
    let app = |args: &[&str]| module_cabin("cl").current_dir(dir).args(args).assert();
    let prints = |args: &[&str], sum: i32| {
        let line = format!("sum {sum}");
        app(args)
            .success()
            .stdout(predicate::function(move |out: &str| {
                out.lines().last() == Some(line.as_str())
            }));
    };
    let idle = |command: &str| {
        app(&["-v", command])
            .success()
            .stderr(predicate::str::contains("ninja: no work to do."));
    };

    prints(&["run"], 42);
    idle("build");
    let ninja = std::fs::read_to_string(dir.join("build/dev/build.ninja")).unwrap();
    assert_eq!(ninja.matches("std.obj: cxx_compile ").count(), 1);
    let link = ninja
        .lines()
        .find(|line| line.contains(": link_executable "))
        .unwrap();
    assert_eq!(link.matches("std.obj").count(), 1, "{link}");
    write(dir, "main.cc", &MAIN.replace("{number(),", "{1, number(),"));
    prints(&["run"], 43);
    prints(&["run", "--release"], 43);

    app(&["check"]).success();
    idle("check");
    write(
        dir,
        "main.cc",
        "import std;\nstd::vector<int> v = undeclared_symbol;\n",
    );
    app(&["check"])
        .failure()
        .stderr(predicate::str::contains("undeclared_symbol"));
    write(dir, "main.cc", MAIN);

    // `cl.exe` builds the module, but clang-tidy cannot read it.
    let tidy = app(&["tidy"]).failure();
    let stderr = stderr_with_wrapping_joined(&tidy);
    let reason = "clang-tidy cannot read MSVC compiled module interfaces";
    assert!(stderr.contains(&reason.replace(' ', "")), "{stderr}");

    installed_library_links();

    if msvc_modules(44) {
        write(
            dir,
            "two.hpp",
            "#pragma once\ninline int two() { return 2; }\n",
        );
        let units = "[target.app.header-units]\n\"main.cc\" = [\"two.hpp\", \"@system/vector\"]\n";
        write(dir, "cabin.toml", &format!("{manifest}\n{units}"));
        let main = MAIN.replace("{number(),", "{two(), number(),");
        let imports = "import \"two.hpp\";\nimport <vector>;\n";
        write(dir, "main.cc", &format!("{imports}{main}"));
        prints(&["run"], 44);
        write(dir, "main.cc", MAIN);
    }

    // The program and the DLL both use the module.
    let shared = manifest.replacen("\"library\"", "\"shared-library\"", 1);
    write(dir, "cabin.toml", &shared);
    let exported = "__declspec(dllexport) ";
    write(dir, "numbers.ixx", &numbers.replace("API ", exported));
    write(dir, "reader.cc", &reader.replace("API ", exported));
    prints(&["run"], 42);

    let different = manifest.replace("\"NUMBERS=21\"", "\"NUMBERS=21\", \"_DIFFERENT\"");
    write(dir, "cabin.toml", &different);
    app(&["build"])
        .failure()
        .stderr(predicate::str::contains("incompatible `std` modules"));

    // An older `cl.exe` would only warn about the flag and compile as C++14.
    write(dir, "cabin.toml", &MANIFEST.replace("c++20", "c++23"));
    if msvc_at_least(52) {
        let println = MAIN.replace(
            "int main() {",
            "int main() { std::println(\"C++{}\", __cplusplus);",
        );
        write(dir, "main.cc", &println);
        prints(&["run"], 42);
        app(&["run"])
            .success()
            .stdout(predicate::str::contains("C++202302"));
    } else {
        let refused = app(&["build"]).failure();
        let stderr = stderr_with_wrapping_joined(&refused);
        assert!(stderr.contains("c++23"), "{stderr}");
    }
}

// A program that uses no modules links an installed library together with
// the archive that holds the library's `std`.
fn installed_library_links() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let package = |name: &str, target: &str| {
        format!(
            r#"[package]
name = "{name}"
version = "0.1.0"
cxx-standard = "c++20"

[target.{name}]
{target}
"#
        )
    };
    let library = "type = \"library\"\nsources = [\"values.cc\"]\nimport-std = true";
    write(dir, "values/cabin.toml", &package("values", library));
    write(
        dir,
        "values/values.cc",
        "import std.compat;\nint value() { return std::vector<int>{::abs(-42)}.front(); }\n",
    );
    module_cabin("cl")
        .current_dir(dir)
        .args(["install", "--offline", "--path", "values", "--root"])
        .arg(dir.join("prefix"))
        .args(["--lib", "values"])
        .assert()
        .success();
    let archives = ["values.lib", "values+std.lib"].map(|name| dir.join("prefix/lib").join(name));
    let user = "type = \"executable\"\nsources = [\"main.cc\"]";
    let flags = format!("\n[profile]\nldflags = {archives:?}\n");
    write(dir, "user/cabin.toml", &(package("user", user) + &flags));
    write(
        dir,
        "user/main.cc",
        "int value();\nint main() { return value() != 42; }\n",
    );
    module_cabin("cl")
        .current_dir(dir.join("user"))
        .args(["run", "--release"])
        .assert()
        .success();
}
