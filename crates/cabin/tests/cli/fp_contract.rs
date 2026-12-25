//! `fp-contract` on the compile lines of real builds.

use super::*;

fn write(dir: &Path, path: &str, body: &str) {
    assert_fs::fixture::ChildPath::new(dir.join(path))
        .write_str(body)
        .unwrap();
}

/// How the compiler of `arguments`, a compile that names its
/// language standard, is told `fp-contract = "off"`: `cl.exe` takes no
/// flag.
fn fp_contract_flag(arguments: &[String]) -> Option<&'static str> {
    if arguments.iter().any(|a| a.starts_with("-std=")) {
        Some("-ffp-contract=off")
    } else if arguments[0].contains("clang-cl") {
        Some("/clang:-ffp-contract=off")
    } else {
        None
    }
}

/// The arguments `compile_commands.json` gives the source whose path
/// ends with `source`.
fn database(build: &Path, source: &str) -> Vec<String> {
    let database = fs::read_to_string(build.join("dev/compile_commands.json")).unwrap();
    let database: Vec<serde_json::Value> = serde_json::from_str(&database).unwrap();
    let entry = database.iter().find(|entry| {
        entry["file"]
            .as_str()
            .unwrap()
            .replace('\\', "/")
            .ends_with(source)
    });
    let arguments = entry.unwrap_or_else(|| panic!("{source}"))["arguments"]
        .as_array()
        .unwrap();
    arguments
        .iter()
        .map(|a| a.as_str().unwrap().to_owned())
        .collect()
}

/// Whether `arguments` stop contraction the way their compiler is told
/// to; with no flag, whether they say nothing of it.
fn says_fp_contract_off(arguments: &[String]) -> bool {
    match fp_contract_flag(arguments) {
        Some(flag) => arguments.iter().any(|a| a == flag),
        None => !arguments.iter().any(|a| a.contains("fp-contract")),
    }
}

fn says_nothing_of_fp_contract(arguments: &[String]) -> bool {
    !arguments.iter().any(|a| a.contains("fp-contract"))
}

/// `blas`, whose library compiles a C and a C++ source with
/// `fp-contract = "off"`.
fn write_blas(dir: &Path, name: &str, fp_contract: &str) {
    write(
        dir,
        "cabin.toml",
        &format!(
            r#"[package]
name = "{name}"
version = "1.0.0"
license = "MIT"
c-standard = "c11"
cxx-standard = "c++17"

[target.blas]
type = "library"
sources = ["src/dot.c", "src/axpy.cc"]
include-dirs = ["include"]
{fp_contract}
"#
        ),
    );
    write(
        dir,
        "include/blas.h",
        r#"#ifdef __cplusplus
extern "C" {
#endif
double blas_dot(const double *x, const double *y, int n);
double blas_axpy_sum(double a, const double *x, const double *y, int n);
#ifdef __cplusplus
}
#endif
"#,
    );
    write(
        dir,
        "src/dot.c",
        r#"#include "blas.h"
double blas_dot(const double *x, const double *y, int n) {
  double sum = 0.0;
  for (int i = 0; i < n; ++i) sum += x[i] * y[i];
  return sum;
}
"#,
    );
    write(
        dir,
        "src/axpy.cc",
        r#"#include "blas.h"
extern "C" double blas_axpy_sum(double a, const double *x, const double *y, int n) {
  double sum = 0.0;
  for (int i = 0; i < n; ++i) sum += a * x[i] + y[i];
  return sum;
}
"#,
    );
}

/// A consumer's C and C++ sources, which print `11 13`.
fn write_consumer_sources(dir: &Path) {
    write(
        dir,
        "src/main.cc",
        r#"#include <cstdio>
#include "blas.h"
extern "C" double half(double);
int main() {
  const double x[] = {1.0, 2.0};
  const double y[] = {3.0, 4.0};
  std::printf("%g %g\n", blas_dot(x, y, 2), half(blas_axpy_sum(2.0, x, y, 2) * 2.0));
}
"#,
    );
    write(
        dir,
        "src/half.c",
        "double half(double v) { return v / 2.0; }\n",
    );
}

/// A registry package's `fp-contract` rides in its archive and reaches
/// its own C and C++ compiles, never its consumer's.
#[test]
fn a_registry_dependency_keeps_its_fp_contract_to_itself() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let blas = dir.join("blas");
    write_blas(&blas, "acme/blas", r#"fp-contract = "off""#);
    let registry = dir.join("registry");
    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(blas.join("cabin.toml"))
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
"acme/blas" = "1.0.0"

[target.app]
type = "executable"
sources = ["src/main.cc", "src/half.c"]
deps = ["acme/blas"]
"#,
    );
    write_consumer_sources(&app);
    let build = dir.join("build");
    cabin()
        .args(["build", "--manifest-path"])
        .arg(app.join("cabin.toml"))
        .arg("--index-path")
        .arg(&registry)
        .arg("--cache-dir")
        .arg(dir.join("cache"))
        .arg("--build-dir")
        .arg(&build)
        .assert()
        .success();
    let exe = build.join("dev/packages/app").join(host_exe("app"));
    let output = std::process::Command::new(&exe).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim_end(), "11 13");

    for source in ["src/dot.c", "src/axpy.cc"] {
        let arguments = database(&build, source);
        assert!(says_fp_contract_off(&arguments), "{arguments:?}");
    }
    for source in ["app/src/main.cc", "app/src/half.c"] {
        let arguments = database(&build, source);
        assert!(says_nothing_of_fp_contract(&arguments), "{arguments:?}");
    }
}

/// Setting `fp-contract` recompiles its target's objects and no
/// other's, after which a build has nothing to do; `cabin check` and
/// the compile database spell it as the build does.
#[test]
fn setting_fp_contract_recompiles_its_target_only() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let manifest = |fp_contract: &str| {
        format!(
            r#"[package]
name = "demo"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.blas]
type = "library"
sources = ["src/dot.c", "src/axpy.cc"]
include-dirs = ["include"]
{fp_contract}

[target.app]
type = "executable"
sources = ["src/main.cc", "src/half.c"]
deps = ["blas"]
"#
        )
    };
    write_blas(dir, "demo", "");
    write(dir, "cabin.toml", &manifest(""));
    write_consumer_sources(dir);
    let cabin_in = |args: &[&str]| {
        let output = cabin()
            .args(args)
            .arg("--manifest-path")
            .arg(dir.join("cabin.toml"))
            .arg("--build-dir")
            .arg(dir.join("build"))
            .assert()
            .success();
        String::from_utf8_lossy(&output.get_output().stdout).into_owned()
    };
    cabin_in(&["build"]);
    assert!(cabin_in(&["-v", "build"]).contains("ninja: no work to do."));

    // A GCC-style build writes `-ffp-contract=off` into its log.
    let build = dir.join("build");
    let gnu = fp_contract_flag(&database(&build, "src/dot.c")).filter(|f| f.starts_with('-'));

    write(dir, "cabin.toml", &manifest(r#"fp-contract = "off""#));
    let rebuilt = cabin_in(&["-v", "build"]);
    if let Some(flag) = gnu {
        let compiles: Vec<&str> = rebuilt.lines().filter(|l| l.contains(".o.d")).collect();
        assert_eq!(compiles.len(), 2, "{rebuilt}");
        for source in ["dot.c", "axpy.cc"] {
            assert!(
                compiles
                    .iter()
                    .any(|line| line.contains(&format!("{source}.o.d")) && line.contains(flag)),
                "{rebuilt}"
            );
        }
    }
    assert!(cabin_in(&["-v", "build"]).contains("ninja: no work to do."));
    for source in ["src/dot.c", "src/axpy.cc"] {
        assert!(says_fp_contract_off(&database(&build, source)));
    }
    for source in ["src/main.cc", "src/half.c"] {
        assert!(says_nothing_of_fp_contract(&database(&build, source)));
    }

    if let Some(flag) = gnu {
        let checked = cabin_in(&["-v", "check"]);
        let checks: Vec<&str> = checked
            .lines()
            .filter(|l| l.contains("-fsyntax-only"))
            .collect();
        assert_eq!(checks.len(), 4, "{checked}");
        for line in checks {
            let blas = line.contains("dot.c") || line.contains("axpy.cc");
            assert_eq!(line.contains(flag), blas, "{line}");
        }
    }
}

/// Code built with `fp-contract = "off"` rounds a product before it adds
/// to it, even where the compiler may use FMA instructions.  With `e` =
/// 2^-27, `(1 + e) * (1 - e) - 1` is then 0, and -2^-54 when fused.  The
/// second build allows contraction through the environment, which shows
/// that the compiler does fuse this code once it may.  Without GNU
/// extensions, GCC would not fuse C by default.
#[test]
fn fp_contract_off_rounds_each_product() {
    require_c_and_cxx_build_tools();
    #[cfg(target_arch = "x86_64")]
    let fma =
        std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma");
    // Every 64-bit Arm CPU has FMA instructions, but the compiler that
    // Windows on Arm runs in CI builds for x64.
    #[cfg(not(target_arch = "x86_64"))]
    let fma = cfg!(target_arch = "aarch64") && !cfg!(windows);
    if !fma {
        eprintln!("skipping: this CPU has no FMA instructions, or the compiler targets another");
        return;
    }
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    write(
        dir,
        "cabin.toml",
        r#"[package]
name = "demo"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"
gnu-extensions = "if-available"

[target.demo]
type = "executable"
sources = ["src/main.c", "src/fused.c", "src/fused.cc"]
fp-contract = "off"

[target.demo.instruction-sets]
"src/fused.c" = ["avx2", "fma"]
"src/fused.cc" = ["avx2", "fma"]
"#,
    );
    write(
        dir,
        "src/main.c",
        r#"#include <stdio.h>
double c_mul_add(double, double, double);
double cxx_mul_add(double, double, double);
int main(void) {
  double e = 1.0 / (1 << 27);
  printf("C %s, C++ %s\n", c_mul_add(1 + e, 1 - e, -1) == 0 ? "rounded" : "fused",
         cxx_mul_add(1 + e, 1 - e, -1) == 0 ? "rounded" : "fused");
  return 0;
}
"#,
    );
    write(
        dir,
        "src/fused.c",
        "double c_mul_add(double a, double b, double c) { return a * b + c; }\n",
    );
    write(
        dir,
        "src/fused.cc",
        "extern \"C\" double cxx_mul_add(double a, double b, double c) { return a * b + c; }\n",
    );
    let clang_cl = (cfg!(windows) && command_exists("clang-cl")).then_some("clang-cl");
    for compiler in std::iter::once(None).chain(clang_cl.map(Some)) {
        let cabin_run = |contract: Option<&str>| {
            let mut run = cabin();
            run.args(["run", "--release", "--manifest-path"])
                .arg(dir.join("cabin.toml"))
                .arg("--build-dir")
                .arg(dir.join(compiler.unwrap_or("build")));
            if let Some(compiler) = compiler {
                run.env("CC", compiler).env("CXX", compiler);
            }
            if let Some(flag) = contract {
                run.env("CFLAGS", flag).env("CXXFLAGS", flag);
            }
            let output = run.assert().success();
            String::from_utf8_lossy(&output.get_output().stdout).into_owned()
        };
        let ran = cabin_run(None);
        assert!(ran.contains("C rounded, C++ rounded"), "{ran}");
        let allowed = if compiler.is_some() {
            "/clang:-ffp-contract=fast"
        } else if cfg!(windows) {
            "/fp:contract"
        } else {
            "-ffp-contract=fast"
        };
        let ran = cabin_run(Some(allowed));
        assert!(ran.contains("C fused, C++ fused"), "{ran}");
    }
}
