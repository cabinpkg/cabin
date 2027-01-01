//! The build script these tests run is this test binary itself, which
//! Cabin starts as it starts any script: with no arguments, so every
//! test runs again inside the confinement.  There [`Fixture::new`]
//! returns `None`, which ends a test that needs a fixture, and
//! [`script`] acts as the `CABIN_SDK_ACTION` it is passed says.  A test
//! without a fixture runs there too, unless [`script`] ends the process
//! first, and the script fails if that test does.

use std::assert_matches;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use assert_fs::TempDir;
use cabin_build::layout::BUILD_SCRIPT_STAMP;
use cabin_core::{Package, TargetPlatform};
use camino::{Utf8Path, Utf8PathBuf};

use crate::result::{self, Invalid};
use crate::{
    Error, OWNED, Script, find, load, loads_at_run_time, remove_unfinished, run, saved_since,
    walk_from,
};

const ACTION: &str = "CABIN_SDK_ACTION";
const SECRET: &str = "secret-marker";

const MANIFEST: &str = r#"
[package]
name = "demo"
version = "1.2.3"
c-standard = "c11"

[features]
extras = []
tables = []

[target.demo]
type = "library"
sources = ["src/demo.c"]
interface-defines = ["DEMO_API=1"]

[target.core]
type = "library"
sources = ["src/core.c"]

[target.headers]
type = "header-only"
include-dirs = ["include"]
interface-c-standard = "c99"

[target.app]
type = "executable"
sources = ["src/main.c"]

[target.gated]
type = "library"
sources = ["src/gated.c"]
required-features = ["extras"]

[target.'cfg(os = "windows")'.interface-defines]
demo = ["DEMO_WIN32"]
"#;

/// No script of these tests runs a compiler.
static TOOLCHAIN: std::sync::LazyLock<cabin_env::BuildScriptToolchain> =
    std::sync::LazyLock::new(|| cabin_env::BuildScriptToolchain {
        cc: None,
        cxx: None,
        ar: "ar".into(),
        sdkroot: None,
    });

/// A package in a temporary directory, its build directory inside it
/// under `work/`, and this test binary as its build script.  Each path
/// is spelled as resolved.
struct Fixture {
    _temp: TempDir,
    package: Package,
    features: BTreeSet<String>,
    /// The temporary directory, which holds the package in `pkg`.
    base: Utf8PathBuf,
    root: Utf8PathBuf,
    build_dir: Utf8PathBuf,
    dir: Utf8PathBuf,
    executable: Utf8PathBuf,
    tools: Vec<(String, Utf8PathBuf)>,
    inherited: Vec<(OsString, OsString)>,
    platform: TargetPlatform,
}

impl Fixture {
    /// `None` inside the confinement, where this binary is the script.
    fn new(action: &str) -> Option<Self> {
        if std::env::var_os(cabin_env::build_script::CABIN_OUT_DIR).is_some() {
            return None;
        }
        let temp = TempDir::new().unwrap();
        let base = cabin_fs::canonicalize(temp.path()).unwrap();
        let base = Utf8PathBuf::from_path_buf(base).unwrap();
        let root = base.join("pkg");
        for (file, contents) in [
            ("pkg/cabin.toml", MANIFEST),
            ("pkg/src/table.def", "1\n"),
            ("pkg/src/demo.c", "int demo;\n"),
            ("pkg/src/dist/nested.def", ""),
            ("pkg/include/demo.h", ""),
            ("pkg/Dist/config.def", ""),
            ("pkg/.git/config", SECRET),
            ("pkg/work/beside", SECRET),
            ("pkg/work/build-dir/.build-script/out/stale", "stale"),
            ("tools/gen", "generator 1\n"),
            ("sdk/include/sdk.h", ""),
            ("outside", SECRET),
        ] {
            let path = base.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&base, root.join("led")).unwrap();
        walk_from(base.as_std_path(), &mut |path, _| {
            age(path);
            Ok(true)
        })
        .unwrap();
        let secret = |name: &str| (name.into(), SECRET.into());
        let mut inherited = vec![
            (ACTION.into(), action.into()),
            ("CABIN_SDK_DEMO".into(), base.join("sdk").into()),
            secret("CABIN_REGISTRY_TOKEN"),
            secret("GITHUB_TOKEN"),
            secret("SSH_AUTH_SOCK"),
            secret("HOME"),
        ];
        // What Windows needs to start a program at all.
        inherited.extend(
            ["PATH", "SystemRoot", "ComSpec"]
                .into_iter()
                .filter_map(|name| Some((name.into(), std::env::var_os(name)?))),
        );
        let fixture = Self {
            package: cabin_manifest::parse_manifest_str(MANIFEST)
                .unwrap()
                .package
                .unwrap(),
            features: BTreeSet::from(["tables".to_owned()]),
            executable: Utf8PathBuf::from_path_buf(std::env::current_exe().unwrap()).unwrap(),
            tools: vec![("gen".to_owned(), base.join("tools").join("gen"))],
            inherited,
            platform: TargetPlatform::current(),
            _temp: temp,
            base,
            root,
            build_dir: Utf8PathBuf::new(),
            dir: Utf8PathBuf::new(),
        };
        Some(fixture.built_in("work/build-dir"))
    }

    /// The same package, built in the entry `build_dir` of its root.
    fn built_in(self, build_dir: &str) -> Self {
        // Collected from its components, so spelled as the platform
        // spells the paths a script is told.
        let build_dir: Utf8PathBuf = self.root.join(build_dir).components().collect();
        let dir = build_dir.join(".build-script");
        fs::create_dir_all(&dir).unwrap();
        Self {
            build_dir,
            dir,
            ..self
        }
    }

    fn script(&self) -> Script<'_> {
        Script {
            package: &self.package,
            registry: false,
            features: &self.features,
            root: &self.root,
            build_dir: &self.build_dir,
            dir: &self.dir,
            executable: &self.executable,
            profile: "dev",
            platform: &self.platform,
            msvc: false,
            machine: &self.platform.arch,
            toolchain: &TOOLCHAIN,
            toolchain_identity: "",
            tools: &self.tools,
            inherited: &self.inherited,
        }
    }

    fn out(&self) -> Utf8PathBuf {
        self.dir.join("out")
    }

    /// What reading `text` as a result file refuses, and at which line.
    fn refused(&self, text: impl AsRef<[u8]>) -> (usize, Invalid) {
        let script = self.script();
        let (_, regions) = script.prepare().unwrap();
        result::parse(text.as_ref(), &script, &regions).unwrap_err()
    }
}

fn path_problem(path: impl Into<String>, problem: &'static str) -> Invalid {
    Invalid::Path {
        path: path.into(),
        problem,
    }
}

/// The build script: see the module documentation.
#[test]
#[allow(clippy::too_many_lines)] // one arm per action
fn script() {
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let (Some(action), Some(out)) = (var(ACTION), var("CABIN_OUT_DIR")) else {
        return;
    };
    let root = var("CABIN_MANIFEST_DIR").unwrap();
    let result = var("CABIN_RESULT_FILE").unwrap();
    let table = root.join("src").join("table.def");
    match action.to_str().unwrap() {
        "report" => {
            let outcome = |outcome: std::io::Result<()>| match outcome {
                Ok(()) => "done".to_owned(),
                Err(error) => format!("refused ({error})"),
            };
            let read = |path: &Path| outcome(fs::read(path).map(drop));
            // The relative path shows where the script starts.
            let mut seen = format!(
                "table: {}generator: {}",
                fs::read_to_string("src/table.def").unwrap(),
                fs::read_to_string(var("CABIN_BIN_GEN").unwrap()).unwrap(),
            );
            for (name, outcome) in [
                ("read .git", read(&root.join(".git").join("config"))),
                ("read beside the build", read(&root.join("work/beside"))),
                (
                    "read outside",
                    read(&root.parent().unwrap().join("outside")),
                ),
                // Absent on Windows, where the fixture makes no symlink.
                ("read through a link", read(&root.join("led/outside"))),
                (
                    "read the SDK",
                    read(&var("CABIN_SDK_DEMO").unwrap().join("include/sdk.h")),
                ),
                ("write the package", outcome(fs::write(&table, "2\n"))),
                (
                    "write a stamp",
                    outcome(fs::write(out.with_file_name("stamp"), "")),
                ),
                (
                    "write the script",
                    outcome(fs::write(std::env::current_exe().unwrap(), "")),
                ),
                (
                    "write a home",
                    outcome(fs::write(var("HOME").unwrap().join("file"), "")),
                ),
            ] {
                writeln!(seen, "{name}: {outcome}").unwrap();
            }
            for (name, value) in std::env::vars_os() {
                writeln!(seen, "env {}={}", name.display(), value.display()).unwrap();
            }
            fs::create_dir_all(out.join("include")).unwrap();
            fs::create_dir_all(out.join("gen")).unwrap();
            fs::write(out.join("gen").join("table.c"), "int table[1];\n").unwrap();
            fs::write(out.join("seen"), seen).unwrap();
            let (out, table) = (out.display(), table.display());
            let report = format!(
                r"# What the table generates.

include-dir demo {out}/include
include-dir app {out}/include
source demo {out}/gen/table.c
define demo TABLE_NAME=the table
interface-define demo HAS_TABLE
interface-define demo HAS_TABLE
rerun-if-changed {table}
"
            );
            // Its first two lines end as Windows ends them.
            fs::write(result, report.replacen('\n', "\r\n", 2)).unwrap();
        }
        "fail" => {
            // Not `eprintln!`, which the test harness holds back.
            writeln!(std::io::stderr(), "table.def: a row is \u{1b}[31mbad").unwrap();
            std::process::exit(3);
        }
        "slow failure" => {
            fs::write(out.join("same.h"), "").unwrap();
            wait_until(|| out.join("changed").exists());
            std::process::exit(3);
        }
        "nothing" => {}
        // Reports nothing, in no result file.
        "same" => {
            // Not the `dist` an archive leaves out, on any file system.
            fs::read(root.join("Dist").join("config.def")).unwrap();
            let same = out.join("same.h");
            fs::write(&same, "#define SAME 1\n").unwrap();
            // Its output is the script's to read too.
            let copy = [fs::read(same).unwrap(), fs::read(&table).unwrap()].concat();
            fs::write(out.join("table.h"), copy).unwrap();
            fs::create_dir(out.join("a")).unwrap();
            fs::create_dir(out.join("b")).unwrap();
        }
        // Reads an input, and works until the test has changed it and,
        // which gives the file its time on Windows, closed it.
        action @ ("slow" | "slow and named" | "slow and gone") => {
            let input = match action {
                "slow and gone" => root.join("optional"),
                _ => table,
            };
            let first = fs::read_to_string(&input).unwrap_or_default();
            fs::write(out.join("same.h"), "").unwrap();
            if first == "1\n" {
                wait_until(|| out.join("changed").exists());
            }
            fs::write(out.join("read"), first).unwrap();
            if action == "slow and named" {
                let report = format!("rerun-if-changed {}\n", input.display());
                fs::write(result, report).unwrap();
            }
        }
        // A link in the output directory, or for the result file.
        action @ ("link" | "result link") => {
            let link = if action == "link" {
                out.join("link")
            } else {
                result
            };
            fs::create_dir(out.join("real")).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(out.join("real"), link).unwrap();
            #[cfg(windows)]
            assert!(
                std::process::Command::new(var("ComSpec").unwrap())
                    .args(["/C", "mklink", "/J"])
                    .args([link, out.join("real")])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        // A precompiled header's name, on a file in one of the
        // directories it writes or on a directory.
        action @ ("gch in out" | "gch in result" | "gch in home" | "gch in tmp") => {
            let dir = match action {
                "gch in result" => result.parent().unwrap().to_owned(),
                "gch in home" => var("HOME").unwrap(),
                "gch in tmp" => var("TMPDIR").unwrap(),
                _ => out,
            };
            fs::write(dir.join("a.h.gch"), "").unwrap();
        }
        "gch directory" => fs::create_dir_all(out.join("include/B.H.GCH")).unwrap(),
        #[cfg(unix)]
        "closed directory" => {
            use std::os::unix::fs::PermissionsExt as _;
            let closed = var("HOME").unwrap().join("closed");
            fs::create_dir(&closed).unwrap();
            fs::set_permissions(closed, fs::Permissions::from_mode(0o000)).unwrap();
        }
        // A second name for a package file, which no platform allows.
        "second name" => drop(fs::hard_link(&table, out.join("table.def"))),
        action => panic!("unknown action {action}"),
    }
}

#[test]
fn a_script_reports_through_its_result_file_from_inside_its_grants() {
    let Some(fixture) = Fixture::new("report") else {
        return;
    };
    let script = fixture.script();
    // The test harness keeps what a failed `script` printed on its
    // standard output.
    let outputs = run(&script).unwrap_or_else(|error| {
        let printed = fs::read_to_string(fixture.dir.join("stdout"));
        panic!("{error:?}\n{}", printed.unwrap_or_default())
    });

    let out = fixture.out();
    assert_eq!(
        outputs.keys().collect::<Vec<_>>(),
        ["app", "demo"],
        "{outputs:?}"
    );
    assert_eq!(outputs["app"].include_dirs, [out.join("include")]);
    let demo = &outputs["demo"];
    assert_eq!(demo.include_dirs, [out.join("include")]);
    assert_eq!(demo.sources, [Utf8Path::new("gen").join("table.c")]);
    assert_eq!(demo.defines, ["TABLE_NAME=the table"]);
    assert_eq!(demo.interface_defines, ["HAS_TABLE"]);
    assert!(
        !out.join("stale").exists(),
        "a run starts from an empty output directory"
    );

    let seen = fs::read_to_string(out.join("seen")).unwrap();
    let line = |start: &str| {
        let line = seen.lines().find(|line| line.starts_with(start));
        line.unwrap_or_else(|| panic!("no `{start}` in:\n{seen}"))
    };
    assert_eq!(line("table: "), "table: 1");
    assert_eq!(line("generator: "), "generator: generator 1");
    for refused in [
        "read .git",
        "read beside the build",
        "read outside",
        "read through a link",
        "write the package",
        "write a stamp",
        "write the script",
    ] {
        assert!(line(refused).contains(": refused"), "{}", line(refused));
    }
    assert_eq!(line("read the SDK"), "read the SDK: done");
    assert_eq!(line("write a home"), "write a home: done");
    assert!(!seen.contains(SECRET), "{seen}");
    for set in [
        format!("env CABIN_SDK_DEMO={}", fixture.base.join("sdk")),
        format!("env CABIN_BIN_GEN={}", fixture.tools[0].1),
        format!("env CABIN_MANIFEST_DIR={}", fixture.root),
        "env CABIN_PACKAGE_VERSION=1.2.3".to_owned(),
        "env CABIN_FEATURE_TABLES=1".to_owned(),
        format!("env HOME={}", fixture.dir.join("home")),
    ] {
        assert!(
            seen.lines().any(|line| line == set),
            "no `{set}` in:\n{seen}"
        );
    }
    assert!(!seen.contains("CABIN_FEATURE_EXTRAS"), "{seen}");

    // The run stands until something it depended on changes: here the
    // one file the script named, not the rest of the package.
    let reloaded = load(&script).unwrap();
    assert_eq!(format!("{reloaded:?}"), format!("{outputs:?}"));
    fs::write(fixture.root.join("src").join("demo.c"), "int changed;\n").unwrap();
    assert!(load(&script).is_some());
    let table = fixture.root.join("src").join("table.def");
    fs::write(&table, "2\n").unwrap();
    assert!(load(&script).is_none());
    age(table);
    run(&script).unwrap();
    assert!(load(&script).is_some());
    fs::write(&fixture.tools[0].1, "generator 2\n").unwrap();
    assert!(load(&script).is_none());
    run(&script).unwrap();
    // An output directory that has come to hold a link is not used, nor
    // one that lost a file, even a file no line of the result names.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&fixture.root, out.join("led")).unwrap();
        assert!(load(&script).is_none());
        fs::remove_file(out.join("led")).unwrap();
    }
    assert!(load(&script).is_some());
    fs::remove_file(out.join("seen")).unwrap();
    assert!(load(&script).is_none());
}

#[test]
fn a_failed_run_leaves_no_result() {
    let Some(fixture) = Fixture::new("same") else {
        return;
    };
    let script = fixture.script();
    run(&script).unwrap();
    assert!(load(&script).is_some());
    // One output is not taken for another: here a link stands where a
    // directory did, to where the next one lay, and then a pipe where
    // an empty directory did.
    #[cfg(unix)]
    {
        let [a, b] = ["a", "b"].map(|name| fixture.out().join(name));
        fs::remove_dir(&a).unwrap();
        fs::remove_dir(&b).unwrap();
        std::os::unix::fs::symlink(b, &a).unwrap();
        assert!(load(&script).is_none());
        run(&script).unwrap();
        fs::remove_dir(&a).unwrap();
        let mkfifo = std::process::Command::new("mkfifo").arg(a).status();
        assert!(mkfifo.unwrap().success());
        assert!(load(&script).is_none());
        run(&script).unwrap();
    }

    let acting = |action: &str| -> Vec<_> {
        let rest = fixture.inherited.iter().skip(1).cloned();
        [(ACTION.into(), action.into())]
            .into_iter()
            .chain(rest)
            .collect()
    };
    let fail = acting("fail");
    let failing = Script {
        inherited: &fail,
        ..script
    };
    match run(&failing).unwrap_err() {
        Error::Failed {
            status,
            stderr,
            log,
        } => {
            assert_eq!(status.code(), Some(3));
            assert!(
                stderr.ends_with("table.def: a row is \\u{1b}[31mbad"),
                "{stderr}"
            );
            assert_eq!(log, fixture.dir.join("stderr"));
        }
        other => panic!("{other:?}"),
    }
    // The run before it answers no longer: its output is gone.
    assert!(load(&script).is_none());
    assert!(load(&failing).is_none());
    // Nor does one that left no output, which a failed run leaves as it
    // was.
    let nothing = acting("nothing");
    let idle = Script {
        inherited: &nothing,
        ..script
    };
    assert!(run(&idle).unwrap().is_empty());
    assert!(load(&idle).is_some());
    run(&failing).unwrap_err();
    assert!(load(&idle).is_none());
}

#[test]
fn a_damaged_record_of_a_run_is_not_reused() {
    let Some(fixture) = Fixture::new("report") else {
        return;
    };
    let script = fixture.script();
    run(&script).unwrap();
    let stamp = fixture.dir.join(BUILD_SCRIPT_STAMP);
    let valid = fs::read(&stamp).unwrap();
    for damaged in [
        valid[..64].to_vec(),
        [&valid[..], b"frobnicate demo 1\n"].concat(),
        [&valid[..], b"# \xff\n"].concat(),
    ] {
        fs::write(&stamp, &damaged).unwrap();
        assert!(load(&script).is_none(), "{}", damaged.escape_ascii());
    }
    fs::write(&stamp, valid).unwrap();
    assert!(load(&script).is_some());
}

/// A run restores the times of the last outputs only if their identity
/// is the recorded one, so each of these has to change it.
#[test]
fn outputs_differ_by_name_content_and_time() {
    let output = |name: &str, digest: &str, secs| {
        let time = UNIX_EPOCH + Duration::from_secs(secs);
        crate::identity(&BTreeMap::from([(
            name.into(),
            (Some(digest.to_owned()), time),
        )]))
    };
    let before = output("a.h", "1", 1);
    for other in [
        output("b.h", "1", 1),
        output("a.h", "2", 1),
        output("a.h", "1", 2),
    ] {
        assert_ne!(other, before);
    }
}

#[test]
fn a_named_input_is_compared_by_its_content() {
    let Some(fixture) = Fixture::new("") else {
        return;
    };
    let (script, root) = (fixture.script(), &fixture.root);
    let (env, regions) = script.prepare().unwrap();
    let named = |path: &str| {
        let text = format!("rerun-if-changed {root}/{path}");
        let report = result::parse(text.as_bytes(), &script, &regions);
        report.unwrap().inputs
    };
    let key = |path| crate::key(&env, &regions, "", &named(path), b"", b"").unwrap();
    let table = root.join("src").join("table.def");
    let (before, time) = (key("src/table.def"), UNIX_EPOCH + Duration::from_secs(1));
    date(&table, time);
    assert_eq!(key("src/table.def"), before);
    fs::write(&table, "2\n").unwrap();
    date(&table, time);
    assert_ne!(key("src/table.def"), before);

    // The input is what a named link leads to.  Of a link below that, only
    // where it leads counts.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink("src", root.join("linked")).unwrap();
        symlink("../include", root.join("src/inner")).unwrap();
        assert_eq!(named("linked"), [root.join("src")]);
        let before = key("linked");
        fs::write(root.join("include/demo.h"), "int changed;\n").unwrap();
        assert_eq!(key("linked"), before);
        fs::remove_file(root.join("src/inner")).unwrap();
        fs::create_dir(root.join("library")).unwrap();
        symlink("../library", root.join("src/inner")).unwrap();
        let retargeted = key("linked");
        assert_ne!(retargeted, before);
        let demo = root.join("src/demo.c");
        let time = fs::metadata(&demo).unwrap().modified().unwrap();
        fs::write(&demo, "int Demo;\n").unwrap();
        date(&demo, time);
        assert_ne!(key("linked"), retargeted);
    }
}

#[test]
fn a_variable_is_told_from_one_with_a_longer_name_and_a_shorter_value() {
    let Some(fixture) = Fixture::new("") else {
        return;
    };
    let (_, regions) = fixture.script().prepare().unwrap();
    let key = |name: &str, value: &str| {
        let env = BTreeMap::from([(name.to_owned(), value.into())]);
        crate::key(&env, &regions, "", &[], b"", b"").unwrap()
    };
    assert_ne!(key("CABIN_SDK_A", "BC"), key("CABIN_SDK_AB", "C"));
}

/// A file system lists a directory in an order of its own, and the key
/// of the same files must not depend on it.
#[test]
fn files_are_read_by_name_up_to_the_first_error() {
    let Some(fixture) = Fixture::new("") else {
        return;
    };
    let dir = fixture.root.join("many").into_std_path_buf();
    for name in ["b", "d", "a", "c"] {
        for path in [dir.join(name), fixture.root.join(name).into()] {
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("file"), "").unwrap();
        }
    }
    let (_, regions) = fixture.script().prepare().unwrap();
    assert!(regions.listing().unwrap().is_sorted());
    let mut seen = Vec::new();
    let error = walk_from(&dir, &mut |path, _| {
        seen.push(path.to_owned());
        if path.ends_with("b/file") {
            return Err(Error::Link(path.to_owned()));
        }
        Ok(true)
    });
    let expected = ["", "a", "a/file", "b", "b/file"].map(|name| dir.join(name));
    assert_matches!(error, Err(Error::Link(path)) if path == expected[4]);
    assert_eq!(seen, expected);
}

/// The build directory may lie behind a symlink.  The script is told the
/// resolved path, and the plan names the files through the symlink.
#[cfg(unix)]
#[test]
fn what_a_script_reports_is_spelled_as_the_build_spells_its_directory() {
    use std::os::unix::fs::symlink;
    let Some(fixture) = Fixture::new("report") else {
        return;
    };
    let scratch = fixture.base.join("scratch");
    fs::create_dir(&scratch).unwrap();
    symlink(scratch, fixture.root.join("build")).unwrap();
    let fixture = fixture.built_in("build");
    let outputs = run(&fixture.script()).unwrap();
    let out = fixture.out();
    assert_eq!(outputs["app"].include_dirs, [out.join("include")]);

    // APFS takes no such name for a file.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let odd = out.as_std_path().join(std::ffi::OsStr::from_bytes(b"\xff"));
        fs::create_dir(&odd).unwrap();
        fs::write(odd.join("gen.c"), "").unwrap();
        let resolved = cabin_fs::canonicalize(&out).unwrap();
        let named = Utf8PathBuf::from_path_buf(resolved).unwrap().join("odd");
        symlink(&odd, &named).unwrap();
        let source = format!("{named}/gen.c");
        let (line, problem) = fixture.refused(format!("source demo {source}"));
        assert_eq!(line, 1);
        assert_matches!(problem, Invalid::Path { path, .. } if path == source);
    }
}

#[test]
fn a_vanished_output_cannot_be_refreshed() {
    let Some(fixture) = Fixture::new("same") else {
        return;
    };
    let missing = fixture.out().join("missing.h");
    let error = crate::ensure_time(missing.as_std_path(), UNIX_EPOCH).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
}

#[test]
fn a_changed_file_cannot_keep_its_previous_time() {
    let Some(fixture) = Fixture::new("same") else {
        return;
    };
    let dir = fixture.out();
    let out = dir.as_std_path();
    fs::create_dir_all(out).unwrap();
    let path = out.join("generated.h");
    let old = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let started = old + Duration::from_secs(100);
    fs::write(&path, "first").unwrap();
    fs::set_times_nofollow(&path, fs::FileTimes::new().set_modified(old)).unwrap();
    let before = crate::snapshot(out);
    fs::write(&path, "again").unwrap();
    fs::set_times_nofollow(&path, fs::FileTimes::new().set_modified(old)).unwrap();
    crate::restore(out, &before, started).unwrap();
    let published = fs::metadata(&path).unwrap().modified().unwrap();
    assert!(published >= started);
    // Simulate a stale listing with the same observation and write boundary.
    let files = crate::snapshot(out);
    fs::set_times_nofollow(&path, fs::FileTimes::new().set_modified(old)).unwrap();
    crate::synchronize_links(out, &files).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), published);
    // Model a reader returning the rounded-down time after a successful write.
    let rounded = started - Duration::from_secs(1);
    assert!(crate::check_time(&path, rounded, started).is_err());
    // A file that vanishes before a required update must fail publication.
    fs::remove_file(&path).unwrap();
    let error = crate::advance(&path, Ok(old), started).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
}

/// Windows allows a script to write two names for one file. Exercise
/// the restore step directly so Unix tests can cover this case too.
#[test]
fn restoring_one_name_does_not_backdate_another_link_to_the_same_file() {
    let earlier = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let later = earlier + Duration::from_secs(100);
    let started = later + Duration::from_secs(100);
    // A check may have regenerated a.h without updating its object.
    // Even if both contents now match, a.h must keep the newer time.
    for (previous, minimum) in [("one", started), ("two", later)] {
        let Some(fixture) = Fixture::new("same") else {
            return;
        };
        let out = fixture.out();
        fs::create_dir_all(&out).unwrap();
        let [a, b] = ["a.h", "b.h"].map(|name| out.join(name));
        for (file, bytes, time) in [(&a, previous, later), (&b, "two", earlier)] {
            fs::write(file, bytes).unwrap();
            fs::set_times_nofollow(file, fs::FileTimes::new().set_modified(time)).unwrap();
        }
        let before = crate::snapshot(out.as_std_path());
        fs::remove_file(&a).unwrap();
        fs::hard_link(&b, &a).unwrap();
        crate::restore(out.as_std_path(), &before, started).unwrap();
        // Even a transient read failure for b must not let a write
        // through it lower the shared time.
        let unreadable = Err(std::io::Error::other("cannot inspect b.h"));
        let result = crate::refresh(unreadable, earlier, |time| {
            fs::set_times_nofollow(&b, fs::FileTimes::new().set_modified(time))
        });
        assert!(result.is_err());
        assert_eq!(fs::metadata(a).unwrap().modified().unwrap(), minimum);
        for entry in fs::read_dir(&out).unwrap() {
            assert!(entry.unwrap().metadata().unwrap().modified().unwrap() >= minimum);
        }
    }
}

#[test]
fn an_unchanged_output_keeps_its_time_and_any_file_the_script_reads_reruns_one_that_names_none() {
    let Some(fixture) = Fixture::new("same") else {
        return;
    };
    // Built where a build is by default, an entry a package archive
    // leaves out by name, and where the test can make one, through a
    // symlink the script may not read.
    #[cfg(unix)]
    {
        let scratch = fixture.base.join("scratch");
        fs::create_dir(&scratch).unwrap();
        std::os::unix::fs::symlink(scratch, fixture.root.join("build")).unwrap();
    }
    let fixture = fixture.built_in("build");
    let script = fixture.script();
    assert!(run(&script).unwrap().is_empty());
    let [same, copied] = ["same.h", "table.h"].map(|name| fixture.out().join(name));
    let modified = |file: &Utf8Path| fs::metadata(file).unwrap().modified().unwrap();
    let earlier = modified(&same);
    let table = fixture.root.join("src").join("table.def");
    fs::write(&table, "2\n").unwrap();
    age(table);

    run(&script).unwrap();
    assert_eq!(modified(&same), earlier);
    assert_eq!(fs::read_to_string(&copied).unwrap(), "#define SAME 1\n2\n");

    // An externally backdated file cannot vouch for a previous output.
    let backdated = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    fs::set_times_nofollow(&same, fs::FileTimes::new().set_modified(backdated)).unwrap();
    assert!(load(&script).is_none());
    run(&script).unwrap();
    assert!(modified(&same) > backdated);

    assert!(load(&script).is_some());
    // Another executable, another environment, or another version of
    // the compilers, is another run.
    let rebuilt = Script {
        executable: &fixture.tools[0].1,
        ..script
    };
    assert!(load(&rebuilt).is_none());
    let reconfigured = Script {
        profile: "release",
        ..script
    };
    assert!(load(&reconfigured).is_none());
    let upgraded = Script {
        toolchain_identity: "newer",
        ..script
    };
    assert!(load(&upgraded).is_none());
    // What the script cannot read is none of its files; what it can
    // is, under whatever name.
    fs::write(fixture.root.join(".git").join("config"), "changed").unwrap();
    assert!(load(&script).is_some());
    // Nor may a symlink in the root come to lead elsewhere, though the
    // script is granted none.
    #[cfg(unix)]
    {
        let led = fixture.root.join("led");
        fs::remove_file(&led).unwrap();
        std::os::unix::fs::symlink(fixture.root.join("src"), led).unwrap();
        assert!(load(&script).is_none());
        run(&script).unwrap();
    }
    let nested = fixture.root.join("src").join("dist").join("nested.def");
    fs::write(nested, "changed").unwrap();
    assert!(load(&script).is_none());
}

/// Make `path` older than any run, however coarse the filesystem's
/// clock is.
fn age(path: impl AsRef<Path>) {
    date(path, SystemTime::now() - Duration::from_hours(1));
}

fn date(path: impl AsRef<Path>, time: SystemTime) {
    fs::set_times_nofollow(path, fs::FileTimes::new().set_modified(time)).unwrap();
}

fn wait_until(happened: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_mins(1);
    while !happened() {
        assert!(Instant::now() < deadline, "waited for a minute");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn an_input_that_changes_while_the_script_runs_runs_it_again() {
    for (action, input, then) in [
        ("slow", "src/table.def", Some("2\n")),
        ("slow and named", "src/table.def", Some("2\n")),
        ("slow and gone", "optional", None),
    ] {
        let Some(fixture) = Fixture::new(action) else {
            return;
        };
        let script = fixture.script();
        let input = fixture.root.join(input);
        fs::write(&input, "1\n").unwrap();
        let out = fixture.out();
        let [same, read, changed] = ["same.h", "read", "changed"].map(|name| out.join(name));
        std::thread::scope(|scope| {
            scope.spawn(|| {
                wait_until(|| same.exists());
                match then {
                    Some(text) => fs::write(&input, text).unwrap(),
                    None => fs::remove_file(&input).unwrap(),
                }
                fs::create_dir(changed).unwrap();
            });
            run(&script).unwrap();
        });
        assert_eq!(fs::read_to_string(&read).unwrap(), "1\n", "{action}");
        assert!(load(&script).is_none(), "{action}");
        let modified = || fs::metadata(&same).unwrap().modified().unwrap();
        let earlier = modified();
        let new = if then.is_some() {
            &input
        } else {
            &fixture.root
        };
        age(new);
        run(&script).unwrap();
        assert_eq!(fs::read_to_string(&read).unwrap(), then.unwrap_or(""));
        assert_eq!(modified(), earlier);
        assert!(load(&script).is_some(), "{action}");
    }
}

#[test]
fn an_input_is_saved_from_the_start_of_the_run_until_now() {
    let Some(fixture) = Fixture::new("same") else {
        return;
    };
    let (_, regions) = fixture.script().prepare().unwrap();
    let source = fixture.root.join("src");
    let [first, last] = ["demo.c", "table.def"].map(|name| source.join(name).into_std_path_buf());
    let inputs = [first.clone(), last.clone()];
    let now = SystemTime::now();
    date(&first, now - Duration::from_mins(1));
    // As the filesystem keeps it.
    let made = fs::metadata(&first).unwrap().modified().unwrap();
    let saved = |inputs: &[PathBuf]| saved_since(made, &regions, inputs);
    assert!(saved(&inputs).unwrap());
    assert!(saved(&[]).unwrap());
    assert!(!saved(&inputs[1..]).unwrap());
    // A time still to come would run the script in every build.
    date(&first, now + Duration::from_hours(1));
    assert!(!saved(&inputs).unwrap());
    fs::remove_file(last).unwrap();
    assert!(saved(&inputs).is_err());
}

#[test]
fn what_a_script_links_into_its_directories_is_refused() {
    for (action, link) in [("link", "out/link"), ("result link", "result/result")] {
        let Some(fixture) = Fixture::new(action) else {
            return;
        };
        let link = fixture.dir.join(link);
        match run(&fixture.script()).unwrap_err() {
            Error::Link(path) => assert_eq!(path, link),
            other => panic!("{other:?}"),
        }
        // Nor may a directory itself have become one.
        let refused = crate::scan(link.as_std_path()).unwrap_err();
        assert_matches!(refused, Error::Link(path) if path == link);
    }

    // A confined script cannot give a file of the package a second
    // name.
    let Some(fixture) = Fixture::new("second name") else {
        return;
    };
    let second = fixture.out().join("table.def");
    run(&fixture.script()).unwrap();
    assert!(!second.exists());
    // So the check itself, where the test can make one.
    #[cfg(unix)]
    {
        fs::hard_link(fixture.root.join("src").join("table.def"), &second).unwrap();
        let refused = crate::scan(fixture.out().as_std_path()).unwrap_err();
        assert_matches!(refused, Error::Link(path) if path == second);
    }
}

#[test]
fn a_registry_script_that_leaves_a_precompiled_header_is_refused() {
    let mut actions = vec![
        "fail",
        "gch in out",
        "gch in result",
        "gch in home",
        "gch directory",
    ];
    // Windows names another temporary directory, which goes with the run.
    if cfg!(unix) {
        actions.extend(["gch in tmp", "closed directory"]);
    }
    for action in actions {
        let Some(mut fixture) = Fixture::new(action) else {
            return;
        };
        let script = Script {
            registry: true,
            ..fixture.script()
        };
        let refused = run(&script).unwrap_err();
        match action {
            "fail" => assert_matches!(refused, Error::Failed { .. }),
            // What cannot be listed cannot be checked.
            "closed directory" => {
                let closed = fixture.dir.join("home").join("closed");
                assert_matches!(refused, Error::Io { path, .. } if path == closed);
            }
            _ => assert_matches!(refused, Error::PrecompiledHeader(_), "{action}"),
        }
        assert!(load(&script).is_none(), "{action}");
        for name in OWNED {
            assert!(!fixture.dir.join(name).exists(), "{action}: {name}");
        }

        fixture.inherited[0].1 = "nothing".into();
        let script = Script {
            registry: true,
            ..fixture.script()
        };
        run(&script).unwrap();
    }

    // A package of the user's own keeps what its script makes.
    let Some(fixture) = Fixture::new("gch in out") else {
        return;
    };
    run(&fixture.script()).unwrap();
    assert!(fixture.out().join("a.h.gch").exists());
}

/// Write access to the directory of the script is what a removal needs.
#[cfg(unix)]
#[test]
fn a_registry_script_that_failed_and_left_files_is_told_as_both() {
    use std::os::unix::fs::PermissionsExt as _;
    let Some(fixture) = Fixture::new("slow failure") else {
        return;
    };
    let script = Script {
        registry: true,
        ..fixture.script()
    };
    let allow = |mode| {
        let permissions = fs::Permissions::from_mode(mode);
        fs::set_permissions(&fixture.dir, permissions).unwrap();
    };
    let out = fixture.out();
    let (error, closed) = std::thread::scope(|scope| {
        let closed = scope.spawn(|| {
            wait_until(|| out.join("same.h").exists());
            allow(0o500);
            let closed = fs::write(fixture.dir.join("probe"), "").is_err();
            fs::create_dir(out.join("changed")).unwrap();
            closed
        });
        (run(&script).unwrap_err(), closed.join().unwrap())
    });
    allow(0o700);
    // Root removes the files all the same.
    if !closed {
        return;
    }
    let Error::Left { run, removal } = error else {
        panic!("{error:?}");
    };
    assert_matches!(*run, Error::Failed { .. });
    // Any of them may be the first that stays.
    let owned = OWNED.map(|name| fixture.dir.join(name).into_std_path_buf());
    assert_matches!(*removal, Error::Io { path, .. } if owned.contains(&path));
}

#[test]
fn what_cannot_be_removed_keeps_no_directory_after_it() {
    let temp = TempDir::new().unwrap();
    let [first, second, others @ ..] = OWNED.map(|name| temp.path().join(name));
    for file in [&first, &second] {
        fs::write(file, "").unwrap();
    }
    for dir in &others {
        fs::create_dir(dir).unwrap();
    }
    let error = crate::remove_owned(temp.path()).unwrap_err();
    assert_matches!(error, Error::Io { path, .. } if path == first);
    let left = fs::read_dir(temp.path()).unwrap();
    let left: BTreeSet<_> = left.map(|entry| entry.unwrap().path()).collect();
    assert_eq!(left, BTreeSet::from([first, second]));
}

#[test]
fn a_message_shows_no_control_character_of_a_file_name() {
    let path = || PathBuf::from("a\u{1b}[2J");
    for error in [
        Error::Link(path()),
        Error::PrecompiledHeader(path()),
        crate::failed("read", &path())(std::io::Error::other("")),
    ] {
        let message = error.to_string();
        assert!(message.contains(r"a\u{1b}[2J"), "{message}");
        assert!(!message.contains('\u{1b}'), "{message:?}");
    }
}

#[test]
fn the_end_of_a_long_standard_error_is_shown_line_by_line() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("stderr");
    let long: String = (0..5000).map(|n| n.to_string()).collect();
    fs::write(&path, format!("{long}\nsecond\nlast \u{1b}[0m\n\n")).unwrap();
    let shown = crate::tail(&path);
    let end = "second\nlast \\u{1b}[0m";
    let all = format!("{long}\n{end}");
    assert!(
        shown.ends_with(end) && all.ends_with(&shown) && shown.len() < all.len(),
        "{shown}"
    );
}

#[test]
fn what_an_unfinished_run_left_is_removed() {
    let temp = TempDir::new().unwrap();
    let profile = temp.path();
    let finished = "packages/done/.build-script";
    let unfinished = [
        "packages/app/.build-script",
        "packages/scope/name/.build-script",
        // A scope named like a package hides nothing.
        "packages/app/name/.build-script",
        "build-machine/packages/app/.build-script",
    ];
    for dir in unfinished.iter().chain([&finished]) {
        for name in OWNED {
            fs::create_dir_all(profile.join(dir).join(name).join("kept")).unwrap();
        }
        fs::write(profile.join(dir).join("stderr"), "").unwrap();
    }
    fs::write(profile.join(finished).join(BUILD_SCRIPT_STAMP), "").unwrap();
    // No package: a name that none can have, a file, and a link out of
    // the build directory.
    let elsewhere = TempDir::new().unwrap();
    let kept = [
        profile.join("packages/.tmp/.build-script/out/kept"),
        elsewhere.path().join(".build-script/out/kept"),
    ];
    for dir in &kept {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(profile.join("packages/file"), "").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::os::unix::fs::symlink(elsewhere.path(), profile.join("packages/led")).unwrap();
        let closed = profile.join(unfinished[0]).join("home/kept");
        fs::set_permissions(closed, fs::Permissions::from_mode(0o000)).unwrap();
    }

    remove_unfinished(profile).unwrap();
    for name in OWNED {
        for dir in unfinished {
            assert!(!profile.join(dir).join(name).exists(), "{dir}/{name}");
        }
        assert!(profile.join(finished).join(name).exists(), "{name}");
    }
    assert!(profile.join(unfinished[0]).join("stderr").exists());
    assert!(kept.iter().all(|dir| dir.exists()));
}

/// What the manifest defines for the platform the script prepares the
/// package for is defined: a list for another platform is not.
#[test]
fn a_script_redefines_no_macro_a_matching_conditional_list_defines() {
    let Some(mut fixture) = Fixture::new("") else {
        return;
    };
    let redefined = |line| {
        let name = "DEMO_WIN32".into();
        (
            line,
            Invalid::Redefined {
                target: "demo".into(),
                name,
            },
        )
    };
    fixture.platform.os = "windows".to_owned();
    assert_eq!(
        fixture.refused("interface-define demo DEMO_WIN32"),
        redefined(1)
    );
    fixture.platform.os = "linux".to_owned();
    assert_eq!(
        fixture.refused("interface-define demo DEMO_WIN32\ninterface-define demo DEMO_WIN32=2"),
        redefined(2)
    );
}

#[test]
#[allow(clippy::too_many_lines)] // one independent case per rule
fn a_result_file_is_refused_at_its_first_bad_line() {
    let Some(fixture) = Fixture::new("") else {
        return;
    };
    let (root, out) = (&fixture.root, fixture.out());
    fs::create_dir_all(out.join("include")).unwrap();
    fs::write(out.join("gen.c"), "").unwrap();
    fs::write(out.join("libz.a"), "").unwrap();
    let (not_offered, unwatched) = (result::NOT_OFFERED, result::UNWATCHED);
    let cases: Vec<(String, usize, Invalid)> = vec![
        (
            "link-library demo z".into(),
            1,
            Invalid::UnknownDirective("link-library".into()),
        ),
        (
            "external headers".into(),
            1,
            Invalid::Kind {
                directive: "external",
                target: "headers".into(),
                kind: "header-only",
            },
        ),
        (
            "external app".into(),
            1,
            Invalid::Kind {
                directive: "external",
                target: "app".into(),
                kind: "executable",
            },
        ),
        (
            "interface-define demo A\nexternal demo".into(),
            2,
            Invalid::ExternalLate("demo".into()),
        ),
        (
            format!("external demo\nlink-file demo {out}/libz.a\ndefine demo A"),
            3,
            Invalid::External {
                directive: "define",
                target: "demo".into(),
            },
        ),
        (
            format!("external demo\nsource demo {out}/gen.c"),
            2,
            Invalid::External {
                directive: "source",
                target: "demo".into(),
            },
        ),
        (
            format!("link-file demo {out}/libz.a"),
            1,
            Invalid::NotExternal {
                directive: "link-file",
                target: "demo".into(),
            },
        ),
        (
            "pkg-config demo zlib".into(),
            1,
            Invalid::NotExternal {
                directive: "pkg-config",
                target: "demo".into(),
            },
        ),
        (
            "pkg-config headers zlib".into(),
            1,
            Invalid::Kind {
                directive: "pkg-config",
                target: "headers".into(),
                kind: "header-only",
            },
        ),
        (
            "external demo\npkg-config demo".into(),
            2,
            Invalid::MissingValue("pkg-config"),
        ),
        // An option, or a file pkg-config would read in place of a module.
        (
            "external demo\npkg-config demo --define-variable=prefix=/x".into(),
            2,
            Invalid::Module("--define-variable=prefix=/x".into()),
        ),
        (
            "external demo\npkg-config demo zlib.PC >=1".into(),
            2,
            Invalid::Module("zlib.PC".into()),
        ),
        (
            format!("external demo\npkg-config demo {out}/zlib"),
            2,
            Invalid::Module(format!("{out}/zlib")),
        ),
        // The first line that lacks one, not the first target by name.
        (
            "# none\nexternal demo\nexternal core\ninterface-define demo A".into(),
            2,
            Invalid::NothingToLink("demo".into()),
        ),
        (
            format!("external demo\nlink-file demo {out}/include"),
            2,
            path_problem(format!("{out}/include"), "is not a file"),
        ),
        // Not the package's own, nor the system's: by its spelling.
        (
            format!("external demo\nlink-file demo {root}/src/demo.c"),
            2,
            path_problem(format!("{root}/src/demo.c"), result::NOT_LINKABLE),
        ),
        (
            format!("external demo\nlink-file demo {}/libz.a", fixture.base),
            2,
            path_problem(format!("{}/libz.a", fixture.base), result::NOT_LINKABLE),
        ),
        (
            " define demo A".into(),
            1,
            Invalid::UnknownDirective(String::new()),
        ),
        ("define demo".into(), 1, Invalid::MissingValue("define")),
        (
            "# fine\n\ndefine demo A\ndefine other A".into(),
            4,
            Invalid::UnknownTarget("other".into()),
        ),
        (
            "define gated A".into(),
            1,
            Invalid::DisabledTarget {
                target: "gated".into(),
                missing: vec!["extras".into()],
            },
        ),
        (
            "define headers A".into(),
            1,
            Invalid::Kind {
                directive: "define",
                target: "headers".into(),
                kind: "header-only",
            },
        ),
        (
            format!("source headers {out}/gen.c"),
            1,
            Invalid::Kind {
                directive: "source",
                target: "headers".into(),
                kind: "header-only",
            },
        ),
        (
            "interface-define app A".into(),
            1,
            Invalid::Kind {
                directive: "interface-define",
                target: "app".into(),
                kind: "executable",
            },
        ),
        ("define demo 1A".into(), 1, Invalid::Define("1A".into())),
        (
            "interface-define demo A=\u{1b}".into(),
            1,
            Invalid::Define("A=\u{1b}".into()),
        ),
        (
            "interface-define demo DEMO_API=1".into(),
            1,
            Invalid::Redefined {
                target: "demo".into(),
                name: "DEMO_API".into(),
            },
        ),
        (
            "interface-define demo A=1\ninterface-define demo A=1\r\ninterface-define demo A=2"
                .into(),
            3,
            Invalid::Redefined {
                target: "demo".into(),
                name: "A".into(),
            },
        ),
        (
            "include-dir demo include".into(),
            1,
            path_problem("include", "is not an absolute path"),
        ),
        (
            format!("include-dir demo {out}/missing"),
            1,
            path_problem(
                format!("{out}/missing"),
                "does not lead to anything that exists",
            ),
        ),
        (
            format!("include-dir demo {out}/gen.c"),
            1,
            path_problem(format!("{out}/gen.c"), "is not a directory"),
        ),
        (
            format!("include-dir demo {root}/include"),
            1,
            path_problem(format!("{root}/include"), not_offered),
        ),
        (
            format!("include-dir demo {}", fixture.dir),
            1,
            path_problem(fixture.dir.as_str(), not_offered),
        ),
        (
            format!("source demo {root}/src/demo.c"),
            1,
            path_problem(format!("{root}/src/demo.c"), result::NOT_OUTPUT),
        ),
        // Refused by its spelling, before anything is asked about it.
        (
            format!("source demo {}/missing.c", fixture.base),
            1,
            path_problem(format!("{}/missing.c", fixture.base), result::NOT_OUTPUT),
        ),
        (
            format!("source demo {out}/include/../gen.c"),
            1,
            path_problem(format!("{out}/include/../gen.c"), "has a `..` in it"),
        ),
        (
            format!("source demo {out}/include"),
            1,
            path_problem(format!("{out}/include"), "is not a file"),
        ),
        (
            format!("rerun-if-changed {root}/.git/config"),
            1,
            path_problem(format!("{root}/.git/config"), unwatched),
        ),
        (
            format!("rerun-if-changed {root}/work/beside"),
            1,
            path_problem(format!("{root}/work/beside"), unwatched),
        ),
        (
            format!("rerun-if-changed {root}"),
            1,
            path_problem(root.as_str(), unwatched),
        ),
        (
            format!("rerun-if-changed {}/outside", fixture.base),
            1,
            path_problem(format!("{}/outside", fixture.base), unwatched),
        ),
    ];
    for (text, line, invalid) in cases {
        assert_eq!(fixture.refused(&text), (line, invalid), "{text}");
    }
    assert_eq!(
        fixture.refused(b"define demo A\ndefine demo \xff\n"),
        (2, Invalid::NotUtf8)
    );
    assert_eq!(
        fixture.refused(b"link-library demo z\r\ndefine demo \xff\n"),
        (1, Invalid::UnknownDirective("link-library".into()))
    );
    assert_eq!(
        fixture.refused(b"# comment\r\n\r\ndefine demo \xff\nlink-library demo z"),
        (3, Invalid::NotUtf8)
    );
    assert_eq!(
        fixture.refused(b"# \xff\nlink-library demo z"),
        (1, Invalid::NotUtf8)
    );
    assert_eq!(
        fixture.refused(b"define demo A\n# truncated \xe2\x82"),
        (2, Invalid::NotUtf8)
    );
    // A path is judged by where it leads.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.join("src"), out.join("led")).unwrap();
        assert_eq!(
            fixture.refused(format!("source demo {out}/led/demo.c")),
            (
                1,
                path_problem(format!("{out}/led/demo.c"), result::NOT_OUTPUT)
            )
        );
        assert_eq!(
            fixture.refused(format!("include-dir demo {out}/led")),
            (1, path_problem(format!("{out}/led"), not_offered))
        );
    }

    // What the script may read of the package is what it may watch, and
    // the rest stays unread wherever the package lies.
    let script = fixture.script();
    let (_, regions) = script.prepare().unwrap();
    let read = regions.readable().unwrap();
    let granted: BTreeSet<_> = read
        .iter()
        .filter_map(|path| path.strip_prefix(&regions.root).ok()?.to_str())
        .collect();
    assert_eq!(
        granted,
        BTreeSet::from(["Dist", "cabin.toml", "include", "src"])
    );
    let hidden = regions.hidden().unwrap();
    assert!(hidden.contains(&regions.root.join(".git")));
    // And of what the user offers, the directories apart from the
    // package and the build.
    let sdk = fixture.base.join("sdk");
    let read_with = |offered: &Utf8Path| {
        let offering = [("CABIN_SDK_DEMO".into(), offered.into())];
        let script = Script {
            inherited: &offering,
            ..fixture.script()
        };
        let (_, regions) = script.prepare().unwrap();
        regions.readable().unwrap()
    };
    assert!(read_with(&sdk).contains(&sdk.clone().into()));
    for kept in [
        &fixture.base,
        root,
        &root.join(".git"),
        &fixture.build_dir,
        &out,
        &fixture.base.join("outside"),
    ] {
        assert!(!read_with(kept).contains(&kept.into()), "{kept}");
    }
    // Nor where a link leads from what a script writes, from the
    // package, or from an entry the script does not read.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let tmp = fixture.dir.join("tmp");
        fs::create_dir(&tmp).unwrap();
        symlink(&sdk, tmp.join("sdk")).unwrap();
        for led in [tmp.join("sdk"), root.join("led/sdk")] {
            assert!(!read_with(&led).contains(&sdk.clone().into()), "{led}");
        }
        fs::remove_dir_all(root.join(".git")).unwrap();
        symlink(&sdk, root.join(".git")).unwrap();
        assert!(!read_with(&sdk).contains(&sdk.clone().into()));
        fs::remove_file(root.join(".git")).unwrap();
    }

    // What lies outside the package is the user's to offer, and one
    // file is one source however a script spells it.
    let sdk = fixture.base.join("sdk").join("include");
    let text = format!(
        r"include-dir headers {sdk}
rerun-if-changed {sdk}/sdk.h
source demo {out}/gen.c
source demo {out}/./gen.c
"
    );
    let report = result::parse(text.as_bytes(), &script, &regions).unwrap();
    assert_eq!(report.targets["headers"].include_dirs, [sdk.as_path()]);
    assert_eq!(report.targets["demo"].sources, [Utf8Path::new("gen.c")]);
    assert_eq!(report.inputs, [sdk.join("sdk.h")]);

    // A package in the build directory would have the build to read.
    let around = Script {
        build_dir: &fixture.base,
        ..script
    };
    assert_matches!(run(&around), Err(Error::PackageInBuildDir(at)) if at == *root);
}

/// The header of an ELF object of 32 (`class` 1) or 64 bits (2) for
/// `machine`, an `e_machine`.  The libraries of these tests hold headers
/// alone, which tell all that Cabin asks of a library.
fn elf(class: u8, machine: u16) -> Vec<u8> {
    let mut header = vec![0x7f, b'E', b'L', b'F', class, 1, 1];
    header.resize(16, 0);
    // A relocatable object, version 1.
    header.extend([1, machine, 1, 0].into_iter().flat_map(u16::to_le_bytes));
    let (at, size) = if class == 1 { (40, 52) } else { (52, 64) };
    header.resize(at, 0);
    header.push(size);
    header.resize(size.into(), 0);
    header
}

fn member(name: &str, size: usize) -> String {
    format!("{name:<16}{:<12}{:<6}{:<6}{:<8}{size:<10}`\n", 0, 0, 0, 644)
}

/// A static library of one ELF object for `machine`.
fn archive(machine: u16) -> Vec<u8> {
    let object = elf(2, machine);
    let mut archive = format!("!<arch>\n{}", member("z.o/", object.len())).into_bytes();
    archive.extend(object);
    archive
}

#[test]
fn a_library_a_script_supplies_is_one_the_build_links() {
    let Some(fixture) = Fixture::new("") else {
        return;
    };
    let (out, sdk) = (fixture.out(), fixture.base.join("sdk"));
    fs::create_dir_all(&out).unwrap();
    let (x86_64, aarch64) = (archive(62), archive(183));
    for (file, contents) in [
        (out.join("libz.a"), &x86_64),
        (out.join("z.lib"), &x86_64),
        (sdk.join("libm.so.6"), &b"GROUP ( libm.so )".to_vec()),
        (sdk.join("libarm.a"), &aarch64),
    ] {
        fs::write(file, contents).unwrap();
    }
    let script = Script {
        machine: "x86_64",
        ..fixture.script()
    };
    let (_, regions) = script.prepare().unwrap();
    let parse = |script: &Script<'_>, text: &str| {
        let text = format!("external demo\ninclude-dir demo {sdk}/include\n{text}");
        result::parse(text.as_bytes(), script, &regions)
    };

    // In the order of the lines, and one file once.
    let text = format!(
        "link-file demo {sdk}/libm.so.6\nlink-file demo {out}/libz.a\nlink-file demo {out}/./libz.a"
    );
    let text = format!("{text}\ninterface-define demo DEMO_API=2");
    let report = parse(&script, &text).unwrap();
    let demo = &report.targets["demo"];
    assert!(demo.external);
    // The manifest's `DEMO_API` is not in the way: it is dropped.
    assert_eq!(demo.interface_defines, ["DEMO_API=2"]);
    assert_eq!(demo.link_files, [sdk.join("libm.so.6"), out.join("libz.a")]);
    assert_eq!(demo.include_dirs, [sdk.join("include")]);

    // A machine is another's only where both the file and the build
    // name one.
    let arm = format!("link-file demo {sdk}/libarm.a");
    assert_eq!(
        parse(&script, &arm).unwrap_err(),
        (
            3,
            Invalid::Machine {
                path: format!("{sdk}/libarm.a"),
                built: "aarch64",
                machine: "x86_64".into(),
            }
        )
    );
    for machine in ["aarch64", "powerpc64"] {
        let script = Script { machine, ..script };
        assert!(parse(&script, &arm).is_ok(), "{machine}");
    }
    // Where a link leads is settled before the file is opened.
    #[cfg(unix)]
    {
        let outside = fixture.base.join("libarm.a");
        fs::write(&outside, &aarch64).unwrap();
        std::os::unix::fs::symlink(&outside, out.join("led.a")).unwrap();
        assert_eq!(
            parse(&script, &format!("link-file demo {out}/led.a")).unwrap_err(),
            (
                3,
                path_problem(format!("{out}/led.a"), result::NOT_LINKABLE)
            )
        );
    }

    // pkg-config's modules are something to link too, each with its
    // requirement as written and its name as upstream spells it.
    let report = parse(
        &script,
        "pkg-config demo zlib >=1.2.11, <2\npkg-config demo glib-2.0\npkg-config demo SDL2",
    )
    .unwrap();
    assert_eq!(
        report.targets["demo"].pkg_config,
        [
            ("zlib".to_owned(), ">=1.2.11, <2".to_owned()),
            ("glib-2.0".to_owned(), String::new()),
            ("SDL2".to_owned(), String::new())
        ]
    );

    // An MSVC-style link takes another kind of file, and no pkg-config.
    let msvc = Script {
        msvc: true,
        ..script
    };
    assert_eq!(
        parse(&msvc, "pkg-config demo zlib").unwrap_err(),
        (3, Invalid::PkgConfigMsvc)
    );
    assert_eq!(
        parse(&msvc, &format!("link-file demo {out}/libz.a")).unwrap_err(),
        (3, path_problem(format!("{out}/libz.a"), result::NOT_LIB))
    );
    let report = parse(&msvc, &format!("link-file demo {out}/z.lib")).unwrap();
    assert_eq!(report.targets["demo"].link_files, [out.join("z.lib")]);
}

/// `start`, padded with zeros to `len` bytes.
fn head(start: &[u8], len: usize) -> Vec<u8> {
    let mut file = start.to_vec();
    file.resize(len, 0);
    file
}

/// An arm64 PE32+ image: a DOS header that places the PE one at 0x40.
fn pe_header() -> Vec<u8> {
    let mut file = head(b"MZ", 0x40 + 248);
    file[0x3c] = 0x40;
    file[0x40..0x46].copy_from_slice(b"PE\0\0\x64\xaa");
    file[0x58..0x5a].copy_from_slice(&[0x0b, 0x02]);
    file
}

/// Each format's header names the machine alone: these files are no more
/// than one.
#[test]
fn a_library_names_its_machine_in_its_header() {
    let Some(fixture) = Fixture::new("") else {
        return;
    };
    let sdk = fixture.base.join("sdk");
    let script = Script {
        machine: "x86_64",
        ..fixture.script()
    };
    let (_, regions) = script.prepare().unwrap();
    let mut bigobj = head(&[0, 0, 0xff, 0xff, 2, 0, 0x64, 0xaa], 56);
    bigobj[12..28].copy_from_slice(&[
        0xc7, 0xa1, 0xba, 0xd1, 0xee, 0xba, 0xa9, 0x4b, 0xaf, 0x20, 0xfa, 0xf6, 0x6a, 0xa4, 0xdc,
        0xb8,
    ]);
    let pe = pe_header();
    for (name, file) in [
        (
            "macho.o",
            head(&[0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0, 0, 1], 32),
        ),
        ("coff.obj", head(&[0x64, 0xaa], 20)),
        (
            "import.obj",
            head(&[0, 0, 0xff, 0xff, 0, 0, 0x64, 0xaa], 20),
        ),
        ("bigobj.obj", bigobj),
        ("pe.dll", pe),
    ] {
        fs::write(sdk.join(name), file).unwrap();
        let text = format!("external demo\nlink-file demo {sdk}/{name}");
        let (_, problem) = result::parse(text.as_bytes(), &script, &regions).unwrap_err();
        assert_matches!(
            problem,
            Invalid::Machine {
                built: "aarch64",
                ..
            },
            "{name}: {problem:?}"
        );
    }
}

/// A library a program loads when it runs is told from one a link
/// copies into the program, by the file's header.
#[test]
fn a_library_a_program_loads_says_so_in_its_header() {
    let temp = TempDir::new().unwrap();
    // The type follows the sixteen bytes that identify an ELF file.
    let elf = |kind: u8| {
        let mut file = head(&[0x7f, b'E', b'L', b'F', 2, 1, 1], 64);
        file[16] = kind;
        file
    };
    // The file type is the fourth word of a Mach-O header.
    let macho = |kind: u8| {
        let mut file = head(&[0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0, 0, 1], 32);
        file[12] = kind;
        file
    };
    // A universal binary of one slice, at 64.
    let mut fat = head(&[0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 1], 64);
    fat[8..20].copy_from_slice(&[1, 0, 0, 0x0c, 0, 0, 0, 0, 0, 0, 0, 64]);
    fat[23] = 32;
    fat.extend(macho(6));
    // The characteristics end the PE file header.
    let pe = |dll: u8| {
        let mut file = pe_header();
        file[0x57] = dll;
        file
    };
    let mut import = archive(62);
    let entry = head(&[0, 0, 0xff, 0xff, 0, 0, 0x64, 0xaa], 20);
    import.extend(member("f.obj/", entry.len()).into_bytes());
    import.extend(entry);
    for (name, file, loads) in [
        ("libz.so", elf(3), true),
        ("z.o", elf(1), false),
        ("libz.dylib", macho(6), true),
        ("z.macho.o", macho(1), false),
        ("universal.dylib", fat, true),
        ("z.dll", pe(0x20), true),
        ("z.exe", pe(0), false),
        ("libz.a", archive(62), false),
        ("z.lib", import, true),
        ("libz.tbd", b"--- !tapi-tbd\n".to_vec(), true),
        ("libz.ld", b"GROUP ( libz.a )\n".to_vec(), false),
    ] {
        let path = temp.path().join(name);
        fs::write(&path, file).unwrap();
        assert_eq!(loads_at_run_time(&path), loads, "{name}");
    }
    assert!(!loads_at_run_time(&temp.path().join("missing.so")));
}

/// A universal library is for every machine in it, and a thin archive only
/// names other files.
#[test]
fn a_library_is_told_by_every_machine_it_holds() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("library");
    let (x86, x86_64, arm64) = ((7, 3), (0x0100_0007, 3), (0x0100_000c, 0));
    let (object, dylib, stub) = (1, 6, 9);
    let macho = |(cpu, subtype): (u32, u32), kind: u32| {
        let (magic, words) = if cpu == 7 {
            (0xfeed_face, 7)
        } else {
            (0xfeed_facf, 8)
        };
        // A dynamic library says its name, in a load command of 32 bytes.
        let (commands, size) = if kind == object { (0, 0) } else { (1, 32) };
        let header = [magic, cpu, subtype, kind, commands, size, 0, 0].map(u32::to_le_bytes);
        let mut file = header[..words].concat();
        if kind != object {
            let name = [0xd, size, 24, 1, 1 << 16, 1 << 16].map(u32::to_le_bytes);
            file.extend(name.concat());
            file.extend(b"library\0");
        }
        file
    };
    let universal = |slices: [((u32, u32), u32); 2]| {
        let mut file = [0xcafe_babe_u32, 2].map(u32::to_be_bytes).concat();
        let mut contents = Vec::new();
        // Each begins at a page, of 2^14 bytes at most.
        for (page, ((cpu, subtype), kind)) in (1_u32..).zip(slices) {
            let slice = macho((cpu, subtype), kind);
            let size = u32::try_from(slice.len()).unwrap();
            file.extend(
                [cpu, subtype, page << 14, size, 14]
                    .map(u32::to_be_bytes)
                    .concat(),
            );
            contents.push((usize::try_from(page << 14).unwrap(), slice));
        }
        for (at, slice) in contents {
            file.resize(at, 0);
            file.extend(slice);
        }
        file
    };
    for (name, file, built) in [
        ("i386", elf(1, 3), Some("x86")),
        ("arm", elf(1, 40), Some("arm")),
        ("x86-64", elf(2, 62), Some("x86_64")),
        ("aarch64", elf(2, 183), Some("aarch64")),
        ("riscv64", elf(2, 243), Some("riscv64")),
        ("both", universal([(arm64, dylib), (x86_64, dylib)]), None),
    ] {
        fs::write(&path, file).unwrap();
        for machine in ["x86_64", "aarch64"] {
            let refused = match crate::library::check("library", &path, false, machine) {
                Ok(()) => None,
                Err(Invalid::Machine { built, .. }) => Some(built),
                Err(other) => panic!("{other:?}"),
            };
            let expected = built.filter(|built| *built != machine);
            assert_eq!(refused, expected, "{name} for {machine}");
        }
    }
    fs::write(&path, universal([(x86, dylib), (arm64, dylib)])).unwrap();
    let refused = crate::library::check("library", &path, false, "x86_64").unwrap_err();
    assert_matches!(
        refused,
        Invalid::Machine {
            built: "x86" | "aarch64",
            ..
        }
    );

    // ARM64EC code is linked with x86-64 code only in a program for ARM64.
    let mut arm64ec = vec![0x41, 0xa6];
    arm64ec.resize(20, 0);
    fs::write(&path, arm64ec).unwrap();
    let refused = crate::library::check("library", &path, false, "x86_64").unwrap_err();
    assert_matches!(refused, Invalid::Machine { .. });

    // `x86_64-unknown-linux-gnux32` and `aarch64-unknown-linux-gnu_ilp32`
    // have 32-bit pointers and the ELF machine of x86_64 and aarch64.
    fs::write(temp.path().join("z.o"), elf(2, 62)).unwrap();
    let names = "z.o/\n\n";
    let mut thin = format!("!<thin>\n{}{names}", member("//", names.len()));
    thin.push_str(&member("/0", elf(2, 62).len()));
    let thin = thin.into_bytes();
    for (file, machine) in [
        (elf(1, 62), "x86_64"),
        (elf(1, 183), "aarch64"),
        (thin.clone(), "x86_64"),
    ] {
        fs::write(&path, file).unwrap();
        crate::library::check("library", &path, false, machine).unwrap();
    }

    for (name, file, loads) in [
        ("thin", thin, false),
        (
            "objects",
            universal([(arm64, object), (x86_64, object)]),
            false,
        ),
        ("last", universal([(arm64, object), (x86_64, dylib)]), true),
        ("stub", universal([(arm64, stub), (x86_64, object)]), true),
    ] {
        fs::write(&path, file).unwrap();
        assert_eq!(loads_at_run_time(&path), loads, "{name}");
    }
}

#[test]
fn a_build_script_is_found_by_its_exact_name() {
    let Some(fixture) = Fixture::new("") else {
        return;
    };
    let root = &fixture.root;
    assert_eq!(find(root).unwrap(), None);
    fs::write(root.join("Build.c"), "").unwrap();
    assert_eq!(find(root).unwrap(), None);
    fs::write(root.join("build.cpp"), "").unwrap();
    assert_eq!(find(root).unwrap(), Some("build.cpp"));
    fs::remove_file(root.join("Build.c")).unwrap();
    fs::create_dir(root.join("build.c")).unwrap();
    assert_eq!(find(root).unwrap(), Some("build.cpp"));
    fs::remove_dir(root.join("build.c")).unwrap();
    fs::write(root.join("build.c"), "").unwrap();
    assert_matches!(find(root).unwrap_err(), Error::Ambiguous(at) if at == *root);
    fs::remove_file(root.join("build.cpp")).unwrap();
    assert_eq!(find(root).unwrap(), Some("build.c"));
    let missing = root.join("missing");
    assert_matches!(
        find(&missing),
        Err(Error::Io { path, .. }) if path == missing
    );
}
