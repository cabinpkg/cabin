//! Synthetic benchmark inputs: C and C++ projects, a workspace, and a
//! file registry, generated from fixed shapes so every run and every
//! binary under comparison measures identical inputs.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};
use vstd::prelude::*;

/// Bumped whenever a generator's output changes, or how the harness
/// serves it, so results from different inputs are never compared
/// silently.
pub const FIXTURE_VERSION: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Lang {
    C,
    Cxx,
}

impl Lang {
    pub fn suffix(self) -> &'static str {
        match self {
            Lang::C => "c",
            Lang::Cxx => "cxx",
        }
    }

    fn source_ext(self) -> &'static str {
        match self {
            Lang::C => "c",
            Lang::Cxx => "cc",
        }
    }

    fn header_ext(self) -> &'static str {
        match self {
            Lang::C => "h",
            Lang::Cxx => "hpp",
        }
    }

    fn standards(self) -> &'static str {
        match self {
            Lang::C => "c-standard = \"c11\"\ninterface-c-standard = \"c11\"\n",
            Lang::Cxx => "cxx-standard = \"c++17\"\ninterface-cxx-standard = \"c++17\"\n",
        }
    }

    /// Standard headers each translation unit includes, so a compile
    /// costs what a small real one does rather than nothing.
    fn system_includes(self) -> &'static str {
        match self {
            Lang::C => "#include <stdio.h>\n#include <stdlib.h>\n#include <string.h>\n",
            Lang::Cxx => "#include <map>\n#include <string>\n#include <vector>\n",
        }
    }
}

/// One package: a `core` library of `sources` translation units, an
/// `app` executable, and `tests` test targets.  Even-numbered sources
/// include `include/bench/common.<h>`; odd-numbered ones do not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ProjectShape {
    /// The package's name, which its headers and functions carry too.
    pub name: &'static str,
    pub lang: Lang,
    pub sources: usize,
    pub tests: usize,
}

impl ProjectShape {
    /// Translation units that include the shared header.
    pub fn common_includers(self) -> usize {
        self.sources.div_ceil(2)
    }

    /// Path of an odd-numbered source, which nothing else includes.
    pub fn leaf_source(self) -> String {
        format!("src/core/f1.{}", self.lang.source_ext())
    }

    pub fn common_header(self) -> String {
        format!("include/{}/common.{}", self.name, self.lang.header_ext())
    }
}

/// The package the build and manifest benchmarks measure in `lang`.
pub fn project(lang: Lang) -> ProjectShape {
    ProjectShape {
        name: "bench",
        lang,
        sources: 24,
        tests: 12,
    }
}

/// The members of the workspace the benchmarks measure.
pub const WORKSPACE_MEMBERS: usize = 40;

/// Write the package `shape` describes into `dir`.
///
/// # Errors
/// Returns the first file-system failure.
pub fn write_project(dir: &Path, shape: ProjectShape) -> Result<()> {
    let name = shape.name;
    let ext = shape.lang.source_ext();
    let hdr = shape.lang.header_ext();
    let mut manifest = format!(
        r#"[package]
name = "{name}"
version = "0.1.0"
{}
"#,
        shape.lang.standards()
    );
    let core_sources = (0..shape.sources)
        .map(|i| format!("\"src/core/f{i}.{ext}\""))
        .collect::<Vec<_>>()
        .join(", ");
    write!(
        manifest,
        r#"[target.core]
type = "library"
sources = [{core_sources}]
include-dirs = ["include"]

[target.app]
type = "executable"
sources = ["src/main.{ext}"]
deps = ["core"]
"#
    )?;
    for t in 0..shape.tests {
        write!(
            manifest,
            r#"
[target.t{t}]
type = "test"
sources = ["tests/t{t}.{ext}"]
deps = ["core"]
"#
        )?;
    }
    write(dir, "cabin.toml", &manifest)?;

    let mut decls = String::new();
    for i in 0..shape.sources {
        writeln!(decls, "int {name}_f{i}(int x);")?;
    }
    write(
        dir,
        &format!("include/{name}/api.{hdr}"),
        &guarded("API", &decls),
    )?;
    write(
        dir,
        &shape.common_header(),
        &guarded(
            "COMMON",
            &format!("static inline int {name}_common(int x) {{ return x * 3 + 1; }}\n"),
        ),
    )?;
    for i in 0..shape.sources {
        let common = if i.is_multiple_of(2) {
            format!("#include \"{name}/common.{hdr}\"\n")
        } else {
            String::new()
        };
        let body = if i.is_multiple_of(2) {
            format!("{name}_common(x)")
        } else {
            "x + 1".to_owned()
        };
        write(
            dir,
            &format!("src/core/f{i}.{ext}"),
            &format!(
                r#"{}#include "{name}/api.{hdr}"
{common}
int {name}_f{i}(int x) {{ return {body} * {}; }}
"#,
                shape.lang.system_includes(),
                i + 1
            ),
        )?;
    }
    write(
        dir,
        &format!("src/main.{ext}"),
        &format!(
            "#include \"{name}/api.{hdr}\"\n\nint main(void) {{ return {name}_f0(0) == 0 ? 0 : 1; }}\n"
        ),
    )?;
    for t in 0..shape.tests {
        write(
            dir,
            &format!("tests/t{t}.{ext}"),
            &format!(
                "#include \"{name}/api.{hdr}\"\n\nint main(void) {{ return {name}_f0({t}) < 0; }}\n"
            ),
        )?;
    }
    Ok(())
}

/// The sources of each member of [`write_workspace`].
pub const MEMBER_SOURCES: usize = 2;

/// A workspace of `members` packages under `packages/`, each named
/// `<prefix><index>`, alternating C and C++, and linking the previous one
/// through a path dependency.
///
/// # Errors
/// Returns the first file-system failure.
pub fn write_workspace(dir: &Path, prefix: &str, members: usize) -> Result<()> {
    write(
        dir,
        "cabin.toml",
        "[workspace]\nmembers = [\"packages/*\"]\n",
    )?;
    for i in 0..members {
        let lang = if i.is_multiple_of(2) {
            Lang::C
        } else {
            Lang::Cxx
        };
        let ext = lang.source_ext();
        let mut manifest = format!(
            r#"[package]
name = "{prefix}{i:03}"
version = "0.1.0"
{}"#,
            Lang::C.standards()
        );
        if lang == Lang::Cxx {
            manifest.push_str("cxx-standard = \"c++17\"\n");
        }
        let mut deps = String::new();
        if i > 0 {
            let prev = i - 1;
            write!(
                manifest,
                "\n[dependencies]\n{prefix}{prev:03} = {{ path = \"../{prefix}{prev:03}\" }}\n"
            )?;
            deps = format!("deps = [{{ name = \"{prefix}{prev:03}\", public = true }}]\n");
        }
        write!(
            manifest,
            r#"
[target.{prefix}{i:03}]
type = "library"
sources = ["src/a.{ext}", "src/b.{ext}"]
include-dirs = ["include"]
{deps}"#
        )?;
        let pkg = dir.join(format!("packages/{prefix}{i:03}"));
        write(&pkg, "cabin.toml", &manifest)?;
        // Every member exposes a C header, so a C++ member and a C
        // member can each consume the other.
        write(
            &pkg,
            &format!("include/{prefix}{i:03}/api.h"),
            &guarded(
                &format!("{}{i:03}", prefix.to_uppercase()),
                &format!("int {prefix}{i:03}_a(int x);\nint {prefix}{i:03}_b(int x);\n"),
            ),
        )?;
        let call = if i > 0 {
            format!("{prefix}{:03}_a(x)", i - 1)
        } else {
            "x".to_owned()
        };
        let prev_include = if i > 0 {
            format!("#include \"{prefix}{:03}/api.h\"\n", i - 1)
        } else {
            String::new()
        };
        for (part, expr) in [("a", call.as_str()), ("b", "x + 2")] {
            write(
                &pkg,
                &format!("src/{part}.{ext}"),
                &format!(
                    "{}{prev_include}#include \"{prefix}{i:03}/api.h\"\n\nint {prefix}{i:03}_{part}(int x) {{ return {expr}; }}\n",
                    lang.system_includes()
                ),
            )?;
        }
    }
    Ok(())
}

/// Shape of the synthetic registry: every package is
/// `bench/<prefix><index>` and every version `1.<minor>.0`.
#[derive(Debug, Clone, Copy)]
pub struct RegistryFamily {
    pub prefix: &'static str,
    pub packages: usize,
    pub versions: usize,
    /// Each version depends on the next `fanout` packages at `^1`.
    pub fanout: usize,
    /// The newest version of each package requires a minor of its
    /// successor that does not exist, so the solver must reject it
    /// and fall back, as it does with a broken newest release.
    pub unsatisfiable_newest: bool,
    /// Each package's successor is optional, enabled through its
    /// `next` feature: a lazily loaded index discovers one level per
    /// resolution round.
    pub optional_chain: bool,
    /// Extra source files per package, to give archives some weight.
    pub payload_files: usize,
}

impl RegistryFamily {
    pub fn name(&self, index: usize) -> String {
        format!("bench/{}{index:03}", self.prefix)
    }
}

/// The families of the registry that the scenarios resolve from.
pub const WIDE: RegistryFamily = RegistryFamily {
    prefix: "w",
    packages: 100,
    versions: 5,
    fanout: 3,
    unsatisfiable_newest: true,
    optional_chain: false,
    payload_files: 0,
};
pub const DEEP: RegistryFamily = RegistryFamily {
    prefix: "d",
    packages: 60,
    versions: 3,
    fanout: 1,
    unsatisfiable_newest: false,
    optional_chain: false,
    payload_files: 0,
};
pub const LAZY: RegistryFamily = RegistryFamily {
    prefix: "o",
    packages: 8,
    versions: 1,
    fanout: 1,
    unsatisfiable_newest: false,
    optional_chain: true,
    payload_files: 0,
};
pub const BLOBS: RegistryFamily = RegistryFamily {
    prefix: "b",
    packages: 20,
    versions: 1,
    fanout: 0,
    unsatisfiable_newest: false,
    optional_chain: false,
    payload_files: 40,
};
pub const FAMILIES: [RegistryFamily; 4] = [WIDE, DEEP, LAZY, BLOBS];

/// Publish `families` into a file registry at `registry`, staging
/// package sources under `staging`.  Goes through the same
/// `cabin publish --registry-dir` code path users do, so the index
/// documents and archives are real ones.
///
/// # Errors
/// Returns the first file-system or publish failure.
pub fn write_registry(registry: &Path, staging: &Path, families: &[RegistryFamily]) -> Result<()> {
    for family in families {
        for index in 0..family.packages {
            for minor in 0..family.versions {
                let dir = staging.join(format!("{}{index:03}-{minor}", family.prefix));
                write_registry_package(&dir, family, index, minor)?;
                cabin_publish::publish_to_file_registry(&dir.join("cabin.toml"), registry)
                    .with_context(|| format!("publishing {} 1.{minor}.0", family.name(index)))?;
            }
        }
    }
    Ok(())
}

fn write_registry_package(
    dir: &Path,
    family: &RegistryFamily,
    index: usize,
    minor: usize,
) -> Result<()> {
    let lang = if index.is_multiple_of(2) {
        Lang::C
    } else {
        Lang::Cxx
    };
    let ext = lang.source_ext();
    let ident = format!("{}{index:03}", family.prefix);
    let mut manifest = format!(
        r#"[package]
name = "{}"
version = "1.{minor}.0"
license = "MIT"
{}"#,
        family.name(index),
        lang.standards()
    );
    let successors: Vec<usize> = (index + 1..=index + family.fanout)
        .filter(|&next| next < family.packages)
        .collect();
    if !successors.is_empty() {
        manifest.push_str("\n[dependencies]\n");
        for &next in &successors {
            let newest = minor + 1 == family.versions;
            let req = if family.unsatisfiable_newest && newest && next == index + 1 {
                format!("^1.{}", family.versions)
            } else {
                "^1".to_owned()
            };
            if family.optional_chain {
                writeln!(
                    manifest,
                    "\"{}\" = {{ version = \"{req}\", optional = true }}",
                    family.name(next)
                )?;
            } else {
                writeln!(manifest, "\"{}\" = \"{req}\"", family.name(next))?;
            }
        }
    }
    if family.optional_chain {
        // The chain's last package declares `next` too, so every
        // `<dep>/next` request names a real feature.
        let next = if index + 1 < family.packages {
            let next = family.name(index + 1);
            format!("\"dep:{next}\", \"{next}/next\"")
        } else {
            String::new()
        };
        write!(manifest, "\n[features]\nnext = [{next}]\n")?;
    }
    let mut sources = vec![format!("\"src/{ident}.{ext}\"")];
    sources.extend((0..family.payload_files).map(|p| format!("\"src/payload{p}.{ext}\"")));
    write!(
        manifest,
        r#"
[target.{ident}]
type = "library"
sources = [{}]
include-dirs = ["include"]
"#,
        sources.join(", ")
    )?;
    write(dir, "cabin.toml", &manifest)?;
    write(
        dir,
        &format!("include/{ident}/{ident}.h"),
        &guarded(&ident.to_uppercase(), &format!("int {ident}(int x);\n")),
    )?;
    write(
        dir,
        &format!("src/{ident}.{ext}"),
        &format!(
            "#include \"{ident}/{ident}.h\"\n\nint {ident}(int x) {{ return x + {minor}; }}\n"
        ),
    )?;
    // Distinct, poorly compressible bytes per file so archive size
    // tracks file count.
    for p in 0..family.payload_files {
        let mut body = format!("static const unsigned char {ident}_payload{p}[] = {{\n");
        let mut state = u32::try_from(index * 7919 + p * 104_729 + 1)?;
        for _ in 0..256 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            for byte in state.to_le_bytes() {
                write!(body, "{byte},")?;
            }
            body.push('\n');
        }
        body.push_str("};\n");
        write(dir, &format!("src/payload{p}.{ext}"), &body)?;
    }
    Ok(())
}

/// A consumer of registry packages: one executable whose package
/// depends on `dependencies` (name, requirement, features).
///
/// # Errors
/// Returns the first file-system failure.
pub fn write_consumer(
    dir: &Path,
    lang: Lang,
    dependencies: &[(String, &str, &[&str])],
) -> Result<()> {
    let ext = lang.source_ext();
    let mut manifest = format!(
        r#"[package]
name = "consumer"
version = "0.1.0"
{}
[dependencies]
"#,
        lang.standards()
    );
    for (name, req, features) in dependencies {
        if features.is_empty() {
            writeln!(manifest, "\"{name}\" = \"{req}\"")?;
        } else {
            let features = features
                .iter()
                .map(|f| format!("\"{f}\""))
                .collect::<Vec<_>>()
                .join(", ");
            writeln!(
                manifest,
                "\"{name}\" = {{ version = \"{req}\", features = [{features}] }}"
            )?;
        }
    }
    write!(
        manifest,
        r#"
[target.consumer]
type = "executable"
sources = ["src/main.{ext}"]
"#
    )?;
    write(dir, "cabin.toml", &manifest)?;
    write(
        dir,
        &format!("src/main.{ext}"),
        "int main(void) { return 0; }\n",
    )
}

/// The directory below `base` that generated fixtures are cached in,
/// named after the running executable's size and modification time:
/// the registry is written by the linked `cabin-publish`, so a rebuilt
/// harness may write another format, and a stale copy would still pass
/// every check.  Copies an older build left behind are removed.
///
/// # Errors
/// Returns a file-system failure reading the executable's metadata.
pub fn cache_root(base: &Path) -> Result<PathBuf> {
    let exe = fs::metadata(std::env::current_exe()?)?;
    let modified = exe.modified()?.duration_since(UNIX_EPOCH)?.as_nanos();
    let key = format!("{:x}-{modified:x}", exe.len());
    let root = base.join("fixtures");
    for entry in fs::read_dir(&root).into_iter().flatten().flatten() {
        if entry.file_name() != key.as_str() {
            // Another process of this build may be pruning it too.
            let _ = fs::remove_dir_all(entry.path());
        }
    }
    Ok(root.join(key))
}

/// The file registry [`write_registry`] publishes, cached below `root`
/// under the families' prefixes.
///
/// # Errors
/// Returns the generator's failure or a file-system one.
pub fn registry(root: &Path, families: &[RegistryFamily]) -> Result<PathBuf> {
    let prefixes: Vec<_> = families.iter().map(|family| family.prefix).collect();
    let name = format!("registry-{}", prefixes.join("-"));
    let dir = cached(&root.join(name), |dir| {
        write_registry(&dir.join("registry"), &dir.join("staging"), families)
    })?;
    Ok(dir.join("registry"))
}

/// Generate `dir` once and reuse it afterwards.  Generation happens in
/// a sibling directory renamed into place, so an interrupted run never
/// leaves a half-written fixture and concurrent processes (nextest
/// runs each benchmark in its own) agree on one copy.
///
/// # Errors
/// Returns the generator's failure or a file-system one.
pub fn cached(dir: &Path, generate: impl FnOnce(&Path) -> Result<()>) -> Result<PathBuf> {
    match probe(dir, true)? {
        CacheAction::Reuse => return Ok(dir.to_path_buf()),
        CacheAction::Reject => anyhow::bail!("{} is not a fixture directory", dir.display()),
        CacheAction::Generate => {}
    }
    let mut staging = dir.as_os_str().to_owned();
    staging.push(format!(".tmp-{}", std::process::id()));
    let staging = PathBuf::from(staging);
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    fs::create_dir_all(&staging)?;
    generate(&staging).with_context(|| format!("generating {}", dir.display()))?;
    if let Err(error) = install(&staging, dir) {
        let installed = probe(dir, false);
        let cleanup = fs::remove_dir_all(&staging).map_err(anyhow::Error::from);
        let failure = anyhow::Error::new(error).context(format!("installing {}", dir.display()));
        finish_install(&installed, failure, cleanup)?;
    }
    Ok(dir.to_path_buf())
}

// On Windows, renaming a directory can replace a regular file. Check
// again after generation. Concurrent generators only publish directories,
// so a race after this check still goes through the normal rename path.
fn install(staging: &Path, dir: &Path) -> std::io::Result<()> {
    match probe(dir, true)? {
        CacheAction::Generate => fs::rename(staging, dir),
        CacheAction::Reuse | CacheAction::Reject => Err(std::io::ErrorKind::AlreadyExists.into()),
    }
}

// File type and error kind come from one metadata lookup. A directory
// stands for a complete fixture because generators publish by rename.
fn probe(dir: &Path, can_generate: bool) -> std::io::Result<CacheAction> {
    let observed = fs::metadata(dir)
        .map(|meta| meta.is_dir())
        .map_err(|error| {
            let missing = error.kind() == std::io::ErrorKind::NotFound;
            (error, missing)
        });
    cache_action(observed, can_generate)
}

verus! {

enum CacheAction {
    Reuse,
    Generate,
    Reject,
}

/// A missing destination permits generation or installation. After a
/// failed install, only an existing directory can stand in for our copy.
fn cache_action<E>(
    directory: Result<bool, (E, bool)>, can_generate: bool,
) -> (action: Result<CacheAction, E>)
    ensures
        match directory {
            Ok(true) => action == Ok(CacheAction::Reuse),
            Ok(false) => action == Ok(CacheAction::Reject),
            Err((error, false)) => action == Err(error),
            Err((_, true)) => action == if can_generate {
                Ok(CacheAction::Generate)
            } else {
                Ok(CacheAction::Reject)
            },
        },
{
    match directory {
        Ok(true) => Ok(CacheAction::Reuse),
        Err((error, false)) => Err(error),
        Err((_, true)) if can_generate => Ok(CacheAction::Generate),
        _ => Ok(CacheAction::Reject),
    }
}

// A competing installation makes cleanup the only remaining obligation.
// Otherwise neither an inspection error nor cleanup may mask the rename.
fn finish_install<P, E>(
    installed: &Result<CacheAction, P>, failure: E, cleanup: Result<(), E>,
) -> (result: Result<(), E>)
    ensures
        *installed == Ok(CacheAction::Reuse) ==> result == cleanup,
        *installed != Ok(CacheAction::Reuse) ==> result == Err(failure),
{
    match installed {
        Ok(CacheAction::Reuse) => cleanup,
        _ => Err(failure),
    }
}

} // verus!

/// A C program `app` that succeeds when `GENERATED`, from the header
/// that its build script writes, is 0.
///
/// # Errors
/// Returns the first file-system failure.
pub fn write_build_script(dir: &Path) -> Result<()> {
    write(
        dir,
        "cabin.toml",
        r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"

[target.app]
type = "executable"
sources = ["src/main.c"]
"#,
    )?;
    write(dir, "src/main.c", GENERATED_MAIN)?;
    write(
        dir,
        "build.c",
        r##"#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <stdlib.h>

static int put(const char *path, const char *start, const char *end) {
    FILE *file = fopen(path, "w");
    if (!file) return 1;
    fprintf(file, "%s%s\n", start, end);
    return fclose(file);
}

int main(void) {
    const char *out = getenv("CABIN_OUT_DIR");
    char header[4096];
    snprintf(header, sizeof header, "%s/generated.h", out);
    return put(header, "#define GENERATED ", "0")
        || put(getenv("CABIN_RESULT_FILE"), "include-dir app ", out);
}
"##,
    )
}

/// As [`write_build_script`] in C++, and the build script takes the 0
/// from a module of the package `gen`.
///
/// # Errors
/// Returns the first file-system failure.
pub fn write_module_script(dir: &Path) -> Result<()> {
    write(
        dir,
        "cabin.toml",
        r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++20"

[build-dependencies]
gen = { path = "gen" }

[target.app]
type = "executable"
sources = ["src/main.cc"]
"#,
    )?;
    write(dir, "src/main.cc", GENERATED_MAIN)?;
    write(
        dir,
        "build.cpp",
        r##"#include <cstdlib>
#include <fstream>
#include <string>
import gen;

int main() {
    const std::string out = std::getenv("CABIN_OUT_DIR");
    std::ofstream(out + "/generated.h") << "#define GENERATED " << generated() << "\n";
    std::ofstream(std::getenv("CABIN_RESULT_FILE")) << "include-dir app " << out << "\n";
}
"##,
    )?;
    write(
        dir,
        "gen/cabin.toml",
        r#"[package]
name = "gen"
version = "0.1.0"
cxx-standard = "c++20"

[target.gen]
type = "library"
sources = ["src/gen.cppm"]
"#,
    )?;
    write(
        dir,
        "gen/src/gen.cppm",
        "export module gen;\nexport int generated() { return 0; }\n",
    )
}

const GENERATED_MAIN: &str = "#include \"generated.h\"\n\nint main(void) { return GENERATED; }\n";

/// A C++20 program of `modules` modules and the source that imports them,
/// which succeeds when the sum of their functions is 0.
///
/// # Errors
/// Returns the first file-system failure.
pub fn write_modules(dir: &Path, modules: usize) -> Result<()> {
    let mut sources = vec!["src/main.cc".to_owned()];
    let (mut imports, mut sum) = (String::new(), "0".to_owned());
    for i in 0..modules {
        let source = format!("src/m{i}.cppm");
        let body = format!("export module m{i};\nexport int f{i}() {{ return 0; }}\n");
        write(dir, &source, &body)?;
        sources.push(source);
        writeln!(imports, "import m{i};")?;
        write!(sum, " + f{i}()")?;
    }
    write(
        dir,
        "cabin.toml",
        &format!(
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++20"

[target.app]
type = "executable"
sources = {sources:?}
"#
        ),
    )?;
    write(
        dir,
        "src/main.cc",
        &format!("{imports}\nint main() {{ return {sum}; }}\n"),
    )
}

/// An include-guarded header with C linkage, so C and C++ sources can
/// define and call each other's functions.
fn guarded(tag: &str, body: &str) -> String {
    format!(
        r#"#ifndef BENCH_{tag}_H
#define BENCH_{tag}_H

#ifdef __cplusplus
extern "C" {{
#endif

{body}
#ifdef __cplusplus
}}
#endif

#endif
"#
    )
}

fn write(dir: &Path, relative: &str, contents: &str) -> Result<()> {
    let path = dir.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    fs::write(&path, contents).with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_completed_fixture_is_reused_without_regeneration() {
        let root = assert_fs::TempDir::new().unwrap();
        let dir = root.join("cache");
        let installed = cached(&dir, |staging| write(staging, "marker", "first")).unwrap();
        assert_eq!(installed, dir);
        let reused = cached(&dir, |_| panic!("regenerated the fixture")).unwrap();
        assert_eq!(fs::read_to_string(reused.join("marker")).unwrap(), "first");
    }

    #[test]
    fn an_installation_error_takes_precedence_over_probe_and_cleanup_errors() {
        use std::io::ErrorKind;
        let result = finish_install(
            &Err(ErrorKind::PermissionDenied),
            ErrorKind::AlreadyExists,
            Err(ErrorKind::NotFound),
        );
        assert_eq!(result, Err(ErrorKind::AlreadyExists));
    }

    #[test]
    fn a_competing_installation_still_requires_cleanup() {
        let root = assert_fs::TempDir::new().unwrap();
        let dir = root.join("cache");
        let error = cached(&dir, |staging| {
            fs::rename(staging, root.join("moved"))?;
            write(&dir, "marker", "theirs")
        })
        .unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(fs::read_to_string(dir.join("marker")).unwrap(), "theirs");
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_fixture_is_not_a_cache_miss() {
        let root = assert_fs::TempDir::new().unwrap();
        let dir = root.join("cache");
        let mut staged = None;
        let failure = cached(&dir, |staging| {
            staged = Some(staging.to_owned());
            std::os::unix::fs::symlink("cache", &dir)?;
            Ok(())
        })
        .unwrap_err();
        let kind = fs::metadata(&dir).unwrap_err().kind();
        assert_eq!(
            failure.downcast_ref::<std::io::Error>().unwrap().kind(),
            kind
        );
        assert_eq!(failure.to_string(), format!("installing {}", dir.display()));
        assert!(!staged.unwrap().try_exists().unwrap());

        let error = cached(&dir, |_| panic!("generated after a failed lookup")).unwrap_err();
        assert_eq!(error.downcast_ref::<std::io::Error>().unwrap().kind(), kind);
    }

    #[test]
    fn a_failed_rename_requires_another_completed_fixture() {
        let root = assert_fs::TempDir::new().unwrap();
        let dir = root.join("cache");
        let error = cached(&dir, |staging| {
            fs::rename(staging, root.join("moved")).unwrap();
            Ok(())
        })
        .unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::NotFound
        );

        assert_eq!(error.to_string(), format!("installing {}", dir.display()));

        let mut staged = None;
        let error = cached(&dir, |staging| {
            staged = Some(staging.to_owned());
            write(staging, "marker", "ours")?;
            fs::write(&dir, "a file")?;
            Ok(())
        })
        .unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(error.to_string(), format!("installing {}", dir.display()));
        assert_eq!(fs::read_to_string(&dir).unwrap(), "a file");
        assert!(!staged.unwrap().try_exists().unwrap());

        assert!(cached(&dir, |_| panic!("generated over a file")).is_err());
        assert_eq!(fs::read_to_string(&dir).unwrap(), "a file");
        fs::remove_file(&dir).unwrap();

        let mut staged = None;
        let selected = cached(&dir, |staging| {
            staged = Some(staging.to_owned());
            write(staging, "marker", "ours")?;
            write(&dir, "marker", "theirs")
        })
        .unwrap();
        assert_eq!(
            fs::read_to_string(selected.join("marker")).unwrap(),
            "theirs"
        );
        assert!(!staged.unwrap().try_exists().unwrap());
    }
}
